# VartaDB Pilot Migration Plan — beeb.ly

**Document ID:** `WAVE4-PILOT-BEEBLY-001`  
**Date:** `2026-12-18`  
**Status:** `PROPOSED` / `BLOCKED` (Source Repository **NOT** Authorized or Accessed)  
**Harness Baseline:** `VartaLab::GoRestApi` + `VartaLab::RedisCache` (`EXPERIMENTAL_VERIFIED` on synthetic workloads)

---

## 1. Access & Scope Disclosure

> [!IMPORTANT]
> The `beeb.ly` source repository was **NOT** authorized or accessed during Wave 4. This document defines a **conceptual pilot migration plan and isolated qualification harness** only. No proprietary code, credentials, or production datasets were accessed.

---

## 2. Conceptual Workload & Dual-Store Mapping

- **Conceptual OLTP Store:** Short-link mappings, tenant/user accounts, click-event counters, custom domains (`varta-core` via `varta-pgwire-proto` or native VartaDB SDK).
- **Conceptual Cache Tier:** Hot slug redirect cache & rate-limit counters (`VartaCache` / `varta-cache-proto` RESP2, strictly decoupled from DB WAL/storage).
- **Data Migration Path:** `varta-migrate` read-only import with SHA-256 verification and fail-closed rollback.

---

## 3. Isolated Pilot Phases & Exit Gates

| Phase | Activity | Precondition / Blocker |
|---|---|---|
| **P0: Authorization** | Owner grants explicit read-only access to `beeb.ly` source repo & schema | **`BLOCKED`** (access not granted) |
| **P1: Query & Cache Audit** | Verify Go/REST driver parity, RESP2 commands, and any missing SQL/Redis features | Requires P0 |
| **P2: Remote CI Shadow Test** | Execute `varta-migrate` + `wave4-real-client-qual.yml` redirect/cache soak | Requires P1 + Remote CI |
| **P3: Cutover Readiness** | Validate backup/restore, TLS 1.3, and rollback procedure | Requires P2 + Stop Gate 5 |
