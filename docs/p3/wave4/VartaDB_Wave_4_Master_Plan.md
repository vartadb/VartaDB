# VartaDB Wave 4 Master Plan

**Document ID:** `WAVE4-MASTER-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs`  
**Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | **License:** `Apache-2.0` (preserved)  
**Consensus Backend:** `raft-rs` (`vartadb/raft-rs@b0ab5ee`, sole backend; OpenRaft = `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`)  
**Preserved Gates:** `KL-02 = TARGET_MET` | `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` | `Independent Human Reviewer = PENDING`

---

## 1. Wave 4 Mission & Scope

Wave 4 consolidates Wave 3's reconciled implementation evidence (`0ae07a9e46`, `a1f19890a6`, `3a78af8a7d`, `1447ceee14`) into a complete, decision-ready architecture, qualification, compatibility, pilot migration, and governance package on `p3/wave4-docs`.

### Non-Negotiable Constraints (Enforced)
1. **Isolated Worktrees Untouched:** Zero modifications to `/Users/daniel/DEV/VartaDB-wt-m16a-raftrs`, `/Users/daniel/DEV/VartaDB-wt-m16a-evidence-hardening`, `/Users/daniel/DEV/VartaDB-wt-wave1-protos`, `/Users/daniel/DEV/VartaDB-wt-wave4-qual`, or `/Users/daniel/DEV/target-m16a-raftrs`.
2. **Zero Local Cargo Builds in `p3/wave4-docs`:** Local host (`aarch64-apple-darwin`, `8c / 8 GiB RAM`, `3.4 GiB` free disk) cannot safely execute `cargo build` or `cargo test` in `/Users/daniel/DEV/VartaDB-wt-wave4-docs`.
3. **Strict Evidence Honesty:** `NOT_RUN`, `CANCELLED`, and `BLOCKED` are never converted to `PASS`. Local missing tools (`psql`, `mysql`, `redis-cli`, `docker`, `go`, `php`, `node`) are recorded as `NOT_INSTALLED`.
4. **Pilot Repo Access Boundary:** Source repositories for `pi3 Digital Signage` and `beeb.ly` were **NOT** authorized or accessed; deliverables 13 and 14 are conceptual pilot migration plans and isolated qualification harnesses only.
5. **Exact Section 13 Capability Taxonomy:** All capability classifications use strictly `RELEASED_VERIFIED`, `IMPLEMENTED_NOT_RELEASED`, `EXPERIMENTAL_VERIFIED`, `EXPERIMENTAL_PARTIAL`, `PROPOSED`, `NOT_IMPLEMENTED`, or `BLOCKED`.

---

## 2. Wave 4 Deliverable Index (21 Artifacts)

| # | Deliverable | Category | Primary Status |
|---|---|---|---|
| 1 | [VartaDB_Wave_4_Master_Plan.md](VartaDB_Wave_4_Master_Plan.md) | Program Control | `COMPLETE` |
| 2 | [VartaDB_Wave_4_Dependency_Matrix.json](VartaDB_Wave_4_Dependency_Matrix.json) | Program Control | `COMPLETE` |
| 3 | [VartaDB_Wave_4_Execution_Status.json](VartaDB_Wave_4_Execution_Status.json) | Program Control | `COMPLETE` |
| 4 | [VartaDB_Wave_3_Evidence_Reconciliation.md](VartaDB_Wave_3_Evidence_Reconciliation.md) | Evidence Reconciliation | `RECONCILED` |
| 5 | [VartaDB_M16A_Residual_Qualification_Report.md](VartaDB_M16A_Residual_Qualification_Report.md) | Consensus Qualification | `CONDITIONAL_GO` (`Independent Human Reviewer = PENDING`) |
| 6 | [VartaDB_PostgreSQL_Compatibility_Matrix.md](VartaDB_PostgreSQL_Compatibility_Matrix.md) | Wire & Dialect Matrix | `EXPERIMENTAL_PARTIAL` (local `psql = NOT_INSTALLED`) |
| 7 | [VartaDB_MySQL_Compatibility_Matrix.md](VartaDB_MySQL_Compatibility_Matrix.md) | Wire & Dialect Matrix | `EXPERIMENTAL_PARTIAL` (local `mysql = NOT_INSTALLED`) |
| 8 | [VartaDB_Redis_Compatibility_Matrix.md](VartaDB_Redis_Compatibility_Matrix.md) | Cache Protocol Matrix | `EXPERIMENTAL_PARTIAL` (local `redis-cli = NOT_INSTALLED`) |
| 9 | [VartaDB_Advanced_SQL_Qualification_Report.md](VartaDB_Advanced_SQL_Qualification_Report.md) | SQL Qualification | `BLOCKED` on `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` |
| 10 | [VartaDB_Optimizer_Qualification_Report.md](VartaDB_Optimizer_Qualification_Report.md) | Optimizer Qualification | `EXPERIMENTAL_VERIFIED` (`13/13` `varta-opt-proto` tests) |
| 11 | [VartaDB_Real_Database_Migration_Report.md](VartaDB_Real_Database_Migration_Report.md) | Migration Qualification | `EXPERIMENTAL_PARTIAL` (`8/8` `varta-migrate` tests; live DB `NOT_RUN`) |
| 12 | [VartaLab_Application_Qualification_Report.md](VartaLab_Application_Qualification_Report.md) | Workload Farm | `EXPERIMENTAL_VERIFIED` (`9/9` profiles via `varta-engine-adapter`) |
| 13 | [VartaDB_pi3_Pilot_Migration_Plan.md](VartaDB_pi3_Pilot_Migration_Plan.md) | Pilot Plan | `PROPOSED` / `BLOCKED` (source repo not accessed) |
| 14 | [VartaDB_beebly_Pilot_Migration_Plan.md](VartaDB_beebly_Pilot_Migration_Plan.md) | Pilot Plan | `PROPOSED` / `BLOCKED` (source repo not accessed) |
| 15 | [VartaDB_Odoo_WordPress_Compatibility_Assessment.md](VartaDB_Odoo_WordPress_Compatibility_Assessment.md) | Ecosystem Assessment | `NOT_IMPLEMENTED` / `EXPERIMENTAL_PARTIAL` |
| 16 | [VartaDB_Architecture_Owner_Decision_Package.md](VartaDB_Architecture_Owner_Decision_Package.md) | Owner Gates | `DECISION_REQUIRED` |
| 17 | [VartaDB_Deployment_Observability_Qualification.md](VartaDB_Deployment_Observability_Qualification.md) | Ops & Telemetry | `EXPERIMENTAL_VERIFIED` (`3/3` obs tests + `deploy/experimental/`) |
| 18 | [VartaDB_Remote_CI_Evidence_Report.md](VartaDB_Remote_CI_Evidence_Report.md) | Remote CI & Host | `REMOTE_CI_READY_NOT_PROVISIONED` |
| 19 | [VartaDB_Product_Capability_Matrix.md](VartaDB_Product_Capability_Matrix.md) | Capability Taxonomy | `COMPLETE` (7 Section 13 labels) |
| 20 | [VartaDB_Wave_4_Final_Owner_Review.md](VartaDB_Wave_4_Final_Owner_Review.md) | Executive Review | `COMPLETE` (5 Stop Gates enforced) |
| 21 | [VartaDB_Wave_4_Evidence_Manifest.json](VartaDB_Wave_4_Evidence_Manifest.json) | Machine Manifest | `COMPLETE` |

---

## 3. Execution Ordering & Five Mandatory Stop Gates

Wave 4 enforces five explicit owner stop gates prior to any Phase 3 production merge, cloud spend, or release claim:
1. **Stop Gate 1 — `M16-A` Owner Closure:** Assign `Independent Human Reviewer` (`PENDING` -> assigned), approve `aarch64-apple-darwin` equivalence for `CANCELLED` hosted `macos-latest` CI, and close `M16-A` on `0ae07a9e46`.
2. **Stop Gate 2 — `EP03-B` Merge & `EP03-C` Architecture Gate:** Merge PR #5 (`origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6`) into `phase-3-dev` and adjudicate `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE`.
3. **Stop Gate 3 — `SQLC01` Normative Resolution:** Resolve or formally waive `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` before `EP02`/`SQLC08` implementation.
4. **Stop Gate 4 — Enterprise & Multi-Raft Architecture Gates:** Approve `ADR-0025` (`M16-B`) and `ADR-0026` (`VARTADB_ENTERPRISE_EXPANSION_ARCHITECTURE_REVIEW_GATE`) before enterprise or multi-raft coding.
5. **Stop Gate 5 — Remote CI & Pilot Repo Authorization:** Approve ephemeral remote CI runner budget (`wave4-real-client-qual.yml`) and explicit source repo access if `pi3` or `beeb.ly` pilots proceed beyond conceptual harnesses.
