"""Local latency benchmark for release builds (Section 9.2 / Table 6).

Measures 15 randomized blocks x 200 calls (3,000 samples each) for Global, Shadow,
Ensemble, and Activate operations through Python ctypes, plus 15 Compile/Solve/Sign runs.

Usage:
    python extensions/bench/timing.py [output_csv]
"""

import csv
import random
import statistics
import sys
from pathlib import Path
from time import perf_counter_ns

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "extensions"))
from control import EX, call, demo, install, public, runtime, spec  # noqa: E402


def main():
    out_csv = Path(sys.argv[1]) if len(sys.argv) > 1 else None
    env = demo.load_envelope(EX / "envelope.smart")
    sk = demo.Ed25519PrivateKey.generate()
    pk = public(sk)
    v1, v2 = (demo.admit_patch(sk, env, EX / f"impl_v{i}.smart") for i in (1, 2))
    price = dict(subtotal=10000, tier="Pro", coupon=None)
    cid = env[1]["envelope"]["cell_id"]
    modes = {
        "global": "Global",
        "shadow": "Shadow",
        "ensemble": {
            "Ensemble": {"require_irreversible_unanimity": True, "max_divergences": 1}
        },
    }
    rng = random.Random(116)
    results = []

    def measure(op, block, i, fn, *args):
        start = perf_counter_ns()
        r = fn(*args)
        results.append((op, block, i, perf_counter_ns() - start))
        return r

    for block in range(15):
        order = list(modes)
        rng.shuffle(order)
        for mode in order:
            with runtime(pk, env) as rt:
                install(rt, v1)
                install(rt, v2, modes[mode])
                for _ in range(50):
                    rt.invoke(cid, price)
                for i in range(200):
                    r = measure(mode, block, i, rt.invoke, cid, price)["result"]
                    assert r["status"] == "ok" and r["output"]["discount"] == 1000
                    if mode == "shadow":
                        assert r["shadow_ran"]
                    if mode == "ensemble":
                        assert r["ensemble_verdict"] == "consensus_agreed"
        with runtime(pk, env) as rt:
            install(rt, v1)
            call(rt, "stage_patch", v2)
            for i in range(200):
                measure("activation", block, i, call, rt, "activate_patch", spec(v1 if i % 2 else v2))
        measure("admission", block, 0, demo.admit_patch, sk, env, EX / "impl_v2.smart", 1)

    if out_csv is not None:
        out_csv.parent.mkdir(parents=True, exist_ok=True)
        with out_csv.open("w", newline="", encoding="utf-8") as f:
            w = csv.writer(f)
            w.writerow(["operation", "block", "index", "ns"])
            w.writerows(results)

    for op in [*modes, "activation", "admission"]:
        a = sorted(r[3] for r in results if r[0] == op)
        p50 = statistics.median(a) / 1000
        p95 = a[(95 * len(a) + 99) // 100 - 1] / 1000
        print(f"{op:12s} n={len(a):4d}  median={p50:8.3f} us  p95={p95:8.3f} us")


if __name__ == "__main__":
    main()
