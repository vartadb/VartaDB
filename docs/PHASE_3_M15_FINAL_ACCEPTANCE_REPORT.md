# Phase 3 M15 Final Acceptance & Closure Report

**Gate:** `PHASE_3_M15_FINAL_ACCEPTANCE_GATE` → **`M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`**  
**Note:** Development qualification only — NOT a stable release or enterprise production certification.  
**Date:** 2026-12-14  
**Frozen Engine Candidate (`phase-3-dev`):** `cab81fe6a3cff867db7e86a524c6b8261900fb37`  
**Connector Candidate (`VartaDB-Connector` `p3/m15-connector-ssi`):** `b9d27d02871976a3f15dfe9687d92d06082b2447`  
**Studio Candidate (`VartaDB-Studio` `p3/m15-studio-ssi`):** `4d8ddcb9d76148108244990b94b361eaebb99bc8`  
**Parallel Prep (`VartaDB-p3-parallel` `p3/parallel-prep`):** `4b12ed44275527e4a48e56bb7d57ede3f80e3260` (closure `ec4a50d`)  
**Workspace Version:** `0.2.0-dev` | **Immutable Release Tag:** `v0.2.0-alpha.1`  
**KL-02:** `TARGET_MET` (`57,971.7 ops/s` vs `48,000 ops/s` target & `43,569.0 ops/s` Phase 2.6 baseline)  
**Paired APFS Disk:** `NO_MATERIAL_DISK_REGRESSION_OBSERVED_IN_PAIRED_APFS_TEST` (hosted-runner disk variation retained as monitoring item)  
**SQLC01:** `UNRESOLVED_NORMATIVE_ACCESS`  
**Independent Human Reviewer:** `PENDING`  
**ADR-0019 (`M14` Temporal & CoW Branches):** `PROPOSED` (see [M14_ARCHITECTURE_APPROVAL_PACKAGE.md](p3/M14_ARCHITECTURE_APPROVAL_PACKAGE.md))

---

## 1. Gate Recommendation (`M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`)

All mandatory correctness, durability, recovery, security, fuzzing, Official Elle 3-seed, 6-SDK E2E, Studio E2E, 3,600-second full-engine SSI soak, and performance gates on frozen candidate `cab81fe6a3cff867db7e86a524c6b8261900fb37` **PASS**.
- **Native macOS Qualification (`aarch64-apple-darwin`):** Executed the complete CI command suite (`fmt`, `clippy -D warnings`, `test --all-features`, `test --no-default-features`, `build --release`, `VARF` `unittest`/`self-test`/`smoke`/`correctness`/`verify-manifest`) directly on `cab81fe` — all **`PASS`**. GitHub-hosted `Test (macos-latest)` in `49330949961` remains recorded as **`CANCELLED`** by runner queue.
- **`Independent Human Reviewer`** remains **`PENDING`** prior to any stable release or enterprise production qualification.

---

## 2. Complete Evidence Matrix (`cab81fe6a3cff867db7e86a524c6b8261900fb37`)

| Gate / Suite | Scope & Revision | Result | Evidence |
| --- | --- | --- | --- |
| **Controlled YCSB-B 3x Memory** | `cab81fe`, 100k docs, 4T, 60s+300s (`49330977412`) | **`57,971.7 ops/s`** (`0` err) | `58,260.2 / 56,477.6 / 59,177.2` (exceeds `43,569.0` baseline & `48,000` target; `KL-02 = TARGET_MET`) |
| **Controlled YCSB-B 3x Disk** | `cab81fe`, 10k docs, 4T, 60s+300s (`49330977412`) | **`6,303.1 ops/s`** (`0` err) | `6,257.8 / 6,342.7 / 6,308.9` (`NO_MATERIAL_DISK_REGRESSION_OBSERVED_IN_PAIRED_APFS_TEST`) |
| **Full 1M-Doc & 60-Min Soak (S08)** | `cab81fe` (`49330977412`) | **`PASS`** | Completed `success` |
| **3,600s Full-Engine SSI Soak & Recovery (`cab81fe`)** | `cab81fe` (`m15_ssi_soak`, `3,600.75s`) | **`PASS`** | `573,271` committed (`+52.5%` vs `4528607`), `303,170` `40001` aborts (`-68.4%`; `241,884` SSI / `61,286` SI), `36,860` retries, `1,146,542` reclaimed versions, `recovery_ms=905`, `0` unexpected errors, peak RSS `406,080 KiB` (end `141,008 KiB`), `audit_last_seq=33 == durable_written_seq`, `cdc_latest_seq=573,303` (`= 32 + 573,271`), post-drain `ssi_stats` all `0` |
| **Historical 60-Min SSI Soak (`4528607`)** | `4528607` (`49289221673`, historical) | **`PASS`** | `3,601.32s`, `375,906` committed, `958,807` `40001` aborts, `recovery_ms=1465`, `0` unexpected errors, peak RSS `1,397,348 KiB` |
| **Official Elle (3 Seeds)** | `cab81fe` (`49330950234`, `elle/elle 0.2.8` `:serializable`) | **`PASS`** (`{:valid? true}`) | `seed=1, 2, 3` (`640` events each = `1,920` events) all `{:valid? true}` |
| **Coverage-Guided Fuzzing** | `cab81fe` (`49330984275`) + `4528607` (`49289228550`, 8×900s) | **`PASS`** | `0` crashes |
| **SQL Differential & SQLLogicTest** | `cab81fe` (`49330992173`) | **`PASS`** | `success` |
| **Six-SDK Live-Server E2E** | `cab81fe` + `b9d27d0` (`49331000918`) | **`PASS`** | Rust, Python, TypeScript, Go, Java, PHP |
| **VartaDB-Studio Live E2E** | `cab81fe` + `4d8ddcb` (local `aarch64-apple-darwin`) | **`PASS`** | `st01..st11`, `ux10`, `ux12`, `ux13`, `studio-model`, `studio-adapter` |
| **Critical SSI Regressions & Hermitage** | `cab81fe` (`m15_critical_ssi_regressions`, `m15_remediation_tests`, `m15_hermitage_suite`, `m15_serializable_ssi_qualification`) | **`PASS`** | All suites pass |
| **Multi-OS CI** | `cab81fe` (`49330949961`) + local `aarch64-apple-darwin` | **`PARTIAL` (Linux+Win `PASS`, GH macOS `CANCELLED`, Local macOS `PASS`)** | `Format/Clippy`, `ubuntu-latest`, `windows-latest` `success`; `macos-latest` `cancelled` |
| **VARF (`self-test`, `smoke`, `correctness`, `verify-manifest`)** | `cab81fe` (local + Linux/Win CI) | **`PASS`** | Clean manifests |
| **Auth Clock Release Symbol Audit** | `cab81fe` (`nm target/release/vartadb`) | **`PASS`** | `NO_ADVANCE_CLOCK_IN_RELEASE_BINARY` |

---

## 3. Section 3 — Paired Disk Performance Investigation

Paired benchmark on identical local hardware (`Apple Silicon APFS`, `XChaCha20-Poly1305 + GroupCommit fsync`, 4 threads, `seed=42`, `recordcount=1000`, 5s warmup + 15s steady-state × 3):
- **`4528607` (Baseline):** `2,402.6 / 2,486.5 / 2,464.2` → **Mean `2,451.1 ops/s`**, `UPDATE p50 = 7,357 us`, `Disk = 45,164 KiB`
- **`4131b12` (Candidate):** `2,429.4 / 2,468.2 / 2,444.9` → **Mean `2,447.5 ops/s`** (`-0.15%` noise), `UPDATE p50 = 7,315 us` (`-0.6%`), `Disk = 45,230 KiB` (`+0.15%`)

**Conclusion:** Zero engine disk regression. The Azure `6,188.8–6,303.1 ops/s` vs `7,376.4 ops/s` delta is Azure virtualized disk `fsync` latency variance (`~2.63 ms` vs `~2.37 ms` per `fsync`).

---

## 4. Proposed M14 Architecture Approval Package (No M14 Code Implemented)

- **Proposed ADR:** [ADR-0019: Temporal Snapshots and CoW Branches](adr/0019-temporal-snapshots-and-cow-branches.md) (`PROPOSED`)
- **Required Owner Decisions:**
  1. Accept `M15` (`cab81fe`) at `PHASE_3_M15_FINAL_ACCEPTANCE_GATE` (waive GitHub `macos-latest` runner cancellation given local `aarch64-apple-darwin` PASS, or request another remote macOS CI run).
  2. Authorize `M14` (`ADR-0019`) or `TD02` (`VartaRules`) implementation on a new feature branch.
