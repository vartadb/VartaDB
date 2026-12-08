# ADR-0006: On-Disk Segment Format v2, Bounded Hybrid Cache, Group Commit, and P1→P2 Migration

- **Status:** Accepted
- **Date:** 2026-12-08
- **Phase:** Phase 2 (`M8`)

## Context

In Phase 1 (`M3`), VartaDB used a single-file checkpoint (`VDBC` v1) + WAL (`VDBW` v1) + Manifest (`VDBM` v1) model where all live MVCC collections and secondary indexes are loaded into RAM at startup. While simple and fast for datasets fitting in memory, this design:
1. Assumes the entire live dataset fits in RAM.
2. Executes an individual synchronous `fsync` per commit, limiting single-record write throughput on APFS/NVMe (~246 ops/s in `p1_bench`).

Phase 2 (`M8`) requires replacing the resident-RAM assumption with immutable indexed disk segments, a bounded hybrid block cache, streaming compaction, and group commit, while preserving a clean, fail-closed migration path from P1 v1 directories.

## Decision

### 1. Immutable Encrypted Disk Segments (`VDBS` v2)
- Introduce a new segment magic `VDBS` (`FORMAT_VERSION_V2 = 2`) stored under `segments/<level>_<segment_id>.vdb`.
- Each segment file consists of:
  1. **Fixed Data Blocks (default 16 KiB target plaintext):** Sorted by `(collection_id, key_bytes, commit_seq desc)`. Each block is framed using the existing 48-byte AEAD/CRC32 header (`XChaCha20-Poly1305` with 192-bit CSPRNG nonce and AAD binding `(magic, version=2, flags, block_id, payload_len)`).
  2. **Bloom Filter Block (optional per segment):** Fast negative point-lookup filter for `_id` keys.
  3. **Sparse Index Block:** Maps `(first_key_in_block) -> (file_offset, byte_len, block_id)` so point and range lookups read only the relevant block(s).
  4. **Segment Footer (fixed tail + CRC32 + AEAD):** Points to the sparse index and bloom filter offsets, plus `min_seq` / `max_seq` and entry count.
- **No partial/unauthenticated reads:** Every block read verifies CRC32 and AEAD tag before deserialization; any mismatch returns `ErrorCode::Corruption` (fail-closed).

### 2. Bounded Adaptive Hybrid Block Cache
- Add `HybridCacheConfig { max_cache_bytes: usize }` to `DiskConfig` (default e.g. 64 MiB).
- Decrypted data/index blocks are cached in a lock-sharded LRU/clock cache bounded strictly by `max_cache_bytes`.
- Eviction only drops clean, already-persisted blocks from RAM; dirty memtable/WAL state is never evicted before being flushed to a durable `VDBS` segment and referenced in the updated Manifest.

### 3. Streaming Compaction & Disk MVCC GC
- **L0 Flush:** When the active in-memory write buffer (memtable) exceeds `memtable_flush_bytes`, it is frozen and flushed to an immutable L0 `VDBS` segment, then `VDBM` manifest is atomically updated (`atomic_write_and_replace`).
- **Leveled / Size-Tiered Compaction:** A bounded background worker merges overlapping segments into higher levels using k-way streaming merge, keeping RAM usage `O(open_segment_blocks)` rather than `O(total_dataset)`.
- **MVCC GC:** During compaction, obsolete MVCC versions older than `min_active_snapshot_seq` (while preserving the latest version visible at `min_active_snapshot_seq`) and tombstones with no older live versions are reclaimed.

### 4. Group Commit (`fsync` Batching)
- Introduce `GroupCommitConfig { max_batch_wait_us: u64, max_batch_commits: usize }` in `DiskConfig`.
- Concurrent writers enqueue their encoded WAL frames into a commit queue; a single leader flushes the batch buffer to the WAL file, performs one `sync_file`, and notifies all waiting callers with their exact `commit_seq` (or `UNKNOWN_COMMIT` + `write_disabled` if `write`/`sync_file` fails).
- Preserves strict durability: no commit is acknowledged before its batch `fsync` succeeds.

### 5. Explicit P1 (v1) → P2 (v2) Migration Path
- Manifest `VDBM` supports `format_version = 1` (P1) and `format_version = 2` (P2).
- On opening a `v1` data directory with a P2 engine:
  - **Fail-closed by default** unless `allow_v1_migration = true` (or `vartadb migrate --data-dir ... --key-file ...` is invoked explicitly).
  - Migration replays `v1` checkpoint + WAL, writes initial `VDBS` v2 segment(s) + updated `VDBM` v2 manifest atomically, and retains a safety marker until verified.
  - Opening a `v2` directory with an older P1 binary continues to return `ErrorCode::UnsupportedVersion`.

## Consequences
- Datasets larger than configured RAM (`4x+`) can be queried and compacted without OOM.
- Single-record durable write throughput scales with concurrent writers via group commit without relaxing `fsync`.
- Zero `unsafe` code is required (`#![forbid(unsafe_code)]` preserved).
