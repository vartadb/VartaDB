# M16-A Track H — Independent Review Package & Adversarial AI Review

> **Governance Notice:** `Independent Human Reviewer = PENDING`. The adversarial AI review summarized below was performed by an isolated read-only review subagent and **does NOT satisfy or replace the mandatory Independent Human Reviewer gate**.

## 1. Reviewer Package Index (14 Required Areas)

1. **Consensus Integration Architecture:** Single-owner OS thread (`varta-raft-{node_id}`) owning `RawNode<EncryptedRaftStorage>` + `BankingStateMachine` (`crates/varta-consensus/src/node.rs`).
2. **Raft-rs Fork Provenance:** `vartadb/raft-rs` @ `b0ab5ee60116a8c3ebddf4a484f6316087a17e09` (forked from `tikv/raft-rs` @ `b7a2521ac2fb5a68fab382eb62145f29ae1f4163`, `default-features = false`, `prost-codec`, `fxhash` removed).
3. **WAL Persistence & Recovery:** `EncryptedRaftStorage` (`storage.rs`) using XChaCha20-Poly1305 AEAD, 24-byte `OsRng` nonces, `Zeroizing` key, torn-tail truncation, and suffix truncation.
4. **Ready & LightReady Ordering:** `persist_ok`-gated `advance`/`advance_apply` and `persisted_messages` dispatch (`node.rs`).
5. **Snapshot Correctness:** Atomic temp-write + `fsync` + `rename`, `hard_state.commit >= snapshot_index`, `compact()` fail-closed bounds (`compact_idx <= applied_index && compact_idx <= snapshot_index`), and entry-term metadata lookup.
6. **Applied-State Durability:** `set_applied_and_sm_state` persisted before client/conf-change acknowledgement with rollback on `persist_meta_locked()` failure.
7. **Authentication & Node Identity:** mTLS (`rustls` + `WebPkiClientVerifier`) with exact DER-length-prefixed CN binding (`varta-node-{from_node}`), `to_node`, `epoch`, `cluster_id`, `group_id`.
8. **Deduplication Retention & Replay Contract:** Bounded FIFO `dedup_order` persisted across restarts in `SerializableState`, advancing `evicted_before_hlc_ms` (`ApplyOutcome::RetentionWindowExpired`).
9. **UnknownCommit Reconciliation:** `reconcile()` routes through `raw_node.read_index(...)` quorum barrier before returning `ReconciliationStatus::NotCommitted`.
10. **Audit & CDC Semantics:** `CommandOp::Noop` increments `diagnostic_audit_seq` only; committed business mutations increment `audit_seq` & `cdc_seq`.
11. **Scenario-Level Qualification:** `321/321` applicable mandatory M16-A scenarios `PASS_EXECUTED` (`M16_RAFT_RS_SCENARIO_COVERAGE_CLOSURE.json`).
12. **Fuzzing Limitations:** ASan-only on Linux GNU `nightly`; UBSan `NOT_RUN` (unsupported by `cargo-fuzz`); stateless codec fuzzing only (`M16_RAFT_RS_SANITIZER_QUALIFICATION.md`).
13. **Performance Regression Analysis:** `17.30 TPS` (`1242b28`) -> `11.30–12.24 TPS` (`fc91351`) / `15.68–17.11 TPS` mean `16.18 TPS` (`6886159ee6` isolated); caused by synchronous `set_applied_and_sm_state` `fsync` + full-SM JSON serialization (`3 leader_fsyncs/op`, `sm_apply_us` ~40% of p50).
14. **Residual Risk Register:** Updated in `M16_RAFT_RS_RESIDUAL_RISK_REGISTER.md`.

## 2. Adversarial AI Review Findings & Remediation Status (`fc91351` -> `6886159ee6`)

The isolated Adversarial AI Consensus Reviewer returned **`NO_GO` on `fc91351`** due to 6 Critical/High findings. Five were immediately remediated in `6886159ee6`; the remaining scalability/architecture items are tracked for `M16-B` / human review:

| Severity | Finding | Status on `6886159ee6` |
|---|---|---|
| **CRITICAL** | `reconcile()` omitted `ReadIndex` quorum barrier (`node.rs`) | **CLOSED** — `reconcile()` now issues `raw_node.read_index(...)` (`PendingRead` `ReadTarget::Reconcile`) before returning `NotCommitted` |
| **CRITICAL** | mTLS CN used raw substring match (`varta-node-1` matched `varta-node-10`) (`transport.rs`) | **CLOSED** — exact DER TLV length-prefixed CN match (`[0x0c/0x13, len, ...cn]`) |
| **HIGH** | Auto-snapshot used `raw_node.raft.term` instead of `storage.term(cur_applied)` (`node.rs`) | **CLOSED** — uses `raft::Storage::term(&storage, cur_applied)` |
| **HIGH** | `dedup_order` lost chronological FIFO order on `from_bytes()` (`state_machine.rs`) | **CLOSED** — `dedup_order` serialized explicitly in `SerializableState` |
| **HIGH** | `set_applied_and_sm_state` mutated RAM before `persist_meta_locked()` succeeded (`storage.rs`) | **CLOSED** — rolls back `applied_index`, `hard_state.commit`, `sm_state_bytes` on error |
| **HIGH** | `raft_wal.enc` disk compaction, `applied_ops` bounding, dynamic `ConfChange` `peer_txs`, `max_in_flight_bytes` | **OPEN (Tracked for M16-B / Human Review)** — bounded in M16-A static 3N/5N profile; tracked in `M16_RAFT_RS_RESIDUAL_RISK_REGISTER.md` |

## 3. Human Review Status

- **Independent Human Reviewer:** `PENDING`
