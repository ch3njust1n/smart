"""Admission tests for a release build. No network or signing credentials needed."""
import os
import subprocess
import unittest
from unittest.mock import Mock, patch

import demo


class AdmissionTests(unittest.TestCase):
    def setUp(self):
        self.key = Mock()
        self.key.sign.return_value = bytes(64)
        self.envelope = demo.load_envelope(demo.EX_DIR / "envelope.smart")

    def admit(self, name="impl_v1.smart"):
        return demo.admit_patch(self.key, self.envelope, demo.EX_DIR / name)

    def test_missing_solver_never_signs(self):
        with patch.dict(os.environ, PATH=""), self.assertRaisesRegex(ValueError, "Z3"):
            self.admit()
        self.key.sign.assert_not_called()

    def test_only_clean_unsat_signs(self):
        for code, out, err in [(0, "sat", ""), (0, "unknown", ""), (0, "", ""),
                               (0, "unsat\nerror", ""), (1, "unsat", ""), (0, "unsat", "error")]:
            with self.subTest(out=out, code=code, err=err):
                result = subprocess.CompletedProcess([], code, out, err)
                with patch.object(demo, "run_z3", return_value=result), self.assertRaises(ValueError):
                    self.admit()
        with patch.object(demo, "run_z3", side_effect=subprocess.TimeoutExpired("z3", 5)):
            with self.assertRaises(ValueError):
                self.admit()
        self.key.sign.assert_not_called()

    def test_required_query_and_negative_fixtures(self):
        cases = {
            "impl_bad_spec.smart": "Z3 rejected query .*: sat",
            "impl_bad_taint.smart": "TAINTED_CAPABILITY_ARG",
            "impl_bad_fuel.smart": "smt_lowering",
        }
        for name, reason in cases.items():
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, reason):
                self.admit(name)
        self.key.sign.assert_not_called()

    def test_missing_query_is_not_a_guard(self):
        path, _ = self.envelope
        compiled = demo.compile_source("compile-patch", path, demo.EX_DIR / "impl_v1.smart")
        compiled["smt2"] = None
        with patch.object(demo, "compile_source", return_value=compiled):
            with self.assertRaisesRegex(ValueError, "Missing required SMT"):
                self.admit()
        self.key.sign.assert_not_called()

    def test_claims_follow_the_checks(self):
        att = self.admit()["attestation"]
        self.assertTrue(att["smt_proved"])
        self.assertEqual(att["unit_tests_passed"], 0)
        self.assertEqual(att["genuine_replay_pass_rate_bps"], 0)
        with patch.dict(os.environ, PATH=""):
            guard = self.admit("guard_v1.smart")["attestation"]
        self.assertFalse(guard["smt_proved"])
        self.assertEqual(guard["smt_obligations"], [])
