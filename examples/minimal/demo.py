#!/usr/bin/env python3
"""SMART pricing demo. Requires a release build, cryptography and z3 on PATH."""

import copy
import ctypes
import json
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


def compile_source(*args):
    p = subprocess.run([str(SMARTC), *args], capture_output=True, text=True)
    if p.returncode:
        raise ValueError((p.stderr or p.stdout).strip())
    return json.loads(p.stdout)


def load_envelope(path):
    return path, compile_source("compile-envelope", path)


def run_z3(query):
    return subprocess.run(["z3", "-in", "-T:5"], input=query, text=True,
                          capture_output=True, timeout=6)


def admit_patch(sk, envelope, patch_path, parent_ver=0):
    """Compile and verify here so the signer never accepts a caller-supplied verdict."""
    path, pinned = envelope
    compiled = compile_source("compile-patch", path, patch_path)
    if compiled["spec_hash"] != pinned["spec_hash"]:
        raise ValueError("Envelope changed during admission")
    env_ir = pinned["envelope"]
    ir_prog = compiled["program"]
    required = ir_prog["kind"] == "Implementation" and bool(env_ir["ensures"])
    if required:
        if not compiled.get("smt2"):
            raise ValueError("Missing required SMT query")
        try:
            result = run_z3(compiled["smt2"])
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise ValueError(f"Z3 unavailable or timed out: {exc}") from exc
        if result.returncode or result.stderr.strip() or result.stdout.strip() != "unsat":
            raise ValueError(f"Z3 rejected query (exit {result.returncode}): "
                             f"{result.stdout.strip()} {result.stderr.strip()}")
    att = {
        "verifier_id": "minimal-demo",
        "static_verified": True,
        "taint_verified": True,
        "smt_proved": required,
        "smt_obligations": ["ensures"] if required else [],
        "unit_tests_passed": 0,
        "property_fuzz_cases": 0,
        "genuine_replay_pass_rate_bps": 0,
        "adversarial_probes_contained": 0,
        "issued_at_ms": int(time.time() * 1000),
    }
    unsigned = {
        "bundle_version": 1,
        "cell_id": ir_prog["cell_id"],
        "target_version": ir_prog["version"],
        "parent_version": parent_ver,
        "spec_hash": compiled["spec_hash"],
        "kind": ir_prog["kind"],
        "target_kind": "smart-ir-v1",
        "isolation_tier": env_ir["min_tier"],
        "payload_sha256": compiled["payload_sha256"],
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


def main() -> None:
    if not SMARTC.exists() or not LIBSMART.exists():
        print("Build the Rust core first: (cd crates && cargo build --release)", file=sys.stderr)
        sys.exit(1)

    envelope = load_envelope(EX_DIR / "envelope.smart")
    env_ir = envelope[1]["envelope"]
    cell = env_ir["cell_id"]
    print(f"[1] Compiled envelope `{cell}`")

    sk = Ed25519PrivateKey.generate()
    pub_hex = sk.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw).hex()
    for step, name, reason in [(2, "taint", "TAINTED_CAPABILITY_ARG"),
                               (3, "spec", "Z3 rejected query (exit 0): sat")]:
        try:
            admit_patch(sk, envelope, EX_DIR / f"impl_bad_{name}.smart")
        except ValueError as exc:
            if reason not in str(exc):
                raise
            print(f"[{step}] Rejected invalid {name} fixture ({reason})")
        else:
            raise RuntimeError(f"Accepted invalid {name} fixture")

    b_v1 = admit_patch(sk, envelope, EX_DIR / "impl_v1.smart")
    b_v2 = admit_patch(sk, envelope, EX_DIR / "impl_v2.smart", parent_ver=1)
    b_g1 = admit_patch(sk, envelope, EX_DIR / "guard_v1.smart")
    print("[4] Z3 proved v1 and v2 queries unsat. Guard g1 passed static checks.")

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
    if not __debug__:
        sys.exit("The demo requires Python assertions. Run without -O.")
    try:
        main()
    except ValueError as exc:
        sys.exit(str(exc))
