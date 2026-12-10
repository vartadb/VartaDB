# VartaDB Known Limitations

> **Current Stage:** **Phase 2.5 — Stabilization and PRD Alignment** — Not production-ready. No production or alpha release has been cut (`S12` pending).

---

## 1. Concurrency & Isolation Model
- **Snapshot Isolation (Not Serializable):** MVCC provides Snapshot Isolation with first-committer-wins write-write conflict detection. Write skew across disjoint keys is possible under concurrent transactions. Serializable isolation (`M15`) is deferred to Phase 3.

## 2. Scale, Performance & Soak Verification (`S08`)
- **Large-Scale Benchmark & 60-Min Soak (`VERIFIED`):** Full 1M-document / 60-minute soak passed on `2026-12-10` ([docs/benchmarks/s08_raw_results.log](benchmarks/s08_raw_results.log), `1h0m51s`, exit `0`): `1,000,000` docs (`1,009,864 KiB` segment vs `65,536 KiB` cache = `15.4x` cache RAM), 4x+ lookups (`908 ops/s`, `p99=3.65 ms`, `0` errors), 16-writer `GroupCommitter` (`2,045 ops/s`, `p99=10.86 ms`, `0` errors), 60-minute soak across `60/60` windows (`6` WAL checkpoint rotations, `peak_rss=89,040 KiB`, `0` errors), and exact post-soak durability recovery (`checkpoint_seq=458631`, `latest_seq=476865`, `replayed_wal_entries=18234`).
- **Synchronous Single-Writer APFS Throughput:** Unbatched single-record synchronous `fsync` throughput on macOS APFS (`aarch64-apple-darwin`) measured **~246 ops/s** (p99 ~125 ms) in `p1_bench`, below the single-writer PRD P1 target (500 ops/s, p99 <= 50 ms) due to per-op APFS `F_FULLFSYNC`/flush overhead; concurrent `GroupCommitter` exceeds the target at `2,045 ops/s` (`p99=10.86 ms`).

## 3. SQL & VartaQL Scope Boundaries
- **SQL Dialect Scope:** `varta-sql` supports SQL S1 (`CREATE TABLE`, `CREATE INDEX`, `INSERT`, `UPDATE`, `DELETE`, `SELECT`, `BEGIN`, `COMMIT`, `ROLLBACK`, `$1` params) and scoped S2 `INNER JOIN` + `GROUP BY` + `COUNT`/`SUM`. `LEFT`/`OUTER JOIN`, `HAVING`, subqueries, CTEs, and window functions return explicit `ErrorCode::UnsupportedFeature`.
- **Phase 3/4 Extensions:** Historical snapshots (`as_of`), branching (`context`), graph traversal (`traverse`), vector similarity (`nearest`), and AI delegation remain gated for Phase 3/4 (`M14–M17`).

## 4. Verification, Tooling & Release Caveats (`S01`, `S10`, `S12`)
- **Platform Matrix:** Local verification runs on `aarch64-apple-darwin` (Rust `1.100.1`). Remote GitHub Actions (`ubuntu-latest`, `macos-latest`, `windows-latest`) passed at `51e9a1c` (`origin/phase-2.5-validation`), **but local commits `2bfbfa5` (`GAP-08`), `ba6a6e0` (`GAP-09`), and the `S08` remediation + doc updates are unpushed** and await remote CI validation (`S01`).
- **Tools Not Installed Locally:** `cargo-deny`, `cargo-audit`, `cargo-fuzz`, and `node`/`npm` (TypeScript `tsc` build in `sdks/typescript`) are not installed locally (`NOT RUN` locally; `cargo-deny`/`cargo-audit`/`tsc` run in remote CI).
- **Release Governance (`S12`):** `v0.1.0-alpha` release artifacts, checksums, SBOM, independent human review, and owner `GO` are **BLOCKED** pending `S01` remote CI on latest HEAD and independent review.

## 5. Owner Decisions
- **License Selection (Resolved):** **Apache-2.0** for Core/SDKs + separate **Commercial License** for Enterprise/Cloud features (see `LICENSE` and `NOTICE`).
- **Pending:** Owner authorization to push `phase-2.5-validation` to GitHub for `S01` remote CI, execute `S12` independent review, and approve Phase 3 advancement only after all `S01–S12` gates pass.

## 6. Future / Unimplemented Capabilities (`PRD v1.4 §10A` — `PLANNED / NOT SUPPORTED`)
The following capabilities from [VartaDB_PRD_V3.md](plan/VartaDB_PRD_V3.md) (v1.4) and [VartaDB_Development_Plan.md](plan/VartaDB_Development_Plan.md) (v2.2) are **`PLANNED` only — NOT implemented, NOT supported, and must return explicit `UNSUPPORTED_FEATURE` errors if invoked**:
- **Core Enterprise (`P3C`):** `M14` temporal snapshots/`as_of`/branches, `M15` serializable isolation (currently Snapshot Isolation only), `M16` consensus replication/sharding, `M17` PostgreSQL wire compatibility.
- **Enterprise Programmability (`P3A`):** `EP01` logical/materialized views, `EP02` SQL window functions/recursive CTEs/temp tables, `EP03` `VartaScript` procedural DSL, `EP04` `BEFORE`/`AFTER` triggers, `EP05` durable async outbox/scheduler, `EP06` stored object lifecycle (`CREATE VIEW`/`PROCEDURE`/`TRIGGER`/`CALL`).
- **Trusted Database (`P3B`):** `TD01` `VartaGuard` impact graph, `TD02` `VartaRules` cross-record invariants, `TD03` `VartaUndo` selective compensating rollback, `TD04` `Data Passport`, `TD05` `Query SLA Contract` scheduling, `TD06` purpose-based access control, `TD07` behavioral database firewall.
- **Intelligent Database & Unified Platform (`P4A`, `P4B`, `P5`):** `M18` delegated AI agent identity, `AI01–AI05` (`VartaSim`, `VartaAgent`, explainable provenance, autonomous advisor, policy/schema simulation), `M19–M21` (vector/full-text/graph/WASM/HTAP), `UP01–UP04` (geo/time-series, continuous streaming, federation, edge sync), and `R1–R6` / `RD01–RD05` research proposals.
