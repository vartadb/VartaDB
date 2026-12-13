# VartaDB ISO/IEC 9075:2023 SQL Conformance Specification (`SQLC01–10`)

**Version:** 1.0 (PRD V6 Companion) | **Date:** 2026-12-13 | **Status:** `DRAFT FOR OWNER REVIEW`  
**Governing Authority:** [VartaDB_PRD_V6.md §7A](VartaDB_PRD_V6.md) (v1.7) | **Test Domain:** `VF-029`

---

## 1. Purpose, Scope & Claims Policy

This specification defines VartaDB's standards-alignment program against **ISO/IEC 9075:2023 (SQL:2023)**, Parts 1 (*Framework*), 2 (*Foundation*), and 11 (*Information and Definition Schemas*), plus applicable technical corrigenda.

**Strict Claims Policy:**
1. **No Blanket Conformance Claims:** Parser acceptance, partial feature coverage, or raw pass percentages never justify claiming "ISO/IEC 9075:2023 Core Conformance." Core conformance may be claimed **only** after every mandatory Core Feature ID (and its subfeatures) is verified by `VF-029` against authorized normative clauses.
2. **Three Distinct Axes:**
   - **ISO/IEC 9075:2023 Conformance** (this document + [VartaDB_SQL2023_Feature_Matrix.md](VartaDB_SQL2023_Feature_Matrix.md))
   - **PostgreSQL Dialect & Wire Compatibility** (`M17`, Phase 3+)
   - **VartaQL–SQL Shared IR Parity** (`SQL-01..07`, `LS16`)
3. **Absent Normative Text Rule:** Where official ISO/IEC 9075:2023 Parts 1/2/11 text is not locally supplied in the repository, unverified Feature IDs MUST be marked `UNRESOLVED_NORMATIVE_ACCESS` rather than guessed or fabricated.

---

## 2. Shared Typed IR & Semantic Divergence Contract (`SQLC03`)

SQL (`varta-sql`) and VartaQL (`varta-vql`) maintain independent lexers/parsers and lower into **one shared typed IR (`varta-ir`)** with explicit `SemanticMode::Sql`. SQL is **never** translated into VartaQL source strings.

| Semantic Area | ISO/IEC 9075:2023 / VartaDB SQL (`SemanticMode::Sql`) | Native VartaQL (`SemanticMode::VartaQl`) | Shared IR Enforcement |
|---|---|---|---|
| **Absence & Nullity** | `IS NULL` matches both stored `Null` and `Missing` document fields; `LEFT JOIN` unmatched right columns emit `Null` | `is_null(p)` ≠ `is_missing(p)`; `LEFT JOIN` unmatched right fields emit `Missing` | `IrStage` & `BoundExpr` tag `SemanticMode`; `GROUP BY` merges `Missing`+`Null` in SQL only |
| **3VL & Short-Circuit** | Kleene 3VL (`T/F/U`); unordered boolean evaluation allowed when error-safe | Ordered left-to-right short-circuit preserving decisive `False and Error` / `True or Error` | `bound_expr_may_error` blocks unsafe index pushdown |
| **Sort Null Ordering** | `ASC` -> `NULLS LAST`; `DESC` -> `NULLS FIRST` (explicit `NULLS FIRST/LAST` planned under `SQLC04`) | Both `asc` and `desc` -> `Null` then `Missing` LAST | `cmp_sort_values` parameterized by `SemanticMode` |
| **Exact Arithmetic & Types** | Exact `BIGINT` (`i64`), `DOUBLE PRECISION` (`f64`), 38-digit `DECIMAL(p,s)`, `DATE`, `TIMESTAMP` (UTC µs), `BYTEA` (`hex:`/`base64:`), `BOOLEAN` | Same typed engine `Value` & checked overflow (`NUMERIC_OVERFLOW`) | Zero lossy `i64 -> f64` comparisons (`cmp_i64_f64`) |
| **Evaluation Order** | `FROM/JOIN → WHERE → GROUP BY → HAVING → SELECT → ORDER BY → LIMIT/OFFSET` | Left-to-right pipeline stages (`take` before `where` legal) | `varta-sql` lowers clauses in SQL logical evaluation order |

---

## 3. Policy Restrictions vs Standard SQL (`NONCONFORMING_BY_POLICY`)

VartaDB prioritizes security and data integrity over unconditional SQL permissiveness:
- **Unfiltered Mutations (`UPDATE`/`DELETE` without `WHERE`):** Rejected (`INVALID_QUERY` / `RESOURCE_LIMIT` cap) unless an explicit future relaxed mode is owner-authorized; documented as `NONCONFORMING_BY_POLICY` rather than bypassing `max_affected_rows` or guarded-mutation policies.
- **Protected Collections & Hidden Fields:** Unauthorized field/table references in predicates, `ORDER BY`, `GROUP BY`, `HAVING`, joins, or `EXPLAIN` fail closed (`FORBIDDEN`, opaque `"access denied"` on protected policies) before evaluation.
- **No Stacked Statements:** One SQL statement per `/v1/query` request (optional trailing `;`); multi-statement strings fail closed (`INVALID_QUERY`).

---

## 4. `SQLC01–SQLC10` Workstream Breakdown

1. **`SQLC01` (Normative Inventory):** Import verified ISO/IEC 9075:2023 Parts 1, 2, 11 Feature IDs once authorized text is provided; classify Mandatory Core vs Optional.
2. **`SQLC02` (Dialect & Version Negotiation):** Expose explicit `sql_compatibility_profile` (`"S1/S2"` now, `"SQL2023-Core-Subset"` / `"SQL2023-Core"` when qualified) via `/v1/capabilities` and `QueryRequest.language_version`.
3. **`SQLC03` (Types, Expressions & Collation):** Align SQL literal syntax (`DECIMAL '...'`, `DATE '...'`, `TIMESTAMP '...'`), `CAST(... AS ...)`, `COALESCE`, `CASE`, `LIKE`, and explicit collation error/support rules.
4. **`SQLC04` (S2 Closure):** Implement remaining S2 obligations over `varta-ir`: `HAVING`, `DISTINCT`, `OFFSET`, `NULLS FIRST/LAST`, set operations (`UNION [ALL]`, `INTERSECT`, `EXCEPT`), nonrecursive `WITH` CTEs, scalar/`IN`/`EXISTS` subqueries, arbitrary/composite primary keys, and `CHECK`/`UNIQUE`/`FOREIGN KEY` DDL syntax.
5. **`SQLC05` (`INFORMATION_SCHEMA` & `SQLSTATE`):**
   - Expose read-only RBAC-filtered `INFORMATION_SCHEMA` virtual views (`TABLES`, `COLUMNS`, `TABLE_CONSTRAINTS`, `REFERENTIAL_CONSTRAINTS`, `STATISTICS` / `SQL_FEATURES`) enforcing tenant and hidden-field policies (zero unauthorized metadata disclosure).
   - Map every `ErrorCode` deterministically to standard 5-character `SQLSTATE` codes alongside VartaDB's `ErrorResponse.code`.
6. **`SQLC06–07` (`VF-029` Conformance Runner & Scoped Report):** Run independent SQL:2023 conformance suites (SQLLogicTest + pinned PostgreSQL differential oracle for declared shared semantics) and publish a scoped Phase 2.6 report.
7. **`SQLC08–10` (Phase 3+ Core & Profiles):** Complete remaining Core obligations (`SQLC08`), selected SQL/JSON & SQL/PGQ (`SQLC09`), and driver/ORM/BI interoperability (`SQLC10`, `M17`, `VF-031`).
