# ADR-0018: Serializable Snapshot Isolation (SSI) for `M15`

- **Status:** `PROPOSED` *(Awaiting owner & architectural review at `PHASE_3_M15_ARCHITECTURE_APPROVAL_GATE`; NO `M15` production code implemented.)*
- **Milestone:** `M15` (`P3C` — prerequisite for cross-record `TD02` `VartaRules` and `FMC01` Strict Correctness & Money Semantics)
- **Crates Affected:** `varta-txn`, `varta-core`, `varta-query`, `varta-sql`, `varta-vql`, `varta-protocol`, `varta-server`, `varta-client`, `varta-cli`

---

## 1. Context & Problem Statement
VartaDB Phase 2.6 provides Snapshot Isolation (`SI`) with first-committer-wins write-write conflict detection and commit-time referential integrity (`ADR-0015`). Under `SI`, concurrent transactions with disjoint write sets can still form read-write (`rw`) antidependency cycles (e.g., write-skew and read-only serialization anomalies), which blocks cross-record invariants (`TD02`) and financial correctness (`FMC01`).

## 2. Decision: Dual-Mode `SnapshotIsolation` + `Serializable` (SSI)
Preserve `IsolationLevel::SnapshotIsolation` for backwards compatibility while adding `IsolationLevel::Serializable` using **Serializable Snapshot Isolation (SSI)** (Cahill et al., PostgreSQL-style `SIREAD` tracking over MVCC):

1. **Formal Transaction Correctness Model:** Every `Serializable` transaction executes against a consistent MVCC snapshot (`read_ts`) and commits at `commit_ts` only if no dangerous `rw`-antidependency structure (`T_in --rw--> T_pivot --rw--> T_out` where `T_out` commits first) exists in the serialization graph.
2. **Read/Write Dependency Tracking (`SIREAD` Locks):**
   - Track logical read-set keys/ranges (`SIREAD` locks) per `Serializable` transaction in `varta-txn` (`LockManager` / `SsiTracker`).
   - Record `in_conflict` (`T_other --rw--> T_self`) when a committed/concurrent writer modifies a key/range in `T_self`'s `SIREAD` set, and `out_conflict` (`T_self --rw--> T_other`) when `T_self` reads a version overwritten by `T_other` after `T_self`'s snapshot.
3. **Serialization Anomaly & Write-Skew Prevention:**
   - Abort with `SerializationFailure` (`SQLSTATE 40001`) whenever a transaction has both `in_conflict && out_conflict` (pivot rule), or when a `SIREAD` target is written and committed by a transaction with an earlier `out_conflict`.
   - Read-only `Serializable` transactions also participate in `SIREAD` / safe-snapshot checks so read-only anomalies are prevented.
4. **Predicate & Phantom Handling:**
   - Support key-level `SIREAD` locks for point lookups/FK checks and **predicate/index-range `SIREAD` locks** (bucketed/prefix/collection-level fallback when no index is used) so range-scan `INSERT`/`DELETE` phantoms trigger `rw`-conflicts.
5. **Serialization Failure, Retry Semantics & `SQLSTATE` Diagnostics:**
   - Return `ErrorCode::SerializationConflict` (existing/mapped) with **`SQLSTATE 40001`** (`serialization_failure`) and structured retryable metadata (`retryable: true`).
   - Automatic retries occur **only** for explicitly idempotent/single-statement auto-commit operations if configured; multi-statement interactive `BEGIN..COMMIT` transactions **never** silently retry mid-transaction and always surface `40001` to the caller.
6. **Foreign-Key Integrity (`ADR-0015` Synergy):**
   - `ADR-0015` commit-time FK validation continues to enforce parent/child existence for `SI`, and under `Serializable` additionally records `SIREAD` dependencies on referenced parent/child keys so FK-adjacent write-skew is impossible.
7. **MVCC Version Reclamation (`Engine::gc_versions()`):**
   - Extend `Engine::gc_versions()` to pin not only `oldest_active_snapshot`, but also committed `Serializable` transaction metadata (`commit_ts` + `SIREAD` summary) until all concurrent `Serializable` transactions older than `commit_ts` finish, with bounded lock-table memory.
8. **Deadlock & Starvation Prevention:**
   - SSI `SIREAD` tracking is **non-blocking** (no lock-wait queues; conflicts abort at commit/check time), eliminating lock-wait deadlocks from `SIREAD`. Bounded exponential backoff + jitter guidance for client retries prevents livelock/starvation.
9. **Lock Contention & Resource Bounds:**
   - Enforce dual `max_siread_locks` and `max_siread_bytes` bounds (coarsening fine-grained `SIREAD` locks to table-level `SIREAD` locks on pressure, trading false-positive `40001` aborts for bounded O(1) memory — never unbounded RSS growth).
10. **WAL, Crash Recovery & Checkpoint Consistency:**
    - `SIREAD` state is ephemeral (in-memory for active/recent concurrent transactions); uncommitted `Serializable` transactions abort on crash and committed transactions are replayed atomically from the encrypted WAL. Checkpoints do not block `SIREAD` tracking.
11. **Audit & CDC Publication Semantics:**
    - Aborted `40001` transactions **never** publish to `CdcStore` (`OD-119`), while `ChainedAuditLog` (`OD-118`) records serialization-abort security/audit events when configured without exposing hidden tenant rows.
12. **SQL, VartaQL, Connector & Studio Compatibility:**
    - SQL: `SET TRANSACTION ISOLATION LEVEL SERIALIZABLE` / `BEGIN ISOLATION LEVEL SERIALIZABLE`.
    - VartaQL: `BEGIN SERIALIZABLE` / session default option.
    - Connectors & Studio: advertise `"serializable_isolation": true` in `/v1/capabilities` and map `SQLSTATE 40001` cleanly.
13. **Independent Reference-Model & Concurrency Testing:**
    - Validate against deterministic Hermitage / Elle-style anomaly histories (G0, G1a/b/c, G2-item write-skew, G2 phantom, read-only anomaly), randomized schedule permutation tests, and `VARF` multi-thread contention suites.

## 3. Consequences
- **Positive:** Eliminates write-skew and phantom anomalies without global write locks or blocking `SIREAD` deadlocks; unblocks `TD02` (`VartaRules`) and `FMC01`.
- **Trade-off:** False-positive `40001` aborts under lock coarsening or high contention; callers using `Serializable` must handle `40001` retries.
