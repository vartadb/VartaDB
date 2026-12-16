# VartaScript Architecture Approval Report (`EP03`)

**Date:** 2026-12-16  
**Branch:** `p3/ep03-vartascript-spec` (documentation-only, forked from `phase-3-dev` at `fc7197b07b2fea6aba351e328f3bd1e890ad5b49`)  
**Mode:** `PLAN_AND_DRAFT` (`STOP` at **`VARTASCRIPT_ARCHITECTURE_APPROVAL_GATE`**)  
**Preserved Concurrent Work:** `p3/td03-vartaundo` (`ede2a10`, pushed to `origin/p3/td03-vartaundo`), `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`.

---

## 1. Stage A — Baseline & Conflict Audit Findings

Auditing the three proposed VartaScript specifications against `phase-3-dev` (`fc7197b`) and workspace crates (`crates/varta-types`, `crates/varta-sql`, `crates/varta-vql`, `crates/varta-ir`, `Cargo.toml`, `docs/adr/`, `docs/plan/VartaDB_PRD_V6.md`) identified four concrete conflicts, all resolved in the updated specifications and `ADR-0022`:

1. **SQL Parameter Placeholder Syntax (`:name` vs `$1`):**
   - `crates/varta-sql/src/lib.rs` (`SqlTokenKind::Param`) currently accepts only positional `$<digits>` (`$1`, `$2`), whereas VartaScript templates use `:name` + `{name: expr}`.
   - **Resolution:** Retain `:name` in `.vts` source and implement a token-aware compile-time bridge in `EP03-C` (`varta-core`) that translates `:name` tokens to positional `$1..$n` / `$name` `varta-ir` parameters without string interpolation.
2. **`Decimal` & `RoundingMode` & `Date`/`Timestamp` Alignment:**
   - `crates/varta-types/src/value.rs` already provides `Decimal` (`MAX_PRECISION=38`, `MAX_SCALE=38`), `Timestamp(i64)` (UTC ns), and `Date(i32)`. However, `varta_types::RoundingMode` defines `HalfEven`, `HalfUp`, and `Floor` (not toward-zero `DOWN`), and `crates/varta-sql/src/lib.rs` DDL maps `DATE` to `FieldType::Timestamp`.
   - **Resolution:** Specify explicit toward-zero `DOWN` rounding in `ADR-0022` (never aliasing to `Floor`) and explicit `Date` vs `Timestamp` handling in `VS-DB` projection descriptors.
3. **TD02 / TD03 Governance Baseline:**
   - `TD02` (`VartaRules`) is `OWNER_APPROVED` at `40bcb8e`; `TD03` (`VartaUndo`) is in local qualification on `p3/td03-vartaundo` (`ede2a10`), not yet owner-accepted on `phase-3-dev`.
   - **Resolution:** All three VartaScript docs updated to reflect `fc7197b`/`40bcb8e`; `VST-X10` explicitly gated on `TD03` owner acceptance.
4. **PRD V6 & VARF Non-Renumbering:**
   - `VartaDB_PRD_V6.md` (`Rev 1.7`) and `VF-001–032` (`T00–T13`) are preserved intact. `VS01–VS20` are integrated as subordinate requirements under `§10C` (`EP03`) in `Rev 1.8-draft`, and all `62` `VST-*` groups map cleanly under `VF-001–032`.

---

## 2. Deliverables Inventory

| # | Deliverable | Path | Status |
|---|---|---|---|
| 1 | Updated Draft PRD V6 (`§10C` `EP03` + Appendix A) | [VartaDB_PRD_V6.md](../plan/VartaDB_PRD_V6.md) | `DRAFTED` |
| 2 | Updated PRD Change Log (`Rev 1.8-draft`) | [VartaDB_PRD_V6.md](../plan/VartaDB_PRD_V6.md#L38) | `DRAFTED` |
| 3 | Reconciled VartaScript Specs (Language, Arch, Conformance) | [VartaScript_Language_Specification_V1.md](../plan/VartaScript_Language_Specification_V1.md), [VartaScript_Compiler_Architecture.md](../plan/VartaScript_Compiler_Architecture.md), [VartaScript_Conformance_and_Testing_Specification.md](../plan/VartaScript_Conformance_and_Testing_Specification.md) | `RECONCILED` |
| 4 | Traceability Matrix (`VS01–20` & `62` `VST-*` groups) | [VARTASCRIPT_TRACEABILITY_AND_VARF_PLAN.md](VARTASCRIPT_TRACEABILITY_AND_VARF_PLAN.md) | `DRAFTED` |
| 5 | Proposed Architecture ADR (`ADR-0022`) | [0022-ep03-vartascript-compiler-and-runtime.md](../adr/0022-ep03-vartascript-compiler-and-runtime.md) | `PROPOSED` |
| 6 | `EP03-A..E` Implementation Plan & Boundaries | [EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md](EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md) | `DRAFTED` |
| 7 | VARF Qualification & Perf/Fuzz Plan | [VARTASCRIPT_TRACEABILITY_AND_VARF_PLAN.md](VARTASCRIPT_TRACEABILITY_AND_VARF_PLAN.md) | `DRAFTED` |
| 8 | Architecture Approval Report (this file) | [VARTASCRIPT_ARCHITECTURE_APPROVAL_REPORT.md](VARTASCRIPT_ARCHITECTURE_APPROVAL_REPORT.md) | `COMPLETE` |
| 9 | Branch, Commit SHA & Governance Check | `p3/ep03-vartascript-spec` (verified via `validate_governance.py --ci`) | `VERIFIED` |

---

## 3. Gate Decision & Next Step

- **Current Gate:** **`VARTASCRIPT_ARCHITECTURE_APPROVAL_GATE`** (`STOP` — no production code, Cargo changes, or engine edits made).
- **Owner Action Requested:** Review and approve `ADR-0022`, the Stage A reconciliations, and authorization to begin `EP03-A` (`p3/ep03-a-parser`) when ready.
