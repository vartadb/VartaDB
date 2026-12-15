# VartaDB Phase 3 — M14 Final Qualification & Owner Acceptance Report

**Date:** 2026-12-15
**Gate:** `PHASE_3_M14_OWNER_ACCEPTANCE_GATE`
**Recommendation:** **`M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`**

---

## 1. Consolidated Final Candidate Manifest

- **VartaDB (`phase-3-dev`):** `310b1fbd20ad6cf0c7907586966b68ce27848af8` (engine code `9668af42a002304cd1ff4c2a8642ae7283c545af` + legacy checkpoint fail-closed safety `173c673` + benchmark/soak runner updates `310b1fb`)
- **VartaDB-Connector (`p3/m15-connector-ssi`):** `b9d27d02871976a3f15dfe9687d92d06082b2447`
- **VartaDB-Studio (`p3/m14-studio-branches`):** `c9fdb7759243428f239612f5d424207757709ee1`
- **Accepted M15 Baseline:** `cab81fe6a3cff867db7e86a524c6b8261900fb37`
- **Immutable Release Tag:** `v0.2.0-alpha.1` | **Workspace Version:** `0.2.0-dev`
- **CI-Only `main` Registration:** `eaadf28` (`.github/workflows/qualify-fuzz.yml`, `.github/workflows/qualify-perf-soak.yml` only; zero Phase 3 production code on `main`)
- **Governance:** `KL-02 = TARGET_MET` (`57,971.7 ops/s` M15 YCSB-B Memory baseline preserved), `Independent Human Reviewer = PENDING`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, branch merging excluded from M14 scope.

---

## 2. Mandatory Qualification Results Summary

| Requirement / Suite | Evidence / Run | Result | Key Metrics & Notes |
|---|---|---|---|
| **M14-A..D Temporal & Branch Tests** | `m14_temporal_branches.rs` | **PASS (16/16)** | Branch lifecycle, child/active-txn guards, snapshot & sibling isolation, concurrent branch ops, FK & indexes, RBAC & historical `AS OF` masking, MVCC GC pins, quotas, branch SSI `40001`, encrypted WAL & torn-tail recovery, audit & main CDC isolation, SQL/VartaQL parity, `diff_branch` |
| **M14-R01/R02/R05 & Legacy Safety** | `m14_recovery_remediation.rs` | **PASS (6/6)** | `15k` recovery preserving `max_writes_per_txn=10_000`, 3x reopen & corrupt checkpoint fail-closed, `BeforeManifestReplace` failpoint, CDC watermark vs event count, `m14_historical_visibility_preserved_across_checkpoint_cycles`, `m14_legacy_checkpoint_without_version_history_safety` |
| **10k & 100k Encrypted Recovery** | `m14_branch_bench` (`9668af4`) | **PASS** | `10k`: `ckpt=118 ms` (`2.63 MB`), `reopen=172 ms`; `100k`: `ckpt=990 ms` (`21.67 MB`), **`reopen=1,267 ms`** (62.9x faster via $O(N \log N)$ `has_other_with_tuple`) |
| **Mandatory 1M Encrypted Recovery** | `49474392441` (`310b1fb`, `ubuntu-latest`) | **PASS** | `1,000,000` rows + FK + secondary index + nested branches + post-branch update/insert/delete + audit/CDC: `seed=409.11 s`, `ckpt=5,112 ms` (`165,174,655 B`), **`reopen=7,150 ms`**, `disk=198,534,886 B`, `peak_rss=3,408,184 KiB`, `reclaimed=3` |
| **10-Target Coverage-Guided Fuzzing** | `49466222393` (`173c673`, `x86_64-unknown-linux-gnu`) | **PASS (10/10)** | All 10 targets (`vql_parser`, `sql_parser`, `expr_eval`, `protocol_decode`, `wal_storage_decode`, `audit_segment_decode`, `cdc_segment_decode`, `cdc_offsets_decode`, `checkpoint_branch_decode`, `branch_storage_op_decode`) ran **900s each** with **0 crashes** |
| **Final 60-Min Full-Engine Branch Soak** | `m14_branch_soak` (`310b1fb`, encrypted disk) | **PASS** | `3,601.40 s`, `main_commits=405,902`, `branch_commits=405,902`, `temporal_reads=81,179`, `branches_cycled=1,741`, `0` unexpected errors, `peak_rss=98,816 KiB`, `ckpt=17,437 ms`, `reopen=2,001 ms`, `recovered_branches=4`, `cdc_latest_seq=813,739`, `verify_durable_audit_chain()` **PASS** |
| **Multi-OS CI (`VartaDB CI`)** | `49461966671` (`9668af4`) + `49474390845` (`310b1fb`) | **PASS (Linux/Win/Lint)** | `49461966671`: all 4 jobs (`Format/Clippy`, `macos-latest`, `ubuntu-latest`, `windows-latest`) **PASS**; `49474390845`: `Format/Clippy`, `ubuntu-latest`, `windows-latest` **PASS** (`macos-latest` cancelled by GitHub runner queue; native macOS `--all-features` & `--no-default-features` passed) |
| **M15 / Hermitage / Official Elle** | `49474390847` (`310b1fb`) + local suite | **PASS** | Official Elle, `m15_critical_ssi_regressions` (4/4), `m15_hermitage_suite` (2/2) **PASS** |
| **6-SDK E2E & SQL Differential** | `49462007977`, `49462014052` (`9668af4`) | **PASS** | Rust, Python, TypeScript, Go, Java, PHP live E2E + SQLite3/PostgreSQL differential |
| **VartaDB-Studio Compatibility** | `p3/m14-studio-branches` (`c9fdb77`) | **PASS** | Exhaustive M14 IR handling + full Studio workspace & live E2E |
| **VARF & Governance** | `varf.py self-test`, `validate_governance.py --ci` | **PASS** | Clean |

---

## 3. Technical Debt & Residual Risk Closure

- **`TD-M14-01` (Scalable Checkpoint Recovery):** **CLOSED** (`9668af4` bounded `5,000`-entry `restore_checkpoint_versions` + $O(N \log N)$ `has_other_with_tuple`, verified at `10k`, `100k`, and `1M` encrypted recovery `49474392441`).
- **`TD-M14-02` (Dedicated Branch Decoder Fuzzing):** **CLOSED** (`49466222393` ran `checkpoint_branch_decode` and `branch_storage_op_decode` + all 8 existing targets for 900s each on `x86_64-unknown-linux-gnu` with 0 crashes).
- **Retained Sizing Note:** Streaming `CheckpointState` decoding remains a future sizing/optimization item (non-blocking; `1M` full materialization peaked at `3.25 GiB` RSS and recovered in `7.15 s` on `15 GiB` RAM).
- **Governance Gates:** `Independent Human Reviewer = PENDING`; `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`; branch merging remains outside M14 scope.

---

## 4. Final Gate Recommendation

**`PHASE_3_M14_OWNER_ACCEPTANCE_GATE`: `M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`**
