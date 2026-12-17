# Track M — Edition Matrix, Third-Party License Review & Architecture Diagram Update

**Document ID:** `WAVE2-TRACK-M-001`  
**Status:** `PROPOSED_NON_DESTRUCTIVE` (`Apache-2.0` preserved; **NO** license mutations or canonical PRD edits)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. Feature-Level Edition Matrix (OSS / Hybrid / Commercial Enterprise / Sovereign)

**Invariants Preserved Across All Editions:**
1. Core ACID transactions (MVCC + `M15` SSI + `M14` CoW branches), data integrity (`VDBS` v2 + WAL `fsync`), core authentication/RBAC (`varta-security`), at-rest encryption (`XChaCha20-Poly1305` AEAD), and backup/PITR recovery remain **100% Open-Source (`Apache-2.0`)**.
2. `VartaLicense` expiration **never** deletes data, disables AEAD, or blocks reads, exports, backups, or PITR.

| Capability / Feature | OSS (`Apache-2.0`) | Hybrid (OSS Core + Ent) | Commercial Enterprise | Sovereign Enterprise | Maturity |
|---|---|---|---|---|---|
| Core Engine (`varta-core`, `varta-ir`, `varta-types`, `varta-catalog`) | Yes | Yes | Yes | Yes | `IMPLEMENTED` |
| Encrypted Storage (`VDBS` v2, WAL, `GroupCommitter`, `XChaCha20-Poly1305`) | Yes | Yes | Yes | Yes | `IMPLEMENTED` |
| MVCC, `M15` SSI (`40001`), `M14` Temporal/CoW Branches | Yes | Yes | Yes | Yes | `IMPLEMENTED` |
| VartaQL v0.4 & SQL S1/S2 (`varta-vql`, `varta-sql`, `varta-query`) | Yes | Yes | Yes | Yes | `IMPLEMENTED` |
| Core Security (TLS 1.3/mTLS, RBAC, `RowFieldPolicy`, `ChainedAuditLog`, `CdcStore`) | Yes | Yes | Yes | Yes | `IMPLEMENTED` |
| VartaScript Core (`EP03-A/B` pure; `EP03-C/D` DB integration) | Yes | Yes | Yes | Yes | `QUALIFIED_PENDING_MERGE` (`B`) / `PLANNED` (`C/D`) |
| Advanced SQL (`SQLC08`, `EP01`, `EP02`) & CBO (`Track E`) | Yes | Yes | Yes | Yes | `PLANNED` |
| Wire Protocols (`varta-pgwire` `M17`, `varta-mysqlwire`) & 6 Core SDKs | Yes | Yes | Yes | Yes | `PLANNED` (wire) / `PARTIAL` (SDKs) |
| Single-Group Consensus (`M16-A`: `raft-rs@b0ab5ee`) | Yes | Yes | Yes | Yes | `EXPERIMENTAL` (isolated) |
| `VartaDB-Studio` | Core UI | Core + Ent UI | Full | Full (Air-Gap) | `IMPLEMENTED` (Core) / `PLANNED` (Ent) |
| `VartaCache` (`RESP2`/`RESP3` ephemeral) | Core Cache | + Ent QoS/Fleet | + Ent QoS/Fleet | + Air-Gap QoS | `PLANNED` |
| `VartaMigrate` (PG/MySQL/SQLite import) | Core CLI | + Live Cutover | + Live Cutover | + Offline Bundle | `PLANNED` |
| `VARF` & `VartaLab` (`tools/varf`) | Core `S-1G` | + Cloud/Chaos | + `MRFT` & Scale | + Offline Evidence | `IMPLEMENTED` (`S-1G`) / `PLANNED` (`>=10G`) |
| Multi-Raft (`M16-B`, `10s–1,000s` groups) & `2/2/1` Cluster Mgmt | No | No | Yes | Yes | `PLANNED` (`ADR-0025`) |
| `VartaLifecycle` (Rolling Upgrades, Auto-PITR, Crypto Erasure) | No | No | Yes | Yes | `PLANNED` (`ADR-0026`) |
| `VartaLicense` (Offline Ed25519 Entitlements, Zero Phone-Home) | No | No | Yes | Yes | `PLANNED` (`ADR-0026`) |
| `VartaShield` (OIDC/SSO, Dynamic Masking, SBOM/Cosign) | No | No | Yes | Yes (Offline IdP) | `PLANNED` (`ADR-0026`) |
| `VartaVault` (WORM Cyber-Recovery & Isolated Restore Drills) | No | No | Yes | Yes | `PLANNED` (`ADR-0026`) |
| `VartaSentinel` (External Audit Anchoring & Anomaly Telemetry) | No | No | Yes | Yes (Local Anchor) | `PLANNED` (`ADR-0026`) |
| `VartaKey` (External KMS/HSM `PKCS#11`/KMIP, Dual-Control Rotation) | No | No | Yes | Yes (On-Prem HSM) | `PLANNED` (`ADR-0007`/`0026`) |
| **Sovereign Air-Gap & MAC `SecurityDomain` Dominance** | No | No | No | **Yes** | `PLANNED` (`ADR-0026 §5`) |

---

## 2. Third-Party Dependency & License Review

Verified against `Cargo.toml` / `Cargo.lock` on `p3/parallel-prep` and `M16-A` baseline:

| Dependency | Version (Observed) | License | Compatibility with `Apache-2.0` & `#![forbid(unsafe_code)]` |
|---|---|---|---|
| `raft` (`vartadb/raft-rs@b0ab5ee`) | Pin in `M16-A` | `Apache-2.0` | Compatible; sole consensus backend (OpenRaft `SUPERSEDED`). |
| `prost` | Ecosystem standard for `raft-rs` | `Apache-2.0` | Compatible; protobuf encoding for Raft messages/metadata. |
| `rustls` | `0.23.48` (`Cargo.lock`) | `Apache-2.0` / `ISC` / `MIT` | Compatible; pure-Rust TLS 1.3 / mTLS (`WebPkiClientVerifier`). |
| `chacha20poly1305` | `0.10.1` (`Cargo.lock`) | `Apache-2.0` / `MIT` | Compatible; `XChaCha20-Poly1305` AEAD for `VDBS`/WAL/Raft. |
| `aws-lc-rs` | `1.19.0` (`Cargo.lock`) | `ISC` / `Apache-2.0` / `OpenSSL` | Compatible; crypto backend used by `rustls` (contains C/asm inside external crate; first-party crates remain `#![forbid(unsafe_code)]`). |

*(Note: `cargo deny check` and `cargo audit` are `NOT_RUN` on `p3/parallel-prep` due to the no-build / `2.6 GiB` disk constraint.)*

---

## 3. Architecture Diagram Update (`VartaDB_Product_Architecture_Diagram.svg`)

Updated [VartaDB_Product_Architecture_Diagram.svg](file:///Users/daniel/DEV/VartaDB-p3-parallel/docs/p3/wave1/VartaDB_Product_Architecture_Diagram.svg) for Wave 2 to reflect:
- Actual module dependencies (`varta-server`/`pgwire`/`mysqlwire`/`varta-script` -> `varta-core` -> `varta-ir` -> `varta-query` -> `varta-txn`/`varta-storage`/`varta-consensus`).
- Native data paths (`varta-vql`, `varta-sql`, `varta-script`, `varta-client`) vs compatibility interfaces (`varta-pgwire`, `varta-mysqlwire`, `VartaCache` isolated).
- Cross-cutting services (`varta-security` core + 7 Enterprise services) with edition badges (`OSS`, `HYBRID`, `ENT`, `SOV`), maturity indicators, and Wave 2 production/host boundaries (`2.6 GiB` free disk, `M16-A` isolated, `SQLC01`, `Independent Human Reviewer = PENDING`).
