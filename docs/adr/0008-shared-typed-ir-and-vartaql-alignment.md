# ADR-0008: Shared Typed IR (`varta-ir`) and VartaQL v0.2-draft Alignment (`S04`)

- **Status:** Accepted
- **Date:** 2026-12-09
- **Phase:** Phase 2.5 (`S04`)

## Context
PRD v1.3 and VartaQL Language Specification v0.2-draft require:
1. A language-neutral shared typed IR (`varta-ir`) that both VartaQL (`varta-vql`) and SQL S1/S2 (`varta-sql`, `S03`) lower into, sharing one catalog binder, one authorization boundary, and one planner/executor.
2. Ordered pipeline stage semantics for VartaQL (`Vec<PipelineStage>`), replacing fixed-slot `QueryStmt` assumptions so stage order (e.g., `take` before `sort` vs `sort` before `take`, `select` removing unselected fields from subsequent scope) is preserved and enforced.
3. Normative VartaQL v0.2-draft spellings (`.take(n)`, `.group(...)`, `.aggregate(...)`, `select(alias = path)`, multi-key `sort(...)`, `//` comments, backtick-quoted identifiers) while retaining legacy `.limit(n)`, `.group_by(...)`, `.agg(...)` as explicit compatible aliases.
4. Three-valued predicate logic (`TruthValue::{True, False, Unknown}`) replacing two-valued `false`-on-null/missing comparisons so `not (age == 28)` evaluates to `Unknown` on null/missing (`L02`).
5. Explicit `ErrorCode::UnknownField` and `ErrorCode::UnsupportedFeature` in `varta-types`.

## Decision
1. Add `crates/varta-ir` depending only on `varta-types`, `varta-catalog`, and `varta-vql` (preserving acyclic DAG: `types → catalog/vql → ir → query → core`).
2. `varta-ir` defines `IrStatement`, `IrPipeline`, `IrStage`, `IrExpr`, `IrEffect`, `SemanticMode::{VartaQl, Sql}`, and `TruthValue::{True, False, Unknown}` with Kleene 3-valued `and`/`or`/`not`.
3. `varta-vql` parses into an ordered `Vec<PipelineStage>` on `QueryStmt`, while keeping compatible accessors/builders for existing callers.
4. `varta-query` lowers `Statement` → `IrStatement` (via `varta-ir`), validates visible scope after `Project` (emitting `UNKNOWN_FIELD` for removed/unknown fields in subsequent stages), and evaluates predicates using `TruthValue` where `WHERE` retains `True` only.

## Consequences
- `S03` (`varta-sql`) can lower SQL S1/S2 ASTs directly into `varta-ir::IrStatement` with `SemanticMode::Sql` without duplicating planning, authorization, or execution.
- Existing `.vql` queries using `.limit()`, `.group_by()`, `.agg()` remain functional via explicit aliases while canonical `.take()`, `.group()`, `.aggregate()` are supported and tested against `L01–L17`.
