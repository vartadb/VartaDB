//! Chunked, generation-fenced, AEAD-authenticated streaming live checkpoints (`ADR-0031`).
//!
//! Eliminates the `16 MiB` single-frame live `checkpoint.vdb` ceiling without raising
//! `DiskConfig::max_frame_bytes` or weakening integrity checks. Every chunk frame (`VDLC`)
//! and per-generation index frame (`VDLI`) stays strictly within `max_frame_bytes`.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use varta_security::{sha256_hex, AeadCipher};
use varta_types::{Result, VartaError};

use crate::format::{
    decode_frame_with_version, encode_frame_with_version, FrameRead, FORMAT_VERSION_V2,
    MAGIC_MANIFEST,
};
use crate::journal::CheckpointState;
use crate::platform::sync_dir;

/// Magic bytes for live checkpoint chunk frames.
pub const MAGIC_LIVE_CKPT_CHUNK: [u8; 4] = *b"VDLC";
/// Magic bytes for live checkpoint per-generation index frames.
pub const MAGIC_LIVE_CKPT_INDEX: [u8; 4] = *b"VDLI";
/// Default plaintext chunk size (4 MiB — strictly below default 16 MiB `max_frame_bytes`).
pub const DEFAULT_LIVE_CKPT_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Minimum allowed chunk size (1 KiB; useful for deterministic multi-chunk tests).
pub const MIN_LIVE_CKPT_CHUNK_BYTES: usize = 1024;
/// Maximum allowed chunk size (16 MiB).
pub const MAX_LIVE_CKPT_CHUNK_BYTES: usize = 16 * 1024 * 1024;
/// Hard upper bound on chunk count per generation (guards against manifest bombs).
pub const MAX_LIVE_CKPT_CHUNKS: usize = 65_536;

/// Metadata for a single live checkpoint chunk file recorded in [`LiveCheckpointIndex`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveChunkMeta {
    pub index: u64,
    pub file_name: String,
    pub plain_len: u64,
    pub sha256: String,
}

/// Authenticated per-generation index stored in `ckpt_<seq>_g<gen>.idx.vdb` (`VDLI` v2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveCheckpointIndex {
    pub format_version: u16,
    pub seq: u64,
    pub generation: u64,
    pub chunk_size_bytes: usize,
    pub total_plain_bytes: u64,
    pub chunk_chain_sha256: String,
    pub chunks: Vec<LiveChunkMeta>,
}

/// Authenticated header fields parsed from a `VDLC` v2 chunk envelope without copying `plain_bytes`.
#[derive(Debug)]
struct LiveChunkEnvelopeHeader {
    generation: u64,
    seq: u64,
    index: u64,
    prev_chain_sha256: String,
    plain_len: u64,
    plain_start: usize,
}

fn validate_chunk_size(chunk_size_bytes: usize) -> Result<usize> {
    if !(MIN_LIVE_CKPT_CHUNK_BYTES..=MAX_LIVE_CKPT_CHUNK_BYTES).contains(&chunk_size_bytes) {
        return Err(VartaError::invalid_query(format!(
            "live checkpoint chunk_size_bytes {chunk_size_bytes} outside {MIN_LIVE_CKPT_CHUNK_BYTES}..={MAX_LIVE_CKPT_CHUNK_BYTES}"
        )));
    }
    Ok(chunk_size_bytes)
}

fn advance_chain_hash(
    prev: &str,
    generation: u64,
    seq: u64,
    index: u64,
    plain_len: u64,
    chunk_sha256: &str,
) -> String {
    let mut material = Vec::with_capacity(prev.len() + 32 + chunk_sha256.len());
    material.extend_from_slice(prev.as_bytes());
    material.extend_from_slice(&generation.to_be_bytes());
    material.extend_from_slice(&seq.to_be_bytes());
    material.extend_from_slice(&index.to_be_bytes());
    material.extend_from_slice(&plain_len.to_be_bytes());
    material.extend_from_slice(chunk_sha256.as_bytes());
    sha256_hex(&material)
}

fn chunk_file_name(seq: u64, generation: u64, index: u64) -> String {
    format!("ckpt_{seq}_g{generation}_c{index:06}.vdb")
}

/// Returns the index file name for a v2 chunked live checkpoint generation.
pub fn live_ckpt_index_name(seq: u64, generation: u64) -> String {
    format!("ckpt_{seq}_g{generation}.idx.vdb")
}

fn atomic_write_fsync(tmp_path: &Path, final_path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = File::create(tmp_path).map_err(|e| {
        VartaError::storage_error(format!(
            "failed creating temp checkpoint file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    f.write_all(bytes).map_err(|e| {
        VartaError::storage_error(format!(
            "failed writing temp checkpoint file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    f.sync_all().map_err(|e| {
        VartaError::storage_error(format!(
            "failed syncing temp checkpoint file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    drop(f);
    fs::rename(tmp_path, final_path).map_err(|e| {
        VartaError::storage_error(format!(
            "failed renaming '{}' -> '{}': {e}",
            tmp_path.display(),
            final_path.display()
        ))
    })
}

/// Peeks the 2-byte little-endian format version of `manifest.vdb` without reading payload.
pub fn peek_live_manifest_version(manifest_path: &Path) -> Result<u16> {
    let mut f = File::open(manifest_path).map_err(|e| {
        VartaError::storage_error(format!(
            "failed opening manifest '{}': {e}",
            manifest_path.display()
        ))
    })?;
    let mut prefix = [0u8; 6];
    f.read_exact(&mut prefix)
        .map_err(|e| VartaError::corruption(format!("manifest header truncated: {e}")))?;
    if prefix[0..4] != MAGIC_MANIFEST {
        return Err(VartaError::corruption("invalid manifest magic bytes"));
    }
    Ok(u16::from_le_bytes([prefix[4], prefix[5]]))
}

/// Bounded-memory streaming `io::Write` sink producing encrypted `VDLC` v2 chunk files.
pub struct LiveCheckpointChunkWriter<'a> {
    dir: PathBuf,
    seq: u64,
    generation: u64,
    chunk_size_bytes: usize,
    max_frame_bytes: usize,
    cipher: Option<&'a AeadCipher>,
    buf: Vec<u8>,
    next_index: u64,
    total_plain_bytes: u64,
    chain_sha256: String,
    chunks: Vec<LiveChunkMeta>,
}

impl std::fmt::Debug for LiveCheckpointChunkWriter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveCheckpointChunkWriter")
            .field("dir", &self.dir)
            .field("seq", &self.seq)
            .field("generation", &self.generation)
            .field("chunk_size_bytes", &self.chunk_size_bytes)
            .field("next_index", &self.next_index)
            .field("total_plain_bytes", &self.total_plain_bytes)
            .finish()
    }
}

impl<'a> LiveCheckpointChunkWriter<'a> {
    fn new(
        dir: &Path,
        seq: u64,
        generation: u64,
        chunk_size_bytes: usize,
        max_frame_bytes: usize,
        cipher: Option<&'a AeadCipher>,
    ) -> Result<Self> {
        if generation == 0 {
            return Err(VartaError::invalid_query(
                "live checkpoint generation must be >= 1",
            ));
        }
        let chunk_size = validate_chunk_size(chunk_size_bytes)?;
        // Inner binary envelope binds generation, sequence, chunk index, and predecessor chain
        // digest inside the AEAD ciphertext without JSON byte-array expansion.
        Ok(Self {
            dir: dir.to_path_buf(),
            seq,
            generation,
            chunk_size_bytes: chunk_size,
            max_frame_bytes,
            cipher,
            buf: Vec::with_capacity(chunk_size),
            next_index: 0,
            total_plain_bytes: 0,
            chain_sha256: "GENESIS".to_string(),
            chunks: Vec::new(),
        })
    }

    fn flush_chunk(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        if self.chunks.len() >= MAX_LIVE_CKPT_CHUNKS {
            return Err(VartaError::resource_limit(format!(
                "live checkpoint chunk count exceeds MAX_LIVE_CKPT_CHUNKS ({MAX_LIVE_CKPT_CHUNKS})"
            )));
        }
        let idx = self.next_index;
        let plain_len = self.buf.len() as u64;
        let chunk_sha = sha256_hex(&self.buf);
        let prev_chain = self.chain_sha256.clone();

        // Compact binary envelope:
        // [gen: u64 LE][seq: u64 LE][idx: u64 LE][plain_len: u64 LE][prev_len: u16 LE][prev_bytes][plain_bytes]
        // Avoids JSON byte-array expansion while binding ordering and generation inside AEAD!
        let prev_bytes = prev_chain.as_bytes();
        let prev_len_u16 = u16::try_from(prev_bytes.len())
            .map_err(|_| VartaError::internal("chain hash exceeds u16::MAX"))?;
        let mut envelope = Vec::with_capacity(34 + prev_bytes.len() + self.buf.len());
        envelope.extend_from_slice(&self.generation.to_le_bytes());
        envelope.extend_from_slice(&self.seq.to_le_bytes());
        envelope.extend_from_slice(&idx.to_le_bytes());
        envelope.extend_from_slice(&plain_len.to_le_bytes());
        envelope.extend_from_slice(&prev_len_u16.to_le_bytes());
        envelope.extend_from_slice(prev_bytes);
        envelope.extend_from_slice(&self.buf);

        let frame = encode_frame_with_version(
            MAGIC_LIVE_CKPT_CHUNK,
            FORMAT_VERSION_V2,
            self.seq,
            &envelope,
            self.max_frame_bytes,
            self.cipher,
        )?;
        let fname = chunk_file_name(self.seq, self.generation, idx);
        let tmp_name = format!("{fname}.tmp");
        atomic_write_fsync(&self.dir.join(&tmp_name), &self.dir.join(&fname), &frame)?;

        self.chain_sha256 = advance_chain_hash(
            &self.chain_sha256,
            self.generation,
            self.seq,
            idx,
            plain_len,
            &chunk_sha,
        );
        self.total_plain_bytes = self.total_plain_bytes.saturating_add(plain_len);
        self.next_index = self.next_index.saturating_add(1);
        self.chunks.push(LiveChunkMeta {
            index: idx,
            file_name: fname,
            plain_len,
            sha256: chunk_sha,
        });
        self.buf.clear();
        Ok(())
    }

    fn finish(mut self) -> Result<(String, LiveCheckpointIndex)> {
        self.flush_chunk()?;
        let index = LiveCheckpointIndex {
            format_version: FORMAT_VERSION_V2,
            seq: self.seq,
            generation: self.generation,
            chunk_size_bytes: self.chunk_size_bytes,
            total_plain_bytes: self.total_plain_bytes,
            chunk_chain_sha256: self.chain_sha256,
            chunks: self.chunks,
        };
        let payload = serde_json::to_vec(&index)
            .map_err(|e| VartaError::internal(format!("failed encoding live ckpt index: {e}")))?;
        let frame = encode_frame_with_version(
            MAGIC_LIVE_CKPT_INDEX,
            FORMAT_VERSION_V2,
            self.seq,
            &payload,
            self.max_frame_bytes,
            self.cipher,
        )?;
        let idx_name = live_ckpt_index_name(self.seq, self.generation);
        let tmp_name = format!("{idx_name}.tmp");
        atomic_write_fsync(&self.dir.join(&tmp_name), &self.dir.join(&idx_name), &frame)?;
        sync_dir(&self.dir)?;
        Ok((idx_name, index))
    }
}

impl Write for LiveCheckpointChunkWriter<'_> {
    fn write(&mut self, mut input: &[u8]) -> io::Result<usize> {
        let total = input.len();
        while !input.is_empty() {
            let room = self.chunk_size_bytes - self.buf.len();
            let take = room.min(input.len());
            self.buf.extend_from_slice(&input[..take]);
            input = &input[take..];
            if self.buf.len() == self.chunk_size_bytes {
                self.flush_chunk().map_err(io::Error::other)?;
            }
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn decode_chunk_envelope_header(bytes: &[u8]) -> Result<LiveChunkEnvelopeHeader> {
    if bytes.len() < 34 {
        return Err(VartaError::corruption(
            "live checkpoint chunk envelope truncated",
        ));
    }
    let generation = u64::from_le_bytes(
        bytes[0..8]
            .try_into()
            .map_err(|_| VartaError::corruption("bad generation slice"))?,
    );
    let seq = u64::from_le_bytes(
        bytes[8..16]
            .try_into()
            .map_err(|_| VartaError::corruption("bad seq slice"))?,
    );
    let index = u64::from_le_bytes(
        bytes[16..24]
            .try_into()
            .map_err(|_| VartaError::corruption("bad index slice"))?,
    );
    let plain_len = u64::from_le_bytes(
        bytes[24..32]
            .try_into()
            .map_err(|_| VartaError::corruption("bad plain_len slice"))?,
    );
    let prev_len = usize::from(u16::from_le_bytes(
        bytes[32..34]
            .try_into()
            .map_err(|_| VartaError::corruption("bad prev_len slice"))?,
    ));
    let prev_end = 34usize
        .checked_add(prev_len)
        .ok_or_else(|| VartaError::corruption("prev_len overflow"))?;
    if bytes.len() < prev_end {
        return Err(VartaError::corruption(
            "live checkpoint chunk prev_chain truncated",
        ));
    }
    let prev_chain_sha256 = std::str::from_utf8(&bytes[34..prev_end])
        .map_err(|_| VartaError::corruption("invalid UTF-8 in chunk prev_chain"))?
        .to_string();
    if (bytes.len() - prev_end) as u64 != plain_len {
        return Err(VartaError::corruption(
            "live checkpoint chunk plain_len mismatch",
        ));
    }
    Ok(LiveChunkEnvelopeHeader {
        generation,
        seq,
        index,
        prev_chain_sha256,
        plain_len,
        plain_start: prev_end,
    })
}

/// Bounded-memory streaming `io::Read` source verifying every `VDLC` v2 chunk sequentially.
pub struct LiveCheckpointChunkReader<'a> {
    dir: PathBuf,
    index: LiveCheckpointIndex,
    max_frame_bytes: usize,
    cipher: Option<&'a AeadCipher>,
    next_chunk: usize,
    running_chain: String,
    read_bytes: u64,
    current_buf: Vec<u8>,
    current_pos: usize,
    verified_end: bool,
}

impl std::fmt::Debug for LiveCheckpointChunkReader<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveCheckpointChunkReader")
            .field("dir", &self.dir)
            .field("seq", &self.index.seq)
            .field("generation", &self.index.generation)
            .field("next_chunk", &self.next_chunk)
            .field("total_chunks", &self.index.chunks.len())
            .finish()
    }
}

impl<'a> LiveCheckpointChunkReader<'a> {
    fn load_next_chunk(&mut self) -> Result<bool> {
        if self.next_chunk >= self.index.chunks.len() {
            if !self.verified_end {
                if self.read_bytes != self.index.total_plain_bytes {
                    return Err(VartaError::corruption(format!(
                        "live checkpoint total_plain_bytes mismatch: read={} expected={}",
                        self.read_bytes, self.index.total_plain_bytes
                    )));
                }
                if self.running_chain != self.index.chunk_chain_sha256 {
                    return Err(VartaError::corruption(
                        "live checkpoint chain digest mismatch against index",
                    ));
                }
                self.verified_end = true;
            }
            return Ok(false);
        }

        let meta = &self.index.chunks[self.next_chunk];
        if meta.index != self.next_chunk as u64 {
            return Err(VartaError::corruption(format!(
                "live checkpoint chunk index out of order: got={} expected={}",
                meta.index, self.next_chunk
            )));
        }
        let expected_name = chunk_file_name(self.index.seq, self.index.generation, meta.index);
        if meta.file_name != expected_name {
            return Err(VartaError::corruption(format!(
                "live checkpoint chunk filename mismatch: got='{}' expected='{expected_name}'",
                meta.file_name
            )));
        }

        let path = self.dir.join(&meta.file_name);
        let f = File::open(&path).map_err(|e| {
            VartaError::corruption(format!(
                "missing live checkpoint chunk '{}': {e}",
                path.display()
            ))
        })?;
        let mut r = BufReader::new(f);
        let (frame_seq, payload) = match decode_frame_with_version(
            &mut r,
            MAGIC_LIVE_CKPT_CHUNK,
            FORMAT_VERSION_V2,
            self.max_frame_bytes,
            self.cipher,
        )? {
            FrameRead::Ok { seq, payload } => (seq, payload),
            FrameRead::Eof | FrameRead::TornTrailingWrite => {
                return Err(VartaError::corruption(format!(
                    "live checkpoint chunk '{}' is truncated or empty",
                    meta.file_name
                )));
            }
        };
        if frame_seq != self.index.seq {
            return Err(VartaError::corruption(
                "live checkpoint chunk frame sequence mismatch",
            ));
        }

        let env = decode_chunk_envelope_header(&payload)?;
        if env.generation != self.index.generation
            || env.seq != self.index.seq
            || env.index != meta.index
            || env.plain_len != meta.plain_len
            || env.prev_chain_sha256 != self.running_chain
        {
            return Err(VartaError::corruption(format!(
                "live checkpoint chunk '{}' failed authenticated ordering/generation check",
                meta.file_name
            )));
        }
        let actual_sha = sha256_hex(&payload[env.plain_start..]);
        if actual_sha != meta.sha256 {
            return Err(VartaError::corruption(format!(
                "live checkpoint chunk '{}' SHA-256 mismatch",
                meta.file_name
            )));
        }

        self.running_chain = advance_chain_hash(
            &self.running_chain,
            self.index.generation,
            self.index.seq,
            meta.index,
            meta.plain_len,
            &actual_sha,
        );
        self.read_bytes = self.read_bytes.saturating_add(meta.plain_len);
        // Reuse the decoded frame payload buffer directly instead of copying 4 MiB per chunk.
        self.current_buf = payload;
        self.current_pos = env.plain_start;
        self.next_chunk += 1;
        Ok(true)
    }

    fn verify_trailing_done(&mut self) -> Result<()> {
        while self.load_next_chunk()? {}
        Ok(())
    }
}

impl Read for LiveCheckpointChunkReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.current_pos >= self.current_buf.len() {
            let loaded = self.load_next_chunk().map_err(io::Error::other)?;
            if !loaded {
                return Ok(0);
            }
        }
        let avail = &self.current_buf[self.current_pos..];
        let take = avail.len().min(out.len());
        out[..take].copy_from_slice(&avail[..take]);
        self.current_pos += take;
        Ok(take)
    }
}

/// Streams arbitrary checkpoint payload bytes written by `write_fn` directly into
/// AEAD-encrypted `VDLC` v2 chunks + `VDLI` index using bounded `chunk_size_bytes` buffers.
pub fn write_chunked_live_checkpoint_with<F>(
    dir: &Path,
    seq: u64,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
    generation: u64,
    chunk_size_bytes: usize,
    write_fn: F,
) -> Result<(String, LiveCheckpointIndex)>
where
    F: FnOnce(&mut LiveCheckpointChunkWriter<'_>) -> Result<()>,
{
    let validated = validate_chunk_size(chunk_size_bytes)?;
    let effective_chunk = validated.min((max_frame_bytes / 2).max(MIN_LIVE_CKPT_CHUNK_BYTES));
    let mut writer = LiveCheckpointChunkWriter::new(
        dir,
        seq,
        generation,
        effective_chunk,
        max_frame_bytes,
        cipher,
    )?;
    write_fn(&mut writer)?;
    writer.finish()
}

/// Streams a [`CheckpointState`] directly into AEAD-encrypted `VDLC` v2 chunks + `VDLI` index
/// using bounded `chunk_size_bytes` buffer (never allocates full serialized JSON in RAM).
pub fn write_chunked_live_checkpoint(
    dir: &Path,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
    state: &CheckpointState,
    generation: u64,
    chunk_size_bytes: usize,
) -> Result<(String, LiveCheckpointIndex)> {
    write_chunked_live_checkpoint_with(
        dir,
        state.seq,
        max_frame_bytes,
        cipher,
        generation,
        chunk_size_bytes,
        |writer| {
            serde_json::to_writer(writer, state).map_err(|e| {
                VartaError::internal(format!("streaming checkpoint serialize error: {e}"))
            })
        },
    )
}

/// Reads and verifies the `VDLI` v2 live checkpoint index frame.
pub fn read_live_checkpoint_index(
    dir: &Path,
    index_file: &str,
    expected_seq: u64,
    expected_generation: u64,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) -> Result<LiveCheckpointIndex> {
    if expected_generation == 0 {
        return Err(VartaError::corruption(
            "live checkpoint generation must be >= 1",
        ));
    }
    let expected_name = live_ckpt_index_name(expected_seq, expected_generation);
    if index_file != expected_name {
        return Err(VartaError::corruption(format!(
            "live checkpoint index filename mismatch: got='{index_file}' expected='{expected_name}'"
        )));
    }
    let path = dir.join(index_file);
    let f = File::open(&path).map_err(|e| {
        VartaError::corruption(format!(
            "missing live checkpoint index '{}': {e}",
            path.display()
        ))
    })?;
    let mut r = BufReader::new(f);
    let (frame_seq, payload) = match decode_frame_with_version(
        &mut r,
        MAGIC_LIVE_CKPT_INDEX,
        FORMAT_VERSION_V2,
        max_frame_bytes,
        cipher,
    )? {
        FrameRead::Ok { seq, payload } => (seq, payload),
        FrameRead::Eof | FrameRead::TornTrailingWrite => {
            return Err(VartaError::corruption(
                "live checkpoint index is truncated or empty",
            ));
        }
    };
    let idx: LiveCheckpointIndex = serde_json::from_slice(&payload)
        .map_err(|e| VartaError::corruption(format!("corrupt live checkpoint index: {e}")))?;
    if idx.format_version != FORMAT_VERSION_V2
        || frame_seq != expected_seq
        || idx.seq != expected_seq
        || idx.generation != expected_generation
        || !(MIN_LIVE_CKPT_CHUNK_BYTES..=MAX_LIVE_CKPT_CHUNK_BYTES).contains(&idx.chunk_size_bytes)
        || idx.chunks.len() > MAX_LIVE_CKPT_CHUNKS
    {
        return Err(VartaError::corruption(
            "live checkpoint index metadata failed validation",
        ));
    }
    Ok(idx)
}

/// Streams and authenticates a [`CheckpointState`] from a `VDLI`/`VDLC` v2 live checkpoint
/// using bounded chunk-sized read buffers.
pub fn read_chunked_live_checkpoint(
    dir: &Path,
    index_file: &str,
    expected_seq: u64,
    expected_generation: u64,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) -> Result<CheckpointState> {
    let idx = read_live_checkpoint_index(
        dir,
        index_file,
        expected_seq,
        expected_generation,
        max_frame_bytes,
        cipher,
    )?;
    let mut reader = LiveCheckpointChunkReader {
        dir: dir.to_path_buf(),
        index: idx,
        max_frame_bytes,
        cipher,
        next_chunk: 0,
        running_chain: "GENESIS".to_string(),
        read_bytes: 0,
        current_buf: Vec::new(),
        current_pos: 0,
        verified_end: false,
    };
    let state: CheckpointState = serde_json::from_reader(&mut reader)
        .map_err(|e| VartaError::corruption(format!("corrupt chunked checkpoint payload: {e}")))?;
    // Ensure all trailing chunks and final chain digest are verified even if JSON ends early.
    reader.verify_trailing_done()?;
    if state.seq != expected_seq {
        return Err(VartaError::corruption(
            "chunked checkpoint inner sequence mismatch",
        ));
    }
    Ok(state)
}

fn parse_ckpt_seq_gen(name: &str) -> Option<(u64, u64)> {
    let rest = name.strip_prefix("ckpt_")?;
    let (seq_str, after_g) = rest.split_once("_g")?;
    if seq_str.is_empty() || !seq_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seq = seq_str.parse::<u64>().ok()?;
    let gen_len = after_g.bytes().take_while(|b| b.is_ascii_digit()).count();
    if gen_len == 0 {
        return None;
    }
    let gen = after_g[..gen_len].parse::<u64>().ok()?;
    let tail = &after_g.as_bytes()[gen_len..];
    if !tail.starts_with(b".") && !tail.starts_with(b"_") {
        return None;
    }
    Some((seq, gen))
}

/// Safely removes orphaned `ckpt_*.tmp` files, superseded live checkpoint generations strictly
/// older than `active_generation`, and same-generation files from a different `seq` when
/// `active_checkpoint_file` matches `active_generation`. Legacy v1 `ckpt_<seq>.vdb` files (no `_g`
/// token) and future generations (`gen > active_generation`) are intentionally preserved.
/// Must ONLY be invoked after `manifest.vdb` is atomically synced.
pub fn cleanup_orphan_live_checkpoints(
    dir: &Path,
    active_generation: u64,
    active_checkpoint_file: Option<&str>,
) -> usize {
    let active_seq_for_gen = active_checkpoint_file
        .and_then(parse_ckpt_seq_gen)
        .filter(|(_, g)| *g == active_generation)
        .map(|(s, _)| s);
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("ckpt_") {
            continue;
        }
        if active_checkpoint_file == Some(name_str) {
            continue;
        }
        // Always safe to delete leftover temp files from crashed checkpoints.
        if name_str.ends_with(".tmp") {
            if fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
            continue;
        }
        // Parse `ckpt_<seq>_g<gen>(.|_)*`: prune strictly older generations, or stale
        // mismatched-seq files from an aborted attempt at the same generation.
        if let Some((seq_num, gen_num)) = parse_ckpt_seq_gen(name_str) {
            let stale_older_gen = gen_num < active_generation;
            let stale_same_gen_diff_seq = gen_num == active_generation
                && active_seq_for_gen.is_some_and(|active_seq| seq_num != active_seq);
            if (stale_older_gen || stale_same_gen_diff_seq) && fs::remove_file(entry.path()).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}
