# Wave 6 — 20-Stream Ownership & Section 14 Capability Matrix (Sections 3 & 14)

**Document ID:** `WAVE6-20STREAM-CAPABILITY-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | **License:** `Apache-2.0`  
**Consensus Backend:** `raft-rs` (sole backend; OpenRaft = `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`)  
**Preserved Invariants:** `KL-02 = TARGET_MET` | `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` | `Independent Human Reviewer = PENDING` | `UBSan = NOT_RUN`

---

## 1. Section 3 — All 20 Streams (`01–20`) Ownership & Status Matrix

| Stream | Stream Name | Owner Role | Primary Scope & Deliverables | Current Status |
|---|---|---|---|---|
| **01** | Program Control & Dependency Governance | Coordinator / Program Control | Master plan, dependency DAG, governance CI (`validate_governance.py --ci`) | `VERIFIED` |
| **02** | Core Engine Baseline (`0.2.0-dev`) | Core Engine Lead | `varta-core`, `varta-ir`, `varta-catalog`, `varta-query`, `varta-types`, `varta-vql`, `varta-sql` | `RELEASED_VERIFIED` (`v0.2.0-alpha.1`) |
| **03** | Storage, MVCC, SSI & Security | Storage & Security Lead | `varta-storage` (`VDBS` v2, WAL `fsync`, `XChaCha20-Poly1305`), `varta-txn` (`M15` SSI, `M14` CoW, `TD02`), `varta-security` | `RELEASED_VERIFIED` (`v0.2.0-alpha.1`) |
| **04** | `M16-A` Single-Group `raft-rs` Consensus | Consensus Lead | `varta-consensus` (`0ae07a9e46` + `acc8c6a3ce`), `9/9` ASan `50176984119`, `10/10` stateful invariants (`17.33s`) | `CONDITIONAL_GO` (`Independent Human Reviewer = PENDING`; `UBSan = NOT_RUN`) |
| **05** | Unified SQL Architecture & `OD-W5-02` Audit | SQL / IR Architect | Audit of `experimental_sql.rs` (`0a2f10e863`/`48cf11fcaf`) vs `varta-sql`/`varta-ir`/`varta-query`/`varta-txn` | `COMPLETE` (`WAVE6_UNIFIED_SQL_ARCHITECTURE.md`) |
| **06** | `EP02` / `SQLC08` Formal SQL:2023 Conformance | SQL Standards Lead | CTEs, Window Functions, Set Ops, Correlated Subqueries | `BLOCKED` (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`) |
| **07** | PostgreSQL Wire Protocol (`varta-pgwire-proto`) | Wire Protocol Lead (PG) | Simple/Extended Query, `psql` + `psycopg2` **PASS** (`50203597456`), `pg_catalog` minimal | `EXPERIMENTAL_PARTIAL` |
| **08** | MySQL Wire Protocol (`varta-mysqlwire-proto`) | Wire Protocol Lead (MySQL) | `mysql` CLI 8.4 **PASS** (`50203597456`); PHP `mysqli`/`PDO` **FAIL (exit 124)** on `mysqlnd` auth | `EXPERIMENTAL_PARTIAL` |
| **09** | Cache Protocol (`varta-cache-proto`) | Cache Protocol Lead | `redis-cli` + `python3-redis` **PASS** (`50203597456`); `RESP3` / PubSub out of scope | `EXPERIMENTAL_PARTIAL` |
| **10** | Migration Toolkit (`varta-migrate`) | Migration Lead | `8/8` synthetic migration tests **PASS**; live PG/MySQL E2E `NOT_RUN` | `EXPERIMENTAL_PARTIAL` |
| **11** | Isolated WordPress & Odoo Compatibility | Ecosystem Compatibility Lead | Isolated WP (MySQL/`mysqlnd`) & Odoo (PG/`psycopg2`) profiles & criteria | `COMPLETE` (`NOT_IMPLEMENTED` at app level) |
| **12** | Full Owner Decisions (`OD-EP03C-01..03`, `ADR-0025/26`, `EP03-B`) | Architecture / Owner Gate Lead | Complete decision packages + `EP03-B` PR #5 (`fbb4ed6`) pre-merge status | `COMPLETE` (`OWNER_DECISION_REQUIRED`) |
| **13** | VartaScript `EP03-B` Compiler/Runtime | VartaScript Lead | `varta-script` (`fbb4ed6` -> `phase-3-dev@0e6ab25`), `22+11` tests, `900s` ASan, `15m` soak | `IMPLEMENTED_NOT_RELEASED` (PR #5 unmerged) |
| **14** | VartaScript `EP03-C` (`VS-DB`) | VartaScript Integration Lead | Engine-bound VartaScript (`ADR-0022`) | `NOT_IMPLEMENTED` (gated on `OD-EP03C-01..03`) |
| **15** | `M16-B` Multi-Raft (`ADR-0025`) | Distributed Systems Lead | Sharded `RawNode` pool, Group `0`, `MRFT-01..14` spec | `NOT_IMPLEMENTED` (gated on `M16-A` + `ADR-0025`) |
| **16** | Enterprise Foundation (`ADR-0026`) | Enterprise Architecture Lead | `VartaLifecycle`, `VartaLicense`, `VartaShield`, `VartaVault`, `VartaSentinel`, `VartaKey`, Sovereign (`ENT-01..10`) | `NOT_IMPLEMENTED` (gated on `ADR-0026`) |
| **17** | Optimizer & Workload Farm (`varta-opt-proto`, `vartalab`) | Performance & Optimizer Lead | `13/13` opt tests (`3a78af8a7d`), `9/9` `vartalab` profiles (`S-10G..S-1T` = `NOT_RUN`) | `EXPERIMENTAL_VERIFIED` |
| **18** | Deployment & Observability (`varta-observability-proto`) | Ops & SRE Lead | `3/3` obs tests + `deploy/experimental/` (`docker` build `NOT_RUN`) | `EXPERIMENTAL_VERIFIED` |
| **19** | Pilot Migrations (`pi3 Digital Signage`, `beeb.ly`) | Pilot Delivery Lead | Conceptual migration plans only; source repos not authorized/accessed | `BLOCKED` |
| **20** | Portable Qual Runner, Evidence & Final Owner Review | Release & Evidence Governance Lead | `qual_runner.{sh,ps1}`, Remote CI reconciliation (`50203597456`), Wave 6 Final Review & Manifest | `COMPLETE` (`STOP_AT_WAVE6_GATE`) |

---

## 2. Section 14 — Exact 6-Label Capability Classification Matrix

Every capability below uses **strictly** one of the **6** normative Section 14 labels:
- `RELEASED_VERIFIED`
- `IMPLEMENTED_NOT_RELEASED`
- `EXPERIMENTAL_VERIFIED`
- `EXPERIMENTAL_PARTIAL`
- `NOT_IMPLEMENTED`
- `BLOCKED`

| Domain / Module | Capability | Section 14 Classification | Evidence & Gate Reference |
|---|---|---|---|
| **Core Engine (`0.2.0-dev`)** | `varta-core`, `varta-ir`, `varta-catalog`, `varta-query`, `varta-types`, `varta-vql` (v0.4), `varta-sql` (S1/S2) | `RELEASED_VERIFIED` | `v0.2.0-alpha.1` baseline (`KL-02 = TARGET_MET`) |
| **Storage, Txn & Security** | `varta-storage` (`VDBS` v2, WAL `fsync`, `XChaCha20-Poly1305`), `varta-txn` (MVCC + `M15` SSI + `M14` CoW + `TD02`), `varta-security` (RBAC, `RowFieldPolicy`, `ChainedAuditLog`, `CdcStore`) | `RELEASED_VERIFIED` | `v0.2.0-alpha.1` + `3600s` SSI soak |
| **VartaScript `EP03-B`** | `varta-script` compiler/runtime (`origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6`) | `IMPLEMENTED_NOT_RELEASED` | PR #5 (`22+11` tests, `900s` ASan, `15m` soak PASS; `OD-W5-03 = NOT_AUTHORIZED`, unmerged) |
| **Consensus (`M16-A`)** | `varta-consensus` single-group `raft-rs@b0ab5ee` (`0ae07a9e46` + `acc8c6a3ce`) | `EXPERIMENTAL_VERIFIED` | `41/41` tests, `9/9` ASan `50176984119`, `10/10` stateful invariants (`17.33s`), `3600s` soak (`Independent Human Reviewer = PENDING`; `UBSan = NOT_RUN`) |
| **Optimizer Proto** | `varta-opt-proto` (`engine_bridge.rs`) | `EXPERIMENTAL_VERIFIED` | `13/13` tests PASS on `3a78af8a7d` |
| **Workload Farm** | `vartalab` 9 profiles + `varta-engine-adapter` | `EXPERIMENTAL_VERIFIED` | `9/9` profiles PASS on `3a78af8a7d` (`S-10G..S-1T` = `NOT_RUN`) |
| **Ops & Deploy Proto** | `varta-observability-proto` + `deploy/experimental/` | `EXPERIMENTAL_VERIFIED` | `3/3` obs tests PASS on `3a78af8a7d` (`docker` build `NOT_RUN`) |
| **PostgreSQL Wire** | `varta-pgwire-proto` (`psql` + `psycopg2` PASS in `50203597456`; minimal `pg_catalog`) | `EXPERIMENTAL_PARTIAL` | Live `psql`/`psycopg2` basic PASS; Extended Query types & full `pg_catalog` pending `M17` |
| **MySQL Wire** | `varta-mysqlwire-proto` (`mysql` CLI 8.4 PASS in `50203597456`; PHP `mysqli`/`PDO` FAIL exit 124) | `EXPERIMENTAL_PARTIAL` | `mysqlnd` stalls on `caching_sha2_password` / `AuthMoreData` |
| **Redis Cache Wire** | `varta-cache-proto` (`redis-cli` + `python3-redis` PASS in `50203597456`) | `EXPERIMENTAL_PARTIAL` | Basic `PING`/`SET`/`GET`/`INCR`/`TTL` PASS; `RESP3` & Pub/Sub not implemented |
| **Experimental SQL Wrapper** | `experimental_sql.rs` (`OD-W5-02` on `48cf11fcaf`) | `EXPERIMENTAL_PARTIAL` | `wave5_advanced_sql_exp.rs` PASS (`0.91s`, `50203597456`); adapter wrapper only, not unified native IR |
| **Migration Toolkit** | `varta-migrate` (`8/8` synthetic tests) | `EXPERIMENTAL_PARTIAL` | Synthetic PASS; live PG/MySQL E2E `NOT_RUN` |
| **VartaScript `EP03-C`** | `VS-DB` engine-bound VartaScript (`ADR-0022`) | `NOT_IMPLEMENTED` | Gated on `EP03-B` merge + `OD-EP03C-01..03` |
| **Multi-Raft (`M16-B`)** | `ADR-0025` Sharded Multi-Raft (`MRFT-01..14`) | `NOT_IMPLEMENTED` | Gated on `M16-A` closure + `ADR-0025` approval |
| **Enterprise (`ADR-0026`)** | `VartaLifecycle`, `VartaLicense`, `VartaShield`, `VartaVault`, `VartaSentinel`, `VartaKey`, Sovereign (`ENT-01..10`) | `NOT_IMPLEMENTED` | Gated on `ADR-0026` approval |
| **Ecosystem Apps & Dialect Gaps** | Odoo, WordPress, `caching_sha2_password`, `RESP3`, Redis Pub/Sub, `COPY IN/OUT`, native `SAVEPOINT`, `ON CONFLICT DO UPDATE` | `NOT_IMPLEMENTED` | Explicitly out of current implemented scope |
| **Advanced SQL (`EP02`/`SQLC08`)** | Formal SQL:2023 conformance (`WITH RECURSIVE`, `WINDOW`/`OVER`, `MERGE`, `LATERAL`) | `BLOCKED` | `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` |
| **Pilot Migrations** | `pi3 Digital Signage` & `beeb.ly` live migrations | `BLOCKED` | Source repositories NOT authorized or accessed |
