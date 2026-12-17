# VartaDB Advanced SQL Gap Analysis (`varta-sql` / `varta-query` vs SQL S3 / SQL:2023)

**Track:** `D` (`p3/parallel-sql-expansion`) | **Status:** `ANALYSIS_COMPLETE` (`NO new SQL code implemented`)  
**Normative Notice (`SQLC01`):** `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` — official ISO/IEC 9075:2023 Parts 1, 2, and 11 texts are **not** bundled in this repository. All ISO references below remain unverified against the normative text until supplied by the owner or formally waived.

---

## 1. Verified Current Baseline (`varta-sql` + `varta-ir` + `varta-query`)
Confirmed in `crates/varta-sql/src/lib.rs` and `docs/plan/VartaDB_SQL2023_Feature_Matrix.md`:
- **Implemented (`TESTED_LOCALLY`):** `CREATE TABLE`, `CREATE INDEX`, `INSERT`, `UPDATE ... SET ... WHERE`, `DELETE FROM ... WHERE` (unfiltered bulk DML rejected with `InvalidQuery`), `SELECT ... FROM ... WHERE ... GROUP BY ... HAVING ... ORDER BY ... LIMIT ... OFFSET`, `SELECT DISTINCT`, `$1..$N` positional parameters, `DECIMAL`/`DATE`/`TIMESTAMP`/`BYTEA` + casts, `CASE`/`COALESCE`/`NULLIF`/`LIKE`/`ILIKE`/`BETWEEN`/`IN`, `INNER`/`LEFT`/`RIGHT`/`FULL`/`CROSS JOIN` (single join per `SELECT`), `UNION`/`INTERSECT`/`EXCEPT` (`[ALL]`), non-recursive `WITH` CTEs, scalar/`IN`/`EXISTS`/correlated/`FROM (SELECT ...)` subqueries, `PRIMARY KEY`/`UNIQUE`/`CHECK`/`FOREIGN KEY` (`ADR-0015`), and `INFORMATION_SCHEMA` + `SQLSTATE` (`SQLC05`).
- **Explicitly Rejected (`ErrorCode::UnsupportedFeature`):** `WITH RECURSIVE`, `WINDOW` / `OVER (...)`, `FOR UPDATE` / `FOR SHARE`, `RETURNING`, `CREATE [MATERIALIZED] VIEW`, `ON DELETE/UPDATE CASCADE`.

---

## 2. SQL S3 / `SQLC08` / `EP01`–`EP02` Gap Matrix

| Feature Area | Current State | Required `varta-ir` / `varta-query` Work | Security & Resource Guardrails |
|---|---|---|---|
| **Window Functions (`OVER`, `PARTITION BY`, `ORDER BY`, `ROW_NUMBER`, `RANK`, `DENSE_RANK`, `LAG`/`LEAD`, `SUM/COUNT OVER`)** | `UNSUPPORTED` (`UnsupportedFeature`) | `IrStage::Window(Vec<BoundWindowExpr>)` + `PhysicalPlan::Window` partitioned sort + frame evaluator | Enforce `EncryptedSpillSorter` (`spill_dir`) & `ExecutionLimits`; block hidden fields in `PARTITION BY`/`ORDER BY`/frame args |
| **Recursive CTEs (`WITH RECURSIVE`)** | `UNSUPPORTED` (`UnsupportedFeature`) | `IrCte::Recursive { anchor, step }` + semi-naive fixpoint loop in `varta-query` | Mandatory `max_recursion_depth`, `max_scanned_rows`, and `CancelToken::check()` per iteration |
| **DML `RETURNING` & Multi-Row `INSERT`** | `UNSUPPORTED` (`UnsupportedFeature`) | `IrStatement::InsertBatch` + `returning: Option<Vec<IrProjection>>` | Apply `RowFieldPolicy` masking to `RETURNING` output; atomic single-txn write-set |
| **Multi-Join Chaining (`A JOIN B JOIN C`)** | `PARTIAL` (single join per `SELECT`) | Generalize `IrStage::Join` chaining + ambiguity checks across >2 aliases | Enforce join cardinality/memory bounds (`ExecutionLimits`) |
| **Views & Materialized Views (`EP01`)** | `UNSUPPORTED` | `CatalogViewDef` in `varta-catalog`; view-cycle rejection; logical rewrite vs snapshot refresh | `SECURITY INVOKER` default; re-evaluate RBAC/masking at query time |
| **Row Locking (`SELECT ... FOR UPDATE` / `SKIP LOCKED`)** | `UNSUPPORTED` (`UnsupportedFeature`) | Under MVCC/SSI (`M15`), map `FOR UPDATE` to explicit write-intent lock / SSI predicate lock or `NOWAIT` conflict (`55P03`) | Prevent lock-table memory exhaustion via `ExecutionLimits` |
| **Catalog & Introspection (`pg_catalog` + `INFORMATION_SCHEMA` extensions)** | `PARTIAL` (`INFORMATION_SCHEMA` basic) | Virtual `pg_class`, `pg_attribute`, `pg_type`, `pg_namespace`, `pg_index`, `pg_constraint` | Filter catalog rows by tenant/RBAC visibility (`FORBIDDEN` / non-enumerating) |
| **FK Referential Actions (`ON DELETE CASCADE` / `SET NULL`)** | `UNSUPPORTED` | Extend `ForeignKeyConstraint` + transactional cascade inside `commit_locked` (`ADR-0015`) | Respect `S07` guarded-mutation & `TD01` impact-graph checks; bounded cascade depth |
