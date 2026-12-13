# VartaDB ISO/IEC 9075:2023 Feature Matrix (`SQLC01`)

**Version:** 1.2 (`OD-22` / `OD-23` Reconciled) | **Date:** 2026-12-13 | **Status:** `PARTIAL / TESTED_LOCALLY` (Pending `SQLC05`, `T05–T10`, & Owner Review)  
**Normative Policy (`OD-18`, `OD-23`):** Official ISO/IEC 9075:2023 Parts 1, 2, and 11 texts are **not** bundled in this repository. Only features verified in actual `varta-sql` / `varta-query` / `varta-core` source and tests are marked `TESTED_LOCALLY`, `PARTIAL`, or `UNSUPPORTED`; all unimported ISO subfeatures remain `UNRESOLVED_NORMATIVE_ACCESS`. Incomplete S2 areas remain `PARTIAL` until all gaps below are resolved or formally scoped.

---

## 1. Original Mandatory SQL S1 / S2 Obligations (`S03` + `SQLC03–04`)

| Capability / Feature Area | Origin | Current State in `varta-sql` | Gap / Assessment (`OD-23`) | Evidence |
|---|---|---|---|---|
| **Basic `SELECT ... FROM tbl WHERE ... ORDER BY ... LIMIT`** | `SQL S1` | `TESTED_LOCALLY` | Complete for single-table & joined queries | `varta-sql` + `s03_sql_conformance` |
| **`INSERT`, `UPDATE ... SET`, `DELETE FROM ... WHERE`** | `SQL S1` | `TESTED_LOCALLY` | Unfiltered bulk DML rejected by policy (`NONCONFORMING_BY_POLICY`) | `s03_sql_conformance` |
| **`BEGIN`, `COMMIT`, `ROLLBACK` (Snapshot Isolation)** | `SQL S1` | `TESTED_LOCALLY` | Serializable isolation deferred to `M15` | `s03_sql_conformance` |
| **`DECIMAL`, `DATE`, `TIMESTAMP`, `BYTEA` & Casts** | `SQL S2` (`SQLC03`) | `TESTED_LOCALLY` | Exact 38-digit decimal, ISO date/RFC3339 timestamp, hex/base64 bytes | `s03_sql_conformance::t03_sqlc03_*` |
| **`INNER JOIN ... ON` & `LEFT [OUTER] JOIN ... ON`** | `SQL S2` | `TESTED_LOCALLY` | Single equi-join per `SELECT`; multi-join chaining not yet generalized | `s03_sql_conformance` (`VL26-017`) |
| **`GROUP BY` + `COUNT`/`SUM`/`MIN`/`MAX`/`AVG` + `HAVING`** | `SQL S2` (`SQLC04`) | `TESTED_LOCALLY` | Supports aliases & aggregate calls in `HAVING` | `s03_sql_conformance::t04_sqlc04_*` |
| **`SELECT DISTINCT`, `OFFSET`, `ORDER BY ... NULLS FIRST|LAST`** | `SQL S2` (`SQLC04`) | `TESTED_LOCALLY` | Deterministic `_id` tie-break preserved | `s03_sql_conformance::t04_sqlc04_*` |
| **Subqueries (Scalar, `IN`, `EXISTS`, Correlated)** | `SQL S2` (`SQLC04`) | **`PARTIAL`** | `WHERE` / projection scalar, `IN`, `EXISTS` & correlated subqueries work; **`FROM (SELECT ...)` derived-table subqueries remain `UNSUPPORTED`** (`UnsupportedFeature`) | `s03_sql_conformance::t04_sqlc04_*` |
| **Nonrecursive `WITH` CTEs** | `SQL S2` (`SQLC04`) | `TESTED_LOCALLY` | Single & chained nonrecursive CTEs supported; `WITH RECURSIVE` rejected | `s03_sql_conformance::t04_sqlc04_*` |
| **Typed Constraints (`PRIMARY KEY`, `UNIQUE`, `CHECK`, `FOREIGN KEY`)** | `SQL S2` (`SQLC04`) | **`PARTIAL`** | Arbitrary/composite `PK` & `UNIQUE` supported; **composite `FOREIGN KEY` is `UNSUPPORTED`** (single-col FK supported); **`CHECK` is restricted** to single-column literal range (`IntRange`/`DecimalRange`) and `LENGTH(col) > 0` (`UnsupportedFeature` for multi-column/arbitrary expressions) | `s03_sql_conformance::t04_sqlc04_*`, `ADR-0014` |

---

## 2. Additionally Approved Standards-Alignment Features (`SQLC03` + `SQLC04`, `OD-14`/`OD-15`)

| Capability / Feature Area | ISO/IEC 9075:2023 Ref *(unverified)* | Current State in `varta-sql` | Workstream | Evidence |
|---|---|---|---|---|
| **`CASE`, `COALESCE`, `NULLIF`, `LIKE`/`ILIKE`/`ESCAPE`, `IS [NOT] DISTINCT FROM`, `BETWEEN`, `IN`, Arithmetic** | `E011`, `E021`, `F261` *(UNRESOLVED_NORMATIVE_ACCESS)* | `TESTED_LOCALLY` | `T03` / `SQLC03` | `s03_sql_conformance::t03_sqlc03_*` |
| **`RIGHT [OUTER]`, `FULL [OUTER]`, `CROSS JOIN`** | `F401-03`, `F401-04` *(UNRESOLVED_NORMATIVE_ACCESS)* | `TESTED_LOCALLY` | `T04` / `SQLC04` | `s03_sql_conformance::t04_sqlc04_*` |
| **Set Operations (`UNION [ALL]`, `INTERSECT [ALL]`, `EXCEPT [ALL]`)** | `E071`, `F302` *(UNRESOLVED_NORMATIVE_ACCESS)* | `TESTED_LOCALLY` | `T04` / `SQLC04` | `s03_sql_conformance::t04_sqlc04_*` |

---

## 3. Metadata, Diagnostics & Deferred Features (`SQLC05`, `SQLC08`, `P3A+`)

| Capability / Feature Area | ISO/IEC 9075:2023 Ref | Current State | Target Workstream | Evidence |
|---|---|---|---|---|
| **`INFORMATION_SCHEMA` & `SQLSTATE` Mapping** | Part 11 (`Schemata`), Part 2 (`SQLSTATE`) | `IN_PROGRESS` (authorized under `OD-24`) | `SQLC05` | Pending (`VF-029`) |
| **Window Functions (`OVER`) & `WITH RECURSIVE` CTEs** | `T611`, `T131` *(UNRESOLVED_NORMATIVE_ACCESS)* | `UNSUPPORTED` (`UNSUPPORTED_FEATURE`) | `EP02` (`P3A`) / `SQLC08` | `varta-sql` + `s03_sql_conformance` negative tests |
| **`FROM (SELECT ...)` Subqueries, `FOR UPDATE`, `RETURNING`** | *(UNRESOLVED_NORMATIVE_ACCESS)* | `UNSUPPORTED` (`UNSUPPORTED_FEATURE`) | `SQLC08` | `varta-sql` negative tests |
| **Remaining ISO/IEC 9075:2023 Core Features (E/F/S/T series)** | ISO/IEC 9075:2023 Parts 2 & 11 | **`UNRESOLVED_NORMATIVE_ACCESS`** (awaiting owner-supplied normative ISO feature table) | `SQLC01` / `SQLC08` | `BLOCKED` on ISO text |

---

## 4. Qualification Rule

- Phase 2.6 (`SQLC01–07`) targets **SQL S2 closure + scoped ISO/IEC 9075:2023 baseline**, NOT full Core conformance.
- Features marked `PARTIAL` (`FROM` subqueries, composite `FOREIGN KEY`, general `CHECK` expressions) and `UNRESOLVED_NORMATIVE_ACCESS` explicitly block any claim of full SQL S2 or Core SQL:2023 conformance until resolved or formally waived by the Project Owner.
