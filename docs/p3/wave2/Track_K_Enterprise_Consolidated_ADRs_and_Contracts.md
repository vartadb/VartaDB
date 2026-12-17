# Track K — Enterprise Services Consolidated ADRs, Contracts & Test Plans

**Document ID:** `WAVE2-TRACK-K-001`  
**Status:** `PROPOSED_ARCHITECTURE_COMPLETE` (**NO production Rust code authorized**; `ADR-0026` awaiting owner approval)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | `#![forbid(unsafe_code)]`

---

## 1. Consolidated ADR & Dependency Architecture (`ADR-0026` Package)

### 1.1 Dependency Ordering & Crate Boundaries
```text
varta-types (ErrorCode, TenantId, SecurityDomain, LicenseTier)
  └── varta-security (VartaShield, VartaLicense, VartaKey/KMS, VartaSentinel, MAC)
        └── varta-core (Composition root: authorize_ir_and_acquire_tenant, VartaLifecycle, VartaVault)
              └── varta-server / varta-cli (Admin control-plane endpoints & Sovereign air-gap mode)
```
- **Hard Invariant:** `varta-storage` (`VDBS` v2, WAL, AEAD) and `varta-txn` (MVCC, SSI, `M14` branches) **NEVER** import `VartaLicense` or alter on-disk formats by edition.
- **Async Invariant:** Blocking KMS/HSM (`PKCS#11`, KMIP), WORM storage, and external audit-anchor I/O **MUST** execute on bounded `spawn_blocking` / dedicated I/O pools off Tokio reactor threads.

### 1.2 Shared Services Matrix

| Service | Proposed ADR | Normative Contract & API Boundary | Threat Model & Fail-Closed Invariant |
|---|---|---|---|
| **VartaLifecycle** | `ADR-0026 §2` | Versioned `VDBS`/WAL headers (`ADR-0006`), guarded rolling upgrades (`FMC08`), `M14`-bounded PITR/retention, graceful node drain (`M16-B`), cryptographic tenant erasure (DEK/KEK zeroization). | Unknown format fails closed (`UnsupportedVersion`); no silent downgrade; never truncates active `M14`/MVCC/audit chains. |
| **VartaLicense** | `ADR-0026 §4` | Offline Ed25519-signed JSON/CBOR manifest (`license_id`, `org`, `tier`, `enabled_features`, `limits`, `issued_at`, `expires_at`, `grace_until`, `signature`), **zero phone-home**. | **Strict Non-Destructive Expiration:** Expiry/tamper **NEVER** deletes data, disables AEAD, or blocks reads, exports, backups, or PITR. Only new enterprise control-plane expansions fail closed (`LicenseExpired` / `EntitlementRequired`). |
| **VartaShield** | `ADR-0026 §3` | Unifies `SEC-01..12` & `FMC07`: TLS 1.3 / mTLS (`rustls`), Argon2id, OIDC/JWT federation, deny-by-default RBAC, `RowFieldPolicy` masking, `VQL11` non-enumerating errors, SBOM/signed release artifacts. | Any auth, token, or policy ambiguity fails closed with `Forbidden("access denied")`; TLS < 1.3 rejected. |
| **VartaVault** | `ADR-0026 §2` + `FMC08` | Isolated WORM cyber-recovery backup vault (`backup != replication` per `ADR-0012`), separate backup encryption keys (`SEC-06`), automated isolated-cluster restore verification drills. | Missing backup key or 1-byte manifest/chunk tamper fails closed (`CorruptData`); replication never substitutes for backup. |
| **VartaSentinel** | `ADR-0026 §3` + `FMC07` | External hash-anchoring of `ChainedAuditLog` (`ADR-0016`), real-time security/anomaly telemetry, mandatory secret redaction (`SEC-09`), SLO alerting. | Audit write/anchor failure fails closed per `ADR-0016`; zero plaintext credentials/keys/tokens in logs or telemetry. |
| **VartaKey** | `ADR-0007` + `FMC07` | 2-tier KEK/DEK envelope (`XChaCha20-Poly1305`), pluggable external KMS/HSM (`KmsProvider` trait for `PKCS#11`, KMIP, cloud KMS), dual-control key rotation & retirement. | KMS unavailability or single-operator rotation fails closed; zeroized keys render retired ciphertext permanently unrecoverable. |
| **Sovereign Enterprise** | `ADR-0026 §5` | Strict air-gap (zero outbound egress), offline PKI/CRL, offline `VartaLicense`, Mandatory Access Control (`SecurityDomain { domain_id, classification_level, compartments }`) dominance checks at bind/query/CDC. | No `read-up` / `write-down`; even `Admin` cannot cross `SecurityDomain` without explicit clearance + dual-control (`S07`/`FMC07`). |

---

## 2. API Contracts (Proposed Control-Plane Surface)

```rust
// Proposed traits in varta-security (NO production code added in Wave 2)
pub trait LicenseVerifier: Send + Sync {
    fn verify_manifest(&self, now_utc: i64) -> Result<EntitlementSet, VartaError>;
    // Invariant: storage/query read/backup/PITR paths NEVER call check_expansion_allowed()
    fn check_expansion_allowed(&self, capability: EnterpriseCapability) -> Result<(), VartaError>;
}

pub trait KmsProvider: Send + Sync {
    fn wrap_dek(&self, kek_id: &str, dek: &[u8; 32]) -> Result<Vec<u8>, VartaError>;
    fn unwrap_dek(&self, kek_id: &str, wrapped: &[u8]) -> Result<[u8; 32], VartaError>;
    fn rotate_kek(&self, kek_id: &str, dual_control_approvals: &[ApprovalProof; 2]) -> Result<String, VartaError>;
}

pub trait SecurityDomainEvaluator: Send + Sync {
    fn check_dominance(&self, subject: &SecurityDomain, object: &SecurityDomain, op: AccessOp) -> Result<(), VartaError>;
}
```

---

## 3. Executable Test-First Plans (`ENT-01`..`ENT-10`, All `NOT_RUN` / Planned)

| Test ID | Service(s) | Executable Scenario | Expected Pass Criterion (`NOT_RUN`) |
|---|---|---|---|
| `ENT-01` | `VartaLicense` | Load expired, revoked, or tampered Ed25519 manifest; run (a) `SELECT`, export, backup, PITR; (b) add enterprise node/tenant. | (a) **100% succeeds** (AEAD intact); (b) fails closed (`LicenseExpired`/`EntitlementRequired`) + audited. |
| `ENT-02` | `Sovereign` | Run full server, TLS, license check, and queries inside network-isolated sandbox (`iptables`/netns drop all egress). | Zero outbound DNS/HTTP/OCSP/telemetry attempts; all local operations succeed. |
| `ENT-03` | `Sovereign` (MAC) | `Admin` in `Domain_A` attempts `SELECT`/`UPDATE`/CDC on `Domain_B` (higher classification or disjoint compartment). | Fails closed (`Forbidden("access denied")`) at `varta-ir` bind & `varta-query` execution; audited. |
| `ENT-04` | `VartaLifecycle` | Execute tenant offboarding + DEK/KEK zeroization; attempt raw `VDBS` segment & backup read for retired tenant. | Retired ciphertext unrecoverable (`CorruptData`/decrypt error); active tenants unaffected. |
| `ENT-05` | `VartaVault` | Flip 1 bit in WORM backup manifest/chunk; run isolated restore drill (`FMC08`). | Tampered backup fails closed (`CorruptData`); valid backup restores with exact SHA-256 parity. |
| `ENT-06` | `VartaKey` | Attempt KEK rotation with 1 operator vs 2 operators (`dual_control`); simulate 5s KMS hang. | Single-operator rejected; dual-control succeeds; Tokio reactor stays responsive (`spawn_blocking`). |
| `ENT-07` | `VartaSentinel` | Tamper middle record of `ChainedAuditLog`; verify external anchor check + secret redaction across error paths. | Tamper detected deterministically; zero plaintext secrets/tokens in audit or telemetry. |
| `ENT-08` | `VartaShield` | Negative matrix: expired OIDC JWT, untrusted mTLS SAN, `VQL11` masked predicate inference, TLS 1.2 downgrade. | All vectors fail closed with non-enumerating `Forbidden` / TLS handshake rejection. |
| `ENT-09` | `VartaLifecycle` | Attempt rolling upgrade from `VDBS` v2 to unsupported future `v99` header, and attempt silent downgrade. | Both fail closed with `ErrorCode::UnsupportedVersion`; zero metadata corruption. |
| `ENT-10` | `VartaLicense` + `VartaVault` | Expire enterprise license **first**, then execute `VartaVault` restore + `SELECT` export of all tenant data. | Full restore & data export succeed 100% (proves non-destructive expiration & zero lock-in). |

---

## 4. Track K Recommendation
**`GO`** for `ADR-0026` consolidated architecture & test-first plans; **`CONDITIONAL_GO`** for implementation after owner approval of `ADR-0026` and assignment of `Independent Human Reviewer` (`PENDING`).
