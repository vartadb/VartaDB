# VartaDB Wave 1 Implementation Plan (Tracks A–M)

**Document ID:** `WAVE1-PLAN-001`  
**Status:** `DESIGN_AND_GOVERNANCE_ONLY` (`NO` Rust code compiled or modified on `p3/parallel-prep`)  
**Branch:** `p3/parallel-prep` | **Target Directory:** `docs/p3/wave1/`  
**Date:** 2026-12-17  
**Governance:** `AGENTS.md`, `VartaDB_Testing_Validation_Protocol.md`, `docs/plan/VartaDB_PRD_V6.md` (untouched)

> [!IMPORTANT]
> **Preserved Baseline Governance:**
> - **Consensus Backend:** `vartadb/raft-rs@b0ab5ee` is the **sole consensus backend**; OpenRaft is `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`.
> - **Versions:** Release tag `v0.2.0-alpha.1` (immutable); workspace `Cargo.toml` version `0.2.0-dev`.
> - **Gates & Statuses:** `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`.
> - **Safety:** `#![forbid(unsafe_code)]` across all first-party crates; no `cargo build` or `cargo test` in `/Users/daniel/DEV/VartaDB-p3-parallel` (disk ~6.8 GiB free).

---

## 1. Executive Summary & Resource-Aware Scheduling

Wave 1 unifies VartaDB's parallel Phase 3 program across **13 Tracks (A–M)**, reconciling existing work in isolated worktrees (`M16-A`, `M16-B`, `EP03-B`, `EP03-C`, `M16` qualification prep) with parallel expansion specs (`docs/p3/parallel_expansion/`) and the newly formalized **Enterprise Services (`Track K`)** and **Open-Core Product Edition Architecture (`Track M`)**.

### Host Resource Constraints (`aarch64-apple-darwin`)
- **CPU:** `8` physical/logical cores (`hw.ncpu = 8`)
- **RAM:** `8 GiB` (`8,589,934,592` bytes)
- **Free Disk:** `~6.8 GiB` free (single APFS volume)
- **Build Slot Rule:** Maximum **1 active Cargo target directory** on this host (`M16-A` owns `/Users/daniel/DEV/target-m16a-raftrs`). Zero Rust builds permitted in `VartaDB-p3-parallel`.
- **Scale Boundary:** `>= 10 GB` physical datasets (`S-10G`, `S-100G`, `S-1T`) are **`NO_GO` / `BLOCKED`** on this host and must execute on provisioned external NVMe/cloud runners (`Track L` / `Track J`).

---

## 2. Track Portfolio (Tracks A–M)

| Track | Scope | Primary Branch(es) | Current State | Acceptance Criteria | Recommendation |
|---|---|---|---|---|---|
| **A** | `M16-A` Raft-rs Consensus Foundation & Evidence Hardening | `p3/m16-a-raft-rs-foundation`, `p3/m16-a-evidence-hardening` | `IN_PROGRESS_ISOLATED` (isolated worktrees + `target-m16a-raftrs`) | `M16-A` deterministic sim + 5-node `2/2/1` cluster + `elle` `:strict-serializable` + `fmt/clippy/test/validate_governance` PASS; owner gate | `CONDITIONAL_GO` (isolated; **DO NOT TOUCH**) |
| **B** | `M16-B` Multi-Raft Architecture & Fault-Injection Review | `p3/arch-m16b-enterprise-prep`, `p3/parallel-prep` | `PREPARATION_COMPLETE` (`M16_B_MULTI_RAFT_ARCHITECTURE_PACKAGE.md`) | `ADR-0025` owner approval, `M16-A` closure, `MRFT-01..07` deterministic & 5-node cluster pass | `GO` (docs); `CONDITIONAL_GO` (impl after `M16-A`) |
| **C** | `EP03-B` PR #5 Reconciliation & `EP03-C` DB Integration Architecture | `p3/ep03-b-compiler-runtime`, `p3/ep03-c-db-architecture-prep`, `p3/parallel-prep` | `EP03-B` `QUALIFICATION_PASS_AWAITING_OWNER_ACCEPTANCE`; `EP03-C` `ARCHITECTURE_PREPARATION_COMPLETE` | Owner merge of PR #5 (`EP03-B`); owner approval of `EP03-C` unresolved decisions (`Date/Timestamp`, `VST-X09`, `TD03` gate) + `VST-Q01..Q07`, `VST-S01..S08` | `GO` (merge PR #5 + approve `EP03-C` gate) |
| **D** | Advanced SQL (`SQLC08`, `EP01` Views, `EP02` Windows/CTEs/`RETURNING`/Subqueries) | `p3/parallel-sql-expansion` (planned) | `PLANNED` (`P01_SQLC08_FEATURE_MATRIX.md`, `VartaDB_Advanced_SQL_Gap_Analysis.md`) | Owner Phase 3 GO, `SQLC01` resolution/waiver, `varta-sql`/`varta-ir` conformance & negative tests | `CONDITIONAL_GO` |
| **E** | Cost-Based Query Optimizer, Stats, Join Ordering, Plan Cache, `EXPLAIN ANALYZE` | `p3/parallel-query-optimizer` (planned) | `PLANNED` (`VartaDB_Query_Optimizer_Development_Plan.md`) | Owner Phase 3 GO, `CollectionStats`/`PlanCost` parity, differential plan equivalence, no >10% regression | `CONDITIONAL_GO` |
| **F** | PostgreSQL Wire Compatibility (`M17` / `varta-pgwire`) | `p3/parallel-pg-compat` (planned) | `PLANNED` (`P02_PGWIRE_ARCHITECTURE.md`, `VartaDB_PostgreSQL_Compatibility_Spec.md`) | `ADR-0020` approval, `S05` auth + `M15` `40001` + `SQLC05` catalog, `psycopg`/`pg`/`psql` smoke pass | `CONDITIONAL_GO` |
| **G** | MySQL Wire Compatibility (`varta-mysqlwire`, PHP/WordPress/WooCommerce) | `p3/parallel-mysql-compat` (planned) | `PLANNED` (`VartaDB_MySQL_Compatibility_Spec.md`) | Owner PRD expansion approval (`PRD-EXP-01`), `M17` pattern stabilization, `mysqli`/`PDO` smoke pass | `CONDITIONAL_GO` |
| **H** | `VartaCache` (`RESP2`/`RESP3` ephemeral bounded cache) | `p3/parallel-vartacache` (planned) | `PLANNED` (`VartaCache_Architecture_Spec.md`) | Owner PRD expansion approval (`PRD-EXP-02`), strict DB-cache separation ADR, `max_memory_bytes` eviction & zero-DB-coupling tests | `CONDITIONAL_GO` |
| **I** | `VartaMigrate` (PG/MySQL/SQLite discovery, dry-run, resumable import, checksums) | `p3/parallel-vartamigrate` (planned) | `PLANNED` (`VartaMigrate_Architecture_Spec.md`) | Read-only source invariant, dry-run + keyset resume + SHA-256 checksum parity on synthetic & live fixtures | `GO` (design/CLI); `CONDITIONAL_GO` (live DBs) |
| **J** | `VARF` Large-Scale Qualification (`1 GB`..`1 PB`) & `VartaDB-Connector`/`Studio` Sync | `p3/parallel-varf-scale`, `p3/m15-connector-ssi`, `p3/m15-studio-ssi` | `BLOCKED_ON_HARDWARE` (`>=10 GB`); `PARTIAL_ACTIVE` (`Connector`/`Studio`) | External NVMe/cloud runners for `>=10 GB`; `PHYSICAL` vs `SIMULATED` vs `ANALYTICAL` separation; Studio `.agg` -> `.aggregate` | `NO_GO` locally (`>=10 GB`); `CONDITIONAL_GO` (cloud/ecosystem) |
| **K** | Enterprise Services Architecture & ADRs (`VartaLifecycle`, `VartaLicense`, `VartaShield`, `VartaVault`, `VartaSentinel`, `VartaKey`, `Sovereign Enterprise`) | `p3/arch-m16b-enterprise-prep`, `p3/parallel-prep` | `PROPOSED` (`ENTERPRISE_ARCHITECTURE_CONTRACTS.md`, `Track_K_Enterprise_Architecture_and_ADRs.md`) | Owner approval of `ADR-0026` & service ADRs; non-destructive `VartaLicense` tests; air-gap/MAC/KMS/audit/ER verification | `GO` (architecture & ADRs); `CONDITIONAL_GO` (impl) |
| **L** | Resource & CI Scheduling + Governance Closure (`Independent Human Reviewer`, `SQLC01`) | `p3/parallel-prep` | `BLOCKED` on `Independent Human Reviewer = PENDING`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, local disk | MacBook preflight (`8c/8GiB/6.8GiB`) vs external CI/cloud runners; owner supplies ISO/IEC 9075:2023 or waiver + assigns human reviewer | `GO` (resource plan); `BLOCKED` (cert/ISO gates) |
| **M** | Open-Core Product Edition Architecture & Feature Matrix | `p3/parallel-prep` | `PROPOSED` (non-destructive; `Apache-2.0` preserved) | Zero license changes without owner authorization; strict non-destructive `VartaLicense` invariant | `GO` (proposal); `NO_GO` on license mutation without owner |

---

## 3. Resource-Aware Wave Execution Schedule

| Wave | Active Tracks | Build Slot / Disk Strategy | Entry Gate | Exit Criteria |
|---|---|---|---|---|
| **Wave 0 (Current)** | **A** (isolated), **B** (prep), **C** (docs), **K** (docs), **L** (plan), **M** (docs) | `target-m16a-raftrs` exclusively used by Track A; `p3/parallel-prep` = **0 bytes Cargo artifacts** | Current state | `validate_governance.py --ci` PASS; SVG valid; Wave 1 docs committed to `p3/parallel-prep` |
| **Wave 1A (Owner Gate)** | **C** (`EP03-B` PR #5 merge), **B** (`M16-A` closure), **L** (`SQLC01` / Reviewer) | Close `M16-A` and reclaim `target-m16a-raftrs` disk slot before starting new Rust builds | Owner review of Wave 1 package + PR #5 | `M16-A` accepted; `EP03-B` merged to `phase-3-dev`; `EP03-C` gate approved |
| **Wave 1B (Core Foundations)** | **C** (`EP03-C`), **D** (`SQLC08`/`EP01`/`EP02`), **E** (Optimizer) | Sequential single-build-slot on MacBook (`<= 1` target dir) or remote CI | `M16-A` closed + Owner Phase 3 GO | `EP03-C`, `D`, `E` unit/integration/varf suites PASS |
| **Wave 2 (Multi-Raft & Wire)** | **B** (`M16-B`), **F** (`pgwire` `M17`), **I** (`VartaMigrate`), **G** (`mysqlwire`) | `M16-B` 5-node cluster & `varta-pgwire` / `varta-migrate` on CI runners | `Wave 1B` stable + `ADR-0020`/`ADR-0025` | `MRFT-01..07` PASS; `pgwire`/`mysqlwire`/`VartaMigrate` conformance PASS |
| **Wave 3 (Services & Enterprise)** | **H** (`VartaCache`), **K** (`VartaLifecycle`/`Shield`/`License`/`Vault`/`Sentinel`/`Key`/`Sovereign`), **J** (Ecosystem sync) | Isolated crate builds + external security/HSM test harness | `ADR-0026` + strict DB-cache separation ADR | Negative/chaos/air-gap/MAC/non-destructive license tests PASS |
| **Wave 4 (Scale & Certification)** | **J** (`VARF` `10 GB`..`1 PB`), **L** (Human Review & `SQLC01` closure) | Provisioned cloud NVMe (`S-10G`..`S-1T`) + simulation/analytical (`S-10T`..`S-1P`) | `Wave 2`/`3` complete + cloud budget approval | Signed `VARF` logs + Independent Human Reviewer sign-off |

---

## 4. Mandatory Stop Gates & Non-Negotiables

1. **Zero Unauthorized Code:** No production Rust code is authorized on `p3/parallel-prep`, `p3/arch-m16b-enterprise-prep`, or `p3/ep03-c-db-architecture-prep`.
2. **Single Engine & Shared Policy:** Every SQL, VartaQL, `pgwire`, `mysqlwire`, and `VartaScript` execution path MUST route through `varta-ir` and `authorize_ir_and_acquire_tenant` (`varta-core` / `varta-security`).
3. **No License Mutation:** `Cargo.toml` (`Apache-2.0`) and `docs/plan/VartaDB_PRD_V6.md` remain untouched.
4. **Honest Reporting:** Unrun checks, missing hardware, `SQLC01`, and `Independent Human Reviewer` remain `NOT_RUN` / `UNRESOLVED_NORMATIVE_ACCESS` / `PENDING`.
