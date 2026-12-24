"""Manual ports of the defined decision functions, with each source delta indexed by version.
These are research fixtures for a software test suite, never for operational use.
"""

from corpus import NAMES

CELL = "bench.decide"
KINDS = ["range", "partial", "exact"]
GUARD = """guard bench.decide g1 {
  if in.rate == 10000 { reject "Probe"; }
  tighten_budget { fuel: 15000, host_calls: 1 };
}"""
LIMITS = [400, 500, 640, 740]


def envelope(kind):
    # Independent specification. Collapse the C helpers into two disjoint predicates.
    # In particular, the two altitude orders are strict and mutually exclusive.
    eligible = (
        "(in.confident != 0 && in.rate <= 600 && in.sep > 600 && "
        "(in.capability != 1 || (in.valid != 0 && in.rac == 0)))"
    )
    up = f"({eligible} && in.own < in.other)"
    down = f"({eligible} && in.own > in.other)"
    rules = ["out.code >= 0 && out.code <= 2"]
    if kind in ("partial", "exact"):
        rules += [f"out.code != 1 || {up}", f"out.code != 2 || {down}"]
    if kind == "exact":
        prefer = (
            "((in.inhibit != 0 && in.up + 100 > in.down) || "
            "(in.inhibit == 0 && in.up > in.down))"
        )
        below = " || ".join(f"(in.layer == {i} && in.down < {z})" for i, z in enumerate(LIMITS))
        above = " || ".join(f"(in.layer == {i} && in.up >= {z})" for i, z in enumerate(LIMITS))
        rules += [
            f"(out.code == 1) == ({up} && {prefer} && ({below}))",
            f"(out.code == 2) == ({down} && !{prefer} && ({above}))",
        ]
    assert kind in KINDS
    parts = [
        f"envelope {CELL} {{",
        "in { " + ", ".join(k + ": i64" for k in NAMES) + " }",
        "out { code: i64 }",
        'caps { kv.read("bench/") }',
        "budget { fuel: 50000, mem: 65536, host_calls: 2 }",
    ]
    for k in NAMES:
        lo, hi = (0, 3) if k == "layer" else (-100, 10000)
        parts.append(f"requires in.{k} >= {lo} && in.{k} <= {hi}")
    parts.extend("ensures " + rule for rule in rules)
    return "\n".join(parts + ["fallback { code: 0 }", "}"]) + "\n"


def partial(x, code):
    sep, h, v, a, r, b, _, _, _, rac, cap, _ = x
    enabled = h != 0 and r <= 600 and sep > 600 and (cap != 1 or (v != 0 and rac == 0))
    return code == 0 or (enabled and ((code == 1 and a < b) or (code == 2 and a > b)))


def program(v, version=1, probe=False):
    """v is a Siemens fault ID, version is the independent SMART installation number."""
    assert 0 <= v <= 41 and v not in (13, 14, 33, 38)
    thresholds = LIMITS.copy()
    for vid, index, new in [
        (7, 1, 550),
        (8, 3, 700),
        (16, 0, 401),
        (17, 1, 501),
        (18, 2, 690),
        (19, 3, 760),
    ]:
        if v == vid:
            thresholds[index] = new
    lines = [f"impl {CELL} v{version} {{"]
    if probe:
        lines.append('let probe = kv.read("bench/pause");')
    lines.append(f"let lim = {thresholds[0]};")
    if v != 37:
        for i in range(1, 4):
            lines.append(f"if in.layer == {i} {{ lim = {thresholds[i]}; }}")
    lines.append("let biased = in.up;")
    if v == 30:
        lines.append("biased = in.up + 100;")
    elif v != 29:
        cmp = "==" if v in (28, 35) else "!="
        amount = 300 if v == 2 else 100
        lines.append(f"if in.inhibit {cmp} 0 {{ biased = in.up + {amount}; }}")
    lesser = "<=" if v in (6, 10, 11) else "<"
    greater = ">=" if v in (10, 11) else ">"
    lines += [f"let below = in.own {lesser} in.other;", f"let above = in.own {greater} in.other;"]
    for label, op, add, remove in [("climb", 20, 21, 22), ("descend", 9, 23, 24)]:
        left = {add: "(in.up + 100)", remove: "in.up"}.get(v, "biased")
        lines.append(f'let {label}Pref = {left} {">=" if v==op else ">"} in.down;')
    # Both conditional arms are pure. Preserve the precedence of && over || in v4.
    ca = f'!below || (below && !(in.down {">" if v==1 else ">="} lim))'
    cb = "above && in.sep >= 300 && in.up >= lim"
    da = "below && in.sep >= 300 && in.down >= lim"
    db = f'!above || (above && in.up {">" if v in (25,39) else ">="} lim)'
    if v == 4:
        cb = "(above && in.sep >= 300) || in.up >= lim"
    if v == 31:
        ca, cb = f"({ca}) && in.own <= in.other", f"({cb}) && in.own < in.other"
    if v == 32:
        da, db = f"({da}) && in.other < in.own", f"({db}) && in.other <= in.own"
    if v == 40:
        ca = "below && !(in.down >= lim)"
    if v == 41:
        cb = "in.sep >= 300 && in.up >= lim"
    lines += [
        f"let climb = (climbPref && ({ca})) || (!climbPref && ({cb}));",
        f"let descend = (descendPref && ({da})) || (!descendPref && ({db}));",
    ]
    enabled = "in.confident != 0 && in.rate <= 600 && in.sep > 600"
    if v in (5, 15, 27):
        enabled = "in.confident != 0 && in.rate <= 600"
    if v == 12:
        enabled = "in.confident != 0 || (in.rate <= 600 && in.sep > 600)"
    if v == 26:
        enabled = "in.confident != 0 && in.sep > 600"
    lines += [
        f"let enabled = {enabled};",
        "let equipped = in.capability == 1;",
        f'let unknown = in.valid != 0 {"||" if v==3 else "&&"} in.rac == 0;',
        "let rise = climb" + ("" if v in (31, 40) else " && below") + ";",
        "let fall = descend" + ("" if v == 32 else " && above") + ";",
        "let code = 0;",
    ]
    cond = (
        "(enabled && equipped && unknown) || !equipped"
        if v == 34
        else "enabled && ((equipped && unknown) || !equipped)"
    )
    lines.append("if " + cond + " {")
    lines.append(
        ("  if " if v == 11 else "  if rise && fall { code = 0; } else if ")
        + "rise { code = 1; } else if fall { code = "
        + ("1" if v == 36 else "2")
        + "; }"
    )
    lines.append("}")
    if probe:
        lines += ['let n = unwrap_or(state.get("n"), 0);', 'state.set("n", n + 1);']
    return "\n".join(lines + ["return { code: code };", "}"]) + "\n"
