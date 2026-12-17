# ADR-0025: M16-B Multi-Raft Architecture (Proposal)

- **Status:** `PROPOSED` (`PLAN_AND_DRAFT` — documentation-only; **NO M16-B production code authorized**)
- **Date:** 2026-12-17
- **Deciders:** VartaDB Architecture & Owner Review (requires `M16-A` owner acceptance and independent review before implementation)
- **Governing Baselines:**
  - [ADR-0024: M16 Single-Backend Raft-rs Consensus Architecture](0024-m16-raft-rs-consensus-architecture.md) (`vartadb/raft-rs@b0ab5ee` / `tikv/raft-rs@b7a2521`)
  - [ADR-0012: FMC Shared-Nothing Consensus Topology](0012-fmc-shared-nothing-consensus-topology.md) (`2/2/1` multi-site HA)
  - [ADR-0005: Encryption](0005-encryption.md) & [ADR-0007: Enterprise Security & Tenancy](0007-enterprise-security-and-tenancy.md)
  - [M16_B_MULTI_RAFT_ARCHITECTURE_PACKAGE.md](../p3/M16_B_MULTI_RAFT_ARCHITECTURE_PACKAGE.md) (normative `M16-B` technical architecture)
  - [M16_DISTRIBUTED_QUALIFICATION_PLAN.md](../p3/M16_DISTRIBUTED_QUALIFICATION_PLAN.md)
- **Preserved Governance:** `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`.

---

## 1. Context & Problem Statement

`M16-A` establishes VartaDB's single-group consensus foundation using `Raft-rs` (`RawNode<S>` + `Ready`/`LightReady` actor loop) behind `VartaConsensus`. To scale beyond a single consensus group—supporting independent tenant/database/shard groups alongside a replicated cluster Metadata Group—VartaDB needs a **Multi-Raft** architecture (`M16-B`) that hosts many `RawNode` groups per node without:
1. Spawning unbounded OS threads (`1 thread/group`) or `O(G * N)` mTLS connections;
2. Allowing a hot data group or snapshot storm to starve other groups or the Metadata Group;
3. Violating `M16-A`'s `Ready`/`LightReady` `fsync` ordering, `#![forbid(unsafe_code)]`, or non-blocking Tokio reactor invariants; or
4. Conflating Multi-Raft replication with cross-shard distributed atomic commit (`M16-C` / `FMC06`).

---

## 2. Proposed Architecture Decisions

### 2.1 Sharded `RawNode` Group Scheduling (No `Arc<Mutex<RawNode>>`)
- Host groups across a **bounded, fixed-size pool of scheduler shards** (`N_sched` tasks/workers, e.g., `<= num_cpus`), each exclusively owning its assigned `RawNode<EncryptedRaftStorage>` instances.
- Preserve `M16-A` strict `Ready`/`LightReady` persistence ordering per group: `entries` + `HardState` + `snapshot` are `fsync`ed on a dedicated bounded blocking I/O pool (`spawn_blocking` / storage worker) **before** `RawNode::advance(ready)` and **before** dispatching `persisted_messages`; `applied_index` is persisted sequentially **before** `RawNode::advance_apply()`.
- Support tick coalescing and idle-group hibernation so quiescent groups do not generate `O(G)` heartbeat/tick storms.

### 2.2 Two-Level Fairness, Backpressure & Per-Group Quotas
- Enforce **weighted fair round-robin scheduling** per scheduler shard with a **priority lane** for Metadata Group (`group_id = 0`), heartbeats, votes, `ConfChange`, and `ReadIndex` control traffic.
- Enforce **two-level bounded budgets**:
  - Node-global `MultiRaftBudgets` (total in-flight proposals, bytes, pending `Ready` bytes, outbound transport queue).
  - Per-group `ConsensusBudgets` (proposal count/bytes, WAL compaction threshold, dedup table cap, apply batch size, tenant quota binding).
- Exceeding either budget fails closed immediately (`ErrorCode::ResourceLimit`) rather than buffering unboundedly.

### 2.3 Shared Multiplexed mTLS Transport & Authenticated Routing
- Maintain **one multiplexed `tokio-rustls` mTLS (`WebPkiClientVerifier`) connection pool per peer `node_id`** shared across all Raft groups.
- Every frame carries an authenticated routing envelope `(cluster_id, group_id, from_node_id, to_node_id, epoch, payload_len)` validated against the verified mTLS peer identity, cluster ID, and group membership **before** bounded protobuf decode and `RawNode::step()`.
- Separate control/heartbeat framing from bulk `InstallSnapshot` chunking so snapshot transfers cannot head-of-line block other groups.

### 2.4 Authoritative Metadata Group (`group_id = 0`)
- Designate **Raft Group `0`** as the replicated control-plane Metadata Group (3 voters default, or 5 `2/2/1` voters in FMC profile) owning:
  - `NodeRegistry` (node IDs, mTLS identities, endpoints, failure domains/sites);
  - `GroupDirectory` (`group_id`, shard/db/tenant scope, `ConfState`, `placement_epoch`);
  - Stale-route fencing (`EpochMismatch` triggers `ReadIndex` refresh on Group `0`).

### 2.5 Group-Scoped Failure Isolation & Snapshot Scheduling
- Isolate per-group encrypted storage under `groups/<group_id>/{raft_meta.enc, raft_wal.enc, raft_snap.enc}` with domain-separated AAD (`cluster_id || group_id || node_id || kind`).
- A single group's `CorruptData` or `ConfState` fault transitions **only that group** to `Faulted` (fail-closed) without taking down healthy groups; node-wide `ENOSPC` or root-key failure fails closed node-wide.
- Bound snapshot concurrency and bandwidth globally (`max_concurrent_snapshots_sending/receiving`, `max_snapshot_bytes_per_sec`) with jittered compaction triggers.

### 2.6 Explicit `M16-B` vs. `M16-C` / `M16-D` Boundary
- **`M16-B` is single-group-atomic only.** Multi-Raft provides independent replicated shard/database/tenant groups and Metadata Group `0`.
- Cross-group atomic transactions (`2PC` coordinator logs, `FMC06`), distributed SSI (`M16-D`), automatic online shard splitting/merging, and distributed `TD02`/`TD03` (`M16-E`) remain **excluded and fail closed** (`UnsupportedFeature`) until their respective gated milestones.

---

## 3. Consequences & Prerequisites

1. **Prerequisites:** `M16-A` owner acceptance and merge to `phase-3-dev` must complete before any `M16-B` code is authorized.
2. **Safety & Governance:** `#![forbid(unsafe_code)]`, single `Raft-rs` production backend (`ADR-0024`), `ADR-0016` audit chaining, and `ADR-0017` committed-only CDC remain mandatory per group.
3. **Qualification:** Must pass deterministic simulation (`sim`), 5-node `2/2/1` multi-process fault injection (`cluster`), noisy-neighbor fairness benchmarks, snapshot-storm tests, and per-group `elle` `:strict-serializable` verification.
