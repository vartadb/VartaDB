# VartaDB Known Limitations

> **Current Stage:** **Phase 2.5 — Stabilization and PRD Alignment** — Not production-ready. No production or alpha release has been cut (`S12` pending).

---

## 1. Concurrency & Isolation Model
- **Snapshot Isolation (Not Serializable):** MVCC provides Snapshot Isolation with first-committer-wins write-write conflict detection. Write skew across disjoint keys is possible under concurrent transactions. Serializable isolation (`M15`) is deferred to Phase 3.

## 2. Scale, Performance & Soak Verification (`S08`)
- **Large-Scale Benchmark & Soak (`NOT RUN`):** `VDBS` v2 segments, `HybridBlockCache`, and `GroupCommitter` are wired into `varta_core::Engine` (`S09`), and microbenchmarks (`p1_bench`, `p2_scale_bench`) exist, but the **1M-document end-to-end benchmark (`>=4×` cache RAM, bounded RSS)** and **60-minute mixed soak test** have not yet been executed (`S08`).
- **Synchronous Single-Writer APFS Throughput:** Unbatched single-record synchronous `fsync` throughput on macOS APFS (`aarch64-apple-darwin`) measured **~246 ops/s** (p99 ~125 ms) in `p1_bench`, below the PRD P1 target (500 ops/s, p99 <= 50 ms); concurrent `GroupCommitter` throughput at scale awaits `S08` validation.

## 3. SQL & VartaQL Scope Boundaries
- **SQL Dialect Scope:** `varta-sql` supports SQL S1 (`CREATE TABLE`, `CREATE INDEX`, `INSERT`, `UPDATE`, `DELETE`, `SELECT`, `BEGIN`, `COMMIT`, `ROLLBACK`, `$1` params) and scoped S2 `INNER JOIN` + `GROUP BY` + `COUNT`/`SUM`. `LEFT`/`OUTER JOIN`, `HAVING`, subqueries, CTEs, and window functions return explicit `ErrorCode::UnsupportedFeature`.
- **Phase 3/4 Extensions:** Historical snapshots (`as_of`), branching (`context`), graph traversal (`traverse`), vector similarity (`nearest`), and AI delegation remain gated for Phase 3/4 (`M14–M17`).

## 4. Verification, Tooling & Release Caveats (`S01`, `S10`, `S12`)
- **Platform Matrix:** Local verification ran on `aarch64-apple-darwin` (Rust `1.100.1`). Linux (`ubuntu-latest`) and Windows (`windows-latest`) CI execution is pending push of `.github/workflows/ci.yml` (`S01`).
- **Tools Not Installed Locally:** `cargo-deny`, `cargo-audit`, `cargo-fuzz`, and `node`/`npm` (TypeScript `tsc` build in `sdks/typescript`) are not installed locally (`NOT RUN`).
- **Release Governance (`S12`):** Release artifacts, checksums, SBOM, and independent human review have not yet been produced.

## 5. Pending Owner Decisions
- **License Selection (Resolved):** **Apache-2.0** for Core/SDKs + separate **Commercial License** for Enterprise/Cloud features (see `LICENSE` and `NOTICE`).
- **Pending:** Owner authorization to push Phase 2.5 updates to GitHub, execute `S08`/`S12`, and approve Phase 3 advancement after all `S01–S12` gates pass.
