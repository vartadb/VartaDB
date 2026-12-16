# VartaDB Phase 3 — TD02 VartaRules Final Qualification Report

**Gate:** `PHASE_3_TD02_OWNER_ACCEPTANCE_GATE`
**Recommendation:** **`TD02_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`** *(All mandatory correctness, security, durability, Studio E2E, M14/M15 regressions, multi-OS CI, Official Elle, 10-target 900s Linux GNU fuzzing, SQL differential/SQLLogicTest, 6-SDK E2E, 3-repetition benchmarks, Profile A 3,603.70s encrypted soak with branch rotation, and Profile B intentional branch quota exhaustion **PASS**.)*

---

## 1. Frozen Revisions & Source-Equivalence Provenance

- **VartaDB Production Engine (`phase-3-dev`):** `40bcb8efe5d7c8c92d1710b0b063d53efe3335ec` (`git diff 40bcb8e -- crates/*/src/` is empty — **zero** production source changes between `40bcb8e` and final soak/docs closure; all remote CI, Official Elle, 10-target 900s fuzzing, SQL-diff, and 6-SDK E2E evidence on `40bcb8e` remains directly applicable).
- **VartaDB-Studio (`p3/td02-studio-vartarules`):** `e24ebad07976106626354e5d4fe7a57656e042b6`
- **VartaDB-Connector (`p3/m15-connector-ssi`):** `b9d27d02871976a3f15dfe9687d92d06082b2447`
- **Immutable Release:** `v0.2.0-alpha.1` | **Workspace Version:** `0.2.0-dev`
- **Governance Preserved:** `Independent Human Reviewer = PENDING`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `KL-02 = TARGET_MET`, zero `TD03` production code implemented.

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
| `td02_vartarules` (`--all-features`) | `phase-3-dev` (`19/19`) | 18 core tests + Profile B (`td02_profile_b_intentional_branch_quota_exhaustion`) | **PASS (19/19)** |
| `M14` & `M15` Regressions | `40bcb8e` (`--all-features`) | `m14_temporal_branches` (16/16), `m14_recovery_remediation` (6/6), `m15_critical_ssi_regressions` (4/4), `m15_hermitage_suite` (2/2) | **PASS (28/28)** |
| `VARF` & Governance | `40bcb8e` / `phase-3-dev` | `VARF self-test`, `VARF smoke`, `VARF correctness`, `validate_governance.py --ci` | **PASS** |
| **Profile A:** 3,600s Encrypted Rule Soak (`td02_rule_soak`) | `phase-3-dev` (`aarch64-apple-darwin`) | 3,603.70s with 180s branch rotation & GC | **PASS (exit 0)** |
| **Profile B:** Intentional Quota Exhaustion | `td02_vartarules` | `max_branch_bytes = 16 KiB` fail-closed quota + safe drop + GC + encrypted reopen | **PASS (exit 0)** |

---

## 3. Sustained Rule Workload & Quota Root-Cause Closure

### 3.1 Historical Run (`PARTIAL / EXIT 101`, Preserved)
The initial 3,600.95s soak run on `54f607f` (`committed=763,073`, `rule_rejections=130,735`, `serialization_aborts=1,547,052`, `retries=1,152,512`, `peak_rss_kib=38,048`, `total_bal=20,420`, `audit_before=true`, `audit_after=true`, `reopen_ms=1,592`, **0 invariant violations**) exited `101` with `unexpected_errors=19,078` starting at `~3,100s`. Root-cause verification confirmed all `19,078` errors were `ErrorCode::ResourceLimit` (`"branch 'branch_soak' quota (33554432 bytes) exceeded"` in `varta-txn/src/coordinator.rs:2063`) after ~104,206 unrotated branch updates exceeded `max_branch_bytes = 32 MiB`.

### 3.2 Remediated Profile A (`3,603.70s`, **PASS / EXIT 0**)
Executed on `aarch64-apple-darwin` (`--release`, encrypted disk WAL + `AuditDurabilityMode::DurableSegments` + `CdcDurabilityMode::DurableSegments`, 4 concurrent workers, 2 active rules, periodic `scratch_pos` rule lifecycle, query contract, guarded mutation, 180s branch rotation, and 10s `eng.gc_versions()`):
- **Duration:** `3,603.70s` | **Logical Ops:** `1,323,380` | **Tx Attempts:** `2,486,079`
- **Committed Transactions:** `790,248` (`committed_main = 641,861`, `committed_branch = 148,387`, `219.3 ops/s`)
- **Per-Worker Commits:** `[197,349, 197,556, 197,555, 197,788]` (zero starvation)
- **Expected Rule Rejections (`ConstraintViolation`):** `132,335`
- **Expected Serialization Aborts (`40001` / `Conflict`):** `1,563,556` (retries: `1,162,699`)
- **Branch Quota Rejections:** `0` | **Other Resource Limits:** `0` | **Unexpected Errors:** **`0`**
- **Branch Lifecycle & GC:** `branches_created = 21`, `branches_dropped = 20`, `gc_reclaimed = 641,804`
- **Latency & Memory:** `p50 = 4,608 us`, `p95 = 20,153 us`, `p99 = 27,177 us`, `peak_rss_kib = 28,304` (~27.6 MiB)
- **Integrity & Recovery:** `total_bal = 20,480 >= 10,000` (0 negative rows, **0 committed business invariant violations**), `active_rules = 2`, `audit_before = true`, `audit_after = true`, `cdc_before = 790,269`, `cdc_after = 790,269`, encrypted reopen = `345 ms`.
- **60-Outcome Reconciliation:** `committed_total (790,248) + rule_rejections (132,335) + serialization_aborts (1,563,556) = 2,486,139`, which equals `tx_attempts (2,486,079)` from the 4 worker loops **plus** the exact `60` maintenance-loop guarded mutations (`3,600s / 60s = 60` cycles in `td02_rule_soak.rs`) that incremented `committed_main`/`serialization_aborts` outside worker `tx_attempts`.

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

- **TD02-RR-01 (Closed via Profile A/B):** Branch quota exhaustion (`max_branch_bytes`) verified fail-closed in Profile B; Profile A sustained 3,603.70s run with 180s branch rotation completed with `0` unexpected errors and `641,804` reclaimed MVCC versions.
- **TD02-RR-02 (Studio Visual Rule Builder):** `VartaDB-Studio` (`e24ebad`) handles `CreateRule` / `DropRule` / `ListRules` explicitly in Code-Only / Read-Only mode; visual rule builder UI is deferred.
- **TD02-RR-03 (Unindexed Rule Scan Advice):** Unindexed cross-record assertions incur full-collection scan cost (`10,435.8` vs `27,490.7 ops/s` indexed); retained as future optimization advice.
- **TD03 (`ADR-0021`):** Refined with Section 5 (`TD02 VartaRules Integration Contract`) and 4 planned deterministic test fixtures; zero `TD03` production code implemented.
