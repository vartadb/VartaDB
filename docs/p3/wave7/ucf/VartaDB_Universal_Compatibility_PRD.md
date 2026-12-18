# VartaDB — VARTA BRIDGE: Universal Compatibility Framework PRD

**Document ID:** `UCF-PRD-001`  
**Decision Reference:** `OD-P3-W7-UCF-001`  
**Date:** `2026-12-18`  
**Status:** `PROPOSED` (Architecture & Specification Package; awaiting Owner sign-off)  
**Target Branch:** `p3/wave4-docs`  
**Baseline Version & License:** `v0.2.0-alpha.1` (immutable) / `0.2.0-dev` | `Apache-2.0`  
**Preserved Governance Invariants:**  
- **Sole Consensus Backend:** `raft-rs` (`OpenRaft = SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`)  
- **Preserved Flags:** `KL-02 = TARGET_MET` | `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` | `Independent Human Reviewer = PENDING` | `UBSan = NOT_RUN`  

---

## 1. Executive Summary & Product Vision

**VARTA BRIDGE** is VartaDB's **Universal Compatibility Framework (`UCF`)**, designed to let existing enterprise applications, ORMs, BI tools, and legacy database workloads run against VartaDB's single Rust engine (`varta-core` / `varta-ir` / `varta-query` / `varta-txn` / `varta-storage`) without rewriting their application data-access layer or sacrificing VartaDB's core security, durability, and consensus invariants.

Unlike wrapper proxies that bolt independent SQLite/DuckDB engines onto a KV store, **VARTA BRIDGE** enforces a strict **Single-Engine, Shared-IR, Fail-Closed** architecture:
- Every dialect frontend (VartaQL, Native SQL S1/S2, PostgreSQL, MySQL/MariaDB, Oracle 19c, SQL Server T-SQL, IBM Db2, Redis, and future MongoDB) compiles into **one typed `varta-ir`**, executes through **one `varta-query` planner/executor**, and commits through **one `varta-txn` + `varta-storage` (`VDBS` v2) + `varta-consensus` (`raft-rs`)** pipeline.
- Unsupported syntax, wire commands, catalog views, or transactional semantics **MUST fail closed** (`ErrorCode::UnsupportedFeature` / dialect-appropriate `SQLSTATE` or vendor error code) — never silently dropped, stubbed, or bypassed.

---

## 2. Qualification Status Taxonomy (Truthfulness Standard)

All compatibility claims across VARTA BRIDGE MUST strictly distinguish the following six lifecycle states:

| Status | Meaning | Example in Current Baseline |
|---|---|---|
| **`QUALIFIED`** | Verified in automated Rust + real-client CI against `varta_core::Engine` with positive, negative, and regression tests. | Native SQL S1/S2 (`varta-sql`), VartaQL v0.4 (`varta-vql`), PG `psql`/`psycopg2`/`pgx/v5`, MySQL 8.4 CLI + PHP `mysqli`/`PDO`, Redis `redis-cli`/`python3-redis`/`go-redis/v9`, `varta-migrate` PG->VartaDB. |
| **`EXPERIMENTAL`** | Implemented in a branch/crate and passing targeted tests, but with known isolated failures, quarantined paths, or pending human review. | `varta-consensus` `M16-A` (`raft-rs`, `Independent Human Reviewer = PENDING`), `varta-pgwire-proto` (`SQLAlchemy`/`GORM`/`libpq`/`JDBC` isolated CI failures in Run `50209915616`), `varta-script` `EP03-B` PR #5 (`IMPLEMENTED_NOT_RELEASED`). |
| **`PROPOSED`** | Specified in this UCF package (`OD-P3-W7-UCF-001`), awaiting Owner approval and Wave 7+ implementation. | `OC-M0..OC-M8` Oracle 19c, T-SQL/TDS, Db2 LUW/z/OS/i SQL PL/DRDA, Procedural SQL unification, `OD-EP03C-01` Temporal Type Architecture Amendment. |
| **`PLANNED`** | Roadmap-allocated in Phase 3/4/5 after prerequisite milestones, without detailed wire/grammar spec yet. | MongoDB wire/document compatibility (`MQL` over `varta-ir`), Multi-Raft `M16-B` / 2PC `M16-C`, `TD01–TD07`, `FMC01–FMC10`. |
| **`NOT_RUN`** | Verification harness exists or is specified, but has not been executed in the current environment/CI. | `UBSan` sanitizer suite (`W7-02`), `MRFT-01..14`, `ENT-01..10`, `WordPress`/`Odoo` full app suites. |
| **`BLOCKED`** | Cannot proceed or claim conformance due to unresolved external/governance/legal prerequisites. | ISO SQL:2023 `SQLC08` (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`), `pi3` & `beeb.ly` pilot migrations (no repo/data access), Oracle OCI/Net & IBM DRDA proprietary spec clean-room gating. |

---

## 3. Compatibility Maturity Model (`C1`–`C6`)

VARTA BRIDGE measures every target database dialect/protocol on a 6-tier **Compatibility Maturity Model (`C1`..`C6`)**:

| Tier | Name | Scope & Exit Criteria | Security & Fail-Closed Requirement |
|---|---|---|---|
| **`C1`** | **Wire & Auth Handshake** | Native wire protocol framing, TLS/mTLS negotiation, dialect authentication handshake, session `PING`/healthcheck, and driver connection-pool establishment. | Zero plaintext credential logging; invalid auth fails closed with vendor-exact error code (e.g., MySQL `ERR 1045`, PG `28P01`, ORA `ORA-01017`). |
| **`C2`** | **Core CRUD & Type Fidelity** | `DDL` (`CREATE/ALTER/DROP TABLE/INDEX`), `DML` (`INSERT/UPDATE/DELETE/SELECT`), dialect data types, `NULL` / empty-string / temporal semantics, and parameterized prepared statements. | Strict `varta-ir` type binding; zero silent truncation of precision, scale, or calendar/time components. |
| **`C3`** | **Catalog & ORM/BI Introspection** | Dialect system catalogs (`pg_catalog`, `information_schema`, `USER_`/`ALL_`/`DBA_` views, `sys.*`, `SYSCAT.*`), `EXPLAIN`, and real-driver ORM/BI introspection (`SQLAlchemy`, `GORM`, `Hibernate`, `EF Core`, `JDBC`, `ODBC`). | Catalog views MUST project from real `varta-catalog` state and enforce RBAC + tenant isolation + `RowFieldPolicy` (never fabricate unsupported extensions). |
| **`C4`** | **Advanced SQL & Procedural Semantics** | Dialect-specific SQL (`MERGE`, `CONNECT BY`, `TOP`, `OUTPUT`, `ON CONFLICT`, `SAVEPOINT`, CTEs, window functions) + compiled procedural SQL (`PL/SQL`, `T-SQL`, `SQL PL`, `VartaScript`) + packages/sequences/synonyms. | Procedural execution MUST respect `varta-script` fuel/memory/deadline budgets, `SECURITY INVOKER` default, and `ChainedAuditLog` correlation. |
| **`C5`** | **Differential Parity & HA/Replication** | >= 95% differential query/error parity in `VARF`/`VartaLab` against reference engines on target workload profiles, plus HA/cluster semantics (`raft-rs` Multi-Raft `M16-B`/`M16-C`, read replicas, `SAVEPOINT`/SSI). | Zero silent semantic divergence; differential harness flags any result/error/type mismatch as `FAIL`. |
| **`C6`** | **Drop-In Production & Enterprise Qualification** | Certified drop-in replacement for named enterprise stacks (e.g., Oracle 19c OLTP, SQL Server `.NET`/ERP, Db2 LUW financial core) with `varta-migrate` zero-downtime CDC cutover, `FMC01–FMC10` (where applicable), and Independent Human Reviewer sign-off. | Full `L3` validation, sanitizer parity (`ASan`/`UBSan`), chaos/fault-injection soak, and `VartaLicense` non-destructive enterprise controls. |

---

## 4. Target Ecosystem Matrix & Current Baseline

| Ecosystem | Wire Protocol | Current Status (`2026-12-18`) | Current Maturity | Target Maturity | Edition / Gate |
|---|---|---|---|---|---|
| **VartaQL (`v0.4`) & Native SQL (`S1/S2`)** | HTTP/JSON (`varta-protocol`) / Embedded | **`QUALIFIED`** | `C4` (Core) | `C6` | Community (`Apache-2.0`) |
| **PostgreSQL (`14–16` wire v3)** | `varta-pgwire-proto` | **`QUALIFIED`** (`psql`, `psycopg2`, `pgx/v5`) / **`EXPERIMENTAL`** (`SQLAlchemy`, `GORM`, `libpq`, `JDBC` isolated CI fails) | `C2`–`C3` | `C5`–`C6` | Community (`Apache-2.0`) |
| **MySQL `8.4` / MariaDB** | `varta-mysqlwire-proto` | **`QUALIFIED`** (`mysql` CLI 8.4, PHP `mysqli`, `PDO_MySQL` + `BEGIN`/`COMMIT`) | `C2` | `C4`–`C5` | Community (`Apache-2.0`) |
| **Redis (`RESP2`)** | `varta-cache-proto` | **`QUALIFIED`** (`redis-cli`, `python3-redis`, `go-redis/v9`; `RESP3`/PubSub fail closed) | `C2` | `C4` (`RESP3` gated) | Community (`Apache-2.0`) |
| **Oracle `19c`** | `TNS` / Oracle Net (`varta-orawire-proto` proposed; JDBC/ODP.NET/OCI gated) | **`PROPOSED`** | `C0` | **`C4` (Commercial Target)** | Enterprise (`VartaLicense`) |
| **Microsoft SQL Server (`2019/2022`)** | `TDS 7.4+` (`varta-tdswire-proto` proposed) | **`PROPOSED`** | `C0` | **`C4`** | Enterprise (`VartaLicense`) |
| **IBM Db2 (`P1: LUW`, `P2: z/OS`, `P3: IBM i`)** | `DRDA / DDM` (`varta-drdawire-proto` proposed) | **`PROPOSED`** | `C0` | **`C3`–`C4`** | Enterprise (`VartaLicense`) |
| **MongoDB (`OP_MSG` / `MQL`)** | `varta-mongowire-proto` (future) | **`PLANNED`** | `C0` | `C3` | Community / Enterprise TBD |

---

## 5. Non-Negotiable Architectural & Governance Constraints

1. **Single Engine & Shared `varta-ir`:** All dialects MUST bind through `varta-ir` against `varta-catalog`. Dialect crates MUST NOT embed secondary database engines or bypass `varta-txn`, `varta-security`, or `varta-storage`.
2. **`VDBS` v2 On-Disk Compatibility:** No compatibility feature may break existing `v0.2.0-alpha.1` `VDBS` v2 segments or WAL recovery. Temporal extensions are governed by the **Temporal Type Architecture Amendment** (reopening `OD-EP03C-01`) in [VartaDB_Universal_Compatibility_Architecture.md](VartaDB_Universal_Compatibility_Architecture.md).
3. **Security & `#![forbid(unsafe_code)]`:** Every first-party crate (including new wire-protocol crates) MUST enforce `#![forbid(unsafe_code)]`, bounded frame/token/AST limits, and zero `unwrap()`/`expect()`/`panic!()` in non-test code.
4. **Clean-Room & `Apache-2.0` Integrity:** All wire-protocol and SQL dialect implementations MUST be clean-room Rust implementations under `Apache-2.0` without GPL/AGPL contamination or proprietary SDK redistribution.
5. **`SQLC01` Separation:** `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` (ISO/IEC 9075 normative text access) remains `BLOCKED` and strictly separated from vendor compatibility (`PostgreSQL`, `Oracle 19c`, `SQL Server`, `Db2`, `MySQL`). Vendor compatibility is verified against publicly documented vendor behavior and differential `VartaLab` runs, never claiming ISO SQL:2023 formal certification.
6. **Consensus & Governance Invariants:** `raft-rs` remains the sole consensus backend (`OpenRaft = SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`). All Phase 3+ implementations remain gated on Owner authorization and `Independent Human Reviewer` closure for `M16-A`.
