"""Fault injection against local release builds. No model, network, or deployment key."""

import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from tempfile import TemporaryDirectory
from pathlib import Path

from control import call, demo, EX, get, install, public, runtime, spec
from test_control import ORDER, PRICE


class LocalFaults(unittest.TestCase):
    def setUp(self):
        self.sk = demo.Ed25519PrivateKey.generate()
        self.pk = public(self.sk)
        self.env = demo.load_envelope(EX / "envelope.smart")
        self.old, self.new = [
            demo.admit_patch(self.sk, self.env, EX / f"impl_v{i}.smart") for i in (1, 2)
        ]

    def test_500_publications_with_12_readers(self):
        with runtime(self.pk, self.env) as rt:
            install(rt, self.old)
            call(rt, "stage_patch", self.new)
            barrier = threading.Barrier(13, timeout=20)

            def read():
                barrier.wait()
                for _ in range(100):
                    r = rt.invoke(PRICE, ORDER)["result"]
                    self.assertEqual(r["status"], "ok")
                    self.assertIn((r["version"], r["output"]["discount"]), [(1, 0), (2, 1500)])

            with ThreadPoolExecutor(max_workers=12) as pool:
                workers = [pool.submit(read) for _ in range(12)]
                barrier.wait()
                for i in range(500):
                    call(rt, "activate_patch", spec(self.old if i % 2 else self.new))
                for worker in workers:
                    worker.result()
            self.assertEqual(
                get(rt, "cell_statuses")["cells"][PRICE]["committed_state"]["invocations"], 1200
            )

    def test_200_invalid_or_replayed_bundles(self):
        with TemporaryDirectory() as folder:
            p = Path(folder) / "other.smart"
            p.write_text((EX / "envelope.smart").read_text().replace("50000", "49999"))
            wrong = demo.admit_patch(self.sk, demo.load_envelope(p), EX / "impl_v2.smart")
        rogue = demo.admit_patch(demo.Ed25519PrivateKey.generate(), self.env, EX / "impl_v2.smart")
        with runtime(self.pk, self.env) as rt:
            install(rt, self.old)
            for _ in range(50):
                for b in (dict(self.new, signature_hex="00" * 64), self.old, wrong, rogue):
                    self.assertFalse(rt.call("smart_stage_patch", b)["ok"])
                    self.assertEqual(rt.invoke(PRICE, ORDER)["result"]["version"], 1)
            install(rt, self.new)
            self.assertEqual(rt.invoke(PRICE, ORDER)["result"]["version"], 2)

    def test_offline_rollback_unproved_loop_fixture(self):
        # No postconditions on this test-only contract. The release signer refuses loops
        # on contracts with proof obligations. This case isolates dynamic metering.
        with TemporaryDirectory() as folder:
            p = Path(folder) / "metering.smart"
            p.write_text(
                "\n".join(
                    x
                    for x in (EX / "envelope.smart").read_text().splitlines()
                    if not x.strip().startswith("ensures ")
                )
            )
            env = demo.load_envelope(p)
            good, bad = [
                demo.admit_patch(self.sk, env, EX / f"impl_{name}.smart")
                for name in ("v2", "bad_fuel")
            ]
        self.assertFalse(bad["attestation"]["smt_proved"])
        with runtime(self.pk, env) as rt:
            install(rt, good)
            install(rt, bad)
            # The runtime now has no link to a compiler or signing service.
            result = rt.invoke(PRICE, ORDER)["result"]
            self.assertEqual(
                (result["status"], result["version"], result["rolled_back"]), ("fallback", 2, True)
            )
            for _ in range(1000):
                self.assertEqual(rt.invoke(PRICE, ORDER)["result"]["output"]["discount"], 1500)
            self.assertEqual(
                get(rt, "cell_statuses")["cells"][PRICE]["committed_state"]["invocations"], 1001
            )
