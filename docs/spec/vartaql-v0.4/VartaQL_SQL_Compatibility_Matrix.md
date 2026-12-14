# VartaQL v0.4 & SQL S1/S2 Compatibility Matrix (`LS16`, `LS18`)

**Governing Authority:** PRD v1.6 §7A & §7B (`LS09`, `LS16`, `LS18`) | **Crates:** `varta-vql`, `varta-sql`, `varta-ir`, `varta-query`, `varta-server`

---

## 1. Shared Engine Architecture Guarantee

VartaQL (`.vql`) and SQL (`.sql`) use separate lexers/parsers and lower into **one shared typed IR (`varta-ir`)** with explicit `SemanticMode::{VartaQl, Sql}` tags. Neither language is ever translated into source strings of the other. Both share one `Catalog`, `TransactionManager`, optimizer, `varta-security` policy engine, `DiskJournal`, and `/v1` server/embedded API (`SQL-02`, `SQL-03`, `SQL-05`).

---

## 2. Dialect Feature & Semantic Comparison Matrix

| Operation / Concept | VartaQL v0.4 | SQL S1 / S2 | Difference / Compatibility Note |
|---|---|---|---|
| **Single-row lookup** | `users.get($id)` | `SELECT * FROM users WHERE _id = $1;` | Equivalent result; `.get` emits `PrimaryKeyLookup` |
| **Filtered read + sort + limit** | `users.where(a >= $1).sort(b desc).take(20)` | `SELECT * FROM users WHERE a >= $1 ORDER BY b DESC LIMIT 20;` | Identical typed non-null results (`L14`); SQL `LIMIT` is literal `uint` in S1 |
| **Projection & aliases** | `.select(name, city = address.city)` | `SELECT name, city FROM users;` *(S1: top-level columns)* | VartaQL drops unselected fields after `.select()`; strict SQL rejects unknown cols (`UNKNOWN_FIELD`) |
| **Null vs Missing** | `is_null(a)` ≠ `is_missing(a)` | `a IS NULL` matches both SQL `NULL` and absent field | Preserved explicitly in `varta-ir` via `SemanticMode` |
| **Sort ordering of null/missing** | Both Directions: `Missing` & `Null` **LAST** (`Null` before `Missing`) | `ASC`: `NULLS LAST`; `DESC`: `NULLS FIRST` | PostgreSQL-inspired SQL default vs VartaQL `LS08` |
| **Inner Join** | `.join(c as cu, on = o.cid == cu._id)` (`P2`) | `INNER JOIN c cu ON o.cid = cu._id` (`S2`) | Equivalent equality matching; null/missing never match |
| **Outer (`LEFT`) Join** | `type = "left"` -> unmatched right fields are **`Missing`** | `LEFT JOIN` -> unmatched right columns are SQL **`NULL`** | Explicitly documented divergence (`LS09`) |
| **Group & Aggregate** | `.group(k).aggregate(...)` (`Missing` != `Null` group) | `GROUP BY k` (`Missing` merged with `Null` group) | Both obey identical empty-global vs empty-grouped & overflow rules (`LS09`) |
| **DDL** | `create/drop collection`, `create index` | `CREATE/DROP TABLE` (strict schema + `_id TEXT PRIMARY KEY`), `CREATE INDEX` | Shared catalog persistence & `DROP` WAL logging |
| **DML** | `.insert(...)`, `.where(...).update(...)`, `.where(...).delete()` | `INSERT ... VALUES`, `UPDATE ... SET ... WHERE`, `DELETE FROM ... WHERE` | Both enforce affected-row cap & guarded-mutation policy (`LS13`) |
| **Transactions** | `begin`, `commit`, `rollback` | `BEGIN;`, `COMMIT;`, `ROLLBACK;` | Mixed VartaQL + SQL statements share one MVCC snapshot & commit coordinator (`SQL-03`) |
| **Unsupported syntax** | Unimplemented P2/P3/P4 keywords | Window functions, recursive CTE, `DISTINCT`, `HAVING` *(unless S2 verified)*, subqueries (`SQL-S1`) | Fail closed with `UNSUPPORTED_FEATURE` (never silently dropped!) |

---

## 3. Protocol Version Negotiation & Client Integration Checklist (`LS03`, `LS18`)

### API & CLI/SDK Negotiation
- **`GET /v1/capabilities` Feature & Dialect Manifest:**
  - `default_vartaql_version: "0.4"`
  - `supported_vartaql_versions: ["0.4", "0.2-legacy"]`
  - `sql_compatibility_profile: "S1/S2"`
- **`POST /v1/query` & `POST /v1/transactions/{id}/query` Version Negotiation:**
  - Accepts `language: "vartaql" | "sql"` and optional `language_version?: string`.
  - `language: "vartaql"` with omitted `language_version` or `"0.4"` enforces canonical VartaQL `v0.4` (`.take`, `.group`, `.aggregate`); deprecated legacy stage names (`.limit`, `.group_by`, `.agg`) fail closed with `INVALID_QUERY` and actionable migration diagnostics.
  - `language: "vartaql"` with `language_version: "0.2-legacy"` accepts legacy `.limit`, `.group_by`, and `.agg` stage aliases **only** when the pipeline stage order is semantically equivalent to VartaQL `v0.4` left-to-right ordered execution; legacy fixed-slot stage orders that would change query results (e.g., `.limit(...)` preceding `.where`/`.sort`/`.group_by`/`.agg`, `.select(...)` preceding `.join`/`.group_by`/`.agg`, or post-projection references to dropped fields) fail closed (`INVALID_QUERY` / `UNKNOWN_FIELD`).
  - Unknown or unsupported `language_version` values (e.g., `"9.9"` for VartaQL or `"postgres-17"` for SQL) fail closed with `UNSUPPORTED_VERSION` (HTTP `501 Not Implemented`).
- **CLI Formatter & Safe Legacy Migration (`vartadb format` / REPL `.format`):**
  - `vartadb format --vql '<stmt>'` (or `--file <path>`) validates syntax, AST-to-IR lowering, `RelationKind` transitions, and post-projection field visibility offline, emitting canonical VartaQL `v0.4`.
  - `vartadb format --source-version 0.2-legacy --vql 'orders.where(status == "paid").group_by(cid).agg(c = count()).limit(5)'` rewrites semantically equivalent `0.2-legacy` queries to canonical `v0.4` (`orders.where(status == "paid").group(cid).aggregate(c = count()).take(5)`), while rejecting inequivalent fixed-slot stage orders (`users.limit(2).sort(age desc)`, `users.select(name).sort(age desc)`).
  - `vartadb query` and `vartadb shell` accept `--language-version <0.4|0.2-legacy|S1/S2>`, plus interactive `.version` and `.format` shell commands.
- **Official Connectors (`vartadb/VartaDB-Connector`):**
  - First-party Rust `VartaClient` (`crates/varta-client`) exposes `capabilities()`, `query_with_version(...)`, and `txn_query_with_version(...)` while keeping `query(...)` / `query_with_language(...)` 100% backwards-compatible (`language_version: None` -> server default `"0.4"`).
  - Standalone multi-language connectors (`github.com/vartadb/VartaDB-Connector`: Go, Java, PHP, C#/.NET 8 + ADO.NET, Ruby, C11/C++17, Python, TypeScript, JDBC Type-4, ODBC 3.x, Power BI, Tableau, Kafka, Flink, Airflow) serialize JSON `{"vql", "params", "language"}` over `/v1` TLS 1.3; omitted `language_version` remains wire-compatible via `#[serde(default)]` and routes canonical `0.4` VartaQL & `S1/S2` SQL without breaking changes (callers executing unmigrated `.limit`/`.group_by`/`.agg` scripts can pass `"language_version": "0.2-legacy"` in the JSON body).

### Studio Integration Status & Read-Only Compatibility Audit (`VQL13`)
- **Governance Status:** VartaDB Studio (`VartaDB-Studio` private repository, inspected read-only at local sibling path `/Users/daniel/DEV/VARTADB/studio`) is an external repository not compiled by engine CI. Per Step 4 / `LS18` governance rules, live end-to-end Studio UI integration remains **`NOT VERIFIED` in engine CI**, with the following verified read-only source audit findings (`2026-12-13`):
  - [x] **Transport & `/v1/capabilities` Wire Compatibility:** `studio/crates/studio-adapter/src/lib.rs` (`:307`, `:384`) probes `GET /v1/capabilities` and posts `POST /v1/query` JSON payloads; additive `#[serde(default)]` fields (`default_vartaql_version`, `supported_vartaql_versions`, `sql_compatibility_profile`, `language_version`) preserve full JSON wire compatibility, and keyset table pagination already emits canonical `.sort(...).take(...)` (`studio/crates/studio-model/src/query_ir.rs:409-413`).
  - [ ] **Action Required in `VartaDB-Studio` Repo (Aggregation Stage Alias):** Read-only inspection found Studio's Visual/Simple Query Builder and AI template still emit legacy `.agg(...)` instead of canonical v0.4 `.aggregate(...)` (`studio/crates/studio-model/src/query_ir.rs:380`, `studio/web/src/query-builder/vartaql-adapter/index.ts:88`, `studio/crates/studio-server/src/ai_assistant.rs:459`, and editor autocomplete `studio/web/src/query-builder/code-editor/grammar.ts:12-13`). Against VartaDB `0.4` default mode, Studio aggregate queries will receive `INVALID_QUERY` migration guidance unless Studio either updates `.agg(` -> `.aggregate(` (and autocomplete `.group_by(` -> `.group(`) or sends `"language_version": "0.2-legacy"`.
  - [ ] Visual Builder / Code Editor `Optional` vs `Nullable` column badge distinction and strict nested-path schema hints.
  - [ ] Guarded Mutation UI binding verification against `VQL10` atomic `in_flight` preview/consume & `UNKNOWN_COMMIT` idempotency lookup.
