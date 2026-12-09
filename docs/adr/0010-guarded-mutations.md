# ADR-0010: Guarded Mutations (`S07`)

- **Status:** Accepted
- **Date:** 2026-12-09
- **Phase / Task:** Phase 2.5 — `S07` (aligns with PRD v1.3, VartaQL Language Specification v0.2-draft §6, `L19`–`L20`, and Development Plan v2.1)

## Context

VartaQL §6 and PRD v1.3 require guarded mutations as a P2 single-node safety differentiator:
- `change <name>: target: ... action: ... guard: ...` registers an intent only; `preview` never commits or emits side effects.
- `preview` returns a bounded, redacted diff/count and an opaque server-issued preview ID bound to actor, tenant, catalog version, parameter/policy digests, exact target IDs, and the collection mutation epoch.
- `approve` is a separate authenticated action with configurable separation of duties (`approver != preview_actor`).
- Execution by preview ID requires reauthorization, expiry check, one-use atomic token consumption, idempotency lookup, and collection mutation epoch verification under the serialized commit coordinator (`L19`: concurrent matching insert invalidates preview with zero writes; `L20`: replay, expiry, cross-tenant, and raw SQL/VartaQL bypass denied).

## Decision

1. **Serialized Collection Mutation Epoch (`varta_txn::coordinator`):**
   `CoordinatorInner` maintains `collection_epochs: HashMap<String, u64>` incremented on every committed write to each collection. `Transaction::require_collection_epoch(collection, expected)` is validated inside `Transaction::commit()` while holding the coordinator mutex, eliminating any time-of-check/time-of-use gap.

2. **Guarded Mutation Registry & Lifecycle (`varta_core::guarded_mutations`):**
   - `parse_vql_guarded_mutation` parses VartaQL §6 `change <name>:` intents; `Engine::register_guarded_mutation` validates `IrEffect::Write` (`Update`/`Delete`) and stores immutable `(name, version)` intents.
   - `Engine::preview_guarded_mutation` executes a read-only snapshot scan, applies `RowFieldPolicy` redaction to bounded sample diffs (max 20 entries), enforces `max_affected`, and records a `PreviewRecord` with expiry, target IDs, digests, and `collection_epoch`.
   - `Engine::approve_guarded_mutation` authenticates a distinct approver (enforcing separation of duties when enabled) and checks tenant isolation and expiry.
   - `Engine::execute_guarded_mutation` validates actor/tenant/expiry/approval/idempotency, re-evaluates target IDs inside a transaction armed with `require_collection_epoch`, atomically consumes the one-use preview token, commits, and records `ChainedAuditLog` entries.

3. **SQL & VartaQL Bypass Prevention (`L20`):**
   `Engine::set_guarded_mutation_required(principal, collection, true)` blocks direct `Update` / `Delete` statements on that collection across both VartaQL (`Session::query`) and SQL (`Session::query_with_language(..., Sql)`), forcing mutations through the guarded preview/approval workflow.

## Consequences

- Concurrent inserts/updates/deletes from any frontend (VartaQL or SQL) bump `collection_epochs` and deterministically trigger stale-preview rejection (`L19`).
- Protected collections cannot be mutated via raw SQL or VartaQL bypasses (`L20`).
