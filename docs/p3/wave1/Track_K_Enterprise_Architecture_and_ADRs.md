# Track K — Enterprise Services Architecture & ADRs

**Document ID:** `WAVE1-TRACK-K-001`  
**Status:** `PROPOSED` (Documentation-Only Architecture & Executable Test Designs — **NO production code authorized**)  
**Reconciles:** `/Users/daniel/DEV/VartaDB-wt-arch-m16b-enterprise/docs/p3/ENTERPRISE_ARCHITECTURE_CONTRACTS.md` (`ENT-ARCH-001`) and `ADR-0026` (proposed) across all 7 Enterprise Services.

---

## 1. Crate & Dependency Invariant

- `varta-types` (`ErrorCode`, `TenantId`, `SecurityDomain`) <- `varta-security` (`VartaShield`, `VartaLicense` offline Ed25519 verifier, MAC evaluator, `KeyHierarchy`/KMS trait, `ChainedAuditLog`) <- `varta-core` (composition root) <- `varta-server` / `varta-cli`.
- **Storage Format Neutrality:** `varta-storage` and `varta-txn` never perform license checks and never couple `VDBS` / WAL / MVCC formats to commercial tiers.
- **Safety:** `#![forbid(unsafe_code)]`; blocking KMS/HSM/WORM/disk calls run off Tokio reactor threads.

---

## 2. Service Architecture & ADR Index

| Service | Proposed ADR | Core Normative Contract | Key Failure / Guardrail |
|---|---|---|---|
| **VartaLifecycle** | `ADR-0026 §2` | Versioned `VDBS`/WAL headers (`ADR-0006`), guarded rolling upgrades (`FMC08`), `M14`-bounded PITR/retention, graceful drain (`M16-B`), cryptographic erasure via DEK/KEK zeroization. | Unknown format fails closed (`UnsupportedVersion`); no silent downgrade or premature audit/MVCC truncation. |
| **VartaLicense** | `ADR-0026 §4` | Offline Ed25519-signed manifest (`license_id`, `org`, `tier`, `enabled_features`, `limits`, `issued_at`, `expires_at`, `grace_until`, `signature`), zero phone-home. | **Strict Non-Destructive Expiration:** Expiry/tamper **never** deletes data, disables AEAD, or blocks reads/backups/PITR; only rejects new enterprise control-plane expansions (`LicenseExpired` / `EntitlementRequired`). |
| **VartaShield** | `ADR-0026 §3` | Unifies `SEC-01..12` & `FMC07`: TLS 1.3 / mTLS, Argon2id, OIDC JWT, deny-by-default RBAC, `RowFieldPolicy` masking, `VQL11` non-enumerating errors, SBOM/signed artifacts. | Any auth/policy ambiguity fails closed with `Forbidden("access denied")`. |
| **VartaVault** | `ADR-0026 §2` + `FMC08` | Isolated cyber-recovery / WORM backup vault (`backup != replication` per `ADR-0012`); separate backup keys (`SEC-06`); automated isolated-cluster restore drills. | Missing key or tampered backup fails closed (`CorruptData`); replication never substitutes for backup. |
| **VartaSentinel** | `ADR-0026 §3` + `FMC07` | External hash-anchoring of `ChainedAuditLog` (`ADR-0016`), real-time security/anomaly telemetry, secret redaction (`SEC-09`), SLO alerting. | Audit write/anchor failure fails closed per `ADR-0016`; secrets never emitted to logs/telemetry. |
| **VartaKey** | `ADR-0007` + `FMC07` | 2-tier KEK/DEK envelope (`XChaCha20-Poly1305`), pluggable external KMS/HSM (`PKCS#11`, KMIP, cloud KMS), dual-control key rotation & retirement. | KMS unavailability or dual-control violation fails closed; zeroized keys render retired blobs unrecoverable. |
| **Sovereign Enterprise** | `ADR-0026 §5` | Strict air-gap (zero outbound egress), offline PKI/CRL, offline `VartaLicense`, Mandatory Access Control (`SecurityDomain { domain_id, classification_level, compartments }`) dominance checks at bind/query/CDC. | No `read-up` / `write-down`; even `Admin` cannot bypass `SecurityDomain` without clearance + dual-control (`S07`/`FMC07`). |

---

## 3. Executable Test Designs (`ENT-01`..`ENT-08`, All `NOT_RUN` / Planned)

| Test ID | Service(s) | Executable Test Design | Pass Criterion |
|---|---|---|---|
| `ENT-01` | `VartaLicense` | Load expired/tampered/clock-skewed Ed25519 manifest; attempt (a) existing data `SELECT`/export/backup/PITR, and (b) adding new enterprise node/tenant. | (a) **100% succeeds** (AEAD intact); (b) fails closed (`LicenseExpired` / `EntitlementRequired`) + audited. |
| `ENT-02` | `Sovereign` | Run full server + query + TLS + license flow inside network-isolated sandbox (`iptables`/netns drop all egress). | Zero outbound DNS/HTTP/OCSP/telemetry attempts; all local operations succeed. |
| `ENT-03` | `Sovereign` (MAC) | `Admin` principal in `Domain_A` attempts `SELECT`/`UPDATE`/CDC on `Domain_B` (higher level or disjoint compartment). | Fails closed (`Forbidden("access denied")`) at `varta-ir` bind & `varta-query` execution; audited. |
| `ENT-04` | `VartaLifecycle` | Execute tenant offboarding & DEK/KEK zeroization; attempt raw `VDBS` segment & backup read for retired tenant. | Retired ciphertext unrecoverable (`CorruptData`/decryption failure); active tenants unaffected. |
| `ENT-05` | `VartaVault` | Corrupt 1 byte in WORM backup manifest/chunk; run isolated restore drill (`FMC08`). | Tampered backup fails closed (`CorruptData`); valid backup restores with SHA-256 parity. |
| `ENT-06` | `VartaKey` | Trigger KEK rotation under single-operator vs dual-control approval; simulate KMS timeout off-reactor. | Single-operator rejected; dual-control rotates cleanly; Tokio reactor remains responsive. |
| `ENT-07` | `VartaSentinel` | Tamper with middle entry of `ChainedAuditLog`; verify external anchor check + secret redaction across error paths. | Tamper detected deterministically; zero plaintext secrets/tokens in audit or telemetry. |
| `ENT-08` | `VartaShield` | Negative matrix: expired OIDC JWT, untrusted mTLS SAN, `VQL11` masked predicate inference, downgraded TLS 1.2. | All vectors fail closed with non-enumerating `Forbidden` / TLS handshake rejection. |

---

## 4. Track K Recommendation
**`GO`** for architecture contracts & executable test designs; **`CONDITIONAL_GO`** for implementation after owner approval of `ADR-0026` and `Independent Human Reviewer` assignment.
