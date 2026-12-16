# EP03-B Architecture & Implementation Package — VartaScript Semantic Compiler & Pure Runtime

- **Status:** `PROPOSED` (`ARCHITECTURE_PREPARATION_ONLY` — NO `EP03-B` production code implemented or authorized)
- **Date:** 2026-12-16
- **Governing ADR:** [ADR-0022: EP03 VartaScript Typed Procedural Compiler and Bounded Runtime](../adr/0022-ep03-vartascript-compiler-and-runtime.md)
- **Accepted Upstream Slice:** `EP03-A` (merged on `phase-3-dev` at `bfd62972d784ce280a625a9e2dda6aa39cf15d2c`, frozen code `444207c`: `crates/varta-script` with `CompilerLimits`, `AstArena`, `DiagnosticBag`, bounded lexer/Pratt parser, `vscript_parser` 900s fuzzing `PASS`, 7×3 benchmark)
- **Companions:** [VartaScript_Language_Specification_V1.md](../plan/VartaScript_Language_Specification_V1.md), [VartaScript_Compiler_Architecture.md](../plan/VartaScript_Compiler_Architecture.md), [VartaScript_Conformance_and_Testing_Specification.md](../plan/VartaScript_Conformance_and_Testing_Specification.md)
- **Baseline:** `phase-3-dev` (`bfd62972d784ce280a625a9e2dda6aa39cf15d2c`), workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`

---

## 1. Scope & Crate Boundary (`EP03-B`)

`EP03-B` implements the pure semantic compiler, Typed Procedural IR (`PIR`), PIR verifier, and budgeted iterative stack-frame interpreter inside `crates/varta-script` (`#![forbid(unsafe_code)]`, depending only on `varta-types` + approved workspace deps, with zero `varta-core`/`varta-sql`/`varta-vql` cycles).

- **In Scope (`VS-CORE`):** Name resolution, strict static type checking & local inference, `Decimal` + `RoundingMode::Down` alignment, effect lattice (`PURE < READ < WRITE`), acyclic call DAG, PIR lowering & verification, pure iterative VM execution, `UserError` (`PURE` only), deterministic diagnostics, differential testing vs independent reference evaluator, `vscript_pir_decode` fuzzing, and `EP03-B` compiler/interpreter microbenchmarks.
- **Explicit Exclusions (Out of Scope in `EP03-B`):**
  - SQL / VartaQL template binding & live database query execution (`EP03-C`, `ScriptHost` / `CompileBinder` in `varta-core`),
  - Write procedures, `M15` SSI, `TD02` VartaRules, `M14` CoW branch writes, `TD03` VartaUndo (`EP03-D`),
  - Persistent catalog object deployment (`CREATE/ALTER/DROP/CALL`, `EXECUTE` grants — `EP06`),
  - Row triggers (`EP04`), transactional outbox/async scheduler (`EP05`), and `VartaCache`/`VartaRESP` (`PRD V7` unauthorized).

---

## 2. Name Resolution & Lexical Scoping

1. **Two-Pass Signature Collection:**
   - Pass 1 collects all module-level `record` declarations and `def` routine signatures before checking any routine body, enabling forward references within a module while rejecting duplicate names.
2. **Scoped Bindings & Immutability:**
   - Parameters and `let` bindings are **immutable**; `var` bindings are **mutable** within their declaring lexical block.
   - Loop variables (`for x in range(...)`) are block-scoped and immutable.
   - Shadowing of outer locals or module symbols is rejected to avoid ambiguity.
3. **Definite Initialization & All-Path Return:**
   - Flow-sensitive analysis verifies every slot is initialized before any read across all control-flow predecessors and every non-`Unit` routine returns a value on all paths.

---

## 3. Strict Type System, Inference & `varta-types` Contract (`VST-T01..T07`)

- **Local Type Inference Only:** `let x = expr` / `var x = expr` infers from initializer expressions; contextual typing applies to empty list `[]` and `None`. No Hindley-Milner or broad generic type inference.
- **Zero `Float` & Zero Implicit Coercions:** No `Float` type exists; no implicit numeric, boolean, or string coercions are permitted.
- **`Decimal` & `RoundingMode::Down` Contract:** `crates/varta-types/src/value.rs` currently defines `Decimal` (`i128` mantissa, `MAX_PRECISION = 38`, `MAX_SCALE = 38`) and `RoundingMode::{HalfEven, HalfUp, Floor}`. Because `Floor` rounds toward `-∞` while VartaScript `"DOWN"` rounds toward `0` (e.g., `-1.00 / 8.00` to scale `2` = `-0.12` under `DOWN` vs `-0.13` under `Floor`), `EP03-B` MUST implement explicit toward-zero `RoundingMode::Down` (either adding `RoundingMode::Down` to `varta-types` or a dedicated toward-zero helper in `varta-script`) and never alias `"DOWN"` to `Floor`.

| VartaScript Type | Rust / `varta-types` Representation | Key Semantic Invariants |
|---|---|---|
| `Bool` | `bool` | Only valid type for `if`/`elif`/`while` conditions and `and`/`or`/`not` (short-circuiting, LTR). |
| `Int` | Checked `i64` | Checked `+`, `-`, `*`, `/`, `%`; division by zero and `i64::MIN / -1` trap as **noncatchable** runtime overflow/arithmetic failures (never wrap). |
| `Decimal` | `varta_types::Decimal` (`i128` mantissa, 38 digits) | Exact base-10 arithmetic (`0.1 + 0.2 == 0.3`). Modes: `HALF_EVEN`, `HALF_UP`, `DOWN` (toward zero). |
| `Text` | `String` (UTF-8) | Bounded by byte cap; length/indexing measured in Unicode scalar values. |
| `Bytes` | `Vec<u8>` | Bounded byte slice; no implicit UTF-8 coercion. |
| `Date` | `varta_types::Date` (`i32` days) | Validated calendar dates; distinct from `Timestamp`. |
| `Timestamp` | `varta_types::Timestamp` (`i64` UTC ns) | Explicit UTC nanoseconds. |
| `List[T]` | Bounded `Vec<Value>` | Contextual empty list `[]`; bounded by `10k` element cap; checked indexing (negative/OOB fails noncatchably). |
| `Option[T]` | `Option<Value>` | Contextual `None`; explicit `some(v)`, `require(opt, msg)`, `or_else(opt, default)`; no implicit arithmetic or null-coercion. |
| `record` | Nominal struct (`RecordId`, ordered fields) | Nominal equality/typing (no structural subtyping); cyclic record definitions rejected at compile time. |
| `Unit` | `()` | Default return type for void routines. |
| `Error` | `UserError` | Structured domain error with sanitized message; constructible/catchable only in `PURE` routines. |

---

## 4. Effect Lattice & Acyclic Call DAG (`VST-C04`, `VST-C05`)

- **Effect Lattice:** `PURE < READ < WRITE`.
- **Transitive Join:** Every routine's inferred effect is the lattice join (`max`) of its own operations/intrinsics and all callees' effects. If inferred effect exceeds declared effect, compilation fails before PIR lowering (`G03`).
- **Acyclic Call DAG:** Direct and indirect recursion are rejected via topological/cycle detection on the module call graph before PIR lowering, guaranteeing static call-depth boundedness alongside the runtime `32`-frame cap.

---

## 5. Typed Procedural IR (`PIR`), Verifier & Diagnostics (`VST-C07`)

PIR represents procedural control flow with typed slots, explicit basic blocks, and terminators—never a second database query IR:

```text
Routine { signature, declared_effect, slots: Vec<TypeId>, blocks: Vec<Block>, exception_regions }
  ├── Op: Const, Copy, CheckedBin, MakeRecord, FieldGet, OptionOp, ListOp, Call, Query, FuelCheck, LoopTick(LoopId)
  └── Term: Jump(BlockId), Branch(Slot, BlockId, BlockId), Return(Option<Slot>), Raise(UserErrorId)
```

### Mandatory PIR Verifier Invariants & Deterministic Diagnostics
1. **Structural & Target Validity:** All `BlockId` jump/branch targets and `exception_regions` are in-bounds; every block ends with a `Term`.
2. **Type & Slot Safety:** Every `Op`/`Term` operand slot is in-bounds and matches expected `TypeId`; `slots` are definitely initialized along all predecessor paths before use.
3. **Handle & Effect Integrity:** `RoutineId`, `ConstId`, `QueryId`, and `UserErrorId` handles are valid; `Call` targets obey `callee.effect <= caller.effect` and acyclic call DAG.
4. **Loop & Fuel Edge Safety:** Every back-edge / reachable loop contains a `LoopTick { loop_id }` and `FuelCheck`; no optimization may eliminate `LoopTick` or deadline checks.
5. **Pure-Only `UserError` Regions:** `Raise` and catch handler regions are permitted **only** when `routine.declared_effect == PURE`.
6. **Fail-Closed Decoding:** Unknown opcodes, unsupported PIR profile/version tags, and oversized allocations are rejected with bounded memory (no public untrusted PIR upload in initial `EP03`).
7. **Deterministic Diagnostics:** Extends `DiagnosticBag` (`CompilerLimits::max_errors = 32`) with stable `VS02xx`–`VS10xx` diagnostic codes and valid UTF-8 source spans.

---

## 6. Budgeted Iterative Frame Interpreter & `UserError` Semantics

- **Execution Model:** Iterative stack-frame machine over verified PIR (no native JIT, no CPython, no WASM, no recursive Rust/host callbacks).
- **Unified Non-Resettable Budgets:**
  - **Fuel:** `1,000,000` (`1M`) operations/terminators (charged on **all** executed ops/terminators, shared across nested calls and loops).
  - **Live VM Memory:** `16 MiB` live VM value cap with checked size arithmetic.
  - **Call Depth:** `32` active stack frames maximum.
  - **Loop / List Bound:** `10,000` (`10k`) iterations per loop (`while ... limit N` / `range`) and `10k` list elements.
  - **Deadline & Cancellation:** `5s` wall-clock cap + cooperative `check_cancelled()` checks.
- **Noncatchable Failures:** Budget exhaustion (`FuelExhausted`, `MemoryLimit`, `CallDepthExceeded`, `LoopLimitExceeded`), checked `Int`/`Decimal` overflow, division by zero, OOB indexing, and engine/host errors are **noncatchable**—they unwind immediately, bypass all `except UserError` handlers, and mark any managed transaction rollback-only.
- **`UserError` (`PURE` Only, `VST-C06`):** `try ... except UserError as e:` catches only explicit `raise UserError(...)` originating within `PURE` routines (`G04`); messages are sanitized and bounded.
- **Conservative Optimization (`VST-C08`):** Constant folding uses identical checked arithmetic and trap semantics (never turns a runtime trap into a silent value) and never removes `LoopTick` or side-effect ordering.

---

## 7. Differential Testing, Fuzzing, Benchmarks & VARF Mapping (`EP03-B`)

1. **Differential Testing (`VST-C08`):**
   - Independent AST-level pure reference evaluator implemented in test harness; `proptest` generates bounded pure programs and asserts exact equivalence across: (a) reference evaluator, (b) unoptimized PIR interpreter, and (c) constant-folded PIR interpreter.
2. **Fuzz Target (`vscript_pir_decode`):**
   - Dedicated libFuzzer target in `fuzz/` feeding arbitrary byte/structured PIR payloads into the PIR decoder + verifier (`>= 900s` Linux GNU ASan run, bounded memory, zero panics/OOMs).
3. **Compiler & Interpreter Benchmarks (`VST-O05`):**
   - Measure cold/warm compile latency (lex + parse + type/effect + PIR verify) across `1_small` (`~512B`), `3_16KiB`, and `5_near_max` (`~255KiB`) profiles, plus pure VM vs native Rust arithmetic/loop microbenchmarks within the `1M` fuel envelope (p50/p95/p99, RSS, throughput).
4. **`VST-T01..T07`, `VST-C01..C08` & Golden Fixtures (`G01–G04`) VARF Mapping:**

| `EP03-B` Group | `VS*` Req | `VARF` Domains (`VF-*`) | Mandatory Verification Scope |
|---|---|---|---|
| `VST-T01` | `VS02` | `VF-001`, `VF-005` | Immutable `let`, typed `var`, scopes, duplicate/undeclared symbol rejection |
| `VST-T02` | `VS02` | `VF-001`, `VF-005` | Nominal `record` fields, `List[T]`, contextual `[]`, invalid/negative index |
| `VST-T03` | `VS02` | `VF-001`, `VF-005` | Contextual `None`, `some`/`require`/`or_else`, reject implicit arithmetic |
| `VST-T04` (`G01`) | `VS03` | `VF-001`, `VF-005` | Checked `i64` extrema, div-by-zero, `i64::MIN / -1`, remainder sign, no wrap |
| `VST-T05` (`G01`) | `VS03` | `VF-001`, `VF-005` | Exact `0.1 + 0.2 == 0.3`, 38-digit cap, `HALF_EVEN`/`HALF_UP`/`DOWN` on `±` ties, no `Float` |
| `VST-T06` | `VS03` | `VF-001`, `VF-005` | Operator precedence, LTR eval, short-circuit `and`/`or`, `Bool`-only conditions |
| `VST-T07` | `VS02` | `VF-001`, `VF-005` | `Date`/`Timestamp` UTC ns, UTF-8 scalar count, `Text`/`Bytes` cap |
| `VST-C01` | `VS04` | `VF-001`, `VF-005` | `if`/`elif`/`else`, all-path return, `break`/`continue` target loop |
| `VST-C02` (`G02`) | `VS05` | `VF-001`, `VF-005` | Exclusive bounded `range`, `while ... limit N` positive bound & missing-limit rejection |
| `VST-C03` (`G02`) | `VS05`, `VS16` | `VF-001`, `VF-005`, `VF-013` | Shared `1M` fuel / `16 MiB` VM / `32` depth / `10k` loop across nested calls (no reset) |
| `VST-C04` | `VS06` | `VF-001`, `VF-005` | Direct/indirect recursion rejection, signature mismatch, pure call DAG |
| `VST-C05` (`G03`) | `VS06` | `VF-001`, `VF-005` | Transitive `PURE < READ < WRITE` lattice; `READ`/`WRITE` call from `PURE` rejected |
| `VST-C06` (`G04`) | `VS10` | `VF-001`, `VF-005`, `VF-017` | `PURE` `UserError` catch/recovery; noncatchable budget/overflow/host errors |
| `VST-C07` | `VS12`, `VS17` | `VF-001`, `VF-024` | PIR verifier rejects invalid slot/target/type/return/handler/loop/opcode |
| `VST-C08` | `VS12`, `VS17` | `VF-001`, `VF-005` | Differential `proptest` vs independent reference evaluator + const-fold equivalence |
| `vscript_pir_decode` | `VS17` | `VF-024` | LibFuzzer PIR decode + verify (`>= 900s`, 0 crashes) |

---

## 8. Dependency & Parallel Execution Risks & Unresolved Owner Decisions

- **Parallel Execution Risk Assessment:**
  - `EP03-B` is isolated inside `crates/varta-script` (depending only on `varta-types`) and can safely execute in parallel with `M16-A` or `TD03` review with **zero** merge conflict risk to `varta-core`/`varta-txn`/`varta-storage`, **except** if `RoundingMode::Down` is added directly to `varta-types` (a tiny, non-breaking enum variant addition).
- **Unresolved Owner Decisions Required Before `EP03-B`:**
  1. Approve **`EP03_B_ARCHITECTURE_PACKAGE.md`** (`Status: PROPOSED -> ACCEPTED`).
  2. Decide whether `RoundingMode::Down` is added to `varta_types::RoundingMode` (recommended for single-engine consistency) or kept as a `varta-script` helper.
  3. Authorize **`EP03-B`** implementation on branch `p3/ep03-b-runtime`.
