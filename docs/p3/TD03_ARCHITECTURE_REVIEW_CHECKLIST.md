# TD03 VartaUndo Architecture Review Checklist (`ADR-0021`)

1. **Target Transaction Identification:** Locate all `(collection, RecordId, before_doc, after_doc)` entries committed at `target_seq` from retained MVCC version chains.
2. **Retained Before/After Images:** Use `VersionEntry { seq, doc }` chains; fail closed if `target_seq < min_retained_seq` or required prior history was purged by GC.
3. **Forward-Only Compensating Transactions:** Execute `INSERT` (for deleted record), `UPDATE` (restoring prior image), or `DELETE` (for inserted record) as a new forward transaction at a new monotonic `CommitSeq`.
4. **Affected-Record Version Conflict Detection:** Compare each target `(collection, rid)` latest committed sequence against `target_seq`; reject if `record_latest_seq > target_seq`.
5. **Global vs Record-Level Sequence Semantics:** Unrelated transactions advancing global `latest_seq` on other records do NOT block selective undo.
6. **Preview & Dry-Run Behavior:** `preview_undo` is read-only, computes redactions per `RowFieldPolicy`, detects conflicts, and issues a bounded-TTL `undo_preview_id` bound to `state_digest`.
7. **Separation-of-Duties Approval:** `approve_undo` requires `Permission::Admin` and `approver != requester` (`S07` contract).
8. **Approval Binding:** Approval binds to `(undo_preview_id, target_seq, branch, state_digest)` and expires after TTL.
9. **Idempotency:** `execute_undo` accepts `request_id` (`M11` durable idempotency table) and prevents duplicate execution of a consumed `undo_preview_id`.
10. **Atomic Execution:** All compensating writes commit atomically in a single transaction or roll back completely on any conflict, constraint, or rule failure.
11. **Expired Historical Data:** Fail closed with `ErrorCode::SnapshotExpired` / `InvalidQuery`; never fabricate missing prior state.
12. **Tenant Isolation & Masking:** Enforce tenant guard and `Permission::Read`/`Write` on all affected collections; redact masked fields in `UndoPreview`.
13. **M15 SSI Integration:** Execute compensating transactions under `IsolationLevel::Serializable` with SIREAD conflict tracking.
14. **M14 Temporal Branch Compatibility:** Support both `main` and CoW branches, checking branch-local `latest_seq` and overlays.
15. **TD02 VartaRules Enforcement:** Invoke `Engine::enforce_rules_before_commit` before committing compensating writes; no internal bypasses.
16. **Immutable Audit Linkage:** Never rewrite `ChainedAuditLog`; emit `undo_preview`, `undo_approve`, `undo_execute` events referencing `target_seq` and `compensating_commit_seq`.
17. **Forward CDC Publication:** Emit standard forward `CdcEvent`s on commit; zero duplicate events on retry or recovery.
18. **Resource Limits & Crash Recovery:** Persist compensation transactions via WAL/checkpoint; recover cleanly across crashes before/during/after approval and execution. Note explicitly that `VartaUndo` does not automatically reverse external side effects.
