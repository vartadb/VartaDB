# EP03-B Qualification Report — VartaScript Semantic Compiler & Pure Runtime

- **Milestone:** `EP03-B` (`VS-CORE`: semantic compiler, typed PIR + verifier, bounded pure interpreter)
- **Branch:** `p3/ep03-b-compiler-runtime` (baseline `0e6ab25703e1aaaa09cc1bbef50d8bfff422a977`, frozen code SHA `9b6afddde6c40e51740832767eae59cdd44db3a0`)
- **Date:** 2026-12-16
- **Gate:** `VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE`
- **Status:** `QUALIFICATION_PASS_AWAITING_OWNER_ACCEPTANCE`

---

## 1. Specification Reconciliation Matrix (`B01`)

Reconciled and documented in [`EP03_B_SPEC_RECONCILIATION.md`](EP03_B_SPEC_RECONCILIATION.md):

| # | Item | Reconciled `EP03-B` Contract |
|---|---|---|
| 1 | Text indexing & Unicode | `Text` is immutable UTF-8; `core.len(t)` returns Unicode scalar count; `Text[i]` indexing disallowed (`VS0207`). |
| 2 | Record & list equality | Scalar equality same-type; `Option[T]` equality for comparable `T`; `List[T]` & `record` equality rejected (`VS0207`). |
| 3 | Option functions | `core.some(x: T) -> Option[T]`, `core.require(opt)` (1-arg) & `core.require(opt, msg)` (2-arg, noncatchable `OptionMissing`), `core.or_else(opt, default)` (eager). |
| 4 | Return types & `Unit` | Explicit `-> Type` required; `Unit` allows bare `return` / fall-through and rejects `return expr`; non-`Unit` requires all-path return (`VS0305`). |
| 5 | Error & `raise` syntax | `raise error(code, msg)` (`code` ASCII `[A-Za-z0-9_]` 1..=64B, `msg` <= 256B no NUL); `try ... except UserError as e:` `PURE`-only (`VS0303`). |
| 6 | Shadowing & scope | No redeclaration/shadowing of outer locals, params, or module symbols within a routine (`VS0201`); immutable params/`let`/loop vars/`e`. |
| 7 | Effects (`PURE < READ < WRITE`) | Call DAG cycle rejection (`VS0302`); transitive effect lattice (`VS0301`); `READ`/`WRITE` DB intrinsics & routines gated (`VS0304`). |

---

## 2. `Decimal` `RoundingMode::Down` Compatibility & Workspace Audit (`B02`)

- Implemented `RoundingMode::Down` (toward zero, never `Floor`) and `RoundingMode::parse("down")` in `crates/varta-types/src/value.rs`.
- Audited all `RoundingMode` references across `crates/varta-types`, `crates/varta-query`, `crates/varta-sql`, `crates/varta-vql`, `crates/varta-protocol`, and `crates/varta-script`:
  - `varta-query` (`Round` scalar function) uses `RoundingMode::parse(m)?` and `RoundingMode::HalfEven` / `RoundingMode::Floor` without regression.
  - Added `decimal_rounding_mode_down_toward_zero` unit test in `crates/varta-types/src/lib.rs` verifying `-1.00 / 8.00` scale `2` = `-0.12` (`Down`) vs `-0.13` (`Floor`), `.005` ties, scale boundaries (`0`, `38`, `39`), and div-by-zero.

---

## 3. Semantic Conformance & Differential Testing (`B03`–`B06`)

All `crates/varta-script` suites pass (`8` parser conformance + `2` parser proptest + `11` `EP03-B` conformance + `1` 1,024-case differential proptest = `22` test cases):

| Suite / Case | Requirement | Status | Verified Coverage |
|---|---|---|---|
| `vst_t01_inference_immutability_and_scoping` | `VS02` | `PASS` | `let` immutability, `var` assignment, block scopes, no shadowing (`VS0201`), undeclared (`VS0202`) |
| `vst_t02_records_lists_and_indexing_rules` | `VS02` | `PASS` | Nominal `record`, `List[T]`, `[]` context, OOB/negative index, no `Text` index, no `List`/`Record` `==`, no record cycles (`VS0203`) |
| `vst_t03_option_semantics_and_noncatchable_require` | `VS02` | `PASS` | Contextual `None`, `core.some`, 1/2-arg `core.require` noncatchable `OptionMissing`, `core.or_else`, `Option[T]` `==`, no `<` |
| `vst_t04_t05_g01_checked_int_and_decimal_semantics` | `VS03` | `PASS` | `-9223372036854775808`, overflow, `i64::MIN / -1`, div-by-zero, `0.1 + 0.2 == 0.3`, `HALF_EVEN`/`HALF_UP`/`DOWN`, no `Decimal /` |
| `vst_t06_t07_short_circuit_unicode_len_and_host_types` | `VS02`–`VS03` | `PASS` | Short-circuit `and`/`or`, Unicode scalar `core.len`, `Date`/`Timestamp`/`Bytes` host values |
| `vst_c01_c02_g02_control_flow_and_bounded_loops` | `VS04`–`VS05` | `PASS` | `if`/`elif`/`else`, all-path return, `Unit`, `break`/`continue`, `range`, `while ... limit 3` (`G02`) |
| `vst_c03_shared_fuel_memory_depth_and_cancellation` | `VS05`/`VS14` | `PASS` | Shared `FuelExhausted`, `CallDepthExceeded`, `MemoryLimitExceeded`, `CancelToken`, `DeadlineExceeded` |
| `vst_c04_c05_g03_recursion_and_effect_lattice` | `VS06` | `PASS` | Direct/mutual recursion (`VS0302`), `G03` `PURE -> WRITE` (`VS0301`), `READ`/`WRITE` gated (`VS0304`) |
| `vst_c06_g04_pure_user_error_and_noncatchable_unwind` | `VS10` | `PASS` | `G04` `UserError` catch (`PURE` only), noncatchable div-by-zero bypass, `READ` `except` rejected (`VS0303`) |
| `vst_c07_pir_verifier_and_binary_codec_negative_cases` | `VS17` | `PASS` | Binary encode/decode roundtrip, truncated PIR rejection, missing `LoopTick`/`FuelCheck` (`VS0406`), uninit slot (`VS0404`), `Query` op (`VS0407`) |
| `vst_s05_sandbox_prohibits_ambient_host_access` | `VS13` | `PASS` | Rejects `os.*` / `clock.*` ambient host calls (`VS0202`) |
| `vst_c08_differential_ref_vs_unopt_and_opt_pir` | `VS17` | `PASS` | 1,024 `proptest` cases: independent AST reference evaluator == unoptimized PIR VM == constant-folded PIR VM |
| `vst_c08_generative_2048_pure_runtime_no_panics` | `VS17` | `PASS` | 2,048 randomized pure-runtime executions (`decimal.from_int`, `decimal.divide`, `range`, `record`, Unicode `Text`) |
| `ep03_b_resource_audit` (`audit_01`..`audit_11`) | `VS14` | `PASS` | 11 resource-audit regressions: pre-materialization string/list/clone/nested/capacity checks, leak-free reuse, cycles, 1M fuel, 32 depth, 10k loop, cancel/deadline |

---

## 4. Runtime Memory & Fuel Accounting (`B05` / `B03` Audit)

- **Defaults (`RuntimeLimits`):** `max_fuel = 1_000_000`, `max_memory_bytes = 16 MiB`, `max_call_depth = 32`, `max_loop_iterations = 10_000`, `max_list_len = 10_000`, `max_string_bytes = 256 KiB`, `max_deadline_ms = 5_000`.
- **Fuel:** 1 fuel charged per PIR op and per terminator across all nested calls and loops (never reset).
- **Logical VM Memory Budget vs. Process RSS:**
  - **Logical VM Memory (`16 MiB`):** Enforced **before materialization** via `check_memory_headroom` in `vm.rs` (`Const`, `Copy`, `CheckedBin` `Text` `+`, `MakeList`, `ListGet`, `Range`, `MakeRecord`, `Call`) and `Value::deep_byte_size()`, which iteratively accounts for frame slots, `String::capacity()`, `Vec::capacity()`, `Box`, and nested composite values.
  - **Process RSS:** OS resident set size includes Rust allocator arena retention, thread stacks, and shared binary pages; it is measured separately from the logical `16 MiB` VM budget (e.g., via `ps -o rss=` in `crates/varta-script/examples/ep03_b_soak.rs`).

---

## 5. 3-Repetition Benchmark Evidence (`docs/benchmarks/ep03_b_runtime_bench.log`)

Executed `--release` (`ep03_b_runtime_bench`, 3 repetitions):

| Profile | Size / Work | Rep 1 p50 | Rep 2 p50 | Rep 3 p50 | Throughput / Fuel |
|---|---|---|---|---|---|
| `compile 1_small_~512B` | 402 B, 500 iters | 19.33 us | 14.83 us | 14.83 us | 18.56 / 25.24 / 24.72 MiB/s |
| `compile 3_16KiB` | 16,280 B, 100 iters | 627.71 us | 619.04 us | 615.92 us | 23.48 / 24.16 / 22.27 MiB/s |
| `compile 5_near_max_~255KiB` | 261,099 B, 10 iters | 11,969.58 us | 11,158.71 us | 11,497.21 us | 19.46 / 21.86 / 21.00 MiB/s |
| `vm sum_loop_1000` | 1,000 iters, 200 reps | 292.71 us | 295.83 us | 314.38 us | `fuel_used=10009` |

---

## 6. Fuzzing & Sustained Soak Evidence

- `fuzz/fuzz_targets/vscript_pir_decode.rs` and `fuzz/fuzz_targets/vscript_pure_runtime.rs` added and registered in `fuzz/Cargo.toml` alongside `vscript_parser`.
- `cargo check --manifest-path fuzz/Cargo.toml --bins`: `PASS`.
- **Fuzz Defect & Fix (`49826073997`):** Initial 900s `vscript_pir_decode` run (`42,739,542` execs, `67,733/s`) uncovered an OOB slot panic at `verifier.rs:874:20` when `PirOp::Query` under `verify_pir_structural` (`pure_only=false`) skipped `slot_ty` validation before `verify_definite_init`. Fixed at `9b6afdd` by validating `Query` `dst` and `bindings` slots in `verify_block_types`, replacing all unchecked indexing in `verify_definite_init` and `check_call_dag` with bounds-checked `.get()`/`.get_mut()` returning `VS0402`, and adding permanent regression test `fuzz_49826073997_pir_decode_oob_slot_no_panic` in `ep03_b_resource_audit.rs`.
- **`vscript_pir_decode` 900s Linux GNU ASan (`https://github.com/vartadb/VartaDB/actions/runs/49831272805` on `9b6afddde6c40e51740832767eae59cdd44db3a0`):** `PASS` (`51,680,471` runs in `901s`, `57,359` exec/s, `cov: 1403`, `ft: 4766`, `corp: 1013/212Kb`, `new_units_added: 4,858`, `peak_rss: 168 MB`, `0` crashes; SHA-256: `env=cff398a0...`, `log=46b27427...`, `build=c6a3003e...`, `smoke=b96ab62d...`).
- **`vscript_parser` 900s Linux GNU ASan (`https://github.com/vartadb/VartaDB/actions/runs/49826081078` on `7933d715`):** `PASS`.
- **`ep03_b_soak` 15-min (`7933d715`, `docs/benchmarks/ep03_b_soak_7933d715.log`):** `PASS` (`duration_s=900.01`, `compile_ops=379,345`, `exec_ops=37,934,468` = `42,148.95` exec/s, `resource_rejects=37,934,468`, `unexpected_errors=0`, `max_vm_mem_bytes=2,784`, `peak_rss_kib=4,000`).

---

## 7. Connector & Studio Compatibility Assessment

- Zero wire-protocol, `varta-ir`, SQL, or VartaQL breaking changes; `RoundingMode::Down` is strictly additive in `varta-types`.
- `varta-script` remains decoupled from `varta-core`/`varta-sql`/`varta-vql` (acyclic crate DAG verified by `validate_governance.py --ci`).
- No `EP03-C` DB execution, `EP03-D` writes, or `EP06` catalog deployment capabilities are advertised.

---

## 8. Workspace Verification & PRD V6 Traceability

- **PRD V6 Traceability:** `VS01–VS06`, `VS10`, `VS12` (logical `Cores`/module), `VS16` (no bypass), `VS17` (PIR + verifier + pure VM).
- **Commands Passed:**
  - `cargo fmt --all -- --check`: `PASS`
  - `cargo clippy --workspace --all-targets --all-features -- -D warnings`: `PASS`
  - `cargo test --workspace --all-features`: `PASS`
  - `cargo test --workspace --no-default-features`: `PASS`
  - `cargo build --workspace --release`: `PASS`
  - `python3 scripts/validate_governance.py --ci`: `PASS`
  - `python3 tools/varf/varf.py self-test`: `PASS`
  - `python3 tools/varf/varf.py run --suite smoke --profile memory`: `PASS`
  - `python3 tools/varf/varf.py run --suite correctness --profile memory`: `PASS`
- **`VartaDB CI` PR #5 (`https://github.com/vartadb/VartaDB/actions/runs/49831229628` on `9b6afdd`):** `Format/Clippy` `PASS`, `ubuntu-latest` `PASS`, `windows-latest` `PASS`, `macos-latest` `CANCELLED` (covered by native `aarch64-apple-darwin` equivalence on `9b6afdd`: `--all-features`, `--no-default-features`, `--release`, `fmt`, `clippy`, `varf`, `validate_governance.py --ci` all `PASS`).

**Gate Stop:** `VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE` — awaiting owner acceptance before merging PR #5 or starting `EP03-C`.
