# ADR-0032: Native Serializable Isolation Forwarding & Predicate Conflict Correctness

- **Status:** `PROPOSED` (Implemented on `p3/wave64-serializable-correctness`, pending CI & Owner review)
- **Wave:** Wave 64 (`OD-P3-W64-ADDENDUM-003`, Track I — P0 Native Transaction Isolation Correctness)
- **Base Baseline:** Frozen RC4 `77581faabe734ae7d59b8002f16550a365571318`
- **Crates Affected:** `varta-core`, `varta-txn`, `varta-engine-adapter`, `varta-pgwire-proto`

---

## 1. Context & Negative Control Evidence

In Wave 64 (`W64_04 ConcurrentBookingRace8`, CI run `51471705966`), eight concurrent clients executed the standard check-then-insert booking pattern under `pgx.Serializable` (`BEGIN ISOLATION LEVEL SERIALIZABLE` -> `SELECT COUNT(*) FROM bookings WHERE room = $1 AND start_ts < $3 AND end_ts > $2 AND status = 'confirmed'` -> `if count == 0 { INSERT ... }` -> `COMMIT`):

- PostgreSQL 16.16: `winners=1 rejected=7 confirmed=1 retries_40001=1`
- VartaDB RC4 (`77581faabe`): `winners=8 rejected=0 confirmed=8 retries=0`

## 2. Proven Root Causes

1. **Primary Root Cause — PGWire silently discarded transaction options on `BEGIN` / `START TRANSACTION`**
   - `crates/varta-pgwire-proto/src/engine_bridge.rs:1312-1325` matched `upper.starts_with("BEGIN ")` and `upper.starts_with("START TRANSACTION ")`, ignored all trailing options (including `ISOLATION LEVEL SERIALIZABLE`), and unconditionally invoked `session.begin(None)`.
   - `AdapterSession::begin(None)` (`crates/varta-engine-adapter/src/lib.rs:589-596`) delegated to `Session::begin_managed()` (`crates/varta-core/src/lib.rs:4267-4269`), which fell back to `TxnConfig::default_isolation` (`crates/varta-txn/src/coordinator.rs:57`), whose default is `IsolationLevel::SnapshotIsolation`.
   - Under `SnapshotIsolation`, reads never record `SIREAD` locks and `SsiTracker::validate_before_wal` (`crates/varta-txn/src/ssi.rs:532-537`) returns `Ok(())` when no `Serializable` transaction is active. Because all 8 inserts used distinct primary keys, there were zero write-write conflicts and all 8 committed.

2. **Secondary Root Cause — PGWire silently no-oped `SET` / `RESET` / `DISCARD` isolation statements**
   - `crates/varta-pgwire-proto/src/engine_bridge.rs:1367-1370` unconditionally returned `CommandComplete("SET")` for all `SET`, `RESET`, and `DISCARD` statements, ignoring `SET TRANSACTION ISOLATION LEVEL ...`, `SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL ...`, `SET [SESSION|LOCAL] [default_]transaction_isolation`, `SET [SESSION|LOCAL] [default_]transaction_read_only`, `RESET default_transaction_isolation`, `RESET ALL`, and `DISCARD ALL`.

3. **Session State Recovery Defect — `AdapterSession::commit()` left `tx_state` stuck on `40001` error**
   - `crates/varta-engine-adapter/src/lib.rs:614-621` took `self.active_txn` and called `self.session.commit_managed(txn_id).await?` before resetting `self.tx_state = TxState::Idle`.
   - Because `commit_managed` (`crates/varta-core/src/lib.rs:4529`) always removes and finishes the transaction on both `Ok` and `Err`, any commit failure (including `SQLSTATE 40001`) left the pooled connection stuck in `TxState::InTransaction` with `active_txn == None`, breaking subsequent retry `BEGIN` (`25001`) and `ROLLBACK` (`25P01`).

4. **Observability Masking & DDL Reopen Downgrade**
   - `crates/varta-pgwire-proto/src/engine_bridge.rs:502-504,539-546,1378-1380,1431-1439` hardcoded `"serializable"` for `SHOW TRANSACTION ISOLATION LEVEL` and `SELECT current_setting('transaction_isolation')` regardless of the true isolation level.
   - `reopen_tx_after_ddl` (`crates/varta-pgwire-proto/src/engine_bridge.rs:1543`) reopened the transaction with `session.begin(None)`, silently dropping explicit isolation and read-only options across in-transaction DDL.

5. **Branch-Scoped Composite Index SSI Key Defect**
   - `Transaction::composite_index_point_lookup` (`crates/varta-txn/src/coordinator.rs:1855-1859`) passed raw `collection` instead of `self.ssi_scope_coll(collection)` to `SsiTracker::record_read_composite_point`, causing composite-index `SIREAD` entries on non-`main` branches not to match branch-scoped writes.

## 3. Decision & Native Fix

1. **No blanket serialization, no app-specific booking locks, no silent downgrades, no new dependencies (`Cargo.lock` unchanged).**
2. **Real isolation tracking in `varta-core` & `varta-engine-adapter`:**
   - Expose `Engine::default_isolation(&self) -> IsolationLevel`.
   - Track `default_isolation`, `default_read_only`, `active_txn_isolation`, `active_txn_read_only`, and `active_txn_has_query` on `AdapterSession`.
   - Preserve existing `AdapterSession::begin(&mut self, isolation: Option<IsolationLevel>)` signature; add `begin_with_options`, `set_active_txn_isolation`, and `set_active_txn_read_only`.
   - Reject `SET TRANSACTION` / `SET LOCAL transaction_isolation` outside a transaction with `25P01`, in an aborted transaction with `25P02`, and after any query has run in the transaction with `25001`.
   - Reset `tx_state = TxState::Idle` and clear active transaction metadata unconditionally in `AdapterSession::commit()`, `rollback()`, and `logout()`, so `ReadyForQuery('I')` is returned after `40001` and retries work cleanly on the same connection.
3. **Strict PGWire control parsing & honest introspection (`crates/varta-pgwire-proto/src/engine_bridge.rs`):**
   - Parse `BEGIN [WORK|TRANSACTION] <modes>`, `START TRANSACTION <modes>`, `SET TRANSACTION <modes>`, `SET SESSION CHARACTERISTICS AS TRANSACTION <modes>`, `SET [SESSION|LOCAL] [default_]transaction_isolation`, `SET [SESSION|LOCAL] [default_]transaction_read_only`, `RESET`, `DISCARD ALL`, and startup parameters (`default_transaction_isolation`, `default_transaction_read_only`, `options=-c ...`).
   - Map `SERIALIZABLE` -> `IsolationLevel::Serializable`; map `REPEATABLE READ`, `READ COMMITTED`, and `READ UNCOMMITTED` -> `IsolationLevel::SnapshotIsolation` (strictly stronger than `READ COMMITTED`/`READ UNCOMMITTED`).
   - Fail closed on unsupported/malformed clauses: `DEFERRABLE` and `SET TRANSACTION SNAPSHOT` return `0A000`; invalid syntax returns `42601`; invalid parameter values return `22023`.
   - Enforce `READ ONLY` transactions in both `execute_sql_statement` and `execute_sql_rows_only` with `SQLSTATE 25006`.
   - Report true `effective_isolation()` / `default_isolation()` (`"serializable"` or `"repeatable read"`) for `SHOW TRANSACTION ISOLATION LEVEL`, `SHOW DEFAULT_TRANSACTION_ISOLATION`, and `SELECT current_setting(...)`.
   - Preserve `(active_txn_isolation, active_txn_read_only)` across `reopen_tx_after_ddl`.
   - Handle `COMMIT/END [WORK|TRANSACTION]` and `ROLLBACK [WORK|TRANSACTION]` without intercepting `ROLLBACK TO SAVEPOINT`.
4. **Branch-scoped composite index SSI fix (`crates/varta-txn/src/coordinator.rs`):**
   - Pass `self.ssi_scope_coll(collection)` to `guard.ssi.record_read_composite_point(...)`, matching `get`, `scan`, and `index_range_scan_limit`.
5. **Empty-predicate / phantom semantics (`varta-txn` audit result):**
   - On `main`, `varta-txn` SSI already tracks empty predicate reads via `read_collections` (unindexed `scan`), `read_index_points` (equality index scan), `read_index_ranges` (range index scan), and `read_composite_points` (composite index lookup). Concurrent `INSERT`s populate `write_collections`, `write_index_keys`, and `write_composite_keys`, detecting `rw`-antidependency pivots even when `COUNT(*) == 0` and returning `ErrorCode::Conflict` (`SQLSTATE 40001`).

## 4. Honest Remaining Limitations

- **Mixed isolation (`SnapshotIsolation` + `Serializable`):** As in PostgreSQL, global serializability is guaranteed only when all conflicting concurrent transactions run at `IsolationLevel::Serializable`. An `SI` writer does not record reads or abort on `SIREAD` conflicts against a committed `Serializable` pivot.
- **Direct `varta-sql` outside PGWire:** `crates/varta-sql/src/lib.rs:627-630` parses `BEGIN [TRANSACTION]` into `IrStatement::Begin` without trailing isolation-option syntax; direct embedded/HTTP callers use `begin_with_isolation` / `begin_managed_with_isolation` / `"isolation_level": "serializable"`. Extending the standalone SQL grammar is a separate follow-up.
- **MySQL wire protocol (`varta-mysqlwire-proto`):** Exhibits a parallel `session.begin(None)` and hardcoded `"SERIALIZABLE"` introspection (`crates/varta-mysqlwire-proto/src/engine_bridge.rs:659,925,998`), out of scope for Track I PGWire/W64 and tracked separately.
- **`DEFERRABLE` / `SET TRANSACTION SNAPSHOT`:** Not implemented; fail closed with `SQLSTATE 0A000`.
- **Predicate-lock granularity:** Unindexed scans lock at collection scope; single-field indexed scans lock the indexed key/range (`room = 'r1'`), so non-overlapping intervals in the same room may see conservative false-positive `40001` aborts (never false negatives), while distinct indexed rooms and distinct tables commit concurrently with zero `40001` aborts.
- **Non-`main` branch composite-index overlay reads:** `Transaction::composite_index_point_lookup` still queries the base store on branches (pre-existing `M14` limitation; only its SSI scope key is fixed here).

## 5. Verification Plan (CI-only; no local builds under 5 GiB free disk)

- `crates/varta-pgwire-proto/src/engine_bridge.rs`: parser unit tests + TCP loopback integration test verifying honest introspection, `DEFERRABLE` fail-closed (`0A000`), `READ ONLY` (`25006`), `SET TRANSACTION` before/after query (`25001`), `SET SESSION CHARACTERISTICS` + `RESET`, and two-client `W64_04` race with `40001` + `ReadyForQuery('I')` retry.
- `crates/varta-core/tests/wave64_serializable_correctness.rs`: barrier-synchronized `W64_04` at 8, 16, 32, and 64 concurrent clients (unindexed + indexed, with bounded retries), classic write-skew, phantom empty-range inserts, lost updates, read/write conflicts, independent non-conflicting rooms/tables, `40001` retry convergence, savepoints/rollback/cancellation/session logout, and checkpoint concurrency + encrypted reopen.
