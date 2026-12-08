# VartaDB Project Status

**Last Updated:** 2026-12-08  
**Current Milestone:** **M13 Complete — Phase 2 (P2 Production Candidate, `M8–M13`) Complete**  
**Phase:** Phase 2 (Production Candidate) — Complete

## Baseline
- **M0–M7 (P1 Developer Preview):** All Phase 0–1 milestones complete and verified.
- **M8 (Scalable Disk Storage, Hybrid Cache & Group Commit):**
  - [ADR-0006](adr/0006-disk-segments-v2-and-migration.md) (`M8-01`): Defined `VDBS` v2 segment format, bounded hybrid cache, streaming compaction, WAL group commit, and P1→P2 migration path.
  - `crates/varta-storage/src/segment.rs` (`M8-02`–`M8-04`): Implemented `SegmentWriter`/`SegmentReader` (16 KiB encrypted/CRC32 blocks, Bloom filter, sparse index, fail-closed tamper detection), `HybridBlockCache` (LRU bounded by `max_cache_bytes`), and `compact_segments` (k-way streaming merge with MVCC version & tombstone GC).
  - `crates/varta-storage/src/group_commit.rs` (`M8-05`): Implemented `GroupCommitter` coalescing concurrent WAL appends into batched `write_all` + `sync_file` with `UnknownCommit` + `write_disabled` fault handling.
  - `crates/varta-storage/tests/m8_segments_and_group_commit.rs`: Added 4 integration tests covering `VDBS` v2 bloom/index/tamper fail-closed, hybrid cache eviction budget, streaming MVCC compaction, and 12-thread concurrent WAL group commit batching.
- **M9 (Richer Types, Composite/Unique Indexes & Schema Evolution):**
  - `crates/varta-types` (`M9-01`): Added normalized `Decimal` (up to scale 38) and `Timestamp` (nanoseconds since epoch), `IndexKey` total ordering, and canonical JSON tags (`$varta_decimal`, `$varta_ts_nanos`).
  - `crates/varta-catalog` (`M9-02`–`M9-04`): Added `FieldConstraint` (`NonEmptyString`, `IntRange`, `DecimalRange`, `ForeignKey`), composite & unique `IndexDef` with `online_ready` state, and `SchemaMigration`.
  - `crates/varta-txn` (`M9-02`–`M9-04`): Enforced single & composite unique constraints (intra- and cross-transaction), foreign-key referential integrity at commit, online non-blocking index builds (`build_index_online`), and `migrate_schema`.
  - `crates/varta-txn/tests/m9_indexes_constraints_migration.rs`: Added 4 integration tests covering composite/unique enforcement, non-blocking online index builds, field constraints & FK integrity, and online schema migration.
- **M10 (VQL P2, Cost Planner, Encrypted Spill-to-Disk & CLI REPL):**
  - `crates/varta-vql` (`M10-01`): Added `.join(...)`, `.group_by(...)`, `.agg(...)` (`count`, `sum`, `min`, `max`, `avg`), and `.union(...)` to the lexer, AST, and parser (still rejecting P3+ methods with `UnsupportedVersion`).
  - `crates/varta-query` (`M10-02`–`M10-03`): Added `CollectionStats`/`PlanCost`, `HashJoin`, `GroupAggregate`, `Union` planning/execution with RBAC checks across joined/unioned collections, and `EncryptedSpillSorter` (`XChaCha20-Poly1305` external merge-sort with automatic cleanup).
  - `crates/varta-cli` (`M10-04`): Added `vartadb shell` (interactive VQL REPL with `begin`/`commit`/`rollback`) and `vartadb query --file <script.vql>` batch runner.
  - `crates/varta-query/tests/m10_p2_queries_and_spill.rs`: Added 3 integration tests covering `join`+`group_by`+`agg`+`sort`, `union`+RBAC enforcement, and encrypted spill-to-disk sorting beyond `max_sort_memory_bytes`.
- **M11 (Durable Idempotency, Online Backup, PITR & CDC):**
  - `crates/varta-storage` & `crates/varta-txn` (`M11-01`): Added `StorageOp::IdempotencyMarker` and `Transaction::set_request_id` so DDL + client `request_id` outcomes persist atomically in the WAL and recover across restarts.
  - `crates/varta-core` (`M11-01`–`M11-03`): Added `commit_managed_idempotent`, `lookup_request_id`, `wal_archive.log` in `Session::backup`, `restore_pitr(..., target_seq, ...)` (wired to `vartadb restore --to-seq`), and RBAC-filtered `Session::cdc_since`.
  - `crates/varta-protocol` & `crates/varta-server` (`M11-01`, `M11-03`): Added `CommitRequest` (`request_id`), `GET /v1/idempotency/{request_id}`, and `GET /v1/cdc`.
  - `crates/varta-core/tests/m11_idempotency_pitr_cdc.rs`: Added 3 integration tests covering durable `request_id` retry/reopen, PITR restore to an earlier sequence, and RBAC-enforced CDC streaming.
- **M12 (Enterprise Security, Multi-Tenancy & Key Rotation):**
  - [ADR-0007](adr/0007-enterprise-security-and-tenancy.md) (`M12-01`): Defined 2-tier KEK/DEK envelope encryption & online key rotation, tenant isolation/quotas, mTLS/OIDC auth, row/field masking, and SHA-256 hash-chained audit logs.
  - `crates/varta-security/src/enterprise.rs` (`M12-01`–`M12-04`): Implemented `KeyHierarchy`/`WrappedDek`, `TenantManager` (`TenantQuota`, `TenantQueryGuard`), `MtlsIdentityMap`, `OidcVerifier` (HS256 JWT + issuer/audience/expiry checks), `RowFieldPolicy` (`MaskRule::{Redact, PartialEmail, Nullify}`), and `ChainedAuditLog` (`verify_chain`).
  - `crates/varta-server/src/lib.rs` (`M12-03`): Added `tls_client_ca_pem` to `ServerConfig` with `WebPkiClientVerifier` mTLS enforcement.
  - `crates/varta-security/tests/m12_enterprise_security.rs`: Added 4 integration tests covering online KEK rotation, tenant isolation/quotas, mTLS/OIDC verification, and row/field masking + tamper-evident audit chain detection.
- **M13 (Observability, Multi-Language SDKs & P2 Scale Gate):**
  - `crates/varta-server/src/lib.rs` (`M13-01`): Added `GET /v1/metrics` Prometheus text exposition endpoint (`vartadb_active_snapshots`, `vartadb_latest_commit_seq`, `vartadb_write_disabled`, `vartadb_shutting_down`, `vartadb_ready`).
  - `sdks/python/` & `sdks/typescript/` (`M13-02`): Added official TLS-first Python (`vartadb`) and TypeScript (`@vartadb/client`) SDKs covering `/v1` queries, idempotent transactions, `/v1/cdc`, and `/v1/metrics` (Python unit test passed).
  - `crates/varta-core/examples/p2_scale_bench.rs` (`M13-03`): Verified `VDBS` v2 segment point lookups over a **7.9× cache RAM** dataset (4,030 KiB segment vs 512 KiB `HybridBlockCache`: **4,388 ops/s**, p50 = 213 us, p99 = 507 us, 1,970 evictions, zero OOM) and concurrent `GroupCommitter` (**1,030 ops/s**, p50 = 6.99 ms, p99 = 23.06 ms, 25 `fsync`s for 200 commits).
- **M7 Deliverables:**
  - [docs/tutorial.md](tutorial.md): End-to-end <15-minute Developer Preview quickstart (`vartadb init`, TLS `serve`, CLI `query`, embedded Rust engine, `VartaClient` SDK, `backup`/`inspect`/`restore`).
  - [docs/runbook.md](runbook.md): Operator runbook covering `/v1/health` vs `/v1/ready`, disk full (`StorageError`), `UNKNOWN_COMMIT` (`write_disabled`), interior `Corruption` fail-closed recovery, key loss/permissions, and timeouts.
  - [docs/KNOWN_LIMITATIONS.md](KNOWN_LIMITATIONS.md): Explicit P1 Developer Preview boundaries, Snapshot Isolation caveats, resident RAM assumption, APFS `fsync` write throughput, deferred P2–P4 scope, and pending owner decisions.
  - [README.md](../README.md): Updated to reflect P1 Developer Preview status and link all new documentation.

## Verification Results (M7 Final Gate — All Passed)
- `cargo fmt --all -- --check`: **PASS**
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`: **PASS**
- `cargo test --workspace --all-features`: **PASS** (55 tests total: 51 M11 tests + 4 new `varta-security` M12 tests, 0 failed)
- `cargo test --workspace --no-default-features`: **PASS**
- `cargo build --workspace --release`: **PASS**
- `vartadb --help`: **PASS** (`target/release/vartadb`, SHA-256: `82a3ba21b5d7d53a1afadc5d4fc85ac16a31b479fc192c99f91f7cb150e9004b`)
- `#![forbid(unsafe_code)]`: **PASS** across all 12 workspace crates (zero `unsafe` blocks).
- `cargo-deny` / `cargo-audit`: Not installed in local environment; `deny.toml` is configured for CI execution.

## Final Security Review (`SEC-01`–`SEC-12`)
- **TLS & Transport (`SEC-01`, `SEC-02`):** `rustls` TLS 1.3 default; non-loopback plaintext binds rejected (`sec01_rejects_plaintext_remote_and_untrusted_tls_client`); strict client cert verification.
- **Auth, Passwords & RBAC (`SEC-03`–`SEC-06`):** Argon2id owner bootstrap, login throttling, 256-bit CSPRNG `AuthToken` with TTL/revocation, deny-by-default collection RBAC, passwords never accepted via CLI flags (`--owner-password-file` / `--password-file` / stdin).
- **At-Rest Crypto & Key Hygiene (`SEC-07`–`SEC-09`):** `XChaCha20-Poly1305` AEAD with 192-bit OS CSPRNG nonces and AAD binding (`ADR-0005`), `ZeroizeOnDrop` key wrapper, symlink & `0o600` permission checks, fail-closed interior corruption detection, encrypted backup under separate key.
- **Query & Resource Safety (`SEC-10`–`SEC-12`):** Single-statement VQL enforcement, `$param` binding, unfiltered `set`/`delete` rejection, bounded parser/sort/affected-row/transaction quotas, redacted error responses and audit logs.

### Measured Benchmark Sample (`p1_bench`, release build, `aarch64-apple-darwin`, 2,000 docs ~900B)
- **Memory PK read (32 clients):** 144,856 ops/s | p50 = 144 us | p99 = 1,144 us (Target: ≥50k ops/s, p99 ≤5 ms — **PASS**)
- **Indexed range (100 results):** p50 = 913 us | p99 = 1,137 us (Target: p99 ≤30 ms — **PASS**)
- **Disk warm PK read (32 clients):** 77,340 ops/s | p50 = 238 us | p99 = 2,213 us (Target: ≥20k ops/s, p99 ≤10 ms — **PASS**)
- **Disk sync single-record write (8 clients):** 246 ops/s | p50 = 21,147 us | p99 = 124,999 us (Target: ≥500 ops/s, p99 ≤50 ms — **BELOW TARGET** on macOS APFS serialized `fsync`; group commit is deferred to P2 per PRD)

## Active Risks & Pending Owner Decisions
- **Multi-OS CI & Full 1M-doc / 60-min Soak:** Linux (`x86_64`, `aarch64`) and Windows (`x86_64`) native runs plus full 1M-doc / 60-min soak tests require CI / dedicated reference hardware.
- **Owner Decisions Pending:** Public VQL naming/versioning policy, and authorization before any remote push or release publication. (**License resolved:** Apache-2.0 for Core/SDKs + Commercial for Enterprise.)
