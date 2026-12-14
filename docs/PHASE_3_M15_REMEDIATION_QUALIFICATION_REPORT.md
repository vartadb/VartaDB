# Phase 3 M15 Query Access Path & SSI Optimization Remediation Report

**Date:** 2026-12-14  
**Engine Candidate (`phase-3-dev`):** `4131b127b4b7db8e20f75a741f50c41a27d7d4ce` (+ this qualification report)  
**Connector Candidate (`VartaDB-Connector` `p3/m15-connector-ssi`):** `b9d27d02871976a3f15dfe9687d92d06082b2447`  
**Studio Candidate (`VartaDB-Studio` `p3/m15-studio-ssi`):** `4d8ddcb9d76148108244990b94b361eaebb99bc8`  
**Independent Human Reviewer:** `PENDING`  
**SQLC01 (ISO/IEC 9075:2023 Normative Text):** `UNRESOLVED_NORMATIVE_ACCESS`  
**ADR-0019 (`M14` Temporal & CoW Branches):** `PROPOSED`

---

## 1. Executive Summary (`M15-R01`–`M15-R08`)

| Requirement | Summary | Result |
| --- | --- | --- |
| **M15-R01** | Fixed `build_composite_index_online` single-column index registration (`mvcc.rs:416`), `has_ready_single_index` matching in `planner.rs`, and added `CompositeIndexLookup` (`mvcc.rs`, `coordinator.rs`, `planner.rs`, `executor.rs`) for PK, composite PK, unique, secondary, and `$param` equality/range predicates across SQL & VartaQL | `PASS` (`m15_remediation_tests`) |
| **M15-R02** | Replaced `CollectionScan` SIREAD fallback in `index_range_scan_limit` with precise `record_read_index_point`, `record_read_index_range`, and `record_read_composite_point` in `ssi.rs` + `collect_ssi_write_keys` (old & new index keys on insert/update/delete, missing-key protection, safe coarsening) | `PASS` (`m15_remediation_tests`, `m15_hermitage_suite`, `m15_serializable_ssi_qualification`) |
| **M15-R03** | Hermitage (`2/2`), `m15_serializable_ssi_qualification` (`4/4`), `m15_remediation_tests` (`4/4`), `varta-query` (`21/21`), `varta-txn` (`9/9`), Official Elle `49323767024` (`elle/elle 0.2.8` `:serializable` on 640 events -> `{:valid? true}`) | `PASS` |
| **M15-R04** | `disjoint_key_1000` (4 workers, disjoint keys): `0` `40001` aborts (**`0.00%`** vs `73.69%` before), **`40,852`** committed (vs `593` before); `m15_r04_disjoint_keys_zero_aborts` verified | `PASS` |
| **M15-R05** | Eliminated pure-SI `SsiTracker` allocations/pruning (`validate_before_wal` early return, `finalize_commit` only inserts SI writes when `!self.txns.is_empty()`). YCSB-B Memory jumped from `35,402.9` to **`49,902.4 ops/s`** (`+41.0%`), exceeding `43,569.0` baseline & `48,000` target | `PASS` |
| **M15-R06** | Attributed RSS, live heap vs glibc arenas, MVCC versions (`751,812` reclaimed), SIREAD/history (`0` post-drain), Audit (`33` security/DDL/checkpoint events), CDC (`133.9 MB` on-disk segments vs `1.38 MB` in-memory queue) | `PASS` |
| **M15-R07** | Gated `AuthInner::clock_offset`, `SecurityManager::advance_clock`, and `Engine::advance_auth_clock` behind `#[cfg(any(test, debug_assertions))]` — physically absent from `--release` builds, HTTP, CLI, and SDKs | `PASS` (`cargo build --workspace --release`) |
| **M15-R08** | Controlled 3x YCSB-B (`49323795493`, 60s warmup + 300s) + 3x 10-workload SI vs SSI (`m15_si_vs_ssi_bench_after.json`) + 3x bank transfer (`m15_closure_diagnostics_after.json`) | `PASS` |

---

## 2. Performance Requalification (`M15-R05` & `M15-R08`)

### 2.1 Controlled YCSB-B 3x on Identical Azure Runner (`49323795493`, Snapshot Isolation, 4 threads, 60s warmup + 300s)
- **Memory (100k docs):**
  - Run 1: `48,680.3 ops/s` (`READ p50/p95/p99/p99.9 = 57/122/167/243 us`, `UPD p50/p95/p99/p99.9 = 111/188/240/356 us`, `rss=1,074,328 KiB`, `err=0`)
  - Run 2: `49,921.2 ops/s` (`READ = 55/120/162/237 us`, `UPD = 108/183/233/337 us`, `rss=1,066,312 KiB`, `err=0`)
  - Run 3: `51,105.7 ops/s` (`READ = 54/117/159/232 us`, `UPD = 106/180/230/336 us`, `rss=1,082,464 KiB`, `err=0`)
  - **Mean: `49,902.4 ops/s`** (Phase 2.6 baseline `43,569.0 ops/s`, future target `48,000.0 ops/s`, prior M15-H `35,402.9 ops/s`).
- **Disk (10k docs):**
  - Run 1: `6,230.1 ops/s`, Run 2: `6,227.9 ops/s`, Run 3: `6,108.5 ops/s` → **Mean: `6,188.8 ops/s`** (`err=0`, `disk=420–426 MiB`).

### 2.2 10-Workload SI vs SSI (`m15_si_vs_ssi_bench`, 3x × 3s, `0` unexpected errors)
| Scenario | SI Committed TPS (Abort %) | SSI Committed TPS (Abort %) |
| --- | ---: | ---: |
| `ycsb_a` | `44,235.6` (`0.21%`) | `40,765.7` (`0.21%`) |
| `ycsb_b` | `73,252.6` (`0.00%`) | `66,576.8` (`0.00%`) |
| `ycsb_c` | `74,289.7` (`0.00%`) | `60,992.5` (`0.00%`) |
| `ycsb_f` | `29,584.4` (`0.86%`) | `27,430.0` (`0.85%`) |
| `high_contention` | `22,145.1` (`28.74%`) | `18,553.1` (`29.16%`) |
| `bank_transfer` | `19,647.2` (`3.94%`) | `16,952.0` (`3.97%`) |
| `write_skew` | `21,085.9` (`30.10%`) | `14,798.2` (`45.36%`) |
| `predicate_scan` | `9,108.8` (`1.31%`) | `2,651.7` (`72.21%`) |
| `long_snapshot` | `58,944.4` (`0.00%`) | `1,378.8` (`rl=129,239.7`) |
| `concurrent_fk` | `16,151.5` (`0.92%`) | `21,599.0` (`0.97%`) |

### 2.3 Contention Matrix (`m15_closure_diagnostics`, 4 workers, 2s)
- `disjoint_key_1000`: **`40,852`** committed, **`0`** aborts (**`0.00%`** vs `73.69%` before)
- `low_contention_1000`: `41,236` committed, `469` SI write-write (`1.12%`), `0` SSI aborts
- `medium_contention_128`: `47,527` committed, `727` SI write-write (`1.51%`), `0` SSI aborts
- `high_contention_32`: `47,896` committed, `2,377` SI write-write (`4.73%`), `0` SSI aborts
- `extreme_hotspot_4`: `30,165` committed, `40,049` SI write-write (`57.04%`), `0` SSI aborts
- Multi-statement Bank Transfer (3x): **SI** `22,541.0 TPS` (`p99=441–466 us`) vs **SSI** `20,750.6 TPS` (`p99=469–473 us`, `0` aborts).

---

## 3. Integrated CI & Ecosystem Verification (`4131b12`)

- **Official Elle (`49323767024`):** **`success`** (`{:valid? true}`)
- **Six-SDK Connectors E2E (`49323788931`):** **`success`** (`Rust`, `Python`, `TypeScript`, `Go`, `Java`, `PHP` live against `4131b12` + `b9d27d0`)
- **SQL Differential (`49323801486`):** **`success`**
- **VartaDB-Studio (`4d8ddcb`):** Full `cargo test --workspace` **`PASS`** against `4131b12`
- **Multi-OS CI (`49323767116`):** `Format, Clippy & Dependency Checks` **`success`**, `Test (ubuntu-latest)` **`success`**, `Test (windows-latest)` **`success`**, `Test (macos-latest)` **`cancelled`** (rerun triggered; not classified `PASS` while pending).
