# External SQLLogicTest Corpus Provenance (`OD-92`)

- **Upstream Repository:** `https://github.com/gregrahn/sqllogictest` (mirror of SQLite SQLLogicTest)
- **Pinned Revision (`HEAD` via `git ls-remote`):** `c93ac416f05635ff5cc490009add936d9753d01d`
- **File:** `test/select1.test` (first 1,800 lines -> `tools/varf/fixtures/external_select1_subset.test`, unmodified)
- **License:** Public Domain (SQLite SQLLogicTest)
- **Selection Criteria:** Read-only `SELECT` expression, subquery, `CASE`, `BETWEEN`, `EXISTS`, `ORDER BY`, and aggregate subset matching SQL S1/S2 scope.
- **Known Policy/Scope Differences (never hidden or rewritten):**
  - VartaDB requires `PRIMARY KEY` on `CREATE TABLE` (`SQL S1` policy); `vf029_external_sqllogictest.py` records the upstream `CREATE TABLE t1(...)` without `PK` as `unsupported_by_policy` and provisions `t1` with `_id TEXT PRIMARY KEY` so all subsequent upstream `INSERT` and `SELECT` cases execute unmodified.
  - Queries using unsupported SQL constructs (e.g., `ORDER BY` by 1-based ordinal integer `ORDER BY 1`, `CASE <expr> WHEN ...` simple-CASE form, or `abs()`/`avg()`/`count()` dialect differences) are classified accurately from actual VartaDB responses (`unsupported` vs `failed`), never by altering expected hashes.
