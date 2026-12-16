# EP03-B Architecture & Implementation Package — VartaScript Semantic Compiler & Pure Runtime

- **Status:** `PROPOSED` (`ARCHITECTURE_PREPARATION_ONLY` — NO `EP03-B` production code implemented or authorized)
- **Date:** 2026-12-16
- **Governing ADR:** [ADR-0022: EP03 VartaScript Typed Procedural Compiler and Bounded Runtime](../adr/0022-ep03-vartascript-compiler-and-runtime.md)
- **Upstream Slice:** `EP03-A` (Lexer, 4-space indentation, bounded Pratt/iterative parser, arena AST + spans, `vscript_parser` fuzz target on `p3/ep03-a-parser`)
- **Companions:** [VartaScript_Language_Specification_V1.md](../plan/VartaScript_Language_Specification_V1.md), [VartaScript_Compiler_Architecture.md](../plan/VartaScript_Compiler_Architecture.md), [VartaScript_Conformance_and_Testing_Specification.md](../plan/VartaScript_Conformance_and_Testing_Specification.md)
- **Baseline:** `phase-3-dev` (`63fa101bbf0b4fe8f913ed07ee4d92761931b8b6`), workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`

---

## 1. Scope & Crate Boundary (`EP03-B`)

`EP03-B` implements the pure semantic compiler, Typed Procedural IR (`PIR`), PIR verifier, and budgeted iterative stack-frame interpreter inside `crates/varta-script` (`#![forbid(unsafe_code)]`, depending only on `varta-types` + approved workspace deps, with zero `varta-core`/`varta-sql`/`varta-vql` cycles).

- **In Scope (`VS-CORE`):** Name resolution, strict static type checking, effect lattice (`PURE < READ < WRITE`), acyclic call DAG, PIR lowering & verification, pure iterative VM execution, `UserError` (`PURE` only), differential testing, and `vscript_pir_decode` fuzzing.
- **Out of Scope (Deferred to `EP03-C`/`D`/`E` & Gated Milestones):** Live database query execution (`EP03-C`), write transactions / SSI / `TD02` rules (`EP03-D`), persistent catalog deployment (`EP06`), triggers (`EP04`), async outbox (`EP05`), and `VartaCache`/`VartaRESP` (not authorized).

---

## 2. Name Resolution & Lexical Scoping

1. **Two-Pass Signature Collection:**
   - Pass 1 collects all module-level `record` declarations and `def` routine signatures before checking any routine body, enabling forward references within a module while rejecting duplicate names.
2. **Scoped Bindings & Immutability:**
   - Parameters and `let` bindings are **immutable**; `var` bindings are **mutable** within their declaring lexical block.
   - Loop variables (`for x in range(...)`) are block-scoped and immutable.
   - Shadowing of outer locals or module symbols is rejected (or strictly disallowed per `VS-LANG-001`) to avoid ambiguity.
3. **Definite Initialization & All-Path Return:**
   - Flow-sensitive analysis verifies every slot is initialized before any read across all control-flow predecessors and every non-`Unit` routine returns a value on all paths.

---

## 3. Strict Type System (`VST-T01..T07`)

No `Float` type exists and **zero implicit coercions** (numeric, boolean, or string) are permitted:

| VartaScript Type | Rust / `varta-types` Representation | Key Semantic Invariants |
|---|---|---|
| `Bool` | `bool` | Only valid type for `if`/`elif`/`while` conditions and `and`/`or`/`not` (short-circuiting, LTR). |
| `Int` | Checked `i64` | Checked `+`, `-`, `*`, `/`, `%`; division by zero and `i64::MIN / -1` trap as **noncatchable** runtime overflow/arithmetic failures (never wrap). |
| `Decimal` | `varta_types::Decimal` (`i128` mantissa, 38 digits) | Exact base-10 arithmetic (`0.1 + 0.2 == 0.3`). Explicit `decimal.round` / `decimal.divide` modes: `HALF_EVEN`, `HALF_UP`, and **`RoundingMode::Down`** (toward-zero truncation, distinct from `Floor` on negative numbers). |
| `Text` | `String` (UTF-8) | Bounded by byte cap; length/indexing measured in Unicode scalar values. |
| `Bytes` | `Vec<u8>` | Bounded byte slice; no implicit UTF-8 coercion. |
| `Date` | `varta_types::Date` (`i32` days) | Validated calendar dates; distinct from `Timestamp`. |
| `Timestamp` | `varta_types::Timestamp` (`i64` UTC ns) | Explicit UTC nanoseconds. |
| `List[T]` | Bounded `Vec<Value>` | Contextual empty list `[]`; bounded by `10k` element cap; checked indexing (negative/OOB fails noncatchably). |
| `Option[T]` | `Option<Value>` | Contextual `None`; explicit `some(v)`, `require(opt, msg)`, `or_else(opt, default)`; no implicit arithmetic or null-coercion. |
| `record` | Nominal struct (`RecordId`, ordered fields) | Nominal equality/typing (no structural subtyping); cyclic record definitions rejected at compile time. |
| `Unit` | `()` | Default return type for side-effecting/void routines. |
| `Error` | `UserError` | Structured domain error with sanitized message; constructible/catchable only in `PURE` routines. |

---

## 4. Effect Lattice & Acyclic Call DAG (`VST-C04`, `VST-C05`)

- **Effect Lattice:** `PURE < READ < WRITE`.
- **Transitive Join:** Every routine's inferred effect is the lattice join (`max`) of its own operations/intrinsics and all callees' effects. If inferred effect exceeds declared effect, compilation fails before PIR lowering (`G03`).
- **Acyclic Call DAG:** Direct and indirect recursion are rejected via topological/cycle detection on the module call graph before PIR lowering, guaranteeing static call-depth boundedness alongside the runtime `32`-frame cap.
- **Query AST Effect Rules (`EP03-C` Boundary):** Embedded query templates (`sql.*` / `vartaql.*`) are rejected in `PURE` routines; `READ` vs `WRITE` is determined by typed query AST, never keyword heuristics.

---

## 5. Typed Procedural IR (`PIR`) & Verifier Invariants (`VST-C07`)

PIR represents procedural control flow with typed slots, explicit basic blocks, and terminators—never a second database query IR:

```text
Routine { signature, declared_effect, slots: Vec<TypeId>, blocks: Vec<Block>, exception_regions }
  ├── Op: Const, Copy, CheckedBin, MakeRecord, FieldGet, OptionOp, ListOp, Call, Query, FuelCheck, LoopTick(LoopId)
  └── Term: Jump(BlockId), Branch(Slot, BlockId, BlockId), Return(Option<Slot>), Raise(UserErrorId)
```

### Mandatory PIR Verifier Invariants
1. **Structural & Target Validity:** All `BlockId` jump/branch targets and `exception_regions` are in-bounds; every block ends with a `Term`.
2. **Type & Slot Safety:** Every `Op`/`Term` operand slot is in-bounds and matches expected `TypeId`; `slots` are definitely initialized along all predecessor paths before use.
3. **Handle & Effect Integrity:** `RoutineId`, `ConstId`, `QueryId`, and `UserErrorId` handles are valid; `Call` targets obey `callee.effect <= caller.effect` and acyclic call DAG.
4. **Loop & Fuel Edge Safety:** Every back-edge / reachable loop contains a `LoopTick { loop_id }` and `FuelCheck`; no optimization may eliminate `LoopTick` or deadline checks.
5. **Pure-Only `UserError` Regions:** `Raise` and catch handler regions are permitted **only** when `routine.declared_effect == PURE`.
6. **Fail-Closed Decoding:** Unknown opcodes, unsupported PIR profile/version tags, and oversized allocations are rejected with bounded memory (no public untrusted PIR upload in initial `EP03`).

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

## 7. Differential Testing, Fuzzing & VARF Qualification (`EP03-B`)

1. **Differential Testing (`VST-C08`):**
   - Property-based tests (`proptest`) generate bounded pure VartaScript programs (arithmetic, `Decimal` rounding, `Option`, `List`, `record`, `if`/`while`/`for`, `UserError` try/except, nested calls) and assert exact equivalence between:
     1. Independent simple AST reference evaluator,
     2. PIR interpreter (unoptimized), and
     3. PIR interpreter (with constant folding).
2. **Fuzz Target (`vscript_pir_decode`):**
   - Dedicated libFuzzer target in `fuzz/` feeding arbitrary byte/structured PIR payloads into the PIR decoder + verifier (`>= 900s` clean run, bounded memory, zero panics/OOMs).
3. **`VST-T01..T07`, `VST-C01..C08` & Golden Fixtures (`G01–G04`) VARF Mapping:**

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

## 8. Exit Criteria for `EP03-B` Gate

1. `crates/varta-script` compiles with `#![forbid(unsafe_code)]`, zero cycle in workspace crate DAG, and zero `crates/`/`Cargo.toml` violations outside authorized `EP03-B` branch.
2. All `VST-T01..T07`, `VST-C01..C08`, and `G01–G04` fixtures pass, including negative and differential `proptest` suites.
3. `vscript_pir_decode` fuzz target passes `>= 900s` with zero crashes/leaks.
4. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace --all-features`, `cargo test --workspace --no-default-features`, and `python3 scripts/validate_governance.py --ci` pass.
