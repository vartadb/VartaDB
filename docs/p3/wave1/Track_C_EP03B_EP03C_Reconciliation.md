# Track C — `EP03-B` (PR #5) & `EP03-C` Architecture Reconciliation

**Document ID:** `WAVE1-TRACK-C-001`  
**Status:** `EP03-B` (`QUALIFICATION_PASS_AWAITING_OWNER_ACCEPTANCE`) | `EP03-C` (`ARCHITECTURE_PREPARATION_COMPLETE`)  
**Reconciles:** `/Users/daniel/DEV/VartaDB-wt-ep03b/docs/p3/EP03_B_*`, `/Users/daniel/DEV/VartaDB-wt-ep03c-prep/docs/p3/EP03_C_*`, and `VARTASCRIPT_COORDINATION_STATUS.md` without modifying sibling worktrees.

---

## 1. `EP03-B` (PR #5) Reconciliation & Acceptance Recommendation

- **Branch / Code:** `origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6` (frozen code SHA `9b6afddde6c40e51740832767eae59cdd44db3a0`).
- **Verified Evidence:**
  - **Specification Reconciliation (`B01`):** Resolved UTF-8 scalar `core.len(Text)` (no `Text[i]`), no `List`/`record` `==`, `core.some`/`core.require` (1/2-arg noncatchable `OptionMissing`)/`core.or_else`, explicit `-> ReturnType` + `Unit`, `raise error(code, msg)` (`PURE`-only `except UserError`), no shadowing, and `PURE < READ < WRITE` DAG effect lattice.
  - **`Decimal` `RoundingMode::Down` (`B02`):** Added toward-zero `RoundingMode::Down` in `crates/varta-types/src/value.rs` (distinct from `Floor`).
  - **Suites & Differential Proptest:** `22` `varta-script` test cases (`8` parser + `2` parser proptest + `11` `EP03-B` conformance + `1,024`-case differential AST-vs-PIR-vs-opt-PIR proptest + `2,048`-case generative pure runtime) + `11` `ep03_b_resource_audit` regressions: all `PASS`.
  - **Fuzzing (900s Linux GNU ASan):** `vscript_pir_decode` (`49831272805` on `9b6afdd`: `51,680,471` runs, `0` crashes, verifying OOB slot fix `49826073997`) + `vscript_parser` (`49826081078`): `PASS`.
  - **15-Min Soak (`ep03_b_soak_7933d715.log`):** `900.01s`, `37,934,468` exec ops, `0` unexpected errors, `peak_rss_kib = 4,000`.
  - **Workspace & CI:** `fmt`, `clippy -D warnings`, `--all-features`, `--no-default-features`, `--release`, `validate_governance.py --ci`, `varf` smoke/correctness: `PASS`. PR #5 (`49831229628`): `format_clippy`, `ubuntu-latest`, `windows-latest` `PASS`; `macos-latest` `CANCELLED` (covered by native `aarch64-apple-darwin` parity).
- **Recommendation:** **`GO` — Owner accept `VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE` and merge PR #5 into `phase-3-dev`.**

---

## 2. `EP03-C` Complete Database & Security Architecture (`VS-DB`)

1. **Acyclic Crate Boundary (`ADR-0022`):** `varta-script` depends only on `varta-types` and defines narrow `CompileBinder` / `ScriptHost` traits; `varta-core` implements adapters over `varta-sql`, `varta-vql`, `varta-ir`, `varta-query`, `varta-txn`, `varta-security`, `varta-catalog`.
2. **SQL / VartaQL Execution & Zero String Interpolation:**
   - Static literal templates with `:name` placeholders are lexed token-aware by `varta-sql` (`$1..$n`) / `varta-vql` (`$name`) tokenizers and bound out-of-band as `varta_types::Value` slots (`ValueExpr::Param`) with exact arity/key validation (`G05`).
   - Strict statement allowlist: `sql.query` / `vartaql.query` (`READ`: single `SELECT` / read query); `sql.exec` / `vartaql.exec` (`WRITE`: single `INSERT`/`UPDATE`/`DELETE`, execution deferred to `EP03-D`). Multi-statements, DDL, `BEGIN`/`COMMIT`/`ROLLBACK`, `BRANCH`, `RULE`, `UNDO` fail closed at bind time.
   - Prepared `QueryHandle` cache keyed by module SHA-256, tenant/db/branch, and schema/policy generation; invalidated fail-closed on DDL/RBAC/masking/`TD02` changes (`VST-Q07`).
3. **Database Transaction Integration & Rollback:**
   - Executes inside caller's `varta-txn` transaction (`SnapshotIsolation` or `Serializable`), inheriting tenant/db/branch (`M14` CoW branch isolation; no `BRANCH` DDL or `AsOfSpec` writes).
   - Supports Read Your Own Staged Writes (RYOW); noncatchable errors (`UserError` escaping `READ`/`WRITE`, `ResourceLimit`, `Conflict`, `ConstraintViolation`) mark managed transactions rollback-only and abort standalone transactions.
   - `TD02` VartaRules requiring `Serializable` fail closed if caller opened `SnapshotIsolation`. `TD03` VartaUndo (`VST-X10`) remains gated.
4. **Privilege Enforcement & Auditability:**
   - **Security Invoker Only** (no `SECURITY DEFINER` in V1): routine invoke permission is separate from underlying table/collection `READ`/`WRITE`.
   - `varta-security` `RowFieldPolicy` row filtering & masking + `VQL11` non-enumerating `Forbidden("access denied")` enforced at `authorize_ir_and_acquire_tenant`; revocation checked at query/commit barriers (`VST-S04`).
   - `ADR-0016` `ChainedAuditLog` records sanitized metadata (module rev, routine, effect, caller, correlation ID, budget counters — never raw args/secrets) fail-closed; `ADR-0017` `CdcStore` emits committed-only `main` events; WAL recovery never re-executes script code.
5. **Budgets, Cancellation, Determinism & Error Handling:**
   - Non-resettable unified limits (`min(tenant, admin, session, routine, txn)`): `1M` fuel, `16 MiB` live VM values, `32` call depth, `10k` loops, `100` queries, `5s` deadline, plus **streaming caps** (`1,000` rows / `4 MiB` result bytes) during `ScriptHost::execute_bound`.
   - Safe-point `check_cancelled()`, no locks across `.await`, bounded blocking/yields off Tokio reactor, `UnknownCommit` on post-commit ambiguity, and no hidden VM auto-retry.

---

## 3. Unresolved Owner Decisions Before `EP03-C` Code Starts
1. Merge **PR #5 (`EP03-B`)** into `phase-3-dev`.
2. Decide `FieldType::Date` vs `FieldType::Timestamp` metadata-only vs `varta-types` variant.
3. Confirm `VST-X09` standalone `WRITE` idempotency scope for `EP03-D`.
4. Confirm `TD03` (`VST-X10`) gate and continued exclusion of `EP04`/`EP05`/`EP06`/`VartaCache`.
- **Recommendation:** **`GO`** for `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE` review once PR #5 merges.
