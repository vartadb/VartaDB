# ADR-0019: Temporal System-Time Snapshots (`as_of`) & Copy-on-Write Branches (`M14`)

- **Status:** `ACCEPTED` *(Approved under Owner Decision M14 Architecture Review; branch merging excluded per Section 3 — `M14-C` provides deterministic diff & conflict check only.)*
- **Milestone:** `M14` (`P3C` — prerequisite for `TD03` `VartaUndo`, `M16` Consensus, `AI01` `VartaSim`, `AI02` `VartaAgent`)
- **Crates Affected:** `varta-txn`, `varta-storage`, `varta-catalog`, `varta-core`, `varta-ir`, `varta-sql`, `varta-vql`

## 1. Decision
1. **Temporal System-Time (`as_of`):** Extend MVCC version retention with configurable `temporal_retention_horizon` + snapshot pins so `AS OF SYSTEM TIME` / `.as_of(seq_or_ts)` queries read historical versions deterministically without mutating active state.
2. **Copy-on-Write (CoW) Branches:** Represent branches as lightweight `(parent_branch, base_commit_seq, overlay_mvcc_delta)` overlays with bounded `max_branches` and `max_branch_bytes` quotas.
3. **Merge & Conflict Rules:** Branch merge validates base-sequence drift, write-write conflicts, `ADR-0015` FK invariants, and `ADR-0018` `Serializable` checks atomically at commit.
4. **MVCC GC Integration:** `Engine::gc_versions()` preserves versions pinned by active temporal horizons and live branches, failing closed with `ErrorCode::ResourceLimit` if branch quotas are exceeded.

## 2. Implementation Stages & Acceptance Criteria
- `M14-A`: `TemporalRetentionPolicy` + `as_of` read path (`varta-txn` / `varta-core`).
- `M14-B`: CoW branch create/list/drop + quota enforcement.
- `M14-C`: Deterministic branch diff & conflict detection + WAL/encrypted reopen (no branch merge mutation).
- `M14-D`: `varta-ir` / SQL / VartaQL syntax + `VARF` temporal/branch crash-recovery suites.
