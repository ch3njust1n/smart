"""Python ctypes client, using the same command stream as the other hosts."""

import gc
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "examples/minimal"))
import demo

rt = demo.MinimalRuntime(input())
ops = {"R": "register_envelope", "S": "stage_patch", "A": "activate_patch", "I": "invoke"}
try:
    for line in sys.stdin:
        op, *args = line.rstrip("\n").split("\t")
        if op == "I":
            args.append("{}")
        fn = getattr(rt.lib, "smart_" + ops[op])
        print(demo.json.dumps(rt._take(fn(rt.h, *(s.encode() for s in args)))))
        if op == "A":
            gc.collect()
finally:
    rt.close()
