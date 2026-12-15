# VartaDB Phase 3 — Next Milestone Architecture & Approval Package

**Date:** 2026-12-15
**Gate:** `PHASE_3_NEXT_MILESTONE_ARCHITECTURE_APPROVAL_GATE`
**Accepted Baseline:** `M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` (`cab81fe`) + `M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` (`310b1fb`, manifest [m14_qualification_manifest.json](../m14_qualification_manifest.json))

---

## 1. Dependency Review (`M15 → M14 → TD02/TD03 → M16 → EP01–04/SQLC08 → M17`)

Reconciling [VartaDB_PRD_V5.md](../plan/VartaDB_PRD_V5.md), [PHASE_3_IMPLEMENTATION_PLAN.md](../PHASE_3_IMPLEMENTATION_PLAN.md), [STATUS.md](../STATUS.md), and [IMPLEMENTATION_PLAN.md](../IMPLEMENTATION_PLAN.md):

1. **`TD02` (`VartaRules`):** Requires `M15` (SSI serializability / SIREAD predicate locking) so cross-record invariants cannot be bypassed by concurrent write-skew. **Eligible now (`M15` qualified).**
2. **`TD03` (`VartaUndo`):** Requires `M14` (retained MVCC before/after history + `min_retained_seq` floor) + `S07` guarded approvals + `ChainedAuditLog`. **Eligible now (`M14` qualified).**
3. **Parallelism Assessment (`TD02` vs `TD03`):** `TD02` and `TD03` have disjoint core components (`varta-catalog` rule registry + commit-time invariant check vs compensating preview/approval/apply) and **may execute in parallel or sequentially (`TD02 → TD03`)**. Executing `TD02` first (or integrating `TD02` before `TD03` execution) ensures compensating transactions in `TD03` automatically validate `TD02` business invariants.
4. **Subsequent Milestones (Remain `PLANNED`, Not Authorized):**
   - `M16` (Consensus Replication & Sharding): requires `M14` + `M15` + `ADR-0012` / `ADR-0020 (M16)` Raft adapter.
   - `EP01–04` & `SQLC08`: requires `M15` + `M14` + `SQLC01` resolution (for `SQLC08` formal Core SQL:2023 claim).
   - `M17` (`pgwire` v3): requires stable `varta-ir` + `SQLC08`/`EP02` metadata.

---

## 2. Next Eligible Milestone Package: `TD02` (`VartaRules`) & `TD03` (`VartaUndo`)

### 2.1 Exact PRD Requirement Inventory
- **`TD02` (`PRD V5` §P3B):** Versioned declarative cross-record business invariants (e.g., balance >= 0, stock >= allocated) enforced atomically at commit; pre-activation validation on existing data; no arbitrary code or network effects; requires `M15` serialization against write-skew/predicate races.
- **`TD03` (`PRD V5` §P3B):** Selective compensating transaction from retained before/after history, actor, and dependencies; conflict preview against later updates and irreversible external effects; never rewrite committed audit history or silently restore expired/deleted data; fail closed on unsafe undo.

### 2.2 Existing Implementation Assessment
- **Ready:** `varta-txn` `IsolationLevel::Serializable` + `SsiTracker` (`M15`), `MvccCollection` retained versions + `min_retained_seq` + CoW branches (`M14`), `varta-ir` expression evaluator (`varta-query`), `S07` `guarded_mutations` preview/approve/execute pattern, `ChainedAuditLog` (`ADR-0016`), and `CdcStore` (`ADR-0017`).
- **Missing:** `RuleDef` catalog persistence (`TD02`), commit-time `RuleDef` evaluation hook inside `Transaction::commit_locked` (`TD02`), and MVCC history diff/compensation planner + conflict detector (`TD03`).

### 2.3–2.12 Architecture Summary (`TD02` + `TD03`)
- **Proposed Changes:** See [ADR-0020](../adr/0020-td02-vartarules-cross-record-invariants.md) (`TD02`) and [ADR-0021](../adr/0021-td03-vartaundo-selective-compensation.md) (`TD03`).
- **M15 SSI & M14 Branch Compatibility:** `TD02` upgrades/requires `Serializable` for writes on rule-governed collections so SIREAD predicate locks protect aggregate/multi-row checks; works identically on `main` and `M14` CoW branches. `TD03` reads retained `M14` MVCC history (`>= min_retained_seq`), checks `latest_seq > target_seq` conflicts, and commits compensating writes under `Serializable`.
- **Storage, WAL & Recovery:** Add `StorageOp::{CreateRule, DropRule}` and `CheckpointState.rules` (`#[serde(default)]`) so rules survive checkpoint/WAL reopen; `TD03` writes normal forward `WalRecord` mutations.
- **Security, Audit & CDC:** `ddl`/`admin` RBAC for `TD02` rule DDL; separation-of-duties approval + `RowFieldPolicy` redaction for `TD03` preview/execute; immutable `ChainedAuditLog` entries for all rule/undo lifecycle actions; forward compensating CDC events only (never mutating historical CDC/audit).
- **SQL, VartaQL & Shared IR:** Declarative `CREATE RULE` / `DROP RULE` (`TD02`) and `PREVIEW UNDO` / `EXECUTE UNDO` (`TD03`) routed through `varta-ir` and `Session` APIs.
- **Connector & Studio Impact:** Expose rule/undo capability flags in `/v1/capabilities`; existing SDKs and Studio continue working unchanged (`CodeOnlyUnsupported` for new DDL until UI/SDK support is added).
- **Resource Limits:** Rules bounded by `ExecutionLimits` (`max_scanned_rows`, `max_expr_depth`); `TD03` batch size bounded by `max_writes_per_txn`.

### 2.13 Implementation Stages
1. **Stage 1 (`TD02-A`):** `RuleDef` in `varta-catalog`, `StorageOp::{CreateRule, DropRule}`, checkpoint persistence, pre-activation validation.
2. **Stage 2 (`TD02-B`):** Commit-time `Serializable` rule evaluation in `varta-txn` + SQL/VartaQL/Core integration + VARF/SSI write-skew tests.
3. **Stage 3 (`TD03-A`):** History-based compensation planner, conflict detector (`latest_seq > target_seq`), `min_retained_seq` fail-closed guard.
4. **Stage 4 (`TD03-B`):** Approval workflow, idempotent execution, crash recovery, audit/CDC verification.

### 2.14–2.16 Qualification, Regression & Rollback Plan
- **VARF & Regression:** Multi-worker write-skew counterexamples against `TD02` rules, rule migration, `TD03` expired-history refusal, later-update conflict refusal, crash-at-every-boundary recovery, `M15` + `M14` full regression.
- **Rollback:** Feature-gated behind `RuleDef` / `TD03` APIs with `#[serde(default)]` checkpoint fields; disabling rules or rejecting new `CREATE RULE` / `UNDO` requires zero storage format downgrade.

### 2.17–2.18 Proposed ADRs & Required Owner Decisions
- Approve [ADR-0020](../adr/0020-td02-vartarules-cross-record-invariants.md) (`TD02`) and/or [ADR-0021](../adr/0021-td03-vartaundo-selective-compensation.md) (`TD03`).
- Authorize implementation branch `p3/td02-vartarules` (and optionally `p3/td03-vartaundo`).

---

## 3. Parallel Preparation Summaries (Section 5 — Not Authorized for Implementation)

- **`M16` (Raft Consensus Replication):** Vetted Rust Raft adapter extending [ADR-0012](../adr/0012-fmc-shared-nothing-consensus-topology.md) (`2/2/1` quorum), leader fencing, majority WAL ack, encrypted snapshot install; requires formal model checking + partition/power-loss fault injection.
- **`EP01–04` (Views, Analytics, `VartaScript`, Triggers):** Security-invoker logical views & materialized views (`EP01`), window functions + bounded recursive CTEs (`EP02`), sandboxed `VartaScript` over `varta-ir` (`EP03`), transactional `BEFORE`/`AFTER` triggers (`EP04`).
- **`SQLC08` (Core SQL:2023):** Gap matrix and `varta-ir` lowering prepared; formal ISO conformance claim remains blocked by `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`.
