# ADR-0009: Typed Reusable Query Contracts (`S06`)

- **Status:** Accepted
- **Date:** 2026-12-09
- **Phase / Task:** Phase 2.5 — `S06` (aligns with PRD v1.3, VartaQL Language Specification v0.2-draft §6, and Development Plan v2.1)

## Context

VartaQL §6 and PRD v1.3 require typed reusable query contracts as a mandatory P2 differentiator:
- Immutable, versioned contract definitions registered through an authorized administrative API (never as a side effect of ordinary reads).
- Explicit typed parameter validation and output shape validation with distinct optional (`required: false`) and nullable (`nullable: true`) field semantics.
- Static effect inference from the shared typed IR (`varta_ir::statement_effect`), ensuring `read_only` contracts cannot execute mutations or catalog/transaction operations.
- Strict policy intersection (`server ∩ tenant ∩ principal ∩ contract`): contracts can tighten resource caps or access, never broaden privileges (`L18`).
- Separate tracking of `scanned_rows` vs `returned_rows`, cooperative deadline and bounded memory enforcement, catalog-change plan invalidation, SHA-256 audit fingerprinting, and fail-closed terminal error semantics (`L21`: never return partial chunks as complete success).
- Equivalent enforcement across both VartaQL and SQL frontends.

## Decision

1. **Catalog Epoch (`varta_catalog::Catalog::version()`):**
   `Catalog` maintains a monotonically increasing `u64` version incremented on every collection/schema/index mutation. Compiled contract plans record the catalog version they were bound against and are invalidated and re-bound whenever `catalog.version()` advances.

2. **Executor Resource Counters & Caps (`varta_query::executor`):**
   `ExecutionLimits` adds optional `max_scanned_rows` and `max_memory_bytes` bounds enforced during scan, filter, sort, join, and union operators. `execute_in_txn_with_stats` returns `(QueryOutput, ExecutionStats)` reporting `scanned_rows`, `returned_rows`, and `estimated_memory_bytes` separately while keeping `execute_in_txn` backward-compatible.

3. **Contract Registry & Execution Pipeline (`varta_core::contracts`):**
   - `Engine::register_query_contract` requires `Permission::Admin` and stores immutable `(name, version)` definitions.
   - `parse_vql_contract_def` supports the VartaQL §6 `query name(params) -> List<{...}>: contract: ...` syntax in addition to programmatic `QueryContractDef` construction for both VartaQL and SQL bodies.
   - `Engine::execute_query_contract` validates parameters, computes `effective_policy = server ∩ tenant ∩ principal ∩ contract`, checks/rebinds cached `PhysicalPlan` against `Catalog::version()`, executes under `CancelToken` deadline + `ExecutionLimits`, validates every output row against the declared result schema, and appends a `ChainedAuditLog` record containing the SHA-256 `audit_fingerprint`.
   - Any resource limit, deadline, or output-validation failure aborts execution and returns an explicit `VartaError` with zero partial rows (`L21`).

## Consequences

- Both VartaQL and SQL queries can be bound into typed, resource-capped, audited contracts without duplicating execution or security logic.
- Existing `Session::execute` / `execute_sql` paths remain intact; contract execution layers cleanly on top of `varta-ir`, `varta-query`, `varta-catalog`, and `varta-security`.
