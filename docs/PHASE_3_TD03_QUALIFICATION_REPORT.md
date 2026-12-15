# VartaDB Phase 3 — TD03 VartaUndo Qualification Report

**Gate:** `PHASE_3_TD03_IMPLEMENTATION_QUALIFICATION_GATE`
**Recommendation:** **`CONDITIONAL_GO_FOR_TD03_QUALIFICATION`** *(All TD03 deterministic correctness, security/SoD, masking, `TD02` VartaRules enforcement, `M15` SSI, `M14` branch, encrypted recovery, `M14`/`M15`/`TD02` regressions (`47/47`), `VARF correctness`, `VartaDB-Studio` compatibility, and 3-repetition benchmarks **PASS** locally; remote multi-OS CI on `p3/td03-vartaundo` and sustained/fuzz qualification on the new TD03 path are pending.)*

---

## 1. Revisions & Governance

- **Branch:** `p3/td03-vartaundo` (branched from `phase-3-dev` `fc7197b07b2fea6aba351e328f3bd1e890ad5b49`)
- **Accepted TD02 Engine Baseline:** `40bcb8efe5d7c8c92d1710b0b063d53efe3335ec`
- **VartaDB-Studio:** `e24ebad07976106626354e5d4fe7a57656e042b6` (compiles cleanly with zero changes required)
- **VartaDB-Connector:** `b9d27d02871976a3f15dfe9687d92d06082b2447`
- **Immutable Release:** `v0.2.0-alpha.1` | **Workspace Version:** `0.2.0-dev`
- **Governance:** `KL-02 = TARGET_MET`, `Independent Human Reviewer = PENDING`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, zero `M16`/later production code implemented.

---

## 2. Implemented Architecture (`ADR-0021`)

- **`crates/varta-txn/src/mvcc.rs` & `coordinator.rs`:** Added `UndoTargetRecord`, `MvccCollection::collect_versions_at_seq`, and `TransactionManager::inspect_commit_for_undo` (supports `main` & CoW branches, detects record-level `latest_seq > target_seq` conflicts without blocking on unrelated writes, and fails closed with `SnapshotExpired` when `target_seq <= min_retained_seq`).
- **`crates/varta-core/src/varta_undo.rs` & `lib.rs`:** Implemented `Engine` / `Session::{preview_undo, approve_undo, execute_undo}`:
  - Forward-only compensating writes (`RestoreUpdate`, `RestoreInsert`, `CompensateDelete`) under `IsolationLevel::Serializable`.
  - Enforces `TD02` `Engine::enforce_rules_before_commit`, `M9` schema/`CHECK`/`FK`/`UNIQUE`, `M15` SSI, `S07` separation-of-duties approval (`approver != requester`, `Permission::Admin`), `RowFieldPolicy` masking in `UndoPreview`, `state_digest` + TTL (`60_000 ms`) race protection, `M11` `request_id` idempotency, `ChainedAuditLog` linkage (`undo_preview`, `undo_approve`, `undo_execute`), forward `CdcEvent`s, and explicit `external_side_effects_notice`.

---

## 3. Qualification Results

| Check | Scope | Result |
| :--- | :--- | :--- |
| `td03_vartaundo` (`--all-features`) | 7/7 suites (insert/update/delete undo, same-record conflict vs unrelated txn, mixed-record atomicity, idempotency & expired history, `TD02` VartaRules pass/reject, SoD/tenant/masking/stale race, branch & encrypted WAL/checkpoint recovery) | **PASS (7/7)** |
| `td02_vartarules` | 19/19 (incl. Profile B quota exhaustion) | **PASS (19/19)** |
| `m14_temporal_branches` | 16/16 temporal & CoW branch tests | **PASS (16/16)** |
| `m14_recovery_remediation` | 6/6 recovery tests | **PASS (6/6)** |
| `m15_critical_ssi_regressions` | 4/4 SSI regressions | **PASS (4/4)** |
| `m15_hermitage_suite` | 2/2 Hermitage isolation tests | **PASS (2/2)** |
| `cargo fmt --all -- --check` & `clippy` | Workspace formatting & `-D warnings` | **PASS** |
| `VARF correctness` & `validate_governance.py --ci` | Disk correctness & governance check | **PASS** |
| `VartaDB-Studio` (`e24ebad`) | `cargo check --workspace` against `p3/td03-vartaundo` | **PASS** |
| Remote Multi-OS CI / Sustained TD03 Soak | `p3/td03-vartaundo` remote CI & soak | **PENDING / NOT_RUN** |

---

## 4. Controlled Compensation Benchmark (`td03_undo_bench --release`, 3 Repetitions)

Native `aarch64-apple-darwin`, 100 full `preview -> approve -> execute` cycles per repetition:

| Profile | Mean (ops/s) | Rep 1 / 2 / 3 (ops/s) | p50 / p95 / p99 (us) |
| :--- | ---: | :--- | :--- |
| `undo_0_rules` | 15,965.4 | 15,843.8 / 16,027.0 / 16,025.5 | 34 / 47 / 58 |
| `undo_with_td02_rule` | 14,927.3 | 14,650.9 / 15,256.1 / 14,874.8 | 37 / 49 / 58 |
