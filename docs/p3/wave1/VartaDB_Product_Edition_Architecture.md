# VartaDB Product Edition Architecture (Track M — Open-Core Proposal)

**Document ID:** `WAVE1-TRACK-M-001`  
**Status:** `PROPOSED_NON_DESTRUCTIVE` (**NO license changes or feature gates applied**)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` (`Apache-2.0`)

> [!IMPORTANT]
> **Non-Destructive Licensing Invariant:**
> 1. All existing workspace crates (`Apache-2.0`) and `docs/plan/VartaDB_PRD_V6.md` remain **100% untouched**.
> 2. **Strict Non-Destructive Expiration Invariant (`VartaLicense`):** Expired, missing, or revoked enterprise entitlements **NEVER** delete or corrupt data, **NEVER** disable AEAD at-rest encryption, **NEVER** lock out reads or data exports, and **NEVER** block backup, restore, or PITR (`FMC08`). Only **new** enterprise-only control-plane expansions (e.g., adding nodes beyond base quota, enabling enterprise-only services) fail closed with `ErrorCode::LicenseExpired` / `EntitlementRequired` and a `ChainedAuditLog` entry.
> 3. **Storage Format Neutrality:** `VDBS` segments, WAL, and MVCC/SSI formats are completely independent of commercial license tiers.

---

## 1. Three-Tier Open-Core Architecture

```text
+-------------------------------------------------------------------+
| 3. ENTERPRISE SERVICES (Commercial / Sovereign Proposed)          |
|  VartaLifecycle | VartaLicense | VartaShield | VartaVault         |
|  VartaSentinel  | VartaKey     | Adv. Cluster Mgmt | Sovereign    |
+-------------------------------------------------------------------+
| 2. HYBRID PRODUCTS (OSS Core + Enterprise Packs / Hosted)         |
|  VartaDB-Studio | VartaCache | VartaMigrate | VARF                |
+-------------------------------------------------------------------+
| 1. OPEN-SOURCE FOUNDATION (Apache-2.0, Single Engine Core)        |
|  varta-types, varta-catalog, varta-storage, varta-txn, varta-ir,  |
|  varta-vql, varta-sql, varta-query, varta-security (core),        |
|  varta-core, varta-protocol, varta-server, varta-client, varta-cli|
|  varta-script (EP03), varta-pgwire (M17), varta-consensus (M16-A) |
+-------------------------------------------------------------------+
```

---

## 2. Tier Definitions

### Tier 1: Open-Source Foundation (`Apache-2.0`)
The complete, production-capable transactional database engine:
- **Core Engine & Storage:** `varta-core`, `varta-storage` (`VDBS` v2 encrypted segments, `GroupCommitter`, `HybridBlockCache`, WAL, PITR), `varta-txn` (MVCC + `M15` SSI + `M14` temporal/CoW branches).
- **Languages & Shared IR:** `varta-ir` (single semantic binder), `varta-vql` (VartaQL v0.4), `varta-sql` (SQL S1/S2 + planned `SQLC08`), `varta-query` (planner & `EncryptedSpillSorter`), `varta-script` (`EP03-A/B/C` core).
- **Security Core:** `varta-security` core RBAC (`SEC-03`), TLS 1.3 / mTLS, `XChaCha20-Poly1305` AEAD, `RowFieldPolicy` masking, `ChainedAuditLog` (`ADR-0016`), `CdcStore` (`ADR-0017`).
- **Connectivity & Single-Cluster Consensus:** `varta-protocol`, `varta-server`, `varta-client`, `varta-cli`, `varta-pgwire` (planned `M17`), `varta-mysqlwire` (planned), `varta-consensus` (`M16-A` Raft-rs single-group foundation), and core SDKs (`VartaDB-Connector`).

### Tier 2: Hybrid Products (OSS Core + Enterprise Extensions)
| Product | Open-Source Scope (`Apache-2.0`) | Enterprise / Managed Extension (Proposed) |
|---|---|---|
| **VartaDB-Studio** | Core schema explorer, VartaQL/SQL query builder, local connection manager | Multi-cluster observability, `VartaSentinel` dashboards, `VartaRules`/`VartaUndo` governance UI, SSO/RBAC admin |
| **VartaCache** (`Track H`) | Standalone `RESP2`/`RESP3` ephemeral bounded-memory cache (`varta-cache`) | Multi-tenant QoS quotas, fleet warm-standby orchestration, enterprise telemetry |
| **VartaMigrate** (`Track I`) | CLI discovery, compatibility report, dry-run, keyset resumable import, SHA-256 verify | Parallel multi-shard cutover orchestration, continuous CDC live-sync cutover, audit-signed migration attestation |
| **VARF** (`Track J`) | Open validation & benchmark harness (`tools/varf`, `S-1G` / `YCSB` / correctness suites) | Automated multi-node chaos/fault-injection suites (`MRFT-01..07`), `10 GB–1 PB` cloud runner packs, compliance evidence bundles |

### Tier 3: Enterprise Services (Commercial / Sovereign Proposed — `Track K`)
1. **VartaLifecycle:** Automated rolling upgrades (`FMC08`), scheduled/verified backup & PITR orchestration, retention/compaction governance, and cryptographic tenant erasure.
2. **VartaLicense:** Offline Ed25519-signed entitlement manifest verifier with zero phone-home and strict non-destructive expiration.
3. **VartaShield:** Unified enterprise defense-in-depth (`SEC-01..12`, `FMC07`), OIDC/SSO federation, advanced dynamic masking, and supply-chain attestation (SBOM/cosign).
4. **VartaVault:** Immutable WORM / cyber-recovery backup vault (`backup != replication`), air-gapped restore verification, and isolated `FMC08` recovery drills.
5. **VartaSentinel:** Real-time security & anomaly observability, tamper-evident `ChainedAuditLog` external hash-anchoring, and SLO/latency alerting.
6. **VartaKey:** Enterprise 2-tier KEK/DEK custody with external KMS/HSM (`PKCS#11`, KMIP, AWS/GCP/Azure KMS) and dual-control key rotation/zeroization.
7. **Advanced Cluster Management:** `M16-B` Multi-Raft (`10s–1,000s` groups), `2/2/1` (`ADR-0012`) multi-site placement, graceful node drain, and automated quorum rebalancing.
8. **Sovereign Enterprise:** Strict air-gap operation (zero egress), Mandatory Access Control (`SecurityDomain` dominance/compartments), offline PKI/CRL, and sovereign multi-site key custody.

---

## 3. Architectural Separation Invariant

- **Crate Isolation:** Enterprise entitlement checks live in `varta-security` / `varta-core` control-plane composition roots — **never** inside `varta-storage`, `varta-txn`, `varta-ir`, or `varta-query`.
- **No Lock-In:** Any user running Community (`Apache-2.0`) can read, query, back up, and export all data created under Enterprise without proprietary format conversion.
