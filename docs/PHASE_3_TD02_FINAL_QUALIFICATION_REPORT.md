# VartaDB Phase 3 — TD02 VartaRules Final Qualification Report

**Gate:** `PHASE_3_TD02_FINAL_QUALIFICATION_GATE`
**Recommendation:** **`CONDITIONAL_GO_FOR_TD02_QUALIFICATION`** *(Local implementation, correctness, security, durability, Studio E2E, M14/M15 regressions, VARF correctness, and controlled 3-repetition benchmarks PASS; 3,600s sustained rule soak, 900s Linux GNU coverage-guided fuzzing, and remote multi-OS CI / 6-SDK / SQL-diff / Official Elle on the integrated `phase-3-dev` SHA remain `NOT_RUN` / `PENDING`.)*

---

## 1. Frozen Revisions & Provenance

- **VartaDB (`phase-3-dev`):** integrated TD02 code at `a944556` / merged at `d9d873345dc22e60e07557ee69a67873ba90cf8b` (+ formatting/docs closure commit on `phase-3-dev`)
- **Accepted Baseline:** `phase-3-dev` (`204d560283e9ba7aaffa3156778f6c6c1c0213c3` / `310b1fbd20ad6cf0c7907586966b68ce27848af8`)
- **VartaDB-Connector:** `b9d27d02871976a3f15dfe9687d92d06082b2447`
- **VartaDB-Studio (`p3/td02-studio-vartarules`):** `e24ebad07976106626354e5d4fe7a57656e042b6`
- **Immutable Release:** `v0.2.0-alpha.1` | **Workspace Version:** `0.2.0-dev`
- **Governance:** `Independent Human Reviewer = PENDING`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `KL-02 = TARGET_MET`, zero `TD03` production code implemented.

---

## 2. Rule Assertion & Activation Contract (Sections 3 & 4)

- **Activation Ordering:** `create_rule_internal` verifies `Permission::Admin` on `"*"`, parses & checks `IrEffect::Read` + single-column boolean projection + non-empty `scope_collections` + no `information_schema` + no `AS OF`, acquires tenant slot, pre-validates existing data in `IsolationLevel::Serializable`, registers `RuleDef` in `Catalog`, re-validates post-registration in `IsolationLevel::Serializable` (rolling back `Catalog` on failure), and persists `StorageOp::CreateRule` to WAL before returning.
- **Commit-Time Enforcement Paths:** `Engine::enforce_rules_before_commit` is enforced across all user mutation commit paths:
  1. `Session::execute_single_blocking` (auto-commit SQL & VartaQL — upgrades automatically to `IsolationLevel::Serializable`)
  2. `SessionTransaction::commit` (explicit `SnapshotIsolation` fails closed with `ErrorCode::InvalidQuery`; `Serializable` enforces rules)
  3. `Session::commit_managed` (managed server/client transactions)
  4. `Engine::execute_guarded_mutation` (`crates/varta-core/src/guarded_mutations.rs`)
  5. `Engine::execute_contract` (`crates/varta-core/src/contracts.rs`)
- **Assertion Result Matrix:**
  - `0` rows / empty aggregate (`HAVING`): passes vacuously.
  - `1+` rows all `Value::Bool(true)`: passes.
  - Any row `Value::Bool(false)` or `Value::Null`: **fails closed** with `ErrorCode::ConstraintViolation` (`"VartaRule '<name>' v<version> violated"` — no masked field values leaked).
  - Non-boolean values, multi-column projections, non-deterministic functions (`NOW()`, `RANDOM()`), or `max_scanned_rows` exhaustion: **fails closed** (`ErrorCode::InvalidQuery` / `ErrorCode::UnsupportedFeature` / `ErrorCode::ResourceLimit`).

---

## 3. Verification Matrix (Section 11)

| Suite / Check | Scope | Status |
| :--- | :--- | :--- |
| `td02_vartarules` (`--all-features`) | 18/18 tests (barriers, contract matrix, guarded mutations, contracts, branches, RBAC/masking, FK/UNIQUE, limits, encrypted WAL/checkpoint/backup/restore, legacy ckpt, randomized concurrency) | **PASS (18/18)** |
| `m14_temporal_branches` | 16/16 temporal & CoW branch tests | **PASS (16/16)** |
| `m14_recovery_remediation` | 6/6 recovery & legacy safety tests | **PASS (6/6)** |
| `m15_critical_ssi_regressions` | 4/4 SSI regressions | **PASS (4/4)** |
| `m15_hermitage_suite` | 2/2 Hermitage isolation tests | **PASS (2/2)** |
| `VartaDB-Studio` (`p3/td02-studio-vartarules` `e24ebad`) | Full Studio workspace + live-server E2E (`st02`–`st11`, `ux10`, `ux12`, `ux13`, `qb_p8`) | **PASS** |
| `cargo fmt --all -- --check` & `clippy` | Workspace formatting & `-D warnings` | **PASS** |
| `cargo test --workspace --all-features --lib --tests --bins` | Full workspace (tested on `af07483`) | **PASS** |
| `cargo test --workspace --no-default-features --lib --tests --bins` | Full workspace without default features (tested on `af07483`) | **PASS** |
| `VARF self-test`, `smoke`, `correctness` | VARF canaries & disk correctness | **PASS** |
| `scripts/validate_governance.py --ci` | Governance manifest check | **PASS** |
| 3,600s Sustained Rule Workload (Sec. 9) | 1-hour encrypted disk soak | **NOT_RUN** (requires dedicated 1h runner) |
| 900s Coverage-Guided Fuzzing (Sec. 8) | 10 fuzz targets on Linux GNU | **NOT_RUN** locally (existing 10 targets cover `sql_parser`, `CheckpointState.rules`, `StorageOp::{CreateRule,DropRule}`) |
| Remote Multi-OS CI / 6-SDK / SQL-Diff / Elle | Ubuntu/macOS/Windows CI & external corpora on integrated `phase-3-dev` | **PENDING** |

---

## 4. Controlled Performance Benchmark (`td02_rules_bench --release`, 3 Repetitions)

Native `aarch64-apple-darwin`, 150 iters/writer (75 iters/writer for 4-writer profile):

| Profile | Rep 1 (ops/s, p50/p99 us) | Rep 2 (ops/s, p50/p99 us) | Rep 3 (ops/s, p50/p99 us) |
| :--- | :--- | :--- | :--- |
| `0_rules_si_100` | 35,276.1 (26 / 64) | 33,211.9 (27 / 74) | 38,153.4 (23 / 50) |
| `0_rules_ssi_100` | 37,989.5 (24 / 43) | 36,041.4 (26 / 41) | 34,878.0 (26 / 59) |
| `1_rule_unindexed_100` | 13,124.4 (73 / 126) | 13,217.8 (73 / 97) | 4,965.1 (92 / 4,240) |
| `1_rule_indexed_100` | 29,309.8 (32 / 51) | 24,633.4 (34 / 147) | 28,528.9 (33 / 55) |
| `3_rules_indexed_100` | 19,972.7 (46 / 73) | 18,111.9 (50 / 104) | 20,585.3 (46 / 69) |
| `1_rule_branch_100` | 21,970.2 (38 / 151) | 26,430.2 (36 / 62) | 24,373.9 (38 / 63) |
| `1_rule_indexed_1000` | 22,570.3 (39 / 84) | 27,634.3 (34 / 60) | 21,349.5 (38 / 122) |
| `1_rule_4writers_100` | 22,735.6 (121 / 331, 66 conflicts) | 23,261.8 (123 / 324, 62 conflicts) | 16,331.1 (152 / 663, 57 conflicts) |

---

## 5. Parallel TD03 Preparation (Section 12)

Updated [docs/adr/0021-td03-vartaundo-selective-compensation.md](adr/0021-td03-vartaundo-selective-compensation.md) with Section 5 (`TD02 VartaRules Integration Contract`) and 4 planned deterministic test fixtures. Zero `TD03` production code has been implemented.
