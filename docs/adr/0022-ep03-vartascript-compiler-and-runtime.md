# ADR-0022: EP03 VartaScript Typed Procedural Compiler and Bounded Runtime

- **Status:** `PROPOSED` (Architecture Approval Gate — no production code authorized)
- **Date:** 2026-12-16
- **Milestone:** `EP03` (`EP03-A` through `EP03-E`; PRD V6 §10C, `VS01–VS20`)
- **Baseline:** `phase-3-dev` (`fc7197b07b2fea6aba351e328f3bd1e890ad5b49`), workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`
- **Companions:** [VartaScript_Language_Specification_V1.md](../plan/VartaScript_Language_Specification_V1.md), [VartaScript_Compiler_Architecture.md](../plan/VartaScript_Compiler_Architecture.md), [VartaScript_Conformance_and_Testing_Specification.md](../plan/VartaScript_Conformance_and_Testing_Specification.md)

---

## 1. Context

PRD V5 §10A (`EP03`) and PRD V6 §10C (`VS01–VS20`) define VartaScript (`.vts`, language ID `vartascript` `1.0`) as a statically typed, Python-inspired procedural database language for reusable business logic close to data, implemented in safe Rust (`#![forbid(unsafe_code)]`) without embedding CPython, LLVM, WASM, or a second query/transaction engine.

Stage A auditing against the `phase-3-dev` (`fc7197b`) codebase identified four concrete reconciliation items that this ADR resolves before implementation:

1. **SQL Parameter Placeholder Syntax (`:name` vs `$1`):**
   - `VartaScript_Language_Specification_V1.md` uses named `:name` placeholders in embedded SQL templates (e.g., `WHERE id = :id`, `{id: account_id}`), whereas `crates/varta-sql/src/lib.rs` (`SqlTokenKind::Param`) currently tokenizes only positional `$<digits>` (`$1`, `$2`, ...) and `crates/varta-vql` uses `$name` bindings.
2. **Exact `Decimal`, `RoundingMode`, `Date`, and `Timestamp` Alignment:**
   - `crates/varta-types/src/value.rs` defines `Decimal` (`i128` mantissa, `MAX_PRECISION = 38`, `MAX_SCALE = 38`), `Timestamp(i64)` (UTC nanoseconds), and `Date(i32)` (days since epoch).
   - `varta_types::RoundingMode` currently provides `HalfEven`, `HalfUp`, and `Floor`, whereas VartaScript specifies `"HALF_EVEN"`, `"HALF_UP"`, and `"DOWN"` (toward zero; distinct from `Floor` for negative numbers).
   - `crates/varta-sql/src/lib.rs` DDL currently maps both `DATE` and `TIMESTAMP` columns to `FieldType::Timestamp`.
3. **TD02 / TD03 Baseline State:**
   - `TD02` (`VartaRules`) is `OWNER_APPROVED` at `40bcb8e`.
   - `TD03` (`VartaUndo`) is in local qualification on `p3/td03-vartaundo` (`ede2a10`) and is not yet owner-accepted on `phase-3-dev`.
4. **Acyclic Crate DAG (`scripts/validate_governance.py --ci`):**
   - All 14 existing workspace crates enforce `#![forbid(unsafe_code)]` and acyclic `varta-*` dependencies.

---

## 2. Decisions

### D1. Two-Tier IR Architecture (Typed PIR + Shared `varta-ir`)
- Introduce a dedicated pure-Rust compiler/runtime crate `crates/varta-script` (`#![forbid(unsafe_code)]`) depending only on `varta-types` (plus std/approved workspace dependencies).
- Compile `.vts` source through: Bounded Lexer (UTF-8, 4-space indent, `INDENT`/`DEDENT`) → Pratt/Iterative Parser (arena AST, depth <= 128, nodes <= 50k) → Name/Type/Effect Checker (`PURE < READ < WRITE`, acyclic call DAG) → **Typed Procedural IR (PIR)** (explicit basic blocks, typed slots, terminators, structured `UserError` edges in `PURE` routines only, mandatory `LoopTick`/`FuelCheck`).
- **Invariant:** PIR expresses procedural control flow only; it is **not** a second database query IR. Every `sql.*` / `vartaql.*` template is parsed and bound once via `varta-sql` / `varta-vql` into `varta-ir`, and executed through `varta-query` + `varta-txn` + `varta-security`.

### D2. Token-Aware Query Template Bridge (`:name` → `varta-ir` Params)
- Preserve `:name` named placeholders in VartaScript source templates and `{name: expr}` binding maps for readability and static arity/name checking.
- In `EP03-C`, implement a token-aware SQL/VartaQL template binder adapter in `varta-core` (outside `varta-script` to keep `varta-script` decoupled from `varta-core`/`varta-sql`/`varta-vql` cycles) that:
  1. Lexes the static template literal using the target dialect's tokenizer (never raw string substitution, never touching string literals or comments).
  2. Maps each `:name` token deterministically to positional `$1..$n` (`varta-sql`) or `$name` (`varta-vql`), reusing the same slot index if `:name` appears multiple times, and rejects any unreferenced or missing binding key at compile/bind time.
  3. Rejects multi-statements, DDL, transaction control (`BEGIN`/`COMMIT`/`ROLLBACK`), branch/rule/undo admin statements, and dynamic identifiers regardless of spelling.

### D3. Exact Type Mapping & `RoundingMode::Down`
- Map VartaScript `Decimal` directly to `varta_types::Decimal` (with profile-enforced scale `0..=18` for `VS-DB` where configured), `Int` to checked `i64`, `Bool` to `bool`, `Text` to `String`, `Bytes` to `Vec<u8>`, `Date` to `varta_types::Date`, and `Timestamp` to `varta_types::Timestamp`.
- Add explicit toward-zero truncation (`RoundingMode::Down` or explicit `truncate_toward_zero` helper in `varta-script` / `varta-types`) rather than aliasing `"DOWN"` to `RoundingMode::Floor`.
- Prohibit `Float` and implicit numeric/boolean/string coercions.
- Map SQL `NULL` to `Option[T]::None`; reject VartaQL `Missing` on typed record projections unless explicitly normalized by the query. Handle `FieldType::Timestamp` vs `Value::Date` explicitly in the `VS-DB` projection descriptor.

### D4. Budgeted Stack-Frame Interpreter & Async Boundary
- Execute verified PIR in an iterative frame interpreter (no native/JIT, no CPython, no WASM, no recursive host callbacks).
- Enforce unified non-resettable budgets: `256 KiB` source, `50k` AST nodes, `128` parse depth, `32` call depth, `10k` loop/list bound, `1M` fuel, `16 MiB` live VM values, `1k` rows / `4 MiB` result bytes (enforced during streaming materialization), `100` query calls, `5s` wall-clock deadline, plus `check_cancelled()`.
- Any budget exhaustion, overflow, or engine error is **noncatchable**, immediately terminates execution, and marks a managed transaction rollback-only.
- **Tokio invariant:** CPU-bound interpretation runs without holding synchronous locks across `.await` and without blocking Tokio reactor threads indefinitely (bounded blocking pool or cooperative yield per fuel quantum).

### D5. Security, Transaction, Audit, CDC, and Milestone Boundaries
- **Security Invoker Only:** Execution inherits caller identity, tenant, database, branch, RBAC grants, and row/field masking (`SEC-03`, `SEC-04`, `VQL11`). Compiler never prefetches data under author privileges; errors and masking rejections remain indistinguishable to unauthorized callers (no hidden-data oracle).
- **Single Transaction Coordinator:** Inherit caller transaction (`SnapshotIsolation` or `Serializable`), auto-upgrade/fail-closed per `TD02` `VartaRules` and `M15` SSI. No `COMMIT`/`ROLLBACK` inside scripts; no hidden auto-retry inside the VM.
- **Audit & CDC:** Emit `ADR-0016` audit events (module revision, requester, correlation ID, sanitized outcome; never raw arguments/secrets) and `ADR-0017` committed-only CDC for underlying data mutations. WAL replay never re-executes procedural script code.
- **Gated Sibling Milestones:**
  - `EP06` (`VS-DEPLOY`): Persistent catalog storage, `CREATE/ALTER/DROP/CALL`, `EXECUTE` grants, and backup/upgrade format migration remain gated on `EP06`.
  - `EP04` (`VS-TRIGGER`) & `EP05` (`VS-ASYNC`): Row triggers and outbox/scheduler remain separately gated.
  - `TD03` (`VartaUndo`): `VST-X10` remains gated until `TD03` receives owner acceptance.

---

## 3. Crate Dependency Direction

```text
varta-types
   ▲
   ├── varta-script (pure compiler, AST, type/effect checker, PIR, verifier, pure VM, narrow ScriptHost trait)
   │
varta-core (existing composition root)
   ├── depends on varta-script + varta-sql + varta-vql + varta-ir + varta-query + varta-txn + varta-security + varta-catalog
   └── implements ScriptHost & CompileBinder adapters
```

No cycle is introduced into `varta-query`, `varta-txn`, `varta-ir`, `varta-sql`, or `varta-vql`.

---

## 4. Consequences

- **Positive:** Single query/transaction/security/audit engine preserved; deterministic bounded execution; zero `unsafe`; clean incremental vertical slices (`EP03-A..E`).
- **Trade-offs:** Interpreter throughput is lower than compiled bytecode/JIT (acceptable for initial `EP03`; bytecode VM deferred to a future ADR only after measured need); `:name` templates require a token-aware bridge to `varta-sql`'s `$1` parameters.
- **Risks & Mitigations:** See [EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md](../p3/EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md) §6.
