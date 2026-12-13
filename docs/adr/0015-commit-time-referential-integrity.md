# ADR-0015: Commit-Time Referential Integrity Under Snapshot Isolation

- **Status:** `ACCEPTED` (`OD-33`, Phase 2.6 Closure Sprint)
- **Date:** 2026-12-13
- **Owners:** VartaDB Core / Transaction & Catalog Engineering

## Context

Under MVCC Snapshot Isolation (`varta-txn`), two concurrent transactions `T1` and `T2` can create a write-skew anomaly on foreign-key relationships if only outbound child-side checks are performed:
- `T1` deletes parent row `P` (`parents.pid = 1`).
- `T2` concurrently inserts child row `C` (`children.pid = 1`), referencing `P`.
- Because `T1`'s write set (`(parents, "1")`) and `T2`'s write set (`(children, "c1")`) are disjoint, standard write-write conflict detection allows both to commit, leaving a committed orphan row `C`.

Per `OD-33`, committed orphan records must not be permitted within the supported constraint profile, without prematurely implementing full Phase 3 Serializable Snapshot Isolation (`M15`).

## Decision

Enforce **bidirectional commit-time referential integrity** inside `Transaction::commit()` while holding the serialized `CoordinatorInner` mutex against `guard.latest_seq`:

1. **Outbound check (child insert / update):** For every declared single-column or composite foreign key `(fk_cols -> target_collection.target_cols)` with non-null key values (all-null or any-null under SQL `MATCH SIMPLE` skips FK check; partial-null composite FK with `MATCH SIMPLE` is permitted per SQL standard), verify that a matching committed parent row exists at `guard.latest_seq` (or in `self.write_set`).
2. **Inbound check (parent delete / key update):** For every deleted parent row or updated parent row whose referenced key tuple changed or was removed, scan all child collections in `guard.store.catalog` declaring a `ForeignKey` or `CompositeForeignKey` targeting `(coll_name, target_cols)`. If any committed child row at `guard.latest_seq` (not deleted/updated away in `self.write_set`) or any staged child row in `self.write_set` references that old parent key tuple (and no other parent row provides that key tuple), abort the commit with `ErrorCode::ConstraintViolation` (`SQLSTATE 23000`).

## Consequences

- **Zero committed orphans:** Whichever transaction commits second observes the first transaction's committed state under the serialized coordinator lock and fails closed with `ConstraintViolation` / `InvalidQuery`.
- **Single-transaction multi-row delete/update:** Deleting child rows and their parent row (or updating both) within the same transaction succeeds because `self.write_set` is excluded/checked atomically.
- **Snapshot Isolation preserved:** Full `M15` SSI (predicate/read-set tracking for general non-FK invariants) remains deferred to Phase 3.
