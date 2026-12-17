# Track B — `M16-B` Multi-Raft Architecture Review

**Document ID:** `WAVE1-TRACK-B-001`  
**Status:** `PREPARATION_COMPLETE` (`GO` for architecture; implementation **gated** on `M16-A` owner closure & `ADR-0025` approval)  
**Reconciles:** `/Users/daniel/DEV/VartaDB-wt-arch-m16b-enterprise/docs/p3/M16_B_MULTI_RAFT_ARCHITECTURE_PACKAGE.md` (`M16B-ARCH-001`) without duplicating or modifying the sibling worktree.  
**Sole Consensus Backend:** `vartadb/raft-rs@b0ab5ee` (OpenRaft = `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`).

---

## 1. Architecture Review Summary

`M16-B` scales VartaDB from single-group consensus (`M16-A`) to `10s–1,000s` of Raft groups per node while preserving `RawNode<S>` single-owner confinement, Tokio reactor non-blocking invariants, and `ADR-0024` `fsync` ordering.

### Core Mechanisms Verified in `M16B-ARCH-001`
1. **Group Lifecycle (`M16B-ARCH-001` §8):**
   - Node boots root key + mTLS identity, recovers Metadata Group `0` first, reconciles `GroupDirectory`, then recovers assigned data groups (`applied_index` + dedup table).
   - Group creation/deletion is proposed through Group `0`; deleted groups persist a `(group_id, final_epoch)` tombstone to prevent resurrection by stale RPCs.
   - Membership changes use serialized `ConfChange` / `ConfChangeV2` (adding `Learner` first, promoting after catch-up, `transfer_leader()` for graceful drain).
2. **`RawNode` Scheduling (§1):**
   - Deterministic sharded actor pool (`group_id % N_sched`, `N_sched <= num_cpus`) — **no `Arc<Mutex<RawNode>>`**.
   - Batched `Ready` / `LightReady` persisted via dedicated `spawn_blocking` I/O workers; `entries()`/`hs()`/`snapshot()` MUST be `fsync`ed before `RawNode::advance(ready)` and before sending `persisted_messages()`.
   - Coalesced monotonic tick source + quiescent hibernation for idle groups.
3. **Fairness & Backpressure (§2):**
   - Weighted fair round-robin (`max_ops_per_quantum`, `max_bytes_per_quantum`) prevents hot-group starvation.
   - Priority lane: Group `0`, heartbeats/votes, `ConfChange`, and `ReadIndex` preempt bulk `propose()` batches.
   - Two-level fail-closed admission (`MultiRaftBudgets` node-global + `ConsensusBudgets` per-group) returning `ErrorCode::ResourceLimit`.
4. **Shared mTLS Transport (§4):**
   - Multiplexed `tokio-rustls` (`WebPkiClientVerifier`) pool per peer `node_id` across all `G` groups.
   - Frame envelope `(magic, proto_version, cluster_id, group_id, from_node_id, to_node_id, placement_epoch, msg_class, payload_len, payload)` validated fail-closed (size, mTLS `SAN`/`CN == from_node_id`, `cluster_id`, `ConfState` membership) **before** `RawNode::step()`.
   - `Control` frames preempt `Replication` and `SnapshotChunk` to prevent head-of-line blocking.
5. **Metadata Group (`group_id = 0`) & Epoch Fencing (§5):**
   - Single authoritative control-plane group (`NodeRegistry`, `GroupDirectory`, `ClusterEpoch`).
   - Data nodes reject stale `placement_epoch` with `ErrorCode::EpochMismatch`, forcing router refresh via linearizable `ReadIndex` on Group `0`.
6. **Failure Isolation (§6):**
   - Per-group directories `groups/<group_id>/{raft_meta.enc, raft_wal.enc, raft_snap.enc}` with `XChaCha20-Poly1305` AAD bound to `(cluster_id, group_id, node_id, file_kind)`.
   - Group `k` corruption transitions only group `k` to `GroupState::Faulted`; node-wide `ENOSPC`, KMS failure, or Group `0` corruption fails closed node-wide.
7. **Per-Group Resource Quotas (§3) & Snapshot Scheduling (§7):**
   - Bounded in-flight proposals/bytes, WAL retention, dedup table, apply batch, outbound peer-group queue, and tenant-to-group caps.
   - Global `max_concurrent_snapshots_sending/receiving` semaphores + token-bucket bandwidth cap + jittered WAL compaction + atomic `temp -> fsync -> rename` install.
8. **Engine Boundaries (§9):**
   - `varta-server`/`varta-core` -> `MultiRaftRouter` -> `varta-consensus` -> `varta-storage`.
   - **Hard Boundary:** Cross-group transactions MUST fail closed with `ErrorCode::UnsupportedFeature` until `M16-C` (`2PC` / `FMC06`) and `M16-D` (distributed SSI) are approved.

---

## 2. Deterministic & Fault-Injection Test Matrix (`MRFT-01`..`MRFT-07`)

| Gate ID | Scenario | Fault / Stress Injected | Expected Pass Criterion (`NOT_RUN`) |
|---|---|---|---|
| `MRFT-01` | Hot-Group Fairness & Metadata Priority | 1 group at 100% `ConsensusBudgets`; `G=15` cold groups + Group `0` `ReadIndex` | Cold groups & Group `0` remain within bounded p99; excess fails closed (`ResourceLimit`). |
| `MRFT-02` | Snapshot Storm & Bandwidth Cap | 8 groups catch up simultaneously after node restart | Respects `max_concurrent_snapshots_*` & `max_snapshot_bytes_per_sec`; healthy `AppendEntries` unstarved. |
| `MRFT-03` | Shared mTLS Auth & Spoofing | Spoofed `from_node_id`, wrong `cluster_id`/`group_id`, oversized frame, non-member RPC | Rejected before `RawNode::step()`, counted in metrics, audited (`ADR-0016`). |
| `MRFT-04` | Group-Scoped Fault Isolation | `CorruptData` injected into group `k` WAL/segment | Only group `k` -> `Faulted`; groups `!= k` commit with `RPO = 0`. |
| `MRFT-05` | Metadata Group `0` Failover & Fencing | `SIGKILL` Group `0` leader + stale-epoch router requests | Stale requests fail (`EpochMismatch`), router refreshes via `ReadIndex`, zero split-brain. |
| `MRFT-06` | Cross-Group Atomicity Guard | Client attempts multi-group transaction | Fails closed with `ErrorCode::UnsupportedFeature`; zero partial writes. |
| `MRFT-07` | Per-Group `elle` & Audit/CDC Parity | Multi-group failovers under concurrent SSI writes | Official `elle` `:strict-serializable` `{:valid? true}`, intact `ChainedAuditLog`, committed-only `CdcStore`. |

---

## 3. Track B Recommendation
**`GO`** for architecture package `M16B-ARCH-001`; **`CONDITIONAL_GO`** for implementation **after** `M16-A` owner closure and `ADR-0025` approval.
