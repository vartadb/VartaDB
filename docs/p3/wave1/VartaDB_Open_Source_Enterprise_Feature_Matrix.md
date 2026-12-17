# VartaDB Open-Source vs. Enterprise Feature Matrix

**Document ID:** `WAVE1-TRACK-M-002`  
**Status:** `PROPOSED` (`NO` license mutations or feature gates applied; `Apache-2.0` preserved)  
**Legend — Implementation Status:**  
`IMPLEMENTED` (in `v0.2.0-alpha.1` / `0.2.0-dev`) | `QUALIFIED_PENDING_MERGE` (qualified on branch, awaiting owner merge) | `EXPERIMENTAL` (active isolated dev) | `PLANNED` (design/spec only)

| Capability / Module | Edition | Status | Notes & Constraints |
|---|---|---|---|
| **Core Engine (`varta-core`, `varta-types`, `varta-catalog`)** | Open-Source (`Apache-2.0`) | `IMPLEMENTED` | Single engine & shared `varta-ir` pipeline |
| **Storage (`varta-storage`: `VDBS` v2, WAL, `GroupCommitter`, `HybridBlockCache`, PITR)** | Open-Source (`Apache-2.0`) | `IMPLEMENTED` | `XChaCha20-Poly1305` AEAD; `S08` 1M-doc 60-min soak PASS |
| **MVCC & SSI (`varta-txn`: Snapshot Isolation + `M15` SSI)** | Open-Source (`Apache-2.0`) | `IMPLEMENTED` | `M15` SSI (`SQLSTATE 40001`); `M14` temporal/CoW branches |
| **VartaQL v0.4 & SQL S1/S2 (`varta-vql`, `varta-sql`, `varta-ir`, `varta-query`)** | Open-Source (`Apache-2.0`) | `IMPLEMENTED` | Unified `varta-ir` binder; `EncryptedSpillSorter`; `VQL01–15` PASS |
| **VartaScript Pure Core (`EP03-A/B`: `varta-script`)** | Open-Source (`Apache-2.0`) | `QUALIFIED_PENDING_MERGE` | `EP03-A` merged; `EP03-B` PR #5 awaiting owner acceptance |
| **VartaScript DB Integration (`EP03-C` / `EP03-D`)** | Open-Source (`Apache-2.0`) | `PLANNED` | `EP03-C` prep complete; `EP03-D` gated on `EP03-C` + `TD02`/`TD03` |
| **Advanced SQL (`SQLC08`, `EP01` Views, `EP02` Windows/CTEs)** | Open-Source (`Apache-2.0`) | `PLANNED` | Track D; `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` |
| **Cost-Based Optimizer & `EXPLAIN ANALYZE` (`varta-query`)** | Open-Source (`Apache-2.0`) | `PLANNED` | Track E; extends `CollectionStats`/`PlanCost` |
| **PG Wire (`varta-pgwire` `M17`) & MySQL Wire (`varta-mysqlwire`)** | Open-Source (`Apache-2.0`) | `PLANNED` | Track F (`M17`) & Track G (`PRD-EXP-01`) |
| **Single-Group Raft-rs Consensus (`M16-A`: `varta-consensus`)** | Open-Source (`Apache-2.0`) | `EXPERIMENTAL` | Active in isolated `M16-A` worktrees (`raft-rs@b0ab5ee`) |
| **Core Security (`varta-security`: TLS/mTLS, RBAC, `RowFieldPolicy`, `ChainedAuditLog`, `CdcStore`)** | Open-Source (`Apache-2.0`) | `IMPLEMENTED` | `VQL11` non-enumerating masking; `ADR-0016` / `ADR-0017` |
| **VartaDB-Studio** | Hybrid (OSS Core + Ent UI) | `IMPLEMENTED` (Core) / `PLANNED` (Ent) | Separate repo; needs `.agg` -> `.aggregate` sync |
| **VartaCache (`varta-cache`: `RESP2`/`RESP3` ephemeral cache)** | Hybrid (OSS Core + Ent QoS) | `PLANNED` | Track H; strict non-authoritative DB separation |
| **VartaMigrate (`varta-migrate`: PG/MySQL/SQLite import)** | Hybrid (OSS CLI + Ent Cutover) | `PLANNED` | Track I; read-only source invariant + SHA-256 verify |
| **VARF (`tools/varf`: Validation & Scale Benchmarks)** | Hybrid (OSS Harness + Ent Scale) | `IMPLEMENTED` (`S-1G`) / `PLANNED` (`>=10G`) | Track J; `>=10 GB` `NO_GO` locally on 6.8 GiB disk |
| **Multi-Raft & `2/2/1` Cluster Mgmt (`M16-B`)** | Enterprise (Proposed) | `PLANNED` | Track B (`ADR-0025`); gated on `M16-A` |
| **VartaLifecycle (Rolling Upgrades, Automated PITR, Erasure)** | Enterprise (Proposed) | `PLANNED` | Track K (`ADR-0026`) |
| **VartaLicense (Offline Ed25519 Entitlements)** | Enterprise (Proposed) | `PLANNED` | Track K; strict non-destructive expiration invariant |
| **VartaShield (OIDC/SSO Federation, Supply-Chain Attestation)** | Enterprise (Proposed) | `PLANNED` | Track K (`ADR-0026`); extends core `varta-security` |
| **VartaVault (WORM Cyber-Recovery Vault & Isolated Restore)** | Enterprise (Proposed) | `PLANNED` | Track K (`FMC08`); `backup != replication` |
| **VartaSentinel (External Audit Anchoring & Anomaly Telemetry)** | Enterprise (Proposed) | `PLANNED` | Track K (`FMC07`); anchors `ADR-0016` `ChainedAuditLog` |
| **VartaKey (External KMS/HSM Custody, Dual-Control Rotation)** | Enterprise (Proposed) | `PLANNED` | Track K (`ADR-0007` + `FMC07`); off-reactor execution |
| **Sovereign Enterprise (Air-Gap, MAC `SecurityDomain`, Offline PKI)** | Enterprise (Proposed) | `PLANNED` | Track K (`ADR-0026`); zero outbound network egress |
