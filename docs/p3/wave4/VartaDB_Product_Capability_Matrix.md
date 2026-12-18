# VartaDB Product Capability Matrix (Section 13 Taxonomy)

**Document ID:** `WAVE4-CAPABILITY-001`  
**Date:** `2026-12-18`  
**Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | **License:** `Apache-2.0` (preserved)

---

## 1. Normative Classification Labels (Section 13)

Every capability in this matrix uses strictly one of the **7** Section 13 labels:
- `RELEASED_VERIFIED`
- `IMPLEMENTED_NOT_RELEASED`
- `EXPERIMENTAL_VERIFIED`
- `EXPERIMENTAL_PARTIAL`
- `PROPOSED`
- `NOT_IMPLEMENTED`
- `BLOCKED`

---

## 2. Capability Classification Table

| Domain / Module | Capability | Section 13 Classification | Evidence / Gate Reference |
|---|---|---|---|
| **Core Engine (`0.2.0-dev`)** | `varta-core`, `varta-ir`, `varta-catalog`, `varta-query`, `varta-types`, `varta-vql` (v0.4), `varta-sql` (S1/S2) | `RELEASED_VERIFIED` | `v0.2.0-alpha.1` baseline (`KL-02 = TARGET_MET`) |
| **Storage & Security** | `varta-storage` (`VDBS` v2, WAL `fsync`, `XChaCha20-Poly1305`), `varta-txn` (MVCC + `M15` SSI + `M14` CoW + `TD02`), `varta-security` (RBAC, `RowFieldPolicy`, `ChainedAuditLog`, `CdcStore`) | `RELEASED_VERIFIED` | `v0.2.0-alpha.1` + `3600s` SSI soak |
| **VartaScript `EP03-B`** | `varta-script` compiler/runtime (`origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6`) | `IMPLEMENTED_NOT_RELEASED` | PR #5 (`22` + `11` tests, `900s` ASan PASS; awaiting Stop Gate 2 merge) |
| **Consensus (`M16-A`)** | `varta-consensus` single-group `raft-rs@b0ab5ee` (`0ae07a9e46`) | `EXPERIMENTAL_VERIFIED` | `41/41` tests, `9/9` ASan `50176984119`, `3600s` soak (`Independent Human Reviewer = PENDING`) |
| **Optimizer Proto** | `varta-opt-proto` (`engine_bridge.rs`) | `EXPERIMENTAL_VERIFIED` | `13/13` tests PASS on `3a78af8a7d` |
| **Workload Farm** | `vartalab` 9 profiles + `varta-engine-adapter` | `EXPERIMENTAL_VERIFIED` | `9/9` profiles PASS on `3a78af8a7d` (`S-10G..S-1T` = `NOT_RUN`) |
| **Ops & Deploy Proto** | `varta-observability-proto` + `deploy/experimental/` | `EXPERIMENTAL_VERIFIED` | `3/3` obs tests PASS on `3a78af8a7d` (`docker` build `NOT_RUN`) |
| **Wire Protocols** | `varta-pgwire-proto` (`11/11`), `varta-mysqlwire-proto` (`10/10`), `varta-cache-proto` (`10/10`) | `EXPERIMENTAL_PARTIAL` | Proto unit/bridge PASS; live `psql`/`mysql`/`redis-cli` E2E `NOT_RUN` |
| **Migration Toolkit** | `varta-migrate` (`8/8` synthetic tests) | `EXPERIMENTAL_PARTIAL` | Synthetic PASS; live PG/MySQL E2E `NOT_RUN` |
| **VartaScript `EP03-C`** | `VS-DB` engine-bound VartaScript (`ADR-0022`) | `PROPOSED` | Stopped at `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE` |
| **Multi-Raft (`M16-B`)** | `ADR-0025` Sharded Multi-Raft (`MRFT-01..14`) | `PROPOSED` | Gated on `M16-A` closure & `ADR-0025` approval |
| **Enterprise (`ADR-0026`)** | `VartaLifecycle`, `VartaLicense`, `VartaShield`, `VartaVault`, `VartaSentinel`, `VartaKey`, Sovereign | `PROPOSED` | Stopped at `VARTADB_ENTERPRISE_EXPANSION_ARCHITECTURE_REVIEW_GATE` |
| **Advanced SQL (`EP02`/`SQLC08`)** | CTEs, Window Functions, Set Ops, Correlated Subqueries | `BLOCKED` | `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` |
| **Pilot Migrations** | `pi3 Digital Signage` & `beeb.ly` live migrations | `BLOCKED` | Source repositories NOT authorized or accessed |
| **Ecosystem Apps & Gaps** | Odoo, WordPress, `caching_sha2_password`, `RESP3`, Redis Pub/Sub, `COPY IN/OUT`, `SAVEPOINT` | `NOT_IMPLEMENTED` | Explicitly out of current implemented scope |
