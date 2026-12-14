# External SQLLogicTest Corpus Provenance (`OD-92` / `OD-99`)

- **Upstream Repository:** `https://github.com/gregrahn/sqllogictest` (mirror of SQLite SQLLogicTest)
- **Pinned Revision (`HEAD` via `git ls-remote`):** `c93ac416f05635ff5cc490009add936d9753d01d`
- **License:** Public Domain (SQLite SQLLogicTest)
- **Stratified Files Included (unmodified upstream files):**
  1. `test/select1.test` (first 2,600 lines -> `tools/varf/fixtures/external_select1_subset.test`, 232 cases: `SELECT`, subqueries, `CASE`, `BETWEEN`, `EXISTS`, `ORDER BY`, aggregates)
  2. `test/evidence/in1.test` -> `tools/varf/fixtures/external_evidence_in1.test` (126 evaluated cases, 92 `skipif`/`onlyif` excluded: `IN (...)`, `NOT IN (...)`, `NULL` membership)
  3. `test/evidence/slt_lang_aggfunc.test` -> `tools/varf/fixtures/external_evidence_aggfunc.test` (80 evaluated cases, 1 `skipif`/`onlyif` excluded: `COUNT`, `SUM`, `AVG`, `MIN`, `MAX`, `DISTINCT`, `GROUP BY`, `HAVING`)
- **Known Policy/Scope Differences (never hidden or rewritten):**
  - **`ORDER BY <ordinal>` (1-based integer position):** Outside approved SQL S2 scope (`VartaQL_SQL_Compatibility_Matrix.md`); preserved as `UNSUPPORTED` (`INVALID_QUERY`), awaiting explicit owner decision if required later.
  - **`CREATE TABLE` without explicit `PRIMARY KEY`:** Outside approved SQL S1/S2 strict schema policy (`VartaQL_SQL_Compatibility_Matrix.md#L25`); preserved as `UNSUPPORTED` without introducing a new internal row-identity architecture. `vf029_external_sqllogictest.py` records the upstream `CREATE TABLE` as `unsupported` and provisions `_id TEXT PRIMARY KEY` so subsequent upstream `SELECT` cases execute unmodified.
  - Queries using unsupported SQL constructs (`SELECT <expr>` without `FROM`, `TOTAL()`, `GROUP_CONCAT()`, `COUNT(DISTINCT x)`) or SQLite-only `INSERT INTO tbl VALUES(...)` without column list / `INSERT INTO tbl SELECT ...` are classified accurately from actual VartaDB responses, never by altering expected results.
