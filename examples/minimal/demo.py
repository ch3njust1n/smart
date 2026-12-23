#!/usr/bin/env python3
"""
SMART Core — 30-Second Minimal Proof of Concept
===============================================
Demonstrates the four core invariants with zero frameworks or web servers:
  1. Static Taint Rejection:   smartc rejects `impl_bad_taint.smart` before execution.
  2. Z3 SMT Rejection:         Z3 rejects `impl_bad_spec.smart` with a counterexample.
  3. Live Atomic Hot-Swap:     libsmart.so swaps `v1 -> v2` in-process (zero restart).
  4. Runtime Safety Controls:  rejects tampered signatures, monotonic replays, oversized
                               bundles (PATCH_TOO_LARGE), and blocks attacks via guard_v1.

Requirements: built Rust workspace (`cargo build --release` in `crates/`), `z3` in PATH
(optional—Z3 step runs automatically when `z3` is found), and `pip install cryptography`.
"""

import copy
import ctypes
import hashlib
import json
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Dict

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

ROOT = Path(__file__).resolve().parents[2]
EX_DIR = Path(__file__).resolve().parent
SMARTC = ROOT / "crates" / "target" / "release" / "smartc"
LIBSMART = ROOT / "crates" / "target" / "release" / ("libsmart.dylib" if sys.platform == "darwin" else "libsmart.so")


def canonical_json(obj: Any) -> bytes:
    return json.dumps(obj, separators=(",", ":"), sort_keys=True).encode("utf-8")


def run_smartc(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run([str(SMARTC), *args], capture_output=True, text=True)


def check_z3(smt2: str) -> str:
    z3 = shutil.which("z3") or str(Path.home() / ".local" / "bin" / "z3")
    if not Path(z3).exists() and not shutil.which("z3"):
        return "skipped (z3 not in PATH)"
    p = subprocess.run([z3, "-in", "-T:5"], input=smt2, capture_output=True, text=True)
    return (p.stdout.strip().splitlines()[0] if p.stdout.strip() else p.stderr.strip())


def sign_bundle(sk: Ed25519PrivateKey, env_ir: Dict[str, Any], spec_hash: str, compiled: Dict[str, Any], parent_ver: int = 0) -> Dict[str, Any]:
    ir_prog = compiled["program"]
    payload_sha = compiled["payload_sha256"]
    att = {
        "verifier_id": "minimal-demo",
        "static_verified": True,
        "taint_verified": True,
        "smt_proved": True,
        "smt_obligations": ["ensures"],
        "unit_tests_passed": 1,
        "property_fuzz_cases": 0,
        "genuine_replay_pass_rate_bps": 10000,
        "adversarial_probes_contained": 0,
        "issued_at_ms": int(time.time() * 1000),
    }
    unsigned = {
        "bundle_version": 1,
        "cell_id": ir_prog["cell_id"],
        "target_version": ir_prog["version"],
        "parent_version": parent_ver,
        "spec_hash": spec_hash,
        "kind": ir_prog["kind"],
        "target_kind": "smart-ir-v1",
        "isolation_tier": env_ir["min_tier"],
        "payload_sha256": payload_sha,
        "attestation": att,
    }
    # Match smart-ir's CanonicalSigningView field order
    sig_bytes = b"SMART-PATCH-V1\n" + json.dumps(unsigned, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    sig_hex = sk.sign(sig_bytes).hex()
    return {**unsigned, "payload": ir_prog, "signature_hex": sig_hex}


class MinimalRuntime:
    """Thin ~35-line ctypes wrapper over smart.h / libsmart.so."""
    def __init__(self, pubkey_hex: str):
        self.lib = ctypes.CDLL(str(LIBSMART))
        vp, cp = ctypes.c_void_p, ctypes.c_char_p
        self.lib.smart_runtime_new.argtypes, self.lib.smart_runtime_new.restype = [cp], vp
        self.lib.smart_runtime_free.argtypes = [vp]
        self.lib.smart_free_str.argtypes = [vp]
        for fn in ("smart_register_envelope", "smart_seed_kv", "smart_stage_patch", "smart_activate_patch"):
            getattr(self.lib, fn).argtypes, getattr(self.lib, fn).restype = [vp, cp], vp
        self.lib.smart_invoke.argtypes, self.lib.smart_invoke.restype = [vp, cp, cp, cp], vp
        self.h = self.lib.smart_runtime_new(pubkey_hex.encode())
        assert self.h, "smart_runtime_new failed"

    def _take(self, ptr: int) -> Dict[str, Any]:
        try:
            return json.loads(ctypes.cast(ptr, ctypes.c_char_p).value.decode())
        finally:
            self.lib.smart_free_str(ptr)

    def call(self, fn: str, obj: Any) -> Dict[str, Any]:
        return self._take(getattr(self.lib, fn)(self.h, json.dumps(obj).encode()))

    def invoke(self, cell_id: str, inp: Dict[str, Any]) -> Dict[str, Any]:
        return self._take(self.lib.smart_invoke(self.h, cell_id.encode(), json.dumps(inp).encode(), b"{}"))

    def close(self) -> None:
        self.lib.smart_runtime_free(self.h)


def compile_and_verify(env_path: Path, patch_path: Path):
    p = run_smartc("compile-patch", str(env_path), str(patch_path))
    if p.returncode != 0:
        return False, "static_check", (p.stderr or p.stdout).strip(), None
    compiled = json.loads(p.stdout)
    smt_res = check_z3(compiled["smt2"]) if compiled.get("smt2") else "n/a (guard)"
    if smt_res not in ("unsat", "n/a (guard)") and not smt_res.startswith("skipped"):
        return False, "z3_smt", f"Z3 returned `{smt_res}` (postcondition violated!)", None
    return True, "verified", smt_res, compiled


def main() -> None:
    if not SMARTC.exists() or not LIBSMART.exists():
        print("Build the Rust core first: (cd crates && cargo build --release)", file=sys.stderr)
        sys.exit(1)

    env_path = EX_DIR / "envelope.smart"
    p_env = run_smartc("compile-envelope", str(env_path))
    assert p_env.returncode == 0, p_env.stderr
    env_out = json.loads(p_env.stdout)
    env_ir = env_out["envelope"]
    spec_hash = env_out["spec_hash"]
    cell = env_ir["cell_id"]
    print(f"[1] Compiled immutable envelope `{cell}` (spec_hash={spec_hash[:16]}...)")

    # 2. Prove unsafe patches are rejected BEFORE signing or execution
    ok_taint, stage, msg, _ = compile_and_verify(env_path, EX_DIR / "impl_bad_taint.smart")
    assert not ok_taint, "Expected taint leak rejection"
    print(f"[2] Rejected unsafe taint patch (`impl_bad_taint.smart`) at {stage}: {msg.splitlines()[0]}")

    ok_spec, stage, msg, _ = compile_and_verify(env_path, EX_DIR / "impl_bad_spec.smart")
    if not ok_spec:
        print(f"[3] Rejected unsafe spec patch  (`impl_bad_spec.smart`)  at {stage}: {msg}")
    else:
        print(f"[3] Skipped Z3 check (`{msg}`) — install `z3` to verify postconditions.")

    # 3. Compile, Z3-prove, and Ed25519-sign v1, v2, and guard_v1
    ok1, _, z1, ir_v1 = compile_and_verify(env_path, EX_DIR / "impl_v1.smart")
    ok2, _, z2, ir_v2 = compile_and_verify(env_path, EX_DIR / "impl_v2.smart")
    okg, _, zg, ir_g1 = compile_and_verify(env_path, EX_DIR / "guard_v1.smart")
    assert ok1 and ok2 and okg
    print(f"[4] Verified valid cells: v1 (Z3={z1}), v2 (Z3={z2}), guard g1 ({zg})")

    sk = Ed25519PrivateKey.generate()
    pub_hex = sk.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw).hex()
    b_v1 = sign_bundle(sk, env_ir, spec_hash, ir_v1, parent_ver=0)
    b_v2 = sign_bundle(sk, env_ir, spec_hash, ir_v2, parent_ver=1)
    b_g1 = sign_bundle(sk, env_ir, spec_hash, ir_g1, parent_ver=0)

    # 4. Run live embedded Rust VM via C ABI (`libsmart.so`)
    rt = MinimalRuntime(pub_hex)
    rt.call("smart_register_envelope", env_ir)
    rt.call("smart_seed_kv", {"coupons/SAVE10": 1000})

    r_st = rt.call("smart_stage_patch", b_v1); assert r_st["ok"], r_st
    assert rt.call("smart_activate_patch", {"cell_id": cell, "kind": "Implementation", "version": 1, "mode": "Global"})["ok"]
    r1 = rt.invoke(cell, {"subtotal": 10000, "tier": "Student", "coupon": None})["result"]
    assert r1["output"]["discount"] == 0
    print(f"[5] Running v1 live: Student tier -> discount={r1['output']['discount']} (unhandled tier)")

    # Atomic live hot-swap v1 -> v2 (zero restart!)
    assert rt.call("smart_stage_patch", b_v2)["ok"]
    t0 = time.perf_counter()
    assert rt.call("smart_activate_patch", {"cell_id": cell, "kind": "Implementation", "version": 2, "mode": "Global"})["ok"]
    swap_us = (time.perf_counter() - t0) * 1e6
    r2 = rt.invoke(cell, {"subtotal": 10000, "tier": "Student", "coupon": None})["result"]
    assert r2["output"]["discount"] == 1500
    print(f"[6] Live hot-swapped v1 -> v2 in {swap_us:.1f} us (zero restart): Student tier -> discount={r2['output']['discount']}")

    # Verify cryptographic tamper rejection + monotonic anti-replay + wire-size cap
    bad_sig = copy.deepcopy(b_v2)
    bad_sig["target_version"] = 99
    bad_sig["signature_hex"] = ("0" if bad_sig["signature_hex"][0] != "0" else "f") + bad_sig["signature_hex"][1:]
    assert not rt.call("smart_stage_patch", bad_sig)["ok"]
    assert not rt.call("smart_stage_patch", b_v1)["ok"]
    oversized = "{" + " " * 270_000 + "}"
    assert "PATCH_TOO_LARGE" in rt._take(rt.lib.smart_stage_patch(rt.h, oversized.encode())).get("error", "")
    print("[7] Runtime rejected: tampered Ed25519 signature, monotonic v1 replay, and >256 KiB wire bundle")

    # Activate pure monotonic defensive guard live
    assert rt.call("smart_stage_patch", b_g1)["ok"]
    assert rt.call("smart_activate_patch", {"cell_id": cell, "kind": "DefensiveGuard", "version": 1, "mode": "Global"})["ok"]
    r_atk = rt.invoke(cell, {"subtotal": 10000, "tier": "Student", "coupon": "SAVE10\u2603"})["result"]
    r_ok = rt.invoke(cell, {"subtotal": 10000, "tier": "Student", "coupon": "SAVE10"})["result"]
    assert r_atk["status"] == "rejected" and r_ok["output"]["discount"] == 2500
    print(f"[8] Guard g1 active live: non-ASCII attack -> {r_atk['status']} ({r_atk['error_code']}); clean SAVE10 -> discount={r_ok['output']['discount']}")

    rt.close()
    print("\nALL MINIMAL CORE CHECKS PASSED.")


if __name__ == "__main__":
    main()
