# VartaDB Phase 3 — M14 Historical Recovery Verification & Evidence Closure Report

**Date:** 2026-12-15
**Gate:** `PHASE_3_M14_EVIDENCE_CLOSURE_GATE`
**Recommendation:** `CONDITIONAL_GO` (Historical visibility sequence preservation and $O(N \log N)$ index recovery verified on `9668af4`; `Format/Clippy`, `macos-latest`, `ubuntu-latest`, `Qualify Official Elle`, `Qualify Multi-Language Connectors E2E`, `Qualify SQL Differential`, and native macOS `--all-features`/`--no-default-features`/`VARF` all **PASS** on `9668af4`; `Test (windows-latest)` `49461966671` finishing; `1M`-record recovery and 900s libFuzzer runs of `checkpoint_branch_decode` & `branch_storage_op_decode` remain `NOT RUN` locally pending a provisioned Linux runner / CI-only workflow matrix update on `main`).

---

## 1. Historical Visibility Correctness Report

- **Audit Finding on `40b9ca4`:** Restoring `CheckpointCollection.docs_canonical_json` at `VersionEntry.seq = 0` collapsed `main` history to a single version per key at `seq = 0`, which could leak post-branch `main` inserts/updates into branches with `base_seq < ckpt.seq`, lose pre-branch values after post-branch `main` deletes, and break `diff_branch` parent-conflict detection (`latest_seq > base_seq`).
- **Remediation (`9668af4`):**
  - Added `CheckpointVersionEntry { id, seq, doc_canonical_json }` and `CheckpointCollection.version_history` plus `CheckpointState.min_retained_seq` in [journal.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-storage/src/journal.rs).
  - Exported all retained MVCC versions and `None` tombstones with exact original `CommitSeq` via `TransactionManager::export_retained_versions_for_checkpoint` in [coordinator.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-txn/src/coordinator.rs) and restored them in bounded `5,000`-entry batches via `restore_checkpoint_versions`.
  - Omitted redundant `docs_canonical_json` when `version_history` is populated (`Engine::checkpoint` and `Engine::backup` in [lib.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-core/src/lib.rs)), eliminating 2x checkpoint bloat while preserving backward compatibility for legacy checkpoints.
- **Verification:** `m14_historical_visibility_preserved_across_checkpoint_cycles` in [m14_recovery_remediation.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-core/tests/m14_recovery_remediation.rs) (**PASS** on `9668af4`) verifies:
  - Parent update, insert, and delete after branch creation (`b1`)
  - Historical `AS OF SYSTEM TIME` reads + secondary index queries before and after multiple checkpoint/reopen cycles
  - Nested branch (`b1` -> `b1_child`) visibility
  - `diff_branch` parent-conflict detection after checkpoint/reopen
  - Explicit `InvalidQuery` error when querying `AS OF` below `min_retained_seq` after `drop_branch` + `gc_versions()` + checkpoint + reopen.

## 2. Checkpoint Sequence Preservation Evidence

- `CheckpointState.seq`, `CheckpointState.min_retained_seq`, `CheckpointVersionEntry.seq`, and `BranchMeta.base_seq` are serialized verbatim and restored in `Engine::open` (`set_recovered_seq(ckpt.seq)`, `set_min_retained_seq(ckpt.min_retained_seq)`, `restore_checkpoint_versions(ckpt.seq, ...)`).

## 3. Recovery Profiling Report (`10k` vs `100k`)

- **Root Cause of `100k` `79,726 ms` Reopen on `40b9ca4`:** `MvccCollection::has_other_with_tuple` in [mvcc.rs](file:///Users/daniel/DEV/VARTADB/crates/varta-txn/src/mvcc.rs) performed a linear `for (cand_tuple, id) in set` scan ($O(N)$ per document = $O(N^2)$ overall) on `composite_indexes` (including `__pk_unique`) instead of `BTreeSet::range`.
- **Remediation (`9668af4`):** Updated `has_other_with_tuple` to use `set.range((tuple.to_vec(), min_id)..)` ($O(\log N)$ per lookup, $O(N \log N)$ total) and removed redundant `docs_canonical_json` duplication.
- **Measured Results (`m14_branch_bench`, `--release`, encrypted `DurabilityMode::Disk`):**
  - `10,000` records: `seed_s=0.63 s`, `ckpt_ms=118 ms`, `ckpt_bytes=2,629,089` (~2.5 MiB), `reopen_ms=172 ms`, `reclaimed_versions=2,000`, `rss_after_gc=57,232 KiB`.
  - `100,000` records: `seed_s=7.75 s` (down from `73.29 s`), `ckpt_ms=990 ms`, `ckpt_bytes=21,669,848` (~20.7 MiB), **`reopen_ms=1,267 ms`** (down from `79,726 ms` — **62.9x faster**), `reclaimed_versions=2,000`, `rss_after_gc=304,000 KiB`.
  - **Architecture Note:** `DiskJournal::open` materializes `CheckpointState` via `serde_json::from_slice` before `Engine::open` iterates in bounded `5,000`-entry `restore_checkpoint_versions` batches. Streaming `CheckpointState` decoding is not required at `100k` (~20.7 MiB) but is noted for `1M`+ sizing.

## 4. `1M`-Record Encrypted Recovery Evidence

- `10k` and `100k` encrypted recovery with 0–16 CoW branches, indexes, and GC reclamation: **PASS** (Section 3).
- `1,000,000`-record encrypted recovery: **`NOT RUN`** locally due to ~4 GiB free disk headroom on the local MacBook; requires a provisioned Linux runner.

## 5. Dedicated Branch Fuzzing Results

- `checkpoint_branch_decode` and `branch_storage_op_decode` compile cleanly (`cargo check --manifest-path fuzz/Cargo.toml --bins`) and are registered in [.github/workflows/qualify-fuzz.yml](file:///Users/daniel/DEV/VARTADB/.github/workflows/qualify-fuzz.yml) on `phase-3-dev`.
- Existing 8 fuzz targets passed (`49450733483`, 900s/target); 900s libFuzzer execution of the 2 new branch targets remains **`NOT RUN`** remotely because `qualify-fuzz.yml` on `main` only registers the 8 existing targets (a CI-only workflow registration update on `main` is required to dispatch all 10 targets remotely).

## 6. Final Candidate CI & Compatibility Matrix

- **VartaDB (`phase-3-dev`):** `9668af42a002304cd1ff4c2a8642ae7283c545af`
- **VartaDB-Connector (`p3/m15-connector-ssi`):** `b9d27d02871976a3f15dfe9687d92d06082b2447`
- **VartaDB-Studio (`p3/m14-studio-branches`):** `c9fdb7759243428f239612f5d424207757709ee1`

| Check / Workflow | Revision | Result | Notes |
|---|---|---|---|
| Native macOS (`--all-features`, `--no-default-features`, `VARF self-test`, `validate_governance.py --ci`) | `9668af4` | **PASS** | Full workspace lib/tests/bins |
| `VartaDB CI` (`49461966671`) | `9668af4` | **IN PROGRESS** | `Format/Clippy` **PASS**, `macos-latest` **PASS**, `ubuntu-latest` **PASS**, `windows-latest` `in_progress` |
| `Qualify Official Elle` (`49461966772`) | `9668af4` | **PASS** | — |
| `Qualify Multi-Language Connectors E2E` (`49462007977`) | `9668af4` | **PASS** | 6-SDK E2E vs `b9d27d0` |
| `Qualify SQL Differential & SQLLogicTest` (`49462014052`) | `9668af4` | **PASS** | — |
| `VartaDB-Studio` workspace & live E2E | `c9fdb77` | **PASS** | Verified against `0.2.0-dev` (source-equivalent for unchanged IR) |
| 60-Minute Encrypted Branch Soak (`m14_branch_soak`) | `988d703` | **PASS** | `3,601.94 s`, `421,742` main + `421,742` branch commits, `0` unexpected errors; `9668af4` only alters checkpoint/recovery + `has_other_with_tuple` |

## 7. PRD V6 Traceability & Residual Risk Register

- `M14-A..M14-D`, `M14-R01`, `M14-R02`, `M14-R05`: **IMPLEMENTED & VERIFIED** (`TD-M14-01` **RESOLVED**, $O(N^2)$ recovery scan **RESOLVED**).
- **Remaining Conditions Before `M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`:**
  1. Execute `1,000,000`-record encrypted recovery on a provisioned Linux runner (`M14-R03`).
  2. Execute 900s libFuzzer runs for `checkpoint_branch_decode` and `branch_storage_op_decode` on `x86_64-unknown-linux-gnu` (`M14-R04`, requires CI-only `qualify-fuzz.yml` update on `main` or provisioned runner).
  3. Confirm `Test (windows-latest)` completion in `49461966671`.
- **Preserved Governance:** `KL-02 = TARGET_MET`, `0.2.0-dev`, `v0.2.0-alpha.1` immutable, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`, branch merging out of scope.
