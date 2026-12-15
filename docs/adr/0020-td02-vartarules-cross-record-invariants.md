# ADR-0020: TD02 — VartaRules Cross-Record Business Invariants

- **Status:** PROPOSED (awaiting owner approval at `PHASE_3_NEXT_MILESTONE_ARCHITECTURE_APPROVAL_GATE`)
- **Date:** 2026-12-15
- **PRD IDs:** `TD02` (`PRD V5` §P3B)
- **Hard Prerequisites:** `M15` (`M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`), `M14` (`M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`)

## Context

`PRD V5` §P3B defines `TD02 — VartaRules`: versioned declarative cross-record business invariants (e.g., total balance >= 0 across accounts, stock >= allocated quantity, multi-table parity invariants) enforced atomically at commit time, validated against existing data before activation, and free of arbitrary code or external network side effects.

With `M15` (Serializable Snapshot Isolation with SIREAD predicate tracking and SQLSTATE `40001`) and `M14` (Temporal Snapshots & CoW Branches) now qualified, VartaDB can evaluate multi-record aggregate/relational invariants at commit time without write-skew races.

## Decision

1. **Single-Engine Rule Registry & Catalog Persistence:**
   - Store versioned `RuleDef { name, version, scope_collections, predicate_ir, enabled, created_at_ns }` in `varta-catalog` and persist via `StorageOp::{CreateRule, DropRule}` + `CheckpointState`.
2. **Pre-Activation Validation:**
   - Before activating a rule, evaluate `predicate_ir` over the current committed snapshot inside an `IsolationLevel::Serializable` read transaction. Reject activation if any existing state violates the invariant or if the rule references non-deterministic/unsupported expressions.
3. **Commit-Time Atomic Evaluation under SSI (`M15`):**
   - For any transaction mutating a collection in `rule.scope_collections`:
     - Enforce `IsolationLevel::Serializable` (or upgrade/reject non-serializable mutations on rule-governed collections to prevent SI write-skew bypasses).
     - Evaluate affected `RuleDef`s against the transaction's merged read/write view at commit time (`Transaction::commit_locked`), recording SIREAD predicate dependencies so concurrent transactions modifying other rows in the invariant scope trigger `ErrorCode::Conflict` (`40001`) rather than committing an invariant violation.
     - On violation, abort cleanly (`ErrorCode::ConstraintViolation`) before WAL append.
4. **M14 Branch Compatibility:**
   - Rules evaluate against the transaction's branch overlay (`main` or `branch != "main"`), enabling safe invariant testing on CoW branches without mutating `main`.
5. **Strict Sandbox & Resource Limits:**
   - Rules are pure declarative `varta-ir` boolean/aggregate expressions bounded by `ExecutionLimits` (`max_scanned_rows`, `max_expr_depth`); no procedural loops, I/O, or network calls.

## Consequences

- **Positive:** Prevents cross-record business invariant races across SQL, VartaQL, and embedded APIs through one shared `varta-ir` + `varta-txn` pipeline; unblocks `FMC01` / `FMC03`.
- **Negative:** Adds bounded commit-time evaluation overhead only on collections with active `RuleDef`s; requires `Serializable` isolation for writes touching rule-governed collections.
