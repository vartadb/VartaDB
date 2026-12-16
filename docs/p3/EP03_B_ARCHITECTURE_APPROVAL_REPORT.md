# EP03-B Architecture Approval Report — VartaScript Semantic Compiler & Pure Runtime

- **Date:** 2026-12-16
- **Branch:** `p3/arch-m16-ep03b-prep` (documentation-only; zero `crates/`, `Cargo.*`, or `fuzz/` edits)
- **Baseline:** `phase-3-dev` (`bfd62972d784ce280a625a9e2dda6aa39cf15d2c`), workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`
- **Accepted Upstream:** `EP03-A` (`444207c`, merged via PR #2 `bfd62972d784ce280a625a9e2dda6aa39cf15d2c`)
- **Preserved Invariants:** `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`
- **Mode:** `ARCHITECTURE_PREPARATION_ONLY` (`STOP` at **`EP03_B_ARCHITECTURE_APPROVAL_GATE`**)

---

## 1. Deliverables Inventory

| # | Deliverable | Path | Status |
|---|---|---|---|
| 1 | Governing ADR (`ADR-0022`) | [0022-ep03-vartascript-compiler-and-runtime.md](../adr/0022-ep03-vartascript-compiler-and-runtime.md) | `ACCEPTED` (for `EP03-A`) / `PROPOSED` (`EP03-B` gate) |
| 2 | `EP03-B` Architecture & Implementation Package | [EP03_B_ARCHITECTURE_PACKAGE.md](EP03_B_ARCHITECTURE_PACKAGE.md) | `PROPOSED` |
| 3 | `EP03-B` Architecture Approval Report (this file) | [EP03_B_ARCHITECTURE_APPROVAL_REPORT.md](EP03_B_ARCHITECTURE_APPROVAL_REPORT.md) | `COMPLETE` |

---

## 2. Architecture & Risk Summary

1. **Strict Isolation (`crates/varta-script`):** `EP03-B` extends `crates/varta-script` (`#![forbid(unsafe_code)]`, depends only on `varta-types`) with name resolution, strict type/effect checking (`PURE < READ < WRITE`), acyclic call DAG, PIR lowering & verification, and a budgeted iterative frame interpreter (`1M` fuel, `16 MiB` live VM values, `32` call depth, `10k` loop/list bound, `5s` deadline).
2. **`Decimal` `RoundingMode::Down` Alignment:** `varta_types::RoundingMode` currently exposes `HalfEven`, `HalfUp`, and `Floor`. `EP03-B` explicitly requires toward-zero `RoundingMode::Down` (distinct from `Floor` on negative numbers).
3. **Explicit Exclusions:** Zero SQL/VartaQL/DB binding (`EP03-C`), zero write procedures (`EP03-D`), zero persistent catalog deployment (`EP06`), zero triggers/async (`EP04`/`EP05`), and zero `VartaCache`/`VartaRESP`.
4. **Parallel Execution Risk:** Minimal—`crates/varta-script` has zero downstream workspace dependents until `EP03-C`, allowing `EP03-B` to proceed cleanly in parallel with `M16-A` or `TD03` review.

---

## 3. Unresolved Owner Decisions (`EP03_B_ARCHITECTURE_APPROVAL_GATE`)

1. **Approve `EP03_B_ARCHITECTURE_PACKAGE.md`** (`VS-CORE` semantic compiler, PIR verifier, pure VM, differential/fuzz/benchmark plan).
2. **Confirm `RoundingMode::Down` Placement:** Add `RoundingMode::Down` to `varta-types` (recommended) vs local helper in `varta-script`.
3. **Authorize `EP03-B` Start** on `p3/ep03-b-runtime`.
