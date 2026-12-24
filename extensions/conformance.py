"""Build and compare eight clients using the same signed fixtures. No external services."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from control import EX, demo, public, spec
from test_control import ORDER, PRICE, ENSEMBLE, intent_files

ROOT = Path(__file__).resolve().parent
HOSTS = ROOT / "hosts"
LIB = demo.LIBSMART
INC = ROOT.parent / "crates/smart-cabi/include"


def stream(temp):
    sk = demo.Ed25519PrivateKey.generate()
    env = demo.load_envelope(EX / "envelope.smart")
    v1, v2, g = [
        demo.admit_patch(sk, env, EX / (n + ".smart")) for n in ("impl_v1", "impl_v2", "guard_v1")
    ]
    bad = dict(v2, signature_hex="00" * 64)
    ledger, paths = intent_files(temp)
    a, b = [demo.admit_patch(sk, ledger, p) for p in paths[:2]]
    commands = [
        ("R", env[1]["envelope"]),
        ("S", v1),
        ("A", spec(v1)),
        ("I", PRICE, ORDER),
        ("S", bad),
        ("S", v1),
        ("S", v2),
        ("A", spec(v2)),
        ("I", PRICE, ORDER),
        ("S", g),
        ("A", spec(g)),
        ("I", PRICE, dict(ORDER, coupon="☃")),
        ("I", PRICE, ORDER),
        ("R", ledger[1]["envelope"]),
        ("S", a),
        ("A", spec(a)),
        ("S", b),
        ("A", spec(b, ENSEMBLE)),
        ("I", "bench.reserve", {"n": 12}),
        ("I", "bench.reserve", {"n": 12}),
    ]

    def field(a):
        return a if isinstance(a, str) else json.dumps(a, separators=(",", ":"))

    return public(sk) + "\n" + "".join("\t".join(map(field, row)) + "\n" for row in commands)


def check(rows):
    assert len(rows) == 20
    assert [i for i, r in enumerate(rows) if not r["ok"]] == [4, 5], rows
    assert "SIGNATURE_INVALID" in rows[4]["error"] and "NON_MONOTONIC" in rows[5]["error"]
    for i, v, d in [(3, 1, 0), (8, 2, 1500), (12, 2, 1500)]:
        r = rows[i]["result"]
        assert (r["status"], r["version"], r["output"]["discount"]) == ("ok", v, d)
    assert rows[11]["result"]["error_code"] == "CanonicalError.InvalidInput"
    assert rows[12]["result"]["guard_versions"] == [1]
    first, next_call = [r["result"] for r in rows[18:]]
    assert first["rolled_back"] and first["error_code"] == "IRREVERSIBLE_EFFECT_DISAGREEMENT"
    assert next_call["version"] == 1 and next_call["ensemble_verdict"] is None
    for r in [first, next_call]:
        assert r["output"] == {"reserved": 12} and len(r["committed_effects"]) == 1
        assert r["committed_effects"][0]["fields"] == {"recipient": "primary", "amount": 12}
    return [r["result"] for r in rows if "result" in r]


def clients(tmp):
    build = ["cargo", "build", "--release", "--locked", "--manifest-path", ROOT / "wasm/Cargo.toml"]
    subprocess.run([*build, "--target", "wasm32-unknown-unknown"], check=True)
    subprocess.run([*build, "--example", "rust-host"], check=True)
    yield "Rust", [ROOT / "wasm/target/release/examples/rust-host"]
    for lang, cc, flag in [("C11", "cc", "c"), ("C++17", "c++", "c++")]:
        exe = tmp / lang
        subprocess.run(
            [
                cc,
                "-std=" + lang.lower(),
                "-Werror",
                "-I",
                INC,
                "-x",
                flag,
                HOSTS / "native.c",
                "-L",
                LIB.parent,
                "-lsmart",
                "-Wl,-rpath," + str(LIB.parent),
                "-o",
                exe,
            ],
            check=True,
        )
        yield lang, [exe]
    yield "Python", [sys.executable, HOSTS / "host.py"]
    yield "Ruby", ["ruby", HOSTS / "host.rb", LIB]
    yield "JavaScript", [
        "node",
        "--expose-gc",
        HOSTS / "host.mjs",
        ROOT / "wasm/target/wasm32-unknown-unknown/release/smart_kernel.wasm",
    ]
    yield "Java", [
        "java",
        "--enable-preview",
        "--source",
        "21",
        "--enable-native-access=ALL-UNNAMED",
        HOSTS / "Host.java",
        LIB,
    ]
    env = dict(
        os.environ,
        CGO_ENABLED="1",
        GOEXPERIMENT="cgocheck2",
        CGO_CFLAGS=f'"-I{INC}"',
        CGO_LDFLAGS=f'"-L{LIB.parent}" -lsmart "-Wl,-rpath,{LIB.parent}"',
    )
    subprocess.run(["go", "build", "-o", tmp / "go-host", HOSTS / "host.go"], env=env, check=True)
    yield "Go", [tmp / "go-host"]


if __name__ == "__main__":
    if not __debug__:
        sys.exit("Re-enable Python assertions")
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        data = stream(tmp)
        expected = None
        print("Shared fixture SHA-256", hashlib.sha256(data.encode()).hexdigest(), flush=True)
        for name, cmd in clients(tmp):
            raw = subprocess.check_output(cmd, input=data, text=True, timeout=60)
            got = check([json.loads(line) for line in raw.splitlines()])
            if expected is None:
                expected = got
            assert expected == got, name
            print(name, "PASS", len(got), "matching invocation records", flush=True)
