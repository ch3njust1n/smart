"""Connect an untrusted text proposer over JSON lines. The host owns policy and test cases."""

import argparse
import json
import sys
from time import perf_counter

from control import Case, EX, demo, install, propose, public, runtime


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--stdio", action="store_true", help="Read one JSON-encoded SMART source string per prompt"
    )
    args = parser.parse_args()
    env = demo.load_envelope(EX / "envelope.smart")
    sk = demo.Ed25519PrivateKey.generate()
    cell = env[1]["envelope"]["cell_id"]
    baseline = EX / "impl_v1.smart"
    request = dict(subtotal=10000, tier="Student", coupon=None)
    fixed = Case(request, dict(discount=1500))
    regular = [
        Case(dict(request, tier=k), dict(discount=n))
        for k, n in [("Free", 0), ("Pro", 1000), ("Enterprise", 2000)]
    ]
    fixtures = iter(["impl_bad_spec.smart", "impl_v2.smart"])
    attempts = 0

    def provider(notice):
        nonlocal attempts
        attempts += 1
        print(json.dumps(notice), flush=True)
        if args.stdio:
            line = sys.stdin.buffer.readline(400000)
            if not line.endswith(b"\n"):
                raise ValueError("Incomplete source response")
            return json.loads(line)
        return (EX / next(fixtures)).read_text()

    with runtime(public(sk), env) as rt:
        install(rt, demo.admit_patch(sk, env, baseline))
        signal = rt.invoke(cell, request)["result"]["signals"][0]
        started = perf_counter()
        bundle = propose(signal, provider, sk, env, baseline, preserve=regular, improve=[fixed])
        install(
            rt, bundle, {"Ensemble": {"require_irreversible_unanimity": True, "max_divergences": 1}}
        )
        result = rt.invoke(cell, request)["result"]
        if not fixed.matches(result) or result["version"] != bundle["target_version"]:
            raise ValueError("Live execution did not select the repair")
        print(
            json.dumps(
                dict(
                    attempts=attempts,
                    version=result["version"],
                    verdict=result["ensemble_verdict"],
                    elapsed_ms=round((perf_counter() - started) * 1000, 2),
                )
            ),
            flush=True,
        )


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError):
        sys.exit("Admission or activation failed")
