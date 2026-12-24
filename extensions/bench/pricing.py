"""Pricing grid (1,624 inputs), in-flight callback overlap, and concurrent counter benchmarks.

Reproduces the Section 12.1 pricing grid (v1: 1,229/1,624, v2: 1,624/1,624, zero: 248/1,624)
and verifies in-flight RCU pinning plus serialized per-cell state across 8 concurrent workers.
"""

import ctypes
import json
import sys
import threading
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from itertools import product
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "examples" / "minimal"))
sys.dont_write_bytecode = True
import demo  # noqa: E402


def spec(cell, bundle):
    return dict(
        cell_id=cell, version=bundle["target_version"], kind=bundle["kind"], mode="Global"
    )


@contextmanager
def runtime(public, envelope):
    rt = demo.MinimalRuntime(public)
    ptr, string = ctypes.c_void_p, ctypes.c_char_p
    for name, argtypes in [
        ("smart_activate_patch_set", [ptr, string]),
        ("smart_cell_statuses", [ptr]),
    ]:
        fun = getattr(rt.lib, name)
        fun.argtypes, fun.restype = argtypes, ptr
    try:
        assert rt.call("smart_register_envelope", envelope[1]["envelope"])["ok"]
        assert rt.call("smart_seed_kv", {"coupons/SAVE10": 1000})["ok"]
        yield rt
    finally:
        rt.close()


def status(rt, cell):
    return rt._take(rt.lib.smart_cell_statuses(rt.h))["cells"][cell]


def install(rt, cell, bundle):
    assert rt.call("smart_stage_patch", bundle)["ok"]
    assert rt.call("smart_activate_patch", spec(cell, bundle))["ok"]


def pricing_grid(pk, public, envelope, cell, v1, v2):
    with TemporaryDirectory() as tmp:
        zero = Path(tmp) / "zero.smart"
        zero.write_text("impl payments.calculate_discount v3 { return { discount: 0 }; }\n")
        v3 = demo.admit_patch(pk, envelope, zero, 2)
    rates = {"Free": 0, "Pro": 10, "Student": 15, "Enterprise": 20}
    totals = [*range(200), 9999, 10000, 10_000_000]
    for bundle in (v1, v2, v3):
        with runtime(public, envelope) as rt:
            install(rt, cell, bundle)
            assert bundle["attestation"]["smt_proved"]
            bounded = agree = cases = 0
            for amount, tier, coupon in product(totals, rates, (None, "SAVE10")):
                value = dict(subtotal=amount, tier=tier, coupon=coupon)
                result = rt.invoke(cell, value)["result"]
                assert result["status"] == "ok"
                discount = result["output"]["discount"]
                bounded += int(0 <= discount <= amount)
                agree += int(discount == amount * (rates[tier] + (10 if coupon else 0)) // 100)
                cases += 1
            assert bounded == cases == 1624
            expected = {1: 1229, 2: 1624, 3: 248}[bundle["target_version"]]
            assert agree == expected, f"v{bundle['target_version']}: {agree} != {expected}"
            print(
                f"v{bundle['target_version']}  cases={cases}  in_bounds={bounded}  "
                f"matches_target={agree}  mismatches={cases - agree}"
            )


def in_flight(public, envelope, cell, v1, v2, g1):
    entered, resume = threading.Event(), threading.Event()
    ptr, string = ctypes.c_void_p, ctypes.c_char_p
    cap = ctypes.CFUNCTYPE(ptr, ptr, string, string)
    buffer = ctypes.create_string_buffer(b"1000")

    @cap
    def lookup(_, name, args):
        if name != b"kv.read" or json.loads(args) != ["coupons/SAVE10"]:
            return None
        if not entered.is_set():
            entered.set()
            if not resume.wait(10):
                return None
        return ctypes.addressof(buffer)

    payload = dict(subtotal=10_000, tier="Student", coupon="SAVE10")
    with runtime(public, envelope) as rt, ThreadPoolExecutor(max_workers=1) as pool:
        rt.lib.smart_set_cap_callback.argtypes = [ptr, cap, ptr, ptr]
        rt.lib.smart_set_cap_callback.restype = None
        rt.lib.smart_set_cap_callback(rt.h, lookup, None, None)
        install(rt, cell, v1)
        for b in (v2, g1):
            assert rt.call("smart_stage_patch", b)["ok"]
        old = pool.submit(rt.invoke, cell, payload)
        try:
            assert entered.wait(10)
            assert rt.call("smart_activate_patch_set", [spec(cell, v2), spec(cell, g1)])["ok"]
            new = rt.invoke(cell, payload)["result"]
        finally:
            resume.set()
        previous = old.result(timeout=10)["result"]
        for r, expected in [(previous, (1, [], 1000)), (new, (2, [1], 2500))]:
            actual = (r["version"], r["guard_versions"], r["output"]["discount"])
            assert r["status"] == "ok" and actual == expected, r
            print("version, guards, discount", actual)
        assert status(rt, cell)["committed_state"]["invocations"] == 2
        print("completed during pause: v2; completed after resume: v1; count=2")


def counter(public, envelope, cell, v1, v2):
    for workers in (1, 8):
        with runtime(public, envelope) as rt:
            install(rt, cell, v1)
            install(rt, cell, v2)
            gate = threading.Barrier(workers, timeout=10)

            def run(_):
                gate.wait()
                for _ in range(200):
                    value = dict(subtotal=10000, tier="Student", coupon=None)
                    result = rt.invoke(cell, value)["result"]
                    assert result["status"] == "ok" and result["output"]["discount"] == 1500

            with ThreadPoolExecutor(max_workers=workers) as pool:
                list(pool.map(run, range(workers)))
            actual = status(rt, cell)["committed_state"]["invocations"]
            assert actual == workers * 200
            print(f"workers={workers}  successful={workers * 200}  stored={actual}")


def main():
    if not __debug__:
        raise SystemExit("Run without Python -O so assertions stay active")
    ex = ROOT / "examples" / "minimal"
    envelope = demo.load_envelope(ex / "envelope.smart")
    cell = envelope[1]["envelope"]["cell_id"]
    pk = demo.Ed25519PrivateKey.generate()
    public = pk.public_key().public_bytes(demo.Encoding.Raw, demo.PublicFormat.Raw).hex()
    v1 = demo.admit_patch(pk, envelope, ex / "impl_v1.smart")
    v2 = demo.admit_patch(pk, envelope, ex / "impl_v2.smart", 1)
    g1 = demo.admit_patch(pk, envelope, ex / "guard_v1.smart")

    pricing_grid(pk, public, envelope, cell, v1, v2)
    in_flight(public, envelope, cell, v1, v2, g1)
    counter(public, envelope, cell, v1, v2)


if __name__ == "__main__":
    main()
