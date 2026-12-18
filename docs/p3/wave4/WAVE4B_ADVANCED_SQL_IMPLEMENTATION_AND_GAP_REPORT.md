# Wave 4B Advanced SQL Implementation and Gap Report (Stream C)

**Document ID:** `WAVE4B-ADVSQL-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`  
**Normative Gate:** **`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`** (`BLOCKED` for formal ISO/IEC 9075:2023 conformance claims)

---

## 1. Separation of Experimental Development vs. Blocked Normative Conformance

1. **Formal SQL:2023 Conformance (`BLOCKED`):** VartaDB does **not** bundle ISO/IEC 9075:2023 Parts 1, 2, or 11 (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`). No claim of formal SQL:2023 compliance may be made until the Owner supplies normative standard access or issues a formal scope waiver (Stop Gate 3).
2. **Experimental SQL Development & Differential Testing (`EXPERIMENTAL_VERIFIED` for S1/S2):** In parallel with the `SQLC01` gate, `varta-sql` (`crates/varta-sql/src/lib.rs`) implements the verified S1/S2 baseline and fails closed (`ErrorCode::UnsupportedFeature` / `InvalidQuery`) on unimplemented SQL:2023 features.
3. **Wave 4B SQLite Differential Evidence (`PASS` in Run `50198584309`):** Commit `4f685b1922ec2264b2ae94ed835426025d44821f` (`p3/wave4-qualification`) executed `crates/varta-engine-adapter/tests/wave4_sqlite_diff.rs` (`track_d_sqlite_differential_sql_execution`) on `ubuntu-latest` against real `sqlite3`:
   - Verified identical CSV row output between `sqlite3` and `ExperimentalEngineAdapter` (`CREATE TABLE`, `INSERT`, filtered `SELECT ... WHERE qty >= 10 ORDER BY id ASC`).
   - Verified fail-closed rejection of `SELECT id, ROW_NUMBER() OVER (ORDER BY id) FROM diff_items;` (confirming unsupported window functions are never silently dropped).

---

## 2. Implemented vs. Missing Audit (`crates/varta-sql/src/lib.rs`)

| # | Feature Area | Current Status | Implemented Behavior | Missing / Fail-Closed Gap |
|---|---|---|---|---|
| 1 | **`SAVEPOINT` / `ROLLBACK TO`** | `NOT_IMPLEMENTED` | `BEGIN [TRANSACTION]`, `COMMIT [TRANSACTION]`, `ROLLBACK [TRANSACTION]` implemented. | `SAVEPOINT`, `RELEASE SAVEPOINT`, `ROLLBACK TO [SAVEPOINT]` rejected with `unsupported SQL statement` in S1/S2. |
| 2 | **`ON CONFLICT` (`UPSERT`)** | `NOT_IMPLEMENTED` | Single-row and parameterized `INSERT INTO ... VALUES ...` implemented. | `ON CONFLICT DO NOTHING / DO UPDATE`, `RETURNING` rejected; blocks ORM upsert parity (`Odoo`/`PostgresOrm`). |
| 3 | **`ALTER TABLE`** | `NOT_IMPLEMENTED` | `CREATE TABLE`, `CREATE INDEX`, `DROP TABLE/INDEX` implemented. | `ALTER TABLE` (`ADD/DROP/ALTER COLUMN`, `ADD CONSTRAINT`) rejected with `unsupported SQL statement 'ALTER' in S1/S2`. |
| 4 | **`INFORMATION_SCHEMA`** | `IMPLEMENTED_PARTIAL` | 8 virtual views supported: `schemata`, `tables`, `columns`, `table_constraints`, `key_column_usage`, `referential_constraints`, `table_privileges`, `sql_features`. | Other `INFORMATION_SCHEMA` views rejected (`unsupported INFORMATION_SCHEMA view`); `pg_catalog` (`pg_class`, `pg_attribute`, `pg_type`) not yet exposed in `varta-sql`. |
| 5 | **CTE (`WITH`)** | `RELEASED_VERIFIED` | Non-recursive `WITH cte AS (SELECT ...) SELECT ...` implemented in `parse_with_query`. | Materialization hints (`AS MATERIALIZED` / `NOT MATERIALIZED`) and DML-in-CTE (`WITH ... INSERT/UPDATE/DELETE`) not implemented. |
| 6 | **Recursive CTE (`WITH RECURSIVE`)** | `BLOCKED` (`NOT_IMPLEMENTED`) | Explicit fail-closed check in `parse_with_query`. | Rejected with `WITH RECURSIVE CTEs are not supported`; requires `EP02` semi-naive fixpoint + `max_recursion_depth` + `CancelToken`. |
| 7 | **Window Functions (`WINDOW` / `OVER`)** | `BLOCKED` (`NOT_IMPLEMENTED`) | Explicit fail-closed check in `parse_select_setop` & projection parser; verified in `wave4_sqlite_diff`. | Rejected with `WINDOW, FOR UPDATE, and RETURNING clauses are not supported`; requires `EP02` `IrStage::Window` + `EncryptedSpillSorter` + `RowFieldPolicy` pre-masking. |
| 8 | **Subqueries** | `RELEASED_VERIFIED` | Scalar, `IN`, `EXISTS`, correlated, and derived `FROM (...)` subqueries implemented (`parse_subquery`). | Subqueries inside `CHECK` constraints explicitly rejected (`subqueries are not supported in CHECK constraints`); `LATERAL` joins not implemented. |
| 9 | **Views (`CREATE [MATERIALIZED] VIEW`)** | `NOT_IMPLEMENTED` | `parse_create` handles `TABLE` and `INDEX` only. | `CREATE VIEW`, `CREATE OR REPLACE VIEW`, `CREATE MATERIALIZED VIEW`, `REFRESH MATERIALIZED VIEW` not implemented (`EP01`). |
| 10 | **Generated Columns** | `NOT_IMPLEMENTED` | Standard typed columns with `DEFAULT` literal values. | `GENERATED ALWAYS AS (...) STORED/VIRTUAL` not implemented. |
| 11 | **Advanced Constraints** | `IMPLEMENTED_PARTIAL` | `PRIMARY KEY` (single/composite), `UNIQUE`, `FOREIGN KEY ... REFERENCES` (`ADR-0015`), and bounded literal-bound `CHECK` expressions implemented. | `ON DELETE/UPDATE CASCADE`, `SET NULL`, `SET DEFAULT`, `DEFERRABLE`, and arbitrary/multi-column `CHECK` expressions not implemented. |
| 12 | **`MERGE`** | `NOT_IMPLEMENTED` | Standard `INSERT` / `UPDATE` / `DELETE` implemented. | `MERGE INTO ... USING ... WHEN MATCHED / NOT MATCHED` rejected with `unsupported SQL statement 'MERGE' in S1/S2`. |

---

## 3. Qualification Verdict & Next Step

- **Stream C Status:** **`BLOCKED`** for formal SQL:2023 conformance (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`).
- **Next Gate:** **Stop Gate 3** — Owner must either supply ISO/IEC 9075 normative access or issue a formal scope waiver before `EP02`/`SQLC08` implementation begins.
