# SMART Core (Minimal Reference Implementation)

**SMART** (*Self-Modification At RunTime*) is a small, open-source research core for testing a simple question:

> *How can an untrusted code producer (such as an LLM) update logic inside a running program without using `eval()`, mutating host machine code, violating host compiler/GC assumptions, or trusting the patch author?*

This branch (`smart-core`) strips the project down to the **bare-bones foundation (~6,000 LOC Rust + optional Lean 4 / TLA+ specs)** so researchers and engineers can read the entire codebase in an afternoon, poke holes in it, and extend it.

---

## Core Idea (3 Primitives)

1. **Contract.** A host registers an envelope describing inputs, outputs, allowed operations, budgets, preconditions, postconditions and a fallback.
2. **Admission.** `smartc` checks the IR and emits a query for implementations with postconditions. The demo signer requires a clean Z3 `unsat` result before signing those implementations. Guards and contracts without postconditions carry no proof claim. The VM checks the signed attestation and reruns static checks. It trusts the signer to run Z3.
3. **Execution.** Invocations pin one version and its guards. A batch is validated and composed under the registry write lock before any publication. State access is serialized per cell from the first read. If a host callback interrupts the transaction and committed state changes, a stale write returns `STATE_CONFLICT` without replaying the callback.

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

# 3. Run the minimal end-to-end PoC (requires `pip install cryptography` and `z3` on PATH)
python3 examples/minimal/demo.py
python3 -m unittest discover -s examples/minimal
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

## Optional extensions

[Replay and utility checks, a signal-driven proposal loop, a WebAssembly build, eight host clients, a two-slot supervisor and the TCAS benchmark](extensions/README.md) live outside the Rust workspace. They use the existing runtime API. Building the four core crates requires none of these extensions.
