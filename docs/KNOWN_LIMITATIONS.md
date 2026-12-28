# VartaDB Known Limitations

> **Current Stage:** **Phase 2.6 (`v0.2.0-alpha.1` developer alpha) + Phase 3 `M15` SSI & `M14` Temporal Snapshots / CoW Branches (`M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` on `phase-3-dev` @ `310b1fb`)** — Not enterprise-production-ready (`Independent Human Reviewer = PENDING`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`). Subsequent Phase 3 milestones (`M16`, `M17`, `EP01–EP06`, `TD01–TD07`, `FMC01–FMC10`) remain `PLANNED` and gated on explicit owner authorization.

---

## 1. Concurrency & Isolation Model (`M15` Verified)
- **Serializable Snapshot Isolation (SSI):** `IsolationLevel::Serializable` (plus default `SnapshotIsolation`) is implemented and qualified (`M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`), preventing write-skew and phantom anomalies (SQLSTATE `40001`). `KL-02 = TARGET_MET` (`57,971.7 ops/s` YCSB-B Memory baseline preserved).

## 1A. Temporal Snapshots & Copy-on-Write Branches (`M14` Verified, No Branch Merging)
- **Branch Merging Excluded:** M14 implements `AS OF SYSTEM TIME <seq>` / `.as_of(<seq>)`, `CREATE BRANCH`, `DROP BRANCH`, `SHOW BRANCHES`, and read-only `diff_branch`; branch merging is intentionally excluded from M14 scope.
- **Checkpoint Materialization:** `DiskJournal::open` materializes `CheckpointState` before `Engine::open` bounded `5,000`-entry recovery batching; streaming checkpoint decoding is retained as a future sizing item (`1M` encrypted recovery verified at `3.25 GiB` peak RSS and `7.15 s` reopen on `15 GiB` RAM).

## 2. Scale, Performance & Soak Verification (`S08`)
- **Large-Scale Benchmark & 60-Min Soak (`VERIFIED`):** Full 1M-document / 60-minute soak passed on `2026-12-10` ([docs/benchmarks/s08_raw_results.log](benchmarks/s08_raw_results.log), `1h0m51s`, exit `0`): `1,000,000` docs (`1,009,864 KiB` segment vs `65,536 KiB` cache = `15.4x` cache RAM), 4x+ lookups (`908 ops/s`, `p99=3.65 ms`, `0` errors), 16-writer `GroupCommitter` (`2,045 ops/s`, `p99=10.86 ms`, `0` errors), 60-minute soak across `60/60` windows (`6` WAL checkpoint rotations, `peak_rss=89,040 KiB`, `0` errors), and exact post-soak durability recovery (`checkpoint_seq=458631`, `latest_seq=476865`, `replayed_wal_entries=18234`).
- **Synchronous Single-Writer APFS Throughput:** Unbatched single-record synchronous `fsync` throughput on macOS APFS (`aarch64-apple-darwin`) measured **~246 ops/s** (p99 ~125 ms) in `p1_bench`, below the single-writer PRD P1 target (500 ops/s, p99 <= 50 ms) due to per-op APFS `F_FULLFSYNC`/flush overhead; concurrent `GroupCommitter` exceeds the target at `2,045 ops/s` (`p99=10.86 ms`).

## 3. SQL & VartaQL Scope Boundaries
- **SQL Dialect Scope:** `varta-sql` supports SQL S1 (`CREATE TABLE`, `CREATE INDEX`, `INSERT`, `UPDATE`, `DELETE`, `SELECT`, `BEGIN`, `COMMIT`, `ROLLBACK`, `$1` params) and scoped S2 `INNER JOIN` + `GROUP BY` + `COUNT`/`SUM`. `LEFT`/`OUTER JOIN`, `HAVING`, subqueries, CTEs, and window functions return explicit `ErrorCode::UnsupportedFeature`.
- **Phase 3/4 Extensions:** Historical snapshots (`as_of`), branching (`context`), graph traversal (`traverse`), vector similarity (`nearest`), and AI delegation remain gated for Phase 3/4 (`M14–M17`).

## 4. Verification, Tooling & Release Caveats (`S01`, `S10`, `S12`)
- **Platform Matrix:** Native GitHub Actions CI (`ubuntu-latest`, `macos-latest`, `windows-latest`), `fmt`, `clippy`, `validate_governance.py --ci`, `cargo-deny`, `cargo-audit`, and TypeScript `tsc --noEmit` **PASSED** in run `48473615185` on commit `99687d8b40adfa0a08a862c1a331e69d3f7e714b` (`https://github.com/vartadb/VartaDB/actions/runs/48473615185`).
- **Tools Not Installed Locally:** `cargo-deny`, `cargo-audit`, `cargo-fuzz`, and `node`/`npm` are not installed locally (`cargo-deny`, `cargo-audit`, and `tsc` ran in remote CI on `99687d8b`; `cargo-fuzz` remains `NOT RUN`; local `VQL01–VQL15` changes await remote push & CI re-run).
- **Windows Directory `sync_dir` Under `#![forbid(unsafe_code)]`:** On non-Unix platforms (Windows), `varta_storage::platform::sync_dir` validates directory existence/type (failing closed with `ErrorCode::StorageError` if missing or not a directory), while file-level `sync_all()` is enforced; raw Win32 directory-handle `FlushFileBuffers` (`FILE_FLAG_BACKUP_SEMANTICS`) is not used because `#![forbid(unsafe_code)]` is enforced across `varta-storage`.
- **External `VartaDB-Studio` Integration:** Inspected read-only in sibling workspace (`studio/`); live Studio UI integration is **`NOT VERIFIED`** in engine CI, and Studio Query Builder / AI templates still emit legacy `.agg(...)` requiring a Studio-side update to `.aggregate(...)` or `"language_version": "0.2-legacy"`.
- **Phase 3 Gate:** `v0.1.0-alpha` pre-release was authorized and tagged at `ef3babf`; Phase 2.6 (`VQL01–VQL15`) is **`READY FOR OWNER REVIEW`** ([PHASE_2_6_QUALIFICATION_REPORT.md](PHASE_2_6_QUALIFICATION_REPORT.md)). Explicit owner authorization is required before pushing or advancing to any Phase 3 milestone (`M14–M17`, `EP01–EP06`, `TD01–TD07`, `FMC01–FMC10`).

## 5. Owner Decisions
- **License Selection (Resolved):** **Apache-2.0** for Core/SDKs + separate **Commercial License** for Enterprise/Cloud features (see `LICENSE` and `NOTICE`).
- **Pending:** Explicit owner review of Phase 2.6 ([PHASE_2_6_QUALIFICATION_REPORT.md](PHASE_2_6_QUALIFICATION_REPORT.md)), authorization to push `VQL01–VQL15` to remote CI, and explicit owner `GO` before advancing to any Phase 3 milestone (`P3A`/`P3B`/`P3C`/`P3-FMC`).

## 6. Future / Unimplemented Capabilities (`PRD v1.5 §10A & §10B` — `PLANNED / NOT SUPPORTED`)
The following capabilities from [VartaDB_PRD_V4.md](plan/VartaDB_PRD_V4.md) (v1.5) and [VartaDB_Development_Plan.md](plan/VartaDB_Development_Plan.md) (v2.3) are **`PLANNED` only — NOT implemented, NOT supported, NOT certified, and must return explicit `UNSUPPORTED_FEATURE` errors if invoked**:
- **Core Enterprise (`P3C`):** `M14` temporal snapshots/`as_of`/branches, `M15` serializable isolation (currently Snapshot Isolation only), `M16` consensus replication/sharding, `M17` PostgreSQL wire compatibility.
- **Enterprise Programmability (`P3A`):** `EP01` logical/materialized views, `EP02` SQL window functions/recursive CTEs/temp tables, `EP03` `VartaScript` procedural DSL, `EP04` `BEFORE`/`AFTER` triggers, `EP05` durable async outbox/scheduler, `EP06` stored object lifecycle (`CREATE VIEW`/`PROCEDURE`/`TRIGGER`/`CALL`).
- **Trusted Database (`P3B`):** `TD01` `VartaGuard` impact graph, `TD02` `VartaRules` cross-record invariants, `TD03` `VartaUndo` selective compensating rollback, `TD04` `Data Passport`, `TD05` `Query SLA Contract` scheduling, `TD06` purpose-based access control, `TD07` behavioral database firewall.
- **Financial Mission-Critical Profile (`P3-FMC` — `PLANNED`, NOT BI-Certified):** `FMC01–FMC10` (strict monetary fixed-point serializability, durable outcome registry, append-only balanced ledger/transfer primitives, `2/2/1` shared-nothing Raft, cross-shard atomic 2PC, HSM/dual-control operations, isolated cyber recovery vault, 72h synthetic benchmark, and staged institutional pilot). Neither BI-FAST nor PADG compliance/certification is claimed.
- **Intelligent Database & Unified Platform (`P4A`, `P4B`, `P5`):** `M18` delegated AI agent identity, `AI01–AI05` (`VartaSim`, `VartaAgent`, explainable provenance, autonomous advisor, policy/schema simulation), `M19–M21` (vector/full-text/graph/WASM/HTAP), `UP01–UP04` (geo/time-series, continuous streaming, federation, edge sync), and `R1–R6` / `RD01–RD05` research proposals.
