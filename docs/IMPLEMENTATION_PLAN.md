# VartaDB Implementation Plan

Aligned with [VartaDB_PRD.md](../VartaDB_PRD.md). Phases P2–P4 are out of scope until P1 (M7) passes all acceptance gates.

## Milestone Status Overview

| Milestone | Scope | Status |
|---|---|---|
| M0 | Workspace, CI, ADRs, threat model, spec fixtures, governance | `DONE` |
| M1 | Values, catalog, and memory storage | `DONE` |
| M2 | MVCC and transaction coordinator | `DONE` |
| M3 | WAL, manifest, checkpoint, recovery, and at-rest encryption | `DONE` |
| M4 | VQL parser, binder, planner, and bounded executor | `DONE` |
| M5 | Security, embedded core, TLS server, Rust SDK, and CLI | `DONE` |
| M6 | Backup/restore, observability, OS portability, and benchmarks | `DONE` |
| M7 | P1 Release Candidate (Developer Preview) | `DONE` |
| M8 | P2: Scalable Disk Storage, Hybrid Cache & Group Commit | `DONE` |
| M9 | P2: Richer Types, Composite/Unique Indexes & Schema Evolution | `DONE` |
| M10 | P2: VQL (`join`, `union`, `group_by`, `agg`), Spill-to-Disk & CLI REPL | `DONE` |
| M11 | P2: Durable Idempotency, Online Backup, PITR & CDC | `DONE` |
| M12 | P2: Enterprise Security, Multi-Tenancy & Key Rotation | `DONE` |
| M13 | P2: Observability, Python/JS SDKs & Scale Gate (4× RAM) | `DONE` |

## M0 — Foundation & Governance

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M0-01 | Cargo workspace (12 crates), `rust-toolchain.toml`, `.gitignore` | - | `DONE` |
| M0-02 | `AGENTS.md`, `README.md`, `docs/IMPLEMENTATION_PLAN.md`, `docs/STATUS.md` | M0-01 | `DONE` |
| M0-03 | Pin workspace dependencies & `deny.toml` (`#![forbid(unsafe_code)]`) | M0-01 | `DONE` |
| M0-04 | Initial ADRs (`0001`–`0004`: toolchain, error/API boundaries, embedded API, threat model) | M0-01 | `DONE` |
| M0-05 | Spec fixtures (`docs/spec/`): canonical JSON & VQL P1 grammar fixtures | M0-01 | `DONE` |
| M0-06 | GitHub Actions CI matrix (Linux x86_64/aarch64, macOS aarch64, Windows x86_64) | M0-01, M0-03 | `DONE` |

## M1 — Values, Catalog & Memory Storage

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M1-01 | `varta-types`: `Value` enum, limits, `_id`, stable error codes, `proptest` | M0 | `DONE` |
| M1-02 | Canonical JSON transport encoding/decoding (tagged bytes & i64) | M1-01 | `DONE` |
| M1-03 | `varta-catalog`: collections, optional schema, strict mode, atomic DDL | M1-01 | `DONE` |
| M1-04 | `varta-storage`: `StorageEngine` trait, `MemoryEngine`, PK & secondary index | M1-01, M1-03 | `DONE` |

## M2 — MVCC & Transaction Coordinator

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M2-01 | MVCC version chains & safe snapshot-aware version reclamation | M1-04 | `DONE` |
| M2-02 | `TransactionManager`, read-own-writes, write-write conflict detection, atomic publish | M2-01 | `DONE` |
| M2-03 | Transaction bounds (max active snapshots, size/timeout, `UNKNOWN_COMMIT`) | M2-02 | `DONE` |
| M2-04 | Concurrency & model-based tests | M2-02, M2-03 | `DONE` |

## M3 — WAL, Checkpoint, Recovery & Encryption

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M3-01 | **ADR-0005**: At-rest AEAD encryption & nonce uniqueness strategy | M0-04 | `DONE` |
| M3-02 | Portable OS adapter (exclusive dir lock, fsync, atomic manifest replace) | M0-04 | `DONE` |
| M3-03 | Versioned binary format for Manifest, WAL frames, and Checkpoint | M3-01, M3-02 | `DONE` |
| M3-04 | Synchronous WAL commit pipeline & write-disabled failure state | M2-02, M3-03 | `DONE` |
| M3-05 | Recovery, torn-write vs corruption rules, and secondary index rebuild | M3-03, M3-04 | `DONE` |
| M3-06 | Failpoint crash-recovery harness, disk-full injection, encrypted sentinel tests | M3-05 | `DONE` |

## M4 — VQL & Executor

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M4-01 | `varta-vql`: Lexer (byte spans, limits) & Parser (P1 EBNF) | M1-01 | `DONE` |
| M4-02 | Statement validation (single statement, `$param`, no unfiltered mutations) | M4-01 | `DONE` |
| M4-03 | `varta-query`: Binder, type rules, planner (PK/index/scan), `EXPLAIN` | M1-03, M2-02, M4-01 | `DONE` |
| M4-04 | Bounded streaming executor, deterministic sort + `_id` tie-break, cancellation | M4-03 | `DONE` |
| M4-05 | Grammar fixtures, parser fuzzing, scan vs index equivalence tests | M4-01..M4-04 | `DONE` |

## M5 — Security, Core, Server, SDK & CLI

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M5-01 | `varta-security`: Argon2id bootstrap, CSPRNG tokens, RBAC, redacted audit log | M0-04, M3-01 | `DONE` |
| M5-02 | `varta-core`: `Engine::open`, `Session`, `Transaction`, quotas, path safety | M2, M3, M4, M5-01 | `DONE` |
| M5-03 | `varta-protocol` & `varta-server`: TLS 1.3 HTTP `/v1` API & OpenAPI | M5-02 | `DONE` |
| M5-04 | `varta-client` (async Rust SDK) & `varta-cli` (`vartadb` commands) | M5-03 | `DONE` |
| M5-05 | Negative security matrix tests (SEC-01..SEC-12) | M5-01..M5-04 | `DONE` |

## M6 — Backup/Restore, Observability, Portability & Benchmarks

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M6-01 | Consistent encrypted backup, verified restore, read-only `inspect` | M3-05, M5-04 | `DONE` |
| M6-02 | Tracing, `/v1/health` vs `/v1/ready`, graceful shutdown | M5-03 | `DONE` |
| M6-03 | Native OS portability verification (Linux, macOS, Windows) | M6-01, M6-02 | `DONE` |
| M6-04 | P1 Benchmark suite (1M docs) & 60-minute mixed soak test | M6-02 | `DONE` |

## M7 — P1 Release Candidate

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M7-01 | Full standard verification & dependency audit | M6 | `DONE` |
| M7-02 | Quickstart tutorial (<15m), operator runbook, known limitations | M7-01 | `DONE` |
| M7-03 | Final security review & reproducible release artifacts (Developer Preview) | M7-01, M7-02 | `DONE` |

---

## Phase 2 (P2 Production Candidate)

## M8 — Scalable Disk Storage, Bounded Hybrid Cache & Group Commit

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M8-01 | **ADR-0006**: Disk segment format v2, hybrid cache, group commit & P1→P2 migration | M7 | `DONE` |
| M8-02 | Immutable encrypted `VDBS` disk segments & sparse index / bloom page reader | M8-01 | `DONE` |
| M8-03 | Bounded adaptive hybrid block cache (`max_cache_bytes`) | M8-02 | `DONE` |
| M8-04 | Streaming k-way compaction & disk MVCC version reclamation | M8-02, M8-03 | `DONE` |
| M8-05 | Synchronous WAL group commit (`fsync` batching) | M8-01 | `DONE` |

## M9 — Richer Types, Composite/Unique Indexes & Schema Evolution

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M9-01 | `Decimal` & `Timestamp` value types + `IndexKey` + canonical JSON tags | M8 | `DONE` |
| M9-02 | Composite & unique secondary indexes with transactional uniqueness check | M8-02, M9-01 | `DONE` |
| M9-03 | Online non-blocking index build & schema migration | M9-02 | `DONE` |
| M9-04 | Constraints & referential integrity checks | M9-02 | `DONE` |

## M10 — VQL P2 (`join`, `union`, `group_by`, `agg`) & Encrypted Spill-to-Disk

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M10-01 | VQL P2 parser & AST (`group_by`, `agg`, `join`, `union`) | M4, M9 | `DONE` |
| M10-02 | Collection statistics & cost-based planner | M8-02, M10-01 | `DONE` |
| M10-03 | Streaming executor with encrypted spill-to-disk (sort/join/agg) | M10-02 | `DONE` |
| M10-04 | CLI interactive REPL (`vartadb shell`) & batch `.vql` runner | M5-04, M10-01 | `DONE` |

## M11 — Durable Idempotency, Online Backup, PITR & CDC

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M11-01 | Durable `request_id` idempotency table (`UNKNOWN_COMMIT` reconciliation) | M8-05 | `DONE` |
| M11-02 | Online non-blocking encrypted backup & Point-in-Time Recovery (PITR) | M8-02 | `DONE` |
| M11-03 | Change Data Capture (CDC) stream (`/v1/cdc`) | M8-05 | `DONE` |

## M12 — Enterprise Security, Multi-Tenancy & Key Rotation

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M12-01 | **ADR-0007**: Multi-tenancy, KMS envelope encryption & online key rotation | M8-01 | `DONE` |
| M12-02 | Tenant isolation & per-tenant resource quotas | M12-01 | `DONE` |
| M12-03 | mTLS service identities & OIDC integration | M5-03 | `DONE` |
| M12-04 | Row/field-level authorization, dynamic masking & chained audit log | M12-02 | `DONE` |

## M13 — Observability, Multi-Language SDKs & P2 Scale Gate

| Task ID | Task | Dependencies | Status |
|---|---|---|---|
| M13-01 | `/v1/metrics` (Prometheus) & compaction/admin controls | M8-04, M11-02 | `DONE` |
| M13-02 | Python & TypeScript/JS SDKs | M10-01, M11-01 | `DONE` |
| M13-03 | P2 Scale Benchmark (dataset ≥ 4× cache RAM), 60-min soak & multi-OS CI | M8–M13 | `DONE` |
