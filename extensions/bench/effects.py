"""New experiments derived from the C-labeled TCAS inputs. All effects stay in memory."""

import csv
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from corpus import IDS, NAMES, load
from rules import CELL, program, envelope

if not __debug__ or len(sys.argv) != 4:
    raise SystemExit("python effects.py EXTENDED_CHECKOUT INPUT_DIR RUN_DIR")
root, src, out = map(lambda s: Path(s).resolve(), sys.argv[1:])
sys.path.insert(0, str(root / "extensions"))
from control import demo, Case, admit, public, runtime, install, get

idx, xs, matrix = load(src)
with (out / "vectors.csv").open() as f:
    lookup = {(int(r["variant"]), int(r["row_id"])): int(r["c"]) for r in csv.DictReader(f)}
key = demo.Ed25519PrivateKey.generate()
pk = public(key)
events = []
decisions = []


def prepare(name, s):
    path = folder / (name + ".smart")
    path.write_text(s)
    return path


def instrument(v, n):
    # Same return value in both strands. Only the effect payload depends on the program.
    return program(v, n).replace(
        "return { code: code };",
        'state.set("winner", ' + str(n) + ");\n"
        "irreversible effect record { decision: code };\n"
        "return { acknowledged: 1 };",
    )


with TemporaryDirectory() as tmp:
    folder = Path(tmp)
    normal = demo.load_envelope(prepare("range", envelope("range")))
    effect_text = envelope("range").replace("out { code: i64 }", "out { acknowledged: i64 }")
    effect_text = effect_text.replace(
        'caps { kv.read("bench/") }', 'effects { record(irreversible, clean: ["decision"]) }'
    )
    effect_text = effect_text.replace("out.code >= 0 && out.code <= 2", "out.acknowledged == 1")
    effect_text = effect_text.replace("fallback { code: 0 }", "fallback { acknowledged: 0 }")
    env = demo.load_envelope(prepare("intent", effect_text))
    repair = prepare("fixed", program(0, 2))
    baseline = demo.admit_patch(key, env, prepare("ref", instrument(0, 1)))
    for v in IDS:
        initial = prepare("source", program(v, 1))
        cases = [Case(dict(zip(NAMES, x)), dict(code=lookup[0, i])) for i, x in zip(idx, xs)]
        keep = [c for c, f in zip(cases, matrix[v]) if not f]
        change = [c for c, f in zip(cases, matrix[v]) if f]
        assert keep and change
        # The three proposals are controls. No model generated or learned these answers.
        same = prepare("unchanged", program(v, 2))
        # This candidate fixes every prior failure, but alters one previously passing input.
        first = keep[0]
        cond = " && ".join(f"in.{k} == {n}" for k, n in first.request.items())
        altered = prepare(
            "regression",
            program(0, 2).replace(
                "return { code: code };",
                f'if {cond} {{ code = {(first.output["code"]+1)%3}; }}\nreturn {{ code: code }};',
            ),
        )
        for label, path, expected in [
            ("reference", repair, "release"),
            ("unchanged", same, "No verified utility"),
            ("regression", altered, "Replay regression"),
        ]:
            try:
                bundle = admit(key, normal, initial, path, preserve=keep, improve=change)
                with runtime(pk, normal) as rt:
                    install(rt, bundle)
                    assert change[0].matches(rt.invoke(CELL, change[0].request)["result"])
                result = "release"
            except ValueError as e:
                result = str(e)
            assert result == expected, (v, result, expected)
            decisions.append(
                dict(
                    variant=v,
                    proposal=label,
                    preserve=len(keep),
                    improve=len(change),
                    decision=result,
                )
            )
        proposed = demo.admit_patch(key, env, prepare("candidate", instrument(v, 2)), 1)
        for require in [True, False]:
            # A high divergence limit keeps the same pair in play across the whole vector.
            mode = {
                "Ensemble": {"require_irreversible_unanimity": require, "max_divergences": 2000}
            }
            with runtime(pk, env) as rt:
                install(rt, baseline)
                install(rt, proposed, mode)
                for i, x, disagree in zip(idx, xs, matrix[v]):
                    r = rt.invoke(CELL, dict(zip(NAMES, x)))["result"]
                    assert r["output"] == {"acknowledged": 1} and not r["rolled_back"]
                    winner = 1 if require and disagree else 2
                    expected = "so_deopt" if winner == 1 else "ok"
                    assert (r["status"], r["version"]) == (expected, winner)
                    if winner == 1:
                        assert r["error_code"] == "IRREVERSIBLE_EFFECT_DISAGREEMENT"
                    (intent,) = r["committed_effects"]
                    code = intent["fields"]["decision"]
                    assert intent["irreversible"] and intent["version"] == winner
                    assert code == lookup[0 if winner == 1 else v, i]
                    stored = get(rt, "cell_statuses")["cells"][CELL]["committed_state"]["winner"]
                    assert stored == winner
                    events.append(
                        dict(
                            variant=v,
                            row_id=i,
                            require=int(require),
                            stored=stored,
                            selected=r["version"],
                            intent=code,
                            expected=lookup[0, i],
                            correct=int(code == lookup[0, i]),
                        )
                    )
        print("checked", v, len(change), flush=True)
for name, rows in [("effects", events), ("gate", decisions)]:
    with (out / (name + ".csv")).open("w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=list(rows[0]))
        w.writeheader()
        w.writerows(rows)
for b in [0, 1]:
    values = [s for s in events if s["require"] == b]
    print("Unanimity", b, "correct", sum(s["correct"] for s in values), "of", len(values))
