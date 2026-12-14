# M14 Architecture Review Checklist (`ADR-0019` vs PRD V6)

**Branch:** `p3/m14-temporal-branches`  
**Prerequisite Baseline:** `M15` (`cab81fe6a3cff867db7e86a524c6b8261900fb37` — `M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`)  
**Scope Boundary:** `M14-A..D` (`as_of` temporal snapshots, CoW branches, bounded quotas, deterministic diff/conflict detection). Branch merging is **excluded** per Section 3.

## 14-Point Mandatory Architecture Checklist

| # | Architecture Area | Design & Invariant Verification | Status |
| --- | --- | --- | --- |
| 1 | **Atomic branch creation** | `create_branch(name, parent)` acquires `TxnCoordinator.inner` lock, validates `parent` & quotas, captures `base_seq = latest_seq` (or parent's `latest_seq`), persists WAL `CreateBranch` frame before returning | `VERIFIED_IN_DESIGN` |
| 2 | **Snapshot & branch visibility** | `as_of(seq_or_ts)` reads immutable `CommitSeq <= latest_seq` (`>= min_retained_seq`); branch reads overlay `branch_stores[b]` first (honoring tombstones), falling back to `parent@base_seq` | `VERIFIED_IN_DESIGN` |
| 3 | **Branch isolation** | Writes on branch `b` mutate only `branch_stores[b]` overlay and never leak to `main` or sibling branches | `VERIFIED_IN_DESIGN` |
| 4 | **Storage sharing / CoW semantics** | Zero data copy on branch creation; base records at `<= base_seq` are shared via read fallback to parent/main | `VERIFIED_IN_DESIGN` |
| 5 | **MVCC retention & branch ref tracking** | `gc_versions()` computes `safe_gc_seq = min(active_snapshots, min_branch_base_seq, min_temporal_pin, latest_seq - max_retained_seqs)` so pinned history is never reclaimed prematurely | `VERIFIED_IN_DESIGN` |
| 6 | **Safe reclamation after branch deletion** | `drop_branch(name)` rejects `"main"` & branches with active children, removes `branch_stores[name]` + `branches[name]`, and unpins `base_seq` for immediate `gc_versions()` reclamation | `VERIFIED_IN_DESIGN` |
| 7 | **SSI compatibility (`ADR-0018`)** | Branch transactions run through `SsiTracker` (branch-scoped keys `(branch, coll, id)` / `(branch, coll, field, key)`), preserving write-skew, phantom, and `40001` guarantees | `VERIFIED_IN_DESIGN` |
| 8 | **Catalog & index consistency** | Overlay `MvccStore` maintains per-branch single & composite indexes (`index_range_scan_limit`, `composite_index_point_lookup`) and unique/FK checks against overlay + parent@`base_seq` | `VERIFIED_IN_DESIGN` |
| 9 | **RBAC, tenant isolation & masking** | Every `as_of` and branch query passes through `authorize_ir_and_acquire_tenant`; historical reads enforce current RBAC & `RowFieldPolicy` masking (non-enumerating `FORBIDDEN`) | `VERIFIED_IN_DESIGN` |
| 10 | **Audit & CDC semantics** | `ChainedAuditLog` records `branch_create`/`branch_drop` security/DDL events; `main` CDC stream remains isolated from experimental branch mutations unless explicitly scoped | `VERIFIED_IN_DESIGN` |
| 11 | **Resource quotas** | `max_branches` and `max_branch_bytes` fail closed with `ErrorCode::ResourceLimit`; never silently evict active branches | `VERIFIED_IN_DESIGN` |
| 12 | **Crash recovery** | Encrypted WAL (`WalRecord`) & checkpoint snapshots persist `CreateBranch`, `DropBranch`, branch-tagged `WalMutation`, and `seq_timestamps` | `VERIFIED_IN_DESIGN` |
| 13 | **Backup & restore compatibility** | Online `backup` & `restore_pitr` snapshot consistent `branches` + `branch_stores` + `seq_timestamps` state | `VERIFIED_IN_DESIGN` |
| 14 | **Concurrent branch operations** | Coordinator lock + per-txn MVCC snapshots + SSI prevent races between concurrent `create_branch`, `drop_branch`, branch DML, and `gc_versions` | `VERIFIED_IN_DESIGN` |

## Ambiguities & Residual Risks Documented
- **Branch Merging:** Excluded from M14 implementation scope per Section 3; `M14-C` provides read-only deterministic `diff_branch` & conflict detection.
- **Temporal Retention vs Disk/RSS:** Long-lived branches or large `max_retained_seqs` pin MVCC versions; bounded by `max_branches`, `max_branch_bytes`, and `max_retained_seqs` (`ErrorCode::ResourceLimit` on exhaustion).
