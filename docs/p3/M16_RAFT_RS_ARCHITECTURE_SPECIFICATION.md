# M16-A Raft-rs Consensus Architecture Specification

- **Status:** `ACCEPTED_FOR_M16_A` (Stage 0 complete; pinned `vartadb/raft-rs@b0ab5ee60116a8c3ebddf4a484f6316087a17e09` from `tikv/raft-rs@b7a2521ac2fb5a68fab382eb62145f29ae1f4163`)
- **Date:** 2026-12-17
- **Milestone Scope:** `M16-A` (Single-Group Consensus Foundation)
- **Governing ADR:** [ADR-0024: M16 Single-Backend Raft-rs Consensus Architecture](../adr/0024-m16-raft-rs-consensus-architecture.md) (reconciled with `ADR-0023` safety principles `A01`–`A03`, `A06`)
- **Related Documents:**
  - [M16_RAFT_RS_ARCHITECTURE_ASSESSMENT.md](M16_RAFT_RS_ARCHITECTURE_ASSESSMENT.md)
  - [ADR-0012: FMC Shared-Nothing Consensus Topology](../adr/0012-fmc-shared-nothing-consensus-topology.md)
  - [ADR-0005: At-Rest Encryption and Nonce Strategy](../adr/0005-encryption.md)
  - [ADR-0007: Enterprise Security, Multi-Tenancy, Envelope Encryption, and Chained Audit](../adr/0007-enterprise-security-and-tenancy.md)

---

## 1. Purpose & Design Invariants

This specification defines the normative technical architecture for VartaDB's `M16-A` single-group consensus foundation built on **`Raft-rs`** (`tikv/raft-rs`). It preserves all `ADR-0023` safety invariants (`A01`–`A03`, `A06`), `#![forbid(unsafe_code)]` across all VartaDB-owned crates, and zero acknowledged data loss (`RPO = 0`) within the declared crash/network-partition fault model.

**Preserved Baseline Governance:** `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`.

---

## 2. Consensus Architecture (`B02`)

### 2.1 `VartaConsensus` Interface (Single Production Backend)

VartaDB exposes an implementation-independent async boundary, `VartaConsensus`, in `crates/varta-consensus`.

- **Single Production Backend Policy:** In production, `VartaConsensus` has **one** consensus engine implementation: the `Raft-rs` adapter (`RaftRsConsensusNode`). There are **no** configurable dual production backends, no runtime backend switching, and no mixed-library consensus groups.
- **Testability Isolation:** The `VartaConsensus` trait exists to decouple `varta-server` / `varta-txn` / `varta-storage` from `raft` / `eraftpb` types, enabling deterministic in-memory fault-injection harnesses, `DiskFaultController` tests, and the 15-scenario + `CBE-04`/`CBE-06` banking integrity suites to run unmodified.

**Core Contract Surface:**
- `propose(cmd: ConsensusCommand) -> Result<ConsensusResponse, ConsensusError>`
  - Submits a bounded `ConsensusCommand` carrying `(request_id, tenant_id, hlc_timestamp, op: CommandOp)`.
  - Returns `ApplyOutcome::Applied` or `ApplyOutcome::IdempotencyConflict`, or `ConsensusError::UnknownCommit(ReconciliationStatus::UnknownCommit)` on ambiguous leader loss/timeout.
- `read_index(ctx: ReadContext) -> Result<ReadBarrier, ConsensusError>`
  - Executes `Raft-rs` quorum-confirmed `ReadIndex` and resolves only after `applied_index >= read_state.index`.
- `conf_change(change: MembershipChange) -> Result<ConfState, ConsensusError>`
  - Executes serialized single-group membership transitions (add learner, promote learner to voter, remove node, or joint consensus `ConfChangeV2`).
- `status() -> ConsensusMetrics`
  - Reports `(cluster_id, group_id, node_id, role, term, leader_id, commit_index, applied_index, conf_state, in_flight_proposals, in_flight_bytes)`.
- `shutdown() -> Result<(), ConsensusError>`
  - Drains bounded queues cleanly, flushes pending `fsync`ed state, and terminates the actor loop deterministically.

### 2.2 `RawNode` Ownership & Actor Loop

`raft::RawNode<RaftStorageAdapter>` is a synchronous, non-`Send`-safe-by-sharing state machine. VartaDB enforces **strict single-owner confinement**:

1. **Single Actor Ownership:** Exactly one dedicated async actor task owns `RawNode<RaftStorageAdapter>` exclusively. No `Arc<Mutex<RawNode<_>>>` is permitted; external callers never touch `RawNode` directly.
2. **Bounded Input Channels:** The actor multiplexes via `tokio::select!` over bounded `mpsc` channels (`ConsensusBudgets`):
   - **Tick interval:** Deterministic heartbeat/election tick (`RawNode::tick()`).
   - **Client proposals & `ReadIndex` requests:** Bounded proposal queue; rejects excess load immediately with `ErrorCode::ResourceLimit` / backpressure rather than unbounded buffering.
   - **Inbound peer RPCs:** Validated, size-bounded `eraftpb::Message` frames fed to `RawNode::step(msg)`.
   - **Membership (`ConfChange`) requests:** Serialized control-plane channel.
3. **Non-Blocking Reactor Rule:** Tokio reactor threads **never** execute blocking disk I/O or hold synchronous locks across `.await`. All WAL appends, `HardState` updates, snapshot writes, and `fsync` calls execute inside `tokio::task::spawn_blocking` (or a dedicated bounded blocking storage worker pool) before advancing `RawNode`.

### 2.3 `Ready` and `LightReady` Processing

At the end of each actor iteration where `RawNode::has_ready()` is `true`, the actor calls `let mut ready = raw_node.ready();` and processes fields in strict order:

1. **SoftState (`ready.ss()`):** Update observability/leader-metrics cache (`role`, `leader_id`). Never used as durable commit authority.
2. **Non-Empty Snapshot (`ready.snapshot()`):** If `!ready.snapshot().is_empty()`, install the snapshot atomically to durable storage (`temp -> fsync -> rename`) and update `RaftStorageAdapter` metadata *before* persisting `ready.entries()`.
3. **Unstable Entries (`ready.entries()`):** Append all `ready.entries()` to the encrypted Raft WAL.
4. **HardState (`ready.hs()`):** If `ready.hs()` is `Some(hs)` (term, vote, commit), persist `HardState` to durable metadata.
5. **Sync Barrier (`fsync`):** Execute `fsync` on the WAL, `HardState` metadata, and directory entries if `ready.must_sync()` is `true` (or unconditionally on any `entries`/`hs`/`snapshot` mutation per `RPO = 0` policy).
6. **Outbound Messages (`ready.take_messages()` & `ready.take_persisted_messages()`):**
   - `messages()` (non-persisted, e.g., `MsgHeartbeat`, `MsgRequestVote` optimizations where permitted) may be dispatched over the mTLS transport concurrently with or after persistence, **except** any message whose safety depends on durable state (`MsgVoteResp`, `MsgAppResp`, `persisted_messages()`) MUST NOT be sent until **after** the `fsync` barrier completes.
   - In `M16-A`, **all** `persisted_messages()` are strictly gated behind the `fsync` barrier.
7. **Advance `RawNode` (`raw_node.advance(ready)`):**
   - Calling `raw_node.advance(ready)` returns a `LightReady` containing newly committed `committed_entries()`, `messages()`, and `commit_index` updates unlocked by the persistence step.
8. **Process `LightReady`:**
   - Dispatch `light_ready.take_messages()` over the mTLS transport.
   - Enqueue/apply `ready.take_committed_entries()` followed by `light_ready.take_committed_entries()` sequentially to the state machine.
   - Persist `applied_index` durably (`fsync` / durable checkpoint) after state machine application.
   - Call `raw_node.advance_apply()` to notify `RawNode` that the committed entries have been durably applied.

### 2.4 Exact Persistence & `advance` Ordering (`RPO = 0`)

The following state-transition pipeline is **mandatory and non-reorderable**:

```text
entries -> hard_state -> fsync -> advance(ready) -> sequential apply -> durable applied_index -> advance_apply()
```

- **Why `fsync` precedes `advance(ready)`:** `advance(ready)` marks unstable log entries and `HardState` as stable inside `RawNode` and emits `LightReady`. If a crash occurs before `fsync`, those entries would be lost while `RawNode` (or peers notified via `persisted_messages`) assumed they were durable—violating `RPO = 0` and Raft's Log Matching / Election Safety properties.
- **Why `applied_index` precedes `advance_apply()`:** State machine application is sequential and deterministic. Persisting `applied_index` durably before `advance_apply()` guarantees that upon crash recovery, `RaftStorageAdapter` replays only entries strictly greater than `applied_index` (and idempotency dedup catches any boundary overlap).
- **Zero Speculative Visibility:** Uncommitted entries are **never** applied to the state machine or exposed to any reader.

### 2.5 Durable Quorum & Single Authoritative Commit Decision

- **Single Commit Authority:** `Raft-rs` `RawNode` is the **sole** authority for term, vote, log matching, and `commit_index` advancement.
- **No Dual Commit Authorities:** Neither `DiskJournal`, `HlcClock`, the local state machine, nor any future `2PC` coordinator may independently declare a replicated consensus entry committed.
- **Quorum Rules:**
  - Standard HA profile: **3 voters** (majority quorum `2/3` `fsync`-acknowledged).
  - Enterprise FMC profile (`ADR-0012`): **5 durable data-bearing voters** across `2/2/1` failure domains (majority quorum `3/5` `fsync`-acknowledged).
  - Quorum loss **fails closed** immediately for authoritative writes and `ReadIndex` reads.

### 2.6 Request Deduplication (`request_id`) & `UnknownCommit` Reconciliation

Network partitions, leader step-downs, or client timeouts after `propose()` can leave the caller uncertain whether a proposal was committed (`ReconciliationStatus::UnknownCommit`).

- **Deterministic Deduplication:** Every mutating `ConsensusCommand` carries a unique `request_id` (scoped to `client_id` / session). The replicated state machine maintains a bounded, snapshot-included deduplication table mapping `request_id -> (applied_index, result_digest)`.
  - First execution: applies mutation and records `ApplyOutcome::Applied`.
  - Duplicate replay (same `request_id`, identical command digest): returns cached outcome without re-applying (`ApplyOutcome::Applied` idempotent return).
  - Conflicting reuse (same `request_id`, different command digest): rejects deterministically with `ApplyOutcome::IdempotencyConflict`.
- **`UnknownCommit` Reconciliation Protocol:**
  1. Caller receives `UnknownCommit` (e.g., leader lost quorum or stepped down before ack).
  2. Caller (or router) issues a linearizable `ReadIndex` query against the current leader to look up `request_id` in the replicated dedup table.
  3. If present, the prior proposal **committed** and its outcome is returned; if absent and the proposal's term/index has been superseded by a new leader's no-op/subsequent entries (or client aborts), the caller knows it was **not** committed and may safely retry with a fresh or same `request_id` per policy.

### 2.7 `ReadIndex` Linearizable Reads & Leader Fencing

- **Linearizable Reads (`ReadIndex`):**
  1. Leader (or follower forwarding to leader) calls `RawNode::read_index(ctx)` with a unique `ctx` correlation token.
  2. `Raft-rs` broadcasts `MsgHeartbeat` with `ctx` to confirm it still holds a valid quorum in the current term.
  3. Once quorum acks, `RawNode` emits a `ReadState { index, request_ctx }` in `Ready`/`LightReady`.
  4. The node waits until `applied_index >= read_state.index`, then executes the read against the state machine at that consistent point.
- **No Unfenced Lease Reads or Follower Reads in `M16-A`:** Clock-based `ReadLease` and stale follower reads are **disabled** in `M16-A` so linearizability does not depend on bounded clock drift.
- **Leader Fencing:** Every write and `ReadIndex` barrier is fenced by `(term, leader_id)` and monotonic `HlcClock` bounds (`crates/varta-consensus/src/hlc.rs`). A deposed leader cannot commit entries or satisfy `ReadIndex` quorum heartbeats.

### 2.8 Snapshot Installation & Membership (`ConfChange`) Contracts

- **Snapshot Creation & Streaming:**
  - Triggered when Raft WAL size exceeds `ConsensusBudgets::snapshot_threshold_bytes` or `snapshot_interval_entries`.
  - Captures a point-in-time consistent state machine image + `applied_index` + `applied_term` + `ConfState` + deduplication table checkpoint.
  - Transferred in bounded chunks (`ConsensusBudgets::max_snapshot_chunk_bytes`) over mTLS; never buffers an unbounded snapshot in memory.
- **Atomic Snapshot Installation:**
  - Receiver validates `cluster_id`, `group_id`, AEAD tag, and `(index, term)` monotonicity.
  - Writes to a temporary file, `fsync`s, atomically renames into place, `fsync`s parent directory, updates `RaftStorageAdapter`, and then advances `RawNode`.
- **Membership (`ConfChange` / `ConfChangeV2`):**
  - All membership changes go through the Raft log via `ConfChangeV2`.
  - Adding a new node MUST add it as a **Learner** (`ConfChangeType::AddLearnerNode`) first until its log/snapshot catches up, and only then promote it to **Voter** (`ConfChangeType::AddNode`), preventing transient quorum loss.
  - Multi-node replacements use `Raft-rs` joint consensus (`EnterJoint` -> `LeaveJoint`).
  - `ConfState` is persisted atomically with `HardState` and included in every snapshot.

### 2.9 Resource Budgets & Multi-Raft Future Batching Architecture

- **`ConsensusBudgets` (`M16-A`):**
  - `max_in_flight_proposals`: hard cap on unacknowledged proposals in the actor queue.
  - `max_in_flight_bytes`: hard cap on total uncommitted payload bytes.
  - `max_proposal_bytes`: hard cap on a single `ConsensusCommand`.
  - `max_append_entries_per_msg` / `max_size_per_msg`: bounds `RawNode` `MsgAppend` batch sizes.
  - `max_wal_bytes`: triggers compaction/snapshot or fails closed with `ErrorCode::ResourceLimit` if compaction cannot reclaim space.
  - `DiskFaultController`: fail-closed on `ENOSPC`, `EIO`, or torn/corrupted WAL frames.
- **Multi-Raft Future Batching (`M16-B` Preview — Not Implemented in `M16-A`):**
  - `M16-B` will drive multiple `RawNode` groups using `tikv/raft-rs`'s multi-group `Ready` batching pattern: sharded worker pools poll active `RawNode`s, batch `entries()`/`HardState` writes across groups into shared `GroupCommitter` `fsync`s, and multiplex outbound `eraftpb::Message`s over shared mTLS connections—avoiding task-per-group `fsync` storms.

---

## 3. Security Boundaries (`B03`)

All consensus transport, storage, and state-machine boundaries enforce fail-closed security controls:

1. **mTLS Node Identity:**
   - Inter-node Raft RPCs use TLS 1.3 (`rustls`) with mandatory mutual authentication (`WebPkiClientVerifier`) against a pinned cluster CA bundle.
   - Peer certificate SAN/CN is mapped to an authorized `NodeId`; any mismatch between the TLS-authenticated `NodeId` and `eraftpb::Message::from` is rejected and audited immediately.
2. **Cluster Identity Verification:**
   - Every RPC envelope carries `(cluster_id, group_id, epoch)`.
   - Inbound frames with an unknown `cluster_id`, mismatched `group_id`, or stale `epoch` are dropped before reaching `RawNode::step()`.
3. **AEAD Storage Protection (`ADR-0005`):**
   - All Raft WAL segments, `HardState` records, and snapshot files are encrypted at rest using **`XChaCha20-Poly1305`** (`AeadCipher`, 256-bit key, 192-bit `OsRng` nonce, 128-bit Poly1305 tag).
   - Plaintext storage is disabled by default; opening an encrypted directory without a valid key fails closed at startup.
4. **Authenticated Metadata (AAD):**
   - Unencrypted frame headers (`magic`, `format_version`, `cluster_id`, `group_id`, `frame_kind`, `term`, `index`, `seq`, `payload_len`) are bound as Associated Authenticated Data (AAD) into every AEAD `seal`/`open` operation.
   - Any header or ciphertext tampering causes AEAD tag verification to fail closed with `ErrorCode::Corruption`.
5. **CRC32 Accidental-Corruption Detection (Explicit Non-Cryptographic Scope):**
   - CRC32/CRC32C checksums are used **exclusively** for fast detection of accidental bit-rot, torn writes, or non-adversarial media corruption on inner framing/checksum checks.
   - **CRC32 is NOT cryptographic authentication or integrity.** It provides zero protection against an active attacker; cryptographic integrity and authenticity are provided solely by `XChaCha20-Poly1305` AEAD tags (at rest) and TLS 1.3 mTLS (in transit).
6. **Key Rotation & Recovery (`ADR-0007`):**
   - Raft WAL/snapshot DEKs are wrapped under a versioned KEK (`KeyHierarchy::rotate_kek()`) so online KEK rotation re-wraps `WrappedDek`s in $O(\#\text{DEKs})$ without rewriting historical Raft logs.
   - Keys use `ZeroizeOnDrop`, require regular files with `0o600` permissions on Unix, and remain separate from isolated cyber recovery vault keys (`FMC08`).
7. **Bounded Message Decoding & Malformed Input Rejection:**
   - Transport framing enforces `max_frame_bytes` **before** allocating buffers or invoking `protobuf`/`prost` decoding.
   - Malformed protobufs, negative/invalid indices, oversized `entries` batches, or invalid `ConfChange` payloads are rejected at the transport boundary with zero panics and never reach `RawNode::step()`.
8. **Tenant Isolation:**
   - While Raft consensus replicates infrastructure-level log entries for the group, every `ConsensusCommand` carries `tenant_id` / principal context where applicable.
   - `TenantRegistry`, RBAC, `RowFieldPolicy`, and `TenantQuota` (`ADR-0007`) are enforced deterministically at the query/IR/apply boundary so multi-tenant isolation is preserved identically on every replica.

---

## 4. Architecture Boundaries (`B04`)

### 4.1 In-Scope for `M16-A` (Single-Group Consensus Foundation)

`M16-A` delivers and qualifies **only** the single-group consensus foundation:
- Single `Raft-rs` `RawNode` group behind `VartaConsensus` (`propose`, `read_index`, `conf_change`, `status`, `shutdown`).
- Encrypted, `fsync`-ordered `RaftStorageAdapter` (`entries -> hard_state -> fsync -> advance -> apply -> applied_index -> advance_apply`).
- `ReadIndex` linearizable reads with `(term, leader_id)` leader fencing.
- Deterministic `request_id` deduplication and `UnknownCommit` reconciliation.
- Single-group `ConfChangeV2` (learner-first promotion, joint consensus) and bounded streaming snapshot installation.
- `HlcClock`, `DiskFaultController`, `ConsensusBudgets`, mTLS + AEAD + bounded decoding security boundaries.
- 15-scenario fault-injection matrix and `CBE-04` / `CBE-06` banking integrity tests.

### 4.2 Explicit Exclusions (`M16-B..E` — Out of Scope for `M16-A`)

The following capabilities are **explicitly excluded** from `M16-A` and remain gated on their respective subsequent milestones:

| Excluded Capability | Target Milestone | Reason Excluded from `M16-A` |
|---|---|---|
| **Multi-Raft orchestration & multi-group `Ready` batching** | `M16-B` | `M16-A` qualifies single-group correctness and `fsync` ordering first. |
| **Cross-shard SQL / VartaQL transactions (`2PC` coordinator)** | `M16-C` / `FMC06` | Requires replicated coordinator log + multi-group `M16-B`. |
| **Distributed Serializable Snapshot Isolation (cross-shard `M15` SSI)** | `M16-D` | Local `M15` SSI + HLC + `2PC` requires separate global serializability proof & validation. |
| **Distributed `TD02` VartaRules & `TD03` VartaUndo** | `M16-E` | Cross-shard invariant evaluation and distributed compensation depend on `M16-C`/`M16-D`. |
| **Automatic shard rebalancing, range splitting/merging, or placement driver** | `M16-B` / `P4` | Control-plane placement and live range migration are out of scope for consensus foundation. |
| **Distributed CoW branch merging (`M14` cross-node branch sync/merge)** | `P4` | `M14` temporal snapshots/branches are local-engine scoped until `M16-B..E` complete. |
| **Follower reads / unfenced clock-lease reads** | Post-`M16-A` (opt-in) | `M16-A` mandates quorum `ReadIndex` for all authoritative reads. |
