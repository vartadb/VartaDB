# Tracks L & M — `EP03-C` Gate Closure & `M16-B` Multi-Raft Closure

**Document ID:** `WAVE3-TRACK-LM-001`  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | `#![forbid(unsafe_code)]`  
**Consensus Backend:** `raft-rs` (`vartadb/raft-rs@b0ab5ee`, sole backend; OpenRaft = `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`)

---

## 1. Track L — `EP03-B` Acceptance & `EP03-C` Architecture Gate Closure

### `EP03-B` (PR #5) — **`GO` for Owner Merge**
- **Frozen Code:** `origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6` (frozen SHA `9b6afddde6c40e51740832767eae59cdd44db3a0`).
- **Verified Evidence:** `22` `varta-script` tests + `11` `ep03_b_resource_audit` regressions (`PASS`), `900s` Linux GNU ASan fuzzing (`vscript_pir_decode` `51,680,471` runs, `0` crashes; `vscript_parser` `PASS`), `15-min` soak (`37,934,468` ops, `peak_rss_kib = 4,000`), PR #5 CI `format_clippy`/`ubuntu-latest`/`windows-latest` (`PASS`).
- **Action:** Owner accept `VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE` and merge PR #5 into `phase-3-dev`.

### `EP03-C` (`VS-DB`) — **Stopped at `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE`**
- **Acyclic Boundary (`ADR-0022`):** `varta-script` depends only on `varta-types` via `CompileBinder` and `ScriptHost`, implemented by `varta-core`.
- **Zero String Interpolation (`VST-Q01`..`VST-Q07`):** Compile-time static literal SQL/VartaQL templates only; token-aware `:name` out-of-band binding; prepared `QueryHandle` cache invalidated fail-closed on DDL/RBAC/`RowFieldPolicy`/`TD02` changes.
- **Txn & Security (`VST-X01`..`VST-X10`, `VST-S01`..`VST-S08`):** Inherits caller `varta-txn` + `M14` branch with RYOW; `SECURITY INVOKER` only in V1; `RowFieldPolicy` + `VQL11` + `ChainedAuditLog` (`ADR-0016`) + committed-only `CdcStore`; WAL recovery **never** re-executes VartaScript.
- **Unified Budgets:** `1,000,000` fuel, `16 MiB` heap, `32` stack depth, `10,000` loop iterations, `100` queries/call, `5s` deadline, `1,000` rows / `4 MiB` streaming result cap; `check_cancelled()` safe-points.
- **Gate Items Awaiting Owner Sign-Off:** (1) Merge PR #5; (2) `FieldType::Date` vs `Timestamp`; (3) `VST-X09` standalone `WRITE` idempotency scope for `EP03-D`; (4) confirm `TD03` (`VST-X10`) gate.

---

## 2. Track M — `M16-B` Multi-Raft Closure (`ADR-0025` & `MRFT-01..14`)

**Status:** `DESIGN_AND_TEST_SPEC_COMPLETE` (`CONDITIONAL_GO` — gated on `M16-A` owner closure & `ADR-0025` approval).

### `ADR-0025` Normative Decisions
1. **Sharded `RawNode` Actor Pool:** `N_sched <= num_cpus` single-owner shards (`group_id % N_sched`), zero `Arc<Mutex<RawNode>>`; `entries()`/`hs()`/`snapshot()` `fsync`ed on `spawn_blocking` before `RawNode::advance(ready)` and `persisted_messages()`.
2. **Fairness & Priority:** Coalesced `100 ms` tick + quiescent hibernation; weighted fair round-robin; Group `0` + heartbeats/votes/`ConfChange`/`ReadIndex` preempt bulk `propose()`.
3. **Metadata Group `0` & Tombstones:** Authoritative `NodeRegistry`, `GroupDirectory`, `PlacementEpoch`, `DeletedGroupTombstones` `(group_id, final_epoch)`; stale epochs fail closed (`ErrorCode::EpochMismatch`).
4. **Shared mTLS Transport:** Multiplexed per-peer TLS 1.3 (`WebPkiClientVerifier`); frame header validated fail-closed before `RawNode::step()`.
5. **Fault Isolation & Cross-Group Boundary:** Group `k` corruption faults only Group `k`; `ENOSPC`/KMS/Group `0` fails closed node-wide; cross-group txns fail closed (`UnsupportedFeature`) until `M16-C`.

### `M16-A` Adversarial Remedies Carried Forward (`RR-M16A-ADV-01..03`)
- `RR-M16A-ADV-01`: **Jittered WAL Disk Compaction** — truncate WAL only after `snapshot` `fsync` + durable `applied_index`, jittered across groups.
- `RR-M16A-ADV-02`: **Bounded `applied_ops` & Dedup Table** — capped `max_dedup_entries` / `max_dedup_bytes` ring buffer; excess proposals fail closed (`ResourceLimit`).
- `RR-M16A-ADV-03`: **Per-Peer In-Flight Byte Limits** — bounded `max_inflight_msgs_per_peer` / `max_inflight_bytes_per_peer` + `OutboundTransportBudget`; prevents OOM on blackholed peers.

### Executable Test-First Suite (`MRFT-01`..`MRFT-14`, All `NOT_RUN`)
- `MRFT-01`: Fairness & Group `0` `ReadIndex` under Group `1` saturation.
- `MRFT-02`: 8-follower simultaneous snapshot storm bandwidth/concurrency cap.
- `MRFT-03`: Shared mTLS transport 5-vector auth/spoof/epoch rejection before `RawNode::step()`.
- `MRFT-04`: Single-group WAL corruption (`Group 7` faulted; `!= 7` `RPO = 0`).
- `MRFT-05`: Group `0` leader `SIGKILL` + `EpochMismatch` fencing.
- `MRFT-06`: Cross-group txn fail-closed (`UnsupportedFeature`).
- `MRFT-07`: Per-group `elle` `:strict-serializable` + `ChainedAuditLog` + `CdcStore` parity under chaos.
- `MRFT-08`: Deleted group tombstone `(12, final_epoch)` replay fencing.
- `MRFT-09`: `Learner` -> `Voter` -> `transfer_leader()` -> remove replica rebalancing (`RPO = 0`).
- `MRFT-10`: `RR-M16A-ADV-01` mid-compaction `SIGKILL` recovery (`<= 2x` retention).
- `MRFT-11`: `RR-M16A-ADV-02` `20k` unique `client_req_id` bounded dedup RSS.
- `MRFT-12`: `RR-M16A-ADV-03` blackholed peer `N3` bounded outbound queue & flat `N1` RSS.
- `MRFT-13`: Node-wide `ENOSPC` / KMS fail-closed admission.
- `MRFT-14`: `500` idle quiescent groups + `propose()` wakeup SLA.
