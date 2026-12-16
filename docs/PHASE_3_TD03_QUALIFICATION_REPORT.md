# VartaDB Phase 3 — TD03 VartaUndo Qualification Report

**Gate:** `PHASE_3_TD03_IMPLEMENTATION_QUALIFICATION_GATE`
**Candidate Engine SHA:** `9dc991b658c977a3b24ddb12aa9a5684b5bb3fd3` (`9dc991b`)
**Source-Equivalence:** Zero production code changes (`git diff 9dc991b -- crates/*/src/` is empty) between `9dc991b` (3,600s soak & fuzzing baseline) and the test/documentation closure commit on `p3/td03-vartaundo`.
**Recommendation:** **`GO_FOR_TD03_LOCAL_AND_SOAK_QUALIFICATION`** *(All TD03 deterministic correctness, SSI/GC regression, security/SoD, cross-tenant, masking, `TD02` VartaRules enforcement, `M15` SSI, `M14` branch, encrypted recovery, `VartaDB-Studio` compatibility, 10-profile × 3-repetition benchmarks, and the 3,600s sustained soak **PASS** locally; remote multi-OS CI & qualification workflows on `9dc991b` / closure PR are tracked below.)*

---

## 1. Revisions & Governance

- **Branch:** `p3/td03-vartaundo` (branched from `phase-3-dev` `fc7197b07b2fea6aba351e328f3bd1e890ad5b49`)
- **Accepted TD02 Engine Baseline:** `40bcb8efe5d7c8c92d1710b0b063d53efe3335ec`
- **VartaDB-Studio:** `e24ebad07976106626354e5d4fe7a57656e042b6` (`cargo check --workspace` **PASS**)
- **VartaDB-Connector:** `b9d27d02871976a3f15dfe9687d92d06082b2447`
- **Immutable Release:** `v0.2.0-alpha.1` | **Workspace Version:** `0.2.0-dev`
- **Governance:** `KL-02 = TARGET_MET`, `Independent Human Reviewer = PENDING`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, zero `M16`/later production code implemented.

---

## 2. Implemented Architecture (`ADR-0021`) & Remediation History

- **`crates/varta-txn/src/mvcc.rs` & `coordinator.rs`:**
  - Added `UndoTargetRecord`, `SeqVersionSlice`, `MvccCollection::collect_versions_at_seq`, `TransactionManager::resolve_branch_parent_doc`, and `TransactionManager::inspect_commit_for_undo` (supports `main` & CoW branches, resolves parent branch/`main` `before_doc` at `meta.base_seq` when `target_seq > meta.base_seq` and the mutation is the first overlay entry on the branch, detects record-level `latest_seq > target_seq` conflicts without blocking on unrelated writes, and fails closed with `SnapshotExpired` when `target_seq <= min_retained_seq`).
  - **SSI Pruning Fix (`9dc991b`):** `TransactionManager::gc_versions()` now passes `min_active_snapshot` (computed solely from `active_snapshots`) to `guard.ssi.prune(min_active_snapshot)` instead of `safe_seq` (which is clamped by `branch_min`, `temporal_pins`, and `temporal_retention_seqs`), preventing long-lived or rotated CoW branches from freezing SSI history pruning and hitting `max_ssi_history_txns` (`4,096`).
- **`crates/varta-core/src/varta_undo.rs` & `lib.rs`:** Implemented `Engine` / `Session::{preview_undo, approve_undo, execute_undo}`:
  - Forward-only compensating writes (`RestoreUpdate`, `RestoreInsert`, `CompensateDelete`) under `IsolationLevel::Serializable`.
  - Enforces `TD02` `Engine::enforce_rules_before_commit`, `M9` schema/`CHECK`/`FK`/`UNIQUE`, `M15` SSI, `S07` separation-of-duties approval (`approver != requester`, `Permission::Admin`), cross-tenant isolation (`actor_tenant == collection_tenant`, `approver_tenant == requester_tenant` for non-global admins), `RowFieldPolicy` masking in `UndoPreview`, `state_digest` + TTL (`60_000 ms`) race protection, `M11` `request_id` idempotency, bounded `MAX_UNDO_PREVIEWS` (`256`) / `MAX_UNDO_OUTCOMES` (`512`), `ChainedAuditLog` linkage (`undo_preview`, `undo_approve`, `undo_execute`), forward `CdcEvent`s, and explicit `external_side_effects_notice`.

---

## 3. Qualification Results

| Check | Scope | Result |
| :--- | :--- | :--- |
| `td03_vartaundo` (`--all-features`) | 13/13 suites (insert/update/delete undo, same-record conflict vs unrelated txn, mixed-record atomicity, idempotency & expired history, `TD02` VartaRules pass/reject, SoD/cross-tenant/masking/stale race, branch-scoped undo & encrypted WAL/checkpoint recovery, durable idempotency crash replay & payload mismatch, approval TTL/rule-change/concurrent execution barriers, retention boundary/comp-of-comp/nested branch, Profile B branch quota + preview bound exhaustion, long-lived branch SSI pruning) | **PASS (13/13)** |
| `td03_ssi_gc_regressions` (`--all-features`) | 8/8 regressions (branch pin vs SSI pruning, temporal pin vs SSI pruning, retention window vs SSI pruning, checkpoint reopen + branch retention, SSI write-skew detection after pruning, `max_ssi_history_txns` fail-closed + recovery, active branch txn `drop_branch` conflict retry, `td03_undo_soak` post-restart idempotency) | **PASS (8/8)** |
| `td02_vartarules` | 19/19 (incl. Profile B quota exhaustion) | **PASS (19/19)** |
| `m14_temporal_branches` | 16/16 temporal & CoW branch tests | **PASS (16/16)** |
| `m14_recovery_remediation` | 6/6 recovery tests | **PASS (6/6)** |
| `m15_critical_ssi_regressions` | 4/4 SSI regressions | **PASS (4/4)** |
| `m15_hermitage_suite` | 2/2 Hermitage isolation tests | **PASS (2/2)** |
| `cargo fmt --all -- --check` & `clippy` | Workspace formatting & `-D warnings` | **PASS** |
| `validate_governance.py --ci` & `VARF` (`unittest` + `self-test`) | Governance check, 3 VARF unit tests, VF-030/VF-032 canaries | **PASS** |
| `VartaDB-Studio` (`e24ebad`) | `cargo check --workspace` & `cargo test --workspace` (unit + `qb_p8`, `st02`–`st11`, `ux10`/`ux12`/`ux13` live E2E) | **PASS** |
| `vf028_cli_integration` (`varta-cli`) | 4/4 tests × 3 consecutive repetitions (incl. `/v1/health` readiness polling & `vf028_cli_interactive_shell_exits_zero_after_query_error`) | **PASS (12/12 runs)** |
| `td03_undo_soak` (3,600s, `9dc991b`) | Full-engine encrypted WAL + audit + CDC + branch rotation + GC + reopen (`task-13062`) | **PASS** |
| Remote Workflows (`9dc991b`) | `qualify-elle.yml` (`49727618255`), `qualify-sql-diff.yml` (`49727624962`), `qualify-connectors.yml` (`49727632306`), `qualify-fuzz.yml` (`49727640852`) | **DISPATCHED** |

---

## 3A. Source-Equivalence Table (`9dc991b` vs Final Candidate)

| Component / Artifact | Diff vs `9dc991b658c977a3b24ddb12aa9a5684b5bb3fd3` | Notes |
| :--- | :--- | :--- |
| Engine crates (`varta-types`, `varta-catalog`, `varta-storage`, `varta-txn`, `varta-query`, `varta-security`, `varta-core/src`, `varta-vql`, `varta-sql`, `varta-ir`) | **0 lines changed** | Verified via `git diff 9dc991b -- ...` |
| `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` | **0 lines changed** | Same dependency graph & toolchain (`1.100.1`) |
| Build & feature flags | **Identical** | `--all-features` for tests/clippy; `--release` for soak/bench |
| Soak & bench harnesses (`crates/varta-core/examples/td03_undo_soak.rs`, `td03_undo_bench.rs`) | **0 lines changed** | Exact binary source as `task-13062` |
| Fuzz targets (`fuzz/`) | **0 lines changed** | Exact source as `49727640852` |
| `crates/varta-cli/tests/vf028_cli_integration.rs` | **Test harness fix + regression test** | `spawn_test_server()` now polls `GET /v1/health` (`200 OK`) instead of bare `TcpStream::connect` + 100ms sleep (which caused `Some(3)` `StorageError` on `connect_and_login` under `ubuntu-latest` CI load in run `49741319504`), plus `vf028_cli_interactive_shell_exits_zero_after_query_error` |
| `crates/varta-core/tests/td03_ssi_gc_regressions.rs` | **Added (8 tests, formatted)** | Cherry-picked from `ff119c4` (`p3/td03-ssi-gc-regressions`) |

---

## 4. Sustained 3,600s Soak Evidence (`td03_undo_soak --release`)

### 4.1 Historical Failed Run Preserved (`task-13031` on `0ae25a8`)
- **Raw Log:** [td03_soak_0ae25a8.log](benchmarks/td03_soak_0ae25a8.log)
- **Failure Signature:** Healthy through `elapsed_s=1203` (`normal_commits=212915`, `unexpected_errors=1`, `gc_reclaimed=166131`), then at `elapsed_s=1504` (`unexpected_errors=746150`, `gc_reclaimed=223045`) and `elapsed_s=1800` (`normal_commits=267628`, `rule_rejections=400767`, `serialization_aborts=2464169`, `unexpected_errors=3543645`, `gc_reclaimed=223045` frozen).
- **Root Cause:** `td03_undo_soak` ignored a `Conflict` on `drop_branch(&old)` during branch rotation (~1,260s), leaking the old branch and pinning `branch_min`; `gc_versions()` passed `safe_seq` (clamped by `branch_min`) into `ssi.prune(safe_seq)`, freezing SSI pruning until `ssi.txns` hit `max_ssi_history_txns` (`4,096`) and rejected all `Serializable` begins with `ErrorCode::ResourceLimit`.

### 4.2 Passing 3,600s Run (`task-13062` on `9dc991b`)
- **Raw Log:** [td03_soak_9dc991b.log](benchmarks/td03_soak_9dc991b.log)
- **Summary Line:**
  `duration_s=3602.79`, `logical_ops=972467`, `tx_attempts=1778902`, `normal_commits=568333`, `undo_commits=24987`, `undo_conflicts=17001`, `rule_rejections=77357`, `serialization_aborts=1091224`, `retries=764447`, `unexpected_errors=0`, `error_codes={}`, `throughput_ops_s=164.7`, `p50_us=12534`, `p95_us=38588`, `p99_us=73004`, `peak_rss_kib=38704`, `gc_reclaimed=495930`, `total_bal=20618`, `audit_before=true`, `audit_after=true`, `cdc_before=593342`, `cdc_after=593342`, `reopen_ms=498`, `post_recovery_idem=true`, `worker_commits=[148182, 147961, 149116, 148061]`.
- **Counter Reconciliation & Watermark Distinction:**
  - `normal_commits (568,333) + undo_commits (24,987) = 593,320`.
  - `sum(worker_commits) = 148,182 + 147,961 + 149,116 + 148,061 = 593,320` (exact match).
  - `cdc_before = 593,342` and `cdc_after = 593,342` represent the **CDC `CommitSeq` watermark** (`latest_seq`, which includes the initial `CREATE TABLE`, 20 initial `INSERT`s, and the post-checkpoint tail transaction + tail undo = `593,320 + 22 = 593,342` committed sequences), **not** raw CDC event counts.
- **Verified Invariants:**
  - `unexpected_errors = 0` (`error_codes = {}`).
  - Zero duplicate compensation effects (`post_recovery_idem = true` and `cdc_after == cdc_before == 593342` after replaying `"soak-tail-idem"` post-reopen).
  - Zero committed invariant violations (`total_bal = 20618 >= 10000`, `rule_rejections = 77357` rejected before commit).
  - `audit_before = true`, `audit_after = true`, `reopen_ms = 498`, `gc_reclaimed = 495930` (monotonically increasing across all 12 300s checkpoints).

---

## 5. Controlled Compensation Benchmark (`td03_undo_bench --release` on `9dc991b`, 3 Repetitions)

Raw log: [td03_bench_9dc991b.log](benchmarks/td03_bench_9dc991b.log) (native `aarch64-apple-darwin`, 10 profiles × 3 repetitions):

| Profile | Durable | Rule | Recs | Writers | Rep 1 / 2 / 3 (ops/s) | e2e p50 Rep 1 / 2 / 3 (us) | e2e p99 Rep 1 / 2 / 3 (us) |
| :--- | :---: | :---: | ---: | ---: | :--- | :--- | :--- |
| `mem_0rule_1rec_1w` | false | false | 1 | 1 | `5500.8 / 14279.3 / 14912.6` | `66 / 38 / 34` | `235 / 60 / 114` |
| `disk_0rule_1rec_1w` | true | false | 1 | 1 | `46.5 / 50.0 / 17.6` | `16872 / 16040 / 45233` | `27879 / 20975 / 70276` |
| `mem_rule_1rec_1w` | false | true | 1 | 1 | `6341.2 / 13291.7 / 3048.1` | `73 / 39 / 115` | `245 / 70 / 2704` |
| `disk_rule_1rec_1w` | true | true | 1 | 1 | `32.6 / 52.1 / 53.5` | `23175 / 15001 / 14905` | `50753 / 17967 / 18524` |
| `mem_rule_10rec_1w` | false | true | 10 | 1 | `1440.0 / 3680.3 / 3947.1` | `306 / 139 / 130` | `482 / 181 / 178` |
| `mem_rule_100rec_1w` | false | true | 100 | 1 | `210.8 / 402.7 / 443.5` | `2346 / 1242 / 1129` | `2716 / 1277 / 1303` |
| `mem_rule_1000rec_1w` | false | true | 1000 | 1 | `20.9 / 31.8 / 40.2` | `23516 / 15195 / 12137` | `24521 / 16061 / 13749` |
| `mem_rule_1rec_4w` | false | true | 1 | 4 | `3524.8 / 4477.0 / 4552.3` | `189 / 114 / 86` | `329 / 183 / 167` |
| `mem_rule_1rec_8w` | false | true | 1 | 8 | `1463.9 / 1667.6 / 3162.6` | `300 / 232 / 164` | `470 / 753 / 346` |
| `mem_rule_1rec_16w` | false | true | 1 | 16 | `938.0 / 1600.4 / 1292.1` | `425 / 398 / 325` | `834 / 683 / 388` |
