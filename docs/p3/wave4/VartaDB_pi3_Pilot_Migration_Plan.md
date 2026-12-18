# VartaDB Pilot Migration Plan — pi3 Digital Signage

**Document ID:** `WAVE4-PILOT-PI3-001`  
**Date:** `2026-12-18`  
**Status:** `PROPOSED` / `BLOCKED` (Source Repository **NOT** Authorized or Accessed)  
**Harness Baseline:** `VartaLab::DigitalSignage` (`EXPERIMENTAL_VERIFIED` on synthetic workload)

---

## 1. Access & Scope Disclosure

> [!IMPORTANT]
> The `pi3 Digital Signage` source repository was **NOT** authorized or accessed during Wave 4. All schema, query, and cutover designs in this document are **conceptual pilot migration plans and isolated qualification harnesses** derived from the synthetic `VartaLab::DigitalSignage` profile. No production customer data or proprietary source code was inspected.

---

## 2. Conceptual Workload & Schema Mapping

- **Conceptual Domain Entities:** `devices`, `playlists`, `media_assets`, `schedules`, `device_heartbeats`, `playback_logs`.
- **Target VartaDB Profile:** Single-node `varta-server` (TLS 1.3 + `varta-security` RBAC + `VDBS` v2 AEAD) or `varta-pgwire-proto` once promoted.
- **Data Migration Path:** `varta-migrate` read-only snapshot import + SHA-256 row/schema parity check before cutover.

---

## 3. Isolated Pilot Phases & Exit Gates

| Phase | Activity | Precondition / Blocker |
|---|---|---|
| **P0: Authorization** | Owner grants explicit read-only access to `pi3` source repo & anonymized schema dump | **`BLOCKED`** (access not granted) |
| **P1: Schema & Query Audit** | Map actual SQL/ORM queries against `varta-sql` (S1/S2) and `varta-pgwire-proto` | Requires P0 |
| **P2: Shadow Replay** | Run `varta-migrate` + dual-read parity harness in isolated Remote CI | Requires P1 + Remote CI |
| **P3: Cutover Readiness** | Verify `RPO = 0`, backup/restore (`backup_restore_verify.sh`), and rollback SLA | Requires P2 + Stop Gate 5 |
