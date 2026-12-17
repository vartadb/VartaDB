# M16-B Multi-Raft Architecture Package

**Document:** `M16B-ARCH-001`  
**Status:** `PROPOSED` (Documentation-Only Architecture Package — **NO M16-B production code authorized**)  
**Date:** 2026-12-17  
**Gate:** `PHASE_3_M16_B_ARCHITECTURE_APPROVAL_GATE` (gated on `M16-A` owner acceptance)  
**Governing ADR:** [ADR-0025: M16-B Multi-Raft Architecture](../adr/0025-m16-b-multi-raft-architecture.md)  
**Related Specifications:**
- [ADR-0024: M16 Single-Backend Raft-rs Consensus Architecture](../adr/0024-m16-raft-rs-consensus-architecture.md)
- [ADR-0012: FMC Shared-Nothing Consensus Topology](../adr/0012-fmc-shared-nothing-consensus-topology.md)
- [ADR-0005: Encryption](../adr/0005-encryption.md) & [ADR-0007: Enterprise Security & Tenancy](../adr/0007-enterprise-security-and-tenancy.md)
- [M16_DISTRIBUTED_QUALIFICATION_PLAN.md](M16_DISTRIBUTED_QUALIFICATION_PLAN.md)

> [!IMPORTANT]
> **Preserved Baseline Governance:** `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`, `#![forbid(unsafe_code)]`.  
> **Scope Boundary:** This package defines the normative architecture for **M16-B (Multi-Raft)** only. Cross-shard `2PC` (`M16-C` / `FMC06`), distributed SSI (`M16-D`), distributed `TD02`/`TD03` (`M16-E`), and automatic online shard splitting/merging remain **excluded**.

---

## 1. `RawNode` Group Scheduling

Hosting `G` Raft groups (`10s–1,000s`) per node on `vartadb/raft-rs@b0ab5ee` requires bounded concurrency without violating `RawNode<S>` single-owner confinement or Tokio's non-blocking reactor rule.

1. **Sharded Scheduler Pool (No `Arc<Mutex<RawNode>>`):**
   - Groups are deterministically assigned (`group_id % N_sched` or weighted shard assignment) to a fixed pool of `N_sched` scheduler actors (`<= num_cpus`).
   - Each scheduler actor exclusively owns the `RawNode<EncryptedRaftStorage>` instances in its shard; no cross-thread mutexes wrap `RawNode`.
2. **Batched `Ready` / `LightReady` Cycle with Strict `fsync` Ordering:**
   - On each event batch (ticks, inbound RPCs, client proposals, `ReadIndex`, `ConfChange`), the scheduler collects `has_ready()` groups and batches persistence tasks onto a bounded blocking storage I/O pool (`spawn_blocking` / dedicated I/O workers).
   - **Per-Group Ordering Invariant (Preserved from `ADR-0024`):**
     - `Ready::entries()`, `Ready::hs()`, and `Ready::snapshot()` MUST be `fsync`ed before calling `RawNode::advance(ready)` and before dispatching `Ready::persisted_messages()`.
     - State machine application is sequential per group; `applied_index` MUST be durably persisted before `RawNode::advance_apply()`.
3. **Tick Coalescing & Quiescent Hibernation:**
   - A single monotonic tick source drives all groups on a scheduler shard.
   - Idle groups with no pending proposals, no unacknowledged entries, and stable leadership enter a coalesced/hibernated tick cadence (or wake immediately on inbound RPC / local proposal), preventing `O(G)` CPU/network wakeups when the cluster is quiet.

---

## 2. Fairness & Backpressure

1. **Weighted Fair Round-Robin Scheduling:**
   - Each scheduler shard processes active groups in weighted round-robin quanta (`max_ops_per_quantum`, `max_bytes_per_quantum`) so a single hot group cannot monopolize the shard actor or storage I/O pool.
2. **Control-Plane Priority Lane:**
   - **Metadata Group (`group_id = 0`)**, Raft heartbeats/votes (`MsgHeartbeat`, `MsgRequestVote`, `MsgRequestPreVote`), `ConfChange`, and `ReadIndex` barriers are dispatched ahead of bulk data `propose()` batches.
3. **Two-Level Bounded Admission Control:**
   - **Node-Global `MultiRaftBudgets`:** Caps total in-flight proposals, total in-flight bytes, total pending `Ready` WAL bytes, and total outbound transport queue bytes across all groups on the node.
   - **Per-Group `ConsensusBudgets`:** Caps per-group `max_in_flight_proposals`, `max_in_flight_bytes`, `max_pending_messages`, and `max_apply_batch_entries`.
   - **Fail-Closed Rejection:** When either budget is exhausted, new client proposals immediately return `ErrorCode::ResourceLimit` (with retryable backpressure hint) rather than growing queues unboundedly.

---

## 3. Per-Group Resource Quotas

| Resource | Per-Group Quota | Enforcement Boundary |
|---|---|---|
| **In-flight Proposals** | `max_in_flight_proposals`, `max_in_flight_bytes` | `MultiRaftRouter::propose` before actor enqueue |
| **WAL & Snapshot Disk** | `wal_compaction_bytes`, `max_wal_retained_bytes` | `EncryptedRaftStorage` + snapshot scheduler |
| **Idempotency Dedup Table** | `max_dedup_entries` + TTL/index window | Replicated state machine (included in snapshots) |
| **Apply Batch** | `max_apply_batch_entries`, `max_apply_batch_bytes` | Sequential group applier |
| **Outbound RPC Queue** | `max_peer_group_queue_bytes` | Shared transport mux (drops/backpressures excess) |
| **Tenant Quota Binding** | Maps `tenant_id` (`ADR-0007`) -> group count & storage/concurrency caps | `TenantRegistry` + `GroupDirectory` |

---

## 4. Shared mTLS Transport & Authenticated Routing

1. **Multiplexed Peer Connection Pool:**
   - One `tokio-rustls` mTLS (`WebPkiClientVerifier`) connection pool per peer `node_id` is shared across all `G` groups, avoiding `O(G * N)` TLS handshakes and file-descriptor exhaustion.
2. **Authenticated Frame Envelope:**
   - Wire header: `(magic, proto_version, cluster_id, group_id, from_node_id, to_node_id, placement_epoch, msg_class, payload_len, payload)`.
   - `msg_class` separates `Control` (heartbeats/votes/`ReadIndex`), `Replication` (`AppendEntries`), and `SnapshotChunk` (`InstallSnapshot`).
3. **Fail-Closed Validation Before `RawNode::step()`:**
   - Frame size is checked against `max_frame_bytes` before allocation/protobuf decode.
   - Verified mTLS peer certificate identity (`SAN`/`CN`) MUST match `from_node_id`.
   - `cluster_id` mismatch, unknown `group_id`, or `from_node_id` outside the group's `ConfState` is rejected, counted in metrics, and audited (`ADR-0016`) without touching `RawNode::step()`.
4. **Anti-Head-of-Line Blocking:**
   - `Control` frames preempt `Replication` and `SnapshotChunk` frames on the shared peer writer task.

---

## 5. Metadata Group (`group_id = 0`)

- **Role:** Raft Group `0` is the cluster's single authoritative control-plane consensus group (3 voters default, or 5 `2/2/1` voters under `ADR-0012`).
- **Replicated State:**
  - `NodeRegistry`: `node_id -> { addresses, site_domain, mTLS_identity, status }`.
  - `GroupDirectory`: `group_id -> { scope (db/tenant/shard), voters, learners, placement_epoch, lifecycle_state }`.
  - `ClusterEpoch`: monotonic `u64` incremented on topology/placement changes.
- **Stale-Route Fencing:**
  - Routers cache `GroupDirectory` entries tagged with `placement_epoch`.
  - Data nodes validate `request.placement_epoch == local.placement_epoch`; mismatches return `ErrorCode::EpochMismatch` (or `NotLeader` with leader hint), forcing the router to refresh via linearizable `ReadIndex` on Group `0`.

---

## 6. Failure Isolation

1. **Per-Group Storage & Crypto Domain Isolation:**
   - Each group stores state in an isolated directory `groups/<group_id>/{raft_meta.enc, raft_wal.enc, raft_snap.enc}` with `XChaCha20-Poly1305` AAD bound to `(cluster_id, group_id, node_id, file_kind)`.
   - **CRC32** on WAL frames is strictly accidental-corruption detection, never cryptographic authentication.
2. **Containment:**
   - A corrupted segment, `ConfState` invariant violation, or state-machine error in group `k` transitions **only group `k`** to `GroupState::Faulted` (halting writes and `ReadIndex` for group `k`), leaving healthy groups operational.
   - Node-wide `ENOSPC`, root-key/KMS failure, or Metadata Group `0` fatal corruption fails closed node-wide.
3. **Audit & CDC Preservation:**
   - `ADR-0016` (`ChainedAuditLog`) and `ADR-0017` (`CdcStore`, committed-only events) remain intact per group across leader failover and snapshot install.

---

## 7. Snapshot Scheduling

1. **Global Concurrency & Bandwidth Caps:**
   - `max_concurrent_snapshots_sending` (e.g., `2`) and `max_concurrent_snapshots_receiving` (e.g., `2`) semaphores plus a token-bucket rate limiter (`max_snapshot_bytes_per_sec`) prevent snapshot rebuilds from starving active OLTP groups.
2. **Jittered Compaction:**
   - Per-group WAL compaction triggers (`wal_bytes_threshold`, `wal_entries_threshold`) include deterministic per-group jitter to avoid synchronized cluster-wide snapshot storms.
3. **Atomic Install:**
   - Snapshot chunks are bounded (`max_snapshot_chunk_bytes`), AEAD-verified, written to a temp file, `fsync`ed, and atomically renamed (`temp -> fsync -> rename`) before `RawNode::advance()`.

---

## 8. Node & Group Lifecycle

- **Node Join / Restart:** Node boots local root key + mTLS identity, recovers Group `0` first, reconciles `GroupDirectory`, and recovers assigned data groups (`applied_index` + dedup table).
- **Group Creation & Deletion:** Driven via Group `0` `propose()`. Deleted groups record a persistent tombstone `(group_id, final_epoch)` so delayed RPCs or restarted stale peers cannot resurrect the group.
- **Membership Changes:** Executed per group via serialized `ConfChange` / `ConfChangeV2` (joint consensus), adding new members as `Learner` until caught up before voter promotion, and supporting `transfer_leader()` for graceful node drain.
- **Excluded from `M16-B`:** Automatic online shard split/merge and cross-group `2PC` (`M16-C` / `FMC06`).

---

## 9. Engine Integration Boundaries

```text
varta-server / varta-core (query routing, RBAC, tenant context, SQL/VartaQL/VartaIR)
       │
       ├──► MultiRaftRouter (Group 0 metadata cache + epoch fencing + single-group routing)
       │         │
       │         └──► varta-consensus (MultiRaftManager, Sharded RawNode Pool, Shared mTLS Transport)
       │                   │
       │                   └──► varta-storage (EncryptedRaftStorage, DiskJournal, AeadCipher, fsync)
       └──► varta-txn (M15 SSI, TD02 VartaRules, TD03 VartaUndo — single-group scope in M16-B)
```

- **Hard Boundary:** Raft (including Multi-Raft) is **NOT** distributed atomic commit (`FMC06`). Any transaction spanning multiple Raft groups MUST fail closed with `ErrorCode::UnsupportedFeature` until `M16-C` (`2PC` over replicated coordinator logs) and `M16-D` (distributed SSI) are approved and qualified.

---

## 10. Multi-Raft Deterministic & Fault-Injection Qualification

Extending [M16_DISTRIBUTED_QUALIFICATION_PLAN.md](M16_DISTRIBUTED_QUALIFICATION_PLAN.md) (`sim` deterministic simulation + `cluster` 5-node `2/2/1` OS processes):

| Gate ID | Qualification Scenario | Pass Criterion |
|---|---|---|
| `MRFT-01` | **Hot-Group Fairness & Metadata Priority** | 1 group saturated at 100% `ConsensusBudgets` while `G=15` cold groups and Group `0` `ReadIndex` stay within bounded p99 latency; excess proposals fail closed with `ResourceLimit`. |
| `MRFT-02` | **Snapshot Storm & Bandwidth Cap** | Simultaneous catch-up of 8 groups after node recovery respects `max_concurrent_snapshots_*` and `max_snapshot_bytes_per_sec` without starving `AppendEntries` on healthy groups. |
| `MRFT-03` | **Shared mTLS Auth & Spoofing** | Spoofed `from_node_id`, mismatched `cluster_id`/`group_id`, truncated/oversized frames, and non-member RPCs are rejected before `RawNode::step()` and audited. |
| `MRFT-04` | **Group-Scoped Fault Isolation** | Injected `CorruptData` in group `k` halts group `k` (`Faulted`) while groups `!= k` continue committing with `RPO = 0`. |
| `MRFT-05` | **Metadata Group `0` Failover & Epoch Fencing** | Leader `SIGKILL` on Group `0` + stale-epoch router requests fail closed (`EpochMismatch`), refresh via `ReadIndex`, and resume without split-brain. |
| `MRFT-06` | **Cross-Group Atomicity Guard** | Multi-group transaction attempt fails closed (`UnsupportedFeature`) with zero partial writes. |
| `MRFT-07` | **Per-Group `elle` & `ADR-0016`/`0017` Reconciliation** | Official `elle` `:strict-serializable` `{:valid? true}`, intact `ChainedAuditLog`, and committed-only `CdcStore` across multi-group failovers. |
