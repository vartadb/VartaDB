# VartaDB Phase 3 — TD02 VartaRules Qualification Report

**Gate:** `PHASE_3_TD02_IMPLEMENTATION_QUALIFICATION_GATE`
**Recommendation:** **`CONDITIONAL_GO_FOR_TD02_QUALIFICATION`**
**Branch:** `p3/td02-vartarules`
**Code Candidate SHA:** `af07483c97c70259447f0457741aa09fcf79ffc2`
**Accepted Baseline:** `phase-3-dev` (`204d560283e9ba7aaffa3156778f6c6c1c0213c3` / `310b1fbd20ad6cf0c7907586966b68ce27848af8`)
**Workspace Version:** `0.2.0-dev` (`v0.2.0-alpha.1` immutable)
**Connector Baseline:** `b9d27d02871976a3f15dfe9687d92d06082b2447`
**Studio Baseline:** `c9fdb7759243428f239612f5d424207757709ee1`
**Governance Preserved:** `Independent Human Reviewer = PENDING`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `KL-02 = TARGET_MET`

---

## 1. Executive Summary

`TD02` (`VartaRules`: versioned declarative cross-record invariants) has been implemented on `p3/td02-vartarules` (`af07483c97c70259447f0457741aa09fcf79ffc2`) under approved `ADR-0020` and `docs/p3/TD02_ARCHITECTURE_REVIEW_CHECKLIST.md`.

All implemented `TD02` tests (`14/14` in `td02_vartarules`), `M14`/`M15` regression suites (`m14_temporal_branches` `16/16`, `m14_recovery_remediation` `6/6`, `m15_critical_ssi_regressions` `4/4`, `m15_hermitage_suite` `2/2`), workspace `--all-features` and `--no-default-features` test suites, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `VARF self-test`, `VARF smoke`, and `validate_governance.py --ci` **PASS** on the exact candidate.

The recommendation is `CONDITIONAL_GO_FOR_TD02_QUALIFICATION` (rather than unconditional `GO`) solely because:
1. `VartaDB-Studio` (`c9fdb77`) has an exhaustive `match` on `IrStatement` in `crates/studio-server/src/query_builder.rs` that requires arms for `IrStatement::{CreateRule, DropRule, ListRules}` when Studio is updated for `TD02`.
2. Remote multi-OS GitHub CI (`ubuntu-latest`, `macos-latest`, `windows-latest`) and dedicated long-duration fuzzing/soak for `p3/td02-vartarules` have not yet been dispatched on GitHub Actions.

---

## 2. Implemented Architecture & Scope (`TD02`)

1. **Catalog & Schema Dependency (`crates/varta-catalog/src/lib.rs`):**
   - Added `RuleDef { name, version, scope_collections, assertion_sql, enabled, created_at_ns }` and `Catalog.rules`.
   - Added `Catalog::{create_rule, drop_rule, list_rules, rules_for_collections}` and `drop_collection` rule-dependency guard (`ErrorCode::Conflict`).
2. **Storage & Crash Recovery (`crates/varta-storage/src/journal.rs`, `crates/varta-core/src/lib.rs`):**
   - Added `StorageOp::{CreateRule, DropRule}` and `#[serde(default)] pub rules: Vec<RuleDef>` on `CheckpointState` for backward compatibility with legacy checkpoints.
   - Wired WAL replay, checkpoint export/restore, and encrypted backup/restore.
3. **Shared IR, SQL & Planner (`crates/varta-ir/src/lib.rs`, `crates/varta-sql/src/lib.rs`, `crates/varta-query/src/planner.rs`):**
   - Added `IrStatement::{CreateRule, DropRule, ListRules}` and `statement_effect` entries.
   - Added SQL DDL/introspection syntax: `CREATE RULE <name> AS <select_sql>`, `DROP RULE [IF EXISTS] <name>`, `SHOW RULES`.
4. **Transaction & Commit-Time Enforcement (`crates/varta-txn/src/coordinator.rs`, `crates/varta-core/src/lib.rs`):**
   - Added `Transaction::isolation()` and `Transaction::written_collections()`.
   - Added `Engine::enforce_rules_before_commit` on all user commit paths (`execute_single_blocking` auto-commit, `SessionTransaction::commit`, `Session::commit_managed`).
   - Auto-commit queries touching rule-governed collections automatically upgrade to `IsolationLevel::Serializable`; explicit `SnapshotIsolation` transactions mutating rule-governed collections **fail closed** with `ErrorCode::InvalidQuery`.
   - Pre- and post-registration `Serializable` validation closes concurrent rule-activation race windows.
   - `apply_drop_collection` checks rule references before mutating `txn_mgr` or WAL.
   - `Session::{create_rule, drop_rule, list_rules}` require `Permission::Admin` (create/drop) and `Permission::Read` (list); violation errors never leak masked field values.

---

## 3. Verification & Test Results

| Check | Command | Result |
| :--- | :--- | :--- |
| Formatting | `cargo fmt --all -- --check` | **PASS** |
| Clippy | `cargo clippy --workspace --all-targets --all-features -- -D warnings` | **PASS** (0 errors; 2 pre-existing unused-dep manifest warnings) |
| TD02 Qualification Suite | `cargo test -p varta-core --test td02_vartarules --all-features` | **PASS (14/14)** |
| M14 Temporal & Branches | `cargo test -p varta-core --test m14_temporal_branches --all-features` | **PASS (16/16)** |
| M14 Recovery Remediation | `cargo test -p varta-core --test m14_recovery_remediation --all-features` | **PASS (6/6)** |
| M15 SSI Regressions | `cargo test -p varta-core --test m15_critical_ssi_regressions --all-features` | **PASS (4/4)** |
| M15 Hermitage Suite | `cargo test -p varta-core --test m15_hermitage_suite --all-features` | **PASS (2/2)** |
| Workspace All Features | `cargo test --workspace --all-features --lib --tests --bins` | **PASS (exit 0)** |
| Workspace No Default Features | `cargo test --workspace --no-default-features --lib --tests --bins` | **PASS (exit 0)** |
| VARF Self-Test | `python3 tools/varf/varf.py self-test` | **PASS** |
| VARF Smoke | `python3 tools/varf/varf.py run --suite smoke --profile disk --seed 42` | **PASS (exit 0)** |
| Governance Check | `python3 scripts/validate_governance.py --ci` | **PASS** |

---

## 4. Performance Benchmark (`td02_rules_bench --release`)

Executed on native `aarch64-apple-darwin`, 200 measured iterations per profile:

| Profile | Ops/sec | p50 (us) | p95 (us) | p99 (us) |
| :--- | ---: | ---: | ---: | ---: |
| `0_rules_main` | 37,037.9 | 25 | 33 | 40 |
| `1_rule_main` | 31,713.7 | 28 | 42 | 64 |
| `3_rules_main` | 23,527.7 | 40 | 51 | 59 |
| `1_rule_branch` | 30,961.2 | 28 | 48 | 59 |

---

## 5. Compatibility, Limitations & Non-Implemented Scope

- **VartaDB-Studio (`c9fdb77`):** `crates/studio-server/src/query_builder.rs` matches `IrStatement` exhaustively and requires adding arms for `IrStatement::{CreateRule, DropRule, ListRules}` in a Studio follow-up branch.
- **VartaDB-Connector (`b9d27d0`):** No wire-protocol breaking changes (`CREATE RULE` / `DROP RULE` / `SHOW RULES` execute over SQL query endpoints; `40001` / `ConstraintViolation` propagate via existing error frames).
- **TD03 (`ADR-0021`):** Architecture refined only; **zero** `TD03` production code implemented.
- **Remote CI / Linux / Windows:** Not yet executed remotely for `p3/td02-vartarules`.
