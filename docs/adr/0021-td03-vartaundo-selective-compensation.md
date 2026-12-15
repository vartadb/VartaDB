# ADR-0021: TD03 — VartaUndo Selective Compensating Transactions

- **Status:** PROPOSED (awaiting owner approval at `PHASE_3_NEXT_MILESTONE_ARCHITECTURE_APPROVAL_GATE`)
- **Date:** 2026-12-15
- **PRD IDs:** `TD03` (`PRD V5` §P3B)
- **Hard Prerequisites:** `M14` (`M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`), `S07` (Guarded Mutations approval workflow), `ChainedAuditLog` (`ADR-0016`)

## Context

`PRD V5` §P3B defines `TD03 — VartaUndo`: selective compensating transactions generated from retained before/after MVCC history, actor, and dependencies; previewing conflicts with later updates or irreversible external effects; and **never rewriting committed audit history or silently restoring expired/deleted data**.

## Decision

1. **Append-Only Compensating Write Semantics:**
   - `TD03` NEVER rewrites historical WAL/MVCC entries or `ChainedAuditLog` records. Every undo executes as a new forward transaction (`MutationOp` / compensating `INSERT`/`UPDATE`/`DELETE`) committed at a new monotonic `CommitSeq`.
2. **Retained History & Conflict Pre-Check (`M14`):**
   - Undo preview reads retained before/after state at `target_seq` (failing closed with `ErrorCode::InvalidQuery` if `target_seq < min_retained_seq` or history was purged by GC).
   - Compare each target key's **affected-record `latest_seq`** (not merely the global watermark, which advances on unrelated writes) against `target_seq`: if later commits modified that specific record (`record_latest_seq > target_seq`) or if external CDC/outbox effects are marked irreversible, flag a conflict and **refuse unsafe automatic undo**.
3. **Approval & Idempotency (`S07` Pattern):**
   - Reuse the `S07` two-step flow: `preview_undo` (read-only diff + conflict report + redacted values per `RowFieldPolicy`, returning bounded-TTL `undo_preview_id`) → `approve_undo` (separation-of-duties admin/approver) → `execute_undo` (one-use atomic, idempotent via `request_id`, executed under `IsolationLevel::Serializable` so `TD02` invariants and FK/UNIQUE/CHECK constraints are re-validated at commit time).
4. **Audit & CDC:**
   - Emit `undo_preview`, `undo_approve`, and `undo_execute` events to `ChainedAuditLog`, and emit standard forward compensating events to `CdcStore`.

## Consequences

- **Positive:** Preserves cryptographic audit immutability, enforces all schema/FK/SSI/`TD02` invariants on compensation, and fails closed when history is expired or later updates conflict.
- **Negative:** Undo window is bounded by `M14` MVCC retention (`min_retained_seq` / `temporal_retention_seqs` / pins).
