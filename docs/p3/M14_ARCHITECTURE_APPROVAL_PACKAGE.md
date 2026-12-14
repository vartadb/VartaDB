# M14 Architecture Approval Package (`ADR-0019` — Temporal Snapshots & CoW Branches)

- **Status:** `PROPOSED` (`PHASE_3_M14_ARCHITECTURE_APPROVAL_GATE` — NO `M14` production code implemented)
- **Prerequisite Baseline:** `M15` (`cab81fe6a3cff867db7e86a524c6b8261900fb37`), `S01–S12`
- **Governing ADR:** [ADR-0019: Temporal System-Time Snapshots (`as_of`) & Copy-on-Write Branches](../adr/0019-temporal-snapshots-and-cow-branches.md)

---

## 1. M14 Requirement Inventory (PRD V6 & `IMPLEMENTATION_PLAN.md`)
- **M14.1 Temporal System-Time Snapshots (`as_of`):** Deterministic read-only point-in-time queries by `CommitSeq` or RFC 3339 timestamp (`AS OF SYSTEM TIME` in SQL / `.as_of(...)` in VartaQL), preserving provenance and schema-at-time visibility.
- **M14.2 Copy-on-Write (CoW) Branches:** Instant lightweight branch creation from `(parent_branch, base_commit_seq)` without copying base collections, isolating branch writes in an overlay MVCC delta.
- **M14.3 Bounded Quotas & GC Pinning:** Configurable `temporal_retention_horizon`, `max_branches`, and `max_branch_bytes`, failing closed with `ErrorCode::ResourceLimit` on quota exhaustion while pinning live branch base sequences against `Engine::gc_versions()`.
- **M14.4 Merge & Conflict Rules:** Atomic branch diff and merge validating base-sequence drift, write-write conflicts, `ADR-0015` FK referential integrity, and `ADR-0018` `Serializable` invariants.

## 2. Architecture & Component Design
- **`varta-txn` (`mvcc.rs`, `coordinator.rs`):** Add `BranchId` (`main` default) + `BranchState { parent_branch, base_seq, overlay_store, delta_bytes }` and `CommitSeq -> timestamp_ns` monotonic mapping in `MvccStore`; extend `visible_at` to walk `overlay_store -> parent -> main@base_seq`.
- **`varta-storage`:** Persist branch metadata (`CreateBranch`, `DropBranch`, `MergeBranch`) and branch-scoped `WalMutation` frames in encrypted WAL + checkpoint snapshots.
- **`varta-catalog`:** Store per-branch schema evolution epochs so `as_of` and branch queries bind against the exact schema visible at `base_seq` / `as_of_seq`.
- **`varta-ir` / `varta-sql` / `varta-vql`:** Extend `IrQuery` with `as_of: Option<AsOfSpec>` and `branch: Option<String>`, plus branch DDL/management statements (`CREATE BRANCH`, `DROP BRANCH`, `MERGE BRANCH`).
- **`varta-core`:** Route branch/temporal queries through the single `authorize_ir_and_acquire_tenant` choke point and `Session::begin_with_isolation`.

## 3. Dependency Graph
- **Upstream Prerequisites:** `S01–S12` (`VERIFIED`), `M15` (`cab81fe` — SSI & precise index/point tracking).
- **Downstream Consumers Unlocked by M14:** `TD03` (`VartaUndo`), `M16` (Consensus Replication), `AI01` (`VartaSim`), `AI02` (`VartaAgent`), `AI05` (`Policy & Schema Simulation`).

## 4. Compatibility with M15
- `IsolationLevel::Serializable` (`ADR-0018`) operates per-branch and across branch merges: branch merge runs `SsiTracker::validate_before_wal` against concurrent main/parent transactions and `ADR-0015` FK validation at commit.
- `as_of` historical reads are strictly read-only at a fixed `CommitSeq <= latest_seq`; they never mutate state and respect `M15` snapshot-pinning invariants (`active_snapshots` / `temporal_pins` min-seq).

## 5. Security & Correctness Model
- Preserve `#![forbid(unsafe_code)]`, tenant isolation, RBAC, and `RowFieldPolicy` masking on all `as_of` and branch reads/diffs/merges.
- Historical `as_of` reads must never bypass current RBAC/masking policies or expose deleted/masked fields to unauthorized principals; `ChainedAuditLog` records branch create/drop/merge events.
- Fail closed (`ErrorCode::ResourceLimit`) if `max_branches` or `max_branch_bytes` is reached — never silently evict an active branch or unpinned temporal horizon.

## 6. Resource & Performance Implications
- Pure `main` branch reads/writes add zero overlay indirection when `branches.len() == 1` (`main` only), preserving the `57,971.7 ops/s` YCSB-B Memory baseline.
- Temporal retention horizon bounds MVCC version-chain memory growth; `Engine::gc_versions()` reclaims versions older than `min(active_snapshots, min_branch_base_seq, now - temporal_retention_horizon)`.

## 7. Implementation Stages
1. **`M14-A`:** `CommitSeq` timestamp index, `TemporalRetentionPolicy`, `as_of` read path, and GC pin integration (`varta-txn`, `varta-core`).
2. **`M14-B`:** CoW `BranchState` overlay, `create_branch` / `drop_branch`, bounded `max_branches` / `max_branch_bytes` quotas, and encrypted WAL/checkpoint persistence.
3. **`M14-C`:** Deterministic branch diff, atomic merge with `ADR-0015` FK + `ADR-0018` SSI validation, and crash-recovery tests.
4. **`M14-D`:** Shared `varta-ir` / SQL / VartaQL syntax, `EXPLAIN`, HTTP/CLI branch endpoints, and `VARF` temporal/branch qualification suite.

## 8. VARF Qualification Matrix
- New `VARF` suites: `temporal_as_of_determinism`, `cow_branch_isolation_and_quotas`, `branch_merge_ssi_and_fk_conflicts`, `branch_wal_crash_recovery_and_encrypted_reopen`, plus full regression of existing `smoke`, `correctness`, and `M15` suites.

## 9. Acceptance Criteria
- Zero cross-branch data leakage or RBAC/masking bypass across `as_of` and CoW branches.
- Branch merge rejects stale/conflicting writes (`40001` / `Conflict`) and FK violations atomically.
- Encrypted WAL replay & checkpoint reopen restore all branches and `as_of` horizons identically.
- `cargo fmt`, `clippy -D warnings`, `--all-features`, `--no-default-features`, `--release`, `VARF`, and `validate_governance.py --ci` pass with zero `unsafe`.

## 10. Connector & Studio Impact
- **VartaDB-Connector:** Add optional `branch` / `as_of` request headers/parameters and `/v1/capabilities` flags (`temporal_as_of`, `cow_branches`), preserving Phase 2.6 & M15 backward compatibility.
- **VartaDB-Studio:** Add branch switcher, `as_of` time-travel query selector, and branch diff/merge preview UI gated by `/v1/capabilities`.

## 11. Risk & Rollback Plan
- **Risks:** Unbounded MVCC version retention if a branch is abandoned; schema-evolution mismatch across branch merge.
- **Mitigation & Rollback:** Strict `max_branches` / `max_branch_bytes` quotas + TTL/explicit drop; schema-epoch conflict check at merge; `M14` developed on isolated `p3/m14-temporal-branches` branch without touching `main` or `v0.2.0-alpha.1`.

## 12. Proposed Owner Decisions (`PHASE_3_M14_ARCHITECTURE_APPROVAL_GATE`)
1. Accept `M15` final evidence (`cab81fe` 3,600s SSI soak + native macOS CI + `KL-02 = TARGET_MET`) as **`M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`**.
2. Approve **`ADR-0019`** and authorize **`M14-A`..`M14-D`** implementation on isolated feature branch `p3/m14-temporal-branches`.
