# EP03-C Architecture Package — VartaScript Database Query & Security Integration

**Document:** `EP03-C-ARCH-001`  
**Status:** `PROPOSED` (Documentation-Only Architecture Preparation — **no production code authorized**)  
**Branch:** `p3/ep03-c-db-architecture-prep`  
**Gate:** `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE`  
**Governing Baselines:**
- [ADR-0022: EP03 VartaScript Typed Procedural Compiler and Bounded Runtime](../adr/0022-ep03-vartascript-compiler-and-runtime.md) (`PROPOSED`)
- [VartaScript_Language_Specification_V1.md](../plan/VartaScript_Language_Specification_V1.md) (`§7–§10`, `§12`)
- [VartaScript_Compiler_Architecture.md](../plan/VartaScript_Compiler_Architecture.md) (`§5.5`, `§6–§8`, `§9`)
- [VartaScript_Conformance_and_Testing_Specification.md](../plan/VartaScript_Conformance_and_Testing_Specification.md)
- [EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md](EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md)

---

## 1. Scope & Crate Boundary Invariants

`EP03-C` (`VS-DB` database integration) connects the pure `crates/varta-script` compiler and budgeted PIR stack-frame interpreter (`EP03-A` / `EP03-B`) to VartaDB's single query, transaction, and security engine without introducing a second query engine, second transaction coordinator, or cyclic crate dependencies.

### 1.1 Acyclic Crate Dependency Direction (`ADR-0022` §3)

```text
varta-types
   ▲
   ├── varta-script   (#![forbid(unsafe_code)]; pure compiler, PIR verifier, VM,
   │                   and narrow CompileBinder + ScriptHost traits)
   │
varta-core            (composition root)
   ├── depends on: varta-script, varta-sql, varta-vql, varta-ir,
   │               varta-query, varta-txn, varta-security, varta-catalog
   └── implements: CompileBinder & ScriptHost adapters
```

- **Hard Invariant:** `crates/varta-script` MUST NOT depend on `varta-core`, `varta-sql`, `varta-vql`, `varta-ir`, `varta-query`, `varta-txn`, `varta-security`, `varta-catalog`, `varta-server`, or `varta-protocol`.
- **Transport / Cache Exclusion:** Proposed `PRD V7` `VartaCache` / `VartaRESP` features are **NOT authorized** in `EP03`. `varta-script` and `EP03-C` adapters remain completely transport- and cache-tier-agnostic.
- **No `unsafe`:** `#![forbid(unsafe_code)]` remains enforced across all workspace crates.

---

## 2. Token-Aware Parameter Binding (`:name` → `$1..$n` / `$name`)

VartaScript source templates (`sql.query[T]`, `sql.exec`, `vartaql.query[T]`, `vartaql.exec`) use static string literals with named `:name` placeholders and an exact named binding map (`{name: expr}`), whereas:
- `crates/varta-sql/src/lib.rs` (`SqlTokenKind::Param`) tokenizes positional `$<digits>` (`$1`, `$2`, ...), and
- `crates/varta-vql` uses `$name` parameter bindings.

### 2.1 Prohibition of String Interpolation
Raw string substitution or `format!`-style interpolation of parameter values or identifiers into SQL/VartaQL text is **strictly prohibited** (`R-VS-01`, `VST-Q03`). Any non-literal template expression or dynamic identifier construction fails at compile time.

### 2.2 Token-Aware Dialect Translation Algorithm (`CompileBinder` in `varta-core`)
1. **Static Literal Verification:** `varta-script` guarantees the query template is a compile-time string literal and the binding argument is a static record/map literal `{k1: expr1, ...}` with unique keys.
2. **Dialect Lexing:** `CompileBinder` lexes the template literal using the target dialect's real tokenizer (`varta-sql` lexer or `varta-vql` lexer), **never** modifying tokens inside string literals, quoted identifiers, or comments.
3. **Placeholder Rewriting:**
   - **SQL (`sql.query[T]`, `sql.exec`):** Each unquoted `:name` parameter token is mapped deterministically to a 1-based positional slot `$1..$n` in first-appearance order. Repeated occurrences of the same `:name` reuse the **same** `$k` slot index.
   - **VartaQL (`vartaql.query[T]`, `vartaql.exec`):** Each `:name` parameter token is mapped deterministically to `$name` (matching `varta-vql` parameter binding).
4. **Exact Arity & Key Set Check:** At compile/bind time, the set of `:name` tokens extracted from the template MUST equal the set of keys in the binding map:
   - Missing binding key → compile/bind error (`VS-BIND-MISSING`).
   - Unused/extra binding key → compile/bind error (`VS-BIND-EXTRA`).
   - Duplicate binding key → compile error (`VS-BIND-DUP`).
5. **Typed Slot Binding:** Parameter values are passed out-of-band as typed `varta_types::Value` slots alongside the bound `varta-ir` plan—never concatenated into query text. Values containing quotes, SQL metacharacters, or comment delimiters (`G05`) cannot alter the parsed AST.

---

## 3. Shared `varta-ir` Integration & Statement Allowlist

Every `sql.*` and `vartaql.*` call is parsed and semantically bound **once** through `varta-sql` / `varta-vql` into `varta-ir` (`IrQuery` / `IrStatement` with `ValueExpr::Param`), then planned and executed by `varta-query`.

### 3.1 Allowed vs. Rejected Statement Classes

| Intrinsic | Effect | Allowed `varta-ir` / Dialect Statements | Rejected Statements (Fail Closed at Bind Time) |
|---|---|---|---|
| `sql.query[T](lit, map)` | `READ` | Single `SELECT` (`IrQuery` / `IrEffect::Read`) | Multi-statements (`;`), DDL (`CREATE`/`ALTER`/`DROP`), DML (`INSERT`/`UPDATE`/`DELETE`), `BEGIN`/`COMMIT`/`ROLLBACK`, branch/rule/undo admin commands, `EXPLAIN`/`PRAGMA` |
| `sql.exec(lit, map)` | `WRITE` | Single `INSERT`, `UPDATE`, or `DELETE` (`IrStatement` / `IrEffect::Write`) | Multi-statements, `SELECT`, DDL, transaction control, branch/rule/undo admin commands |
| `vartaql.query[T](lit, map)` | `READ` | Single read-only `varta-vql` query (`IrEffect::Read`) | Multi-statements, mutations, DDL, branch/rule/undo admin commands |
| `vartaql.exec(lit, map)` | `WRITE` | Single `varta-vql` mutation (`IrEffect::Write`) | Multi-statements, read-only queries, DDL, transaction/branch/rule/undo admin commands |

- **Effect Lattice Enforcement:** `PURE < READ < WRITE`. A `PURE` routine cannot call `sql.*` or `vartaql.*`; a `READ` routine cannot call `*.exec` (`G03`).
- **Affected Row Count:** `sql.exec` / `vartaql.exec` returns `Int` (`i64`) equal to the **actual** affected row count reported by `varta-query` execution, never an estimated plan row count.
- **No Cross-Database Access:** Queries are scoped to the caller's authenticated database, tenant, and branch.

---

## 4. Prepared Query Lifecycle & Cache Invalidation

`CompileBinder` produces an opaque `QueryHandle` (owned by `varta-core`, referenced by index in verified PIR `Op::Query { dst, handle, bindings }`).

### 4.1 Cache Key Composition
Prepared query entries and compiled module caches are bounded (configurable entry count and byte limit with LRU eviction) and keyed by:
1. Canonical module source SHA-256 + language version + profile (`VS-CORE` / `VS-DB`) + compiler ABI fingerprint.
2. Tenant / database / branch namespace identifier.
3. Catalog schema generation and policy/rule generation (covering `SEC-03` RBAC, `SEC-04`/`VQL11` row/field masking, `TD02` VartaRules, and `FK`/`CHECK`/`UNIQUE` constraints).
4. Security/visibility context hash (cache entries **never** authorize a caller; authorization is always rechecked against the live caller context).

### 4.2 Invalidation & Fail-Closed Rebind (`VST-Q07`)
- Any DDL change, schema generation bump, RBAC/masking policy change, or `TD02` rule update invalidates affected cached handles.
- Before executing a `QueryHandle`, `ScriptHost` verifies that the handle's schema/policy generation matches the active transaction snapshot/catalog generation. On mismatch, `varta-core` either rebinds cleanly under the caller's live permissions before any side effect or fails closed with `ErrorCode::Conflict` / `INVALID_QUERY`.
- In-flight invocations pin their exact module revision and never observe half-updated catalog state.

---

## 5. Typed Result Mapping (`Option[T]`, `record`, `Decimal`, `Date`, `Timestamp`)

Query results are mapped row-by-row from `varta_types::Value` into VartaScript's strict nominal types during streaming materialization, with **no implicit numeric, boolean, or string coercions**.

### 5.1 Type Mapping Matrix

| VartaScript Type | `varta_types::Value` / `FieldType` | Mapping & Validation Contract |
|---|---|---|
| `Int` | `Value::Int(i64)` / `FieldType::Int` | Exact `i64`; overflow in arithmetic is noncatchable `NumericOverflow`. |
| `Bool` | `Value::Bool(bool)` / `FieldType::Bool` | Exact `bool`; no `0`/`1` or `"true"` coercion. |
| `Text` | `Value::String(String)` / `FieldType::String` | Valid UTF-8; `core.len(Text)` counts Unicode scalar values. |
| `Bytes` | `Value::Bytes(Vec<u8>)` / `FieldType::Bytes` | Exact byte buffer; bounded by VM live value budget. |
| `Decimal` | `Value::Decimal(Decimal)` / `FieldType::Decimal` | Exact `i128` mantissa (`MAX_PRECISION=38`, `MAX_SCALE=38`; `VS-DB` profile may enforce scale `0..=18`). `decimal.divide` supports `"HALF_EVEN"` (`RoundingMode::HalfEven`), `"HALF_UP"` (`RoundingMode::HalfUp`), and `"DOWN"` (explicit toward-zero truncation, **never** aliased to `RoundingMode::Floor`). `Float` is rejected. |
| `Date` | `Value::Date(Date(i32))` / `FieldType::Date` (or `Timestamp` descriptor) | Because `crates/varta-sql/src/lib.rs` DDL currently maps `DATE` to `FieldType::Timestamp`, `VS-DB` projection descriptors MUST explicitly distinguish `Value::Date` vs `Value::Timestamp` and reject mismatched runtime values rather than silently coercing. |
| `Timestamp` | `Value::Timestamp(Timestamp(i64))` / `FieldType::Timestamp` | UTC nanoseconds since epoch; explicit timezone/UTC binding only. |
| `Option[T]` | `Value::Null` → `None`; `Value::T` → `Some(T)` | SQL `NULL` maps to `Option[T]::None` iff target field is `Option[T]`; `NULL` into non-optional `T` fails closed (`TypeError`). VartaQL `Missing` on typed record projections is **rejected** unless explicitly normalized in the query (`VST-Q04`). |
| `record R` | Projected columns / fields | Exact arity, field names, and field types must match `record R` declaration; extra or missing projected columns fail at bind time. |

---

## 6. Transaction Ownership, `TD02` Rules, `M14` Branches, and `TD03` Undo

### 6.1 Single Transaction Coordinator (`VS09`)
- **Caller Transaction Inheritance:** Every `READ` or `WRITE` invocation executes inside the authenticated caller's transaction (`varta-txn`), inheriting its `IsolationLevel` (`SnapshotIsolation` or `Serializable`), database, tenant, and branch.
- **Managed vs. Standalone Invocation:**
  - *Managed:* Joins caller transaction; return value is provisional until caller commits. Scripts **cannot** execute `COMMIT`, `ROLLBACK`, `SAVEPOINT`, or open nested/secondary transactions.
  - *Standalone (when host-approved):* Host opens one `varta-txn` transaction via existing engine APIs, runs the script, and commits only if all validations succeed.
- **Read Your Own Staged Writes (RYOW):** Queries inside a `WRITE` procedure observe earlier uncommitted writes staged in the same transaction (`VST-X01`).
- **Noncatchable Abort:** Any noncatchable error (runtime budget exhaustion, `UserError` escaping a `READ`/`WRITE` routine, constraint failure, SSI conflict, `TD02` rule failure) marks a managed transaction rollback-only and aborts standalone transactions (`VST-X02`).

### 6.2 `M15` SSI & `TD02` VartaRules Enforcement
- **No Silent Isolation Downgrade or Upgrade:** If `TD02` VartaRules or governing policy requires `Serializable` and the caller explicitly began `SnapshotIsolation`, execution **fails closed** (`VST-X05`). Auto-commit standalone invocations select `Serializable` when required by `TD02` rules.
- **Uniform SSI Tracking:** All point reads, index range scans, composite reads, and `FK`/`CHECK`/`UNIQUE` checks performed via `ScriptHost` register in `varta-txn`'s SSI tracker (`record_read_point`, `record_read_index_range`, etc.). Serialization conflicts surface as `ErrorCode::Conflict` (`SQLSTATE 40001`).

### 6.3 `M14` Temporal & CoW Branch Context
- **Branch Isolation:** Scripts execute strictly within the caller's active branch (`main` or named CoW branch). Cross-branch queries, `BRANCH CREATE/MERGE/DROP`, and writes to historical `AsOfSpec` snapshots are rejected at bind/execution time (`VST-X07`).
- **CDC Watermark Separation:** `ADR-0017` CDC remains main-only; branch commits do not emit main CDC events.

### 6.4 `TD03` VartaUndo Boundary
- `TD03` (`VartaUndo`) remains a **separately authorized** preview/approve/execute compensation workflow (currently in local qualification on `p3/td03-vartaundo`, not yet owner-accepted on `phase-3-dev`).
- VartaScript exposes **no** builtin or template syntax to approve, trigger, or bypass `VartaUndo`.
- `VST-X10` (compensating script-generated commits via `VartaUndo`) remains **gated** until `TD03` receives owner acceptance.

---

## 7. Security, RBAC, Masking, Audit, and CDC

### 7.1 Security Invoker Only (`SEC-03`, `SEC-04`, `VQL11`)
- **No `SECURITY DEFINER` in V1:** Execution always uses the caller's authenticated `SecurityContext` (identity, roles, tenant, database, branch).
- **Privilege Separation:** Permission to deploy or invoke a VartaScript routine does **not** grant `SELECT`/`INSERT`/`UPDATE`/`DELETE` on underlying tables/collections (`VST-S01`).
- **Tenant & Branch Isolation:** Cross-tenant or cross-database access via literals, arguments, or prepared handles is denied (`VST-S02`).

### 7.2 Non-Enumerating Row/Field Masking (`VQL11`, `VST-S03`)
- All `sql.*` and `vartaql.*` queries pass through `varta-security` row-level filters and field-level masking.
- Masked fields cannot leak through `WHERE` predicates, `ORDER BY`, aggregates, `affected_rows`, or error messages.
- Permission and masking rejections surface with non-enumerating `ErrorCode::Forbidden` (`"access denied"`), indistinguishable from unauthorized/missing-object paths (`VQL11`).
- Revocation between invoke, query, and commit is enforced at `ScriptHost` query/commit barriers (`VST-S04`).

### 7.3 `ADR-0016` Audit & `ADR-0017` Committed-Only CDC (`VST-S08`)
- **Audit (`ADR-0016`):** Every script invocation emits a structured audit record containing module revision, routine name, effect class, caller identity, correlation ID, and sanitized outcome/budget counters—**never** raw argument values, bind parameters, or secrets. Audit write failure fails closed per `ADR-0016`.
- **CDC (`ADR-0017`):** Only committed underlying mutations on `main` emit CDC events. Aborted or rolled-back script transactions emit **zero** CDC events.
- **WAL Replay Invariant:** WAL crash recovery replays committed storage mutations and metadata only; procedural VartaScript code is **never** re-executed during recovery.

---

## 8. Cancellation, Streaming Budgets, Async Boundary, Error Mapping, and Retry

### 8.1 Unified Non-Resettable Budgets & Streaming Materialization
Effective limits are `min(tenant, admin, session, routine, transaction)` defaults (`ADR-0022` §2 D4):
- Source: `256 KiB`, AST nodes: `50,000`, parse depth: `128`, call depth: `32`, loop/list bound: `10,000`, instruction fuel: `1,000,000`, live VM values: `16 MiB`, query calls: `100`, wall-clock deadline: `5s`.
- **Streaming Query Caps (`1,000` rows, `4 MiB` result bytes):** `ScriptHost::execute_bound` MUST consume results from `varta-query` via a bounded streaming/iterator adapter and abort immediately when row count exceeds `1,000` or materialized byte size exceeds `4 MiB` (`VST-Q06`, `R-VS-03`). Post-filtering after unbounded materialization is **forbidden**.
- **Async / Tokio Boundary:** CPU-bound PIR interpretation runs without holding synchronous locks across `.await` and without blocking Tokio reactor threads indefinitely (using bounded blocking workers or cooperative fuel-quantum yields).
- **Cancellation (`VST-S07`):** `ScriptHost::check_cancelled()` is polled at safe points (fuel quanta, loop ticks, pre-query, pre-commit).

### 8.2 Runtime-to-Database Error Mapping (`VS10`)

| Source Error | Catchable in `PURE`? | Catchable in `READ`/`WRITE`? | Mapped `varta_types::ErrorCode` / Outcome |
|---|---|---|---|
| `raise error(code, msg)` (`UserError`) | Yes (`except UserError as e`) | **No** (escapes & aborts txn) | `AssertionFailed` / `ContractViolation` (sanitized literal code/msg, correlation ID) |
| Parameter / bind / projection type mismatch | No | No | `InvalidQuery` / `TypeError` |
| RBAC / tenant / masking denial | No | No | `Forbidden` (`"access denied"`, non-enumerating) |
| SSI write-skew / phantom conflict | No | No | `Conflict` (`SQLSTATE 40001`) |
| `TD02` VartaRules / `FK` / `CHECK` / `UNIQUE` | No | No | `ConstraintViolation` / `ContractViolation` |
| Fuel / memory / row / byte / query cap | No | No | `ResourceLimit` |
| Wall-clock deadline | No | No | `DeadlineExceeded` |
| Caller / client cancellation | No | No | `Cancelled` |
| Ambiguous post-commit outcome | No | No | `UnknownCommit` (do **not** misreport as rollback) |

### 8.3 Retry & Idempotency Semantics
- **No Hidden VM Auto-Retry:** The VartaScript VM never retries failed queries or transactions internally.
- **Whole-Invocation Host Retry (`VST-X09`):** A host may retry a standalone `WRITE` invocation on transient `Conflict` (`SQLSTATE 40001`) **only** when a durable request/outcome idempotency contract is active, covering `(idempotency_key, module_revision, canonical_args, tenant_db_branch)` atomically with a fresh transaction. Mismatched payload/version for an existing key MUST be rejected.
- **Post-Commit Cancellation / Timeout:** If cancellation or timeout occurs after durable commit, `ScriptHost` reports `UnknownCommit` / recoverable status via the idempotent outcome inquiry rather than falsely reporting rollback (`VST-X08`, `VST-S07`).
