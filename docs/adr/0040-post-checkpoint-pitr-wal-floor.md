# ADR-0040 — Trusted Checkpoint-Floor WAL Validation & Post-Checkpoint Targeted PITR

- **Status:** Implemented and integrated into RC11 (`p3/wave76-alpha2-rc11-final-qualification`, integrating Track C `2280ff0ce3` on top of `847818b644`); pre-freeze local checks & CI qualification tracked under `OD-P3-W76-001` pending Owner release approval
- **Date:** 2026-12-27
- **Supersedes / Extends:** [ADR-0036](0036-security-preserving-pitr.md) (closes post-checkpoint historical tail limitation inside a checkpointed backup's delta window; preserves all ADR-0036 security, symlink, AEAD, and fail-closed invariants)

## Context

Under ADR-0036 (`W71-PITR-SEQ-DRIFT` / Wave 73), two gaps remained in streaming backup & PITR:

1. **Post-checkpoint backup/WAL misalignment (`W73-PITR-POST-CKPT-01`):**
   - `Session::backup_chunked` always streamed the *current* in-memory MVCC state into `backup_chunk_*.vdb` (at `snap_seq = tx.snapshot_seq()`) while simultaneously copying live `wal.log`, which after a checkpoint contains only frames starting at `live_checkpoint_seq + 1`.
   - `stream_pitr_wal_restore` and `stream_pitr_wal_restore_by_commit_seq` hard-coded `expected_seq = 1`, so any post-checkpoint backup with writes after a checkpoint could not serve targeted PITR between the checkpoint floor and backup time (nor safely skip frames, because `backup_chunk_*.vdb` did not match the checkpointed base state).
2. **`target_commit_seq == 0` fail-open edge case (`backup_stream.rs:727-728`):**
   - `stream_pitr_wal_restore_by_commit_seq` initialized `reached_target = target_commit_seq == 0` and `matched_target = target_commit_seq == 0`, returning `Ok(0)` and emitting an empty WAL archive even on invalid caller arguments.

## Decision

### 1. Three Distinct Sequence Domains

Every backup and PITR operation MUST distinguish:

- **`checkpoint_seq` (physical WAL floor watermark):** The `DiskJournal` `Manifest::checkpoint_seq` (`j.last_seq().max(gc_last_seq).max(snap_seq)` at live checkpoint time). Live `wal.log` reclamation retains strictly `seq > checkpoint_seq`.
- **`wal_seq` (1-based physical WAL frame sequence):** The monotonic frame counter in `wal.log` / `wal_archive.log` (`EngineMetrics::latest_wal_seq`). Increments on DML, DDL, and sequence frames.
- **`commit_seq` (1-based strictly monotonic logical DML commit sequence):** `WalEntry::commit_seq` (`EngineMetrics::latest_commit_seq`). Increments only on committed DML transactions (`None` for DDL/sequence frames).

### 2. AEAD-Authenticated Archive Boundary in `BackupManifestV2`

`BackupManifestV2` (stored inside AEAD-authenticated `manifest.vdb`, magic `VDBM`, version `2`) gains four backward-compatible optional fields (`#[serde(default, skip_serializing_if = "Option::is_none")]`):

- `wal_archive_first_seq: Option<u64>` — First contiguous physical WAL frame sequence expected in `wal_archive_file` (`1` for base-0 backups; `checkpoint_seq + 1` for post-checkpoint delta backups).
- `wal_archive_last_seq: Option<u64>` — Last contiguous physical WAL frame sequence archived at backup time. When present, restore enforces exact EOF sequence equality to block frame-aligned tail truncation.
- `checkpoint_generation: Option<u64>` — Live checkpoint generation of the base checkpoint (`0` for base-0 or legacy v1 live checkpoints; `>= 1` for `VDLI` v2 chunked checkpoints).
- `checkpoint_commit_seq: Option<u64>` — Logical DML `CommitSeq` watermark captured inside the base checkpoint payload (`"checkpoint_commit_seq"` emitted by `stream_checkpoint_state_json`, ignored cleanly by older readers).

**Never guess the WAL floor from the first frame of `wal_archive.log`.** Restore enforces:

- Legacy **v1** backups (`FORMAT_VERSION = 1`): strictly require `expected_floor = 1` and emit v1 WAL-only live manifests on targeted PITR.
- Legacy **v2** backups (`wal_archive_first_seq == None`): strictly require `expected_floor = 1` (pre-ADR-0040 backups stored post-WAL snapshots, not base checkpoints).
- `wal_archive_file == None` with `wal_archive_first_seq.is_some()` or `wal_archive_last_seq.is_some()` → `ErrorCode::Corruption`.
- `wal_archive_first_seq == Some(0)` → `ErrorCode::Corruption`.
- `wal_archive_first_seq == Some(1)` → base-0 backup (`expected_floor = 1`, `base_commit_seq = 0`, targeted PITR emits v1 WAL-only manifest).
- `wal_archive_first_seq == Some(k)` with `k > 1` → post-checkpoint delta backup: requires `checkpoint_seq > 0` AND `k == checkpoint_seq + 1` (else `ErrorCode::Corruption`); `expected_floor = checkpoint_seq + 1`.
- When `wal_archive_last_seq == Some(last)`: requires `last >= expected_floor` and exact `actual_last_seq == last` at EOF (else `ErrorCode::Corruption`).

### 3. Consistent Base-Checkpoint + Contiguous Delta Backup Capture

`Session::backup_chunked` serializes against live `checkpoint()` via `checkpoint_mutex` and captures a consistent point under `checkpoint_write_gate.write()`. It MUST **not** acquire `idempotency_commit_gate` inside `checkpoint_write_gate.write()` (Defect C AB-BA deadlock fix: `commit_managed_with_request_id` acquires `idempotency_commit_gate → checkpoint_write_gate.read()`, and the exclusive write gate already blocks all in-flight commits and `idempotency` inserts). The global acyclic lock order is `idempotency_commit_gate → checkpoint_write_gate → txn_mgr → catalog → idempotency → journal → security_catalog_write_lock` (with `checkpoint_mutex` acquired strictly before `checkpoint_write_gate`, never under `idempotency_commit_gate`).

- **Base-0 live DB (`live_manifest.checkpoint_seq == 0` or `Memory` mode):** Streams MVCC state at `snap_seq` (emitting `"seq": snap_seq, "checkpoint_commit_seq": snap_seq`) and archives `wal.log` frames `1..=W` via `stream_wal_archive_after_seq(..., 0, ...)`. Sets `wal_archive_first_seq = Some(1)` (if non-empty), `checkpoint_generation = Some(0)`, `checkpoint_commit_seq = Some(snap_seq)`. Returns `Ok(snap_seq)`.
- **Checkpointed live DB (`live_manifest.checkpoint_seq = C > 0`):** Streams the authentic base checkpoint at `C` (`VDLI`/`VDLC` v2 via `read_chunked_live_checkpoint_stream`, or legacy v1 single-frame `ckpt_*.vdb`) verbatim into `ChunkedBackupWriter` (re-encrypting with `backup_key` in bounded RAM) while extracting `checkpoint_commit_seq` in O(1) memory via `validate_checkpoint_json_meta_streaming`. Archives `wal.log` frames strictly `> C` (skipping any pre-reclamation frames `<= C` and enforcing strict contiguity `C+1, C+2, ..., W`). Preserves backup-time `security_catalog.vdb` (`VDBSECC2`) per ADR-0036.
  - When `wal_archive.log` is empty (backup immediately after checkpoint): sets `wal_archive_file = None`, returns `Ok(C)`.
  - When `wal_archive.log` is non-empty (`C+1..=W`): sets `wal_archive_first_seq = Some(C + 1)`, `wal_archive_last_seq = Some(W)`, returns `Ok(snap_seq)`.

### 4. Post-Checkpoint Targeted & Full Restore Semantics

When `post_ckpt_delta == true` (`expected_floor = C + 1`, `C > 0`):

- **Full restore (`target_seq = None`):** Restores base checkpoint at `C` (preserving `checkpoint_seq = C` and `checkpoint_generation = manifest.checkpoint_generation.unwrap_or(1).max(1)`) plus validated contiguous WAL delta `C+1..=W` (re-encrypted with `target_key`), returning `last_dml_commit_seq.or(checkpoint_commit_seq).unwrap_or(last_wal_seq)`.
- **Targeted `wal_seq` restore (`restore_pitr_to_wal_seq` / `restore_pitr`):**
  - `target_wal_seq < C` → `ErrorCode::NotFound` before creating `target_dir`.
  - `target_wal_seq == C` → validates entire `wal_archive.log` from `C + 1` to EOF (no delta written), restores base checkpoint `C` + `checkpoint_generation` + `VDBSECC2`, returns `Ok(C)`.
  - `target_wal_seq > C` → restores base checkpoint `C` + validated contiguous `C+1..=target_wal_seq`, preserves `checkpoint_seq = C`, `checkpoint_generation`, indexes, unique indexes, sequences, G4 idempotency fingerprints, and `VDBSECC2`.
- **Targeted `commit_seq` restore (`restore_pitr_to_commit_seq`):**
  - Requires `manifest.checkpoint_commit_seq == Some(ckpt_cs)` (else `ErrorCode::UnsupportedVersion` — never guesses `ckpt_cs` from WAL frames).
  - `target_commit_seq < ckpt_cs` → `ErrorCode::NotFound` before creating `target_dir`.
  - `target_commit_seq >= ckpt_cs` → enforces `expected_floor = C + 1`, initializes `prev_commit_seq = ckpt_cs` (rejecting any frame with `cs == 0 || cs <= ckpt_cs || cs <= prev_commit_seq` as `Corruption`), rejects legacy DML frames lacking `commit_seq` (`UnsupportedVersion`), rejects torn tails / gaps / duplicates / frame-aligned truncation (`Corruption`), rejects unreachable targets (`NotFound`), emits `ckpt_C_g<gen>` + delta `wal.log` + v2 `manifest.vdb` (published strictly last after `security_catalog.vdb`, `security_catalog.initialized`, checkpoint chunks, and `wal.log` fsyncs).

### 5. Explicit `target_commit_seq == 0` Contract

Calling `restore_pitr_to_commit_seq(..., 0, ...)` or `stream_pitr_wal_restore_by_commit_seq[_from_floor](..., 0, ...)` unconditionally fails closed with `ErrorCode::InvalidQuery` before creating `target_dir` or staging any file. `CommitSeq` targets are 1-based; restoring an empty DB is not performed via `target_commit_seq == 0`.

Note: Existing test `crates/varta-core/tests/wave71_g7b_1m_targeted_pitr.rs:327` previously asserted `Ok(0)` for `target_commit_seq == 0` and is updated to assert `ErrorCode::InvalidQuery`. Existing test `crates/varta-core/tests/wave65_pitr_security_correctness.rs:834` previously asserted failure on post-checkpoint targeted tail restore (RC6 ADR-0036 limitation) and is updated to verify the new post-checkpoint targeted restore plus missing-segment fail-closed controls. Existing test `crates/varta-core/tests/wave72_hardening_and_pitr_matrix.rs:845` previously passed `backup()`'s return value (`checkpoint_seq`, WAL frame seq) to `restore_pitr_to_commit_seq` and is updated to pass `latest_commit_seq`.

### 6. Security & Durability Invariants

- `#![forbid(unsafe_code)]` across all touched crates and tests.
- All ADR-0036 checks remain enforced: missing/undeclared/corrupt/wrong-key/downgraded `security_catalog.vdb`, symlinks, unexpected extra chunk files, gaps, duplicates, out-of-order sequences, torn tails, `RestoreStagingGuard`, `TempFileGuard`, and `manifest.vdb`-last atomic publish ordering.
- Post-backup security changes (after backup `B` was taken) remain outside snapshot `B` and must be re-applied and verified by operators after restore (unchanged from ADR-0036).
- Targets strictly **before** the live checkpoint floor (historical pre-checkpoint state already reclaimed from `wal.log`) continue to fail closed (`ErrorCode::NotFound`). Full arbitrary history across reclaimed checkpoints requires an external continuous WAL archive store, which remains out of scope for this ADR.

### 7. Track C Remediation Notes (`2280ff0ce3`, Wave 75)

- **Defect A (`checkpoint_commit_seq` preserved across reopen):** `StreamedCheckpointMeta` and `stream_decode_checkpoint_json` (`crates/varta-storage/src/live_ckpt_stream.rs`) now parse and retain `"checkpoint_commit_seq"`. On reopen, `stream_apply_checkpoint_to_txn_mgr` passes `0` instead of physical `expected_seq` to `txn_mgr.restore_checkpoint_versions`, fails closed with `ErrorCode::Corruption` if `checkpoint_commit_seq > meta.seq` or `max_ver_seq > checkpoint_commit_seq`, and `Engine::open_blocking_shared` restores logical `latest_commit_seq` from `checkpoint_commit_seq.unwrap_or(ckpt.seq)`.
- **Defect B (duplicate-`null` JSON field rejection):** Both `validate_checkpoint_json_meta_streaming` (`crates/varta-storage/src/backup_stream.rs`) and `stream_decode_checkpoint_json` (`crates/varta-storage/src/live_ckpt_stream.rs`) store the parsed field in `Option<Option<u64>>`, rejecting duplicate `"checkpoint_commit_seq": null` followed by another value with `ErrorCode::Corruption`.
- **Defect C (`backup_chunked` AB-BA deadlock fix):** Removed the two redundant `idempotency_commit_gate.lock()` acquisitions inside `checkpoint_write_gate.write()` in `Session::backup_chunked` (matching `run_checkpoint_blocking`).
