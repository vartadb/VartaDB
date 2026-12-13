# VartaDB ISO/IEC 9075:2023 Feature Matrix (`SQLC01`)

**Version:** 1.0 (PRD V6 Companion) | **Date:** 2026-12-13 | **Status:** `DRAFT FOR OWNER REVIEW`  
**Normative Policy:** Official ISO/IEC 9075:2023 Parts 1, 2, and 11 texts are **not** bundled in this repository. Only features verified in actual `varta-sql` / `varta-core` source and tests are marked `VERIFIED_IMPLEMENTED` or `UNSUPPORTED`; all unimported ISO subfeatures remain `UNRESOLVED_NORMATIVE_ACCESS` until official ISO feature artifacts are supplied.

---

## 1. Verified Current SQL Surface (`varta-sql` at `HEAD` + `VQL08`)

| Capability / Feature Area | ISO/IEC 9075:2023 Ref | Current State in `varta-sql` | Target Workstream | Test / Evidence |
|---|---|---|---|---|
| **Basic `SELECT ... FROM tbl WHERE ... ORDER BY ... LIMIT`** | `E051`, `F856` *(verify edition)* | `VERIFIED_IMPLEMENTED` (`S1`) | Preserved | `varta-sql` + `s03_sql_conformance` |
| **`INNER JOIN ... ON` & `LEFT [OUTER] JOIN ... ON`** | `F401-01`, `F401-02` *(verify)* | `VERIFIED_IMPLEMENTED` (`S2` scoped) | Preserved / `SQLC04` | `s03_sql_conformance` (`VL26-017`) |
| **`RIGHT` / `FULL OUTER` / `CROSS JOIN`** | `F401-03`, `F401-04` *(verify)* | `UNSUPPORTED` (returns `UNSUPPORTED_FEATURE`) | `SQLC04` / `SQLC08` | `varta-sql` unit tests |
| **`GROUP BY` + `COUNT`/`SUM`/`MIN`/`MAX`/`AVG`** | `E051-04`, `E091` *(verify)* | `VERIFIED_IMPLEMENTED` (`S2` scoped) | Preserved | `s03_sql_conformance` |
| **`HAVING`, `DISTINCT`, `OFFSET`, `NULLS FIRST/LAST`** | `E051`, `F857` *(verify)* | `UNSUPPORTED` (returns `UNSUPPORTED_FEATURE`) | `SQLC04` | `varta-sql` negative tests |
| **Set Operations (`UNION`, `INTERSECT`, `EXCEPT`)** | `E071`, `F302` *(verify)* | `UNSUPPORTED` (`UNSUPPORTED_FEATURE` in SQL; `.union` in VartaQL) | `SQLC04` | `varta-sql` negative tests |
| **Subqueries (`IN`, `EXISTS`, scalar) & Nonrecursive `WITH` CTE** | `E061`, `T121` *(verify)* | `UNSUPPORTED` (`UNSUPPORTED_FEATURE`) | `SQLC04` | `varta-sql` negative tests |
| **Window Functions & Recursive `WITH` CTEs** | `T611`, `T131` *(verify)* | `UNSUPPORTED` (`UNSUPPORTED_FEATURE`) | `EP02` (`P3A`) / `SQLC08` | `varta-sql` negative tests |
| **`INSERT`, `UPDATE ... SET`, `DELETE FROM ... WHERE`** | `E081` *(verify)* | `VERIFIED_IMPLEMENTED` (`WHERE` + cap enforced; `NONCONFORMING_BY_POLICY` for unfiltered bulk DML) | Preserved | `s03_sql_conformance` |
| **DDL (`CREATE/DROP TABLE`, `CREATE INDEX`, `_id TEXT PRIMARY KEY`)** | `E031`, `E141` *(verify)* | `PARTIAL` (requires `_id TEXT PRIMARY KEY`; arbitrary/composite PKs & `CHECK`/`FK` SQL DDL pending) | `SQLC04` | `s03_sql_conformance` |
| **Transactions (`BEGIN`, `COMMIT`, `ROLLBACK` under SI)** | `E151` *(verify)* | `VERIFIED_IMPLEMENTED` (Snapshot Isolation; Serializable deferred to `M15`) | Preserved | `s03_sql_conformance` |
| **`INFORMATION_SCHEMA` & `SQLSTATE` Mapping** | Part 11 (`Schemata`), Part 2 (`SQLSTATE`) | `NOT_IMPLEMENTED` | `SQLC05` | Planned (`VF-029`) |
| **Remaining ISO/IEC 9075:2023 Core Features (E/F/S/T series)** | ISO/IEC 9075:2023 Parts 2 & 11 | **`UNRESOLVED_NORMATIVE_ACCESS`** (awaiting owner-supplied normative ISO feature table) | `SQLC01` / `SQLC08` | `BLOCKED` on ISO text |

---

## 2. Qualification Rule

- Phase 2.6 (`SQLC01–07`) targets **SQL S2 closure + scoped ISO/IEC 9075:2023 baseline**, NOT full Core conformance.
- Every row marked `UNRESOLVED_NORMATIVE_ACCESS` blocks any Core conformance claim until imported from an authorized ISO/IEC 9075:2023 artifact and verified by `VF-029`.
