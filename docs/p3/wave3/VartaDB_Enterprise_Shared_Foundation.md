# Track N — Enterprise Shared Foundation (`ADR-0026` & `ENT-01..10`)

**Document ID:** `WAVE3-TRACK-N-001`  
**Status:** `AT_VARTADB_ENTERPRISE_EXPANSION_ARCHITECTURE_REVIEW_GATE` (`CONDITIONAL_GO` — **NO enterprise Rust code implemented**)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | `#![forbid(unsafe_code)]`  
**Governance:** `Independent Human Reviewer = PENDING` | `Apache-2.0` core preserved

---

## 1. `ADR-0026` Shared Foundation & Non-Negotiable Boundaries

1. **Acyclic Dependency Hierarchy:** `varta-types` (`ErrorCode`, `TenantId`, `SecurityDomain`, `LicenseTier`) -> `varta-security` (`VartaShield`, `VartaLicense`, `VartaKey`, `VartaSentinel`, MAC) -> `varta-core` (`authorize_ir_and_acquire_tenant`, `VartaLifecycle`, `VartaVault`) -> `varta-server` / `varta-cli`.
2. **Storage/Txn Independence:** `varta-storage` (`VDBS` v2, WAL, `XChaCha20-Poly1305`) and `varta-txn` (MVCC, `M15` SSI, `M14` branches) **NEVER** import `VartaLicense` or alter on-disk formats by edition.
3. **Strict Non-Destructive `VartaLicense`:** Offline Ed25519-signed manifest (`zero` phone-home). Expiration/tamper **NEVER** deletes data, disables AEAD, or blocks reads, exports, backups, or PITR (`ENT-01`, `ENT-10`). Only new enterprise control-plane expansions fail closed (`LicenseExpired` / `EntitlementRequired`).
4. **Async/Reactor Safety:** All KMS/HSM (`PKCS#11`/KMIP), WORM backup, and external audit-anchor I/O execute on bounded `spawn_blocking` pools off Tokio reactor threads.

---

## 2. Consolidated Shared Services (`ADR-0026`)

| Service | Scope | Fail-Closed Invariant |
|---|---|---|
| `VartaLifecycle` | Rolling upgrades (`ADR-0006`/`FMC08`), `M14`-bounded PITR, graceful drain, crypto tenant erasure (DEK/KEK zeroization) | Unknown header fails closed (`UnsupportedVersion`); never truncates active MVCC/audit chains. |
| `VartaLicense` | Offline Ed25519 manifest verification | Zero lock-in: reads, exports, backups, PITR always succeed when expired (`ENT-01`/`ENT-10`). |
| `VartaShield` | `SEC-01..12` + `FMC07`: TLS 1.3/mTLS, Argon2id, OIDC/JWT, RBAC, `RowFieldPolicy`, `VQL11`, SBOM/Cosign | Any auth/policy ambiguity fails closed (`Forbidden("access denied")`); TLS < 1.3 rejected. |
| `VartaVault` | Isolated WORM cyber-recovery (`backup != replication`), separate backup keys (`SEC-06`), restore drills | 1-byte manifest/chunk tamper fails closed (`CorruptData`). |
| `VartaSentinel` | External `ChainedAuditLog` (`ADR-0016`) hash-anchoring, anomaly telemetry, `SEC-09` secret redaction | Audit/anchor failure fails closed per `ADR-0016`; zero plaintext secrets in logs. |
| `VartaKey` | 2-tier KEK/DEK envelope (`XChaCha20-Poly1305`), `KmsProvider` (`PKCS#11`/KMIP), dual-control rotation | Single-operator rotation or KMS failure fails closed (`ENT-06`). |
| **Sovereign Enterprise** | Air-gap (zero egress), offline PKI/CRL, `SecurityDomain` MAC dominance (`read-up`/`write-down` blocked) | Even `Admin` cannot cross `SecurityDomain` without clearance + dual-control (`ENT-02`, `ENT-03`). |

---

## 3. Executable Test-First Suite (`ENT-01`..`ENT-10`, All `NOT_RUN`)

- `ENT-01`: Expired/tampered `VartaLicense` -> reads/exports/backups/PITR 100% succeed; new enterprise expansion fails closed.
- `ENT-02`: Sovereign air-gap network-isolated sandbox (`iptables` drop all egress) -> zero outbound attempts; local ops succeed.
- `ENT-03`: Sovereign MAC `SecurityDomain` dominance -> cross-domain `Admin` `SELECT`/`UPDATE`/CDC fails closed (`Forbidden`).
- `ENT-04`: `VartaLifecycle` crypto tenant erasure -> retired DEK/KEK zeroized; raw `VDBS` & backup unrecoverable.
- `ENT-05`: `VartaVault` 1-bit WORM tamper -> fails closed (`CorruptData`); valid backup restores with SHA-256 parity.
- `ENT-06`: `VartaKey` single-operator vs dual-control rotation + 5s KMS hang -> single rejected, dual succeeds, Tokio responsive.
- `ENT-07`: `VartaSentinel` middle-record `ChainedAuditLog` tamper + secret redaction -> deterministic detection, zero secret leaks.
- `ENT-08`: `VartaShield` negative matrix (expired JWT, bad mTLS SAN, `VQL11` inference, TLS 1.2) -> fail-closed.
- `ENT-09`: `VartaLifecycle` rolling upgrade to unknown `v99` / silent downgrade -> fail-closed (`UnsupportedVersion`).
- `ENT-10`: Expire `VartaLicense` **first**, then run `VartaVault` restore + full `SELECT` export -> 100% success.

---

## 4. Gate Stop: `VARTADB_ENTERPRISE_EXPANSION_ARCHITECTURE_REVIEW_GATE`

**Status:** **STOPPED AT GATE.** Implementation is blocked until:
1. Owner reviews and approves `ADR-0026` and `ENT-01..10`.
2. `Independent Human Reviewer` transitions from `PENDING` to assigned.
