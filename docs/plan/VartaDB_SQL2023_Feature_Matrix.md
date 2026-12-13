# VartaDB ISO/IEC 9075:2023 Feature Matrix (`SQLC01`)

**Version:** 1.1 (`T03/T04` + `SQLC03–04` Update) | **Date:** 2026-12-13 | **Status:** `TESTED_LOCALLY` (Pending Multi-OS CI & Owner Review)  
**Normative Policy (`OD-18`):** Official ISO/IEC 9075:2023 Parts 1, 2, and 11 texts are **not** bundled in this repository. Only features verified in actual `varta-sql` / `varta-query` / `varta-core` source and tests are marked `TESTED_LOCALLY` or `UNSUPPORTED`; all unimported ISO subfeatures remain `UNRESOLVED_NORMATIVE_ACCESS` until official ISO feature artifacts are supplied.

---

## 1. Original Mandatory SQL S1 / S2 Obligations (`S03` + `SQLC04` Closure)

| Capability / Feature Area | Origin | Current State in `varta-sql` | Evidence |
|---|---|---|---|
| **Basic `SELECT ... FROM tbl WHERE ... ORDER BY ... LIMIT`** | `SQL S1` | `TESTED_LOCALLY` | `varta-sql` + `s03_sql_conformance` |
| **`CREATE/DROP TABLE`, `CREATE INDEX`, `_id TEXT PRIMARY KEY`** | `SQL S1` | `TESTED_LOCALLY` | `s03_sql_conformance` |
| **`INSERT`, `UPDATE ... SET`, `DELETE FROM ... WHERE`** | `SQL S1` | `TESTED_LOCALLY` (`WHERE` + cap enforced; `NONCONFORMING_BY_POLICY` for unfiltered bulk DML) | `s03_sql_conformance` |
| **`BEGIN`, `COMMIT`, `ROLLBACK` (Snapshot Isolation)** | `SQL S1` | `TESTED_LOCALLY` | `s03_sql_conformance` |
| **`INNER JOIN ... ON` & `LEFT [OUTER] JOIN ... ON`** | `SQL S2` | `TESTED_LOCALLY` | `s03_sql_conformance` (`VL26-017`) |
| **`GROUP BY` + `COUNT`/`SUM`/`MIN`/`MAX`/`AVG`** | `SQL S2` | `TESTED_LOCALLY` | `s03_sql_conformance` |
| **`HAVING` (including aggregate expressions & aliases)** | `SQL S2` (`SQLC04`) | `TESTED_LOCALLY` | `s03_sql_conformance::t04_sqlc04_*` |
| **`SELECT DISTINCT`, `OFFSET`, `ORDER BY ... NULLS FIRST|LAST`** | `SQL S2` (`SQLC04`) | `TESTED_LOCALLY` | `s03_sql_conformance::t04_sqlc04_*` |

---

## 2. Additionally Approved Standards-Alignment Features (`SQLC03` + `SQLC04`, `OD-14`/`OD-15`)

| Capability / Feature Area | ISO/IEC 9075:2023 Ref *(unverified)* | Current State in `varta-sql` | Workstream | Evidence |
|---|---|---|---|---|
| **Standard Types (`DECIMAL`, `DATE`, `TIMESTAMP`, `BYTEA`), `CAST`, `CASE`, `COALESCE`, `NULLIF`, `LIKE`/`ILIKE`/`ESCAPE`, `IS [NOT] DISTINCT FROM`, `BETWEEN`, `IN`, Arithmetic** | `E011`, `E021`, `F261` *(UNRESOLVED_NORMATIVE_ACCESS)* | `TESTED_LOCALLY` | `T03` / `SQLC03` | `s03_sql_conformance::t03_sqlc03_*` |
| **`RIGHT [OUTER]`, `FULL [OUTER]`, `CROSS JOIN`** | `F401-03`, `F401-04` *(UNRESOLVED_NORMATIVE_ACCESS)* | `TESTED_LOCALLY` | `T04` / `SQLC04` | `s03_sql_conformance::t04_sqlc04_*` |
| **Set Operations (`UNION [ALL]`, `INTERSECT [ALL]`, `EXCEPT [ALL]`)** | `E071`, `F302` *(UNRESOLVED_NORMATIVE_ACCESS)* | `TESTED_LOCALLY` | `T04` / `SQLC04` | `s03_sql_conformance::t04_sqlc04_*` |
| **Subqueries (Scalar, `IN`, `EXISTS`, Correlated) & Nonrecursive `WITH` CTEs** | `E061`, `T121` *(UNRESOLVED_NORMATIVE_ACCESS)* | `TESTED_LOCALLY` | `T04` / `SQLC04` | `s03_sql_conformance::t04_sqlc04_*` |
| **Arbitrary / Composite `PRIMARY KEY`, `UNIQUE`, `CHECK`, `FOREIGN KEY` DDL** | `E031`, `E141`, `F491` *(UNRESOLVED_NORMATIVE_ACCESS)* | `TESTED_LOCALLY` (`ADR-0014`; single-col FK, simple range/nonempty CHECK) | `T04` / `SQLC04` | `s03_sql_conformance::t04_sqlc04_*` |

---

## 3. Deferred / Unsupported Features (`SQLC05`, `SQLC08`, `P3A+`)

| Capability / Feature Area | ISO/IEC 9075:2023 Ref | Current State | Target Workstream | Evidence |
|---|---|---|---|---|
| **`INFORMATION_SCHEMA` & `SQLSTATE` Mapping** | Part 11 (`Schemata`), Part 2 (`SQLSTATE`) | `NOT_IMPLEMENTED` | `SQLC05` | Planned (`VF-029`) |
| **Window Functions (`OVER`) & `WITH RECURSIVE` CTEs** | `T611`, `T131` *(UNRESOLVED_NORMATIVE_ACCESS)* | `UNSUPPORTED` (`UNSUPPORTED_FEATURE`) | `EP02` (`P3A`) / `SQLC08` | `varta-sql` + `s03_sql_conformance` negative tests |
| **`FROM (SELECT ...)` Subqueries, `FOR UPDATE`, `RETURNING`** | *(UNRESOLVED_NORMATIVE_ACCESS)* | `UNSUPPORTED` (`UNSUPPORTED_FEATURE`) | `SQLC05+` / `SQLC08` | `varta-sql` negative tests |
| **Remaining ISO/IEC 9075:2023 Core Features (E/F/S/T series)** | ISO/IEC 9075:2023 Parts 2 & 11 | **`UNRESOLVED_NORMATIVE_ACCESS`** (awaiting owner-supplied normative ISO feature table) | `SQLC01` / `SQLC08` | `BLOCKED` on ISO text |

---

## 4. Qualification Rule

- Phase 2.6 (`SQLC01–07`) targets **SQL S2 closure + scoped ISO/IEC 9075:2023 baseline**, NOT full Core conformance.
- Every row marked `UNRESOLVED_NORMATIVE_ACCESS` blocks any Core conformance claim until imported from an authorized ISO/IEC 9075:2023 artifact and verified by `VF-029`.
