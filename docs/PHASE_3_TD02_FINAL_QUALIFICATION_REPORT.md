# VartaDB Phase 3 — TD02 VartaRules Final Qualification Report

**Gate:** `PHASE_3_TD02_OWNER_ACCEPTANCE_GATE`
**Recommendation:** **`CONDITIONAL_GO_FOR_TD02_QUALIFICATION`** *(All remote CI, 10-target 900s Linux GNU fuzzing, SQL differential/SQLLogicTest, 6-SDK E2E, Official Elle, Studio E2E, M14/M15 regressions, `td02_vartarules` 18/18, VARF, and 3-repetition benchmarks **PASS**; the 3,600.95s sustained rule soak completed with **0 business invariant violations**, **763,073 commits**, **peak RSS 38,048 KiB**, and **1,592 ms encrypted reopen PASS**, but exited `101` because the uncycled `branch_soak` hit its `32 MiB` `max_branch_bytes` quota at ~3,100s (`19,078` `ResourceLimit` errors counted as `unexpected_errors` by the soak harness).)*

---

## 1. Frozen Revisions & Provenance

- **VartaDB (`phase-3-dev`):** `40bcb8efe5d7c8c92d1710b0b063d53efe3335ec` (merged `p3/td02-vartarules` `a944556` at `d9d873345dc22e60e07557ee69a67873ba90cf8b`)
- **Accepted Baseline:** `phase-3-dev` (`204d560283e9ba7aaffa3156778f6c6c1c0213c3` / `310b1fbd20ad6cf0c7907586966b68ce27848af8`)
- **VartaDB-Studio (`p3/td02-studio-vartarules`):** `e24ebad07976106626354e5d4fe7a57656e042b6`
- **VartaDB-Connector (`p3/m15-connector-ssi`):** `b9d27d02871976a3f15dfe9687d92d06082b2447`
- **Immutable Release:** `v0.2.0-alpha.1` | **Workspace Version:** `0.2.0-dev`
- **Governance:** `Independent Human Reviewer = PENDING`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `KL-02 = TARGET_MET`, zero `TD03` production code implemented.

---

## 2. Remote & Local Qualification Matrix

| Check / Workflow | Revision / Run ID | Scope | Result |
| :--- | :--- | :--- | :--- |
| `VartaDB CI` (`ubuntu-latest`, `macos-latest`, `windows-latest`, `Format/Clippy/Audit`) | Run [`49499421476`](https://github.com/vartadb/VartaDB/actions/runs/49499421476) (`40bcb8e`) | Multi-OS CI, fmt, clippy, governance, cargo-deny, cargo-audit | **PASS (4/4 jobs)** |
| `Qualify Official Elle (M15 Track 5)` | Run [`49499421679`](https://github.com/vartadb/VartaDB/actions/runs/49499421679) (`40bcb8e`) | Official Elle history consistency | **PASS** |
| `Qualify Coverage-Guided Fuzzing` (`900s` per target, Linux GNU) | Run [`49505291175`](https://github.com/vartadb/VartaDB/actions/runs/49505291175) (`40bcb8e`) | All 10 targets (`sql_parser`, `vql_parser`, `expr_eval`, `protocol_decode`, `wal_storage_decode`, `audit_segment_decode`, `cdc_segment_decode`, `cdc_offsets_decode`, `checkpoint_branch_decode`, `branch_storage_op_decode`) | **PASS (10/10)** |
| `Qualify SQL Differential & SQLLogicTest` | Run [`49505298495`](https://github.com/vartadb/VartaDB/actions/runs/49505298495) (`40bcb8e`) | SQLite3 & PostgreSQL differential + SQLLogicTest | **PASS** |
| `Qualify Multi-Language Connectors E2E` | Run [`49505305490`](https://github.com/vartadb/VartaDB/actions/runs/49505305490) (`40bcb8e` + `b9d27d0`) | 6-SDK live-server E2E (Rust, Python, TS/JS, Go, Java, PHP) | **PASS** |
| `VartaDB-Studio` (`p3/td02-studio-vartarules`) | `e24ebad` against `TD02` engine | Full Studio workspace + live E2E (`st02`–`st11`, `ux10`, `ux12`, `ux13`, `qb_p8`) | **PASS** |
| `td02_vartarules` | `40bcb8e` (`--all-features`) | 18/18 tests (barriers, contract matrix, guarded mutations, contracts, branches, RBAC/masking, FK/UNIQUE, limits, encrypted WAL/ckpt/backup/restore, legacy ckpt, randomized concurrency) | **PASS (18/18)** |
| `M14` & `M15` Regressions | `40bcb8e` (`--all-features`) | `m14_temporal_branches` (16/16), `m14_recovery_remediation` (6/6), `m15_critical_ssi_regressions` (4/4), `m15_hermitage_suite` (2/2) | **PASS (28/28)** |
| `VARF` & Governance | `40bcb8e` | `VARF self-test`, `VARF smoke`, `VARF correctness`, `validate_governance.py --ci` | **PASS** |
| Sustained 3,600s Rule Soak (`td02_rule_soak`) | Local `aarch64-apple-darwin` (`40bcb8e` engine + soak example) | 3,600.95s encrypted disk soak (see Section 3) | **PARTIAL / EXIT 101** |

---

## 3. Sustained 3,600-Second Encrypted Rule Soak (`td02_rule_soak`)

Executed on `aarch64-apple-darwin` (`--release`, encrypted disk WAL + `AuditDurabilityMode::DurableSegments` + `CdcDurabilityMode::DurableSegments`, 4 concurrent workers, 2 active rules `acct_non_negative` & `acct_total_floor`, periodic `scratch_pos` rule lifecycle, query contract, guarded mutation, CoW branch `branch_soak`, and `eng.gc_versions()`):

- **Duration:** `3,600.95s`
- **Committed Transactions:** `763,073` (`211.9 ops/s`)
- **Expected Rule Rejections (`ConstraintViolation`):** `130,735`
- **Expected Serialization Aborts (`40001` / `Conflict`):** `1,547,052` (retries: `1,152,512`)
- **Latency:** `p50 = 4,776 us`, `p95 = 20,931 us`, `p99 = 30,538 us`
- **Memory (`peak_rss_kib`):** `38,048 KiB` (~37.2 MiB, flat from `2,101s` to `3,600s`)
- **Invariant & Recovery Verification:** `total_bal = 20,420 >= 10,000` (0 negative rows, **0 committed business invariant violations**), `active_rules = 2`, `audit_before = true`, `audit_after = true`, encrypted reopen = `1,592 ms`.
- **Finding (`unexpected_errors = 19,078`, exit `101`):** For the first `3,004s` (`640,618` commits), `unexpected_errors = 0`. Starting around `~3,100s`, the single uncycled `branch_soak` reached its configured `max_branch_bytes = 32 MiB` quota (`ErrorCode::ResourceLimit`), and the soak harness counted `ResourceLimit` rejections as `unexpected_errors` instead of `quota_rejections` (also pinning `min_retained_seq`, keeping `gc_reclaimed = 0`).

---

## 4. Consolidated Benchmark Summary (`td02_rules_bench --release`, 3 Repetitions)

Native `aarch64-apple-darwin`, 150 iters/writer (75 iters/writer for 4-writer profile):

| Profile | Mean (ops/s) | Rep 1 / 2 / 3 (ops/s) | Mean p50 / p95 / p99 (us) | Notes |
| :--- | ---: | :--- | :--- | :--- |
| `0_rules_si_100` | 35,547.1 | 35,276.1 / 33,211.9 / 38,153.4 | 25.3 / 37.0 / 62.7 | SI baseline (0 rules) |
| `0_rules_ssi_100` | 36,303.0 | 37,989.5 / 36,041.4 / 34,878.0 | 25.3 / 34.7 / 47.7 | SSI baseline (0 rules) |
| `1_rule_unindexed_100` | 10,435.8 | 13,124.4 / 13,217.8 / 4,965.1 | 79.3 / 229.0 / 1,487.7 | Full scan on commit |
| `1_rule_indexed_100` | 27,490.7 | 29,309.8 / 24,633.4 / 28,528.9 | 33.0 / 45.7 / 84.3 | Indexed rule (`2.63x` vs unindexed) |
| `3_rules_indexed_100` | 19,556.6 | 19,972.7 / 18,111.9 / 20,585.3 | 47.3 / 66.3 / 82.0 | Linear multi-rule scaling |
| `1_rule_branch_100` | 24,258.1 | 21,970.2 / 26,430.2 / 24,373.9 | 37.3 / 57.0 / 92.0 | CoW branch overlay |
| `1_rule_indexed_1000` | 23,851.4 | 22,570.3 / 27,634.3 / 21,349.5 | 37.0 / 73.7 / 88.7 | 10x dataset size sensitivity |
| `1_rule_4writers_100` | 20,776.2 | 22,735.6 / 23,261.8 / 16,331.1 | 132.0 / 306.0 / 439.3 | Avg 61.7 conflicts / 300 attempts |

---

## 5. Residual Risk Register & TD03 Preparation

- **TD02-RR-01 (Soak Quota Accounting):** `td02_rule_soak` hit `max_branch_bytes = 32 MiB` on an uncycled branch at ~3,100s and failed its `unexpected_errors == 0` assertion (`19,078` `ResourceLimit` rejections). Engine fail-closed quota enforcement and invariant integrity (`0` violations) held throughout.
- **TD02-RR-02 (Studio Visual Rule Builder):** `VartaDB-Studio` (`e24ebad`) handles `CreateRule` / `DropRule` / `ListRules` explicitly in Code-Only / Read-Only mode; visual rule builder UI is deferred.
- **TD02-RR-03 (Unindexed Rule Scan Cost):** Unindexed cross-record assertions incur full-collection scan cost (`10,435.8` vs `27,490.7 ops/s` indexed) and may hit `max_scanned_rows` on large tables (fail closed).
- **TD03 (`ADR-0021`):** Refined with Section 5 (`TD02 VartaRules Integration Contract`) and 4 planned deterministic test fixtures; zero `TD03` production code implemented.
