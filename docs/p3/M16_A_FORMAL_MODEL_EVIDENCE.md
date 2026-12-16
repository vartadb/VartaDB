# M16-A Formal Model-Checker Evidence & OpenRaft Diff (`A05`)

- **Date:** 2026-12-16
- **Milestone:** `M16-A` (`varta-consensus` `0.2.0-dev`, `openraft = "0.9.26"`)
- **Spike Package:** [tools/m16_consensus_spike/](../../tools/m16_consensus_spike/)
- **Raw Execution Log:** [docs/benchmarks/m16_a0_spike.log](../benchmarks/m16_a0_spike.log)

---

## 1. TLC & Explicit-State Model-Checker Status

| Tool / Verifier | Status | Scope / Bounds | Outcome |
|---|---|---|---|
| **TLC (`M16Consensus.tla`)** | `NOT_RUN` | TLA+ specification authored in `tools/m16_consensus_spike/M16Consensus.tla` + `.cfg` | `tlc` binary not installed in environment |
| **Rust Explicit-State Model Checker** | `PASS` (bounded) | `max_term=2`, `max_log_len=2`, `max_crashes=1`, `max_dups=1`, `max_drops=2`, `max_inflight=6`, `max_states=250,000` | State cap reached at `250,000` states (`3,428,800` transitions, `max_depth=8`, `73,248 ms`); `0` invariant violations |

### Verified Safety Invariants (Across All 250,000 Explored States)
1. `ElectionSafety` (at most one leader per term)
2. `LogMatching` (prefix agreement on `(index, term)`)
3. `LeaderCompleteness` (committed entries present in all future leaders' logs)
4. `StateMachineSafety` (`applied_index <= commit_index`)
5. `AcknowledgedCommitPreserved` (acknowledged client commits never lost across crashes/drops/dups)

---

## 2. Model Assumptions

- **Static 3-Voter Group:** Fixed 3-node quorum (`2/3` majority); dynamic membership reconfiguration (`C_old,new`) is deferred to `M16-B`.
- **Bounded Fault Budget:** At most 1 node crash, 1 duplicate delivery, and 2 message drops within `max_term=2`, `max_log_len=2`, `max_inflight=6`.
- **BFS State Cap:** Exploration terminated at `max_states=250,000` (`max_depth=8`), so states beyond depth 8 or outside the term/log bounds are not exhaustively covered by the spike checker and are instead exercised via the 15 OpenRaft fault-injection tests (`crates/varta-consensus/tests/m16a_openraft_fault_injection.rs`).

---

## 3. Abstract Model vs. `openraft` (`0.9.26`) Implementation Differences

| Dimension | Abstract Model (`tools/m16_consensus_spike`) | `varta-consensus` (`openraft = "0.9.26"`) |
|---|---|---|
| **Storage Architecture** | Single in-memory/simulated state struct | Split `RaftLogStorage` (`FileLogStorage`) + `RaftStateMachine` (`FileStateMachine`) via `openraft` `storage-v2` with `LogFlushed` callback and atomic `fsync` temp-file rename |
| **Vote & Term Fencing** | Integer `(term, voted_for)` | `openraft::Vote<NodeId>` (`leader_id`, `committed` flag) persisted before RPC response |
| **Linearizable Reads** | Synchronous quorum ping check | `Raft::ensure_linearizable()` (`ReadIndex` quorum heartbeat + `applied_index >= read_index` barrier) bounded by `read_index_timeout_ms` |
| **Idempotency & Reconciliation** | Abstract `dedup` map | Bounded `dedup` table (`max_dedup_entries=10,000`) in `FileStateMachine` + `reconcile_request()` behind `ReadIndex` returning `Committed` / `NotCommitted` |
| **Backpressure & Queues** | Fixed `max_inflight` counter | `Semaphore(max_inflight_proposals=1024)` + `AtomicUsize(max_inflight_raft_bytes=32 MiB)` failing closed with `ConsensusError::Busy` |
| **Time Ordering** | Logical step counter | Bounded `HlcClock` (`max_clock_skew_ms=250 ms`, `hard_max_clock_skew_ms=500 ms`) with rollback resistance & restart persistence |
