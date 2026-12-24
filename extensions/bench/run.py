"""Paired tests of contract strength and update behavior. Run with two clean release builds."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import csv
import ctypes
import json
from pathlib import Path
import statistics
import subprocess
import sys
import threading

import z3

from corpus import IDS, NAMES, build, digest, load, oracle, plans
from rules import CELL, GUARD, KINDS, envelope, partial, program

REVS = {
    "fixed": "202f3ccd9e57073dfb3f573bb36d549d4bbc0388",
    "parent": "1667abc365760b83792d3f6d20e8767a7ffc7217",
}
if not __debug__ or len(sys.argv) != 5:
    raise SystemExit("python run.py FIXED_CHECKOUT PARENT_CHECKOUT INPUT_DIR NEW_RESULT_DIR")
fixed, parent, source, out = [Path(x).resolve() for x in sys.argv[1:]]
for rev, path in zip(REVS.values(), (fixed, parent)):
    assert (
        subprocess.check_output(["git", "-C", path, "rev-parse", "HEAD"], text=True).strip() == rev
    )
    subprocess.run(
        ["git", "-C", path, "diff", "--exit-code", "HEAD", "--", "crates", "examples/minimal"],
        check=True,
    )
out.mkdir(parents=True, exist_ok=False)
gen = out / "generated"
gen.mkdir()
sys.dont_write_bytecode = True
sys.path.insert(0, str(fixed / "examples/minimal"))
import demo

libs = {
    key: root / "crates/target/release" / demo.LIBSMART.name
    for key, root in [("fixed", fixed), ("parent", parent)]
}
key = demo.Ed25519PrivateKey.generate()
pub = key.public_key().public_bytes(demo.Encoding.Raw, demo.PublicFormat.Raw).hex()
ptr, string = ctypes.c_void_p, ctypes.c_char_p
cap = ctypes.CFUNCTYPE(ptr, ptr, string, string)


def csvfile(name, records):
    with (out / name).open("w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=list(records[0]))
        w.writeheader()
        w.writerows(records)


def fixture(name, text):
    path = gen / (name + ".smart")
    path.write_text(text)
    return path


def spec(b):
    return dict(cell_id=CELL, kind=b["kind"], version=b["target_version"], mode="Global")


@contextmanager
def runtime(env, b, rev="fixed"):
    # Instances use the same Python binding. Only the selected Rust dynamic library changes.
    demo.LIBSMART = libs[rev]
    rt = demo.MinimalRuntime(pub)
    try:
        for name, args in [
            ("smart_activate_patch_set", [ptr, string]),
            ("smart_cell_statuses", [ptr]),
        ]:
            f = getattr(rt.lib, name)
            f.argtypes, f.restype = args, ptr
        rt.lib.smart_set_cap_callback.argtypes = [ptr, cap, ptr, ptr]
        rt.lib.smart_set_cap_callback.restype = None
        assert rt.call("smart_register_envelope", env[1]["envelope"])["ok"]
        assert rt.call("smart_stage_patch", b)["ok"]
        assert rt.call("smart_activate_patch", spec(b))["ok"]
        yield rt
    finally:
        rt.close()


def invoke(rt, x):
    r = rt.invoke(CELL, dict(zip(NAMES, x)))["result"]
    assert r["status"] == "ok", r
    return r["output"]["code"], r["version"], r["guard_versions"]


def admit(env, path):
    try:
        b = demo.admit_patch(key, env, path)
        assert b["attestation"]["smt_proved"]
        return b
    except ValueError as e:
        # Infrastructure problems, timeouts, and incomplete checks must not count as detections.
        if str(e).strip() != "Z3 rejected query (exit 0): sat":
            raise
        return None


def witness(env, path):
    q = demo.compile_source("compile-patch", env[0], path)["smt2"]
    s = z3.Solver()
    s.set(timeout=5000)
    s.from_string(q)
    assert s.check() == z3.sat
    m = s.model()
    return (
        tuple(m.eval(z3.Int("in_" + k), model_completion=True).as_long() for k in NAMES),
        m.eval(z3.Int("out_code")).as_long(),
    )


def compare():
    rowids, xs, matrix = load(source)
    assert all(x[4] != 10000 for x in xs)
    suites = {s: plans(source, s, xs) for s in ("cov", "rand-covsize")}
    env = {k: demo.load_envelope(fixture("env-" + k, envelope(k))) for k in KINDS}
    stats, checks, counterexamples, live = [], [], [], []
    cmetrics = {}
    for v in [0, *IDS]:
        binary = build(source, gen, v)
        c = oracle(binary, xs)
        if not v:
            ref, ref_binary = c, binary
        diff = [i for i, y in enumerate(c) if y != ref[i]]
        if v:
            assert [int(a != b) for a, b in zip(c, ref)] == matrix[v], v
        path = fixture(f"v{v}", program(v))
        approved = {k: admit(e, path) for k, e in env.items()}
        assert approved["range"] is not None
        partial_fail = {i for i, y in enumerate(c) if not partial(xs[i], y)}
        assert partial_fail.issubset(diff)
        assert not partial_fail or approved["partial"] is None
        assert not diff or approved["exact"] is None
        if v == 0:
            assert all(approved.values())
        for k in ("partial", "exact"):
            if approved[k]:
                with runtime(env[k], approved[k]) as rt:
                    assert all(invoke(rt, x) == (y, 1, []) for x, y in zip(xs, c))
        with runtime(env["range"], approved["range"]) as rt:
            for i, x in enumerate(xs):
                actual = invoke(rt, x)
                assert actual == (c[i], 1, []), (v, rowids[i], actual, c[i])
                checks.append(
                    dict(
                        variant=v,
                        row_id=rowids[i],
                        c=c[i],
                        smart=actual[0],
                        reference=ref[i],
                        archived_diff=matrix[v][i] if v else 0,
                        partial_fail=int(i in partial_fail),
                    )
                )
            # Replay a counterexample to each rejected contract through both C programs and the VM.
            for k, b in approved.items():
                if b is not None:
                    continue
                x, code = witness(env[k], path)
                y = oracle(binary, [x])[0]
                expected = oracle(ref_binary, [x])[0]
                assert code == y and invoke(rt, x) == (y, 1, []) and y != expected
                assert k == "exact" or not partial(x, y)
                counterexamples.append(
                    dict(
                        variant=v,
                        contract=k,
                        **dict(zip(NAMES, x)),
                        c=y,
                        smart=code,
                        reference=expected,
                        in_pool=int(x in xs),
                    )
                )
        stats.append(
            dict(
                variant=v,
                **{k: "admit" if b else "reject" for k, b in approved.items()},
                disagreements=len(diff),
                distinct_inputs=len(set(xs[i] for i in diff)),
                partial_violations=len(partial_fail),
                output_profile=digest(bytes(c)),
            )
        )
        if v:
            cmetrics[v] = (set(diff), partial_fail, approved["partial"] is None)
            seen = set()
            for i in diff:
                if xs[i] in seen:
                    continue
                seen.add(xs[i])
                live.append((v, rowids[i], xs[i], c[i], ref[i]))
        print(
            "C and SMART agree",
            v,
            len(diff),
            len(partial_fail),
            [k for k, b in approved.items() if b is None],
            flush=True,
        )
    csvfile("versions.csv", stats)
    csvfile("vectors.csv", checks)
    csvfile("witnesses.csv", counterexamples)
    # Stable numeric IDs refer to the unmodified test universe. Preserve duplicate identifiers
    # in vectors.csv, then retain the first row for a given (variant, input) in the live trials.
    csvfile("cases.csv", [dict(variant=v, row_id=i, old_c=a, new_c=b) for v, i, x, a, b in live])
    tests = []
    for family, group in suites.items():
        for index, (n, pos) in group.items():
            obs = set(pos)
            detects = {v for v, (bad, _, _) in cmetrics.items() if obs & bad}
            weak = {v for v, (_, fails, _) in cmetrics.items() if obs & fails}
            smt = {v for v, (_, _, rejected) in cmetrics.items() if rejected}
            tests.append(
                dict(
                    family=family,
                    suite=index,
                    original=n,
                    retained=len(pos),
                    partial_test=len(weak),
                    differential=len(detects),
                    combined=len(detects | smt),
                    test_ids=" ".join(map(str, sorted(detects))),
                    partial_ids=" ".join(map(str, sorted(weak))),
                )
            )
    csvfile("suites.csv", tests)
    summary = {
        "source_rows": 1608,
        "retained": len(xs),
        "unique_rows": len(set(xs)),
        "comparable_variants": len(IDS),
        "profiles": len(set(s["output_profile"] for s in stats[1:])),
        "all_comparisons": len(checks),
        "labeled_pairs": len(IDS) * len(xs),
        "discordant_rows": sum(s["disagreements"] for s in stats),
        "distinct_pairs": len(live),
        "rejected": {k: sum(s[k] == "reject" for s in stats) for k in KINDS},
        "pool_partial": sum(bool(s["partial_violations"]) for s in stats),
        "replayed": len(counterexamples),
        "partial_profiles": len(
            {s["output_profile"] for s in stats[1:] if s["partial"] == "reject"}
        ),
        "outside_pool": sum(not s["in_pool"] for s in counterexamples),
    }
    for family in suites:
        subset = [s for s in tests if s["family"] == family]
        summary[family] = {
            k: statistics.mean(s[k] for s in subset)
            for k in ("original", "retained", "partial_test", "differential", "combined")
        }
    print(summary, flush=True)
    return summary, live, env["range"]


def trial(pool, rev, env, old, new, g, x, order, schedule):
    # A enters its host read, the host publishes, B finishes, A resumes.
    entered, resume = threading.Event(), threading.Event()
    response = ctypes.create_string_buffer(b"0")

    @cap
    def pause(_, name, args):
        if name != b"kv.read" or json.loads(args) != ["bench/pause"]:
            return None
        if not entered.is_set():
            entered.set()
            if not resume.wait(15):
                return None
        return ctypes.addressof(response)

    with runtime(env, old, rev) as rt:
        rt.lib.smart_set_cap_callback(rt.h, pause, None, None)
        for b in (new, g):
            assert rt.call("smart_stage_patch", b)["ok"]
        serial = schedule == "serial"
        if serial:
            resume.set()
        before = pool.submit(invoke, rt, x)
        try:
            assert entered.wait(10)
            if serial:
                before.result(timeout=15)
            batch = [spec(new) if op == "I" else spec(g) for op in order]
            assert rt.call("smart_activate_patch_set", batch)["ok"]
            after = invoke(rt, x)
            assert before.done() == serial
        finally:
            resume.set()
        initial = before.result(timeout=15)
        stat = rt._take(rt.lib.smart_cell_statuses(rt.h))["cells"][CELL]
        stored = stat["committed_state"]["n"]
        probe = "none"
        if "G" in order:
            # Verify real guard behavior after sampling the counter. No corpus record has this rate.
            extra = dict(zip(NAMES, x))
            extra["rate"] = 10000
            result = rt.invoke(CELL, extra)["result"]
            probe = result["status"]
            assert probe == "ok" or (probe == "rejected" and result["error_code"] == "Probe")
            if probe == "rejected":
                assert (
                    rt._take(rt.lib.smart_cell_statuses(rt.h))["cells"][CELL]["committed_state"][
                        "n"
                    ]
                    == stored
                )
        return initial, after, stored, probe


def transitions(live, env):
    def bundle(label, text, prior=0):
        return demo.admit_patch(key, env, fixture(label, text), prior)

    guard = bundle("guard", GUARD)
    repaired = bundle("repair", program(0, 2, True), 1)
    old = {v: bundle(f"probe{v}", program(v, 1, True)) for v in IDS}
    results = []
    with ThreadPoolExecutor(max_workers=1) as pool:
        for schedule, rev in [(s, r) for s in ("overlap", "serial") for r in REVS]:
            for order in ("I", "IG", "GI"):
                group = []
                for v, i, x, wrong, right in live:
                    a, b, count, probe = trial(
                        pool, rev, env, old[v], repaired, guard, x, order, schedule
                    )
                    want_guard = [] if order == "I" else [1]
                    config_ok = a == (wrong, 1, []) and b == (right, 2, want_guard)
                    group.append(
                        dict(
                            schedule=schedule,
                            revision=rev,
                            order=order,
                            variant=v,
                            row_id=i,
                            old_expected=wrong,
                            new_expected=right,
                            a_code=a[0],
                            a_version=a[1],
                            a_guards=str(a[2]),
                            b_code=b[0],
                            b_version=b[1],
                            b_guards=str(b[2]),
                            config_ok=int(config_ok),
                            stored=count,
                            probe=probe,
                            passed=int(config_ok and count == 2 and probe != "ok"),
                        )
                    )
                results.extend(group)
                print(
                    schedule,
                    rev,
                    order,
                    len(group),
                    "passed",
                    sum(r["passed"] for r in group),
                    flush=True,
                )
    csvfile("transitions.csv", results)
    summary = {}
    for schedule, rev in [(s, r) for s in ("overlap", "serial") for r in REVS]:
        for order in ("I", "IG", "GI"):
            group = [
                r
                for r in results
                if r["schedule"] == schedule and r["revision"] == rev and r["order"] == order
            ]
            summary[schedule + "_" + rev + "_" + order] = dict(
                trials=len(group),
                complete=sum(r["passed"] for r in group),
                probe_rejected=sum(r["probe"] == "rejected" for r in group),
                config_ok=sum(r["config_ok"] for r in group),
                count_ok=sum(r["stored"] == 2 for r in group),
                output_ok=sum(
                    r["a_code"] == r["old_expected"] and r["b_code"] == r["new_expected"]
                    for r in group
                ),
            )
    return summary


summary, live, env = compare()
summary["updates"] = transitions(live, env)
(out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
versions = {
    name: subprocess.check_output(cmd, text=True).splitlines()[0]
    for name, cmd in [
        ("clang", ["clang", "--version"]),
        ("z3", ["z3", "--version"]),
        ("rustc", ["rustc", "--version"]),
    ]
}
versions.update(
    python=sys.version.split()[0],
    platform=sys.platform,
    checkouts=REVS,
    binary_sha256={k: digest(p.read_bytes()) for k, p in libs.items()},
    compiler_sha256=digest(demo.SMARTC.read_bytes()),
)
(out / "environment.json").write_text(json.dumps(versions, indent=2) + "\n")
print("Finished all measurements.")
