# VartaDB Known Limitations (P1 Developer Preview)

> **Release Status:** **P1 Developer Preview** — Intended for local evaluation, testing, and architectural feedback. **Not production-ready.**

---

## 1. Concurrency & Isolation Model
- **Snapshot Isolation (Not Serializable):** P1 MVCC provides Snapshot Isolation with first-committer-wins write-write conflict detection. Classic **write skew** across disjoint keys is possible under concurrent transactions unless serialized by the application.

## 2. Storage & Memory Footprint
- **Resident Working Set in RAM:** In P1 Disk mode, live MVCC collections and secondary indexes are held in memory and reconstructed from checkpoint + WAL replay at startup. Datasets must fit comfortably within available RAM.
- **Synchronous Per-Commit `fsync` (No Group Commit):** Each durable commit executes an individual `fsync`. On macOS APFS (`aarch64-apple-darwin`), measured single-record durable write throughput is **~246 ops/s** (p99 ~125 ms), which is below the 500 ops/s / 50 ms p99 target on that filesystem. Group commit is deferred to P2.

## 3. Scope Explicitly Deferred to P2–P4
The following features return `ErrorCode::UnsupportedVersion` or are not implemented in P1:
- **Distributed clustering / replication / sharding** (P1 is single-node, single-database).
- **SQL frontend**, `group_by`, aggregations, joins, full-text search, or vector search.
- **Unique or composite secondary indexes** (P1 supports non-unique single-field scalar indexes only).
- **Online schema migrations** and automatic background compaction throttling.
- **Multi-user management DDL** beyond the single one-time owner bootstrap and programmatic RBAC APIs.

## 4. Verification & Portability Caveats
- **Platform Verification:** Local development and benchmark verification were executed on `aarch64-apple-darwin` (macOS). Linux (`x86_64`, `aarch64`) and Windows (`x86_64`) compilation and tests are configured in `.github/workflows/ci.yml` and require CI runner execution.
- **Large-Scale Soak:** The `p1_bench` harness ran reproducibly on a 2,000-document sample; full 1M-document and 60-minute continuous soak tests require dedicated reference hardware / CI.

## 5. Pending Owner Decisions
- **License Selection:** Resolved — **Apache-2.0** for Core/SDKs + separate **Commercial License** for Enterprise/Cloud features (see `LICENSE` and `NOTICE`).
- **Public VQL Naming & Versioning Policy:** Final external branding/versioning policy for `.vql` is pending owner confirmation.
