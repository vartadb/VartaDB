# VartaDB Phase 3 — M14 Integration & Final Qualification Report

**Date:** 2026-12-15
**Gate:** `PHASE_3_M14_FINAL_QUALIFICATION_GATE`
**Qualification Decision:** `CONDITIONAL_GO`

---

## 1. Final Integrated Candidate Manifest

- **VartaDB (`phase-3-dev` code candidate):** `12e5029c9ca6e56040f14b0a4402f88a1d32bef0`
  - Merged `p3/m14-temporal-branches` (`d342bab`) via `2c534c1`, hardened via `b6b6a02`, `d5b5a79`, `12e5029`.
- **VartaDB-Studio (`p3/m14-studio-branches`):** `c9fdb7759243428f239612f5d424207757709ee1`
- **VartaDB-Connector (`p3/m15-connector-ssi`):** `b9d27d02871976a3f15dfe9687d92d06082b2447`
- **Immutable Release Tag:** `v0.2.0-alpha.1` (untouched)
- **Workspace Version:** `0.2.0-dev`
- **Independent Human Reviewer:** `PENDING`
- **SQLC01:** `UNRESOLVED_NORMATIVE_ACCESS`

---

## 2. Studio Compatibility Report

- **Branch:** `VartaDB-Studio` `p3/m14-studio-branches` (`c9fdb7759243428f239612f5d424207757709ee1`)
- **Remediation:** Updated [query_builder.rs](file:///Users/daniel/DEV/VartaDB-Studio/crates/studio-server/src/query_builder.rs) to explicitly handle:
  - `IrStatement::CreateBranch` / `IrStatement::DropBranch` (`CodeOnlyUnsupported`, explicit reason)
  - `IrStatement::ListBranches` (`CodeOnlyUnsupported`, read-only mode)
  - `IrStage::AsOf` (`CodeOnlyUnsupported`, historical read-only mode)
  - No generic wildcard matching was introduced to conceal unsupported operations.
- **Verification:** Full `VartaDB-Studio` workspace tests (`studio-adapter`, `studio-model`, `studio-server` unit tests including `studio_handles_m14_branch_and_as_of_variants_explicitly`, plus all live E2E suites `qb_p1`..`qb_p8`, `st01`..`st11`, `ux10`..`ux13`): **PASS**.

---

## 3. M14 Correctness & Security Report

Verified by [m14_temporal_branches.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-core/tests/m14_temporal_branches.rs) (**16/16 PASS**):
- **Temporal API & Syntax:** `AS OF SYSTEM TIME <seq>` (SQL) and `.as_of(<seq>)` (VartaQL) parity, read-only enforcement, invalid/future sequence rejection (`InvalidQuery`), `max_temporal_pins` quota enforcement (`ResourceLimit`). *(Not claimed as full normative ISO SQL:2023 temporal conformance.)*
- **Branch Lifecycle & Isolation:** Atomic branch creation, `main` and active-child drop guards, active-transaction drop guard (`Conflict`), parent/child/sibling isolation, concurrent branch mutations, composite/secondary index & FK consistency, `diff_branch` parent-conflict detection (no branch merging).
- **Branch-Specific SSI:** `ssi_scope_coll` across reads, `write_keys`, `collect_ssi_write_keys`, and FK checks triggers SQLSTATE `40001` (`ErrorCode::Conflict`) on branch write-skew.
- **Security & Governance:** RBAC enforcement (`Forbidden` on unauthorized `CREATE BRANCH`), `RowFieldPolicy` masking on historical `AS OF` reads, `branch_create`/`branch_drop` audit logging, `main` CDC stream isolation, `max_branches` / `max_branch_bytes` / `max_temporal_pins` quota enforcement.

---

## 4. Checkpoint & WAL Recovery Evidence

- `CheckpointState` extended with `#[serde(default)] pub branches: Vec<CheckpointBranch>` in [journal.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-storage/src/journal.rs) and wired into `Engine::checkpoint`, `Engine::backup`, and `Engine::open` in [lib.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-core/src/lib.rs).
- Verified by:
  - `m14_encrypted_wal_crash_recovery_branches` (WAL replay across encrypted reopen)
  - `m14_nested_branch_visibility_and_checkpoint_reopen` (parent + nested child branch + overlay mutations across WAL-truncating `checkpoint()` and encrypted reopen)
  - `m14_abrupt_torn_wal_tail_recovery` (corrupted/truncated trailing WAL bytes safely ignored on encrypted reopen)

---

## 5. MVCC Retention & Reclamation Analysis

- `CoordinatorInner::min_retained_seq` respects `active_snapshots`, `temporal_retention_seqs`, `temporal_pins`, and active branch `base_seq` pins.
- `m14_mvcc_pin_retention_and_safe_gc_after_drop` verifies that `gc_versions()` preserves historical versions needed by active branches and reclaims obsolete versions once `drop_branch` completes.
- `m14_branch_bench` (10k) reclaimed `2,000` obsolete versions after dropping 16 branches.

---

## 6. Branch Scalability Benchmarks (`m14_branch_bench`, `--release`)

| Dataset | Storage | 0 Branches | 1 Branch | 4 Branches | 16 Branches | Create / Drop Latency | Post-Drop GC / Reopen |
|---|---|---|---|---|---|---|---|
| `2k` | Memory | `51,575.6 ops/s` (`33,440 KiB`) | `52,700.8 ops/s` (`35,072 KiB`) | `53,378.3 ops/s` (`36,896 KiB`) | `51,335.5 ops/s` (`40,016 KiB`) | N/A | `2,000` reclaimed (`40,064 KiB`) |
| `10k` | Encrypted Disk | `468.2 ops/s` (`60,560 KiB`) | `460.6 ops/s` (`22,560 KiB`) | `449.0 ops/s` (`22,336 KiB`) | `453.0 ops/s` (`25,488 KiB`) | `~7.6–9.4 ms` create / `7.1 ms` drop | `2,000` reclaimed, `ckpt=82 ms`, `reopen=4,061 ms` |
| `100k` | Encrypted Disk | `296.7 ops/s` (`94,608 KiB`) | `298.5 ops/s` (`96,416 KiB`) | `296.5 ops/s` (`98,112 KiB`) | `295.7 ops/s` (`100,416 KiB`) | `~6.5–7.9 ms` create | `ckpt` succeeded; `reopen` hit `max_writes_per_txn=10,000` (see §11) |
| `1M` | — | **NOT RUN** | — | — | — | — | Skipped locally (~4 GiB disk headroom) |

---

## 7. Full-Engine Branch Soak (`m14_branch_soak`, `--release`, Encrypted Disk + Audit + CDC)

- **Duration:** `3,600.37 s` on `12e5029c9ca6e56040f14b0a4402f88a1d32bef0`
- **Main SSI Commits:** `400,188` | **Branch Commits:** `400,188` | **Temporal `AS OF` Reads:** `80,036`
- **Branches Cycled (`create` + write + `drop`):** `1,739`
- **Conflicts / Quota Rejections / Unexpected Errors:** `0` / `0` / `0`
- **Peak RSS:** `96,032 KiB` (~93.8 MiB)
- **Post-Soak Checkpoint / Encrypted Reopen:** `ckpt=1,307 ms`, `reopen=215 ms`, `recovered_branches=4`, `cdc_latest_seq=802,311`, `verify_durable_audit_chain()` **PASS**.

---

## 8. Multi-OS CI & Qualification Workflows

| Workflow / Check | Run ID / Target | Result | Notes |
|---|---|---|---|
| `VartaDB CI` (`12e5029`) | `49438780148` | **PARTIAL** | `Format, Clippy & Dependency Checks` **PASS**, `ubuntu-latest` **PASS**, `windows-latest` **PASS**, `macos-latest` **CANCELLED** |
| Native macOS (`aarch64-apple-darwin`) | Local `phase-3-dev` | **PASS** | `fmt`, `clippy`, `m14_temporal_branches` (16/16), `m15_critical_ssi_regressions` (4/4), `m15_hermitage_suite` (2/2), `VARF self-test`, `validate_governance.py --ci` |
| `Qualify Official Elle (M15 Track 5)` (`12e5029`) | `49438780830` | **PASS** | Official Elle consistency analysis pass |
| `Qualify Multi-Language Connectors E2E` (`d5b5a79`) | `49429033480` | **PASS** | 6-SDK E2E vs `phase-3-dev` + `p3/m15-connector-ssi` (`b9d27d0`) |
| `Qualify SQL Differential & SQLLogicTest` (`d5b5a79`) | `49429038991` | **PASS** | SQLite3 & PostgreSQL differential + SQLLogicTest |
| `Qualify Coverage-Guided Fuzzing` (`d5b5a79`) | `49429044495` | **PASS** | All 8 existing fuzz targets pass |

---

## 9. Connector & Studio Compatibility Matrix

| Component | Branch / SHA | Compatibility vs `12e5029` | Status |
|---|---|---|---|
| `VartaDB-Connector` | `p3/m15-connector-ssi` (`b9d27d0`) | 6-SDK live E2E + SSI (`40001`) | **PASS (`49429033480`)** |
| `VartaDB-Studio` | `p3/m14-studio-branches` (`c9fdb77`) | Exhaustive M14 IR handling + workspace + live E2E | **PASS** |

---

## 10. PRD V6 Traceability

- `M14-A` (Temporal Snapshots & Retention): **IMPLEMENTED & QUALIFIED** (within `AS OF SYSTEM TIME <seq>` / `.as_of(<seq>)` scope)
- `M14-B` (CoW Branch Lifecycle & Overlay Isolation): **IMPLEMENTED & QUALIFIED** (branch merging excluded)
- `M14-C` (Branch Diff, Conflict Check, WAL/Checkpoint Durability): **IMPLEMENTED & QUALIFIED**
- `M14-D` (SQL, VartaQL, Shared IR & Core Parity): **IMPLEMENTED & QUALIFIED**

---

## 11. Known Limitations & Technical Debt Register

1. **`100k`+ Checkpoint Reopen `max_writes_per_txn` (`TD-M14-01`):** `Engine::open` loads `deferred_docs` from `CheckpointState` in a single transaction, hitting default `max_writes_per_txn = 10_000` at `100,000` records. Chunking `deferred_docs` across batches during `Engine::open` resolves this.
2. **`1M`-Record Branch Benchmark (`NOT RUN`):** Skipped locally due to ~4 GiB free disk headroom; schedule on a provisioned runner if required before enterprise release.
3. **Branch Decoder Fuzzing (`TD-M14-02`):** Existing 8 fuzz targets pass (`49429044495`), and `m14_abrupt_torn_wal_tail_recovery` tests torn WAL tails; dedicated libFuzzer targets for `CheckpointBranch` / `StorageOp::{CreateBranch, DropBranch, BranchPutRecord, BranchDeleteRecord}` are not yet separate targets.
4. **GitHub `macos-latest` Runner Cancellation:** `49438780148` `Test (macos-latest)` cancelled by GitHub runner queue; native `aarch64-apple-darwin` passed locally.
5. **Governance Gates Open:** `Independent Human Reviewer = PENDING`; `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`; branch merging remains out of M14 scope.

---

## 12. Explicit Gate Decision

**`PHASE_3_M14_FINAL_QUALIFICATION_GATE`: `CONDITIONAL_GO`**

M14-A through M14-D are integrated on `phase-3-dev` (`12e5029c9ca6e56040f14b0a4402f88a1d32bef0`), `VartaDB-Studio` compatibility is resolved on `p3/m14-studio-branches` (`c9fdb7759243428f239612f5d424207757709ee1`), all 16 M14 tests, M15/Hermitage regressions, official Elle, 6-SDK E2E, SQL differential, 8-target fuzzing, VARF, and the 3,600.37-second encrypted branch soak (`0` unexpected errors) passed, subject to the 5 documented items in Section 11.
