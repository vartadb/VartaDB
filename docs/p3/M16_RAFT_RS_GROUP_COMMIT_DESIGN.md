# M16-A Raft-rs Group-Commit Design & `fsync` Reconciliation (`Track D`)

- **Document ID:** `M16-RAFT-RS-GROUP-COMMIT-DESIGN`
- **Branch / Worktree:** `p3/m16-a-evidence-hardening` (`/Users/daniel/DEV/VartaDB-wt-m16a-evidence-hardening`)
- **Candidate SHA:** `1242b28923bce36b10af8f5ae7015fd82b8a100b`
- **Status:** `DESIGN_ONLY` (No production performance edits in `M16-A` evidence hardening)

---

## 1. Preserved Preliminary Consensus Baseline (`SINGLE_HOST_LOCAL`)

All preliminary measurements below were captured on local macOS `arm64` APFS with `XChaCha20-Poly1305` AEAD WAL + `fsync` + mTLS enabled (`SINGLE_HOST_LOCAL`, not multi-host cluster performance):

| Workload / Profile | Metric | Observed Value | Notes |
|---|---|---:|---|
| Single-client write (`1` client) | Throughput | **17.30 TPS** | ~57.8 ms/op, dominated by sequential per-op `sync_all()` barriers |
| Concurrent write (`128` clients, mean) | Throughput | **802.40 TPS** | Batching via `req_rx` 64-item drain amortizes `fsync` across concurrent proposals |
| Concurrent write (`128` clients, peak) | Throughput | **1,074.31 TPS** | Peak batch window |
| Linearizable read (`ReadIndex`) | Throughput | **1,171.68 TPS** | Zero WAL/meta `fsync` on read path; quorum heartbeat barrier only |
| Sequential 250-transfer Stage 5 baseline (`M16_RAFT_RS_FINAL_ACCEPTANCE_REPORT.md`) | Throughput (3 reps) | **13.84 / 13.92 / 13.13 TPS** | `p50=65.87–70.39ms`, `p95=92.51–167.37ms`, `p99=127.93–185.89ms` |

---

## 2. Raw `fsync` Counter Reconciliation (`WAL` + `meta` + `dir.sync_all()`)

Inspecting `crates/varta-consensus/src/storage.rs` and `crates/varta-consensus/src/node.rs` reconciles the exact relationship between the instrumented `DiskFaultController::fsync_calls` counter and raw OS `sync_all()` (`fsync` / `F_FULLFSYNC` on macOS) syscalls:

1. **`storage.rs:93-127` (`atomic_write_and_fsync`):**
   - Writes payload to `<file>.tmp`, calls `f.sync_all()` (**1st raw OS `sync_all()`**).
   - Renames `<file>.tmp` -> `<file>`.
   - Opens parent directory and calls `dir.sync_all()` (**2nd raw OS `sync_all()`**).
   - Increments `faults.fsync_calls` by **`+1`** (logical operation count, **not** raw syscall count).
2. **`storage.rs:315-398` (`append_and_persist`):**
   - When `!entries.is_empty()`: appends AEAD-encrypted `VRTW` frames to `raft_wal.enc`, calls `f.sync_all()` (**1 raw OS `sync_all()`**), increments `faults.fsync_calls` by **`+1`**.
   - When `hard_state.is_some()`: calls `persist_meta_locked()` -> `atomic_write_and_fsync(raft_meta.enc)` (**2 raw OS `sync_all()`** calls, `faults.fsync_calls += 1`).
3. **`node.rs:754-758` (`apply_committed_entries`):**
   - Calls `storage.set_applied_and_sm_state(last_applied, sm_bytes)` -> `persist_meta_locked()` -> `atomic_write_and_fsync(raft_meta.enc)` (**2 raw OS `sync_all()`** calls, `faults.fsync_calls += 1`).

### Per-Write-Cycle Summary

| Path | `faults.fsync_calls` Increment | Raw OS `sync_all()` Syscalls | Breakdown |
|---|---:|---:|---|
| Write `Ready` (entries + `HardState` + SM apply) | **3** | **5** | `1` WAL `f.sync_all()` + `2` (`meta.tmp` + `dir`) for `HardState` + `2` (`meta.tmp` + `dir`) for `applied_index`/SM |
| Write `Ready` (entries + SM apply, unchanged `HardState`) | **2** | **3** | `1` WAL `f.sync_all()` + `2` (`meta.tmp` + `dir`) for `applied_index`/SM |
| `ReadIndex` barrier | **0** | **0** | Heartbeat quorum only; no disk writes |

On macOS APFS (`F_FULLFSYNC` / barrier flush), 3–5 sequential `sync_all()` calls per single-client write round-trip directly account for ~58 ms/op (~17.30 TPS). Under 128-client concurrency, `run_raft_actor` (`node.rs:267`) drains up to 64 `ActorReq`s per loop iteration into a single `Ready`, amortizing those 3–5 `sync_all()` calls across the batch (~802.40 TPS mean).

---

## 3. Future Controlled Qualification Plan (`M16-B` / Post-Hardening)

Before claiming production throughput/latency SLAs, execute the controlled qualification matrix using `release` builds with fixed-seed workloads:

- **Phases per Run:** `60s` warmup (discarded from steady-state percentiles) -> `300s` steady-state measurement -> clean shutdown + `LedgerOracle` reconciliation.
- **Repetitions:** `3` independent repetitions per cell (report median + min/max across reps).
- **Concurrency Sweep:** `1`, `4`, `16`, `64`, `128` concurrent client tasks.
- **Topologies:** `3N` and `5N` (initially `SINGLE_HOST_LOCAL`, then `M16-B` multi-host separate VMs/hosts over real TCP/mTLS).
- **Workloads:**
  1. 100% `Transfer` (with AEAD + `fsync` enabled),
  2. 100% `ReadIndex`,
  3. Mixed 80% `ReadIndex` / 20% `Transfer`.
- **Mandatory Telemetry per Run:** Attempted TPS, committed TPS, `p50`/`p95`/`p99`/`p99.9` latency, `faults.fsync_calls`, raw OS `fsync` count, RSS (warmup end vs steady-state end), CPU%, disk write MB/s, error count (`0` unexpected errors), and raw log artifacts.

---

## 4. Design-Only Proposal: Group Commit & Pipelined `Ready` (`M16-B+`)

> [!NOTE]
> This section is **design-only**. No production code in `crates/varta-consensus/src/` is modified during `M16-A` evidence hardening.

### 4.1 Bottlenecks in Current `M16-A` Loop (`node.rs` + `storage.rs`)
1. **Synchronous `raft_meta.enc` Rewrite on Every Apply:** `apply_committed_entries` (`node.rs:756`) calls `persist_meta_locked()`, which JSON-serializes the entire `BankingStateMachine` (`sm_state_bytes`), encrypts it, writes `raft_meta.tmp`, calls `f.sync_all()`, renames, and calls `dir.sync_all()` on **every** `Ready` batch. As `BankingStateMachine` grows, `sm_state_bytes` rewrite cost grows $O(N_{\text{accounts}} + N_{\text{dedup}})$.
2. **Double `meta` `fsync` per `Ready`:** `append_and_persist` fsyncs `raft_meta.enc` for `HardState`, and `apply_committed_entries` fsyncs `raft_meta.enc` a second time for `applied_index` + `sm_state_bytes` in the same `Ready` iteration.
3. **2 ms Fixed Sleep (`node.rs:668`):** `std::thread::sleep(Duration::from_millis(2))` adds up to 2 ms idle wake latency when `req_rx`/`inbound_rx` are empty.
4. **Synchronous `fsync` Blocking `RawNode`:** `RawNode` cannot step inbound heartbeats or pipeline the next `Ready` while `storage.append_and_persist` is blocked in `f.sync_all()`.

### 4.2 Proposed Architecture (Preserving Single-Engine & `Ready` Safety Invariants)
1. **Separate `HardState` / `applied_index` from Full SM Snapshots:**
   - Keep `HardState` + `ConfState` in a small fixed-size `raft_meta.enc` (or append-only metadata slot), and persist full `sm_state_bytes` **only** at snapshot intervals (`snapshot_threshold_entries`), relying on deterministic WAL replay from `snapshot_index + 1` on crash recovery.
   - Eliminates $O(N)$ JSON serialization + AEAD + `2x sync_all()` on every apply batch.
2. **Dedicated I/O Persistence Worker (Pipelined `Ready`):**
   - `RawNode` actor hands `(entries, hard_state, persisted_messages)` to a bounded single-writer I/O thread (`max_inflight_persist = 1..4` per `raft-rs` `advance()`/`advance_append()` contract).
   - While the I/O thread executes `write` + `f.sync_all()`, the `RawNode` thread continues stepping inbound `MsgAppend`/`MsgHeartbeat` and batching new `ActorReq::Propose`s.
   - **Invariant preserved:** `persisted_messages` are **never** handed to `outbound_tx` until the I/O worker confirms `fsync` completion, and `RawNode::advance_append` is only called after durable `fsync` succeeds (remediating `DEF-01` simultaneously).
3. **Event-Driven Actor Wakeup (`select!` / `Notify`):**
   - Replace `std::thread::sleep(2ms)` with a hybrid `recv_timeout(tick_remaining)` / condvar wakeup triggered by `req_tx` or `inbound_tx` arrival, cutting idle proposal latency by up to 2 ms.
4. **Coalesced `ActorReq` Batching:**
   - Drain up to `max_batch_size` (e.g. 256) or `max_batch_bytes` per `RawNode` cycle before calling `raw_node.ready()`, maximizing group-commit amortization without violating `ConsensusBudgets`.
