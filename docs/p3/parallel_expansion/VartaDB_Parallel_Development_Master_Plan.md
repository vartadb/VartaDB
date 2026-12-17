# VartaDB Parallel Development Master Plan (Tracks A–L)

**Status:** `DESIGN_AND_GOVERNANCE_ONLY` (`NO` Rust code compiled or modified on `p3/parallel-prep`)  
**Branch:** `p3/parallel-prep` | **Target Directory:** `docs/p3/parallel_expansion/`  
**Governance:** `AGENTS.md`, `VartaDB_Testing_Validation_Protocol.md`, `docs/plan/VartaDB_PRD_V6.md` (canonical PRD untouched)

---

## 1. Executive Summary & Stop Gate

This master plan defines the **Parallel Development Expansion Program** across **Tracks A–L** without colliding with active `M16-A` consensus work, without duplicating existing `M16-B` / `EP03-C` / `M16` qualification prep in sibling worktrees, and within strict host hardware limits.

### Hard Host Resource Constraints (`aarch64-apple-darwin`)
- **CPU:** `8` cores (`hw.ncpu = 8`)
- **Memory:** `8 GiB` RAM (`8,589,934,592` bytes)
- **Free Disk:** `~6.1 GiB` available (`228 GiB` volume at `97%` capacity)
- **Operational Rule:**
  - **NEVER** run `cargo build` or `cargo test` in `/Users/daniel/DEV/VartaDB-p3-parallel` (zero-disk-bloat rule).
  - **NEVER** touch `/Users/daniel/DEV/VartaDB-wt-m16a-raftrs`, `/Users/daniel/DEV/VartaDB-wt-m16a-evidence-hardening`, or `/Users/daniel/DEV/target-m16a-raftrs`.
  - **NEVER** run concurrent heavy Rust builds on this host; at most **one** active Cargo target directory at a time (`M16-A` owns the current slot).
  - Multi-GB scale tests (`>= 10 GB`) are **BLOCKED (`NO_GO`)** on this host and must execute on dedicated external/cloud runners.

### Mandatory Stop Gate
Implementation on **any** new parallel track (`D–J`) is **GATED** on:
1. Explicit Project Owner approval of this expansion plan and any PRD additions (`VartaDB_PRD_Expansion_Proposal.md`).
2. Completion/isolation of active `M16-A` closure (`Track A`) so disk/RAM/CI slots are free.
3. Prerequisite milestone closure (`M15` SSI, `M14` temporal/CoW branches where required, `S05` security/RBAC, `SQLC05` catalog).
4. Zero-overlap branch & crate ownership (`VartaDB_Parallel_Branch_Ownership.md`).

---

## 2. Program Track Portfolio (Tracks A–L)

| Track | Scope | Primary Branch(es) | Existing Prep / Code State | Recommendation |
|---|---|---|---|---|
| **A** | `M16-A` Raft-rs Consensus Foundation & Evidence Hardening | `p3/m16-a-raft-rs-foundation`, `p3/m16-a-evidence-hardening` | Active in isolated worktrees + `target-m16a-raftrs` (**DO NOT TOUCH**) | `CONDITIONAL_GO` (active, isolated) |
| **B** | `M16-B` Multi-Raft, `VartaLifecycle`/`VartaShield`/`VartaLicense`/`Sovereign Enterprise`, `EP03-C`, `M16` Qual Prep | `p3/arch-m16b-enterprise-prep`, `p3/ep03-c-db-architecture-prep`, `p3/m16-distributed-qualification-prep` | Already authored in sibling worktrees (`docs/p3/`) — **DO NOT DUPLICATE** | `GO` (reference only) |
| **C** | Parallel Program Governance & Architecture Expansion (this package) | `p3/parallel-prep` | Docs/specs/JSON only, zero Cargo artifacts | `GO` |
| **D** | Advanced SQL (`SQLC08`, `EP01` Views, `EP02` Windows/Recursive CTEs/`RETURNING`/Subqueries) | `p3/parallel-sql-expansion` | `P01_SQLC08_FEATURE_MATRIX.md` + `varta-sql`/`varta-ir` baseline | `CONDITIONAL_GO` |
| **E** | Cost-Based Query Optimizer, Stats, Join Ordering, Plan Cache, `EXPLAIN ANALYZE` | `p3/parallel-query-optimizer` | `CollectionStats`/`PlanCost`/`EncryptedSpillSorter` in `varta-query` | `CONDITIONAL_GO` |
| **F** | PostgreSQL Wire Compatibility (`M17` / `varta-pgwire`) | `p3/parallel-pg-compat` | `P02_PGWIRE_ARCHITECTURE.md` (`ADR-0020` draft) | `CONDITIONAL_GO` |
| **G** | MySQL Wire Compatibility (`varta-mysqlwire`, PHP/WordPress/WooCommerce) | `p3/parallel-mysql-compat` | New spec (`VartaDB_MySQL_Compatibility_Spec.md`) | `CONDITIONAL_GO` (spec `GO`; impl after `M17`) |
| **H** | `VartaCache` (`RESP2`/`RESP3` in-memory/bounded-eviction cache service) | `p3/parallel-vartacache` | New spec (`VartaCache_Architecture_Spec.md`) | `CONDITIONAL_GO` (strict DB separation) |
| **I** | `VartaMigrate` (PG/MySQL/SQLite discovery, dry-run, resumable import, checksums) | `p3/parallel-vartamigrate` | `P09_MIGRATION_TOOLKIT_SPEC.md` + new architecture spec | `GO` (design/CLI); `CONDITIONAL_GO` (live DB tests) |
| **J** | `VARF` Large-Scale Qualification (`1 GB`..`1 PB` staged + PG/Oracle comparison) | `p3/parallel-varf-scale` | `P04_COMPARATIVE_BENCHMARK_FRAMEWORK.md` + new scale plan | `NO_GO` locally (`>=10 GB`); `CONDITIONAL_GO` (cloud runners) |
| **K** | `VartaDB-Connector` (10 SDKs + 5 Connectors) & `VartaDB-Studio` Sync | `p3/m15-connector-ssi`, `p3/m15-studio-ssi`, `p3/td02-studio-vartarules` | Active in `/Users/daniel/DEV/VartaDB-Connector` & `VartaDB-Studio` | `CONDITIONAL_GO` |
| **L** | Independent Human Review (`P07`/`T11`) & `SQLC01` ISO/IEC 9075:2023 Normative Access | Governance (`OD-42`, `TD-01`, `TD-02`) | `Independent Human Reviewer = PENDING`; `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` | `BLOCKED` / `NO_GO` for cert claims |

---

## 3. Dependency Order & Execution Waves

1. **Wave 0 (Now — Zero Disk Bloat):** Complete Track C (`docs/p3/parallel_expansion/`), validate with `scripts/validate_governance.py --ci`, commit to `p3/parallel-prep`. Continue Track A (`M16-A`) in its isolated worktrees.
2. **Wave 1 (Single-Build-Slot Foundations):**
   - Close `M16-A` and merge/integrate `M15` + `M14` baseline.
   - Start **Track D** (`EP01`/`EP02`/`SQLC08` in `varta-sql`/`varta-ir`) and **Track E** (optimizer stats/cost/pushdown in `varta-query`) sequentially or via non-overlapping file ownership.
3. **Wave 2 (Wire Protocols & Migration):**
   - Start **Track F** (`varta-pgwire` `M17`) once `S05` auth + `M15` `SQLSTATE 40001` + `SQLC05` catalog are stable on the target base.
   - Start **Track I** (`varta-migrate` standalone crate/CLI) against HTTP/SDK + `pgwire` endpoints.
   - Start **Track G** (`varta-mysqlwire`) after `M17` codec/session/auth patterns are proven.
4. **Wave 3 (Adjacent Services & Ecosystem):**
   - Start **Track H** (`varta-cache` standalone crate/service) with zero shared mutable state with `varta-storage`/`varta-txn`.
   - Sync **Track K** (`VartaDB-Connector` & `VartaDB-Studio`) with `pgwire`, MySQL, `VartaCache`, and `VartaMigrate`.
5. **Wave 4 (External Runners & Certification Gates):**
   - Execute **Track J** (`10 GB`..`1 TB` physical + `10 TB`..`1 PB` simulated/analytical) on provisioned external runners.
   - Close **Track L** (`Independent Human Reviewer` + `SQLC01` owner-supplied ISO table or formal waiver).

---

## 4. Non-Negotiable Architecture & Security Invariants

1. **Single Engine & Shared Policy:** All SQL, VartaQL, `pgwire`, `mysqlwire`, and `VartaScript` paths **must** route through `varta-ir` and `authorize_ir_and_acquire_tenant` (`varta-core`/`varta-security`). Never bypass RBAC, row/field masking, `ChainedAuditLog`, or `S07` guarded mutations.
2. **`#![forbid(unsafe_code)]`:** Enforced across all new first-party crates (`varta-pgwire`, `varta-mysqlwire`, `varta-cache`, `varta-migrate`).
3. **Strict Cache/DB Separation:** `VartaCache` (`RESP2`/`RESP3`) is an ephemeral/bounded cache and **never** an authoritative source of record for transactional or financial (`FMC`) data.
4. **Honesty in Reporting:** Unavailable hardware, unrun benchmarks, and missing ISO/IEC 9075:2023 texts remain `NOT_RUN` / `BLOCKED` / `UNRESOLVED_NORMATIVE_ACCESS`, never `PASS`.
