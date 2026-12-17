# VartaDB Wave 3 Parallel Expansion Master Plan

**Document ID:** `WAVE3-MASTER-001`  
**Date:** `2026-12-17`  
**Branch:** `p3/parallel-prep`  
**Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | **License:** `Apache-2.0` (preserved)  
**Consensus Backend:** `raft-rs` (`vartadb/raft-rs@b0ab5ee`, sole backend; OpenRaft = `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`)  
**Preserved Gates:** `KL-02 = TARGET_MET` | `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` | `Independent Human Reviewer = PENDING`

---

## 1. Wave 3 Mission & Scope

Wave 3 consolidates all 17 parallel expansion tracks (`B`–`R` in the Wave 3 nomenclature, building on Wave 1 & Wave 2) into an execution-ready, resource-aware architecture, governance, and remote CI qualification package on `p3/parallel-prep`.

### Non-Negotiable Constraints (Enforced)
1. **Isolated Worktrees Untouched:** Zero modifications to `/Users/daniel/DEV/VartaDB-wt-m16a-raftrs`, `/Users/daniel/DEV/VartaDB-wt-m16a-evidence-hardening`, `/Users/daniel/DEV/VartaDB-wt-wave1-protos`, or `/Users/daniel/DEV/target-m16a-raftrs`.
2. **Zero Local Cargo Builds in `p3/parallel-prep`:** Local host has `8` CPU cores, `8 GiB` RAM, and `~2.3–2.4 GiB` free disk (`/dev/disk3s5`). No `cargo build` or `cargo test` is executed in `/Users/daniel/DEV/VartaDB-p3-parallel`.
3. **No Premature Production Code / No Paid Infra Provisioned:** Architecture, contracts, test-first plans, and remote CI specifications only; zero paid cloud infrastructure provisioned.
4. **Honest Evidence Reporting:** Missing local toolchains (`psql`, `mysql`, `redis-cli`, `go`, `php`, `node`) and unrun live E2E / `>=10 GB` suites are recorded strictly as `NOT_RUN` (`NOT_INSTALLED` / `NO_GO` locally), never inferred as passing.

---

## 2. Wave 3 Track Consolidation (Tracks B–R)

| Wave 3 Track | Title | Primary Deliverable | Gate / Status | Recommendation |
|---|---|---|---|---|
| **B (P0)** | Development Resource Recovery & Disk Protection | [VartaDB_Development_Resource_Recovery_Report.md](VartaDB_Development_Resource_Recovery_Report.md) | `RESOURCE_PLAN_COMPLETE` (`2.3–2.4 GiB` free) | **`GO`** (offload heavy builds/scales to remote CI; zero unsafe deletions) |
| **C** | Single-Engine Integration Contract | [VartaDB_Engine_Integration_Contract.md](VartaDB_Engine_Integration_Contract.md) | `CONTRACT_COMPLETE` | **`GO`** (normative `varta-ir` + `authorize_ir_and_acquire_tenant` boundary) |
| **D** | Advanced SQL Implementation Spec (`EP02`/`SQLC08`) | [VartaDB_Advanced_SQL_Implementation_Report.md](VartaDB_Advanced_SQL_Implementation_Report.md) | `DESIGN_SPEC_ONLY` (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`) | **`CONDITIONAL_GO`** (gated on owner Phase 3 GO + `SQLC01` resolution/waiver) |
| **F, G, H, K** | Real Client Compatibility & Studio/Connector Sync | [VartaDB_Real_Client_Compatibility_Report.md](VartaDB_Real_Client_Compatibility_Report.md) | `AUDIT_COMPLETE_E2E_NOT_RUN` | **`CONDITIONAL_GO`** (Studio `.aggregate()` verified; 6-SDK/wire E2E `NOT_RUN` locally) |
| **I** | `VartaMigrate` Real Database Qualification | [VartaMigrate_Real_Database_Qualification_Report.md](VartaMigrate_Real_Database_Qualification_Report.md) | `DESIGN_SPEC_ONLY` (`NOT_RUN` against live PG/MySQL) | **`CONDITIONAL_GO`** (read-only source + SHA-256 parity spec ready for remote CI) |
| **J** | `VartaLab` Compatibility Farm (9 Profiles + Odoo/WP) | [VartaLab_Compatibility_Farm_Report.md](VartaLab_Compatibility_Farm_Report.md) | `SPECIFICATION_COMPLETE` (`S-1G` local only; `>=10G` `NO_GO` locally) | **`CONDITIONAL_GO`** (9 deterministic fixtures `VL-01..VL-09` + Odoo/WP profiles) |
| **L** | `EP03-B` Acceptance & `EP03-C` Gate Closure | [Track_L_M_EP03C_and_M16B_Closure.md](Track_L_M_EP03C_and_M16B_Closure.md) | `AT_VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE` | **`GO`** (PR #5 `EP03-B` @ `fbb4ed6` ready for merge; `EP03-C` stopped at gate) |
| **M** | `M16-B` Multi-Raft Closure (`ADR-0025`, `MRFT-01..14`) | [Track_L_M_EP03C_and_M16B_Closure.md](Track_L_M_EP03C_and_M16B_Closure.md) | `DESIGN_AND_TEST_SPEC_COMPLETE` (`RR-M16A-ADV-01..03`) | **`CONDITIONAL_GO`** (gated on `M16-A` owner closure & `ADR-0025` approval) |
| **N** | Enterprise Shared Foundation (`ADR-0026`, `ENT-01..10`) | [VartaDB_Enterprise_Shared_Foundation.md](VartaDB_Enterprise_Shared_Foundation.md) | `AT_VARTADB_ENTERPRISE_EXPANSION_ARCHITECTURE_REVIEW_GATE` | **`CONDITIONAL_GO`** (stopped at gate; `Independent Human Reviewer = PENDING`) |
| **O** | Observability & Admin Telemetry Architecture | [VartaDB_Observability_Architecture.md](VartaDB_Observability_Architecture.md) | `DESIGN_SPEC_COMPLETE` | **`GO`** (Prometheus/OTel `/v1/metrics`, `SsiStats`/`AuditStats`/`CdcStats`, secret redaction) |
| **P** | Deployment Engineering Plan | [VartaDB_Deployment_Engineering_Plan.md](VartaDB_Deployment_Engineering_Plan.md) | `DESIGN_SPEC_COMPLETE` | **`GO`** (Embedded, Standalone, K8s `StatefulSet`, `2/2/1` Raft, Air-Gap Sovereign) |
| **Q** | Remote CI & Scale Qualification Plan (`10 GB`–`1 TB`, `24h`/`72h`) | [VartaDB_Remote_CI_Qualification_Plan.md](VartaDB_Remote_CI_Qualification_Plan.md) | `REMOTE_PLAN_COMPLETE_PAID_INFRA_NOT_PROVISIONED` | **`CONDITIONAL_GO`** (local `NO_GO` for heavy runs; remote CI workflows & cost models ready) |
| **R** | Product Edition & Architecture Diagram Update | [Track_R_Product_Edition_Update.md](Track_R_Product_Edition_Update.md) | `PROPOSED_NON_DESTRUCTIVE` | **`GO`** (6-category taxonomy in SVG + `Apache-2.0` core preserved) |

---

## 3. Execution Ordering & Owner Decision Gates

1. **Immediate Owner Actions (Zero Cost, Unblocks Wave 4):**
   - Merge PR #5 (`origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6`) into `phase-3-dev` (`VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE`).
   - Review `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE` (Track L).
   - Close `M16-A` independently and review `ADR-0025` (`M16-B`, Track M).
   - Assign `Independent Human Reviewer` (`PENDING` -> assigned) and resolve/waive `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`.
2. **Remote CI Provisioning Gate (Track Q):**
   - Approve ephemeral GitHub Actions / spot cloud runners before executing `6-SDK live E2E`, `900s ASan fuzz`, `S-10G`, `S-100G`, `S-1T`, `24h`, and `72h` soak suites.
3. **Enterprise Gate (Track N):**
   - Review `VARTADB_ENTERPRISE_EXPANSION_ARCHITECTURE_REVIEW_GATE` (`ADR-0026` + `ENT-01..10`) before any enterprise service implementation.
