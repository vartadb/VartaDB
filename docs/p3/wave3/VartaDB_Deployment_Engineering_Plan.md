# Track P — Deployment Engineering Plan

**Document ID:** `WAVE3-TRACK-P-001`  
**Status:** `DESIGN_SPEC_COMPLETE` (`GO`)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. Supported & Planned Deployment Topologies

| Topology | Baseline Support (`v0.2.0-alpha.1`) | Phase 3 Target (`M16+` / `M17` / `ENT`) | Key Operational Invariants |
|---|---|---|---|
| **Embedded Rust Library** | `Engine::open(EngineConfig)` (`Memory` or `Disk` with `XChaCha20-Poly1305` AEAD, WAL `fsync`, `M14` CoW, `M15` SSI) | `EP03-C/D` `VartaScript` host | Single-writer/multi-reader ACID; zero `unsafe_code`; deterministic `Drop`/shutdown. |
| **Standalone Server (`vartadb-server`)** | `HTTPS/TLS 1.3` + mTLS + Argon2id + OIDC + `/v1/query`, `/v1/transactions`, `/v1/cdc`, `/v1/metrics` | `varta-pgwire` (`M17`), `varta-mysqlwire` (Track G) | `require_tls` enforced; bounded `ExecutionLimits`; non-root UID. |
| **Kubernetes Single-Node `StatefulSet`** | Encrypted PVC (`data_dir`), `/v1/health` liveness/readiness, non-root security context | Automated `VartaVault` WORM backup sidecar/operator | `fsync` preserved on PVC; `SIGTERM` graceful drain before pod termination. |
| **Multi-Node `2/2/1` Raft Cluster (`M16-A`/`M16-B`)** | `M16-A` isolated single-group (`raft-rs@b0ab5ee`) | `M16-B` Multi-Raft (`ADR-0025`: Group `0` metadata + `N` data groups across `5` nodes / `3` AZs) | Shared mTLS (`WebPkiClientVerifier`), `PlacementEpoch` fencing, `RR-M16A-ADV-01..03` bounds. |
| **Air-Gapped Sovereign Enterprise** | Core TLS/mTLS + offline AEAD | Offline `VartaLicense` (Ed25519), offline PKI/CRL, `PKCS#11`/KMIP HSM (`VartaKey`), `SecurityDomain` MAC (`ADR-0026 §5`) | Zero outbound egress (`ENT-02` verifiable); non-destructive license expiry (`ENT-01`). |

---

## 2. Upgrade, Backup & Disaster Recovery Engineering

1. **Rolling Upgrades (`VartaLifecycle` + `ADR-0006`):** Versioned `VDBS` v2 and WAL headers fail closed (`UnsupportedVersion`) on unknown formats; `M16-B` `transfer_leader()` drains each node cleanly before binary replacement.
2. **Backup != Replication (`ADR-0012` / `VartaVault`):** Raft consensus provides HA (`RPO = 0` on quorum), never cyber-recovery. `VartaVault` maintains WORM backups encrypted with separate backup keys (`SEC-06`) and runs automated isolated restore drills (`ENT-05`).
3. **Cache Isolation (`VartaCache`):** Deployed as a separate stateless/ephemeral `Deployment` or sidecar with `max_memory_bytes`; never shares PVCs or WAL with `vartadb-server`.

---

## 3. Track P Recommendation
**`GO`** — Deployment topologies cleanly bridge `v0.2.0-alpha.1` standalone/K8s into `M16-B` `2/2/1` clusters and Sovereign air-gapped environments.
