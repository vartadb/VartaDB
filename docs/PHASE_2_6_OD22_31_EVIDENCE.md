# Phase 2.6 — OD-22..OD-31 Evidence Report (T05–T10, SQLC05, CLI01–10)

**Branch:** `phase-2.6-validation` | **Host:** macOS aarch64 (Apple M1), Rust 1.100.1 | **Date:** 2026-12-13
Status vocabulary: `TESTED_LOCALLY` / `PARTIAL` / `NOT RUN` / `BLOCKED`. Nothing here is `QUALIFIED` or `OWNER_APPROVED`.

## 1. Baseline
- Prior CI run `49106224598` on `f34241d75ceac875487fbf1543513188a3312f97`: all 4 jobs `success` (Windows included). That evidence applies **only** to `f34241d`.
- `Cargo.lock` change (`uuid` added to `varta-sql`) audited and committed in `08121f2`; later commits require a fresh CI run (see §12).

## 2. SQLC05 (INFORMATION_SCHEMA + SQLSTATE) — `TESTED_LOCALLY`
- Views: SCHEMATA, TABLES, COLUMNS, TABLE_CONSTRAINTS, KEY_COLUMN_USAGE, REFERENTIAL_CONSTRAINTS, TABLE_PRIVILEGES, SQL_FEATURES. Unknown views fail `0A000`.
- RBAC-, tenant- and masked-field-filtered per principal; test `t05_sqlc05_information_schema_and_sqlstate`.
- SQL_FEATURES uses VartaDB-local IDs (`VSQL-*`); **no ISO Feature IDs invented**.
- SQLSTATE exposed as `ErrorCode::sqlstate()` and `sqlstate` field in HTTP `ErrorResponse`.
- Known limitation: constraint rows for table-level `CHECK` beyond the supported subset are not listed; `UNIQUE`/`PK` names for composite keys are derived, not user-declared.

## 3. CLI01–10 — `TESTED_LOCALLY` (macOS); Windows interactive `NOT VERIFIED`
- `vf028_cli_integration` 3/3 pass (non-interactive formats/profiles/exit codes/rollback; POSIX `pty`; `--interactive` prompt/describe-constraints/SQLSTATE/completion).
- **Windows:** no ConPTY test exists. The `--interactive` flag exercises prompt logic over pipes only; it does **not** prove Windows terminal compatibility. Gate stays `PARTIAL`.
- Completion is exposed via `\complete`; true as-you-type readline completion is not implemented.

## 4. T05/T06 — `TESTED_LOCALLY`
- `t05_t06_concurrency_recovery`: concurrent unique insert (second commit fails), CHECK-failure multi-row rollback, composite-PK persistence across checkpoint + restart + encrypted backup/restore.
- **Defect found & fixed:** composite unique indexes were not persisted in WAL/checkpoint → uniqueness silently lost after restart/restore. Fixed via `StorageOp::CreateCompositeIndex` and index-def-preserving checkpoint replay (`b839a97`). Adds a WAL op variant: replay of new WALs by old binaries is unsupported (forward-only; no data-dir migration performed).
- **Not proven:** concurrent parent-delete vs child-insert is exercised without assertion — under Snapshot Isolation an orphan can result (no serializable FK). Documented SI limitation, **not** a pass. WAL/checkpoint *interruption* fault injection for the new DDL ops, upgrade/migration compatibility: `NOT RUN`.

## 5. T07 Security — `TESTED_LOCALLY`
- `t07_security_validation` passes: row ownership, masked-field predicate/sort/CTE/correlated-subquery denial, cross-tenant CTE/IN/EXISTS denial, protected-drop, privilege escalation, guarded-mutation bypass, oversized query, secret redaction.
- **Defect found & fixed (security):** `RowFieldPolicy::authorize_predicate_field` did not match alias-qualified names (`x.salary`), allowing a masked-field predicate via correlated subquery alias (`07c5cd8`).
- Not run: network-level fuzzing, constraint-based information leakage (unique/FK error oracle) analysis, export/log credential scans. `cargo audit`/`deny` run in CI only.

## 6. T08 Performance — `PARTIAL`
- Workload B, memory, 10k/10k: T02 `114,093 ops/s` vs one `100,165 ops/s` run (−12.2%).
- Controlled re-run, memory, 100k/100k, 8T, seed 42: **62,264** and **74,216 ops/s** (19% run-to-run spread; p99 616 µs vs 468 µs). The spread exceeds the claimed regression, so the single 10k comparison is **not conclusive in either direction**. A regression is neither confirmed nor ruled out; no baseline at 100k on the T02 commit was run.
- Disk B 10k: 2,696 ops/s run phase, load 143 ops/s (single sample).
- **NOT RUN:** warmup/repeat matrix on T02 vs HEAD builds, 1M dataset, 60-minute soak on this revision (historical S08 soak is for an older revision and is not reused as current).

## 7. T09 Fuzz / differential — `PARTIAL`
- `vf029_independent_differential.py`: 5 independent fixtures executed + 11 SQL differentials vs **SQLite 3** (system `sqlite3`, not PostgreSQL) — all pass after fix. Oracle = SQLite, never VartaDB output.
- **Defect found & fixed:** `SELECT cid, SUM(amt) ... GROUP BY` returned null for aggregate columns (aggregate aliases missing from projection) (`887860a`).
- NULL ordering differs (SQLite NULLs-first vs VartaDB NULLs-last for ASC); tests use explicit `NULLS FIRST`. Not a bug per spec, but a documented divergence.
- `proptest` (512 cases) for parsers and scan/index equivalence pass.
- **NOT RUN:** `cargo-fuzz` (not installed), PostgreSQL differential (not installed), SQLLogicTest import, storage/protocol fuzzing.

## 8. T10 Connector/Studio — `PARTIAL`
Exact commits: engine `887860a`, VartaDB-Connector `319a271a7b6e230e06ccb10e863cb12772a01c84`.

| Target | Result |
|---|---|
| Python SDK | **Live E2E 7/7 pass** (login, SQL+HAVING, canonical `group().aggregate()`, legacy `agg` rejected on v0.4, NOT_FOUND mapping, INFORMATION_SCHEMA, txn rollback) |
| Rust client | exercised via `varta-cli`/`varta-client` tests only |
| CLI | `TESTED_LOCALLY` |
| TypeScript, Go, PHP | `NOT RUN` — `node`/`go`/`php` not installed |
| Java, JDBC, ODBC, .NET, Ruby, C++ | `NOT RUN` (no Maven/toolchains exercised) |
| Studio (private repo) | `NOT RUN` — repository not present in the workspace; `DEFECT-STUDIO-001` remains **OPEN** |

Python connector gaps found: no `language_version`, no `X-VartaDB-Database` selection, no `/v1/capabilities`, no `sqlstate` on `VartaError`. Fixture `STUDIO-COMPAT-001` corrected (previously listed identical legacy/canonical strings).

## 9. SQL S2 / SQL:2023 — see `docs/plan/VartaDB_SQL2023_Feature_Matrix.md` v1.2
S2 stays `PARTIAL`: `FROM` subqueries unsupported, composite FK unsupported, CHECK restricted to literal ranges / non-empty.

## 10. S01–S12 / VQL01–VQL15
No state upgraded. S08 soak, S01 CI and other Phase 2.5 evidence are historical for earlier revisions. VQL08/13/14: `PARTIAL`; VQL15: `IN_PROGRESS`.

## 11. Blockers
Missing toolchains (go, php, node, cargo-fuzz, PostgreSQL, Maven); private Studio repo; no Windows ConPTY harness; no 60-min/1M soak on this revision; independent human reviewer undesignated.

## 12. T11 plan (proposed)
Fresh multi-OS CI on final SHA → Windows ConPTY harness → install go/php/node and run SDK E2E → PostgreSQL + SQLLogicTest differentials → cargo-fuzz → T08 matrix + 60-min soak → Studio fixes in isolated workspace → independent review.
