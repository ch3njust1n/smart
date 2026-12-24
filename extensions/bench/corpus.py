"""Read the pinned Siemens tcas distribution. Only numeric data and selected C files are used."""

import hashlib
import json
from pathlib import Path
import re
import subprocess
import tarfile

HERE = Path(__file__).resolve().parent
MANIFEST = json.loads((HERE / "sources.json").read_text())
# The mirror supplies copies of v0 for 13 and 14. 33 and 38 exceed an array bound at initialization.
IDS = [i for i in range(1, 42) if i not in (13, 14, 33, 38)]
NAMES = "sep confident valid own rate other layer up down rac capability inhibit".split()
C_NAMES = """Cur_Vertical_Sep High_Confidence Two_of_Three_Reports_Valid Own_Tracked_Alt
Own_Tracked_Alt_Rate Other_Tracked_Alt Alt_Layer_Value Up_Separation Down_Separation
Other_RAC Other_Capability Climb_Inhibit""".split()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def files(folder):
    for name, meta in MANIFEST["files"].items():
        if digest((folder / name).read_bytes()) != meta["sha256"]:
            raise ValueError(f"Wrong source digest for {name}")


def keep(x):
    return len(x) == 12 and 0 <= x[6] < 4


def rows(lines):
    return [tuple(map(int, line.split())) for line in lines]


def load(folder):
    files(folder)
    all_rows = rows((folder / "universe").read_text().splitlines())
    n = len(all_rows)
    selected = [i for i, x in enumerate(all_rows) if keep(x)]
    inputs = [all_rows[i] for i in selected]
    assert (n, len(inputs), len(set(inputs))) == (1608, 1545, 1528)
    assert all(all(-100 <= a <= 10000 for a in row) for row in inputs)
    matrix = (folder / "fault-matrix").read_text().splitlines()
    assert rows(matrix[2 : 2 + n]) == all_rows
    matrix = matrix[2 + n :]
    assert len(matrix) == n * 83
    labels = {v: [] for v in IDS}
    groups = {int(matrix[k][7:-1]): matrix[k : k + 83] for k in range(0, len(matrix), 83)}
    assert set(groups) == set(range(n))
    for i in selected:
        record = groups[i]
        assert record[0] == f"unitest{i}:"
        result = {int(k[1:-1]): int(y) for k, y in zip(record[1::2], record[2::2])}
        assert set(result) == set(range(1, 42))
        for v in IDS:
            labels[v].append(result[v])
    return selected, inputs, labels


def plans(folder, name, inputs):
    # Match only top-level tcas suites. The random archive also contains unrelated nested files.
    prefix = f"testplans-{name}"
    group = {}
    positions = {x: i for i, x in enumerate(inputs)}
    with tarfile.open(folder / (prefix + ".tar.gz")) as archive:
        for member in archive:
            match = re.fullmatch(prefix + r"/suite([0-9]+)", member.name)
            if member.isfile() and match:
                raw = rows(archive.extractfile(member).read().splitlines())
                group[int(match[1])] = (len(raw), [positions[x] for x in raw if keep(x)])
    assert sorted(group) == list(range(1, 1001))
    return dict(sorted(group.items()))


def build(folder, out, v):
    # The 12 positional assignments in all retained command-line drivers are identical.
    assert v in [0, *IDS]
    body, main = (folder / f"v{v}.c").read_text().split("main(argc, argv)")
    assert re.findall(r"(\w+) = atoi\(argv\[\d+\]\)", main) == C_NAMES
    # Keep the original decision procedures. Supply records in a batch, without shell execution.
    c = body + 'int main(void) {\n while (scanf("' + " ".join(["%d"] * 12)
    c += '", &' + ", &".join(C_NAMES) + ") == 12) {\n"
    c += '    initialize(); printf("%d\\n", alt_sep_test());\n }\n return 0;\n}\n'
    exe = (out / f"c{v}").resolve()
    subprocess.run(
        [
            "clang",
            "-std=gnu89",
            "-Wno-deprecated-non-prototype",
            "-Wno-implicit-function-declaration",
            "-O1",
            "-fsanitize=undefined",
            "-fsanitize-trap=undefined",
            "-x",
            "c",
            "-",
            "-o",
            exe,
        ],
        text=True,
        input=c,
        check=True,
        timeout=30,
    )
    return exe


def oracle(exe, inputs):
    assert all(keep(x) and all(-100 <= a <= 10000 for a in x) for x in inputs)
    data = "".join(" ".join(map(str, x)) + "\n" for x in inputs)
    p = subprocess.run([exe], text=True, input=data, capture_output=True, check=True, timeout=15)
    result = list(map(int, p.stdout.splitlines()))
    assert len(result) == len(inputs) and set(result) <= {0, 1, 2}
    return result


if __name__ == "__main__":
    import sys

    if len(sys.argv) != 2 or not __debug__:
        raise SystemExit("python corpus.py DIR downloads and verifies the pinned files")
    path = Path(sys.argv[1])
    path.mkdir(parents=True, exist_ok=True)
    for name, meta in MANIFEST["files"].items():
        dest = path / name
        if not dest.exists():
            subprocess.run(
                [
                    "curl",
                    "-fsSL",
                    "--retry",
                    "3",
                    "--max-time",
                    "60",
                    MANIFEST["base"] + meta["path"],
                    "-o",
                    dest,
                ],
                check=True,
            )
    files(path)
    print("All input hashes match.")
