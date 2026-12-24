"""Optional trusted replay gate. Inputs, expected values, activation and keys belong to the host."""

import ctypes
import json
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "examples/minimal"))
import demo

EX = demo.EX_DIR


def public(sk):
    return sk.public_key().public_bytes(demo.Encoding.Raw, demo.PublicFormat.Raw).hex()


def call(rt, name, value):
    reply = rt.call("smart_" + name, value)
    if not reply["ok"]:
        raise ValueError(reply["error"])
    return reply


def get(rt, name):
    fn = getattr(rt.lib, "smart_" + name)
    fn.argtypes, fn.restype = [ctypes.c_void_p], ctypes.c_void_p
    return rt._take(fn(rt.h))


def spec(bundle, mode="Global"):
    return dict(
        cell_id=bundle["cell_id"], kind=bundle["kind"], version=bundle["target_version"], mode=mode
    )


def install(rt, bundle, mode="Global"):
    call(rt, "stage_patch", bundle)
    call(rt, "activate_patch", spec(bundle, mode))


@contextmanager
def runtime(pk, env, kv=None):
    rt = demo.MinimalRuntime(pk)
    try:
        call(rt, "register_envelope", env[1]["envelope"])
        if kv is not None:
            call(rt, "seed_kv", kv)
        yield rt
    finally:
        rt.close()


@dataclass(frozen=True)
class Case:
    request: dict
    # For a normal response, compare the exact output and ordered effect intents.
    output: dict | None = None
    reject: str | None = None
    effects: tuple = ()

    def matches(self, result):
        if self.reject is not None:
            return (
                result["status"] == "rejected"
                and result["error_code"] == self.reject
                and not result["committed_effects"]
            )
        intents = tuple(
            (e["effect_name"], e["fields"], e["irreversible"]) for e in result["committed_effects"]
        )
        # Python equates booleans with 0/1. The JSON contract distinguishes them.
        return result["status"] == "ok" and json.dumps(
            [result["output"], intents], sort_keys=True, allow_nan=False
        ) == json.dumps([self.output, self.effects], sort_keys=True, allow_nan=False)


def admit(sk, env, baseline, proposal, *, preserve, improve, kv=None, recorded=False):
    """Check a single update to a trusted baseline in isolated VMs with no live callbacks.

    preserve and improve are ordered sequences of Case. The caller supplies the oracle.
    Both VMs start empty. No external effects are dispatched. The temporary key is not
    trusted by the deployment. Only the exact IR that passes replay gets a release signature.
    """
    preserve, improve = tuple(preserve), tuple(improve)
    if not preserve or not improve or any(c.reject is not None for c in preserve):
        raise ValueError("Need successful replay cases and independent utility cases")
    isolated = demo.Ed25519PrivateKey.generate()
    base = demo.admit_patch(isolated, env, baseline)
    if base["kind"] != "Implementation":
        raise ValueError("Expected an implementation baseline")
    candidate = demo.admit_patch(isolated, env, proposal, base["target_version"])
    if (
        candidate["kind"] == "Implementation"
        and candidate["target_version"] <= base["target_version"]
    ):
        raise ValueError("Expected a newer implementation")
    pk = public(isolated)
    with runtime(pk, env, kv) as a, runtime(pk, env, kv) as b:
        install(a, base)
        install(b, base)
        install(b, candidate)
        for i, c in enumerate(preserve + improve):
            old, new = (r.invoke(base["cell_id"], c.request)["result"] for r in (a, b))
            if (
                old["status"] not in ("ok", "rejected")
                or (c.reject is not None and old["status"] != "ok")
                or c.matches(old) != (i < len(preserve))
            ):
                raise ValueError("Invalid replay or utility baseline")
            if not c.matches(new):
                raise ValueError(
                    "Replay regression" if i < len(preserve) else "No verified utility"
                )
    att = candidate["attestation"]
    att.update(
        verifier_id="smart-replay-v1",
        genuine_replay_pass_rate_bps=10000 if recorded else 0,
        unit_tests_passed=len(preserve) + len(improve),
        adversarial_probes_contained=sum(c.reject is not None for c in improve),
    )
    view = {k: v for k, v in candidate.items() if k not in ("payload", "signature_hex")}
    data = json.dumps(view, separators=(",", ":"), ensure_ascii=False).encode()
    candidate["signature_hex"] = sk.sign(b"SMART-PATCH-V1\n" + data).hex()
    return candidate


def feedback(signal):
    """Explicit host allowlist for the two pricing signals. Never forward input or arbitrary text."""
    name = signal["signal_name"]
    fields = signal["fields"]
    if name == "UnhandledTier":
        size = fields["tier_len"]
    elif name == "InvalidCouponShape":
        size = fields["raw_len"]
    else:
        raise ValueError("Unknown signal")
    if type(size) is not int or size < 0:
        raise ValueError("Invalid shape")
    return dict(signal=name, length=min(size, 256))


def propose(signal, proposer, *args, attempts=2, **cases):
    """A proposer supplies SMART text only. Expose a coarse reason, never compiler or request text."""
    notice = feedback(signal)
    with TemporaryDirectory() as temp:
        path = Path(temp) / "proposal.smart"
        for _ in range(attempts):
            text = proposer(dict(notice))
            if not isinstance(text, str) or len(text.encode()) > 65536:
                raise ValueError("Invalid source size")
            path.write_text(text, encoding="utf-8")
            try:
                return admit(*args, path, **cases)
            except ValueError as exc:
                notice["feedback"] = {
                    "Replay regression": "regression",
                    "No verified utility": "utility",
                }.get(str(exc), "verification")
    raise ValueError("Proposal budget exhausted")
