# SMART Core (Minimal Reference Implementation)

**SMART** (*Self-Modification At RunTime*) is a small, open-source research core for testing a simple question:

> *How can an untrusted code producer (such as an LLM) update logic inside a running program without using `eval()`, mutating host machine code, violating host compiler/GC assumptions, or trusting the patch author?*

This branch (`smart-core`) strips the project down to the **bare-bones foundation (~6,000 LOC Rust + optional Lean 4 / TLA+ specs)** so researchers and engineers can read the entire codebase in an afternoon, poke holes in it, and extend it.

---

## Core Idea (3 Primitives)

1. **Immutable Contract Envelope (`envelope`):** Human-authored boundary declaring input/output types, `Tainted<T>` vs `Clean<T>` origins, allowed host capabilities, resource budgets (`fuel`, `mem`, `host_calls`, `max_patch_bytes`), SMT `requires`/`ensures` invariants, and a literal `fallback`. Never mutated at runtime.
2. **Fail-Closed Compiler & Verifier (`smartc` + Z3):** Compiles small mutable cells (`impl` or pure monotonic `guard`) into portable SMART-IR bytecode. Enforces static taint, capability, and guard-purity checks, and emits SMT-LIB2 obligations checked by Z3 before signing with Ed25519.
3. **Embedded RCU Kernel (`smart-vm` + `libsmart.so`):** Executes verified SMART-IR inside a fuel-metered Rust VM behind a thin C ABI (`crates/smart-cabi/include/smart.h`). Host binaries stay 100% immutable (`W^X` code pages and host GC heaps are never touched); live updates flip an atomic RCU pointer in microseconds.

---

## Repository Layout

| Path | Role |
|---|---|
| `crates/smart-ir/` | Typed IR + static taint, capability, effect, and guard-purity verifier |
| `crates/smart-lang/` | Lexer, parser, Z3 SMT-LIB2 emitter, and `smartc` CLI |
| `crates/smart-vm/` | Fuel-metered RCU hot-swap VM, Ed25519 & monotonic anti-replay check, N-Variant arbiter |
| `crates/smart-cabi/` | Minimal C ABI (`smart.h` / `libsmart.so`) for embedding in C, C++, Go, Java, Python, Ruby, etc. |
| `examples/minimal/` | Self-contained 30-second PoC (`envelope`, `v1`, `v2`, `guard`, unsafe taint/spec tests, `demo.py`) |
| `proofs/` | Optional formal models: `SmartSafety.lean` (Lean 4, 7 theorems, 0 `sorry`) and `SmartLiveSwap.tla` (TLA+ + negative falsifiability test) |

---

## 30-Second Quickstart

```bash
# 1. Run Rust kernel & patch-size-cap unit tests
(cd crates && cargo test)

# 2. Build `smartc` and `libsmart.so`
(cd crates && cargo build --release)

# 3. Run the minimal end-to-end PoC (requires `pip install cryptography`; `z3` optional for SMT check)
python3 examples/minimal/demo.py
```

Optional formal verification checks:

```bash
lean proofs/SmartSafety.lean
```

---

## Honest Scope & Open Research Questions

- **Not a drop-in replacement for general-purpose code:** SMART-Lang intentionally omits unbounded loops, recursion, and arbitrary OS syscalls so verification stays decidable. It fits policy, validation, routing, and ingress-guard cells—not arbitrary host code.
- **Model-to-code gap:** `proofs/SmartSafety.lean` verifies the formal SMART-IR operational semantics, not an extracted Rust binary (`Kani`/`Verus` verification of the Rust TCB is an open extension).
- **Intentionally left out of `smart-core`:** LLM prompting/control loops, network/WebSocket patch distribution, multi-node rollout coordination, and host-specific SDK wrappers—left cleanly decoupled for researchers to design and compare.

*(Full experimental benchmarks, 8-language conformance harnesses, chaos suites, and earlier prototypes remain preserved on branch `feat/websocket-adaptive-runtime` / tag `v0.2.0-verified`.)*
