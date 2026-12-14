# Track P10 — Observability & Admin-Only Metrics Architecture

- **Status:** `PREPARATION_COMPLETE` (`PROPOSED` — `NO unapproved production monitoring APIs added`)
- **Branch:** `p3/parallel-prep`

## Metric Domains
- **Query & Execution:** `queries_total`, `query_latency_us` (p50/p95/p99), `plan_access_path` (`PrimaryKeyLookup`/`IndexRangeScan`/`CompositeIndexLookup`/`CollectionScan`), `rows_scanned`, `cancellations_total`.
- **SSI & MVCC (`SsiStats`):** `active_serializable`, `history_entries`, `siread_entries`, `siread_bytes`, `coarsened_count`, `serialization_aborts`, `gc_reclaimed_versions`.
- **Storage, Audit & CDC:** `wal_seq`, `group_commit_batches`, `fsync_latency_us`, `hybrid_cache_hits/misses`, `audit_last_seq`, `audit_durable_bytes`, `cdc_latest_seq`, `cdc_consumer_lag`.
- **Security & Resource:** `auth_failures`, `throttled_accounts`, `rbac_denials` (non-enumerating counters only; zero PII/secrets), `process_rss_kib`.

## Proposed Admin-Only HTTP & Studio Design
- Expose `SsiStats` + `AuditStats` + `CdcStats` on `GET /v1/metrics` (JSON & Prometheus text) gated by `Role::Admin` + tenant isolation; render live SSI contention & GC lag panels in VartaDB-Studio.
