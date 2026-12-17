# Track C — `EP03-B` (PR #5) Acceptance Recommendation & `EP03-C` Architecture Review

**Document ID:** `WAVE2-TRACK-C-001`  
**Status:** `EP03-B` (`QUALIFIED_AWAITING_OWNER_ACCEPTANCE`) | `EP03-C` (`AT_VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE`)  
**Branch:** `p3/parallel-prep` | **Reconciles:** `WAVE1-TRACK-C-001`, `origin/p3/ep03-b-compiler-runtime` (`fbb4ed6`, frozen code `9b6afdd`), `p3/ep03-c-db-architecture-prep`  
**Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | `#![forbid(unsafe_code)]`

---

## 1. `EP03-B` (PR #5) Reconciliation & Owner Acceptance Recommendation

### Verified Qualification Evidence (Recorded from `EP03-B` Closure Package)
- **Branch / Frozen Code:** `origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6` (frozen code SHA `9b6afddde6c40e51740832767eae59cdd44db3a0`).
- **Specification Alignment (`B01` & `B02`):**
  - UTF-8 scalar `core.len(Text)` (removed `Text[i]` indexing); removed `List`/`record` `==`; added `core.some`, `core.require` (1/2-arg noncatchable `OptionMissing`), `core.or_else`; explicit `-> ReturnType` + `Unit`; `raise error(code, msg)` (`PURE`-only `except UserError`); no variable shadowing; `PURE < READ < WRITE` DAG effect lattice.
  - Added toward-zero `RoundingMode::Down` in `crates/varta-types/src/value.rs` (distinct from `Floor`).
- **Test & Differential Proptest Coverage:**
  - `22` `varta-script` tests (`8` parser + `2` parser proptest + `11` `EP03-B` conformance + `1,024`-case differential AST-vs-PIR-vs-opt-PIR proptest + `2,048`-case generative pure runtime) + `11` `ep03_b_resource_audit` regressions: **`PASS`**.
- **Fuzzing (900s Linux GNU ASan):**
  - `vscript_pir_decode` (`49831272805` on `9b6afdd`: `51,680,471` runs, `0` crashes, verifying OOB slot fix `49826073997`) + `vscript_parser` (`49826081078`): **`PASS`**.
- **15-Minute Soak (`ep03_b_soak_7933d715.log`):**
  - `900.01s`, `37,934,468` exec ops, `0` unexpected errors, `peak_rss_kib = 4,000`.
- **Workspace & CI:**
  - `fmt`, `clippy -D warnings`, `--all-features`, `--no-default-features`, `--release`, `validate_governance.py --ci`, `varf` smoke/correctness: **`PASS`**.
  - PR #5 CI (`49831229628`): `format_clippy`, `ubuntu-latest`, `windows-latest` **`PASS`**; `macos-latest` `CANCELLED` (covered by native `aarch64-apple-darwin` parity).

### Independent Owner Acceptance Recommendation (`EP03-B`)
- **Recommendation:** **`GO` — Owner accept `VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE` and merge PR #5 (`origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6`) into `phase-3-dev`.**

---

## 2. `EP03-C` Architecture Review (`VS-DB` Database & Security Integration)

This review stops at **`VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE`** (no `EP03-C` Rust code authored on `p3/parallel-prep`).

### 2.1 Acyclic Crate & Policy Boundary (`ADR-0022`)
- `varta-script` depends **only** on `varta-types` and exposes narrow traits `CompileBinder` and `ScriptHost`.
- `varta-core` implements `CompileBinder` and `ScriptHost` over `varta-sql`, `varta-vql`, `varta-ir`, `varta-query`, `varta-txn`, `varta-security`, and `varta-catalog`.
- Every script-initiated query or mutation routes through the single `varta-ir` semantic binder and `authorize_ir_and_acquire_tenant`.

### 2.2 SQL / VartaQL Execution & Zero String Interpolation (`VST-Q01`..`VST-Q07`)
- **Static Literal Templates Only:** `sql.query` / `sql.exec` / `vartaql.query` / `vartaql.exec` accept only compile-time string literals with `:name` placeholders. Dynamic string concatenation or interpolation is rejected at compile time.
- **Token-Aware Parameter Binding (`G05`):** `varta-sql` (`$1..$n`) and `varta-vql` (`$name`) lexers rewrite `:name` placeholders out-of-band into `varta_types::Value` slots (`ValueExpr::Param`) with exact arity, key, and type validation.
- **Strict Statement Allowlist:**
  - `READ` (`sql.query` / `vartaql.query`): single `SELECT` / read query only.
  - `WRITE` (`sql.exec` / `vartaql.exec`): single `INSERT` / `UPDATE` / `DELETE` only (full `WRITE` execution deferred to `EP03-D`).
  - Multi-statements, DDL, `BEGIN`/`COMMIT`/`ROLLBACK`, `BRANCH`, `RULE`, `UNDO`, and `AsOfSpec` writes fail closed at bind time.
- **Prepared `QueryHandle` Cache (`VST-Q07`):** Keyed by `(module_sha256, tenant_id, db_id, branch_id, schema_generation, policy_generation)`; invalidated fail-closed on any DDL, RBAC, `RowFieldPolicy`, or `TD02` change.

### 2.3 Transaction Integration, RYOW & Rollback Semantics (`VST-X01`..`VST-X10`)
- **Caller Transaction Inheritance:** Routines execute inside the caller's `varta-txn` transaction (`SnapshotIsolation` or `Serializable`), inheriting `(tenant_id, db_id, branch_id)` (`M14` CoW branch isolation).
- **Read Your Own Writes (RYOW):** Queries inside a routine observe uncommitted staged writes from the same transaction.
- **Rollback-Only & Abort Rules:** Noncatchable errors (`UserError` escaping `READ`/`WRITE`, `ResourceLimit`, `Conflict` / `SQLSTATE 40001`, `ConstraintViolation`, `Forbidden`) mark managed transactions **rollback-only** and abort standalone transactions immediately.
- **Rule & Undo Gates:** `TD02` VartaRules requiring `Serializable` fail closed if caller opened `SnapshotIsolation`. `TD03` VartaUndo (`VST-X10`) remains gated.

### 2.4 Privilege Enforcement & Auditability (`VST-S01`..`VST-S08`)
- **Security Invoker Only (V1):** No `SECURITY DEFINER` in V1. Calling a routine requires explicit routine `EXECUTE` permission **and** underlying collection `READ`/`WRITE` permissions for the invoking principal.
- **Row & Field Policies (`VQL11`):** `varta-security::RowFieldPolicy` row filtering and field masking + non-enumerating `Forbidden("access denied")` are enforced at `authorize_ir_and_acquire_tenant`; permission revocation is re-checked at query and commit barriers (`VST-S04`).
- **Audit & CDC (`ADR-0016` / `ADR-0017`):** `ChainedAuditLog` records sanitized execution metadata (`module_rev`, `routine`, `effect`, `caller`, `correlation_id`, `budget_counters` — never raw arguments or secrets) fail-closed. `CdcStore` emits committed-only `main` branch events. WAL recovery **never** re-executes VartaScript code.

### 2.5 Budgets, Cancellation, Determinism & Error Handling
- **Unified Non-Resettable Budgets:** Effective limit = `min(tenant, admin, session, routine, txn)` across:
  - `1,000,000` VM fuel units
  - `16 MiB` live VM heap values
  - `32` call stack depth
  - `10,000` loop iterations
  - `100` SQL/VartaQL queries per invocation
  - `5s` wall-clock deadline
  - **Streaming Result Caps:** `1,000` rows / `4 MiB` result bytes during `ScriptHost::execute_bound` (prevents OOM from unbounded `SELECT *`).
- **Async & Concurrency Safety:** Safe-point `check_cancelled()` at loop/call/query boundaries; zero synchronous locks held across `.await`; blocking work off Tokio reactor threads; `UnknownCommit` surfaced on post-commit transport ambiguity; zero hidden VM auto-retries on `40001`.

---

## 3. Gate Stop: `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE`

**Status:** **STOPPED AT GATE** (awaiting owner sign-off on):
1. Merge **PR #5 (`EP03-B`)** into `phase-3-dev`.
2. Approve `FieldType::Date` vs `FieldType::Timestamp` (metadata-only vs `varta-types` variant).
3. Confirm `VST-X09` standalone `WRITE` idempotency scope for `EP03-D`.
4. Confirm `TD03` (`VST-X10`) gate and continued exclusion of `EP04`/`EP05`/`EP06`/`VartaCache` from `EP03-C`.

**Track C Recommendation:** **`GO`** for PR #5 merge and `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE` owner approval.
