# VartaDB Phase 3 — M14 Recovery Remediation & Final Acceptance Report

**Date:** 2026-12-15
**Gate:** `PHASE_3_M14_FINAL_ACCEPTANCE_GATE`
**Recommendation:** `CONDITIONAL_GO` (`TD-M14-01` resolved & verified at `100k` encrypted checkpoint/reopen; `49459498276` `Format/Clippy` & `windows-latest` & `Qualify Official Elle` `49459498290` & native macOS `--all-features`/`--no-default-features` all **PASS** on `40b9ca4`; `ubuntu-latest` `49459498276` completing; `1M` dataset & 900s libFuzzer execution of the 2 new branch targets pending provisioned Linux runner).

---

## 1. TD-M14-01 Recovery Root-Cause & Remediation Report (`M14-R01`)

- **Root Cause:** `Engine::open` previously restored `CheckpointState.collections` (`deferred_docs`) via a single user `txn_mgr.begin()` / `tx.insert()` / `tx.commit()` transaction, which hit the public `max_writes_per_txn = 10_000` limit at `100,000` records, shifted `latest_seq` away from `ckpt.seq`, and stamped `main` documents at `ckpt.seq` rather than `0` (breaking branches with `base_seq < ckpt.seq`).
- **Remediation (`988d703`, `40b9ca4`):**
  - Added `TransactionManager::set_recovered_seq`, `TransactionManager::restore_checkpoint_collection`, `TransactionManager::validate_self_fks`, and `TransactionManager::validate_branch_ancestry` in [coordinator.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-txn/src/coordinator.rs).
  - Updated `Engine::open` in [lib.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-core/src/lib.rs) to decode and restore checkpoint documents in bounded `5,000`-doc batches (`RECOVERY_BATCH_SIZE`) directly into `MvccStore` at `VersionEntry.seq = 0` while setting `guard.latest_seq = ckpt.seq`, and validating self-referencing FKs after all chunks of a collection are loaded.
  - Public `max_writes_per_txn` (`10_000`) remains untouched and enforced for user transactions.

## 2. Recovery Architecture & Correctness Invariants

- **Bounded Internal Batching:** `5,000` docs/batch bounds temporary JSON decode memory during `Engine::open`.
- **Sequence & Branch Visibility:** `main` checkpoint snapshot entries are stamped at `seq = 0` while `guard.latest_seq` is restored to `ckpt.seq`; active branches (`base_seq <= ckpt.seq`) see `main` base records, and post-checkpoint WAL replay resumes strictly from `ckpt.seq + 1`.
- **Index & Constraint Integrity:** `MvccCollection::apply_mutation` updates primary, single-field, and composite indexes; schema validation, `UNIQUE` checks, and external FK checks run per batch, with self-referencing FKs validated after all chunks for that collection complete.
- **Atomicity & No Side Effects:** All recovery completes inside `Engine::open` before returning `Engine` (zero partial DB exposure on error); recovery emits zero CDC events and zero synthetic user audit entries.
- **Branch DAG Validation:** `restore_branch_checkpoint` and `validate_branch_ancestry` reject empty/`main`/invalid branch names, `base_seq > latest_seq`, self-parenting, dangling parents, and ancestry cycles (`ErrorCode::Corruption`).

## 3. Crash-Injection Regression Evidence (`M14-R02`)

Verified in [m14_recovery_remediation.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-core/tests/m14_recovery_remediation.rs) (**4/4 PASS** on `40b9ca4`):
- `m14_r01_scalable_15k_checkpoint_reopen_preserves_user_txn_limit`: `15,000`-doc encrypted checkpoint & reopen with default `max_writes_per_txn = 10_000`, secondary index, branch overlay, zero duplicate CDC, zero regenerated audit, and user `10,000`-write limit still enforced.
- `m14_r02_repeated_reopen_and_corrupt_checkpoint_fail_closed`: 3x repeated reopen consistency + interior checkpoint corruption fails closed (`Corruption`/`StorageError`) without exposing partial state.
- `m14_r02_failpoint_before_manifest_replace_preserves_prior_state`: `Failpoint::BeforeManifestReplace` leaves prior manifest/checkpoint state intact.
- `od100_checkpoint_fk_graph_self_ref_corrupt_and_gc_integrity` ([t05_t06_concurrency_recovery.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-core/tests/t05_t06_concurrency_recovery.rs)): **PASS** on `40b9ca4`.

## 4. `10k`, `100k`, and `1M`-Record Checkpoint Recovery Evidence (`M14-R03`)

| Dataset | Storage | 0 Branches | 16 Branches | Checkpoint Duration | Reopen Duration | Reclaimed Versions | Status |
|---|---|---|---|---|---|---|---|
| `10,000` | Encrypted Disk | `457.9 ops/s` | `359.3 ops/s` | `93 ms` | `332 ms` | `2,000` | **PASS** |
| `100,000` | Encrypted Disk | `295.5 ops/s` | `296.0 ops/s` | `524 ms` | `79,726 ms` | `2,000` | **PASS (`TD-M14-01` resolved)** |
| `1,000,000` | — | — | — | — | — | — | **NOT RUN** (local ~4 GiB disk headroom; requires provisioned runner) |

## 5. Dedicated Branch Decoder Fuzzing (`M14-R04`)

- Added [checkpoint_branch_decode.rs](file:///Users/daniel/DEV/VARTADB/fuzz/fuzz_targets/checkpoint_branch_decode.rs) and [branch_storage_op_decode.rs](file:///Users/daniel/DEV/VARTADB/fuzz/fuzz_targets/branch_storage_op_decode.rs) in [fuzz/Cargo.toml](file:///Users/daniel/DEV/VARTADB/fuzz/Cargo.toml) and [.github/workflows/qualify-fuzz.yml](file:///Users/daniel/DEV/VARTADB/.github/workflows/qualify-fuzz.yml).
- Both new targets compile cleanly (`cargo check --manifest-path fuzz/Cargo.toml --bins`), while `Qualify Coverage-Guided Fuzzing` (`49450733483` dispatched from `main`) ran and passed all **8 existing** fuzz targets on `988d703` (900s libFuzzer execution of the 2 new targets requires updating `main`'s `.github/workflows/qualify-fuzz.yml` or running on a provisioned GNU nightly+`cargo-fuzz` runner).

## 6. CDC & Audit Reconciliation (`M14-R05`)

- **Reconciliation of `cdc_latest_seq = 802,311` vs `400,188` main commits + `400,188` branch commits:** Both `main` and branch commits share the monotonic global `CommitSeq` counter (`next_seq = guard.latest_seq + 1`). `CdcStats.latest_seq` reports the **global `CommitSeq` watermark** of the latest published `main` event (`802,311` / `845,428`), NOT the count of CDC events. `CoreDurabilityHook::persist_commit` publishes **only** `main` commits (`record.branch.is_none()`) into `CdcStore`.
- Verified by `m14_r05_cdc_watermark_vs_event_count_and_branch_isolation` (**PASS**): 5 interleaved main + 5 branch commits advance `latest_seq >= 10` while `cdc_poll` returns strictly the 5 `main_only` events (zero branch payload leakage).

## 7. Final 60-Minute Full-Engine Branch Soak (`m14_branch_soak`, `--release`, `988d703`)

- **Duration:** `3,601.94 s` (encrypted disk + durable audit segments + durable CDC segments)
- **Main SSI Commits:** `421,742` | **Branch Commits:** `421,742` | **Temporal `AS OF` Reads:** `84,347`
- **Branches Cycled:** `1,746` | **Conflicts / Quota Rejections / Unexpected Errors:** `0` / `0` / `0`
- **Peak RSS:** `99,056 KiB` (~96.7 MiB)
- **Post-Soak Checkpoint & Encrypted Reopen:** `ckpt_ms=1,410`, `reopen_ms=260`, `recovered_branches=4`, `cdc_latest_seq=845,428`, `verify_durable_audit_chain()` **PASS**.
- *(Source equivalence: commit `40b9ca4` only adds `validate_self_fks` in `Engine::open` recovery and does not alter runtime transaction/soak execution.)*

## 8. Final Integrated Candidate Manifest

- **VartaDB (`phase-3-dev`):** `40b9ca4d87e7945123579044980af7ec6cfb6c31` (code baseline for final local `--all-features`, `--no-default-features`, `VARF`, `VartaDB CI`, and `Qualify Official Elle`)
- **VartaDB-Studio (`p3/m14-studio-branches`):** `c9fdb7759243428f239612f5d424207757709ee1` (**PASS** workspace & live E2E)
- **VartaDB-Connector (`p3/m15-connector-ssi`):** `b9d27d02871976a3f15dfe9687d92d06082b2447` (**PASS** 6-SDK live E2E `49450722627`)
- **Accepted M15 Baseline:** `cab81fe6a3cff867db7e86a524c6b8261900fb37` | **Release Tag:** `v0.2.0-alpha.1` (immutable) | **Workspace:** `0.2.0-dev` | **KL-02:** `TARGET_MET` (`57,971.7 ops/s` historical M15 YCSB-B baseline preserved).

## 9. Verification Matrix (`40b9ca4` / `988d703`)

- Native macOS (`40b9ca4`): `fmt`, `clippy`, `cargo test --workspace --all-features --lib --tests --bins`, `cargo test --workspace --no-default-features --lib --tests --bins`, `VARF self-test`, `validate_governance.py --ci`: **PASS**.
- `VartaDB CI` (`49459498276` @ `40b9ca4`): `Format, Clippy & Dependency Checks` **PASS**, `Test (windows-latest)` **PASS**, `Test (ubuntu-latest)` `in_progress`, `Test (macos-latest)` `queued`.
- `Qualify Official Elle (M15 Track 5)` (`49459498290` @ `40b9ca4`): **PASS**.
- `Qualify Multi-Language Connectors E2E` (`49450722627` @ `988d703`): **PASS**.
- `Qualify SQL Differential & SQLLogicTest` (`49450728261` @ `988d703`): **PASS**.
- `Qualify Coverage-Guided Fuzzing` (`49450733483` @ `988d703`, 8 existing targets): **PASS**.

## 10. PRD V6 Traceability & Technical Debt

- `M14-A..M14-D` + `M14-R01` + `M14-R02` + `M14-R05`: **IMPLEMENTED & VERIFIED** (`TD-M14-01` **RESOLVED**).
- Remaining Non-Code/Runner Items: `1M`-record benchmark (`NOT RUN` locally), 900s libFuzzer execution of `checkpoint_branch_decode` & `branch_storage_op_decode` (compiled locally; `main` workflow matrix update needed to run remotely), `Test (ubuntu-latest)` `49459498276` completion.
- Governance Gates Preserved: `Independent Human Reviewer = PENDING`; `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`; branch merging excluded; no `main` merge, release tag, or package publication.
