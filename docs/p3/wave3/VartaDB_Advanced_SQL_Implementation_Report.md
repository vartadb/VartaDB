# Track D — Advanced SQL Implementation Specification (`EP02` / `SQLC08`)

**Document ID:** `WAVE3-TRACK-D-001`  
**Status:** `DESIGN_SPEC_ONLY` (`CONDITIONAL_GO` — **NO new SQL code implemented on `p3/parallel-prep`**)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`  
**Normative Gate:** **`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`** (ISO/IEC 9075:2023 Parts 1, 2, 11 not bundled; no ISO:2023 compliance claim may be made until owner supplies normative text or issues a formal scope waiver).

---

## 1. Verified Baseline (`varta-sql` + `varta-ir` + `varta-query`)

- **Implemented (`TESTED_LOCALLY` prior to Wave 3):** `CREATE TABLE`/`INDEX`, `INSERT`, filtered `UPDATE`/`DELETE`, `SELECT ... FROM ... WHERE ... GROUP BY ... HAVING ... ORDER BY ... LIMIT ... OFFSET`, `DISTINCT`, `$1..$N` params, `DECIMAL`/`DATE`/`TIMESTAMP`/`BYTEA`, `CASE`/`COALESCE`/`NULLIF`/`LIKE`/`ILIKE`/`BETWEEN`/`IN`, single `JOIN` (`INNER`/`LEFT`/`RIGHT`/`FULL`/`CROSS`), `UNION`/`INTERSECT`/`EXCEPT`, non-recursive `WITH`, scalar/`IN`/`EXISTS`/correlated/`FROM` subqueries, `PK`/`UNIQUE`/`CHECK`/`FK` (`ADR-0015`), `INFORMATION_SCHEMA` + `SQLSTATE` (`SQLC05`).
- **Currently Fail-Closed (`ErrorCode::UnsupportedFeature`):** `WITH RECURSIVE`, `WINDOW` / `OVER (...)`, `FOR UPDATE` / `FOR SHARE`, `RETURNING`, `CREATE [MATERIALIZED] VIEW`, `ON DELETE/UPDATE CASCADE`.

---

## 2. `EP02` / `SQLC08` Implementation Scope & Guardrails

| Feature | `varta-ir` / `varta-query` Design | Security & Resource Guardrail |
|---|---|---|
| **Window Functions (`EP02`)** | `IrStage::Window(Vec<BoundWindowExpr>)` + `PhysicalPlan::Window` supporting `ROW_NUMBER`, `RANK`, `DENSE_RANK`, `LAG`, `LEAD`, `SUM/COUNT OVER (PARTITION BY ... ORDER BY ...)` | Route large partitions through `EncryptedSpillSorter`; enforce `RowFieldPolicy` before `PARTITION BY`/`ORDER BY` evaluation (`VQL11`). |
| **Recursive CTEs (`EP02`)** | `IrCte::Recursive { anchor, step }` with semi-naive fixpoint loop in `varta-query` | Mandatory `max_recursion_depth`, `max_scanned_rows`, and `CancelToken::check()` per iteration. |
| **DML `RETURNING` & Multi-Row `INSERT`** | `IrStatement::InsertBatch` + `returning: Option<Vec<IrProjection>>` | Apply `RowFieldPolicy` field masking on `RETURNING` projection; atomic single-txn write-set. |
| **Multi-Join Chaining (`SQLC08`)** | Generalize `IrStage::Join` from single-join to ordered multi-join tree with alias ambiguity checks | Enforce `ExecutionLimits` join-cardinality & spill bounds. |
| **Views & Materialized Views (`EP01`)** | `CatalogViewDef` in `varta-catalog`, cycle rejection, logical rewrite vs snapshot refresh | `SECURITY INVOKER` default; re-evaluate RBAC & masking at query time. |
| **Row Locking (`FOR UPDATE` / `SKIP LOCKED`)** | Map to `M15` SSI write-intent / predicate lock or `NOWAIT` (`55P03`) | Bounded lock-table entries in `ExecutionLimits`. |
| **`pg_catalog` Introspection (`SQLC08`/`M17`)** | Virtual `pg_class`, `pg_attribute`, `pg_type`, `pg_namespace`, `pg_index`, `pg_constraint` | Tenant/RBAC-filtered visibility (non-enumerating). |
| **FK Cascades (`ON DELETE/UPDATE CASCADE`)** | Transactional cascade inside `commit_locked` (`ADR-0015`) | Respect `S07` guarded mutations & bounded cascade depth. |

---

## 3. Verification & Gate Requirements
- **Positive/Negative/Regression Matrix:** Every `EP02`/`SQLC08` operator requires differential parity tests against PostgreSQL on Remote CI (Track Q), plus `RowFieldPolicy` leakage tests and `CancelToken` cleanup tests.
- **Recommendation:** **`CONDITIONAL_GO`** — gated on Owner Phase 3 approval, `SQLC01` resolution/waiver, and Remote CI build/test capacity.
