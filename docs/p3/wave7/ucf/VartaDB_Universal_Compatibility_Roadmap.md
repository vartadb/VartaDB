# VartaDB — Universal Compatibility Roadmap, Wave 7 Allocation & Governance Change Proposals

**Document ID:** `UCF-ROADMAP-001`  
**Decision Reference:** `OD-P3-W7-UCF-001`  
**Date:** `2026-12-18`  
**Status:** `PROPOSED` (Awaiting Owner Review & Authorization)  
**Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` (`Apache-2.0`) | Sole Consensus: `raft-rs` (`OpenRaft = SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`)  

---

## 1. Reconciled 36-Stream Wave 7 Allocation (`W7-01..W7-24` + `W7-25..W7-36`)

The existing Wave 7 plan (`W7-01..W7-24`, `WAVE7_EXECUTION_PLAN_AND_MATRIX.md`) is preserved intact and extended with **12 UCF / VARTA BRIDGE streams (`W7-25..W7-36`)** for a total of **36 parallel workstreams** under `W7-COORD`:

| Stream | Title | Scope / Deliverable | Milestone | Status |
|---|---|---|---|---|
| `W7-01..W7-24` | Existing Wave 7 Remediation, `M16-A/B`, `EP03-B/C`, `ADR-0026`, PG/MySQL/Redis/Ref Apps | Preserved verbatim per `WAVE7_EXECUTION_PLAN_AND_MATRIX.md`. | `W7` / `M16` / `EP03` | `IN_PROGRESS` / `GATED` |
| **`W7-25`** | PG Wire `SQLAlchemy`/`GORM`/`libpq`/`JDBC` Closure | Resolve isolated CI Run `50209915616` PG client failures (`C3` PG). | `W7-PG-C3` | `PROPOSED` |
| **`W7-26`** | `OD-EP03C-01-A1` Temporal Metadata & `DialectProfile` | Add `DateSemantics::{CalendarDate, DateTimeSeconds}` + `NullEmptyStringPolicy` to `varta-catalog` / `varta-ir` (zero `VDBS` v2 change). | `OC-M0` / `EP03-C` | `PROPOSED` |
| **`W7-27`** | Unified `SystemCatalogProvider` (`varta-core`) | Refactor `info_schema.rs` to pluggable provider for `pg_catalog`, `USER_`/`ALL_`/`DBA_`, `sys.*`, `SYSCAT.*`. | `OC-M5` / `C3` | `PROPOSED` |
| **`W7-28`** | Oracle `19c` Lexer, Types, `DUAL`/`ROWNUM`/Seq/Syn (`OC-M0..M3`) | `SqlDialect::Oracle19c`, `NUMBER`/`VARCHAR2`/`OracleDate`, `OracleNull`, sequences, synonyms. | `OC-M0..M3` | `PROPOSED` |
| **`W7-29`** | Oracle `CONNECT BY` & `MERGE` (`OC-M4`) | Shared `IrMerge` + bounded hierarchical `CONNECT BY` in `varta-ir`/`varta-query`. | `OC-M4` | `PROPOSED` |
| **`W7-30`** | SQL Server `T-SQL` & `varta-tdswire-proto` (`C1`–`C3`) | `TDS 7.4+` framing, `IDENTITY`, `TOP`, `OUTPUT`, `#temp`, `sys.*`. | `MSSQL-C1..C3` | `PROPOSED` |
| **`W7-31`** | IBM Db2 LUW `SQL` & `varta-drdawire-proto` (`C1`–`C3`) | Clean-room `DRDA/DDM`, `DECFLOAT`, `GRAPHIC`, `SYSCAT.*`, `SYSDUMMY1`. | `DB2-C1..C3` | `PROPOSED` |
| **`W7-32`** | Procedural SQL Compiler (`PL/SQL`, `T-SQL`, `SQL PL` -> `varta-script` PIR) | Dialect frontends targeting `varta-script` PIR (gated on `EP03-B` PR #5 & `EP03-D`). | `OC-M6..M7` / `C4` | `PROPOSED` |
| **`W7-33`** | Clean-Room `varta-orawire-proto` (`TNS` Thin) | Clean-room TNS framing for JDBC Thin / `python-oracledb` Thin (OCI thick gated). | `OC-M8` | `PROPOSED` |
| **`W7-34`** | `varta-migrate` Oracle / SQL Server / Db2 Extractors | Schema + data + checksum parity extractors into `varta_core::Engine`. | `C5` | `PROPOSED` |
| **`W7-35`** | `VARF` / `VartaLab` Differential Harness | Automated differential runners for Oracle/MSSQL/Db2/PG/MySQL (`C4`–`C5`). | `UCF-TEST` | `PROPOSED` |
| **`W7-36`** | Future MongoDB (`OP_MSG` / `MQL`) Feasibility & RFC | Document-model mapping over `varta-ir` (`PLANNED`, post-Wave 7). | `MQL-RFC` | `PLANNED` |

---

## 2. Reconciled Milestone Numbering & Resource Estimates

| Phase / Track | Milestone IDs | Prerequisites | Est. Effort (Engineering Weeks) |
|---|---|---|---|
| **Wave 7 Native & PG Closure** | `W7-10..W7-25` | Current baseline (`cfd286b1b6`) | `2–3` weeks |
| **UCF Foundation (`OD-EP03C-01-A1` + Catalog)** | `W7-26`, `W7-27` | Owner approval of `OD-P3-W7-UCF-001` & `OD-EP03C-01-A1` | `2` weeks |
| **Oracle 19c (`C1`–`C4`)** | `OC-M0`..`OC-M8` (`W7-28`, `W7-29`, `W7-32`, `W7-33`) | `W7-26`, `W7-27`, `EP03-B` PR #5, `EP03-D` (for DML procs) | `10–14` weeks |
| **SQL Server (`C1`–`C4`)** | `MSSQL-C1`..`C4` (`W7-30`, `W7-32`) | `W7-26`, `W7-27`, `EP03-D` (for `T-SQL` procs) | `8–10` weeks |
| **IBM Db2 LUW (`C1`–`C4`, P1)** | `DB2-C1`..`C4` (`W7-31`, `W7-32`) | `W7-26`, `W7-27`, `EP03-D` (for `SQL PL` procs) | `8–10` weeks |
| **HA / Distributed Parity (`C5`–`C6`)** | `M16-B`, `M16-C`, `M15`, `FMC01–FMC10` | `M16-A` Stop Gate 1 (`Independent Human Reviewer`) | Per Phase 3/4 plan |

---

## 3. Proposed Governance & Specification Change Proposals (Not Applied Until Owner Approval)

Per `AGENTS.md`, the following existing governance/spec documents require coordinated updates **only after** Owner approval of `OD-P3-W7-UCF-001`:

1. **`docs/plan/VartaDB_PRD.md` (and `VartaDB_PRD_V4.md` / `V6`):** Add Section for VARTA BRIDGE (`UCF`), `C1`–`C6` Compatibility Maturity Model, and Enterprise gating (`Oracle 19c`, `SQL Server`, `Db2`).
2. **`docs/plan/VartaDB_Development_Plan.md`:** Register `W7-25..W7-36` and `OC-M0..OC-M8` in the Phase 3/4 dependency graph without relaxing `M16-A` or `Phase 2.5` gates.
3. **`VartaDB_Testing_Validation_Protocol.md`:** Incorporate `VARF` / `VartaLab` differential parity thresholds (`C4` >= 90%, `C5` >= 95%) and clean-room/`SQLC01` separation rules.
4. **`docs/plan/VartaQL_Language_Specification.md`:** Cross-reference `DialectProfile` boundary so VartaQL v0.4 semantics remain strictly isolated from `OracleNull` or `DateTimeSeconds` rules.
5. **`docs/plan/VartaDB_SQL2023_Feature_Matrix.md`:** Add explicit separation banner distinguishing vendor compatibility (`UCF`) from ISO/IEC 9075 `SQLC08` (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`).
6. **`AGENTS.md`:** Add `varta-orawire-proto`, `varta-tdswire-proto`, `varta-drdawire-proto` to `#![forbid(unsafe_code)]` and `VartaLicense` Enterprise crate-isolation checks.
7. **Enterprise Edition Matrix (`docs/p3/P12_PRODUCT_EDITION_PLANNING.md`):** Place `Oracle 19c` (`C4`), `SQL Server` (`C4`), and `Db2` (`C3`–`C4`) wire/procedural packs in the **Enterprise (`VartaLicense`)** tier while keeping PG/MySQL/Redis wire protocols in **Community (`Apache-2.0`)**.
8. **Owner Decision Ledger (`docs/p3/wave6/WAVE6_FULL_OWNER_DECISIONS.md` / Wave 7 Ledger):** Record `OD-P3-W7-UCF-001` and `OD-EP03C-01-A1`.

---

## 4. Explicit Owner Decisions Required

| Decision ID | Decision Summary | Impact if Deferred |
|---|---|---|
| **`OD-P3-W7-UCF-001`** | Approve the VARTA BRIDGE (`UCF`) architecture, `C1`–`C6` maturity model, and `W7-25..W7-36` stream allocation. | `Oracle`/`MSSQL`/`Db2` workstreams remain `PROPOSED` (blocked from implementation). |
| **`OD-EP03C-01-A1`** | Approve reopening `OD-EP03C-01` to add `DateSemantics::{CalendarDate, DateTimeSeconds}` metadata in `varta-catalog`/`varta-ir` (zero `VDBS` v2 change). | `W7-04` (`EP03-C` date binder) and `OC-M0` cannot finalize Oracle `DATE` handling. |
| **`OD-UCF-ORACLE-WIRE`** | Authorize clean-room `varta-orawire-proto` (`TNS` Thin) development vs HTTP/JDBC-bridge-only for `OC-M0..M7`. | `OC-M8` wire protocol remains `BLOCKED` on legal/clean-room sign-off. |
| **`OD-UCF-EDITION`** | Confirm Enterprise (`VartaLicense`) tiering for `Oracle 19c` / `SQL Server` / `Db2` packs vs Community `Apache-2.0` PG/MySQL/Redis. | Edition matrix (`P12`) remains `PROPOSED`. |
| **`OD-W5-03` & `M16-A SG1`** | Pre-existing Owner gates: merge `EP03-B` PR #5 (`fbb4ed66`) and assign `Independent Human Reviewer` for `M16-A` (`51fee2af`). | `EP03-C`/`D` procedural compilation and `M16-B` Multi-Raft remain blocked. |
