# Track B — `M16-B` `ADR-0025` Review Package & Executable Test-First Design

**Document ID:** `WAVE2-TRACK-B-001`  
**Status:** `DESIGN_AND_TEST_SPEC_COMPLETE` (`GO` for `ADR-0025` review; implementation **gated** on `M16-A` owner closure & `ADR-0025` approval)  
**Branch:** `p3/parallel-prep` | **Reconciles:** `M16B-ARCH-001` & `WAVE1-TRACK-B-001`  
**Sole Consensus Backend:** `vartadb/raft-rs@b0ab5ee` (OpenRaft = `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`)  
**Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | `#![forbid(unsafe_code)]`

---

## 1. `ADR-0025` Review Preparation Summary

`ADR-0025` (**Multi-Raft Sharded Consensus & Metadata Group 0 Topology**) extends `ADR-0012` (`2/2/1` shared-nothing consensus) and `ADR-0024` (`raft-rs` single-group `fsync` ordering) from 1 group to `10s–1,000s` Raft groups per node without sacrificing `RawNode<S>` single-owner confinement, Tokio reactor non-blocking invariants, or per-group fault isolation.

### Key Architectural Decisions for Owner Sign-Off (`ADR-0025`)
1. **Sharded `RawNode` Actor Pool (No `Arc<Mutex<RawNode>>`):**
   - Groups are deterministically pinned to `N_sched <= num_cpus` single-threaded/single-owner scheduler shards via `group_id % N_sched`.
   - `RawNode::tick()`, `step()`, `propose()`, `ready()`, and `advance()` execute exclusively on the owning shard's actor loop.
   - Blocking WAL/snapshot/metadata `fsync` runs on dedicated `spawn_blocking` I/O workers; `entries()`, `hs()`, and `snapshot()` **MUST** be `fsync`ed before `RawNode::advance(ready)` and before dispatching `persisted_messages()`.
2. **Scheduling, Fairness & Priority Lane:**
   - Coalesced monotonic tick source (`100 ms` base tick) + quiescent hibernation for idle groups (wake on inbound RPC or local `propose()`).
   - Weighted fair round-robin (`max_ops_per_quantum`, `max_bytes_per_quantum`) prevents hot-group starvation.
   - Priority lane: Group `0` (metadata), heartbeats/votes, `ConfChange`/`ConfChangeV2`, and `ReadIndex` preempt bulk `propose()` batches.
3. **Metadata Group (`group_id = 0`) & Epoch Fencing:**
   - Group `0` is the sole authoritative control plane storing `NodeRegistry`, `GroupDirectory`, `PlacementEpoch`, and `DeletedGroupTombstones`.
   - Group creation/deletion is proposed through Group `0`; deleted groups persist `(group_id, final_epoch)` tombstones so stale RPCs cannot resurrect deleted groups.
   - Data nodes reject stale `placement_epoch` with `ErrorCode::EpochMismatch`, forcing router refresh via linearizable `ReadIndex` on Group `0`.
4. **Shared mTLS Transport (`tokio-rustls`):**
   - Multiplexed per-peer `node_id` TCP/TLS 1.3 (`WebPkiClientVerifier`) connection pool shared across all `G` groups.
   - Frame header `(magic, proto_version, cluster_id, group_id, from_node_id, to_node_id, placement_epoch, msg_class, payload_len, payload)` is validated fail-closed (max frame size, mTLS `SAN`/`CN == from_node_id`, `cluster_id`, `ConfState` membership) **before** `RawNode::step()`.
   - Priority framing: `Control` (`Vote`, `Heartbeat`, `ConfChange`, `ReadIndex`) preempts `Replication` (`AppendEntries`) and `SnapshotChunk`.
5. **Per-Group Storage, Failure Isolation & Rebalancing:**
   - Per-group directories `groups/<group_id>/{raft_meta.enc, raft_wal.enc, raft_snap.enc}` encrypted with `XChaCha20-Poly1305` whose AAD binds `(cluster_id, group_id, node_id, file_kind)`.
   - Group `k` I/O corruption transitions only group `k` to `GroupState::Faulted`; node-wide `ENOSPC`, KMS failure, or Group `0` corruption fails closed node-wide.
   - Dynamic membership & rebalancing: add `Learner` -> catch up via snapshot/WAL -> promote to `Voter` -> `transfer_leader()` -> remove old replica (`ConfChangeV2` serialized one pending change at a time per group).
6. **Hard Cross-Group Boundary:**
   - Cross-group transactions MUST fail closed with `ErrorCode::UnsupportedFeature` until `M16-C` (`2PC` / `FMC06`) and `M16-D` (distributed SSI) are approved.

---

## 2. Hardening Remedies Integrated from `M16-A` Adversarial Review

| Finding ID | Vulnerability Addressed | `M16-B` Normative Design Requirement |
|---|---|---|
| `RR-M16A-ADV-01` | Unbounded WAL disk growth under steady writes | **Jittered WAL Disk Compaction:** Per-group `wal_retention_bytes` & `wal_retention_entries` trigger background snapshot + WAL segment truncation only **after** `snapshot` is `fsync`ed and `applied_index` is durable; jittered scheduling prevents simultaneous compaction storms across `G` groups. |
| `RR-M16A-ADV-02` | Unbounded `applied_ops` / dedup table memory growth | **Bounded `applied_ops` & Dedup Table:** Per-group idempotency/dedup ring buffer capped at `max_dedup_entries` / `max_dedup_bytes` with deterministic oldest-epoch/index eviction; excess new client proposals exceeding `MultiRaftBudgets` fail closed with `ErrorCode::ResourceLimit`. |
| `RR-M16A-ADV-03` | Unbounded per-peer outbound replication memory | **Per-Peer In-Flight Byte Limits:** Bounded per-peer-group outbound queue (`max_inflight_msgs_per_peer`, `max_inflight_bytes_per_peer`) plus node-global `OutboundTransportBudget`; overflow drops non-critical `AppendEntries` (forcing `raft-rs` retry/probe) or rejects new `propose()` with `ErrorCode::ResourceLimit`, never OOMing the node. |

---

## 3. Executable Test-First Designs (`MRFT-01`..`MRFT-14`, All `NOT_RUN` / Planned)

All tests below are deterministic or fault-injected specifications to be implemented in `varta-consensus` / `varta-server` **after** `M16-A` closure and `ADR-0025` approval.

| Test ID | Subsystem | Setup & Fault / Stress Injected | Executable Assertion / Pass Criterion (`NOT_RUN`) |
|---|---|---|---|
| `MRFT-01` | Scheduling & Fairness | `G = 16` groups (`N_sched = 4`); Group `1` saturated at 100% `ConsensusBudgets`; Groups `2..15` idle/light; Group `0` issuing `ReadIndex`. | Cold groups & Group `0` remain within bounded p99 latency; Group `1` excess fails closed with `ErrorCode::ResourceLimit`; zero starvation. |
| `MRFT-02` | Snapshot Scheduling & Bandwidth Cap | 8 lagging followers restart simultaneously requiring full snapshots. | Concurrent transfers never exceed `max_concurrent_snapshots_sending/receiving`; total bandwidth respects `max_snapshot_bytes_per_sec`; healthy `AppendEntries` remain unstarved. |
| `MRFT-03` | Shared mTLS Transport Auth | Inject: (a) spoofed `from_node_id != SAN`, (b) wrong `cluster_id`, (c) oversized frame, (d) non-member `ConfState` RPC, (e) stale `placement_epoch`. | All 5 vectors rejected **before** `RawNode::step()`, incremented in metrics, and recorded in `ChainedAuditLog` (`ADR-0016`). |
| `MRFT-04` | Group-Scoped Fault Isolation | Corrupt 1 byte in `groups/7/raft_wal.enc` (or inject `CorruptData`). | Only Group `7` transitions to `GroupState::Faulted`; Groups `!= 7` continue committing with `RPO = 0`. |
| `MRFT-05` | Metadata Group `0` Failover & Fencing | `SIGKILL` Group `0` leader while routers send requests with stale `placement_epoch`. | Stale requests fail closed (`ErrorCode::EpochMismatch`); routers refresh via Group `0` `ReadIndex` after new leader election; zero split-brain. |
| `MRFT-06` | Cross-Group Atomicity Guard | Client begins transaction and attempts writes spanning `group_1` and `group_2`. | Fails closed with `ErrorCode::UnsupportedFeature`; zero partial writes in either group. |
| `MRFT-07` | Per-Group `elle` & Audit/CDC Parity | Concurrent SSI writes (`M15`) across 4 groups under leader `SIGKILL` & network partition. | Official `elle` `:strict-serializable` `{:valid? true}` per group; `ChainedAuditLog` hash chain intact; `CdcStore` contains committed-only events. |
| `MRFT-08` | Group Lifecycle & Tombstone Fencing | Create Group `12` via Group `0`, commit 100 ops, delete Group `12`, then replay captured `AppendEntries` from before deletion. | Tombstone `(12, final_epoch)` rejects replayed RPCs; Group `12` is never resurrected; directory cleaned after retention. |
| `MRFT-09` | Dynamic Membership & Rebalancing | Add `Learner` node `N4` to Group `3`, wait catch-up, promote to `Voter`, `transfer_leader()`, remove `N1`. | Zero lost committed writes (`RPO = 0`), single `ConfChange` serialized at a time, linearizable reads preserved across handoff. |
| `MRFT-10` | `RR-M16A-ADV-01` WAL Compaction | Write 50k entries to Group `2` with `wal_retention_entries = 1000`; crash (`SIGKILL`) mid-compaction. | On restart, WAL size stays bounded `<= 2x` retention; snapshot + remaining WAL recover exact `applied_index` with zero data loss. |
| `MRFT-11` | `RR-M16A-ADV-02` Bounded `applied_ops` | Replay 20k unique `client_req_id`s through Group `4` with `max_dedup_entries = 4096`. | Dedup table RSS stays strictly bounded; recent `4096` IDs deduplicated; older evicted entries never cause panic or memory leak. |
| `MRFT-12` | `RR-M16A-ADV-03` Per-Peer In-Flight Caps | Blackhole peer `N3` while leader `N1` receives sustained `propose()` load across 8 groups. | Outbound queue to `N3` caps at `max_inflight_bytes_per_peer`; `N1` RSS stays flat; healthy peer `N2` continues committing normally. |
| `MRFT-13` | Node-Wide Fail-Closed (`ENOSPC` / KMS) | Inject `ENOSPC` on WAL write or KMS unavailability on group key unwrap. | Node-wide admission fails closed (`ResourceLimit` / `Internal`); no partial `RawNode::advance()` or un-`fsync`ed `persisted_messages()`. |
| `MRFT-14` | Quiescent Hibernation & Wakeup | 500 idle groups + 2 active groups; then send `propose()` to idle Group `399`. | Idle groups consume near-zero CPU ticks; Group `399` wakes on `propose()` and commits within target p99 SLA. |

---

## 4. Track B Gate Decision
- **Architecture & Test Design (`ADR-0025` package):** **`GO`**
- **Implementation:** **`CONDITIONAL_GO`** — gated on `M16-A` owner closure, `ADR-0025` owner sign-off, and host build-slot availability (or external CI runner).
