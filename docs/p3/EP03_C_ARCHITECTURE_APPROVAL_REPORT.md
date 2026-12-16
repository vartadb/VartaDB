# EP03-C Architecture Approval Report

**Document:** `EP03-C-REPORT-001`  
**Date:** 2026-12-16  
**Branch:** `p3/ep03-c-db-architecture-prep` (documentation-only)  
**Mode:** `PLAN_AND_DRAFT` (**STOP** at **`VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE`**)  
**Zero-Code Invariant:** Verified — no changes to `crates/`, `Cargo.toml`, `Cargo.lock`, or `fuzz/`.

---

## 1. Consolidated Architecture Review Summary

This architecture preparation package defines the complete database, transaction, security, and conformance design for **`EP03-C` (`VS-DB` query & security integration)**, aligned 100% with [ADR-0022](../adr/0022-ep03-vartascript-compiler-and-runtime.md), [VartaScript_Language_Specification_V1.md](../plan/VartaScript_Language_Specification_V1.md) (`§7–§10`), [VartaScript_Compiler_Architecture.md](../plan/VartaScript_Compiler_Architecture.md) (`§5.5`, `§6–§8`), and [EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md](EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md).

### Key Architectural Guarantees
1. **Acyclic Crate Boundaries:** `crates/varta-script` (`#![forbid(unsafe_code)]`) remains decoupled from `varta-core`, `varta-sql`, `varta-vql`, `varta-ir`, `varta-query`, `varta-txn`, and `varta-security` via the narrow `CompileBinder` and `ScriptHost` traits implemented in `varta-core`.
2. **Zero String Interpolation:** `:name` placeholders in static query literals are translated token-aware using `varta-sql` (`$1..$n`) and `varta-vql` (`$name`) lexers into `varta-ir` `ValueExpr::Param` slots, with exact key-set verification and strict statement allowlisting.
3. **Strict Type & Projection Safety:** `Option[T]` (`NULL` → `None`), nominal `record` projection, `Decimal` (`RoundingMode::Down` toward-zero distinct from `Floor`), `Date` vs `Timestamp` descriptor disambiguation, and VartaQL `Missing` rejection.
4. **Single Engine & Security Invoker Only:** Caller transaction (`SnapshotIsolation` / `Serializable`), `TD02` VartaRules, `M14` CoW branch isolation, `SEC-03`/`SEC-04`/`VQL11` non-enumerating masking, `ADR-0016` audit, and `ADR-0017` committed-only CDC are reused without duplication or privilege escalation.
5. **Bounded Streaming & Tokio Safety:** `1,000`-row / `4 MiB`-byte streaming caps enforced during materialization, safe-point `check_cancelled()`, no locks held across `.await`, and `UnknownCommit` classification on post-commit ambiguity.

---

## 2. Deliverables Inventory

| # | Deliverable | Path | Status |
|---|---|---|---|
| 1 | `EP03-C` Architecture Package | [EP03_C_ARCHITECTURE_PACKAGE.md](EP03_C_ARCHITECTURE_PACKAGE.md) | `DRAFTED` |
| 2 | `EP03-C` Implementation Plan | [EP03_C_IMPLEMENTATION_PLAN.md](EP03_C_IMPLEMENTATION_PLAN.md) | `DRAFTED` |
| 3 | `EP03-C` Conformance & Security Matrix | [EP03_C_CONFORMANCE_AND_SECURITY_MATRIX.md](EP03_C_CONFORMANCE_AND_SECURITY_MATRIX.md) | `DRAFTED` |
| 4 | `EP03-C` Architecture Approval Report (this file) | [EP03_C_ARCHITECTURE_APPROVAL_REPORT.md](EP03_C_ARCHITECTURE_APPROVAL_REPORT.md) | `COMPLETE` |

---

## 3. Unresolved Owner Decisions (Required Before `EP03-C` Code Starts)

1. **Antecedent Slice Completion (`EP03-B`):** `EP03-C` implementation requires `EP03-B` (`p3/ep03-b-compiler-runtime`) to be qualified and owner-accepted first.
2. **`FieldType::Date` vs `FieldType::Timestamp` Descriptor Strategy:** Confirm whether `EP03-C` should enforce `Date` vs `Timestamp` purely in the `CompileBinder` / `RecordDescriptor` metadata layer or also add a dedicated `FieldType::Date` variant in `varta-types` / `varta-sql` DDL.
3. **Standalone `WRITE` Idempotency Contract (`VST-X09`):** Confirm whether `EP03-D` will include a durable request/outcome idempotency registry for whole-invocation `SQLSTATE 40001` retries, or keep automatic standalone write retries disabled (`UNSUPPORTED_APPROVED_SCOPE`).
4. **`TD03` VartaUndo Gate (`VST-X10`):** `VST-X10` remains gated until `TD03` (`p3/td03-vartaundo`) receives explicit owner acceptance on `phase-3-dev`.
5. **Explicit Non-Authorization:** Confirm continued exclusion of `EP06` (`VS-DEPLOY`), `EP04` (`VS-TRIGGER`), `EP05` (`VS-ASYNC`), and `PRD V7` `VartaCache`/`VartaRESP` from `EP03-C`.

---

## 4. Gate Status

- **Current Gate:** **`VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE`** (**STOP**)
- **Next Action:** Owner review and sign-off on the `EP03-C` architecture package and unresolved decisions above before authorizing any `EP03-C` production code.
