#!/usr/bin/env python3
"""
Real-LLM Repair Evaluation on the 37 Siemens TCAS Faults (SMART)
=================================================================================
Evaluates actual LLMs (Cloud Gemini 4 & Local RTX Ollama) repairing all 37
Siemens TCAS faulty SMART-Lang cells under two explicit regimes:

  1. exact   — Complete formal Contract Envelope (`exact`). Zero failing inputs
               given on Attempt 1. Verifier feedback on Attempt 2 uses exact
               `smartc` diagnostics or concrete Z3 `sat` counterexample models.
  2. partial — Incomplete Contract Envelope (`partial`) + 1 observed failing
               incident input. Verifier feedback on Attempt 2 uses `smartc`,
               Z3 `partial` counterexamples, or SMART Replay/Utility Gate
               preservation/utility witness failures (never leaking reference
               code or held-out failing inputs).

All 37 variants are verified with:
  - real `smartc` compiler (`crates/target/release/smartc`)
  - real `z3` SMT solver (strict exit 0, empty stderr, exact `unsat`)
  - real `smart-vm` (`crates/target/release/libsmart.so`) on all 1,545 retained
    Siemens TCAS inputs against the compiled C reference (`v0`).
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "examples" / "minimal"))
sys.path.insert(0, str(REPO_ROOT / "extensions"))
sys.path.insert(0, str(REPO_ROOT / "extensions" / "bench"))

import corpus  # noqa: E402
import rules   # noqa: E402
import demo    # noqa: E402
from dotenv import load_dotenv  # noqa: E402
from google import genai        # noqa: E402

CORPUS_DIR = REPO_ROOT / ".tcas_corpus"
SMARTC = REPO_ROOT / "crates" / "target" / "release" / "smartc"

MODEL_PRICING_PER_1M: Dict[str, Dict[str, float]] = {
    "gemini-helium": {"input": 1.50, "cached_input": 0.075, "output": 7.50},
    "gemini-4-neon": {"input": 3.00, "cached_input": 0.15, "output": 15.00},
    "gemini-4-carbon": {"input": 4.00, "cached_input": 0.20, "output": 20.00},
}

SYSTEM_PROMPT = """You are a formal-methods and SMART-Lang software repair engineer.
Your task is to repair a faulty SMART-Lang policy cell (`impl bench.decide v2 { ... }`).

SMART-Lang syntax rules (strict):
- Header MUST be exactly: `impl bench.decide v2 {`
- Statements: `let x = expr;`, `x = expr;`, `if cond { ... } else if cond { ... } else { ... }`, `return { code: expr };`
- Allowed operators: `+`, `-`, `*`, `/`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `&&`, `||`, `!`
- Input fields are accessed via `in.<field>` (all 12 fields are `i64`: `sep`, `confident`, `valid`, `own`, `rate`, `other`, `layer`, `up`, `down`, `rac`, `capability`, `inhibit`).
- Do NOT use loops (`for`/`while`), functions, comments with `#`, or unsupported keywords (loops are rejected by the SMT translator).
- Output ONLY the repaired SMART-Lang implementation inside a single fenced ```smart ... ``` code block (no extra prose needed)."""


def compute_cost_usd(provider: str, model: str, in_tok: int, out_tok: int, th_tok: int, cached_tok: int = 0) -> float:
    if provider != "gemini":
        return 0.0
    rates = MODEL_PRICING_PER_1M.get(model, {"input": 1.50, "cached_input": 0.075, "output": 7.50})
    billable_in = max(0, in_tok - cached_tok)
    return (
        (billable_in / 1_000_000.0) * rates["input"]
        + (cached_tok / 1_000_000.0) * rates["cached_input"]
        + ((out_tok + th_tok) / 1_000_000.0) * rates["output"]
    )


def extract_smart_code(raw: str) -> Optional[str]:
    if not raw:
        return None
    m = re.search(r"```(?:smart|rust|text)?\s*\n(.*?)\n```", raw, re.S)
    if m:
        code = m.group(1).strip()
        if "impl bench.decide" in code:
            return normalize_version_header(code)
    idx = raw.find("impl bench.decide")
    if idx != -1:
        # Take balanced braces from impl header
        depth = 0
        started = False
        end = len(raw)
        for i in range(idx, len(raw)):
            if raw[i] == "{":
                depth += 1
                started = True
            elif raw[i] == "}":
                depth -= 1
                if started and depth == 0:
                    end = i + 1
                    break
        return normalize_version_header(raw[idx:end].strip())
    return None


def normalize_version_header(code: str) -> str:
    # Ensure version is v2 even if model accidentally kept v1
    return re.sub(r"^impl\s+bench\.decide\s+v\d+", "impl bench.decide v2", code.strip(), count=1)


class LLMClient:
    def __init__(self, provider: str, model: str, thinking_level: str, timeout_s: int = 90):
        self.provider = provider
        self.model = model
        self.thinking_level = thinking_level
        self.timeout_s = timeout_s
        self.ollama_url = "http://127.0.0.1:11434"
        self.client = None
        if provider == "gemini":
            api_key = os.getenv("GEMINI_API_KEY") or os.getenv("GOOGLE_API_KEY")
            if not api_key:
                raise RuntimeError("GEMINI_API_KEY missing")
            self.client = genai.Client(api_key=api_key, http_options={"timeout": timeout_s * 1000})

    def call(self, messages: List[Dict[str, str]], prev_id: Optional[str] = None) -> Dict[str, Any]:
        t0 = time.perf_counter()
        if self.provider == "gemini":
            last_err = None
            for retry in range(3):
                t0 = time.perf_counter()
                try:
                    kwargs: Dict[str, Any] = {
                        "model": self.model,
                        "input": messages[-1]["content"],
                        "system_instruction": SYSTEM_PROMPT,
                        "generation_config": {"thinking_level": self.thinking_level},
                        "store": True,
                    }
                    if prev_id:
                        kwargs["previous_interaction_id"] = prev_id
                    res = self.client.interactions.create(**kwargs)
                    dt_ms = (time.perf_counter() - t0) * 1000.0
                    text = getattr(res, "output_text", None) or ""
                    if not text and getattr(res, "outputs", None):
                        text = "\n".join(getattr(o, "text", "") for o in res.outputs if getattr(o, "text", None))
                    u = getattr(res, "usage", None)
                    in_tok = int(getattr(u, "total_input_tokens", 0) or 0)
                    th_tok = int(getattr(u, "total_thought_tokens", 0) or 0)
                    out_tok = int(getattr(u, "total_output_tokens", 0) or 0)
                    cached_tok = int(getattr(u, "total_cached_tokens", 0) or 0)
                    return {
                        "ok": True,
                        "text": text,
                        "interaction_id": getattr(res, "id", None),
                        "latency_ms": round(dt_ms, 1),
                        "input_tokens": in_tok,
                        "thought_tokens": th_tok,
                        "output_tokens": out_tok,
                        "cached_tokens": cached_tok,
                        "cost_usd": compute_cost_usd("gemini", self.model, in_tok, out_tok, th_tok, cached_tok),
                        "error": None,
                    }
                except Exception as e:
                    dt_ms = (time.perf_counter() - t0) * 1000.0
                    last_err = f"{type(e).__name__}: {e}"
                    if retry < 2 and "429" not in last_err:
                        time.sleep(2.0 * (retry + 1))
                        continue
                    if retry < 2 and "429" in last_err:
                        time.sleep(5.0 * (retry + 1))
                        continue
                    return {
                        "ok": False, "text": "", "interaction_id": None,
                        "latency_ms": round(dt_ms, 1), "input_tokens": 0, "thought_tokens": 0,
                        "output_tokens": 0, "cached_tokens": 0, "cost_usd": 0.0, "error": last_err,
                    }
        elif self.provider == "ollama":
            chat_msgs = [{"role": "system", "content": SYSTEM_PROMPT}] + messages
            body: Dict[str, Any] = {
                "model": self.model,
                "messages": chat_msgs,
                "stream": False,
                "options": {"temperature": 0.0, "num_ctx": 16384, "num_predict": 4096},
            }
            if self.thinking_level == "off":
                body["think"] = False
            elif self.thinking_level == "on":
                body["think"] = True
            req = urllib.request.Request(
                f"{self.ollama_url}/api/chat",
                data=json.dumps(body).encode("utf-8"),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            try:
                with urllib.request.urlopen(req, timeout=self.timeout_s) as resp:
                    data = json.loads(resp.read().decode("utf-8"))
                dt_ms = (time.perf_counter() - t0) * 1000.0
                msg = data.get("message") or {}
                text = msg.get("content") or ""
                in_tok = int(data.get("prompt_eval_count") or 0)
                eval_tok = int(data.get("eval_count") or 0)
                return {
                    "ok": True, "text": text, "interaction_id": None,
                    "latency_ms": round(dt_ms, 1), "input_tokens": in_tok,
                    "thought_tokens": 0, "output_tokens": eval_tok,
                    "cached_tokens": 0, "cost_usd": 0.0, "error": None,
                }
            except Exception as e:
                dt_ms = (time.perf_counter() - t0) * 1000.0
                return {
                    "ok": False, "text": "", "interaction_id": None,
                    "latency_ms": round(dt_ms, 1), "input_tokens": 0, "thought_tokens": 0,
                    "output_tokens": 0, "cached_tokens": 0, "cost_usd": 0.0,
                    "error": f"{type(e).__name__}: {e}",
                }
        raise ValueError(f"Unknown provider {self.provider}")


def parse_z3_model(model_text: str) -> Dict[str, int]:
    """Parse concrete integer assignments from Z3 (get-model) output."""
    vals: Dict[str, int] = {}
    # Match (define-fun in_sep () Int 601) or (- 1)
    for m in re.finditer(r"\(define-fun\s+([A-Za-z0-9_]+)\s+\(\)\s+Int\s+(\(-\s*\d+\)|\d+)\)", model_text):
        name, raw_v = m.group(1), m.group(2)
        if raw_v.startswith("("):
            num = -int(re.search(r"\d+", raw_v).group(0))
        else:
            num = int(raw_v)
        vals[name] = num
    return vals


def compile_and_z3_check(env_path: Path, impl_src: str) -> Dict[str, Any]:
    """Run real `smartc` + real `z3` (strict commit 5a07ca0 rules) + optional sat witness."""
    t0 = time.perf_counter()
    with tempfile.TemporaryDirectory() as td:
        impl_path = Path(td) / "cand.smart"
        impl_path.write_text(impl_src, encoding="utf-8")
        p = subprocess.run(
            [str(SMARTC), "compile-patch", str(env_path), str(impl_path)],
            capture_output=True, text=True, timeout=15,
        )
        raw_out = (p.stdout or "").strip()
        try:
            comp = json.loads(raw_out) if raw_out else {"ok": False, "error": p.stderr.strip()}
        except Exception:
            comp = {"ok": False, "error": raw_out or p.stderr.strip()}
        if p.returncode != 0 or not comp.get("ok"):
            return {
                "stage": "smartc",
                "compiled": False,
                "z3_unsat": False,
                "error": comp.get("error") or p.stderr.strip() or f"smartc exit {p.returncode}",
                "witness": None,
                "bundle_ir": None,
                "verify_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }
        smt2 = comp.get("smt2")
        if not smt2:
            return {
                "stage": "smt_missing",
                "compiled": True,
                "z3_unsat": False,
                "error": "No SMT query emitted for proof-required implementation",
                "witness": None,
                "bundle_ir": None,
                "verify_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }
        zp = subprocess.run(
            ["z3", "-in", "-T:15"],
            input=smt2, capture_output=True, text=True, timeout=20,
        )
        verdict = (zp.stdout or "").strip()
        if zp.returncode == 0 and not (zp.stderr or "").strip() and verdict == "unsat":
            return {
                "stage": "unsat",
                "compiled": True,
                "z3_unsat": True,
                "error": None,
                "witness": None,
                "bundle_ir": comp,
                "verify_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }
        # Extract concrete counterexample model on sat for verifier feedback
        witness = None
        if verdict.startswith("sat"):
            zp2 = subprocess.run(
                ["z3", "-in", "-T:15"],
                input=smt2 + "\n(get-model)\n",
                capture_output=True, text=True, timeout=20,
            )
            parsed = parse_z3_model(zp2.stdout or "")
            if parsed:
                witness = parsed
        return {
            "stage": "z3_sat" if verdict.startswith("sat") else "z3_error",
            "compiled": True,
            "z3_unsat": False,
            "error": f"Z3 returned {verdict or 'error'}" + (f" ({zp.stderr.strip()})" if zp.stderr.strip() else ""),
            "witness": witness,
            "bundle_ir": comp,
            "verify_ms": round((time.perf_counter() - t0) * 1000.0, 2),
        }


def eval_on_tcas_vm(
    env_ir: Dict[str, Any],
    comp_out: Dict[str, Any],
    inputs: List[Tuple[int, ...]],
) -> Tuple[Optional[List[int]], Optional[str]]:
    """Stage & execute a compiled SMART-IR cell across all 1,545 TCAS inputs inside real libsmart.so."""
    sk = demo.Ed25519PrivateKey.generate()
    pub = sk.public_key().public_bytes_raw().hex()
    ir_prog = comp_out["program"]
    unsigned = {
        "bundle_version": 1,
        "cell_id": ir_prog["cell_id"],
        "target_version": int(ir_prog["version"]),
        "parent_version": 0,
        "spec_hash": comp_out["spec_hash"],
        "kind": ir_prog["kind"],
        "target_kind": "smart-ir-v1",
        "isolation_tier": env_ir["min_tier"],
        "payload_sha256": comp_out["payload_sha256"],
        "attestation": {
            "verifier_id": "tcas-llm-eval",
            "static_verified": True,
            "taint_verified": True,
            "smt_proved": True,
            "smt_obligations": ["ensures"],
            "unit_tests_passed": 0,
            "property_fuzz_cases": 0,
            "genuine_replay_pass_rate_bps": 0,
            "adversarial_probes_contained": 0,
            "issued_at_ms": int(time.time() * 1000),
        },
    }
    sig_bytes = b"SMART-PATCH-V1\n" + json.dumps(unsigned, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    bundle = {**unsigned, "payload": ir_prog, "signature_hex": sk.sign(sig_bytes).hex()}

    rt = demo.MinimalRuntime(pub)
    try:
        r_reg = rt.call("smart_register_envelope", env_ir)
        if not r_reg.get("ok"):
            return None, f"register_envelope failed: {r_reg}"
        r_stg = rt.call("smart_stage_patch", bundle)
        if not r_stg.get("ok"):
            return None, f"stage_patch failed: {r_stg}"
        r_act = rt.call("smart_activate_patch", {
            "cell_id": "bench.decide",
            "kind": "Implementation",
            "version": bundle["target_version"],
            "mode": "Global",
        })
        if not r_act.get("ok"):
            return None, f"activate_patch failed: {r_act}"

        outs: List[int] = []
        for row in inputs:
            payload = dict(zip(corpus.NAMES, row))
            res = rt.invoke("bench.decide", payload)
            if not res.get("ok"):
                return None, f"invoke error: {res}"
            inner = res["result"]
            if inner.get("status") != "ok":
                return None, f"VM runtime status={inner.get('status')} on {payload}"
            outs.append(int(inner["output"]["code"]))
        return outs, None
    finally:
        rt.close()


def build_c_variant(folder: Path, out: Path, v: int) -> Path:
    """Build Siemens C variant using clang if present, else gcc (verified against fault-matrix)."""
    import shutil
    body, main_fn = (folder / f"v{v}.c").read_text().split("main(argc, argv)")
    assert re.findall(r"(\w+) = atoi\(argv\[\d+\]\)", main_fn) == corpus.C_NAMES
    c_src = (
        body
        + 'int main(void) {\n while (scanf("'
        + " ".join(["%d"] * 12)
        + '", &'
        + ", &".join(corpus.C_NAMES)
        + ") == 12) {\n"
        + '    initialize(); printf("%d\\n", alt_sep_test());\n }\n return 0;\n}\n'
    )
    exe = (out / f"c{v}").resolve()
    cc = shutil.which("clang") or shutil.which("gcc")
    if not cc:
        raise RuntimeError("Neither clang nor gcc found")
    if "clang" in Path(cc).name:
        flags = ["-std=gnu89", "-Wno-deprecated-non-prototype", "-Wno-implicit-function-declaration", "-O1", "-fsanitize=undefined", "-fsanitize-trap=undefined"]
    else:
        flags = ["-std=gnu89", "-Wno-implicit-function-declaration", "-O1"]
    subprocess.run([cc, *flags, "-x", "c", "-", "-o", str(exe)], text=True, input=c_src, check=True, timeout=30)
    return exe


def format_row(row: Tuple[int, ...]) -> str:
    return ", ".join(f"{k}={v}" for k, v in zip(corpus.NAMES, row))


def build_attempt1_prompt(
    regime: str,
    env_text: str,
    faulty_src: str,
    incident_row: Optional[Tuple[int, ...]] = None,
    incident_obs: Optional[int] = None,
    incident_exp: Optional[int] = None,
) -> str:
    if regime == "exact":
        return (
            "Below is the immutable SMART Contract Envelope (`exact` specification) and a faulty "
            "SMART-Lang implementation `impl bench.decide v1` containing a bug.\n\n"
            f"### Immutable Contract Envelope\n```smart\n{env_text.strip()}\n```\n\n"
            f"### Faulty Implementation (`v1`)\n```smart\n{faulty_src.strip()}\n```\n\n"
            "Diagnose the bug(s) where `v1` violates the envelope's `ensures` predicates and output "
            "the corrected SMART-Lang implementation as `impl bench.decide v2 { ... }` inside a single "
            "```smart``` code block."
        )
    else:
        assert incident_row is not None
        return (
            "Below is an immutable SMART Contract Envelope (`partial` safety specification), a faulty "
            "SMART-Lang implementation `impl bench.decide v1` for the Siemens TCAS vertical-resolution "
            "decision logic, and ONE observed failing production incident.\n\n"
            f"### Immutable Contract Envelope (Partial Safety Bounds)\n```smart\n{env_text.strip()}\n```\n\n"
            f"### Faulty Implementation (`v1`)\n```smart\n{faulty_src.strip()}\n```\n\n"
            f"### Observed Failing Incident\n"
            f"- Input: `{format_row(incident_row)}`\n"
            f"- Faulty `v1` returned: `code = {incident_obs}`\n"
            f"- Expected decision: `code = {incident_exp}`\n\n"
            "Fix the underlying root cause (not just hardcoding this single input!) so the logic satisfies "
            "the contract, fixes this failure, and preserves all other correct TCAS decisions. "
            "Output ONLY `impl bench.decide v2 { ... }` inside a single ```smart``` code block."
        )


def evaluate_variant(
    variant_id: int,
    regime: str,
    client: LLMClient,
    env_path: Path,
    env_text: str,
    env_ir: Dict[str, Any],
    inputs: List[Tuple[int, ...]],
    ref_outputs: List[int],
    variant_outputs: List[int],
) -> Dict[str, Any]:
    faulty_src = rules.program(variant_id, version=1)
    # Identify passing (preservation) and failing (improvement) row indices for this variant
    passing_idxs = [i for i, (vo, ro) in enumerate(zip(variant_outputs, ref_outputs)) if vo == ro]
    failing_idxs = [i for i, (vo, ro) in enumerate(zip(variant_outputs, ref_outputs)) if vo != ro]
    first_fail_idx = failing_idxs[0]

    if regime == "exact":
        p1 = build_attempt1_prompt("exact", env_text, faulty_src)
    else:
        p1 = build_attempt1_prompt(
            "partial", env_text, faulty_src,
            incident_row=inputs[first_fail_idx],
            incident_obs=variant_outputs[first_fail_idx],
            incident_exp=ref_outputs[first_fail_idx],
        )

    messages: List[Dict[str, str]] = [{"role": "user", "content": p1}]
    prev_id: Optional[str] = None
    attempt_logs: List[Dict[str, Any]] = []

    for attempt in (1, 2):
        llm_res = client.call(messages, prev_id=prev_id)
        prev_id = llm_res.get("interaction_id")
        code = extract_smart_code(llm_res["text"]) if llm_res["ok"] else None

        rec: Dict[str, Any] = {
            "attempt": attempt,
            "llm_ok": llm_res["ok"],
            "llm_error": llm_res["error"],
            "llm_latency_ms": llm_res["latency_ms"],
            "input_tokens": llm_res["input_tokens"],
            "thought_tokens": llm_res["thought_tokens"],
            "output_tokens": llm_res["output_tokens"],
            "cost_usd": llm_res["cost_usd"],
            "extracted_code": code,
            "compiled": False,
            "z3_unsat": False,
            "gate_released": False,
            "oracle_exact_match": False,
            "oracle_mismatches": None,
            "failure_stage": None,
            "feedback_sent": None,
            "verify_ms": 0.0,
        }

        if not llm_res["ok"] or not code:
            rec["failure_stage"] = "llm_or_extract"
            fb = f"Failed to extract a valid `impl bench.decide v2 {{ ... }}` block ({llm_res['error'] or 'missing code block'}). Output ONLY valid SMART-Lang code inside ```smart ... ```."
            rec["feedback_sent"] = fb
            attempt_logs.append(rec)
            if attempt == 1:
                messages.append({"role": "assistant", "content": llm_res["text"] or ""})
                messages.append({"role": "user", "content": fb})
            continue

        vz = compile_and_z3_check(env_path, code)
        rec["compiled"] = vz["compiled"]
        rec["z3_unsat"] = vz["z3_unsat"]
        rec["verify_ms"] = vz["verify_ms"]

        if not vz["compiled"]:
            rec["failure_stage"] = "smartc"
            fb = f"SMART compiler rejected your `v2` proposal:\n{vz['error']}\nFix the syntax/type/SMT-fragment issue and output ONLY the corrected `impl bench.decide v2 {{ ... }}`."
            rec["feedback_sent"] = fb
            attempt_logs.append(rec)
            if attempt == 1:
                messages.append({"role": "assistant", "content": llm_res["text"]})
                messages.append({"role": "user", "content": fb})
            continue

        if not vz["z3_unsat"]:
            rec["failure_stage"] = vz["stage"]
            w_str = ""
            if vz["witness"]:
                in_vals = {k[3:]: v for k, v in vz["witness"].items() if k.startswith("in_")}
                out_code = vz["witness"].get("out_code")
                if in_vals:
                    ordered = ", ".join(f"{k}={in_vals[k]}" for k in corpus.NAMES if k in in_vals)
                    w_str = f"\nConcrete Z3 counterexample violating `ensures`:\n- Input: `{ordered}`"
                    if out_code is not None:
                        w_str += f"\n- Your `v2` produced: `out.code = {out_code}`"
            fb = (
                f"Z3 SMT verification FAILED ({vz['error']}).{w_str}\n"
                "Fix the logic so `requires => ensures` holds universally (Z3 `unsat`) and output ONLY `impl bench.decide v2 { ... }`."
            )
            rec["feedback_sent"] = fb
            attempt_logs.append(rec)
            if attempt == 1:
                messages.append({"role": "assistant", "content": llm_res["text"]})
                messages.append({"role": "user", "content": fb})
            continue

        # Passed smartc + Z3 unsat! Now evaluate on full 1,545-row Siemens TCAS VM oracle
        t_vm = time.perf_counter()
        vm_outs, vm_err = eval_on_tcas_vm(env_ir, vz["bundle_ir"], inputs)
        rec["verify_ms"] = round(rec["verify_ms"] + (time.perf_counter() - t_vm) * 1000.0, 2)

        if vm_err or vm_outs is None:
            rec["failure_stage"] = "vm_error"
            fb = f"Runtime VM execution failed: {vm_err}\nFix and output ONLY `impl bench.decide v2 {{ ... }}`."
            rec["feedback_sent"] = fb
            attempt_logs.append(rec)
            if attempt == 1:
                messages.append({"role": "assistant", "content": llm_res["text"]})
                messages.append({"role": "user", "content": fb})
            continue

        mismatches = [i for i, (o, r) in enumerate(zip(vm_outs, ref_outputs)) if o != r]
        rec["oracle_mismatches"] = len(mismatches)
        rec["oracle_exact_match"] = (len(mismatches) == 0)

        if regime == "exact":
            rec["gate_released"] = True
            if rec["oracle_exact_match"]:
                attempt_logs.append(rec)
                break
            else:
                rec["failure_stage"] = "oracle_mismatch_after_exact"
                mi = mismatches[0]
                fb = f"Output mismatch on TCAS input `{format_row(inputs[mi])}`: got {vm_outs[mi]}, expected {ref_outputs[mi]}."
                rec["feedback_sent"] = fb
                attempt_logs.append(rec)
                if attempt == 1:
                    messages.append({"role": "assistant", "content": llm_res["text"]})
                    messages.append({"role": "user", "content": fb})
        else:
            # Regime B (partial): SMART Replay + Utility Gate checks:
            # 1. Preservation: ALL previously passing TCAS rows must still match reference
            # 2. Utility: the 1 observed failing incident row must now match reference
            regressed = [i for i in passing_idxs if vm_outs[i] != ref_outputs[i]]
            incident_fixed = (vm_outs[first_fail_idx] == ref_outputs[first_fail_idx])
            if not regressed and incident_fixed:
                rec["gate_released"] = True
                # Gate released the patch! Do NOT give held-out failing rows as feedback (no oracle leakage!)
                attempt_logs.append(rec)
                break
            else:
                rec["gate_released"] = False
                if not incident_fixed:
                    rec["failure_stage"] = "replay_no_utility"
                    fb = (
                        f"SMART Utility Gate REJECTED your `v2`: although Z3 partial bounds passed, "
                        f"the observed failing incident `{format_row(inputs[first_fail_idx])}` still returned "
                        f"`code = {vm_outs[first_fail_idx]}` instead of `code = {ref_outputs[first_fail_idx]}`.\n"
                        "Fix the root cause and output ONLY `impl bench.decide v2 { ... }`."
                    )
                else:
                    rec["failure_stage"] = "replay_regression"
                    ri = regressed[0]
                    fb = (
                        f"SMART Replay Preservation Gate REJECTED your `v2`: although Z3 partial bounds passed, "
                        f"your change regressed {len(regressed)} previously passing case(s). "
                        f"Example regression:\n- Input: `{format_row(inputs[ri])}`\n"
                        f"- Your `v2` returned: `code = {vm_outs[ri]}` (previously correct: `code = {ref_outputs[ri]}`).\n"
                        "Preserve existing behavior while fixing the incident, and output ONLY `impl bench.decide v2 { ... }`."
                    )
                rec["feedback_sent"] = fb
                attempt_logs.append(rec)
                if attempt == 1:
                    messages.append({"role": "assistant", "content": llm_res["text"]})
                    messages.append({"role": "user", "content": fb})

    a1 = attempt_logs[0]
    af = attempt_logs[-1]
    return {
        "variant": variant_id,
        "regime": regime,
        "total_failing_rows": len(failing_idxs),
        "attempts_used": len(attempt_logs),
        "attempt1_z3_unsat": a1["z3_unsat"],
        "attempt1_gate_released": a1["gate_released"],
        "attempt1_exact_fix": a1["oracle_exact_match"],
        "final_z3_unsat": af["z3_unsat"],
        "final_gate_released": af["gate_released"],
        "final_exact_fix": af["oracle_exact_match"],
        "final_mismatches": af["oracle_mismatches"],
        "total_llm_ms": round(sum(x["llm_latency_ms"] for x in attempt_logs), 1),
        "total_verify_ms": round(sum(x["verify_ms"] for x in attempt_logs), 1),
        "total_cost_usd": round(sum(x["cost_usd"] for x in attempt_logs), 6),
        "attempts": attempt_logs,
    }


def summarize_run(results: List[Dict[str, Any]], wall_s: float) -> Dict[str, Any]:
    n = len(results)
    a1_fix = sum(1 for r in results if r["attempt1_exact_fix"])
    f_fix = sum(1 for r in results if r["final_exact_fix"])
    a1_z3 = sum(1 for r in results if r["attempt1_z3_unsat"])
    f_z3 = sum(1 for r in results if r["final_z3_unsat"])
    a1_rel = sum(1 for r in results if r["attempt1_gate_released"])
    f_rel = sum(1 for r in results if r["final_gate_released"])
    # Wrong updates admitted by Z3 alone on Attempt 1 (z3_unsat=True but oracle_exact_match=False)
    a1_z3_wrong = sum(1 for r in results if r["attempt1_z3_unsat"] and not r["attempt1_exact_fix"])
    # Wrong updates caught by Replay Gate on Attempt 1 (z3_unsat=True & not gate_released)
    a1_caught_by_replay = sum(1 for r in results if r["attempt1_z3_unsat"] and not r["attempt1_gate_released"])
    # Wrong updates slipping past finite Replay Gate (gate_released=True & not exact_fix)
    f_wrong_released = sum(1 for r in results if r["final_gate_released"] and not r["final_exact_fix"])
    latencies_s = [r["total_llm_ms"] / 1000.0 for r in results]
    total_cost = sum(r["total_cost_usd"] for r in results)
    stage_counts: Dict[str, int] = {}
    for r in results:
        st = r["attempts"][0]["failure_stage"]
        if st:
            stage_counts[st] = stage_counts.get(st, 0) + 1
    return {
        "variants_total": n,
        "attempt1_exact_fixes": a1_fix,
        "attempt1_exact_pct": round(100.0 * a1_fix / n, 1),
        "after_feedback_exact_fixes": f_fix,
        "after_feedback_exact_pct": round(100.0 * f_fix / n, 1),
        "feedback_gain": f_fix - a1_fix,
        "attempt1_z3_unsat": a1_z3,
        "final_z3_unsat": f_z3,
        "attempt1_z3_unsat_but_wrong": a1_z3_wrong,
        "attempt1_caught_by_replay_gate": a1_caught_by_replay,
        "attempt1_gate_released": a1_rel,
        "final_gate_released": f_rel,
        "final_wrong_released_past_gate": f_wrong_released,
        "attempt1_failure_stages": stage_counts,
        "all_task_mean_llm_s": round(statistics.mean(latencies_s), 2),
        "all_task_median_llm_s": round(statistics.median(latencies_s), 2),
        "total_cost_usd": round(total_cost, 5),
        "wall_clock_s": round(wall_s, 2),
    }


def audit_results(path: Path) -> int:
    """Verify internal consistency of a saved TCAS LLM results JSON offline (no API/GPU required)."""
    data = json.loads(path.read_text(encoding="utf-8"))
    vids = data["variant_ids"]
    assert len(vids) == data["variants_count"] == 37, f"Expected 37 variants, got {len(vids)}"
    assert data["tcas_rows"] == 1545, f"Expected 1545 TCAS rows, got {data['tcas_rows']}"
    total_trials = 0
    for exp in data["experiments"]:
        vs = exp["variants"]
        s = exp["summary"]
        assert len(vs) == 37
        total_trials += len(vs)
        assert [v["variant"] for v in vs] == vids
        a1_fix = sum(1 for v in vs if v["attempt1_exact_fix"])
        f_fix = sum(1 for v in vs if v["final_exact_fix"])
        a1_z3_wrong = sum(1 for v in vs if v["attempt1_z3_unsat"] and not v["attempt1_exact_fix"])
        a1_caught = sum(1 for v in vs if v["attempt1_z3_unsat"] and not v["attempt1_gate_released"])
        f_wrong_rel = sum(1 for v in vs if v["final_gate_released"] and not v["final_exact_fix"])
        assert a1_fix == s["attempt1_exact_fixes"]
        assert f_fix == s["after_feedback_exact_fixes"]
        assert (f_fix - a1_fix) == s["feedback_gain"]
        assert a1_z3_wrong == s["attempt1_z3_unsat_but_wrong"]
        assert a1_caught == s["attempt1_caught_by_replay_gate"]
        assert f_wrong_rel == s["final_wrong_released_past_gate"]
        if exp["regime"] == "exact":
            assert f_wrong_rel == 0, f"Exact regime must never release a wrong patch: {exp['config_id']}"
        print(
            f"OK  {exp['config_id']:32s} | {exp['regime']:7s} | "
            f"Try1={a1_fix:2d}/37 -> AfterFB={f_fix:2d}/37 (+{f_fix - a1_fix}) | "
            f"Z3Bad={a1_z3_wrong:2d} Caught={a1_caught:2d} WrongRel={f_wrong_rel}"
        )
    print(f"Audited {total_trials} trials across {len(data['experiments'])} experiment runs cleanly.")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Run or audit the 37-fault Siemens TCAS real-LLM repair evaluation.")
    ap.add_argument("--audit", default=None, help="Audit a saved tcas_llm_results.json offline and exit")
    ap.add_argument("--env-file", default=None, help="Optional .env file path (defaults to <repo>/.env if present)")
    ap.add_argument("--corpus-dir", default=str(CORPUS_DIR), help="Directory for cached Siemens TCAS corpus")
    ap.add_argument("--configs", default="gemini:gemini-helium:minimal,ollama:qwen3.8:latest:off,ollama:qwen2.5:7b:none")
    ap.add_argument("--regimes", default="exact,partial")
    ap.add_argument("--variants", default=None, help="Optional comma-separated subset of variant IDs for smoke testing")
    ap.add_argument("--workers", type=int, default=6)
    ap.add_argument("--out", default=str(REPO_ROOT / "extensions" / "bench" / "tcas_llm_results.json"))
    args = ap.parse_args()

    if args.audit:
        return audit_results(Path(args.audit))

    env_path_arg = Path(args.env_file) if args.env_file else (REPO_ROOT / ".env")
    if env_path_arg.exists():
        load_dotenv(str(env_path_arg))
    local_bin = str(Path.home() / ".local" / "bin")
    if local_bin not in os.environ.get("PATH", ""):
        os.environ["PATH"] = local_bin + ":" + os.environ.get("PATH", "")

    corpus_dir = Path(args.corpus_dir)
    if not (corpus_dir / "fault-matrix").exists():
        corpus.files(corpus_dir)

    # Load verified Siemens TCAS corpus & compute exact C reference decisions
    selected, inputs, labels = corpus.load(corpus_dir)
    print(f"Loaded Siemens TCAS corpus: {len(inputs)} rows, {len(corpus.IDS)} faulty variants")

    with tempfile.TemporaryDirectory() as td:
        td_path = Path(td)
        # Compile & run C reference v0 and all 37 variants once to get exact ground truth
        ref_exe = build_c_variant(corpus_dir, td_path, 0)
        ref_outputs = corpus.oracle(ref_exe, inputs)
        selected_vids = (
            [int(x.strip()) for x in args.variants.split(",") if x.strip()]
            if args.variants else list(corpus.IDS)
        )
        var_outputs: Dict[int, List[int]] = {}
        for vid in selected_vids:
            exe = build_c_variant(corpus_dir, td_path, vid)
            var_outputs[vid] = corpus.oracle(exe, inputs)
            diffs_vec = [int(a != b) for a, b in zip(var_outputs[vid], ref_outputs)]
            assert diffs_vec == labels[vid], f"Variant {vid} mismatch vs archived Siemens fault-matrix!"
        print(f"Verified C ground truth against Siemens fault-matrix for {len(selected_vids)} variants (100% match).")

        # Prepare envelopes
        env_files: Dict[str, Tuple[Path, str, Dict[str, Any]]] = {}
        for reg in ("exact", "partial"):
            txt = rules.envelope(reg)
            p = td_path / f"env_{reg}.smart"
            p.write_text(txt, encoding="utf-8")
            _, env_ir = demo.load_envelope(p)
            env_files[reg] = (p, txt, env_ir["envelope"])

        configs = []
        for item in [s.strip() for s in args.configs.split(",") if s.strip()]:
            parts = item.split(":")
            prov = parts[0]
            lvl = parts[-1]
            model = ":".join(parts[1:-1])
            configs.append((prov, model, lvl))

        regimes = [r.strip() for r in args.regimes.split(",") if r.strip()]
        report: Dict[str, Any] = {
            "generated_at": datetime.now(timezone.utc).isoformat(),
            "repo_commit": subprocess.check_output(["git", "-C", str(REPO_ROOT), "rev-parse", "HEAD"], text=True).strip(),
            "tcas_rows": len(inputs),
            "variants_count": len(selected_vids),
            "variant_ids": selected_vids,
            "experiments": [],
        }

        for prov, model, lvl in configs:
            # Warm Ollama model once if local
            if prov == "ollama":
                print(f"\nWarming local Ollama model {model} ...")
                c_warm = LLMClient(prov, model, lvl)
                c_warm.call([{"role": "user", "content": "Reply with OK."}])

            for reg in regimes:
                cid = f"{prov}:{model}:{lvl}"
                print(f"\n==================================================================")
                print(f" Running 37 TCAS faults | {cid} | regime={reg}")
                print(f"==================================================================")
                env_path, env_text, env_ir = env_files[reg]
                t_start = time.perf_counter()
                max_w = args.workers if prov == "gemini" else 1

                def _run_one(vid: int) -> Dict[str, Any]:
                    cl = LLMClient(prov, model, lvl)
                    return evaluate_variant(
                        vid, reg, cl, env_path, env_text, env_ir,
                        inputs, ref_outputs, var_outputs[vid],
                    )

                results: List[Dict[str, Any]] = []
                if max_w == 1:
                    for vid in selected_vids:
                        r = _run_one(vid)
                        results.append(r)
                        s1 = "FIX1" if r["attempt1_exact_fix"] else f"fail1({r['attempts'][0]['failure_stage']})"
                        sf = "FIX" if r["final_exact_fix"] else f"FAIL(m={r['final_mismatches']})"
                        print(f"  v{vid:02d}: att1={s1:26s} -> final={sf:16s} ({r['total_llm_ms']/1000:.1f}s)")
                else:
                    with concurrent.futures.ThreadPoolExecutor(max_workers=max_w) as ex:
                        futs = {ex.submit(_run_one, vid): vid for vid in selected_vids}
                        for fut in concurrent.futures.as_completed(futs):
                            r = fut.result()
                            results.append(r)
                            s1 = "FIX1" if r["attempt1_exact_fix"] else f"fail1({r['attempts'][0]['failure_stage']})"
                            sf = "FIX" if r["final_exact_fix"] else f"FAIL(m={r['final_mismatches']})"
                            print(f"  v{r['variant']:02d}: att1={s1:26s} -> final={sf:16s} ({r['total_llm_ms']/1000:.1f}s)")
                    results.sort(key=lambda x: x["variant"])

                wall_s = time.perf_counter() - t_start
                summary = summarize_run(results, wall_s)
                print(f"---> SUMMARY [{cid} | {reg}]: "
                      f"Try1={summary['attempt1_exact_fixes']}/37 ({summary['attempt1_exact_pct']}%) -> "
                      f"AfterFeedback={summary['after_feedback_exact_fixes']}/37 ({summary['after_feedback_exact_pct']}%) "
                      f"(+{summary['feedback_gain']}), "
                      f"Z3_unsat_wrong_att1={summary['attempt1_z3_unsat_but_wrong']}, "
                      f"CaughtByReplay={summary['attempt1_caught_by_replay_gate']}, "
                      f"mean_s={summary['all_task_mean_llm_s']}s, cost=${summary['total_cost_usd']:.4f}")
                report["experiments"].append({
                    "config_id": cid,
                    "provider": prov,
                    "model": model,
                    "thinking_level": lvl,
                    "regime": reg,
                    "summary": summary,
                    "variants": results,
                })
                Path(args.out).write_text(json.dumps(report, indent=2), encoding="utf-8")

    print(f"\nSaved full 37-TCAS real-LLM evaluation to {args.out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
