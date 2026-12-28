# ADR-0021: TD03 — VartaUndo Selective Compensating Transactions

- **Status:** ACCEPTED (reviewed against `PRD V6` and `TD02` baseline; controlled implementation authorized on `p3/td03-vartaundo`)
- **Date:** 2026-12-15
- **PRD IDs:** `TD03` (`PRD V5` §P3B)
- **Hard Prerequisites:** `M14` (`M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`), `S07` (Guarded Mutations approval workflow), `ChainedAuditLog` (`ADR-0016`)

## Context

`PRD V5` §P3B defines `TD03 — VartaUndo`: selective compensating transactions generated from retained before/after MVCC history, actor, and dependencies; previewing conflicts with later updates or irreversible external effects; and **never rewriting committed audit history or silently restoring expired/deleted data**.

## Decision

1. **Append-Only Compensating Write Semantics:**
   - `TD03` NEVER rewrites historical WAL/MVCC entries or `ChainedAuditLog` records. Every undo executes as a new forward transaction (`MutationOp` / compensating `INSERT`/`UPDATE`/`DELETE`) committed at a new monotonic `CommitSeq`.
2. **Retained History & Conflict Pre-Check (`M14`):**
   - Undo preview reads retained before/after state at `target_seq` (failing closed with `ErrorCode::SnapshotExpired` if `target_seq < min_retained_seq` or history was purged by GC, matching `inspect_commit_for_undo` in `crates/varta-txn/src/coordinator.rs`).
   - Compare each target key's **affected-record `latest_seq`** (not merely the global watermark, which advances on unrelated writes) against `target_seq`: if later commits modified that specific record (`record_latest_seq > target_seq`) or if external CDC/outbox effects are marked irreversible, flag a conflict and **refuse unsafe automatic undo**.
3. **Approval & Idempotency (`S07` Pattern):**
   - Reuse the `S07` two-step flow: `preview_undo` (read-only diff + conflict report + redacted values per `RowFieldPolicy`, returning bounded-TTL `undo_preview_id`) → `approve_undo` (separation-of-duties admin/approver) → `execute_undo` (one-use atomic, idempotent via `request_id`, executed under `IsolationLevel::Serializable` so `TD02` invariants and FK/UNIQUE/CHECK constraints are re-validated at commit time).
4. **Audit & CDC:**
   - Emit `undo_preview`, `undo_approve`, and `undo_execute` events to `ChainedAuditLog`, and emit standard forward compensating events to `CdcStore`.
5. **TD02 VartaRules Integration Contract:**
   - `execute_undo` MUST begin its compensating transaction under `IsolationLevel::Serializable` whenever any target collection has active `RuleDef`s (via `collections_have_active_rules`), and MUST invoke `Engine::enforce_rules_before_commit(principal, &mut tx)` prior to `tx.commit()`.
   - If a rule was activated *after* `target_seq` and the compensating write would violate the newly active invariant, `execute_undo` MUST fail closed with `ErrorCode::ConstraintViolation`, roll back atomically, and leave `undo_preview_id` unconsumed or marked failed-audit without partial state.
   - `preview_undo` MAY run a non-mutating read-only dry-run evaluation of matching `RuleDef`s to surface potential rule conflicts in the preview report without leaking masked field values.

## Deterministic Test Fixtures (Planned — Zero TD03 Production Code)

1. `td03_undo_respects_active_td02_rule`: Compensating a prior transfer when a `SUM(bal) >= 0` rule is active succeeds if invariant holds and aborts (`ConstraintViolation`) if compensation would break a post-`target_seq` invariant.
2. `td03_undo_conflict_on_later_record_mutation`: Record modified after `target_seq` (`record_latest_seq > target_seq`) fails closed in `preview_undo` / `execute_undo` even when unrelated collections advanced the global watermark.
3. `td03_undo_history_purged_fails_closed`: `target_seq < min_retained_seq` returns `ErrorCode::SnapshotExpired`.
4. `td03_undo_idempotency_and_separation_of_duties`: Same actor cannot approve own undo; duplicate `request_id` returns the original compensating `CommitSeq`.

## Consequences

- **Positive:** Preserves cryptographic audit immutability, enforces all schema/FK/SSI/`TD02` invariants on compensation, and fails closed when history is expired or later updates conflict.
- **Negative:** Undo window is bounded by `M14` MVCC retention (`min_retained_seq` / `temporal_retention_seqs` / pins).
