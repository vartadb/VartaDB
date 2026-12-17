# VartaScript (`EP03`) Coordination Status

**Date:** 2026-12-17  
**Baseline `phase-3-dev`:** `0e6ab25` (`0e6ab25703e1aaaa09cc1bbef50d8bfff422a977`)  
**Scope:** Documentation-only status reconciliation of `EP03-A`, `EP03-B` (PR #5), and `EP03-C` architecture preparation (**no database runtime integration**).

> [!NOTE]
> **Environment Tooling Note:** `gh` CLI is not installed in the current local environment (`zsh: command not found: gh`), so live GitHub PR #5 review/merge metadata could not be queried via `gh pr view 5 --repo vartadb/VartaDB`. All `EP03-B` / PR #5 status below is reconciled directly from repository git history (`origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6`), `EP03_B_QUALIFICATION_MANIFEST.json`, `EP03_B_QUALIFICATION_REPORT.md`, and `PHASE_3_MILESTONE_MANIFEST.json`.

---

## 1. Slice Status Matrix (`EP03-A` – `EP03-E`)

| Slice | Branch / Commit | Status | Summary & Evidence |
|---|---|---|---|
| **EP03-A** (`VS-CORE` Lexer & Parser) | `p3/ep03-a-parser` -> merged to `phase-3-dev` via PR #2 (`bfd6297`, code `444207c`, closure `0e6ab25`) | **`EP03_A_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`** | `crates/varta-script` (`#![forbid(unsafe_code)]`), 4-space indent lexer, bounded iterative parser, `vscript_parser` 900s fuzz (`49800459910`), CI (`49800467132`), `varf` correctness PASS. |
| **EP03-B** (`VS-CORE` Semantic Compiler, PIR Verifier & Pure Runtime) | `origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6` (frozen code SHA `9b6afdd`, PR #5) | **`QUALIFICATION_PASS_AWAITING_OWNER_ACCEPTANCE`** *(Not yet merged into `phase-3-dev` `0e6ab25`)* | Name/type/effect lattice (`PURE < READ < WRITE`), checked `Int`/`Decimal` (`RoundingMode::Down` toward zero), PIR verifier, budgeted VM (`1M` fuel, `16 MiB` VM memory, `32` depth, `10k` loops). All workspace/conformance/proptest/resource-audit checks PASS. |
| **EP03-C** (`VS-DB` Query & Security Integration) | `origin/p3/ep03-c-db-architecture-prep` @ `acd7cdc` | **`PROPOSED` (`ARCHITECTURE_PREPARATION_COMPLETE`)** *(No production DB code)* | Docs-only architecture package (`EP03_C_ARCHITECTURE_PACKAGE.md`, `EP03_C_IMPLEMENTATION_PLAN.md`, `EP03_C_CONFORMANCE_AND_SECURITY_MATRIX.md`, `EP03_C_ARCHITECTURE_APPROVAL_REPORT.md`). |
| **EP03-D** (`VS-DB` `WRITE` Procedures) | — | **`PLANNED` / `BLOCKED`** | Gated on `EP03-C` qualification + `TD02` (`40bcb8e`) + `TD03` (`63fa101`, for `VST-X10`). |
| **EP03-E** (Capabilities, 60-min Soak & SDK/Studio) | — | **`PLANNED` / `BLOCKED`** | Gated on `EP03-D` qualification. |

---

## 2. `EP03-B` Qualification & PR #5 Reconciliation

From `origin/p3/ep03-b-compiler-runtime` (`fbb4ed6`, frozen code `9b6afddde6c40e51740832767eae59cdd44db3a0`):

- **Remote CI (PR #5, run `49831229628`):** `format_clippy` = `PASS`, `ubuntu-latest` = `PASS`, `windows-latest` = `PASS`, `macos-latest` = `CANCELLED` (covered by local `aarch64-apple-darwin` run).
- **Fuzzing (900s Linux GNU ASan):**
  - `vscript_pir_decode` (run `49831272805` on `9b6afdd`): `PASS` — `51,680,471` runs in `901s` (`57,359` exec/s, `168 MB` peak RSS, `0` crashes), verifying fix for prior OOB slot defect (`49826073997`, regression test `fuzz_49826073997_pir_decode_oob_slot_no_panic`).
  - `vscript_parser` (run `49826081078` on `7933d71`): `PASS`.
- **Sustained Pure-Runtime Soak (`ep03_b_soak_7933d715.log`):** `PASS` — `900.01s`, `379,345` compile ops, `37,934,468` exec ops (`42,148.95` exec/s), `0` unexpected errors, `max_vm_mem_bytes = 2,784`, `peak_rss_kib = 4,000`.
- **Governance & Compatibility:** `#![forbid(unsafe_code)]`, `validate_governance.py --ci` = `PASS`, zero `varta-ir`/wire/SQL/VartaQL breaking changes, `varta-script` remains decoupled from `varta-core`/`varta-sql`/`varta-vql`.

**Required Action to Advance:** Owner acceptance of `VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE` and merge of PR #5 (`p3/ep03-b-compiler-runtime` @ `fbb4ed6`) into `phase-3-dev` (plus `PHASE_3_MILESTONE_MANIFEST.json` update on `phase-3-dev`).

---

## 3. `EP03-C` Architecture Preparation Summary

Prepared on `origin/p3/ep03-c-db-architecture-prep` (`acd7cdc`, docs-only):

1. **Acyclic Crate Boundary:** `varta-script` depends only on `varta-types` and defines narrow `CompileBinder` / `ScriptHost` traits; `varta-core` implements the adapters over `varta-sql`, `varta-vql`, `varta-ir`, `varta-query`, `varta-txn`, `varta-security`, and `varta-catalog`.
2. **Token-Aware Parameter Binding:** Static template literals with `:name` placeholders are lexed by the real `varta-sql` / `varta-vql` tokenizer (never string-interpolated) and bound out-of-band as typed `varta_types::Value` slots (`$1..$n` for SQL, `$name` for VartaQL) with exact arity/key validation.
3. **Single `varta-ir` Allowlist & Security:** Only single `SELECT` / read-only VartaQL (`READ`) and single `INSERT`/`UPDATE`/`DELETE` (`WRITE`, deferred to `EP03-D` execution) are allowed; multi-statements, DDL, and transaction/admin commands fail closed. Invoker RBAC (`SEC-03`), tenant isolation, `RowFieldPolicy` masking, `VQL11` non-enumerating errors, and schema/policy generation invalidation are enforced in `varta-core`.
4. **Explicit Exclusions Preserved:** `EP06` (`VS-DEPLOY` persistent catalog procedures), `EP04` (`VS-TRIGGER`), `EP05` (`VS-ASYNC`), and proposed `PRD V7` `VartaCache`/`VartaRESP` remain **NOT authorized**.

---

## 4. Next Gates

1. Owner review & merge of **PR #5 (`EP03-B`)** into `phase-3-dev`.
2. Owner review & approval of **`VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE`** before starting `EP03-C` implementation on a branch forked from the post-PR-#5 `phase-3-dev`.
