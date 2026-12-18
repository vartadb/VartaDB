# VartaDB Advanced SQL Qualification Report

**Document ID:** `WAVE4-ADVSQL-001`  
**Date:** `2026-12-18`  
**Scope:** `SQLC08` / `EP01` / `EP02` & SQLite Differential Qualification  
**Classification:** `BLOCKED` (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`)

---

## 1. Normative & Gate Status

- **Preserved Gate:** `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` (ISO/IEC 9075 normative standard text access remains unresolved; Stop Gate 3).
- **Existing Implemented SQL (`varta-sql` S1/S2):** `RELEASED_VERIFIED` in `v0.2.0-alpha.1` (core DDL, DML, `JOIN`, `GROUP BY`, `ORDER BY`, `LIMIT`, aggregates, parameterized binding).
- **Advanced SQL (`EP02` / `SQLC08`):** `BLOCKED` for implementation until `SQLC01` is resolved or formally waived by the Project Owner.

---

## 2. SQLite Differential Testing & `EP02`/`SQLC08` Readiness

| Feature Area | Current Classification | Differential Oracle Scope (SQLite) | Blocker / Next Step |
|---|---|---|---|
| **Core S1/S2 SQL** | `RELEASED_VERIFIED` | Baseline differential parity in `varta-sql` | None |
| **CTEs (`WITH`, `WITH RECURSIVE`)** | `BLOCKED` (`PROPOSED` spec) | Planned deterministic SQLite differential suite | Resolve `SQLC01`; implement in `varta-ir` |
| **Window Functions (`OVER`, `PARTITION BY`)** | `BLOCKED` (`PROPOSED` spec) | Frame semantics (`ROWS`/`RANGE`) oracle vs SQLite | Resolve `SQLC01` |
| **Set Operations (`UNION`, `INTERSECT`, `EXCEPT`)** | `BLOCKED` (`PROPOSED` spec) | Duplicate/NULL handling oracle vs SQLite | Resolve `SQLC01` |
| **Subqueries (`EXISTS`, `IN`, Scalar, Correlated)** | `BLOCKED` (`PROPOSED` spec) | 3-valued NULL logic oracle vs SQLite | Resolve `SQLC01` |
| **`UPSERT` (`ON CONFLICT`) & `RETURNING`** | `NOT_IMPLEMENTED` | Required for ORM (`Odoo`/`PostgresOrm`) parity | `EP02` implementation |

---

## 3. Qualification Verdict

- **Verdict:** **`BLOCKED`** — No `EP02`/`SQLC08` implementation may bypass `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` (Stop Gate 3).
- **Remote CI:** `qualify-sql-diff.yml` remains queued for extended SQLite differential runs once `SQLC01` is resolved/waived.
