# ADR-0031 — Chunked, Generation-Fenced, Streaming Live Checkpoints (`VDLC` / `VDLI` v2)

- **Status:** Prototype implemented on isolated branch `p3/wave64-chunked-live-checkpoint` (pending Owner review; **not** in frozen RC4 `77581faabe`)
- **Wave:** Wave 64 (`OD-P3-W64-001`, Track A)
- **Related:** `ADR-0028` (atomic WAL payload fingerprints), `ADR-0029` (chunked streaming backup `VDBK` v2), Wave 63 1M-doc backup finding (`frame payload length 103238892 exceeds bound 16777280`)

## 1. Problem Statement
In RC3 (`050dd05bc0`) and frozen RC4 (`77581faabe`):
- Live checkpoints serialize the entire `CheckpointState` into one contiguous `Vec<u8>` via `serde_json::to_vec` and encode it as a single `VDBC` v1 frame capped by `DiskConfig::max_frame_bytes` (**default `16 MiB`**).
- When a dataset exceeds ~16 MiB serialized checkpoint JSON (e.g., 1,000,000 documents = `~103 MiB`), `write_checkpoint_artifact()` fails with `ResourceLimit`, or `DiskJournal::open()` fails with `Corruption: frame payload length ... exceeds bound 16777280` unless operators manually raise `max_frame_bytes` to `256 MiB`.
- In `auto_maintenance`, repeated checkpoint failures leave the WAL unreclaimed, growing disk usage and reopen recovery time without bound.
- Raising `max_frame_bytes` globally is **not** an acceptable fix: it weakens DoS framing bounds and still buffers 100% of serialized JSON in RAM.

## 2. Design — Chunked Streaming Live Checkpoints (v2)
### A. On-Disk Layout (Flat Directory, Cross-Platform NTFS/POSIX)
- Chunk frames: `ckpt_<seq>_g<gen>_c<idx:06>.vdb` (magic `VDLC`, version `2`, default plaintext chunk `4 MiB`, bounded `1 KiB..=16 MiB`, max `65,536` chunks = `256 GiB`).
- Per-generation index: `ckpt_<seq>_g<gen>.idx.vdb` (magic `VDLI`, version `2`), storing `seq`, `generation`, `chunk_size_bytes`, `total_plain_bytes`, `chunk_chain_sha256`, and ordered `Vec<LiveChunkMeta { index, file_name, plain_len, sha256 }>`.
- Authoritative manifest: `manifest.vdb` (magic `VDBM`, version `2`), with `checkpoint_file = Some("ckpt_<seq>_g<gen>.idx.vdb")`, `checkpoint_generation = gen`, `checkpoint_chunked = true`.
- `max_frame_bytes` stays **strictly at its `16 MiB` default** — every individual chunk frame and index frame is strictly bounded below `16 MiB`.

### B. Bounded-Memory Streaming Serialization & Deserialization
- `LiveCheckpointChunkWriter` implements `std::io::Write` with a fixed `chunk_size_bytes` (`4 MiB`) reusable buffer. `serde_json::to_writer(&mut writer, state)` flushes, authenticates, encrypts, `fsync`s, and atomically renames each chunk as the buffer fills — **zero full-snapshot `Vec<u8>` allocation**.
- `LiveCheckpointChunkReader` implements `std::io::Read`, decrypting and verifying **one chunk at a time** as `serde_json::from_reader` consumes the JSON stream.

### C. AEAD Integrity, Authenticated Chunk Ordering & Generation Fencing
- Outer binary framing protects every `VDLC`/`VDLI`/`VDBM` frame with header-bound AAD (`magic`, `version=2`, `flags`, `seq`, `ciphertext_len`), IEEE CRC-32, and ChaCha20-Poly1305.
- Inside each encrypted `VDLC` chunk ciphertext, a `LiveChunkEnvelope` binds `(generation, seq, index, prev_chain_sha256, plain_bytes)` — cryptographically preventing:
  - Cross-generation replay (splicing chunk `i` from generation `g1` into generation `g2`).
  - Cross-sequence replay.
  - Chunk reordering/swapping or duplication.
- `chain = H(prev_chain || gen_be || seq_be || index_be || plain_len_be || chunk_sha256)` is verified both incrementally during streaming read and against `LiveCheckpointIndex.chunk_chain_sha256`.
- `manifest.checkpoint_generation` is strictly monotonic; `DiskJournal::open` fails closed on `generation == 0` for v2, `encrypted` mismatch, `seq` mismatch, missing/truncated/corrupted/reordered/duplicated chunks, or wrong AEAD key.

### D. Backward-Compatible Recovery & Automatic Promotion
- `DiskJournal::open` peeks the 2-byte frame version of `manifest.vdb`:
  - Version `1`: exact legacy `VDBC` v1 single-frame recovery path (unchanged).
  - Version `2`: authenticated chunked streaming recovery path (`VDLI` + `VDLC`).
- `write_checkpoint_artifact_auto()` streams via `LiveCheckpointChunkWriter` whenever serialized JSON exceeds `min(chunk_size, max_frame_bytes / 2)` (default `4 MiB`), keeping tiny legacy checkpoints compatible with v1 tests while **transparently protecting all datasets `>4 MiB` (including `>16 MiB`, `>64 MiB`, and 1M+ docs) under default `max_frame_bytes = 16 MiB`**.

### E. Sequence-Bounded WAL Reclamation & Crash Consistency
- Write order:
  1. Write & `fsync` each `ckpt_<seq>_g<gen>_c<idx>.tmp` → atomic rename to `.vdb`.
  2. Write & `fsync` `ckpt_<seq>_g<gen>.idx.tmp` → atomic rename to `.idx.vdb`.
  3. Honor `Failpoint::BeforeManifestReplace` (proving crash before step 4 leaves previous generation authoritative).
  4. Write & `fsync` `manifest.tmp` → atomic rename to `manifest.vdb` + `sync_dir`.
  5. Reclaim WAL entries strictly `<= ckpt_seq` (preserving all concurrent commits `seq > ckpt_seq`).
  6. Safely remove orphaned `ckpt_*.tmp` and strictly older generation files (`gen < active_gen`) **only after** step 4 completes.
- Crash recovery ignores unreferenced temp/orphan files from aborted future generations and never deletes active-generation files or `wal.log`.

## 3. Incremental Checkpoint Feasibility Analysis (Future ADR)
Full-snapshot chunked streaming (`VDLC` v2) solves the `16 MiB` ceiling and full-JSON RAM spike immediately with minimal crash-surface risk. For multi-tens-of-gigabytes datasets where rewriting unchanged collections on every checkpoint becomes I/O-bound, a future ADR (`ADR-0032+`) should layer **incremental checkpoints** onto immutable P2 `VDBS` segments:
- Track per-collection `dirty_since_seq` / content-addressed segment IDs.
- Store unchanged collection snapshots by immutable segment digest reference in `VDLI` v3 (ref-counted GC only after no active manifest or branch pins the digest).
- Keep full-snapshot `VDLC` v2 as the periodic compaction baseline to bound recovery fan-in.

## 4. Consequences
- Positive: Default-config (`16 MiB` `max_frame_bytes`) encrypted reopen works for `>16 MiB`, `>64 MiB`, and 1M+ document datasets; bounded `4 MiB` streaming frame buffer; zero new dependencies; zero `Cargo.lock` change; 100% v1 backward compatibility.
- Trade-off: `serde_json::from_reader` still hydrates the in-memory `CheckpointState` map (full memory reduction of in-engine MVCC tables requires paged/LSM table loading in a future storage phase).
