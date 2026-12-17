# M16-A Raft-rs Independent Safety Audit (`Track C`)

- **Document ID:** `M16-RAFT-RS-SAFETY-AUDIT`
- **Branch / Worktree:** `p3/m16-a-evidence-hardening` (`/Users/daniel/DEV/VartaDB-wt-m16a-evidence-hardening`)
- **Historical Audited Candidate SHA:** `1242b28923bce36b10af8f5ae7015fd82b8a100b` (superseded)
- **Current Consolidated Candidate SHA:** `fc91351d3b63a01cf38b137a22d7f0b9f3780354` (`p3/m16-a-raft-rs-foundation`, PR #7)
- **Audited Sources:** `crates/varta-consensus/src/{node,storage,state_machine,transport,codec,types,lib}.rs`
- **Overall Verdict:**
  - **On `1242b28` (historical):** `CONDITIONAL_PASS_WITH_CONFIRMED_DEFECTS` (`DEF-01`..`DEF-05` confirmed).
  - **On `fc91351` (consolidated):** `DEF-01`..`DEF-05C` **CLOSED** and verified by `cargo test -p varta-consensus --all-features --tests` (**35/35 PASS**: 5 `m16a_banking_tests`, 11 `m16a_matrix_tests`, 8 `m16a_mutation_tests` killing `MUT-01..08`, 11 `m16a_safety_audit_tests`), plus `storage.rs` snapshot `hard_state.commit >= snapshot_index` / `applied_index` floor and `transport.rs` `flush().await` + `TrySendError::Closed` reader-socket shutdown fix.

> [!NOTE]
> **Consolidation Closure (`fc91351d3b63a01cf38b137a22d7f0b9f3780354`):**
> - `DEF-01` (`node.rs`): `advance`/`advance_apply` and `light_rd` committed entry application are strictly gated on `persist_ok` and durable snapshot installation.
> - `DEF-02` (`storage.rs`): `EncryptedRaftStorage::open()` truncates conflicting suffix entries (`>= entry.index`) on WAL replay and enforces `hard_state.commit >= snapshot_index` / `applied_index`.
> - `DEF-03` (`storage.rs`): `EncryptedRaftStorage::open()` truncates torn trailing WAL frames on disk before subsequent appends.
> - `DEF-04` (`node.rs`): `ActorReq::Reconcile` executes a `ReadIndex` barrier / applied-index check before returning `NotCommitted`.
> - `DEF-05A` (`transport.rs`): mTLS binds peer cert CN (`varta-node-{id}`) to `frame.from_node`/`msg.from`, checks `frame.to_node == node_id` and `frame.epoch`, and flushes writes + breaks on `TrySendError::Closed`.
> - `DEF-05B` (`node.rs` / `storage.rs`): `set_applied_and_sm_state` errors fail closed prior to client acknowledgement.
> - `DEF-05C` (`types.rs` / `state_machine.rs`): `dedup` tracks `evicted_before_hlc_ms` retention watermark and returns `ApplyOutcome::RetentionWindowExpired` for expired request IDs instead of silently re-executing.

---

## 1. Confirmed Production Defects Summary

| Defect ID | Severity | Component | Location | Summary |
|---|---|---|---|---|
| `DEF-01` | **HIGH** | `Ready` / `LightReady` | `node.rs:493-502, 579-593` | `raw_node.advance(ready)` is called even when `persist_ok == false` or snapshot install fails, and `light_rd.take_committed_entries()` is applied without gating on `persist_ok`. |
| `DEF-02` | **HIGH** | WAL Replay | `storage.rs:228-264` | `EncryptedRaftStorage::open()` replays `raft_wal.enc` via `entries.insert(entry.index, entry)` without truncating conflicting suffix entries (`>= entry.index`), unlike `append_and_persist` (`storage.rs:372-380`). |
| `DEF-03` | **HIGH** | Torn WAL Tail | `storage.rs:228-245` | `EncryptedRaftStorage::open()` breaks on a torn trailing WAL frame in memory without truncating the torn tail on disk; subsequent `append(true)` writes after the torn tail, causing a second restart to fail closed with `CorruptData`. |
| `DEF-04` | **MEDIUM** | `Reconcile` | `node.rs:305-318` | `ActorReq::Reconcile` returns `NotCommitted` on a leader when `request_id` is absent from `sm.dedup`, without a `ReadIndex` barrier or checking `applied_index >= commit_index`. |
| `DEF-05` | **MEDIUM** | Transport / Meta / Dedup | `transport.rs:152-177`, `node.rs:754-758`, `state_machine.rs:405-409` | (a) mTLS verifies cluster CA but does not bind peer cert CN (`varta-node-{id}`) to `frame.from_node`/`msg.from` or check `frame.to_node == node_id` / `frame.epoch`; (b) `set_applied_and_sm_state` error is ignored after client ack; (c) `dedup` evicts lexicographically smallest key rather than FIFO/LRU. |

---

## 2. 12-Point Independent Audit

### 2.1 `Ready` / `LightReady` Order (`node.rs:486-617`)
- **Observed Behavior:**
  1. `ready.take_messages()` is dispatched immediately at `node.rs:490` (non-persisted messages).
  2. `ready.snapshot()` (if non-empty) is installed via `storage.apply_or_save_snapshot(..., true)` and `BankingStateMachine::from_bytes(...)` at `node.rs:493-502`.
  3. `storage.append_and_persist(ready.entries(), ready.hs())` runs at `node.rs:516`.
  4. `apply_committed_entries` runs at `node.rs:534-542` only if `persist_ok == true`.
  5. `ready.take_persisted_messages()` is dispatched at `node.rs:553-555` only if `persist_ok && !already_sent`.
  6. `raw_node.advance(ready)` runs at `node.rs:579`, followed by `light_rd.take_messages()`, `light_rd.take_committed_entries()`, and `raw_node.advance_apply()`.
- **Finding (`DEF-01`):** If `apply_or_save_snapshot` fails (`node.rs:495`) or `append_and_persist` fails (`node.rs:517-520`, `persist_ok = false`), `raw_node.advance(ready)` is still invoked at `node.rs:579`, advancing `raft-rs` internal stable/persisted state past unpersisted entries/HardState, and `light_rd.take_committed_entries()` at `node.rs:582` is not gated by `persist_ok`. **Remediation:** Halt/step-down or retry `Ready` without calling `raw_node.advance(ready)` whenever snapshot install or WAL/HardState persistence fails.

### 2.2 WAL / `HardState` Persistence (`storage.rs:165-398`)
- **Observed Behavior:**
  - `raft_wal.enc` uses `VRTW || len[4] || crc32[4] || XChaCha20-Poly1305(Entry)` with domain-separated AAD (`cluster_id || group_id || node_id || "wal"`), followed by `f.sync_all()`.
  - `HardState` is serialized into `PersistedMeta` and written via `atomic_write_and_fsync` (`raft_meta.tmp` -> `f.sync_all()` -> `fs::rename` -> `dir.sync_all()`) with AAD `... || "meta"`.
- **Finding (`DEF-02`):** In `append_and_persist` (`storage.rs:372-380`), conflicting suffix entries `>= first_new.index` are removed from `g.entries` in memory. However, `raft_wal.enc` is append-only, and `EncryptedRaftStorage::open()` (`storage.rs:262`) only calls `entries.insert(entry.index, entry)` without removing `> entry.index` when an entry overwrites an earlier index. On a second restart after a Raft log conflict/overwrite with a shorter suffix, stale uncommitted entries at higher indices can reappear.

### 2.3 `persisted_messages` After `fsync` (`node.rs:504-555`)
- **Observed Behavior:** Under normal builds (`#[cfg(not(feature = "mutation_test"))]` or `mut02_wrong_persist_order == false`), `ready.take_persisted_messages()` is strictly gated on `persist_ok == true` after `storage.append_and_persist()` completes `f.sync_all()` for WAL and `atomic_write_and_fsync()` for `HardState`.
- **Verdict:** **PASS** (provided `DEF-01` is fixed so `Ready` cannot advance on `persist_ok == false`).

### 2.4 `applied_index` / State Machine (`node.rs:681-759`, `storage.rs:467-485`, `state_machine.rs`)
- **Observed Behavior:**
  - `apply_committed_entries` skips `entry.index <= last_applied`, applies `EntryConfChange`, `EntryConfChangeV2`, and `EntryNormal` sequentially, and breaks immediately on `sm.apply` `Err(e)` without advancing `last_applied`.
  - After the loop, `storage.set_applied_and_sm_state(last_applied, sm_bytes)` updates `g.applied_index` and `g.sm_state_bytes` in memory (`storage.rs:477-478`) and calls `persist_meta_locked()`.
- **Finding (`DEF-05b`):** `node.rs:756` discards the `Result` (`let _ = storage.set_applied_and_sm_state(...)`) after `pending_proposals` waiters were already acknowledged (`node.rs:733`). Because the committed entries are already durable in `raft_wal.enc`, crash recovery replays them deterministically from the last persisted `applied_index`; however, `storage.set_applied_and_sm_state` updates in-memory `g.applied_index` before `persist_meta_locked()` succeeds, so an ignored `StorageIo` error leaves in-memory `applied_index` ahead of on-disk `raft_meta.enc`.

### 2.5 Client Acks (`node.rs:368-387, 732-734`)
- **Observed Behavior:** `Propose` registers a `PendingProposal` in `pending_proposals` and only sends `Ok(resp)` inside `apply_committed_entries` after quorum commit, WAL/`HardState` `fsync`, and `BankingStateMachine::apply()` success. Expired proposals return `ConsensusError::UnknownCommit`.
- **Verdict:** **PASS** (for `apply_committed_entries` path; `mut01_early_ack` is strictly gated behind `#[cfg(feature = "mutation_test")]`).

### 2.6 Deduplication / `UnknownCommit` Reconciliation (`state_machine.rs:151-174, 405-410`, `node.rs:305-318`)
- **Observed Behavior:**
  - `BankingStateMachine::apply` deduplicates by `(tenant_id, request_id)` and `op_digest()`: identical digest returns cached `prev_resp`, differing digest returns `ApplyOutcome::IdempotencyConflict`.
- **Findings (`DEF-04`, `DEF-05c`):**
  - `DEF-04`: `ActorReq::Reconcile` (`node.rs:305-318`) returns `ReconciliationStatus::NotCommitted` immediately if `(tenant_id, request_id)` is not in `sm.dedup` and `raw_node.raft.state == StateRole::Leader`, without a `ReadIndex` barrier or checking `applied_index >= commit_index`. A newly elected leader that has not yet finished applying committed entries up to `commit_index` can falsely report `NotCommitted`.
  - `DEF-05c`: `self.dedup` eviction (`state_machine.rs:405-409`) removes `self.dedup.keys().next()` (lexicographically smallest `(tenant_id, request_id)`), which is deterministic across replicas but can evict newly inserted keys with lexicographically small IDs.

### 2.7 Audit / CDC Sink Recovery (`state_machine.rs:176-203, 382-392`, `node.rs:736-745`)
- **Observed Behavior:** `fail_next_audit_sink` and `fail_next_cdc_sink` are checked before any balance/KV/sequence mutation in `BankingStateMachine::apply`. Failure returns `ConsensusError::StorageIo`, `apply_committed_entries` breaks without advancing `last_applied`, and on recovery `raft-rs` replays from `applied_index + 1` so `audit_seq` and `cdc_seq` remain 1:1 with committed `Applied` ops.
- **Verdict:** **PASS** (verified by `safety_crash_boundaries_audit_cdc_fail_closed_and_torn_wal_tail`).

### 2.8 Snapshots & WAL Compaction (`storage.rs:401-454`, `node.rs:492-502, 595-616`)
- **Observed Behavior:**
  - Periodic snapshots trigger at `cur_applied - cur_snap >= snapshot_threshold_entries`, encrypting `Snapshot` with `domain_aad(..., b"snap")` via `atomic_write_and_fsync`, then `persist_meta_locked()`, then `storage.compact(compact_to)`.
  - Snapshot installation (`is_install = true`) updates `conf_state`, `applied_index`, `sm_state_bytes`, removes `entries <= meta.index`, and restores `BankingStateMachine`.
- **Observation:** `storage.compact()` only removes entries from `g.entries` in memory; `raft_wal.enc` on disk is not rewritten/truncated until future WAL compaction is implemented (safe for correctness since `Storage::entries` returns `StorageError::Compacted` for `low <= snap_idx`, though disk usage grows monotonically).

### 2.9 Stale Leader / Quorum Loss (`node.rs:226-228, 328-339, 414-425, 447-458, 646-656`)
- **Observed Behavior:** `RaftConfig` sets `check_quorum: true`, `pre_vote: true`, and `read_only_option: ReadOnlyOption::Safe`. `Propose`, `ReadIndex`, and `ConfChange` all enforce `raw_node.raft.state == StateRole::Leader` (`NotLeader` otherwise). Isolated leaders step down after `election_timeout` and expire pending proposals with `UnknownCommit`.
- **Verdict:** **PASS**.

### 2.10 `ConfChangeV2` / Joint Consensus (`node.rs:442-474, 696-723, 761-802`, `codec.rs:130-156`)
- **Observed Behavior:** `MembershipChange::JointReplace` configures `ConfChangeTransition::Auto` with `AddNode` and `RemoveNode` entries; applied changes persist `ConfState` via `storage.set_conf_state(cs)`. `decode_conf_change_v2` rejects `node_id == 0` and duplicate `node_id`s.
- **Verdict:** **PASS**.

### 2.11 mTLS Certificate Identity Binding (`transport.rs:37-116, 147-232`, `codec.rs:180-212`)
- **Observed Behavior:** `build_mtls_configs` builds a cluster-scoped Ed25519 CA from `encryption_key` (`varta-cluster-{cluster_id}-ca`) and per-node certs (`varta-node-{node_id}`), enforcing `WebPkiClientVerifier` on the server and root verification on the client. `decode_transport_frame` verifies `TRANSPORT_MAGIC`, `TRANSPORT_VERSION`, `cluster_id`, `group_id`, and `decode_raft_message`.
- **Finding (`DEF-05a`):** `start_mtls_transport` does not inspect the peer's TLS client certificate CN/SAN to verify it matches `frame.from_node`/`msg.from`, and `decode_transport_frame` does not verify `frame.to_node == node_id` or `frame.epoch == epoch`. While rogue clusters are rejected at TLS handshake, a compromised node within the same cluster CA could spoof `from_node` in `TransportFrame`.

### 2.12 Disk-Full / `fsync` / Partial-Write Recovery (`storage.rs:93-127, 220-265, 315-398`)
- **Observed Behavior:** `raft_meta.enc` and `raft_snap.enc` use `atomic_write_and_fsync` (`.tmp` + `f.sync_all()` + `fs::rename` + `dir.sync_all()`). `raft_wal.enc` frames are protected by `WAL_FRAME_MAGIC`, `len`, `crc32_accidental_corruption`, and `XChaCha20-Poly1305` AEAD.
- **Finding (`DEF-03`):** `EncryptedRaftStorage::open()` (`storage.rs:228-245`) breaks out of the WAL replay loop on an incomplete trailing frame (`raw.len() - offset < 12` or `raw.len() - offset < 12 + len`), leaving the torn bytes at the end of `raft_wal.enc` on disk. When the reopened node subsequently appends new entries (`OpenOptions::append(true)`), the new frames are written *after* the torn tail, causing a second restart to fail closed with `CorruptData("WAL bad magic")` or `CorruptData("WAL frame CRC32 mismatch")`. **Remediation:** Truncate `raft_wal.enc` to `offset` (and `fsync` + `dir.sync_all()`) whenever `open()` stops at a torn trailing frame.
