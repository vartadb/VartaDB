# M16-A0 Architecture Hardening Report (`A01`–`A07`)

- **Status:** `COMPLETE` (`STOP` at **`PHASE_3_M16_A_IMPLEMENTATION_APPROVAL_GATE`**)
- **Date:** 2026-12-16
- **Branch:** `p3/m16-a-architecture-spike`
- **Baseline:** `0e6ab25703e1aaaa09cc1bbef50d8bfff422a977` (workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`)
- **Isolation Guarantee:** Zero edits to `crates/`, workspace `Cargo.toml`, `Cargo.lock`, or `fuzz/`. All consensus spike code lives in standalone `tools/m16_consensus_spike/` (`#![forbid(unsafe_code)]`, pure Rust `std`).

---

## 1. Completed Deliverables (`A01`–`A07`)

| Task | Deliverable | Path | Status |
|---|---|---|---|
| `A01`–`A03`, `A06` | Hardened `ADR-0023` | [0023-m16-distributed-database.md](../adr/0023-m16-distributed-database.md) | `PROPOSED` |
| `A01`–`A03`, `A06` | M16 Architecture & Approval Package | [M16_ARCHITECTURE_PACKAGE.md](M16_ARCHITECTURE_PACKAGE.md) | `PROPOSED` |
| `A01` | M16 Architecture Approval Report | [M16_ARCHITECTURE_APPROVAL_REPORT.md](M16_ARCHITECTURE_APPROVAL_REPORT.md) | `COMPLETE` |
| `A04` | Consensus Dependency Assessment (10 dimensions) | [M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md](M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md) | `COMPLETE` |
| `A05` (TLA+) | Formal TLA+ Specification & Config | [M16Consensus.tla](../../tools/m16_consensus_spike/M16Consensus.tla), [M16Consensus.cfg](../../tools/m16_consensus_spike/M16Consensus.cfg) | `COMPLETE` |
| `A05` (Rust) | Explicit-State Model Checker + 3-Voter Prototype | `tools/m16_consensus_spike/` | `PASS` |
| `A05` (Logs) | Raw Spike Execution Log | [m16_a0_spike.log](../benchmarks/m16_a0_spike.log) | `CAPTURED` |
| `A07` | M16-A0 Hardening Report (this file) | [M16_A0_ARCHITECTURE_HARDENING_REPORT.md](M16_A0_ARCHITECTURE_HARDENING_REPORT.md) | `COMPLETE` |

---

## 2. Formal Model Checker & 3-Voter Prototype Results (`A05`)

Because `tlc` and `alloy` are not installed in this environment, both a formal TLA+ specification (`M16Consensus.tla` + `.cfg`) and an executable Rust explicit-state formal model checker + 3-voter deterministic fault-injection suite (`tools/m16_consensus_spike/`) were implemented and executed.

- **Explicit-State Model Checker (`max_term=2`, `max_log_len=2`, `max_crashes=1`, `max_dups=1`, `max_drops=2`, `max_inflight=6`, `max_states=250000`):**
  - **Status:** `PASS` (0 invariant violations)
  - **States Explored:** `250,000`
  - **Transitions Explored:** `3,428,800`
  - **Max BFS Depth:** `8`
  - **Observed Events:** `elections_observed=204,642`, `commits_observed=1,704`, `acks_observed=120`, `crashes_observed=384,357`
  - **Elapsed:** `73,248 ms`
  - **Invariants Verified on Every State:** `ElectionSafety`, `LogMatching`, `LeaderCompleteness`, `StateMachineSafety` (`applied_index <= commit_index`), `AcknowledgedCommitPreserved`.

- **3-Voter Fault-Injection Simulation Suite (`8/8 PASS`):**
  1. `S1_normal_quorum_commit_and_apply_ordering` — `PASS` (`leader=0 commit_idx=1 applied_idx=1`; no ack before apply)
  2. `S2_partition_minority_fail_closed_and_stale_leader_fencing` — `PASS` (isolated leader fenced, minority cannot commit, majority elects higher term, uncommitted entry truncated on heal)
  3. `S3_read_index_enforced_and_fails_closed_on_partition` — `PASS` (`healthy=Ok(1)`, `partitioned=Err(QuorumUnavailable)`, `follower=Err(NotLeader)`)
  4. `S4_duplicate_and_idempotency_replay` — `PASS` (duplicate delivery & client retry deduplicated; mismatched payload rejected with `IdempotencyConflict`)
  5. `S5_crash_recovery_durable_log_and_applied_index` — `PASS` (`recovered_applied_idx=2 history_len=2`)
  6. `S6_rolling_crashes_preserve_acknowledged_commits` — `PASS` (`all_nodes_applied_idx=[3,3,3]`)
  7. `S7_atomic_snapshot_install_and_corruption_rejection` — `PASS` (corrupt snapshot rejected with `applied_index=0`; valid snapshot installed `node2_snapshot_idx=3 node2_applied_idx=3`)
  8. `S8_overload_backpressure_budget_enforcement` — `PASS` (`third=Err(Overloaded)`, freed after apply `after_apply=Ok(3)`)

---

## 3. Residual Risk Register

| Risk ID | Risk Description | Severity | Mitigation / Gate |
|---|---|---|---|
| **R-M16-01** | `tlc` / `alloy` not installed locally; TLA+ spec was not directly executed by TLC. | `Medium` | Exhaustive Rust explicit-state model checker (`250k` states, `3.43M` transitions) verified all safety invariants; run `tlc` in CI/docker before `M16-B` exit. |
| **R-M16-02** | `openraft` `0.9.x` `cargo audit` / `cargo deny check` not yet run because `Cargo.toml` was intentionally left untouched. | `Low` | Mandatory audit gate before adding `openraft` to `crates/varta-cluster/Cargo.toml` in `M16-A`. |
| **R-M16-03** | Cross-shard SSI (`M16-D`) introduces distributed `2PC + Raft` deadlock/livelock and `HLC` skew sensitivity. | `High` | Explicitly gated out of `M16-A..C`; requires fail-closed `Prepared` durability, `max_pending_2pc_txns=256`, `prepare_timeout_ms=5000`, and `M16-E` Jepsen/Elle validation. |
| **R-M16-04** | 5-node `2/2/1` multi-site profile has higher WAN RTT sensitivity than 3-voter local HA. | `Medium` | Default is 3 voters; 5-node `2/2/1` is separately qualified in `M16-E` per `ADR-0012` / `ADR-0023`. |

---

## 4. Gate Stop: `PHASE_3_M16_A_IMPLEMENTATION_APPROVAL_GATE`

**STOP.** No `M16` production code (`crates/varta-cluster`, `varta-core`, `varta-storage`, `varta-txn`) is implemented or authorized until the project owner:
1. Approves hardened `ADR-0023` and `M16_ARCHITECTURE_PACKAGE.md`.
2. Approves pinned `openraft` (`0.9.x`) per `M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md`.
3. Confirms default 3-voter quorum and `A06` numeric budgets.
4. Authorizes `M16-A` implementation branch start.
