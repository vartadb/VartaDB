# Track P08 — Enterprise Deployment Reference Architectures

- **Status:** `PREPARATION_COMPLETE`
- **Branch:** `p3/parallel-prep`

| Deployment Mode | Currently Supported (`cab81fe` / `v0.2.0-alpha.1`) | Planned / Future (`M16+`) |
| --- | --- | --- |
| **Embedded Rust** | `Engine::open(EngineConfig)` with `Memory` or `Disk` (XChaCha20-Poly1305 AEAD + WAL + Audit + CDC) | Temporal `as_of` / CoW branches (`M14`) |
| **Standalone Server** | `vartadb-server` (`HTTPS/TLS` + mTLS + Argon2id + OIDC + `/v1/query`, `/v1/transactions`, `/v1/cdc`, `/v1/metrics`) | `pgwire` (`M17`) |
| **Container / Kubernetes** | Single-replica `StatefulSet` with encrypted PVC (`data_dir`), liveness/readiness via `/v1/health`, non-root UID | Multi-node Raft consensus `StatefulSet` + fencing (`M16`) |
| **Backup & PITR** | Online `backup` + `restore_pitr` + encrypted WAL replay | Automated S3/GCS backup operator (`M16+`) |
| **Monitoring & DR** | `audit_stats()`, `cdc_stats()`, `ssi_stats()`, `GroupCommitStats`, VARF health checks | Admin-only Prometheus/OTel `/v1/metrics` SSI export (`P10`) |
