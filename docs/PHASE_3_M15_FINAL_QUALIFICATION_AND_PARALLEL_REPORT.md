# Phase 3 M15-H Final Qualification & Parallel Execution Report

**Gate:** `PHASE_3_M15_FINAL_QUALIFICATION_GATE`  
**Date:** 2026-12-14  
**Frozen M15-H Engine Candidate (`phase-3-dev`):** `4528607f1d00e51aa1b5337aebc1db0f982aae60`  
**Parallel Worktree (`p3/parallel-prep`):** `9902230` (branched from `4528607f1d00e51aa1b5337aebc1db0f982aae60`)  
**Connector Branch (`VartaDB-Connector` `p3/m15-connector-ssi`):** `ab5b86e085e9c20631c5e7300a0116a058f1a425`  
**Studio Branch (`VartaDB-Studio` `p3/m15-studio-ssi`):** `4d8ddcb9d76148108244990b94b361eaebb99bc8`  
**Independent Human Reviewer:** `PENDING`  
**SQLC01 (ISO/IEC 9075:2023 Normative Text):** `UNRESOLVED_NORMATIVE_ACCESS`  

---

## 1. Executive Gate Recommendation

**Recommendation:** **`CONDITIONAL_GO` (M15 SSI Core Logic Qualified; `NO_GO` for `main` merge or Phase 3 advancement to `M14`/`TD02`/`FMC01` until CI & review blockers close).**

### Why SSI Core Qualification Succeeds
- **60-Minute Full-Engine SSI Soak & Recovery (`49289221673`):** `PASS` (`3,601.32s`, `375,906` committed txns, `958,807` `SQLSTATE 40001` aborts, `138,868` successful retries, `751,812` reclaimed MVCC versions, `1,465 ms` recovery, `0` unexpected errors, bounded RSS plateau at `1.39 GiB`, durable audit & CDC continuity verified).
- **8-Target Coverage-Guided Fuzzing (`49289228550`):** `PASS` across all 8 targets (`900s` main + `6s` smoke each, `348,994,025` main units executed, `0` crashes).
- **Hermitage Concurrency Suite (`m15_hermitage_suite.rs`):** `2/2 PASS` covering all 10 phenomena (`G0`, `G1a`, `G1b`, `G1c`, `OTV`, `PMP`, `P4`, `G-single`, `G2-item`, `G2`) plus fail-closed `max_history_txns` bound (`ErrorCode::ResourceLimit`).
- **SQL Differential (`49289236040`) & Connectors E2E (`49289242622`):** Both `PASS`.

### Why Final Gate Remains `CONDITIONAL_GO` / Blocked for `main` Merge
1. **Multi-OS CI (`49289221930`):** `Format, Clippy & Dependency Checks` (`PASS`) and `Test (ubuntu-latest)` (`PASS`), **but** `Test (windows-latest)` `FAILURE` in `od120_session_expiry_reauth_checkpoint_and_encrypted_reopen_recovery` (`crates/varta-core/tests/od120_audit_cdc_qualification.rs:479`: `token_ttl=500ms` expired mid-loop under Windows `fsync` latency) and `Test (macos-latest)` `CANCELLED`.
2. **Official Elle:** `NOT RUN` (`clojure` / `lein` absent in local environment).
3. **YCSB-B Memory Throughput Regression vs Phase 2.6 Baseline:** Measured mean `35,402.9 ops/s` on `4528607` vs Phase 2.6 baseline `43,569.0 ops/s` and future optimization target `48,000 ops/s` (addressed in `Track F` proposal).
4. **Independent Human Reviewer:** `PENDING`.

---

## 2. M15-H Final Qualification Evidence (`4528607f1d00e51aa1b5337aebc1db0f982aae60`)

### 2.1 ADR-0018 Audit & Remediations Applied Before Soak Freeze
1. **Fail-Closed `max_history_txns` (`crates/varta-txn/src/ssi.rs`, `coordinator.rs`):** `begin()` returns `ErrorCode::ResourceLimit` instead of silently evicting active dependency history.
2. **Failed `commit()` State Cleanup (`crates/varta-txn/src/coordinator.rs`):** `commit_locked` releases `SsiTxnState` on commit failure so aborted transactions never leak SIREAD locks or history entries.

### 2.2 Local & VARF Verification on `4528607`
| Check | Result | Notes |
| --- | --- | --- |
| `cargo fmt --all -- --check` | `PASS` | Clean |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings` | `PASS` | Zero warnings |
| `cargo test --workspace --all-features` | `PASS` | All workspace tests |
| `cargo test --workspace --no-default-features` | `PASS` | All workspace tests |
| `m15_hermitage_suite` (`G0..G2` + fail-closed) | `PASS` (`2/2`) | `crates/varta-core/tests/m15_hermitage_suite.rs` |
| `VARF` (`self-test`, `smoke`, `correctness`, `verify-manifest`) | `PASS` | Clean manifest |
| `python3 scripts/validate_governance.py --ci` | `PASS` | Governance clean |
| Official Elle (`clojure` / `lein`) | `NOT RUN` | Toolchain absent locally |

### 2.3 Controlled SI vs SSI Benchmark (`m15_si_vs_ssi_bench.rs`, 3x × 3s per mode, `0` unexpected errors)
| Workload | SI TPS (Abort %, p99) | SSI TPS (Abort %, p99 / Notes) |
| --- | --- | --- |
| `ycsb_a` | `11,518.4` (`0.23%`, `688.0 us`) | `8,413.8` (`26.16%`, `674.7 us`) |
| `ycsb_b` | `13,347.1` (`0.00%`, `620.3 us`) | `13,428.4` (`0.49%`, `627.7 us`) |
| `ycsb_c` | `13,826.8` (`0.00%`, `612.3 us`) | `14,623.1` (`0.00%`, `577.3 us`) |
| `ycsb_f` | `6,090.7` (`1.02%`) | `2,095.6` (`66.63%`) |
| `high_contention` | `4,322.9` (`34.65%`) | `1,615.3` (`68.34%`) |
| `bank_transfer` | `2,930.9` (`4.30%`) | `969.6` (`72.03%`) |
| `write_skew` | `3,163.3` (`37.40%`) | `1,166.7` (`72.09%`) |
| `predicate_scan` | `5,985.2` (`1.13%`) | `1,730.8` (`72.12%`) |
| `long_snapshot` | `12,365.3` (`rl=0`) | `1,380.1` (`rl=138,356.3`, `peak_rss_kib=36,784`) |
| `concurrent_fk` | `6,907.3` (`1.14%`) | `2,184.6` (`69.88%`) |

### 2.4 Remote GitHub Actions Qualification (`4528607`)
- **Performance & Soak (`49289221673`):** https://github.com/vartadb/VartaDB/actions/runs/49289221673 — **ALL 4 JOBS `success`**:
  - `M15-H 60-Min SSI Full-Engine Soak & Recovery`: `3,601.32s`, `375,906` committed, `958,807` `40001` aborts, `138,868` retries, `751,812` reclaimed versions, `recovery_ms=1465`, `unexpected_errors=0`, RSS `25,136 KiB` -> plateau `1,391,376 KiB` (peak `1,397,348 KiB`), `audit_stats` (`last_seq=33`, `durable_written_seq=33`, `durable_bytes_on_disk=20639`, `evicted_in_memory_entries=0`, `retained_segments=1`), `cdc_stats` (`latest_seq=375938`, `earliest_seq=211613`, `c1_offset=213853`, `c2_offset=211645`, `queue_events=4096`, `queue_bytes=1441792`, `durable_bytes=133904765`), post-drain `ssi_stats` (`active_serializable=0`, `coarsened_count=0`, `history_entries=0`, `siread_entries=0`, `siread_bytes=0`, `serialization_aborts=864276`).
  - `Controlled YCSB-B 3x Memory` (100k docs, 4 threads, 300s): Run 1 `36,518.5`, Run 2 `34,332.7`, Run 3 `35,357.6` (mean **`35,402.9 ops/s`**, `0` errors).
  - `Controlled YCSB-B 3x Disk` (10k docs, 4 threads, 300s): Run 1 `7,390.6`, Run 2 `7,375.0`, Run 3 `7,363.6` (mean **`7,376.4 ops/s`**, `0` errors).
  - `Full 1M-Doc & 60-Min Soak (S08 / OD-75)`: `success`.
- **8-Target Fuzzing (`49289228550`):** https://github.com/vartadb/VartaDB/actions/runs/49289228550 — **ALL 8 TARGETS `success`** (`rustc 1.102.0-nightly (a27f10be2 2026-12-13)`, `cargo-fuzz 0.13.2`, `0` crashes, `348,994,025` main units + smoke):
  - `audit_segment_decode`: `39,988,106` (`44,381/s`, cov `2341`, RSS `460 MB`)
  - `cdc_offsets_decode`: `22,571,002` (`25,051/s`, cov `1025`, RSS `747 MB`)
  - `cdc_segment_decode`: `24,701,263` (`27,415/s`, cov `1530`, RSS `521 MB`)
  - `expr_eval`: `21,634,543` (`24,011/s`, cov `2242`, RSS `937 MB`)
  - `protocol_decode`: `33,268,451` (`36,923/s`, cov `2500`, RSS `726 MB`)
  - `sql_parser`: `62,229,381` (`69,067/s`, cov `581`, RSS `530 MB`)
  - `vql_parser`: `15,351,801` (`17,038/s`, cov `1825`, RSS `909 MB`)
  - `wal_storage_decode`: `129,249,478` (`143,451/s`, cov `65`, RSS `420 MB`)
- **SQL Differential (`49289236040`):** https://github.com/vartadb/VartaDB/actions/runs/49289236040 — `success`.
- **Connectors E2E (`49289242622`):** https://github.com/vartadb/VartaDB/actions/runs/49289242622 — `success`.
- **Multi-OS CI (`49289221930`):** https://github.com/vartadb/VartaDB/actions/runs/49289221930 — `failure`: `Format, Clippy & Dependency Checks` (`success`), `Test (ubuntu-latest)` (`success`), `Test (windows-latest)` (`failure` at `od120_audit_cdc_qualification.rs:479`, `token_ttl=500ms`), `Test (macos-latest)` (`cancelled`).

---

## 3. Parallel Execution Evidence (Tracks A–H)

| Track | Scope & Artifact | Branch / Commit | Verification Status |
| --- | --- | --- | --- |
| **A** | Hermitage, deterministic graph tests, CI, fuzz, SQL-diff; Official Elle | `phase-3-dev` (`4528607`) | Hermitage/Fuzz/SQL-diff `PASS`; Windows CI `FAILURE` (`od120` `token_ttl=500ms`); macOS CI `CANCELLED`; Official Elle `NOT RUN` |
| **B** | `Serializable` isolation, `SQLSTATE 40001`, bounded retry, rollback, `/v1/capabilities` across Python, TS, Go, Java, PHP | `VartaDB-Connector` `p3/m15-connector-ssi` (`ab5b86e`) | Python `unittest` `4/4 PASS`; `go`/`php`/`mvn`/`tsc` `NOT RUN` locally |
| **C** | `serializable_isolation` capability, `begin_transaction_with_isolation`, HTTP `SsiStats` gap documented | `VartaDB-Studio` `p3/m15-studio-ssi` (`4d8ddcb`) | `cargo test -p studio-model -p studio-adapter` `7/7 PASS` |
| **D** | `SQLC08` Prep (`docs/p3/SQLC08_PREPARATION.md`) | `p3/parallel-prep` (`9902230`) | `validate_governance.py --ci` `PASS`; `SQLC01` remains `UNRESOLVED_NORMATIVE_ACCESS` |
| **E** | `M14` `ADR-0019` (`docs/adr/0019-temporal-snapshots-and-cow-branches.md`) | `p3/parallel-prep` (`9902230`) | `PROPOSED` (no M14 implementation started) |
| **F** | Perf Optimization Proposal (`docs/p3/PHASE_3_PERFORMANCE_OPTIMIZATION_PROPOSAL.md`) | `p3/parallel-prep` (`9902230`) | Addresses `IndexPointGet` `40001` reduction & `48,000 ops/s` target |
| **G** | Transaction Isolation Guide (`docs/p3/TRANSACTION_ISOLATION_GUIDE.md`) | `p3/parallel-prep` (`9902230`) | Distinguishes implemented vs planned vs unsupported |
| **H** | Non-Production Reference Apps (`docs/p3/REFERENCE_APPLICATIONS.md`) | `p3/parallel-prep` (`9902230`) | Synthetic workloads documented |
