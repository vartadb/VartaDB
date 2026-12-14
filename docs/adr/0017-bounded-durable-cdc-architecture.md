# ADR-0017: Bounded Durable CDC Architecture (`OD-119`)

- **Status:** `ACCEPTED` *(Phase 2.6 T11 Release Blocker Remediation)*
- **Date:** `2026-12-14`
- **Owner / Scope:** `varta-core`, `varta-server` (`OD-117`, `OD-119`, `OD-120`)

## Context
`Engine::cdc_log` stored every committed `CdcEvent` (including full `Document` maps) in an unbounded `Vec<CdcEvent>`, causing ~5.2 GiB RSS in 300s `ycsb_mem` (`~820k` writes) and ~740 MiB RSS in 300s `ycsb_disk` (`~105k` writes), with no consumer offsets, no gap detection, and no crash-safe CDC recovery.

## Decision
1. **Dedicated Bounded `CdcStore` (`crates/varta-core/src/cdc.rs`):** Replaces `Vec<CdcEvent>` with a dedicated bounded store decoupled from WAL checkpoint truncation so WAL compaction never truncates active CDC retention windows.
2. **Dual Memory Bounds:** Enforces `max_memory_events` (default `16_384`) and `max_memory_bytes` (default `16 MiB`), evicting oldest events from the in-memory ring while tracking `earliest_memory_seq` and `earliest_available_seq`.
3. **Committed-Only & Commit-Ordered:** Events are published exclusively inside `CoreDurabilityHook::persist_commit` after WAL/commit sequencing succeeds (`CdcOp::Put` / `CdcOp::Delete`); rolled-back and uncommitted writes are never published.
4. **Durable Change Segments (`DurabilityMode::Disk`):** Writes committed `CdcEvent`s to rotated, checksummed (and AEAD-encrypted when `encryption_key` is set) segment files under `<data_dir>/cdc/cdc_<seq>.seg` bounded by `max_segment_bytes` and `max_retained_segments`.
5. **Persistent Consumer Offsets, Replay & Explicit Gap Detection:**
   - Supports multiple named consumers (`consumer_id`) with atomic (`temp + fsync + rename`) offset persistence (`<data_dir>/cdc/offsets.json` on `Disk`), tenant-scoped.
   - `Session::cdc_since(after_seq, limit)` is preserved for backward compatibility (reading from memory + durable segments), while `Session::cdc_poll(consumer_id, after_seq, limit)` and `Session::cdc_commit_offset(consumer_id, seq)` return `CdcPollResult { events, gap_detected, earliest_available_seq, latest_seq }`.
   - If `after_seq + 1 < earliest_available_seq` (and `earliest_available_seq > 1`), `gap_detected` explicitly reports `CdcGap { requested_after_seq, earliest_available_seq }`; no silent event loss is ever masked.
   - Delivery guarantee is **at-least-once** within the configured retention window (not claimed as exactly-once).
6. **Slow-Consumer Backpressure:** Configurable `max_consumer_lag_events` and `CdcBackpressurePolicy` (`ReturnError`, `EvictWithGap`).
7. **Security:** Tenant isolation (`TenantManager::authorize_tenant_access`), `Permission::Read`, and `RowFieldPolicy::apply_to_row` are enforced identically on all CDC read paths.
