# ADR-0016: Durable Bounded Chained Audit Log (`OD-118`)

- **Status:** `ACCEPTED` *(Phase 2.6 T11 Release Blocker Remediation)*
- **Date:** `2026-12-14`
- **Owner / Scope:** `varta-security`, `varta-core` (`OD-117`, `OD-118`, `OD-120`)

## Context
`ChainedAuditLog` originally stored all `ChainedAuditEntry` records in an unbounded `Vec<ChainedAuditEntry>`, causing ~11–12 GiB RSS growth during 15M-op `ycsb_mem` benchmarks. A fixed `65,536`-entry in-memory ring buffer reduced RSS by 60.6%, but silently discarded evicted entries when no durable spillover existed—violating PRD V6 audit retention requirements under sustained workloads.

## Decision
1. **Dual-Bounded In-Memory Ring Buffer:** `ChainedAuditLog` enforces both `max_entries` (default `16_384`) and `max_bytes` (default `16 MiB` estimated heap+struct footprint) using `VecDeque<ChainedAuditEntry>` plus `anchor_seq` and `anchor_prev_hash`.
2. **Explicit Retention & Durability Policies (`AuditRetentionPolicy`):**
   - `MemoryBounded` (default for `DurabilityMode::Memory`): Ephemeral ring buffer; exposes `earliest_retained_seq` and `evicted_entries`. Never claims durable retention of evicted history.
   - `DurableSegments` (default for `DurabilityMode::Disk`): Appends every entry to rotated, checksummed (and AEAD-encrypted when `DiskConfig::encryption_key` is set) segment files under `<data_dir>/audit/audit_<seq>.seg` with configurable `max_segment_bytes`, `max_retained_segments`, and `AuditSyncPolicy` (`SyncEveryEvent`, `SyncWritesAndSecurity`, `Buffered`).
3. **Verification Contract:**
   - `verify_chain()` verifies the retained in-memory suffix starting from `(anchor_seq, anchor_prev_hash)` and reports `retained_since_seq`—never claiming suffix verification proves expired/archived history.
   - `verify_durable_audit_chain()` reads and cryptographically verifies all retained durable audit segments on disk, failing closed with `ErrorCode::Corruption` on any linkage or payload tampering.
4. **Backpressure & Disk-Full Behavior:** If durable segment append fails (e.g. `ENOSPC`, read-only FS, or failpoint), `append()` returns `ErrorCode::StorageError` rather than silently dropping required durable audit events.
5. **Observability & Access Control:** `audit_stats()` exposes `queue_entries`, `queue_bytes`, `durable_written_seq`, `lag_entries`, `evicted_entries`, and `earliest_retained_seq`. Reads remain restricted to authorized `Admin` principals (`Session::audit_chain_snapshot`).
