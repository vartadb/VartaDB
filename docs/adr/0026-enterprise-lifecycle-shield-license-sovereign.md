# ADR-0026: Enterprise Architecture — VartaLifecycle, VartaShield, VartaLicense & Sovereign Enterprise (Proposal)

- **Status:** `PROPOSED` (`PLAN_AND_DRAFT` — documentation-only; **NO production code authorized**)
- **Date:** 2026-12-17
- **Deciders:** VartaDB Architecture & Owner Review (requires owner approval and milestone-specific implementation ADRs before coding)
- **Linked Specifications:**
  - [ENTERPRISE_ARCHITECTURE_CONTRACTS.md](../p3/ENTERPRISE_ARCHITECTURE_CONTRACTS.md) (detailed contracts, failure modes, and crate boundaries)
  - [ADR-0005: Encryption](0005-encryption.md), [ADR-0006: Disk Segments v2 & Migration](0006-disk-segments-v2-and-migration.md), [ADR-0007: Enterprise Security & Tenancy](0007-enterprise-security-and-tenancy.md)
  - [ADR-0012: FMC Shared-Nothing Consensus Topology](0012-fmc-shared-nothing-consensus-topology.md)
  - [ADR-0016: Durable Bounded Chained Audit Log](0016-durable-bounded-chained-audit-log.md)
- **Preserved Governance:** `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`.

---

## 1. Context & Problem Statement

As VartaDB progresses through Phase 3 (`M14`/`M15`/`TD02`/`TD03`/`M16`/`FMC01–10`), enterprise and regulated deployments require cohesive, non-conflicting architectural contracts across four cross-cutting pillars:
1. **`VartaLifecycle`** — upgrades, backup/PITR/restore, retention/compaction, and cryptographic decommission;
2. **`VartaShield`** — defense-in-depth security (`SEC-01..12`, `FMC07`);
3. **`VartaLicense`** — offline-verifiable, **non-destructive** commercial entitlement gating; and
4. **`Sovereign Enterprise`** — air-gapped operation, Mandatory Access Control (`MAC`) / security domains, and customer-controlled cryptographic custody.

Without explicit contracts, licensing or security controls could accidentally couple to storage formats, require internet connectivity, or violate durability/availability invariants on expiration.

---

## 2. Proposed Architecture Decisions

### 2.1 `VartaLifecycle` — Fail-Closed Format & Recovery Governance
- Preserve explicit versioned format headers and fail-closed `UnsupportedVersion` checks (`ADR-0006`).
- Enforce `backup != replication` (`ADR-0012`, `FMC08`): immutable, independently keyed backups with verified restore drills and PITR bounded by `M14` `min_retained_seq` and `ADR-0016`/`ADR-0017` retention anchors.
- Tenant/node cryptographic erasure retires and zeroizes DEKs/KEKs (`KeyHierarchy::rotate_kek`, `ADR-0007`) with chained audit logging.

### 2.2 `VartaShield` — Unified Defense-in-Depth Plane
- Consolidate `SEC-01..12` and `FMC07` enforcement at `varta-security` + `varta-core`:
  - TLS 1.3 / mTLS (`rustls` + `WebPkiClientVerifier`), Argon2id / OIDC, deny-by-default RBAC, `RowFieldPolicy` masking, `VQL11` non-enumerating errors;
  - `XChaCha20-Poly1305` AEAD with external KMS/HSM key-provider boundary;
  - Dual-control / separation of duties (`S07`, `TD03`) and tamper-evident `ChainedAuditLog` (`ADR-0016`) with external anchoring.

### 2.3 `VartaLicense` — Offline Signed Entitlements & Non-Destructive Expiration
- Licenses are **offline-verifiable Ed25519-signed manifests** (no phone-home or online license server required).
- **Non-Destructive Expiration Invariant (Mandatory):**
  - Expiration (post-grace) **MUST NEVER** delete data, corrupt segments, disable at-rest encryption, block reads/exports of existing data, or block backup/restore (`FMC08`).
  - Expiration **ONLY** gates **new** enterprise-tier control-plane expansions (e.g., scaling beyond base node/tenant/feature entitlements) with explicit `ErrorCode::LicenseExpired` / `EntitlementRequired` and `ChainedAuditLog` entries.

### 2.4 `Sovereign Enterprise` — Air-Gap, MAC & Security Domains
- **Air-Gap First:** Zero outbound network dependencies at runtime; local PKI/CRL bundles, offline signed licenses, and local HSM/KMS adapters.
- **Mandatory Access Control (MAC) / Security Domains:** Optional `SecurityDomain` / classification labels and compartment clearances enforced alongside discretionary RBAC (`SEC-03`) and tenant isolation (`ADR-0007`). Even `Admin` principals cannot bridge security domains without explicit domain clearance and dual-control audit.
- **Key Custody:** Customer-held root keys (`FMC07`) with strict separation between operational nodes and cyber-recovery vault (`FMC08`).

### 2.5 Acyclic Crate & Governance Boundaries
- Policy traits, offline license verifier, MAC label evaluator, and audit chaining live in `varta-security` (depending only on `varta-types`); enforcement composition lives in `varta-core` / `varta-server` / `varta-cli`.
- `#![forbid(unsafe_code)]` remains enforced across all first-party crates; no Tokio reactor blocking.

---

## 3. Consequences & Prerequisites

1. **No Code Authorized Yet:** This ADR establishes architectural contracts only; implementation requires per-milestone owner approval and dedicated feature ADRs where storage/wire formats change.
2. **Commercial & License Neutrality:** Preserves existing repository `Apache-2.0` license files and governance (`AGENTS.md`); commercial packaging/entitlements remain owner-controlled.
