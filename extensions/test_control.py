import unittest
from tempfile import TemporaryDirectory
from unittest.mock import Mock

from control import Case, EX, Path, admit, demo, feedback, get, install, propose, public, runtime

PRICE = "payments.calculate_discount"
ORDER = dict(tier="Student", coupon=None, subtotal=10000)
REGULAR = Case(dict(ORDER, tier="Pro"), dict(discount=1000))
UPDATE = Case(ORDER, dict(discount=1500))
BLOCK = Case(dict(ORDER, coupon="☃"), reject="CanonicalError.InvalidInput")
ENSEMBLE = {"Ensemble": {"require_irreversible_unanimity": True, "max_divergences": 1}}


def intent_files(root):
    e = root / "contract.smart"
    e.write_text(
        """envelope bench.reserve {
        in { n: i64 } out { reserved: i64 }
        effects { ledger(irreversible, clean: ["recipient", "amount"]) }
        requires in.n >= 0
        ensures out.reserved >= 0 && out.reserved <= in.n
        fallback { reserved: 0 }
    }"""
    )
    paths = []
    for v, name in [(1, "primary"), (2, "alternative"), (3, "primary")]:
        p = root / f"reserve{v}.smart"
        p.write_text(
            f"""impl bench.reserve v{v} {{
          state.set("selected", {v});
          irreversible effect ledger {{ recipient: "{name}", amount: in.n }};
          return {{ reserved: in.n }};
        }}"""
        )
        paths.append(p)
    return demo.load_envelope(e), paths


class ControlTests(unittest.TestCase):
    def setUp(self):
        self.key = demo.Ed25519PrivateKey.generate()
        self.pk = public(self.key)
        self.env = demo.load_envelope(EX / "envelope.smart")
        self.v1 = EX / "impl_v1.smart"
        self.v2 = EX / "impl_v2.smart"

    def test_no_deployment_signature_on_failure(self):
        key = Mock()
        for preserve, improve, proposal in [
            ([], [UPDATE], self.v2),
            ([REGULAR], [], self.v2),
            ([REGULAR], [REGULAR], self.v2),
            ([REGULAR], [BLOCK], self.v2),
            ([REGULAR], [UPDATE], EX / "impl_bad_spec.smart"),
            ([Case(ORDER, dict(discount=0))], [UPDATE], self.v2),
        ]:
            with self.assertRaises(ValueError):
                admit(key, self.env, self.v1, proposal, preserve=preserve, improve=improve)
        key.sign.assert_not_called()

    def test_guard_requires_utility_and_no_false_positives(self):
        with TemporaryDirectory() as d:
            bad = Path(d) / "block.smart"
            bad.write_text(
                'guard payments.calculate_discount g1 { reject "CanonicalError.InvalidInput"; }'
            )
            with self.assertRaisesRegex(ValueError, "Replay regression"):
                admit(self.key, self.env, self.v2, bad, preserve=[UPDATE], improve=[BLOCK])
        approved = admit(
            self.key, self.env, self.v2, EX / "guard_v1.smart", preserve=[UPDATE], improve=[BLOCK]
        )
        self.assertFalse(approved["attestation"]["smt_proved"])
        with runtime(self.pk, self.env) as rt:
            install(rt, demo.admit_patch(self.key, self.env, self.v2))
            install(rt, approved)
            self.assertTrue(BLOCK.matches(rt.invoke(PRICE, BLOCK.request)["result"]))

    def test_signal_proposal_replay_and_live_adaptation(self):
        seen = []

        def proposer(notice):
            seen.append(notice)
            return (EX / "impl_bad_spec.smart" if len(seen) == 1 else self.v2).read_text()

        with runtime(self.pk, self.env) as rt:
            install(rt, demo.admit_patch(self.key, self.env, self.v1))
            signal = rt.invoke(PRICE, ORDER)["result"]["signals"][0]
            signal["fields"]["char_class"] = "untrusted text"
            b = propose(
                signal, proposer, self.key, self.env, self.v1, preserve=[REGULAR], improve=[UPDATE]
            )
            self.assertEqual(
                seen,
                [
                    dict(signal="UnhandledTier", length=7),
                    dict(signal="UnhandledTier", length=7, feedback="verification"),
                ],
            )
            self.assertEqual(b["attestation"]["unit_tests_passed"], 2)
            install(rt, b, ENSEMBLE)
            r = rt.invoke(PRICE, ORDER)["result"]
            self.assertTrue(UPDATE.matches(r))
            self.assertEqual(r["ensemble_verdict"], "authorized_frontier")
            self.assertEqual(
                rt.invoke(PRICE, REGULAR.request)["result"]["ensemble_verdict"], "consensus_agreed"
            )

    def test_bad_feedback_and_bounded_attempts(self):
        for s in [
            dict(signal_name="arbitrary", fields={}),
            dict(signal_name="UnhandledTier", fields={"tier_len": "untrusted"}),
        ]:
            with self.assertRaises(ValueError):
                feedback(s)
        provider = Mock(return_value="invalid")
        with self.assertRaisesRegex(ValueError, "budget exhausted"):
            propose(
                dict(signal_name="UnhandledTier", fields={"tier_len": 5}),
                provider,
                self.key,
                self.env,
                self.v1,
                preserve=[REGULAR],
                improve=[UPDATE],
            )
        self.assertEqual(provider.call_count, 2)

    def test_effect_arbitration_discards_candidate_state_and_quarantines(self):
        with TemporaryDirectory() as d:
            env, paths = intent_files(Path(d))
            bundles = [demo.admit_patch(self.key, env, p) for p in paths]
            with runtime(self.pk, env) as rt:
                install(rt, bundles[0])
                install(rt, bundles[1], ENSEMBLE)

                def invoke():
                    return rt.invoke("bench.reserve", {"n": 12})["result"]

                r = invoke()
                self.assertEqual(r["error_code"], "IRREVERSIBLE_EFFECT_DISAGREEMENT")
                self.assertTrue(r["rolled_back"])
                self.assertEqual(
                    r["committed_effects"][0]["fields"], dict(recipient="primary", amount=12)
                )
                self.assertEqual(
                    get(rt, "cell_statuses")["cells"]["bench.reserve"]["committed_state"],
                    {"selected": 1},
                )
                self.assertEqual(invoke()["version"], 1)
                install(rt, bundles[2], ENSEMBLE)
                self.assertEqual(invoke()["version"], 3)
                self.assertEqual(
                    get(rt, "cell_statuses")["cells"]["bench.reserve"]["committed_state"],
                    {"selected": 3},
                )

    def test_replay_checks_intents_and_json_types(self):
        r = {"status": "ok", "output": {"n": 1}, "committed_effects": []}
        self.assertFalse(Case({}, {"n": True}).matches(r))
        with TemporaryDirectory() as d:
            env, paths = intent_files(Path(d))
            c = Case(
                {"n": 12},
                {"reserved": 12},
                effects=(("ledger", dict(recipient="primary", amount=12), True),),
            )
            key = Mock()
            with self.assertRaisesRegex(ValueError, "Replay regression"):
                admit(key, env, paths[0], paths[1], preserve=[c], improve=[c])
            key.sign.assert_not_called()

    def test_adapt_stdio_protocol_with_external_provider(self):
        import json
        import subprocess
        import sys

        root = EX.parents[1]
        proc = subprocess.Popen(
            [sys.executable, str(root / "extensions" / "adapt.py"), "--stdio"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            cwd=str(root),
        )
        assert proc.stdin is not None and proc.stdout is not None
        notices = []
        final = None
        proposals = [
            (EX / "impl_bad_spec.smart").read_text(),
            (EX / "impl_v2.smart").read_text(),
        ]
        try:
            for line in proc.stdout:
                msg = json.loads(line)
                if "verdict" in msg:
                    final = msg
                    break
                notices.append(msg)
                proc.stdin.write(json.dumps(proposals.pop(0)) + "\n")
                proc.stdin.flush()
        finally:
            proc.stdin.close()
            proc.stdout.close()
            rc = proc.wait(timeout=30)
        self.assertEqual(rc, 0)
        self.assertEqual(len(notices), 2)
        self.assertEqual(notices[0]["signal"], "UnhandledTier")
        self.assertEqual(notices[1]["feedback"], "verification")
        self.assertIsNotNone(final)
        self.assertEqual((final["attempts"], final["version"], final["verdict"]), (2, 2, "authorized_frontier"))
