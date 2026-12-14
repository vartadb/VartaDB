# VartaDB T02 Preparation: SQL:2023 Backlog, Unified CLI `VF-028`, `VF-029` & Studio Defect Plan (`OD-10`, `OD-11`)

**Version:** 1.0 | **Date:** 2026-12-13 | **Status:** `PREPARATION ONLY (Zero production SQL/CLI code modified in T02)`

---

## 1. Accurate SQL S2 Closure Backlog (`SQLC01–04` Target for `T03`/`T04`)

| Backlog ID | SQL Feature | Current `varta-sql` State | Target Shared IR (`varta-ir`) Work | Priority |
|---|---|---|---|---|
| `S2-GAP-01` | `HAVING <predicate>` post-aggregate filter | `UNSUPPORTED_FEATURE` | Lower `HAVING` to post-`Aggregate` `IrStage::Filter` | P0 (`SQLC04`) |
| `S2-GAP-02` | `SELECT DISTINCT` | `UNSUPPORTED_FEATURE` | Add `IrStage::Distinct` with `SemanticMode::Sql` null-merging | P0 (`SQLC04`) |
| `S2-GAP-03` | `OFFSET <n>` & explicit `NULLS FIRST \| LAST` | `UNSUPPORTED_FEATURE` | Add `IrStage::Offset` + per-key `NullOrder` in `SortKey` | P0 (`SQLC04`) |
| `S2-GAP-04` | Set operations (`UNION [ALL]`, `INTERSECT`, `EXCEPT`) | `UNSUPPORTED_FEATURE` | Extend `IrStage::Union` -> `SetOp { Union, UnionAll, Intersect, Except }` | P1 (`SQLC04`) |
| `S2-GAP-05` | Nonrecursive `WITH` CTEs & scalar/`IN`/`EXISTS` subqueries | `UNSUPPORTED_FEATURE` | Scoped CTE binder + bounded subquery lowering in `varta-ir`/`varta-query` | P1 (`SQLC04`) |
| `S2-GAP-06` | Arbitrary/composite `PRIMARY KEY`, `UNIQUE`, `CHECK`, `FOREIGN KEY` DDL | `PARTIAL` (`_id TEXT PRIMARY KEY` required) | Extend `varta-sql` DDL lowering to `varta-catalog` `FieldConstraint`/`ForeignKey` | P1 (`SQLC04`) |
| `S2-GAP-07` | `RIGHT` / `FULL OUTER JOIN` | `UNSUPPORTED_FEATURE` | Extend `HashJoin` right/full unmatched row emission | P2 (`SQLC04`) |
| `S2-GAP-08` | `INFORMATION_SCHEMA` & `SQLSTATE` (`SQLC05`) | `NOT_IMPLEMENTED` | RBAC-filtered virtual metadata views + 5-char `SQLSTATE` mapping | P1 (`SQLC05`) |

**Normative Access Blocker (`OD-01`):** Official ISO/IEC 9075:2023 Parts 1, 2, 11 texts are not locally available; unimported Feature IDs remain `UNRESOLVED_NORMATIVE_ACCESS`.

---

## 2. Independent `VF-029` SQL Conformance Test Cases (Fixture Matrix)

Canonical machine-readable fixtures are stored in [sql_s2_independent_fixtures.json](../../tools/varf/fixtures/sql_s2_independent_fixtures.json).

| Case ID | Scenario | Independent Expected Outcome | Phase Target |
|---|---|---|---|
| `VF029-001` | `SELECT cid, SUM(amt) AS tot FROM orders GROUP BY cid HAVING SUM(amt) > 200` | Only groups with `tot > 200`; `NULL` & `Missing` keys merged into one `NULL` group | `T04` (`SQLC04`) |
| `VF029-002` | `SELECT DISTINCT dept FROM staff ORDER BY dept ASC NULLS FIRST` | Deduplicated `dept` with single `NULL` first | `T04` (`SQLC04`) |
| `VF029-003` | `WITH paid AS (SELECT cid, amt FROM orders WHERE status = 'paid') SELECT cid, COUNT(*) FROM paid GROUP BY cid` | Equivalent to inline filtered aggregate; CTE name scoped to single statement | `T04` (`SQLC04`) |
| `VF029-004` | `UPDATE accounts SET bal = 0` (unfiltered bulk DML) | Fails closed (`INVALID_QUERY` / `NONCONFORMING_BY_POLICY`), 0 rows modified | Existing (`VQL08`) |
| `VF029-005` | `SELECT * FROM INFORMATION_SCHEMA.TABLES` as `analyst` | Exposes only authorized collections; hidden/cross-tenant tables omitted | `T04` (`SQLC05`) |

---

## 3. Unified CLI `VF-028` Test Cases (`CLI01–10` Prep)

| Case ID | Scenario | Expected Outcome & Exit Code |
|---|---|---|
| `VF028-001` | Noninteractive `vartadb query --output json` vs `csv` | Rows strictly on `stdout`; diagnostics/timing strictly on `stderr`; exit `0` |
| `VF028-002` | `vartadb shell` PTY multiline statement + `\language sql` inside open txn | Buffers until complete; switches dialect on same `txn_id` without implicit commit; exit `0` |
| `VF028-003` | Secret hygiene: `--password` flag rejected; password via `--password-file` / `VARTA_PASSWORD_FD` | Never accepts password in `argv`; redacts secrets from `~/.vartadb_history` |
| `VF028-004` | Deterministic exit codes across auth (`3`), syntax (`2`), conflict (`4`), timeout (`5`), unreachable (`6`) | Exact mapped exit code `2..6` |
| `VF028-005` | Legacy `.language` / `.format` REPL alias | Works with documented deprecation warning pointing to `\language` / `\format` |

---

## 4. Formal Compatibility Defect: `DEFECT-STUDIO-001` (`OD-11`)

- **Defect ID:** `DEFECT-STUDIO-001` (**Severity:** `P2` Compatibility; `NOT_FIXED` pending Studio repo authorization)
- **Pinned Studio Commit:** `vartadb/VartaDB-Studio` `main` at `cd0f4c2312b59e9de572931d54899c435807a2e9` (`studio-server 0.1.0-dev`, `vartadb-studio-web 0.1.0-dev`).
- **Symptom:** Studio's Visual/Simple Query Builder, AI template, and editor grammar still emit deprecated `.agg(...)` / `.group_by(...)` (`studio/crates/studio-model/src/query_ir.rs:380`, `studio/web/src/query-builder/vartaql-adapter/index.ts:88`, `studio/crates/studio-server/src/ai_assistant.rs:459`, `studio/web/src/query-builder/code-editor/grammar.ts:12-13`), which VartaDB `0.4` default mode rejects with `INVALID_QUERY`.
- **Remediation & Semantic Migration Test Plan (No blind global replace):**
  1. Verify `/v1/capabilities` negotiation (`default_vartaql_version: "0.4"`, `supported_vartaql_versions: ["0.4", "0.2-legacy"]`).
  2. Test semantic migration equivalence across: (a) `.agg(...)` -> `.aggregate(...)` & `.group_by(...)` -> `.group(...)`, (b) projected field aliases & post-projection `.sort(...)` visibility, (c) empty global singleton vs empty grouped 0 rows, (d) `NULL` vs `Missing` in `LEFT JOIN` and `count(path)`, and (e) `0.2-legacy` vs `0.4` parity before cutting over Studio templates.
