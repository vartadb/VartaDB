# ADR-0023: M16 Distributed Database — Sharded Raft Consensus, HLC MVCC & Cross-Shard 2PC

- **Status:** `PROPOSED` (Architecture Hardening Complete — `STOP` at `PHASE_3_M16_A_IMPLEMENTATION_APPROVAL_GATE`; no `M16` production code authorized)
- **Date:** 2026-12-16
- **Milestone:** `M16` (`P3C` Distributed Consensus & Sharding; prerequisite to `P3-FMC` `FMC04–FMC06`)
- **Baseline:** `0e6ab25703e1aaaa09cc1bbef50d8bfff422a977` (workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`)
- **Companions:** [ADR-0012](0012-fmc-shared-nothing-consensus-topology.md), [ADR-0018](0018-serializable-snapshot-isolation.md), [ADR-0019](0019-temporal-snapshots-and-cow-branches.md), [ADR-0020](0020-td02-vartarules-cross-record-invariants.md), [ADR-0021](0021-td03-vartaundo-selective-compensation.md), [M16_ARCHITECTURE_PACKAGE.md](../p3/M16_ARCHITECTURE_PACKAGE.md), [M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md](../p3/M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md)

---

## 1. Context & Problem Statement

VartaDB's single-node engine has qualified `M15` Serializable Snapshot Isolation (`ADR-0018`), `M14` temporal snapshots & CoW branches (`ADR-0019`), `TD02` VartaRules (`ADR-0020`), and local `TD03` VartaUndo (`ADR-0021`). To scale beyond a single node and survive host/rack/site outages without acknowledged data loss (`RPO = 0`), `M16` introduces distributed consensus replication and horizontal sharding.

This ADR establishes the hardened `M16` distributed database architecture extending [ADR-0012](0012-fmc-shared-nothing-consensus-topology.md) while strictly preserving single-engine invariants (`varta-ir`, `varta-txn`, `varta-security`), `#![forbid(unsafe_code)]`, and governance boundaries:
- **No Premature Certification Claims:** `M16` is general-purpose distributed consensus and sharding. It does **not** claim `FMC01–FMC10` qualification or Bank Indonesia / institutional certification.
- **Explicit Consensus vs Atomic Commit Boundary:** Per `ADR-0012 §2.5`, **Raft alone is NOT distributed atomic commit**. Multi-shard transactions require an explicit replicated `2PC + Raft` protocol (`M16-D`).

---

## 2. Proposed Architecture Decisions

### D1. Shared-Nothing Sharded Consensus Topology (`ADR-0012` Aligned)
- **Default Quorum Profile (`3` Voters):** Each consensus group defaults to **3 durable voting nodes** (`2/3` `fsync` majority quorum, tolerating 1 node failure).
- **Enterprise Multi-Site Profile (`5` Voters, Separately Qualified):** A **5-voter `2/2/1`** topology across 3 independent failure domains (`3/5` `fsync` majority) is supported for `ADR-0012` multi-site deployments and **must be separately qualified** in `M16-E` before production use.
- **Shared-Nothing Storage:** Every voting replica owns an independent local encrypted storage directory (`DiskJournal` WAL, `VDBS` segments, checkpoints, manifest, and key material). Shared-SAN/shared-disk active-active storage and logless tie-breakers are **prohibited**.
- **Metadata Consensus Group (`MetaGroup`):** Cluster membership, `ShardMap` (`ShardId -> {KeyRange/HashBucket, Replicas, shard_epoch}`), tenant placement, and catalog schema epochs are managed by a dedicated replicated **Metadata Raft Group** (no single-node catalog SPOF).
- **No Auto Shard Rebalancing or Branch Merging Initially:** Automatic shard splitting, automatic rebalancing, and cross-shard CoW branch merging are **disabled** in `M16-A..C`. Membership changes require explicit operator/control-plane joint-consensus commands; cross-shard branch merge is deferred until `M16-D` (`2PC + Raft`).

### D2. Pinned Rust Raft Adapter, `ReadIndex`-Only Reads & Leader Fencing
- **Pinned Raft Dependency (`openraft` `0.9.x`):** Per [M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md](../p3/M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md), `M16` pins **`openraft` (`0.9.x`)** wrapped behind a dedicated `varta-cluster` crate (`#![forbid(unsafe_code)]`), rather than `tikv/raft` (`0.7.x`, fallback only) or `async-raft` (rejected/unmaintained). Bespoke unreviewed consensus protocols are prohibited.
- **Fencing:** Every shard leader carries a monotonically increasing `(term, leader_epoch)` token validated on every replicated WAL append and `ReadIndex` check. Stale leaders step down immediately and fail closed (`ErrorCode::Conflict` / `Unavailable`).
- **Quorum Loss:** Loss of majority quorum halts authoritative writes immediately (`fail-closed`). No async fallback, no stale replica promotion.
- **Linearizable Reads (`ReadIndex` ONLY):** All authoritative/OLTP reads MUST use Raft **`ReadIndex`** (quorum heartbeat round-trip confirming leadership + waiting for `applied_index >= read_index`). **Leader-lease reads (clock-dependent) and follower reads are prohibited** for authoritative/OLTP operations. Non-authoritative `as_of(hlc_ts)` snapshot reads are opt-in only and explicitly tagged non-authoritative.

### D3. Single Authoritative Commit Decision Across Raft + Local WAL (`A02`)
There MUST be **one authoritative commit pipeline**—never a split-brain between a local `DiskJournal` commit and a Raft log commit:
1. **Proposal:** Leader validates `(term, leader_epoch)`, checks resource budgets (`D7`), assigns `(client_id, idempotency_key)` deduplication check, and appends the `WalMutation` batch to its local Raft log (`DiskJournal` + `AeadCipher` + `fsync`).
2. **Quorum Commit:** Leader replicates via `AppendEntries`; `commit_index` advances **only** after a strict majority of voters (`2/3` or `3/5`) have durably `fsync`-persisted the entry in the current term.
3. **State-Machine Apply & Durable `applied_index`:** Committed entries are applied in strict log-index order to `VDBS` / MVCC state. `applied_index` is persisted atomically (`fsync`) with the state-machine batch.
4. **Client Acknowledgment Ordering:** The server MUST NOT acknowledge commit to the client until **both** quorum commit (`commit_index >= entry.index`) **and** durable state-machine apply (`applied_index >= entry.index`) have completed.
5. **Idempotent Replay & Crash Windows:**
   - *Crash before quorum commit:* Entry is uncommitted; if a new leader does not have it, it is truncated; client receives timeout/`UnknownCommit` and may retry with the same `(client_id, idempotency_key)`.
   - *Crash after quorum commit, before apply:* Entry survives in the majority Raft log; on restart/failover, the node replays `(applied_index + 1)..=commit_index` idempotently before serving.
   - *Crash after apply, before client ack:* Client receives `UnknownCommit` / connection reset; retry with `(client_id, idempotency_key)` hits the deduplication table and returns the original committed result without double-applying.
   - *Crash during snapshot install:* Atomic snapshot install stages encrypted chunks to a temporary directory, verifies AEAD tags + SHA-256 + `last_included_(term, index)`, atomically swaps the manifest/pointer + `fsync`, and only then advances `applied_index`. Partial snapshots are discarded on restart.
6. **Duplicate / `UnknownCommit` Semantics:** If a leader loses quorum or steps down after proposing an entry whose commit status is unknown, it returns `ErrorCode::UnknownCommit` (never `Ok` and never falsely `Aborted`).

### D4. Hybrid Logical Clock (HLC) & Distributed MVCC
- **HLC Timestamping:** Cross-shard ordering uses a **Hybrid Logical Clock (`HLC = (physical_ns, logical)`)** paired with per-shard Raft `(term, index)`.
- **Bounded Clock Skew:** Nodes enforce `max_clock_skew_ms = 250 ms` (hard fail-closed at `500 ms`). If physical clock drift exceeds the hard bound, the node fails closed rather than serving inconsistent snapshots.
- **Snapshot Reads (`M14` `as_of`):** Point-in-time `as_of(hlc_ts)` reads execute deterministically against retained MVCC versions pinned above `min_retained_hlc`.

### D5. Explicit Separation of Single-Shard SSI vs Distributed Serializability (`A03`)
- **Critical Invariant:** **Local `M15` SSI + `HLC` + `2PC` does NOT automatically yield global strict serializability.** Each shard's `SsiTracker` only observes local read/write/`SIREAD` predicate sets.
- **Single-Shard Fast Path (`M16-C`):** Transactions touching keys within one shard run `M15` `SsiTracker`, `TD02` `RuleDef`, `M14` CoW branch overlays, and `ADR-0015` FK checks locally on the fenced shard leader with `ReadIndex` + single Raft log batch. This achieves **single-shard strict serializability**.
- **Cross-Shard Transactions (`M16-D`):**
  - Requires coordinated `2PC + Raft` (`D6`) where **prepared participant durability is fail-closed**: each participant replicates its `Prepared` state, `SIREAD` predicate locks, and `write_set` intents via its shard Raft quorum **before** voting `Prepared`. On participant leader failover, the new leader restores all `Prepared` locks from its Raft WAL before accepting new transactions.
  - Distributed strict serializability additionally requires `HLC` commit-timestamp ordering validation across participants to prevent distributed write-skew and external-consistency inversions.
  - Cross-shard `TD02` `VartaRules`, cross-shard `M14` CoW branch merges, and cross-shard `TD03` `VartaUndo` are **explicitly rejected (`UNSUPPORTED_FEATURE`)** in `M16-A..C` and gated on `M16-D` + `M16-E` qualification.

### D6. Cross-Shard Atomic Commit (`2PC + Raft`)
- **Replicated Coordinator Log:** Coordinator decisions (`Prepare`, `Commit`, `Abort`) are persisted in a Raft-replicated coordinator log (no unreplicated coordinator SPOF).
- **Protocol:**
  1. **Prepare Phase:** Coordinator sends `Prepare(txn_id, read_set, write_set, hlc_bound)` to participant shard leaders. Each shard runs local SSI/rules/constraints, acquires durable `Prepared` locks, and replicates `Prepare` via its shard Raft quorum.
  2. **Decision Phase:** If all shards vote `Prepared`, coordinator replicates `Commit(txn_id, commit_hlc)` via its Raft quorum and acks the client only after durable apply. On any `Abort` vote, timeout, or conflict (`40001`), coordinator replicates `Abort` and notifies participants.
  3. **In-Doubt Recovery:** On coordinator or participant failover, the new leader replays replicated `Prepared`/`Commit`/`Abort` logs and resolves in-doubt transactions deterministically without losing locks.
- **Atomic CDC (`ADR-0017`):** Participant shards emit CDC events only upon applying the final `Commit` decision, tagged with `(commit_hlc, txn_id, shard_id)`.

### D7. Encrypted Transport, Tenant Isolation & Explicit Numeric Budgets (`A06`)
- **Transport & Identity:** All inter-node Raft RPCs, `ReadIndex`, `2PC`, and snapshot streams MUST use **mTLS** with authenticated node/cluster identity (or AEAD-authenticated framing `XChaCha20-Poly1305`), rejecting unauthenticated peers.
- **Encrypted Storage & Snapshots:** WAL entries (`DiskJournal` + `AeadCipher`) and Raft snapshot chunks remain encrypted at rest and in transit.
- **Tenant Isolation:** Every RPC carries `(tenant_id, database_id, branch_id, principal)` verified at router and shard leader.
- **Explicit Numeric Resource & Timing Budgets (`A06`):**

| Budget Parameter | Default | Hard Limit / Behavior |
|---|---|---|
| `heartbeat_interval_ms` | `100 ms` | `50–250 ms` |
| `election_timeout_min_ms` / `max_ms` | `500 ms` / `1000 ms` | `>= 5x heartbeat_interval_ms` |
| `read_index_timeout_ms` | `1000 ms` | Fail-closed `Unavailable` on timeout |
| `max_clock_skew_ms` | `250 ms` | Hard fail-closed at `500 ms` |
| `max_replication_queue_entries` | `4096` | Fail-closed `Busy` (`ResourceLimit`) |
| `max_replication_queue_bytes` | `64 MiB` | Fail-closed `Busy` (`ResourceLimit`) |
| `max_inflight_raft_bytes` | `32 MiB` | Backpressure `Busy` |
| `max_inflight_proposals` | `1024` | Backpressure `Busy` |
| `raft_log_compaction_threshold` | `50,000` entries / `256 MiB` | Trigger snapshot + log compaction |
| `max_snapshot_chunk_bytes` | `4 MiB` | Bounded streaming chunk |
| `max_snapshot_bandwidth_bps` | `128 MiB/s` | Rate-limited per node |
| `max_concurrent_snapshot_transfers` | `2` | Reject excess with retryable `Busy` |
| `max_pending_2pc_txns` | `256` per shard | Reject new `Prepare` with `Busy` |
| `prepare_timeout_ms` | `5000 ms` | Coordinator aborts on timeout |
| `in_doubt_recovery_interval_ms` | `500 ms` | Background bounded scan |
| `max_client_idempotency_retries` | `3` | `rpc_retry_backoff_ms = 25..1000` |

---

## 3. Staged Implementation & Qualification Plan (`M16-A`..`M16-E`)

1. **`M16-A` (Single-Shard Raft & HLC Foundation):** `varta-cluster` (`openraft` 0.9.x) + `HLC` + `MetaGroup` + `A02` unified commit pipeline.
2. **`M16-B` (Fencing, `ReadIndex` & Atomic Snapshots):** `ReadIndex`-only linearizable reads, fail-closed quorum loss, encrypted atomic Raft snapshot transfer, joint membership reconfiguration.
3. **`M16-C` (Sharded Routing & Single-Shard `M15`/`M14`/`TD02`):** Partition-aware `varta-ir` planner/router, single-shard strict serializability (`M15` SSI + CoW branches + VartaRules over Raft).
4. **`M16-D` (Cross-Shard `2PC + Raft` & Distributed SSI):** Replicated coordinator log, fail-closed `Prepared` participant durability, in-doubt recovery, distributed SSI (`HLC` + `SIREAD`), atomic CDC.
5. **`M16-E` (VARF Distributed Qualification):** Partition/kill/power-loss fault injection, Jepsen/Elle linearizability & serializability checks, 5-node `2/2/1` qualification, multi-OS CI, encrypted soak, and `M16` qualification manifest.

---

## 4. Consequences & Prerequisites

- **Prerequisites:** `M15` (`QUALIFIED`), `M14` (`QUALIFIED`), `TD02` (`OWNER_APPROVED`), `S01–S12` (`VERIFIED`), and explicit owner approval at **`PHASE_3_M16_A_IMPLEMENTATION_APPROVAL_GATE`**.
- **Trade-offs:** `2/3` (or `3/5`) synchronous Raft quorum adds `1x` inter-node RTT to single-shard commits; cross-shard `2PC + Raft` adds `2x` consensus RTTs.
- **Non-Goals in `M16`:** `FMC01–FMC10` institutional certification, multi-region active-active conflict-free writes, automatic shard rebalancing, and `VartaCache`/`VartaRESP` remain out of scope.
