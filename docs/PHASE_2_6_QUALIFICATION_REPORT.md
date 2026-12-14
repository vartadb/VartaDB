# VartaDB Phase 2.6 — Final T11 Evidence Closure Gate Report

**Mode:** `OWNER_APPROVED_DEVELOPER_ALPHA_RELEASE` (`OD-125`–`OD-130`)  
**T11 Decision:** **`CONDITIONAL_DEVELOPER_ALPHA_APPROVED`** (`v0.2.0-alpha.1` authorized under `OD-126` limited governance exception; `Independent Human Reviewer` remains `PENDING` and mandatory before enterprise production / stable release. No Phase 3 execution is authorized.)

---

## 0. Owner Acceptance & Developer Alpha Governance Exception (`OD-125`–`OD-127`)

- **Owner Acceptance Testing (`OD-125`):** Completed and passed by Project Owner **Daniel Hendrawan** on **2026-12-14** against frozen candidate `a0203a9de7448ad49a09e1ef7dccab72fffd83ed` (code `285088cd33ad9545219a23c637724caa86b252cd`) in the local macOS development environment + GitHub Actions Linux/macOS/Windows validation runners (covering VartaQL v0.4, SQL S1/S2, Unified CLI, durable encrypted Audit/CDC, 60-minute soak recovery, and 6-SDK E2E). *Explicitly NOT represented as Independent Human Reviewer approval.*
- **Explicit Developer Alpha Governance Exception (`OD-126`):** Project Owner authorizes release of **`VartaDB v0.2.0-alpha.1`** as a **developer alpha** under a limited governance exception. `Independent Human Reviewer` (`OD-03` / `OD-123`) remains **`PENDING`** (deferred, neither `PASS` nor permanently waived) and remains mandatory prior to enterprise production qualification or any stable release.
- **Approved Release Scope (`OD-127`):** Authorized exclusively for developer evaluation, non-production environments, PoC applications, technical demonstrations, compatibility testing, and controlled pilot projects using non-critical data. **No claim** of enterprise production readiness, full ISO/IEC 9075:2023 Core SQL conformity, or mission-critical financial suitability.

---

## 1. Frozen Final Candidate Revisions

| Repository | Branch | Local `HEAD` == Remote `origin/phase-2.6-validation` | Working Tree | Lockfile |
| --- | --- | --- | --- | --- |
| `VartaDB` (Code Candidate) | `phase-2.6-validation` | `285088cd33ad9545219a23c637724caa86b252cd` | Clean (prior to docs commit) | `Cargo.lock` committed |
| `VartaDB-Connector` | `phase-2.6-validation` | `d6948db58cf7d1607230ebad9708588d50bed5f7` | Clean | Committed |
| `VartaDB-Studio` | `phase-2.6-validation` | `992fc7afc1f47d1b71c2dafa55a8049c128e1372` | Clean | Committed |

---

## 2. Requirement Traceability Summary

- **Phase 2.5 (`S01–S12`):** Re-verified across `s03_sql_conformance` (`7/7`), `s05_enterprise_security_e2e` (`1/1`), `s09_durability_fault_injection` (`3/3`), `s10_sdk_cli_interop` (`2/2`), `t05_t06_concurrency_recovery` (`6/6`), `varta-security` (`7/7`), and 60-minute `OD-122` soak.
- **VartaQL v0.4 (`VQL01–VQL15`):** Verified via `vql11_protected_policy` (`3/3`), `s03_sql_conformance`, `s10_sdk_cli_interop`, and `VartaDB CI` (`49226849989`).
- **SQL Alignment (`SQLC01–SQLC07`):** `SQLC02–SQLC07` verified via `s03_sql_conformance` and `Qualify SQL Differential & SQLLogicTest` (`49226859042`). **`SQLC01` remains `UNRESOLVED_NORMATIVE_ACCESS`** (ISO/IEC 9075:2023 normative text not purchased; no full ISO Core SQL:2023 claim made).
- **Unified CLI (`CLI01–CLI10`):** Verified cross-platform in `VartaDB CI` (`49226849989`, including Windows ConPTY/terminal and POSIX PTY suites).
- **T11 Blockers (`OD-117`–`OD-123`):** Remediated and verified (`ADR-0016`, `ADR-0017`, `od120_audit_cdc_qualification` `5/5`, 60-minute `OD-122` soak + encrypted recovery).

---

## 3. Final `OD-122` 60-Minute Soak & Recovery Evidence

### 3.1 Deterministic Session-Expiry & Encrypted Reopen Regression
- `od120_session_expiry_reauth_checkpoint_and_encrypted_reopen_recovery` ([od120_audit_cdc_qualification.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-core/tests/od120_audit_cdc_qualification.rs)): `PASS`.
  - Verifies deterministic `token_ttl` expiry (`ErrorCode::Unauthenticated` on stale `sess.checkpoint()`), fresh re-authentication (`fresh.checkpoint()`), encrypted reopen with `DiskConfig` + `AuditConfig` + `CdcConfig` keys, logical row count (`10`), `verify_durable_audit_chain()`, and CDC consumer offset/replay recovery (`exp_consumer == 5`).

### 3.2 Full 60-Minute Full-Engine Soak (`285088cd33ad9545219a23c637724caa86b252cd`)
Executed `VARTA_OD122_SOAK_SECS=3600 CARGO_INCREMENTAL=0 cargo run --release -p varta-core --example od122_full_engine_soak` with corrected post-soak re-authentication and `encryption_key` reopen config:
- **Duration:** `3602.71s` (`60m 02.71s`) | **Status:** `PASS` | **Workload Errors:** `0`
- **Throughput & MVCC GC:** `609,848` committed updates (`169.3 ops/s` alongside fsynced audit/CDC + concurrent snapshot reader), `609,848` reclaimed versions (`reclamation_ratio: 1.0`, `0` version backlog), `22,078` snapshot reader txns.
- **Process RSS Time-Series:** `23,952 KiB` (`t=0s`) → `140,528 KiB` (`t=600s`) → `191,520 KiB` (`t=1200s`) → `238,064 KiB` (`t=1800s`) → `234,752 KiB` (`t=2400s`) → `282,432 KiB` (`t=3000s`) → `257,040 KiB` (`t=3600s`) → `296,720 KiB` (`t=3603s`, peak `403,712 KiB` / `394.3 MiB` at `t=3121s`).
- **Audit Retention & Recovery:** `durable_written_seq: 609,881`, `earliest_durable_seq: 403,761`, `earliest_retained_seq: 605,786`, `evicted_in_memory_entries: 605,785`, `queue_entries: 4,096` (bounded), `queue_bytes: 1,269,760` (`1.21 MiB`), `retained_segments: 32`, `durable_bytes_on_disk: 130,674,553` (`124.62 MiB`). `verify_durable_audit_chain()` passed after encrypted reopen.
- **CDC Retention & Consumer Offsets:** `cdc_queue_events: 4,096` (bounded), `cdc_queue_bytes: 1,449,984` (`1.38 MiB`), `cdc_durable_bytes: 132,417,322` (`126.28 MiB`), `cdc_c1_offset: 609,833` (lag `15` events), `cdc_c2_offset: 294,400` (lag `315,448` events, exercised reconnect/gap).
- **Post-Soak Encrypted Reopen Recovery:** `recovery_ms: 3,140 ms`, logical `SELECT COUNT(*)` verified (`32` rows), durable audit chain verified, and CDC consumer offsets recovered.

---

## 4. Complete Performance Evidence (`49202161917`) & Trade-Off Decision

Executed on `de0c7c5ba3c3e2daed95f210f68d04f314340538` (equivalent engine/benchmark code to `285088c`; 4 threads, 60s warmup + 300s steady-state, 3 repetitions per profile). *Note:* `ycsb_bench` reports end-of-run process `RSS(KiB)` from `/proc/self/status` (`VmRSS`) and does not emit separate `audit_stats`/`cdc_stats` JSON counters.

### 4.1 Memory Profile (100,000 records, `Disk(KiB)=0`, `Errors=0`)

| Run | Throughput (ops/s) | RSS (KiB) | CPU | READ p50 / p95 / p99 / p99.9 (µs) | UPDATE p50 / p95 / p99 / p99.9 (µs) | Conflict Retries |
| --- | --- | --- | --- | --- | --- | --- |
| Run 1 | `43,266.4` | `1,021,436` | `00:15:00 (247%)` | `64 / 139 / 191 / 285` | `126 / 216 / 278 / 417` | `506` |
| Run 2 | `43,916.7` | `1,037,872` | `00:15:03 (247%)` | `63 / 136 / 186 / 274` | `124 / 211 / 270 / 393` | `470` |
| Run 3 | `43,523.9` | `1,054,340` | `00:15:06 (248%)` | `64 / 137 / 187 / 276` | `125 / 212 / 270 / 388` | `519` |

### 4.2 Disk Profile (10,000 records, `XChaCha20-Poly1305 + GroupCommit fsync`, `Errors=0`)

| Run | Throughput (ops/s) | RSS (KiB) | Disk (KiB) | CPU | READ p50 / p95 / p99 / p99.9 (µs) | UPDATE p50 / p95 / p99 / p99.9 (µs) | Retries |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Run 1 | `7,049.4` | `215,744` | `435,009` | `00:02:09 (33.3%)` | `60 / 2,456 / 3,101 / 10,914` | `2,451 / 4,880 / 7,225 / 16,827` | `87` |
| Run 2 | `6,972.6` | `213,896` | `439,169` | `00:02:13 (34.5%)` | `59 / 2,455 / 3,119 / 12,164` | `2,450 / 4,881 / 7,332 / 17,702` | `61` |
| Run 3 | `7,014.5` | `227,776` | `448,414` | `00:02:11 (34.1%)` | `59 / 2,452 / 3,037 / 11,620` | `2,448 / 4,882 / 7,306 / 17,723` | `67` |

- **Performance Acceptance Decision (`ACCEPTED_BY_OWNER`):**
  - Mean Memory YCSB-B throughput **`43,569.0 ops/sec`** (`-9.2%` below the proposed `48,000 ops/sec` target) is **accepted by Project Owner Daniel Hendrawan** as the **Phase 2.6 developer-alpha performance baseline**, based on RSS reduction (`~13.33 GiB` → `~1.00 GiB`), improved Memory UPDATE `p99.9` (`~23.84 ms` → `388–417 µs`), bounded audit/CDC architecture, durable recovery, zero benchmark errors, and 60-minute full-engine qualification.
  - The original **`48,000 ops/sec`** target is **preserved in historical records as `NOT PASS` / future optimization target** (not retroactively marked `PASS`).
- **Audit & CDC Policies Enabled per Benchmark Configuration:**
  - **`ycsb_bench` (`49202161917`, Memory & Disk):** Uses `EngineConfig::default()` — `ChainedAuditLog` in `AuditDurabilityMode::MemoryBounded` (`max_in_memory_entries: 16,384`, `max_in_memory_bytes: 16 MiB`) and `CdcStore` in `CdcDurabilityMode::MemoryBounded` (`max_memory_events: 16,384`, `max_memory_bytes: 16 MiB`, `CdcBackpressurePolicy::EvictWithGap`).
  - **`od122_full_engine_soak` (60-minute Disk soak):** Uses `AuditDurabilityMode::DurableSegments` (`4,096` entries / `8 MiB` in-memory, `SyncWritesAndSecurity`, AEAD encrypted, `32 × 4 MiB` rotated segments) and `CdcDurabilityMode::DurableSegments` (`4,096` events / `8 MiB` in-memory, AEAD encrypted, `32 × 4 MiB` rotated segments, `EvictWithGap`, persistent `offsets.json`).

---

## 5. Audit, CDC, Fuzzing & Integration Verification

- **Audit & CDC Contracts ([ADR-0016](file:///Users/daniel/DEV/VARTADB/docs/adr/0016-durable-bounded-chained-audit-log.md), [ADR-0017](file:///Users/daniel/DEV/VARTADB/docs/adr/0017-bounded-durable-cdc-architecture.md)):** Dual entry/byte bounds enforced; `DurableSegments` writes AEAD-encrypted rotated segments with fail-closed I/O propagation (`ErrorCode::Internal` on disk-full/write error, `ErrorCode::Corruption` on tamper or `InvalidData`); hash-chain verified across rotated segments; CDC publishes committed transactions only in commit order with atomic `offsets.json` persistence, explicit `CdcGap` on expired history, slow-consumer backpressure (`EvictWithGap` / `ReturnError`), and preserved RBAC/tenant/masking isolation.
- **Fuzz Coverage Review:** `49202153019` (`de0c7c5`, 5 targets × 900s = `280,540,942` units, `0` crashes) covered `vql_parser`, `sql_parser`, `expr_eval`, `protocol_decode`, and `wal_storage_decode` (`VWAL` frames only). It did **not** cover `audit_<seq>.seg`, `cdc_<seq>.seg`, or `offsets.json` decoders; those paths are covered by `od120_malformed_audit_cdc_segment_and_offset_decoder_fault_injection` (which caught and fixed `InvalidData -> Corruption` and non-object `offsets.json -> Corruption`).
- **Integration Evidence (`285088c`):** `VartaDB CI` (`49226849989`: `PASS`), `Qualify Multi-Language Connectors E2E` (`49226854601`: `PASS`), `Qualify SQL Differential & SQLLogicTest` (`49226859042`: `PASS`), `VARF` (`self-test`, `smoke`, `correctness`, `verify-manifest`: `PASS`), `validate_governance.py --ci`: `PASS`.
- **Evidence Consistency (`de0c7c5` → `285088c` → `2c2e27b`):** `2c2e27b` is 100% documentation-only over `285088c`; `de0c7c5..285088c` modified only `cdc.rs`, `enterprise.rs`, `od120_audit_cdc_qualification.rs`, `od122_full_engine_soak.rs`, and docs, leaving `varta-vql`, `varta-sql`, `varta-query`, `varta-protocol`, and `varta-storage::format::decode_frame` unchanged (`49202153019` fuzzing and `49202161917` YCSB-B evidence remain applicable). `VartaDB-Studio` (`992fc7af`) compatibility remains valid under unchanged server protocol/VartaQL endpoints. SQLLogicTest preserves original, adapted, unsupported, excluded, and setup-failed classifications; `SQLC01` remains `UNRESOLVED_NORMATIVE_ACCESS`.
- **Release Preparation Package:** Drafted (not executed) in [PHASE_2_6_RELEASE_PREPARATION.md](file:///Users/daniel/DEV/VARTADB/docs/PHASE_2_6_RELEASE_PREPARATION.md).

---

## 6. Known Limitations & Residual Risk Register

| ID | Item | Severity | Status / Mitigation |
| --- | --- | --- | --- |
| `KL-01` | `SQLC01` ISO/IEC 9075:2023 normative text access | Medium | `UNRESOLVED_NORMATIVE_ACCESS`; no full Core SQL:2023 conformance claim made. |
| `KL-02` | Memory YCSB-B throughput `43,569.0 ops/s` vs `48,000 ops/s` target | Low–Med | Requires explicit owner acceptance of durability/memory-bound trade-off. |
| `KL-03` | `audit_<seq>.seg` / `cdc_<seq>.seg` / `offsets.json` not in libFuzzer `wal_storage_decode` target | Low | Mitigated by `od120_malformed_audit_cdc_segment_and_offset_decoder_fault_injection`; consider adding dedicated libFuzzer target in Phase 3. |
| `KL-04` | Independent Human Reviewer sign-off (`OD-03`) | Release Blocker | Review package ready; awaiting human reviewer designation and sign-off. |
| `KL-05` | `Buffered` audit/CDC sync modes trade last-window durability for throughput | Documented | Default production/qualification uses `SyncWritesAndSecurity` / durable WAL + `DurableSegments`. |
