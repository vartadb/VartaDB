# EP03-C Implementation Plan — Query, Binding & Security Integration

**Document:** `EP03-C-PLAN-001`  
**Status:** `PROPOSED` (Documentation-Only Architecture Preparation — **no production code authorized**)  
**Branch:** `p3/ep03-c-db-architecture-prep`  
**Gate:** `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE`  
**Prerequisites:** `EP03-A` (`p3/ep03-a-parser`) and `EP03-B` (`p3/ep03-b-compiler-runtime`) accepted, plus owner approval of `EP03-C` architecture package.

---

## 1. Trait Boundaries (`varta-script` ↔ `varta-core`)

To preserve the acyclic workspace DAG (`ADR-0022` §3), `crates/varta-script` defines two narrow, synchronous/yield-safe trait boundaries, and `crates/varta-core` provides the concrete implementations backed by `varta-sql`, `varta-vql`, `varta-ir`, `varta-query`, `varta-txn`, `varta-security`, and `varta-catalog`.

### 1.1 `CompileBinder` (Compile-Time Query & Projection Binding)
Owned by `varta-script` (trait) and implemented in `varta-core`:
- **Inputs:** `DialectKind` (`Sql` | `VartaQl`), `ExpectedEffect` (`Read` | `Write`), static query template `&str`, declared parameter names `&[&str]`, and optional expected nominal `RecordDescriptor` (field names + `ScriptType`, distinguishing `Date` vs `Timestamp` and `Option[T]` vs `T`).
- **Responsibilities:**
  1. Lex the template with `varta-sql` or `varta-vql` tokenizer (never touching string literals or comments).
  2. Translate `:name` placeholders to `$1..$n` (`varta-sql`) or `$name` (`varta-vql`), verifying exact 1-to-1 key coverage against declared parameter names.
  3. Parse and lower once into `varta-ir` (`IrQuery` or `IrStatement`), enforcing the statement allowlist (rejecting multi-statements, DDL, txn control, branch/rule/undo admin, and mismatched `READ`/`WRITE` effects).
  4. Validate output column/field arity, names, and types against `RecordDescriptor` (for `*.query[T]`).
  5. Return an opaque `QueryHandle` + binding metadata (schema/policy generation) for PIR embedding.

### 1.2 `ScriptHost` (Runtime Execution, Budgeting & Cancellation)
Owned by `varta-script` (trait) and implemented in `varta-core`:
- **Inputs:** `QueryHandle`, bound `Vec<Value>` (positional or named), and mutable `ExecutionBudget` (`rows`, `bytes`, `query_calls`, `fuel`, `deadline`).
- **Responsibilities:**
  1. Verify caller `SecurityContext` (RBAC, tenant, database, branch) and check `QueryHandle` schema/policy generation against the active transaction snapshot (rebind or fail closed on stale metadata).
  2. Execute the bound `varta-ir` plan inside the caller's `varta-txn` transaction (or read snapshot) via `varta-query`, registering SSI reads/predicates as required.
  3. Stream rows through a bounded materialization adapter that aborts immediately if `rows > 1,000` or `bytes > 4 MiB` (after `SEC-04`/`VQL11` row/field masking is applied).
  4. Map `Value::Null` → `Option::None`, reject VartaQL `Missing` on typed projections, and enforce `Date` vs `Timestamp` distinction.
  5. Poll `check_cancelled()` at safe points and map engine errors to sanitized `HostError` / `ErrorCode` without leaking masked fields or internal secrets.

---

## 2. No Privilege Escalation Guarantee (Security Invoker Only)

1. **Zero Compile-Time Data Access:** `CompileBinder` binds against catalog schema metadata under caller visibility rules; it never prefetches table rows or executes queries under author privileges.
2. **Caller-Scoped Execution:** `ScriptHost` always executes using the invoking session's `SecurityContext`. Routine invoke permission (`EP06` future grant) is strictly separate from `SELECT`/`INSERT`/`UPDATE`/`DELETE` object grants.
3. **Non-Enumerating Masking:** `varta-security` row filters and field masking are evaluated inside `varta-query` before `ScriptHost` materializes any `Value`. Unauthorized or masked paths return `ErrorCode::Forbidden` (`"access denied"`), preventing predicate, aggregate, or error-message inference (`VST-S03`).
4. **Revocation Barriers:** `ScriptHost` re-verifies caller authorization at query invocation and commit boundaries (`VST-S04`).

---

## 3. Staged `EP03-C` Vertical Slices

Each slice must compile cleanly with `#![forbid(unsafe_code)]`, include positive + negative + regression tests, and leave `EP03-D` write-commit features (`TD02` write rules, crash-recovery failpoints, `VST-X01..X10`) cleanly separated for `EP03-D`.

| Slice | Scope | Key Deliverables & Tests |
|---|---|---|
| **C1: `CompileBinder` & Token-Aware `:name` Bridge** | Define `CompileBinder` trait in `varta-script`; implement SQL (`:name` → `$1..$n`) and VartaQL (`:name` → `$name`) token-aware rewriter in `varta-core`; reject string interpolation, missing/extra/duplicate keys, DDL, multi-statements, and txn/admin commands. | Unit + negative tests for quotes/comments/metacharacters (`VST-Q03`, `VST-Q05`, `G05`). |
| **C2: `ScriptHost` Read-Only Execution & Streaming Caps** | Define `ScriptHost` trait in `varta-script`; wire `sql.query[T]` and `vartaql.query[T]` to `varta-query` inside caller read snapshot/txn; implement streaming row (`1,000`) and byte (`4 MiB`) materialization caps and `query_calls` (`100`) budget. | `VST-Q01`, `VST-Q02`, `VST-Q06` (fail-closed on cap overflow, no post-filter truncation). |
| **C3: Typed Projection & `Option`/`Decimal`/`Date`/`Timestamp`** | Implement strict nominal `record` projection mapping (`Value::Null` → `Option::None`, reject `Missing`, explicit `Date` vs `Timestamp` descriptor check, `Decimal` scale/precision validation, no implicit coercions). | `VST-Q04` positive/negative projection tests across SQL and VartaQL. |
| **C4: Prepared Query Cache & Schema/Policy Invalidation** | Implement bounded LRU `QueryHandle` cache in `varta-core` keyed by source hash, tenant/db/branch, schema generation, and policy generation; fail closed or rebind on DDL/policy/rule change before side effects. | `VST-Q07` concurrent DDL/policy invalidation tests. |
| **C5: `SEC-03`/`SEC-04`/`VQL11` RBAC, Tenant, Masking & `M14` Context** | Enforce invoker-only RBAC, tenant/db/branch isolation, `M14` historical read-only / no branch-merge rules, non-enumerating `VQL11` row/field masking, revocation barriers, and `ADR-0016` sanitized audit events. | `VST-S01..S06`, `VST-S08` (oracle/leakage tests, sandbox/quota tests). |
| **C6: Cancellation, Tokio Boundary & Error Mapping** | Wire `check_cancelled()`, cooperative fuel-quantum yields / bounded blocking pool (no locks across `.await`), `ErrorCode` mapping, and SQL/VartaQL parity suite (`G05`). | `VST-S07` cancellation tests, `G05` parity fixtures, full regression run. |

---

## 4. `EP03-C` Exit Criteria

`EP03-C` is eligible for completion **only** when all of the following pass on the pinned target branch:
1. All `VST-Q01..Q07`, `VST-S01..S06`, `VST-S08`, and `G05` golden/negative/security tests pass with zero skipped assertions.
2. Full regression of `EP03-A`, `EP03-B`, and existing workspace suites (`M14`, `M15`, `TD02`, SQL/VartaQL).
3. Standard verification commands pass:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets --all-features -- -D warnings`
   - `cargo test --workspace --all-features`
   - `cargo test --workspace --no-default-features`
   - `python3 scripts/validate_governance.py --ci`
4. No `EP03-D` write-commit, `EP06` persistent catalog DDL, `EP04` trigger, `EP05` outbox, or `PRD V7` `VartaCache`/`VartaRESP` features are exposed.
