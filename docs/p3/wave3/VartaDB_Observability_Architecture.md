# Track O — Observability & Admin Telemetry Architecture

**Document ID:** `WAVE3-TRACK-O-001`  
**Status:** `DESIGN_SPEC_COMPLETE` (`GO` — **NO unapproved production monitoring APIs added on `p3/parallel-prep`**)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | `#![forbid(unsafe_code)]`

---

## 1. Unified Telemetry Domains

| Domain | Core Metrics & Gauges | Source Crate / Subsystem |
|---|---|---|
| **Query & Execution** | `queries_total`, `query_latency_us` (p50/p95/p99), `plan_access_path` (`PrimaryKeyLookup`/`IndexRangeScan`/`CompositeIndexLookup`/`CollectionScan`), `rows_scanned`, `cancellations_total`, `spill_bytes_written` | `varta-query`, `EncryptedSpillSorter` |
| **SSI & MVCC (`SsiStats`)** | `active_serializable`, `history_entries`, `siread_entries`, `siread_bytes`, `coarsened_count`, `serialization_aborts` (`40001`), `gc_reclaimed_versions` | `varta-txn` (`M15`) |
| **Storage, Audit & CDC** | `wal_seq`, `group_commit_batches`, `fsync_latency_us`, `hybrid_cache_hits`/`misses`, `audit_last_seq`, `audit_durable_bytes`, `cdc_latest_seq`, `cdc_consumer_lag` | `varta-storage`, `ChainedAuditLog`, `CdcStore` |
| **Consensus (`M16-A`/`M16-B`)** | `raft_group_state` (`Active`/`Quiescent`/`Faulted`), `raft_leader_changes`, `raft_fsync_latency_us`, `raft_inflight_bytes_per_peer`, `raft_dedup_entries`, `raft_snapshot_bytes_sec` | `varta-consensus` (`raft-rs`) |
| **Security & Resource** | `auth_failures`, `throttled_accounts`, `rbac_denials` (non-enumerating), `process_rss_kib`, `open_fds` | `varta-security`, `varta-server` |

---

## 2. Admin-Only Endpoint, OTel & Secret Redaction Rules

1. **Access Control (`SEC-03` / `VQL11`):** `GET /v1/metrics` (JSON & Prometheus text format) is strictly gated by `Role::Admin` + TLS 1.3/mTLS + tenant isolation. Unauthenticated or non-admin requests fail closed with non-enumerating `Forbidden("access denied")`.
2. **Mandatory Secret Redaction (`SEC-09`):** Metrics, structured logs, and OpenTelemetry traces/spans **NEVER** emit raw SQL/VQL bind values, passwords, Argon2id hashes, OIDC tokens, DEKs/KEKs, or `RowFieldPolicy`-masked columns.
3. **Studio & Enterprise Integration:** `VartaDB-Studio` renders `SsiStats`, `GroupCommitStats`, `CdcStats`, and `M16-B` shard health from `/v1/metrics`; `VartaSentinel` (Track N) consumes sanitized security counters and external hash-anchor status.
4. **Non-Blocking Export:** Prometheus scrape serialization and OTel batch export run off Tokio consensus/storage hot paths with bounded ring buffers (drop oldest telemetry sample on collector backpressure, never stall DB commits).

---

## 3. Track O Recommendation
**`GO`** — Ready to guide `M16-B` (`MRFT` telemetry), `VartaDB-Studio` panels, and Remote CI soak dashboards.
