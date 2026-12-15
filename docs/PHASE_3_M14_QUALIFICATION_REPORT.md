# VartaDB Phase 3 — M14 Implementation & Qualification Report

**Date:** 2026-12-15
**Gate:** `PHASE_3_M14_IMPLEMENTATION_QUALIFICATION_GATE`
**Recommendation:** `CONDITIONAL_GO` (M14-A..M14-D implemented and qualified in `VartaDB` on `p3/m14-temporal-branches`; `VartaDB-Studio` requires a 2-arm exhaustive-match update in `crates/studio-server/src/query_builder.rs` for the new `varta-ir` variants `CreateBranch`, `DropBranch`, `ListBranches`, and `IrStage::AsOf`, and multi-OS GitHub Actions CI has not yet been run on `p3/m14-temporal-branches`).

## 1. Frozen Revisions & Governance State

- **VartaDB (`p3/m14-temporal-branches`):** `d0ad8bb` (preceded by `a2db27e` ADR-0019 + checklist, `1dbce93` M14-A, `e07d531` M14-B/C, `24664e5` M14-D, `8c57c0a` M14 tests/bench)
- **Accepted M15 Baseline (`phase-3-dev`):** `cab81fe6a3cff867db7e86a524c6b8261900fb37` (docs `d6f3c8cf190754f0ec55117c4be76521f31868cf`)
- **VartaDB-Connector (`p3/m15-connector-ssi`):** `b9d27d02871976a3f15dfe9687d92d06082b2447`
- **VartaDB-Studio (`p3/m15-studio-ssi`):** `4d8ddcb9d76148108244990b94b361eaebb99bc8`
- **Immutable Release Tag:** `v0.2.0-alpha.1` (untouched)
- **Workspace Version:** `0.2.0-dev`
- **Independent Human Reviewer:** `PENDING`
- **SQLC01:** `UNRESOLVED_NORMATIVE_ACCESS`

## 2. Implemented Scope (`M14-A` through `M14-D`)

Per [ADR-0019](adr/0019-temporal-snapshots-and-cow-branches.md) and [M14 Architecture Review Checklist](p3/M14_ARCHITECTURE_REVIEW_CHECKLIST.md), **branch merging is explicitly excluded** from M14 (`diff_branch` provides read-only diff and parent-conflict inspection only):

1. **M14-A (Temporal Snapshots & Retention):**
   - `TxnConfig::temporal_retention_seqs`, `begin_as_of_seq`, `begin_as_of_timestamp_ns`, `pin_temporal_seq`, `unpin_temporal`, `read_only` write guards (`insert`/`update`/`delete`), `MvccChain::has_version_at`, and MVCC GC retention pinning (`crates/varta-txn/src/coordinator.rs`, `crates/varta-txn/src/mvcc.rs`).
2. **M14-B & M14-C (CoW Branches, Overlay Isolation, Quotas, WAL & Diff):**
   - `StorageOp::{CreateBranch, DropBranch, BranchPutRecord, BranchDeleteRecord}` in `crates/varta-storage/src/journal.rs`.
   - `BranchMeta`, `BranchDiffEntry`, `create_branch` (with parent validation & `max_branches`), `drop_branch` (rejecting `main` and parents with active children), `list_branches`, `diff_branch`, `begin_on_branch`, overlay reads (`get`, `scan`, `index_range_scan_limit`), `max_branch_bytes` enforcement, branch `base_seq` GC pinning, and per-branch SSI scoping (`ssi_scope_coll` across reads, `write_keys`, `collect_ssi_write_keys`, and FK checks) in `crates/varta-txn/src/coordinator.rs`.
   - Durable WAL persistence (skipping `main` CDC for experimental branches), encrypted WAL replay, RBAC enforcement, and `branch_create` / `branch_drop` audit events in `crates/varta-core/src/lib.rs`.
3. **M14-D (SQL, VartaQL, Shared IR & Core Query Parity):**
   - `AsOfSpec`, `IrStage::AsOf`, `IrStatement::{CreateBranch, DropBranch, ListBranches}` in `crates/varta-ir/src/lib.rs`.
   - SQL `CREATE BRANCH <name> [FROM <parent>]`, `DROP BRANCH <name>`, `SHOW BRANCHES`, `SELECT ... FROM <table> AS OF SYSTEM TIME <seq>` in `crates/varta-sql/src/lib.rs`.
   - VartaQL `.as_of(<seq>)` pipeline stage, parser, and formatter in `crates/varta-vql/src/`.
   - `Session::query_with_language` / `Session::query_on_branch` routing in `crates/varta-core/src/lib.rs`.

## 3. Qualification Results

| Check / Suite | Command / Target | Result | Notes |
|---|---|---|---|
| Formatting | `cargo fmt --all -- --check` | **PASS** | Clean |
| Clippy | `cargo clippy --workspace --all-targets --all-features -- -D warnings` | **PASS** | `#![forbid(unsafe_code)]` preserved |
| M14 Qualification Suite | `cargo test -p varta-core --test m14_temporal_branches` | **PASS (12/12)** | Create/drop/child-guard, snapshot & sibling isolation, concurrent branch writes, FK & secondary index, RBAC & historical `AS OF` masking, MVCC pin + GC after drop, `max_branches`/`max_branch_bytes` quotas, SSI `40001` write-skew on branch, encrypted WAL crash recovery, audit & main CDC isolation, SQL/VartaQL parity, `diff_branch` conflict detection |
| Workspace (`--all-features`) | `cargo test --workspace --all-features --lib --tests --bins` | **PASS** | All workspace crates and integration tests pass |
| Workspace (`--no-default-features`) | `cargo test --workspace --no-default-features --lib --tests --bins` | **PASS** | All workspace crates and integration tests pass |
| Release Build | `cargo build --workspace --release` | **PASS** | Clean release build |
| VARF Unit + Self-Test + Suites | `unittest discover`, `varf.py self-test`, `smoke` (disk, seed 42), `correctness` (disk, seed 42), `verify-manifest` | **PASS** | `3/3` VARF unit tests + VF-030/VF-032 canaries + manifest verification pass |
| Governance Validation | `python3 scripts/validate_governance.py --ci` | **PASS** | Clean |
| VartaDB-Studio Compatibility | `cargo test --manifest-path /Users/daniel/DEV/VartaDB-Studio/Cargo.toml --workspace` | **NEEDS UPDATE** | `crates/studio-server/src/query_builder.rs` (`4d8ddcb`) has exhaustive matches on `IrStatement` and `IrStage` missing `CreateBranch`, `DropBranch`, `ListBranches`, and `IrStage::AsOf` |
| Multi-OS GitHub Actions CI | `VartaDB CI` (`ci.yml`) | **NOT RUN** | `ci.yml` triggers on `[main, phase-2.5-validation, phase-2.6-validation, phase-3-dev]`, not `p3/**` |

## 4. M14 CoW Branch Amplification Benchmark (`m14_branch_bench`, `--release`)

Measured on `aarch64-apple-darwin` with 2,000 seeded rows (~256B payload) + 50 CoW updates per branch, executing 500 reads + 500 updates on `main`:

- Base RSS: `31,888 KiB`
- `0` branches: `51,575.6 ops/s` | RSS `33,440 KiB` (`+1,552 KiB`)
- `1` branch: `52,700.8 ops/s` | RSS `35,072 KiB` (`+3,184 KiB`)
- `4` branches: `53,378.3 ops/s` | RSS `36,896 KiB` (`+5,008 KiB`)
- `16` branches: `51,335.5 ops/s` | RSS `40,016 KiB` (`+8,128 KiB`, ~411 KiB/branch delta from 0 branches)
- Post-drop `gc_versions()`: `reclaimed_versions=2000`, RSS `40,064 KiB`

## 5. Gate Decision & Next Authorized Actions

- **Gate Status:** `CONDITIONAL_GO` at `PHASE_3_M14_IMPLEMENTATION_QUALIFICATION_GATE`.
- **Remaining Conditions Before Merging `p3/m14-temporal-branches` into `phase-3-dev`:**
  1. Update `VartaDB-Studio` (`crates/studio-server/src/query_builder.rs`) to handle the new `varta-ir` variants (`CreateBranch`, `DropBranch`, `ListBranches`, `IrStage::AsOf`).
  2. Trigger multi-OS GitHub Actions CI (`VartaDB CI`) upon owner-approved merge/PR to `phase-3-dev`.
