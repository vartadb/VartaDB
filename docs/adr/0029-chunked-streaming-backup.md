# ADR-0029 — Chunked Streaming Backup Format (`VDBK` v2)

- **Status:** Isolated prototype/candidate on `p3/wave62-streaming-backup` (Draft PR #24, `DO_NOT_MERGE`; **excluded from Alpha 2 RC3**)
- **Wave:** Wave 62 (Workstream 5 — Scalable Backup)

## Context

In Alpha 2 RC2/RC3, `Session::backup()` and `restore_pitr()` in `varta-core` hardcode `max_frame = 64 * 1024 * 1024` (64 MiB), serialize the entire `CheckpointState` into a single `Vec<u8>` frame (`backup.vdb`), and buffer the entire `wal_archive.log` in memory (`archived_bytes: Vec<u8>` / `wal_out: Vec<u8>`). At 1,000,000 documents (~103 MiB JSON checkpoint), `backup()` fails with a frame-size error.

## Decision

1. **New isolated `varta_storage::backup_stream` module (`MAGIC_BACKUP_CHUNK = b"VDBK"`, `BACKUP_FORMAT_CHUNKED_V2 = 2`):**
   - `ChunkedBackupWriter` implements `std::io::Write` and partitions serialized checkpoint bytes into bounded AEAD-encrypted chunk files (`backup_chunk_000000.vdb`, default **4 MiB**, allowed `1 KiB..=16 MiB`, capped at `MAX_BACKUP_CHUNKS = 65_536`).
   - Each chunk is CRC32-checked, AEAD-sealed with chunk index as frame `seq` (preventing reordering/swap attacks), `fsync`-ed to `.tmp`, and atomically renamed.
   - Chunks are linked via a SHA-256 hash chain (`GENESIS -> sha256(prev || index_be || plain_len_be || chunk_sha256)`) recorded inside `BackupManifestV2` (`manifest.vdb`, magic `VDBM`, version `2`).
   - `DiskJournal::open` continues rejecting `manifest.vdb` version `!= 1`, preventing accidental opening of a backup directory as a live DB.
2. **Streaming WAL archive & PITR restore:**
   - `stream_wal_archive` and `stream_pitr_wal_restore` process one WAL frame at a time with `BufReader`/`BufWriter` + `sync_all` + atomic rename, removing the whole-file `Vec<u8>` buffer.
3. **Backward compatibility & fail-closed validation:**
   - `restore_pitr` / `restore_backup` inspect `manifest.vdb` version via `peek_manifest_version`: v1 single-frame `backup.vdb` continues restoring cleanly; v2 streams via `ChunkedBackupReader`, rejecting wrong keys, tampered bytes, truncated chunks, missing chunks, reordered chunks, and unexpected extra `backup_chunk_*.vdb` files.

## Known Limitation / Follow-Up

- Live on-disk checkpoints (`ckpt_<seq>.vdb`) remain single-frame v1 in this isolated branch (`restore_pitr` sizes the restored checkpoint `max_frame` to `payload.len().max(64 MiB)`). Converting live `ckpt_<seq>.vdb` and `Engine::open` to chunked streaming checkpoints (eliminating `serde_json::from_reader` heap peak as well) is tracked as a separate future milestone.
