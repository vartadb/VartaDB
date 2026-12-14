# Phase 3 M15 Final Remediation & Qualification Closure Report

**Gate:** `PHASE_3_M15_FINAL_CLOSURE_GATE`  
**Date:** 2026-12-14  
**Engine Branch (`phase-3-dev`):** `53016a1a821364478b3a45855690f519106e0df1` (M15-H soak baseline `4528607f1d00e51aa1b5337aebc1db0f982aae60` + deterministic `od120` auth clock + Track 1–3 diagnostics + Official Elle CI)  
**Connector Branch (`VartaDB-Connector` `p3/m15-connector-ssi`):** `b9d27d02871976a3f15dfe9687d92d06082b2447`  
**Studio Branch (`VartaDB-Studio` `p3/m15-studio-ssi`):** `4d8ddcb9d76148108244990b94b361eaebb99bc8`  
**Parallel Prep Branch (`VartaDB-p3-parallel` `p3/parallel-prep`):** `9902230`  
**Independent Human Reviewer:** `PENDING`  
**SQLC01 (ISO/IEC 9075:2023 Normative Text):** `UNRESOLVED_NORMATIVE_ACCESS`  
**ADR-0019 (`M14` Temporal & CoW Branches):** `PROPOSED` (architecture prep only; pending owner approval)

---

## Gate Recommendation: `CONDITIONAL_GO`

- **All M15 SSI technical & qualification tracks are verified `PASS`**:
  - **Track 1 (SSI Abort Investigation):** Root cause proved (`disjoint_key_1000` `73.69%` false-positive aborts due to SQL `CollectionScan` predicate locks on `WHERE id = $k`).
  - **Track 2 (Controlled SI vs SSI 3x Benchmarks):** Executed 60 controlled `m15_si_vs_ssi_bench` runs + 3x multi-statement SI vs SSI runs + YCSB-B 3x Memory/Disk on `4528607`.
  - **Track 3 (Memory & Audit/CDC Reconciliation):** Attributed RSS plateau (`1.39 GiB` 60m soak vs `11.2 MiB` post-GC short run; `ssi_history_entries=0`, `ssi_siread_bytes=0` post-drain) and reconciled `audit_stats.durable_written_seq=33` vs `cdc_latest_seq=375,938` (`32 + 375,906`).
  - **Track 4 (Multi-OS CI Closure):** Replaced `od120` `token_ttl=500ms` race with deterministic `Engine::advance_auth_clock`; `49316841839` passed `Format/Clippy`, `Test (ubuntu-latest)`, and `Test (windows-latest)`. `Test (macos-latest)` is currently `queued` (not classified as `PASS`).
  - **Track 5 (Official Elle):** Executed `elle/elle 0.2.8` (`elle.list-append/check {:consistency-models [:serializable]}`) in CI `49316841630` on `640` EDN events -> `{:valid? true}` (`success`).
  - **Track 6 (Six-SDK Connector SSI):** `49315617353` (`success`) across Rust, Python, TypeScript, Go, Java, and PHP live against `9a2e54e` + `b9d27d0`.
  - **Track 7 (Studio SSI):** Full `VartaDB-Studio` workspace tests (`st01..st11`, `ux10`, `ux12`, `ux13`, `studio-model`, `studio-adapter`) `PASS` against `0ba6e03`; secured HTTP `SsiStats` endpoint proposed below.
  - **Track 8 (Governance):** Preserved 8-target fuzzing (`49289228550`), SQL Diff (`49289236040`), 60m soak (`49289221673`), updated `STATUS.md` & `IMPLEMENTATION_PLAN.md`, and passed `validate_governance.py --ci`.

**Blocker to full `GO`:** Wait for `Test (macos-latest)` in CI run `49316841839` to complete `success` (currently `queued`). No `main` merge, release tag, package publication, or `M14`/`TD02`/`FMC01` implementation is authorized without explicit owner approval.

---

## Deliverable 1 — SSI Abort-Rate Root-Cause Report (`m15_closure_diagnostics.rs`)

For the 60-minute soak (`49289221673`): `committed_txns = 375,906`, `aborts_40001 = 958,807`, total attempted transactions = `1,334,713` (`71.8%` abort rate), `retries_succeeded = 138,868`, `ssi_stats.serialization_aborts = 864,276`, `si_write_write_conflicts = 94,531`.

Controlled 4-writer contention sweep (`m15_closure_diagnostics.rs`, 2s/profile):

| Profile | Attempts | Committed | Total `40001` Aborts (Rate) | SI Write-Write | SSI Serialization Aborts | Retries OK | Max Retries Exhausted | Resource Limit | Coarsened |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `disjoint_key_1000` | 2,254 | 593 | 1,661 (`73.69%`) | 0 | 1,661 | 132 | 267 | 0 | 0 |
| `low_contention_1000` | 2,179 | 572 | 1,607 (`73.75%`) | 50 | 1,557 | 125 | 266 | 0 | 0 |
| `medium_contention_128` | 10,603 | 3,509 | 7,094 (`66.91%`) | 556 | 6,538 | 1,562 | 759 | 0 | 0 |
| `high_contention_32` | 26,242 | 8,343 | 17,899 (`68.21%`) | 1,919 | 15,980 | 3,699 | 1,981 | 0 | 0 |
| `extreme_hotspot_4` | 64,968 | 20,622 | 44,346 (`68.26%`) | 35,234 | 9,112 | 6,947 | 5,768 | 0 | 0 |

**Root Cause:** Even when all 4 workers operate on strictly disjoint key ranges (`disjoint_key_1000`, `0` SI write-write conflicts), SQL `WHERE id = $k` currently executes a `CollectionScan` (`record_read_collection`) instead of `IndexPointGet`. Every concurrent writer registers a collection-level SIREAD lock on the same table and writes to the same table, causing conservative `rw`-antidependency cycles (`73.69%` false-positive predicate conflicts). Under `extreme_hotspot_4`, true SI write-write conflicts dominate (`35,234` vs `9,112` SSI aborts). Post-drain `history_entries = 0` and `siread_entries = 0` across all profiles.

---

## Deliverable 2 — Controlled SI vs SSI Benchmark Comparison

1. **Multi-Statement Bank Transfer (3 repetitions × 2s, 1,000 keys, 4 workers, `m15_closure_diagnostics.rs`):**
   - **Snapshot Isolation (3 reps):** `committed_tps = 1,005.6 / 1,042.1 / 1,057.6` (mean `1,035.1 TPS`), `0` aborts, `p50 = 3.65–3.84 ms`, `p99 = 5.19–5.88 ms`, `p99.9 = 5.61–7.99 ms`, `reclaimed_versions = 4,030–4,238`.
   - **Serializable (3 reps):** `attempted_tps = 1,078.8 / 1,041.5 / 1,103.9` (mean `1,074.7`), `committed_tps = 284.6 / 270.6 / 291.6` (mean `282.3 TPS`), `aborts_40001 = 1,591 / 1,544 / 1,627`, `p50 = 3.30–3.44 ms`, `p99 = 4.27–6.68 ms`, `p99.9 = 4.63–9.93 ms`, retry distribution `[420..441, 40..45, 28..37, 32..35, 16..35]`.
2. **YCSB-B 3x on `4528607` (`49289221673`, Snapshot Isolation, 4 threads, 300s steady-state):**
   - Memory (100k docs): `36,518.5 / 34,332.7 / 35,357.6` (mean **`35,402.9 ops/s`**, `0` errors; vs Phase 2.6 baseline `43,569.0 ops/s` and `48,000 ops/s` optimization target).
   - Disk (10k docs): `7,390.6 / 7,375.0 / 7,363.6` (mean **`7,376.4 ops/s`**, `0` errors).
3. **10-Workload SI vs SSI (`m15_si_vs_ssi_bench.rs`, 60 runs):** `ycsb_b` (`SI=13,347.1` vs `SSI=13,428.4`), `ycsb_c` (`SI=13,826.8` vs `SSI=14,623.1`), `write_skew` (`SI=3,163.3` vs `SSI=1,166.7`), `0` unexpected errors.

---

## Deliverable 3 — Memory Attribution Report

- **Controlled attribution (`m15_closure_diagnostics.rs`, Disk+Encryption+Audit+CDC, 500 txns):** `rss_start=99,360 KiB`, `rss_post_load=99,536 KiB`, `rss_post_500_txns=11,216 KiB` (macOS resident compressed/reclaimed), `rss_post_gc=11,216 KiB`, `reclaimed_versions=500`, `ssi_siread_bytes=0`, `ssi_history_entries=0`.
- **60-minute soak (`49289221673`, `3,601.32s`):** RSS started at `25,136 KiB` and **plateaued** at `1.32–1.39 GiB` (`1,391,376 KiB` at `t=3601s`, peak `1,397,348 KiB`), driven by `DiskStorage` WAL/memtable buffers + `127.7 MiB` CDC durable segments (`133,904,765` bytes) + glibc arena retention over `1.33M` txn attempts (`751,812` versions reclaimed). Post-drain `ssi_stats`: `active_serializable=0`, `history_entries=0`, `siread_entries=0`, `siread_bytes=0`.

---

## Deliverable 4 — Audit & CDC Event Reconciliation

Verified deterministically in both `m15_ssi_soak_3600s` (`49289221673`) and `m15_closure_diagnostics`:
- **Audit Log (`AuditSyncPolicy::SyncWritesAndSecurity`):** Records security, authentication, DDL, and checkpoint events (`33` events in both runs) — **not** per-DML row mutations. Hash-chain and durable segment continuity (`evicted_in_memory_entries=0`, `durable_written_seq == last_seq == 33`) verified across encrypted reopen.
- **CDC Log:** Records committed DML mutations:
  - In `m15_closure_diagnostics`: `32` initial `INSERT`s + `500` committed `UPDATE` txns = **`532`** (`cdc_latest_seq = 532`).
  - In `m15_ssi_soak_3600s`: `32` initial `INSERT`s + `375,906` committed `UPDATE` txns = **`375,938`** (`cdc_latest_seq = 375,938`), with persistent consumer offsets (`c1=213853`, `c2=211645`) and zero uncommitted leaks.

---

## Deliverable 5 — Official Elle Qualification Evidence

- **Workflow Run:** `49316841630` (https://github.com/vartadb/VartaDB/actions/runs/49316841630) on `53016a1a821364478b3a45855690f519106e0df1`
- **Tooling:** `Temurin Java 21`, `Clojure CLI 1.11.1.1435`, Official `elle/elle 0.2.8` (`jepsen-io/elle`)
- **Workload:** `m15_elle_history_export` (`4` concurrent workers, `320` `Serializable` `list-append` + `read` transactions = `640` EDN `:invoke`/`:ok`/`:fail` events)
- **Checker:** `(elle.list-append/check {:consistency-models [:serializable]} history)`
- **Result:** **`{:valid? true}`** (`success`)

---

## Deliverable 6 — Multi-OS CI Status (`49316841839` on `53016a1`)

- `Format, Clippy & Dependency Checks`: **`success`**
- `Test (ubuntu-latest)`: **`success`**
- `Test (windows-latest)`: **`success`** (deterministic `Engine::advance_auth_clock` eliminated the `od120` `token_ttl=500ms` Windows race)
- `Test (macos-latest)`: **`queued`** (awaiting runner completion; not claimed `PASS`)

---

## Deliverable 7 — Six-SDK SSI Compatibility Matrix (`49315617353`)

Verified live against `9a2e54e` + `VartaDB-Connector` `p3/m15-connector-ssi` (`b9d27d0`) in https://github.com/vartadb/VartaDB/actions/runs/49315617353 (**`success`**):

| SDK | Isolation Selection | `SQLSTATE 40001` Propagation | Rollback & Bounded Retry | `/v1/capabilities` | CI E2E |
| --- | --- | --- | --- | --- | --- |
| **Rust** | `IsolationLevel::Serializable` | `ErrorCode::Conflict` + `40001` | Yes | Yes | `PASS` |
| **Python** | `begin_transaction(isolation_level=...)` | `VartaError.sqlstate == "40001"` | `run_serializable` | `supports_serializable_isolation` | `PASS` |
| **TypeScript** | `beginTransaction(isolationLevel)` | `VartaError.sqlstate === "40001"` | `runSerializable` | `supportsSerializableIsolation` | `PASS` |
| **Go** | `BeginTransactionWithIsolation` | `VartaError.SQLState == "40001"` | `RunSerializable` | `SupportsSerializableIsolation` | `PASS` |
| **Java** | `beginTransaction(isolationLevel)` | `VartaException.getSqlstate()` | `isSerializationFailure` | `supportsSerializableIsolation` | `PASS` |
| **PHP** | `beginTransaction($isolationLevel)` | `VartaException::$sqlstate` | `isSerializationFailure` | `supportsSerializableIsolation` | `PASS` |

---

## Deliverable 8 — Studio Live-Server SSI Qualification & Endpoint Proposal

- **Branch:** `VartaDB-Studio` `p3/m15-studio-ssi` (`4d8ddcb9d76148108244990b94b361eaebb99bc8`)
- **Verification:** Full `cargo test --workspace` (`studio-model`, `studio-adapter`, `studio-server` `st01..st11`, `ux10`, `ux12`, `ux13`) **`PASS`** against `0ba6e03`.
- **Proposed Secured SSI Endpoint:** Expose `SsiStats` (`active_serializable`, `siread_entries`, `siread_bytes`, `history_entries`, `coarsened_count`, `serialization_aborts`) on authenticated admin-only `GET /v1/metrics` (or `GET /v1/ssi/stats`) gated by `Role::Admin` + tenant isolation.

---

## Deliverable 9–11 — Final Revisions, Qualification State & Next Milestone Package

- **Revisions:** `VartaDB` `phase-3-dev` (`53016a1` + closure docs), `VartaDB-Connector` `p3/m15-connector-ssi` (`b9d27d0`), `VartaDB-Studio` `p3/m15-studio-ssi` (`4d8ddcb`), `VartaDB-p3-parallel` `p3/parallel-prep` (`9902230`).
- **Preserved Evidence:** 8-target fuzz `49289228550` (`success`, `348,994,025` units, `0` crashes), SQL Diff `49289236040` (`success`), 60m SSI Soak `49289221673` (`success`), Official Elle `49316841630` (`success`), 6-SDK E2E `49315617353` (`success`).
- **Proposed Next Milestone Authorization Package:**
  1. Confirm `Test (macos-latest)` in `49316841839` passes.
  2. Authorize **Track F Optimization (`IndexPointGet` SSI tracking)** to eliminate SQL false-positive `40001` aborts and recover the `48,000 ops/s` YCSB-B target.
  3. Authorize **`M14` (`ADR-0019` Temporal Snapshots & CoW Branches)** or **`TD02`** under a new owner decision.
