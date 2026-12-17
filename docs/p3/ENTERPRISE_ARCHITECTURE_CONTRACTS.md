# Enterprise Architecture Contracts — `VartaLifecycle`, `VartaShield`, `VartaLicense` & `Sovereign Enterprise`

**Document:** `ENT-ARCH-001`  
**Status:** `PROPOSED` (Documentation-Only Contracts — **NO production code authorized**)  
**Date:** 2026-12-17  
**Governing ADR:** [ADR-0026: Enterprise Architecture](../adr/0026-enterprise-lifecycle-shield-license-sovereign.md)  
**Related Specifications:**
- [ADR-0005: Encryption](../adr/0005-encryption.md), [ADR-0006: Disk Segments v2 & Migration](../adr/0006-disk-segments-v2-and-migration.md), [ADR-0007: Enterprise Security & Tenancy](../adr/0007-enterprise-security-and-tenancy.md)
- [ADR-0012: FMC Shared-Nothing Consensus Topology](../adr/0012-fmc-shared-nothing-consensus-topology.md)
- [ADR-0016: Durable Bounded Chained Audit Log](../adr/0016-durable-bounded-chained-audit-log.md)
- [VartaDB_PRD_V4.md §10B](../plan/VartaDB_PRD_V4.md) (`FMC07`, `FMC08`)

> [!IMPORTANT]
> **Preserved Baseline Governance:** `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`, `#![forbid(unsafe_code)]`.

---

## 1. Crate & Dependency Boundaries

```text
varta-types        (ErrorCode, TenantId, SecurityDomain/Label primitives, Value)
   ▲
   ├── varta-security   (VartaShield, VartaLicense offline Ed25519 verifier, MAC evaluator,
   │                     KeyHierarchy/KMS trait, ChainedAuditLog)
   ▲
   └── varta-core       (Composition root: enforces Lifecycle, Shield, License & MAC
                         across varta-storage, varta-txn, varta-query, varta-catalog)
          ▲
          └── varta-server / varta-cli
```

- **Hard Invariant:** `varta-storage` and `varta-txn` never perform online license/network checks and never couple on-disk segment formats (`VDBS`) to commercial license tiers.
- **No `unsafe`:** `#![forbid(unsafe_code)]` across all crates; blocking KMS/HSM/disk calls run off Tokio reactor threads.

---

## 2. `VartaLifecycle` Contract

Covers the full operational & data lifecycle from bootstrap to decommission:

| Phase | Normative Contract | Failure / Guardrail |
|---|---|---|
| **Bootstrap & Upgrade** | Versioned `VDBS`/WAL/checkpoint headers (`ADR-0006`); guarded rolling upgrades (`FMC08`) | Unknown/incompatible format version fails closed (`UnsupportedVersion`); no silent downgrade. |
| **Backup, PITR & Restore** | `backup != replication` (`ADR-0012`, `FMC08`); separate backup keys (`SEC-06`); PITR bounded by `M14` `min_retained_seq` | Missing key or tampered backup fails closed (`CorruptData`); periodic isolated-cluster restore verification. |
| **Retention & Compaction** | `M14` `min_retained_seq`, `ADR-0016` audit retention/anchoring, `ADR-0017` CDC retention | Never silently truncate retained audit chain or in-use MVCC/Raft history. |
| **Decommission & Erasure** | Graceful node drain (`M16-B`), tenant offboarding, cryptographic erasure via DEK/KEK retirement & zeroization (`ADR-0007`) | Zeroized keys render retired tenant/backup blobs unrecoverable; action recorded in `ChainedAuditLog`. |

---

## 3. `VartaShield` Contract

Unifies `SEC-01..12` and `FMC07` as a fail-closed, defense-in-depth security plane:

1. **Transport & Identity:** TLS 1.3 default, mTLS peer/client verification (`rustls` + `WebPkiClientVerifier`), Argon2id owner bootstrap, OIDC JWT verification (`ADR-0007`).
2. **Authorization & Masking:** Deny-by-default RBAC (`SEC-03`), tenant isolation, `RowFieldPolicy` row filtering & dynamic masking, and `VQL11` non-enumerating `FORBIDDEN "access denied"` responses.
3. **Cryptography & Key Custody:** `XChaCha20-Poly1305` AEAD at-rest encryption (`ADR-0005`), 2-tier KEK/DEK envelope (`ADR-0007`), and pluggable external KMS/HSM provider boundary (`FMC07`) with dual-control key operations.
4. **Tamper-Evident Audit & Supply Chain:** `ChainedAuditLog` (`ADR-0016`) with optional external hash-anchoring (`FMC07`), secret redaction (`SEC-09`), SBOM, `cargo-deny`, `cargo-audit`, and signed release artifacts (`SEC-10`).

---

## 4. `VartaLicense` Contract (Non-Destructive Entitlements)

1. **Offline Signed Manifest:**
   - Verified locally using an embedded/configured Ed25519 public key (no network/phone-home).
   - Fields: `license_id`, `org`, `tier`, `enabled_features`, `limits { max_nodes, max_tenants, max_vcores }`, `issued_at`, `expires_at`, `grace_until`, `signature`.
2. **Strict Non-Destructive Expiration Invariant:**
   - On expiration (after `grace_until`):
     - **PROHIBITED:** Deleting or corrupting data, disabling AEAD encryption, locking out reads/exports of existing data, or blocking backup/restore/PITR (`FMC08`).
     - **PERMITTED:** Rejecting **new** enterprise-only control-plane expansions (e.g., joining additional nodes beyond base tier, enabling new enterprise-only features, creating new tenants beyond base quota) with `ErrorCode::LicenseExpired` / `ErrorCode::EntitlementRequired` and recording a `ChainedAuditLog` event.
3. **Tamper Handling:** Invalid signature or clock-rollback anomaly fails closed on enterprise feature activation (never affecting data durability or read/backup access).

---

## 5. `Sovereign Enterprise` Contract (Air-Gap, MAC & Security Domains)

1. **Air-Gapped Operation:**
   - Zero runtime outbound network calls (no telemetry, no online license check, no mandatory cloud KMS/OIDC).
   - Supports offline PKI root CA bundles, local CRLs, offline signed `VartaLicense` manifests, and local HSM/PKCS#11/KMIP adapters.
2. **Mandatory Access Control (MAC) & Security Domains:**
   - Optional `SecurityDomain` (`domain_id`, `classification_level`, `compartments`) attached to principals, sessions, collections/shards, and audit records.
   - Enforced at query bind (`varta-ir`), execution (`varta-query`), and replication/CDC boundaries **in addition to** RBAC (`SEC-03`) and `tenant_id` isolation:
     - Dominance/compartment rule: principal clearance must dominate target `SecurityDomain` for read/write; no cross-domain flow (`write-down` / `read-up` prohibited).
     - Even `Admin` principals cannot bypass domain boundaries without explicit domain clearance and dual-control audit (`S07` / `FMC07`).
3. **Multi-Site Key & Recovery Sovereignty:**
   - Supports independent site/domain key custody across `2/2/1` (`ADR-0012`) and isolated cyber-recovery vault (`FMC08`).

---

## 6. Qualification & Gate Requirements (Before Any Implementation)

- **Negative & Chaos Tests:** Expired/tampered license non-destructive read/backup/restore verification; air-gap zero-egress verification; MAC cross-domain & privileged-admin bypass refusal; cryptographic erasure verification; `VartaShield` negative auth/tamper matrix.
- **Governance:** Requires owner approval of `ADR-0026` and milestone-specific implementation ADRs before any Rust crate changes are authorized.
