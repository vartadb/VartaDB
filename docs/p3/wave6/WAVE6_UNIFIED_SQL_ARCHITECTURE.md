# Wave 6 — Unified SQL Architecture Audit & Integration Design (Section 5)

**Document ID:** `WAVE6-UNIFIED-SQL-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | **License:** `Apache-2.0`  
**Normative Gate:** `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` (`BLOCKED` for formal ISO/IEC 9075:2023 conformance claims)  
**Scope:** Architectural audit of `crates/varta-engine-adapter/src/experimental_sql.rs` (`p3/wave4-qualification` @ `0a2f10e863` / `48cf11fcaf`) versus the native `varta-sql` -> `varta-ir` -> `varta-query` -> `varta-txn` -> `varta-storage` pipeline, and unified integration candidate design.

---

## 1. Executive Summary

`OD-W5-02` introduced `crates/varta-engine-adapter/src/experimental_sql.rs` (`176` lines) on `p3/wave4-qualification` (`0a2f10e863` / `48cf11fcaf`) to provide experimental, dependency-safe execution for four SQL constructs (`INFORMATION_SCHEMA.TABLES`, `SAVEPOINT`/`RELEASE SAVEPOINT`/`ROLLBACK TO`, `INSERT ... ON CONFLICT DO NOTHING`, and non-recursive `WITH <cte> AS (...)`) over `AdapterSession`. While `tests/wave5_advanced_sql_exp.rs` passed (`0.91s` local; Remote CI `50203597456` PASS), auditing the implementation reveals that **all four paths in `experimental_sql.rs` are string-rewriting adapter wrappers that bypass `varta-sql`, `varta-ir`, and `varta-query`**, and two of them (`SAVEPOINT` command-log replay and `WITH` persistent `cte_tmp_*` table materialization) introduce semantic divergence from `varta-txn` MVCC/SSI and `varta-catalog` isolation.

Per `AGENTS.md` ("Single Engine & Shared Policy: Preserve one Rust engine, one `varta-ir` semantic binder, and shared transaction/authorization pipelines"), `experimental_sql.rs` MUST remain strictly quarantined as an experimental adapter harness (`EXPERIMENTAL_PARTIAL`) and MUST NOT be promoted to production or `varta-core`. This document defines the exact wrapper-vs-native boundary and the unified native integration candidate design once `SQLC01` (Stop Gate 3) and `M17` prerequisites are cleared.

---

## 2. Wrapper vs. Native Path Audit

### 2.1 Native Engine Pipeline (`v0.2.0-dev` Baseline)

1. **`varta-sql` (`crates/varta-sql/src/lib.rs`):**
   - Tokenizes and parses SQL S1/S2 via `parse_sql_to_ir(input, limits)` with strict single-statement enforcement, `VqlLimits::max_query_bytes`, and fail-closed `ErrorCode::UnsupportedFeature` / `InvalidQuery`.
   - Already natively lowers non-recursive `WITH cte AS (SELECT ...) SELECT ...` (`parse_with_query` -> `IrQuery::ctes`) and 8 `INFORMATION_SCHEMA` views (`schemata`, `tables`, `columns`, `table_constraints`, `key_column_usage`, `referential_constraints`, `table_privileges`, `sql_features`).
   - Explicitly rejects `SAVEPOINT`, `RELEASE SAVEPOINT`, `ROLLBACK TO`, `ON CONFLICT`, `ALTER TABLE`, `MERGE`, `WITH RECURSIVE`, `WINDOW`/`OVER`, `FOR UPDATE`, and `RETURNING` with `UnsupportedFeature`.
2. **`varta-ir` (`crates/varta-ir/src/lib.rs`):**
   - Single typed IR (`IrStatement`, `IrQuery`, `IrStage`, `SemanticMode::Sql` / `SemanticMode::VartaQl`, Kleene `TruthValue`).
   - Enforces uniform authorization, projection binding, and `IrEffect` (`Read`, `Write`, `Catalog`, `Transaction`, `Explain`).
3. **`varta-query` (`crates/varta-query/src/planner.rs`, `executor.rs`):**
   - `plan_ir_statement` produces `PhysicalPlan` with cost estimation (`PlanCost`), keyset cursor validation (`KeysetCursor`), and `QueryAction` authorization.
   - `execute_in_txn` / `execute_in_txn_with_info_schema` / `execute_in_txn_with_stats` execute bounded by `ExecutionLimits` and `CancelToken`.
4. **`varta-txn` (`crates/varta-txn/src/coordinator.rs`, `mvcc.rs`, `ssi.rs`):**
   - `Transaction` provides `snapshot_seq()`, `get()`, `insert()`, `update()`, `delete()`, `scan()`, `index_range_scan()`, `commit()`, and `rollback()` with `IsolationLevel` (`Snapshot` / `Serializable` SSI) and `DurabilityHook`.
   - **No sub-transaction savepoint stack** currently exists on `Transaction` (`rollback(mut self)` consumes the whole transaction).
5. **`varta-storage` (`crates/varta-storage/src/lib.rs`, `group_commit.rs`, `segment.rs`):**
   - `VDBS` v2 encrypted segments (`XChaCha20-Poly1305`) + WAL `fsync` group commit.

### 2.2 `experimental_sql.rs` Wrapper Audit

| Feature | `experimental_sql.rs` Implementation | Classification | Identified Wrapper Gaps & Risks |
|---|---|---|---|
| **`INFORMATION_SCHEMA.TABLES`** | Substring check `upper.contains("FROM INFORMATION_SCHEMA.TABLES")`; calls `session.engine().catalog_snapshot()` and builds `BTreeMap` rows (`table_schema`, `table_name`, `table_type`). | **Wrapper (Bypass)** | Bypasses `varta-sql` `WHERE`/`ORDER BY`/`LIMIT` clauses, `varta-ir` `RowFieldPolicy` / tenant RBAC checks, and ignores the 7 other `INFORMATION_SCHEMA` views already implemented natively in `varta-sql` + `execute_in_txn_with_info_schema`. |
| **`SAVEPOINT` / `RELEASE` / `ROLLBACK TO`** | Maintains `savepoints: &mut Vec<(String, Vec<String>)>` in adapter memory; `ROLLBACK TO` truncates the vector and clears `cmds`. | **Wrapper (Semantically Incomplete)** | **Critical semantic gap:** Statements executed via `session.execute_sql(...)` between `SAVEPOINT s1` and `ROLLBACK TO s1` have already mutated `varta-txn` write-sets. Truncating `savepoints` in the adapter does **not** undo `varta-txn` write-set entries or MVCC buffered mutations. |
| **`INSERT ... ON CONFLICT DO NOTHING`** | String prefix/suffix strip (`INSERT INTO ...` / `ON CONFLICT DO NOTHING`); executes base `INSERT` and swallows `AdapterError::Engine` if message contains `"duplicate"`, `"unique"`, or `"already exists"`. | **Wrapper (Fragile)** | Relies on English error-message substring matching instead of structured `ErrorCode::Conflict` / unique-constraint metadata; cannot support `ON CONFLICT (cols) DO UPDATE`, `DO NOTHING` scoped to a specific constraint, or `RETURNING`; does not undo partial side effects if multi-row insert fails mid-batch. |
| **`WITH <cte> AS (...)`** | Splits on `" AS ("` and first `')'`; executes inner SQL; runs `CREATE TABLE cte_tmp_<name> (... TEXT ...)`, inserts rows as formatted SQL literals, and does `outer_sql.replace(&cte_name, &temp_tbl)`. | **Wrapper (Unsafe / Leaky)** | (1) Leaks persistent `cte_tmp_*` tables into `varta-catalog` / `varta-storage`; (2) coerces all columns to `TEXT` (breaking numeric/boolean/date comparisons); (3) breaks on nested `)` in `inner_sql`, multiple CTEs, or `cte_name` substrings in literals; (4) duplicates a capability (`IrQuery::ctes`) **already implemented natively** in `varta-sql`! |

---

## 3. Unified Native Integration Candidate Design

To eliminate wrapper divergence while respecting `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, all future SQL extensions MUST follow the single-engine `varta-sql` -> `varta-ir` -> `varta-query` -> `varta-txn` pipeline:

### 3.1 Immediate Cleanup (`EXPERIMENTAL_PARTIAL` Boundary)
1. **Route `WITH` and `INFORMATION_SCHEMA` directly to native `varta-sql` / `varta-query`:** Remove the `cte_tmp_*` table-creation wrapper and `INFORMATION_SCHEMA.TABLES` string interceptor from `experimental_sql.rs`, delegating both to `varta-core` (`parse_sql_to_ir` -> `execute_in_txn_with_info_schema`), which already supports non-recursive CTEs and 8 `INFORMATION_SCHEMA` views with full `RowFieldPolicy` and `CancelToken` enforcement.
2. **Quarantine `experimental_sql.rs` behind explicit feature/config flag:** Never enable `experimental_sql.rs` in `varta-server` or `varta-core` production paths.

### 3.2 Native Integration Target Architecture (Post-Stop-Gate-3 / `M17`)
1. **Native `SAVEPOINT` in `varta-txn` + `varta-ir`:**
   - Extend `IrStatement` with `Savepoint(String)`, `ReleaseSavepoint(String)`, and `RollbackToSavepoint(String)`.
   - Add a bounded `write_set_checkpoints: Vec<(String, WriteSetCheckpoint)>` stack inside `varta_txn::Transaction` (recording write-set vector lengths and SSI read-set/in-conflict markers) with `Limits::max_savepoints` (`ResourceLimit` on overflow).
   - `rollback_to_savepoint(name)` truncates `Transaction`'s uncommitted write-set buffer back to the checkpoint **without** touching committed `varta-storage` segments or WAL; `release_savepoint(name)` pops the checkpoint marker.
2. **Native `ON CONFLICT` (`UPSERT`) in `varta-sql` + `varta-ir` + `varta-query`:**
   - Extend `IrStatement::Insert` with `on_conflict: Option<OnConflictSpec>` (`target_columns: Vec<String>`, `action: ConflictAction::DoNothing | DoUpdate(BTreeMap<String, ValueExpr>)`) and optional `returning: Vec<IrProjection>`.
   - Execute conflict probing atomically inside `execute_in_txn` using `varta-txn` unique index lookup (`ErrorCode::AlreadyExists` / `Conflict`) before mutating, preserving SSI read-write anti-dependency tracking (`M15`) and `ChainedAuditLog` (`ADR-0016`).
3. **Native `pg_catalog` & MySQL `SHOW` / `INFORMATION_SCHEMA` Projection:**
   - Expose read-only virtual relations (`pg_catalog.pg_class`, `pg_attribute`, `pg_type`, `pg_namespace`, `pg_index`, `pg_constraint`) through `execute_in_txn_with_info_schema` in `varta-query`, governed by the caller's `Principal` and tenant isolation rather than unauthenticated adapter snapshots.
4. **Shared Policy Invariant:**
   - Zero bypasses of `varta-ir` `SemanticMode::Sql`, `varta-security` `RowFieldPolicy` / RBAC, `ExecutionLimits`, `CancelToken`, or `varta-txn` SSI.
