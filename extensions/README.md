# Optional SMART extensions

Run from the repository root after the [core build](../README.md). Use Python 3.12, cryptography and Z3 on PATH. Keep Python assertions enabled. The examples generate short-lived signing keys. None of these modules is loaded by the minimal demo.

```sh
(cd crates && cargo build --release --locked)
python extensions/adapt.py
python -m unittest discover -s extensions -v
```

The tests start disposable loopback workers, deliberately stop one child, and simulate a truncated HTTP response. They never dispatch a real ledger action.

## Proposing and signing

`adapt.py` runs the pricing example. A baseline call emits a signal for a missing tier. A scripted provider first proposes a rule that violates the contract, then supplies a valid repair. The controller signs the repair after replay and the host activates it in Ensemble mode. The next call should report `authorized_frontier`. The default provider is deterministic.

To connect a text generator, run `python extensions/adapt.py --stdio`. For each JSON notice on stdout, send one JSON-encoded SMART source string on stdin, followed by a newline. Give the external generator the public contract and task separately. The demo expects an implementation for the missing 15% student tier. It accepts at most two attempts. The parent service must set any wall-clock deadline and manage provider isolation. Never execute returned host code. In-process Python callbacks are trusted adapters.

`control.admit` takes the contract, baseline source and one proposed implementation or guard. The host supplies two nonempty lists of expected cases. The baseline must satisfy every preservation case and fail each improvement case. The proposal must satisfy both lists. Expected outputs include ordered effect names, fields and irreversibility flags. Rejections require the expected reason. An overbroad guard, a no-op or a regression fails these tests.

The two disposable runtimes start with empty state and the same optional in-memory key-value fixtures. Their temporary key has no authority in the deployment. Only the exact candidate payload that passed the checks can receive a release signature. The signed counts describe the supplied cases. Leave `recorded=False` for synthetic tests. Set it only for a host-validated replay corpus. The host controls provenance, authentication of the baseline, the oracle, access to the signing key and activation. The optional gate supplements the core signer. A deployment that requires replay must restrict accepted keys to this gate. Do not send causal histories, snapshots or unfiltered diagnostics to the proposer.

## Eight clients

Install a Rust toolchain with `wasm32-unknown-unknown`, a C11 compiler, C++17, Go with cgo, Ruby with Fiddle, JDK 21 with preview FFM, and Node.js. The native mapping test supports Linux and 64-bit macOS.

```sh
rustup target add wasm32-unknown-unknown
python extensions/conformance.py
```

The runner builds the optional Wasm module and safe Rust client using a separate lockfile. It drives eight processes with one signed fixture stream. Each must pass cold invocation, live replacement, invalid signature and replay rejection, input guarding, and irreversible-effect arbitration with quarantine. The harness compares complete invocation records. C and C++ additionally compare the linked SMART executable region and its read/execute permissions at both endpoints. Managed clients request collection around activation where available. Neither endpoint sampling nor a forced collection proves continuous memory protection.

## A/B supervisor

`supervisor.Supervisor(port)` is a serialized coordinator for two trusted local processes. Start the known-good worker A, then call `promote(port_b)` when B is ready. A worker implements GET /health (readiness and a map of cell IDs to contract hashes), GET and POST /snapshot (export and import), and POST /invoke (result plus new snapshot). See [the worker fixture](test_supervisor.py) for the protocol. The supervisor validates a complete length-delimited reply before advancing its in-memory checkpoint. It restores that checkpoint to A on B failure. Primary failure stops service.

This example assumes compatible worker state and exclusive access to trusted local endpoints. Inputs must be safe to repeat. Workers must buffer effects until the supervisor accepts a response. No durable consensus, exactly-once external dispatch or coordinated key rotation is implied. The 4 MiB frame limit includes history. Plan for bounded snapshots before using this model with long-lived traffic.

## Reproduce the Siemens TCAS experiment

The [benchmark adapter](bench/) uses a [pinned mirror](https://github.com/houzss/Software-Fault-Location-By-SiemensSuite/tree/2e609f2ea5301e95a7f4a9535c605c6ef94d265b/tcas) of one Siemens subject. It downloads selected files, checks SHA-256 digests and compiles the retained C decision functions using Clang with undefined-behavior traps. It does not run scripts or prebuilt binaries from the mirror. Review the sources before running native code. Use a clone containing the two comparison commits, Clang, curl and Python with z3-solver 4.15.3.0. Choose a fresh directory for results.

```sh
D=$(mktemp -d)
git worktree add --detach "$D/fixed" 202f3ccd9e57073dfb3f573bb36d549d4bbc0388
git worktree add --detach "$D/parent" 1667abc365760b83792d3f6d20e8767a7ffc7217
(cd "$D/fixed/crates" && cargo build --release --locked)
(cd "$D/parent/crates" && cargo build --release --locked)
python extensions/bench/corpus.py "$D/data"
python extensions/bench/run.py "$D/fixed" "$D/parent" "$D/data" "$D/run"
python extensions/bench/effects.py . "$D/data" "$D/run"
echo "$D/run"
```

The adapter omits two copies of the reference (13, 14), two out-of-bounds initializers (33, 38), incomplete command lines and invalid layer indices. It checks each retained manual port against C, and the C outputs against the archived fault labels. The coverage and random suites use their surviving inputs. Live cases retain one row per distinct failing input within each variant. I means implementation and G means guard. The final script exercises replay controls and turns each decision into an in-memory intent. This is a software testing fixture only.

## Live LLM proposer bridge (`--stdio`)

To connect an actual cloud (Gemini) or local (Ollama) model to `adapt.py --stdio`:

```sh
# Local Ollama (requires Ollama serving on 127.0.0.1:11434)
python extensions/llm_provider.py --provider ollama --model qwen3.8:latest --think off

# Cloud Gemini (requires GEMINI_API_KEY and `pip install google-genai`)
python extensions/llm_provider.py --provider gemini --model gemini-helium --thinking minimal
```

## Pricing grid, local latency, and real-LLM TCAS evaluation

```sh
# 1,624-case pricing grid (v1: 1,229, v2: 1,624, zero: 248), in-flight overlap, and 8-worker counter
python extensions/bench/pricing.py

# 15-block x 200-call (3,000 samples each) local latency study + 15 admission timings
python extensions/bench/timing.py /tmp/smart-timing.csv

# Audit the saved 222-trial real-LLM TCAS dataset offline (no API keys or GPU required)
python extensions/bench/run_tcas_llm_eval.py --audit extensions/bench/tcas_llm_results.json

# Rerun all 37 Siemens TCAS faults against live Gemini and/or local Ollama models
python extensions/bench/run_tcas_llm_eval.py \
  --configs gemini:gemini-helium:minimal,ollama:qwen3.8:latest:off,ollama:qwen2.5:7b:none \
  --regimes exact,partial --workers 6 --out /tmp/tcas_llm_results.json

# Regenerate the vector repair figure from the saved JSON (requires matplotlib & numpy)
python extensions/bench/gen_tcas_llm_fig.py extensions/bench/tcas_llm_results.json /tmp/fig_tcas_llm_repair.pdf
```
