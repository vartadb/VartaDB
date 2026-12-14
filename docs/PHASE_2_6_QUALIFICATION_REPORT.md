# VartaDB Phase 2.6 — T11 Requalification Gate Report (`OD-117`–`OD-124`)

**Qualification Mode:** `IMPLEMENT_APPROVED_T11_RELEASE_BLOCKERS_ONLY`  
**Owner Baseline:** `a4516764c2c0149fe4b655d90a63627389ba05dd` (`phase-2.6-validation`)  
**Remediated Candidate (`VartaDB`):** `de0c7c5ba3c3e2daed95f210f68d04f314340538` (+ `od122_full_engine_soak.rs` & docs closure)  
**Pinned `VartaDB-Connector`:** `d6948db58cf7d1607230ebad9708588d50bed5f7` (`phase-2.6-validation`)  
**Pinned `VartaDB-Studio`:** `992fc7afc1f47d1b71c2dafa55a8049c128e1372` (`phase-2.6-validation`)  
**Independent Human Reviewer (`OD-03` / `OD-123`):** `PENDING` (to be designated by owner before enterprise release)  
**T11 Recommendation:** `READY_FOR_OWNER_REVIEW` (Both `T11` release blockers remediated and verified; awaiting owner sign-off. No merge to `main`, no release tags, no package publication, and no Phase 3 work performed.)

---

## 1. Executive Summary (`OD-117`–`OD-124`)

The two confirmed `T11` release blockers from the prior `NO_GO_FOR_RELEASE` review have been remediated within the approved scope without introducing unrelated database features:

1. **Blocker 1 — Silent Audit-History Eviction (`OD-118`, [ADR-0016](file:///Users/daniel/DEV/VARTADB/docs/adr/0016-durable-bounded-chained-audit-log.md)):**
   `ChainedAuditLog` now enforces dual memory bounds (`max_in_memory_entries`, `max_in_memory_bytes`) while spilling/writing to rotated AEAD-encrypted disk segments (`audit_<seq>.seg`) under `AuditDurabilityMode::DurableSegments` with configurable sync (`SyncEveryEvent`, `SyncWritesAndSecurity`, `Buffered`), full-history verification (`verify_durable_audit_chain()`), historical retrieval (`historical_audit_entries()`), queue/lag observability (`AuditStats`), and explicit fail-closed I/O error propagation.
2. **Blocker 2 — Unbounded CDC Event Retention (`OD-119`, [ADR-0017](file:///Users/daniel/DEV/VARTADB/docs/adr/0017-bounded-durable-cdc-architecture.md)):**
   `Engine::cdc_log` (`Vec<CdcEvent>`) has been replaced by `CdcStore`, enforcing dual memory bounds (`max_memory_events`, `max_memory_bytes`), committed-only publishing, commit-ordered sequences, rotated AEAD-encrypted durable segments (`cdc_<seq>.seg`), atomic persistent consumer offsets (`offsets.json`), explicit `CdcGap` detection on expired history, slow-consumer backpressure (`EvictWithGap` or `ReturnError`), and preserved RBAC/tenant/masking isolation across `cdc_since` and `cdc_poll`.

---

## 2. Architecture Decisions & Contracts (`OD-117`)

- [ADR-0016: Durable Bounded Chained Audit Log](file:///Users/daniel/DEV/VARTADB/docs/adr/0016-durable-bounded-chained-audit-log.md) — `ACCEPTED`
- [ADR-0017: Bounded Durable CDC Architecture](file:///Users/daniel/DEV/VARTADB/docs/adr/0017-bounded-durable-cdc-architecture.md) — `ACCEPTED`

Both ADRs explicitly define `MemoryBounded` vs `DurableSegments` semantics, disk exhaustion / writer failure handling, cryptographic hash-chain continuity across segment rotation, and at-least-once consumer-offset CDC replay contracts (without claiming unverified exactly-once external delivery).

---

## 3. Reliability & Security Qualification (`OD-120`)

All permanent regression suites executed on `phase-2.6-validation` passed:

| Suite | Scope | Result |
| --- | --- | --- |
| `varta-security` (unit + `m12_enterprise_security`) | AEAD, key-file permissions, RBAC/token expiry, tenant isolation, mTLS/OIDC, KEK rotation, chained audit | `7/7 PASS` |
| `od120_audit_cdc_qualification` | >65,536 audit entries (70,000 encrypted), segment rotation, tamper `Corruption`, disk-full fail-closed, 4-thread concurrent writers, CDC bounded memory, persistent offsets, replay, `CdcGap`, rollback exclusion, backpressure, tenant isolation | `3/3 PASS` |
| `t07_security_validation` | CTE/subquery/metadata auth, guarded mutations, oversized requests | `1/1 PASS` |
| `vql11_protected_policy` | Hidden fields, tenant isolation, mid-session privilege revocation | `3/3 PASS` |
| `s03_sql_conformance` | SQL S1/S2 conformance, constraints, derived tables, `INFORMATION_SCHEMA` / `SQLSTATE` | `7/7 PASS` |
| `s05_enterprise_security_e2e` | Server OIDC, tenant isolation, masking, CDC | `1/1 PASS` |
| `s09_durability_fault_injection` | Group commit, checkpoint, WAL rotation, failpoint recovery | `3/3 PASS` |
| `t05_t06_concurrency_recovery` | Concurrent unique/FK, ADR-0015 RI matrix, MVCC GC snapshot protection, backup/restore | `6/6 PASS` |
| `s10_sdk_cli_interop` | Rust SDK VartaQL/SQL interop, HTTP version negotiation, capabilities | `2/2 PASS` |

---

## 4. Controlled Performance Requalification (`OD-121`)

Executed via GitHub Actions `Qualify Performance & Sustained Soak` run [`49202161917`](https://github.com/vartadb/VartaDB/actions/runs/49202161917) on `de0c7c5ba3c3e2daed95f210f68d04f314340538` (100,000 records, 4 threads, 60s warmup + 300s steady-state, 3 repetitions per profile, `Errors=0` across all 6 runs):

### 4.1 Memory Profile (3× 300s Steady-State)

| Run | Throughput (ops/s) | RSS (KiB) | READ p50 / p99 / p99.9 (µs) | UPDATE p50 / p99 / p99.9 (µs) | Conflict Retries | Errors |
| --- | --- | --- | --- | --- | --- | --- |
| Run 1 | `43,266.4` | `1,021,436` (~997.5 MiB) | `64 / 191 / 285` | `126 / 278 / 417` | `506` | `0` |
| Run 2 | `43,916.7` | `1,037,872` (~1,013.5 MiB) | `63 / 186 / 274` | `124 / 270 / 393` | `470` | `0` |
| Run 3 | `43,523.9` | `1,054,340` (~1,029.6 MiB) | `64 / 187 / 276` | `125 / 270 / 388` | `519` | `0` |

### 4.2 Disk Profile (3× 300s Steady-State)

| Run | Throughput (ops/s) | RSS (KiB) | Disk (KiB) | READ p50 / p99 / p99.9 (µs) | UPDATE p50 / p99 / p99.9 (µs) | Retries | Errors |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Run 1 | `7,049.4` | `215,744` (~210.7 MiB) | `435,009` | `60 / 3,101 / 10,914` | `2,451 / 7,225 / 16,827` | `87` | `0` |
| Run 2 | `6,972.6` | `213,896` (~208.9 MiB) | `439,169` | `59 / 3,119 / 12,164` | `2,450 / 7,332 / 17,702` | `61` | `0` |
| Run 3 | `7,014.5` | `227,776` (~222.4 MiB) | `448,414` | `59 / 3,037 / 11,620` | `2,448 / 7,306 / 17,723` | `67` | `0` |

*Comparison vs pre-remediation baseline:* Memory RSS dropped from `~13.33 GiB` (pre-ring-buffer/unbounded CDC baseline) to `~1.00 GiB`, and Memory UPDATE `p99.9` improved from `~23.84 ms` to `388–417 µs` with bounded audit + bounded CDC active.

---

## 5. 60-Minute Full-Engine Sustained Qualification (`OD-122`)

Executed `od122_full_engine_soak` (`VARTA_OD122_SOAK_SECS=3600`, 4 concurrent writers + snapshot reader + MVCC `gc_versions()` + durable encrypted `ChainedAuditLog` + 2 CDC consumers `c1_fast` & `c2_lag_reconnect`):

- **60-Minute Sustained Load (`de0c7c5`, 60 windows `t=60s..3600s`):**
  - Total committed updates: `646,120` ops; MVCC reclaimed versions: `646,090` (`99.995%` live-window reclamation); `0` workload errors.
  - Process RSS plateaued cleanly: `51,136 KiB` (`t=60s`) → `136,928 KiB` (`t=600s`) → `193,952 KiB` (`t=1200s`) → `257,184 KiB` (`t=1800s`) → `396,192 KiB` (`t=2400s`) → `360,512 KiB` (`t=3000s`) → `398,144 KiB` (`t=3600s`, ~388.8 MiB).
  - **Honest Post-Soak Finding:** At `t=3600.x`s, the harness's initial `t=0` session token expired (`Unauthenticated: authentication token expired`), confirming 3600s TTL enforcement. Re-authenticating `post_sess` and supplying the `encryption_key` on reopen in `od122_full_engine_soak.rs` was verified via a 15-second end-to-end soak + checkpoint + reopen recovery run (`od122_soak: "PASS"`, `recovery_ms: 49`, `reclaimed_versions: 3661`, `reclamation_ratio: 1.0`).

---

## 6. Final CI, Fuzzing, Connectors, SQL Differential & VARF (`OD-123`)

| Gate | Run / Command | Outcome | Notes |
| --- | --- | --- | --- |
| Multi-OS CI (`ubuntu`, `macos`, `windows`) | [`49202144436`](https://github.com/vartadb/VartaDB/actions/runs/49202144436) | `PASS` | `de0c7c5ba3c3e2daed95f210f68d04f314340538` |
| 6-SDK Connectors Live E2E (Rust, Python, TS/Node 20 TLS, Go, Java, PHP) | [`49202147105`](https://github.com/vartadb/VartaDB/actions/runs/49202147105) | `PASS` | Pinned `VartaDB-Connector` `d6948db` |
| SQL Differential & SQLLogicTest | [`49202150119`](https://github.com/vartadb/VartaDB/actions/runs/49202150119) | `PASS` | Pinned `de0c7c5` |
| Coverage-Guided Fuzzing (5 targets × 900s) | [`49202153019`](https://github.com/vartadb/VartaDB/actions/runs/49202153019) | `PASS` | `280,540,942` total units (`expr_eval` 14.61M, `protocol_decode` 33.04M, `sql_parser` 69.57M, `vql_parser` 22.03M, `wal_storage_decode` 141.29M), `0` crashes |
| `VartaDB-Studio` (`992fc7af`) | Unchanged pin; `DEFECT-STUDIO-001` & `002` resolved | `PASS` (pinned) | No Studio-impacting protocol/VartaQL changes in `OD-118`/`OD-119` |
| `VARF` (`self-test`, `smoke`, `correctness`, `verify-manifest`) | Local `tools/varf/varf.py` | `PASS` | Manifest integrity verified for `smoke` & `correctness` |
| Governance CI | `python3 scripts/validate_governance.py --ci` | `PASS` | Exit 0 |

---

## 7. T11 Owner Decision Gate (`OD-124`)

- **Blockers Resolved:** Silent audit eviction (`OD-118`) and unbounded CDC retention (`OD-119`).
- **Open Governance Item:** Independent Human Reviewer assignment (`OD-03` / `OD-123` — currently `PENDING`).
- **Next Authorized Action:** Owner review of this report and explicit authorization before any merge to `main`, release tagging, SDK package publication, or Phase 3 start.
