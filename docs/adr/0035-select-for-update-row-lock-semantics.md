# ADR-0035: `SELECT ... FOR UPDATE` Row-Level Lock Semantics & Deferred Design

- **Status:** `DEFERRED` (Fail-closed `UnsupportedFeature` / SQLSTATE `0A000` retained on `p3/wave65-pg-compat-p2`)
- **Wave:** Wave 65 Track E (PostgreSQL Compatibility Phase 2 & JSONB Hardening)
- **Base Baseline:** `0df95cb` (PR #29 native JSONB merged onto RC5 `9e0d268418`)
- **Crates Affected:** `varta-sql`, `varta-txn`, `varta-query`, `varta-core` (future)

---

## 1. Context

VartaDB's concurrency engine (`varta-txn`) implements optimistic **MVCC Snapshot Isolation** and **Serializable Snapshot Isolation (SSI)** via bounded `SIREAD` dependency tracking (`ADR-0018`, `ADR-0032`). It does **not** currently maintain a pessimistic row-level write-lock manager.

Applications migrating from PostgreSQL frequently rely on:
- `SELECT ... FOR UPDATE`
- `SELECT ... FOR NO KEY UPDATE`
- `SELECT ... FOR SHARE`
- `SELECT ... FOR KEY SHARE`
- `NOWAIT` / `SKIP LOCKED` modifiers

Silently ignoring `FOR UPDATE` (returning rows without locking them) causes lost-update and double-spending bugs under Snapshot Isolation, violating VartaDB's acceptance precedence (*Security & Data Integrity > Correctness > Compatibility*).

## 2. Decision

1. **Retain fail-closed rejection (`ErrorCode::UnsupportedFeature`, SQLSTATE `0A000`) for Wave 65:**
   - Parse the exact locking clause (`FOR UPDATE`, `FOR NO KEY UPDATE`, `FOR SHARE`, `FOR KEY SHARE`) and wait modifier (`NOWAIT`, `SKIP LOCKED`) in `crates/varta-sql/src/lib.rs` solely to emit an accurate diagnostic error naming the exact rejected clause and referencing `ADR-0035`.
   - Never silently strip or simulate row locks with no-ops.
   - Recommend callers requiring anomaly prevention today to run under `BEGIN ISOLATION LEVEL SERIALIZABLE` with `40001` retry handling (`ADR-0032`).

2. **Target architecture when pessimistic row locking is scheduled:**
   - **Lock table in `varta-txn`:** Bounded per-`(branch, collection, RecordId)` lock map tracking holder `TxnId`, lock mode (`Exclusive` for `FOR UPDATE` / `NO KEY UPDATE`, `Shared` for `FOR SHARE` / `KEY SHARE`), and bounded FIFO wait queue.
   - **Lifecycle:**
     - Acquire locks only inside an active explicit transaction (no-op release immediately in autocommit, matching PG).
     - Release **all** row locks atomically in `commit_locked`, `rollback`, and `Transaction::drop` (covering client disconnect and query cancellation).
     - Honor `CancelToken` and `txn_timeout` while waiting; wake waiters cleanly with `57014` (`Cancelled`) on cancel/timeout.
   - **Conflict / isolation interaction:**
     - If a target row was modified concurrently after the transaction's snapshot began:
       - Under `Serializable` (`SI`): abort with `40001` (`serialization_failure`) — never return stale data under a write lock.
       - Under `SnapshotIsolation`: either abort with `40001` or implement PostgreSQL-style `EvalPlanQual` re-evaluation against the latest committed row version.
     - `NOWAIT`: return SQLSTATE `55P03` (`lock_not_available`) immediately if contended.
     - `SKIP LOCKED`: skip rows currently locked by another active transaction without waiting (queue-worker pattern).
     - Deadlock detection: wait-for graph cycle check aborting a victim with SQLSTATE `40P01` (`deadlock_detected`).
   - **Bounds & observability:** Enforce `max_row_locks_per_txn` and `max_row_locks_total` returning `ResourceLimit` when exceeded, never blocking Tokio reactor threads (use `tokio::sync::Notify` / async wait outside coordinator mutex!).

## 3. Consequences

- Zero risk of fake locks, deadlocks, Tokio blocking, or silent lost updates in Wave 65.
- Callers get explicit `0A000` errors naming the exact locking clause requested.
- Clear, deadlock-safe blueprint ready for a dedicated future phase.
