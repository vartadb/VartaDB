//! Chunked, generation-fenced, AEAD-authenticated streaming live checkpoints (`ADR-0031`).
//!
//! Eliminates the `16 MiB` single-frame live `checkpoint.vdb` ceiling without raising
//! `DiskConfig::max_frame_bytes` or weakening integrity checks. Every chunk frame (`VDLC`)
//! and per-generation index frame (`VDLI`) stays strictly within `max_frame_bytes`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use varta_catalog::{CollectionDef, RuleDef, SequenceDef};
use varta_security::{sha256_hex, AeadCipher};
use varta_types::{Result, VartaError};

use crate::format::{
    decode_frame_with_version, encode_frame_with_version, FrameRead, FORMAT_VERSION_V2,
    MAGIC_MANIFEST,
};
use crate::journal::{CheckpointBranch, CheckpointState, CheckpointVersionEntry};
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

/// Streams and authenticates a `VDLI`/`VDLC` v2 live checkpoint through a caller-supplied
/// reader callback using a 64 KiB `BufReader` and bounded chunk-sized decrypt buffers.
///
/// Trailing chunks, `total_plain_bytes`, and the final SHA-256 chain digest are verified
/// strictly after `consume` returns `Ok`, guaranteeing fail-closed rejection of corrupted
/// or truncated trailing chunks even if the JSON payload ended early.
pub fn read_chunked_live_checkpoint_stream<T, F>(
    dir: &Path,
    index_file: &str,
    expected_seq: u64,
    expected_generation: u64,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
    consume: F,
) -> Result<T>
where
    F: FnOnce(&mut dyn Read) -> Result<T>,
{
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
    let result = {
        let mut buf_reader = BufReader::with_capacity(64 * 1024, &mut reader);
        consume(&mut buf_reader)?
    };
    // Ensure all trailing chunks and final chain digest are verified even if JSON ends early.
    reader.verify_trailing_done()?;
    Ok(result)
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
    read_chunked_live_checkpoint_stream(
        dir,
        index_file,
        expected_seq,
        expected_generation,
        max_frame_bytes,
        cipher,
        |reader| {
            let state: CheckpointState = serde_json::from_reader(reader).map_err(|e| {
                VartaError::corruption(format!("corrupt chunked checkpoint payload: {e}"))
            })?;
            if state.seq != expected_seq {
                return Err(VartaError::corruption(
                    "chunked checkpoint inner sequence mismatch",
                ));
            }
            Ok(state)
        },
    )
}

/// Lightweight metadata returned by [`stream_decode_checkpoint_json`] after streaming
/// every collection's `version_history` in bounded batches.
#[derive(Debug, Clone)]
pub struct StreamedCheckpointMeta {
    pub seq: u64,
    pub checkpoint_commit_seq: Option<u64>,
    pub collections: BTreeMap<String, CollectionDef>,
    pub legacy_docs: BTreeMap<String, Vec<String>>,
    pub branches: Vec<CheckpointBranch>,
    pub min_retained_seq: u64,
    pub rules: Vec<RuleDef>,
    pub sequences: Vec<SequenceDef>,
    pub idempotency_markers: Vec<(String, u64)>,
    pub idempotency_fingerprints: Vec<(String, String)>,
}

/// Streams a checkpoint JSON payload, invoking `on_collection_def` as each collection's
/// `def` arrives and `on_version_batch` in bounded batches of `batch_size` entries.
/// Handles arbitrary JSON field ordering (buffering `version_history` entries only if they
/// appear before `def`), rejects missing/mismatched/duplicate `seq`, and rejects trailing
/// non-whitespace bytes.
pub fn stream_decode_checkpoint_json<FDef, FVer>(
    reader: &mut dyn Read,
    expected_seq: u64,
    batch_size: usize,
    mut on_collection_def: FDef,
    mut on_version_batch: FVer,
) -> Result<StreamedCheckpointMeta>
where
    FDef: FnMut(&str, &CollectionDef) -> Result<()>,
    FVer: FnMut(&str, Vec<CheckpointVersionEntry>) -> Result<()>,
{
    use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
    use std::fmt;

    let effective_batch = batch_size.max(1);

    fn stash_err<E: de::Error>(slot: &mut Option<VartaError>, err: VartaError) -> E {
        let msg = err.message.clone();
        *slot = Some(err);
        de::Error::custom(msg)
    }

    struct VersionHistorySeed<'a, FVer> {
        coll_name: &'a str,
        def_ready: bool,
        batch_size: usize,
        on_version_batch: &'a mut FVer,
        pending: &'a mut Vec<CheckpointVersionEntry>,
        saw_any: &'a mut bool,
        err_slot: &'a mut Option<VartaError>,
    }

    impl<'de, FVer> DeserializeSeed<'de> for VersionHistorySeed<'_, FVer>
    where
        FVer: FnMut(&str, Vec<CheckpointVersionEntry>) -> Result<()>,
    {
        type Value = ();

        fn deserialize<D>(self, deserializer: D) -> std::result::Result<(), D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct VHVisitor<'a, FVer>(VersionHistorySeed<'a, FVer>);
            impl<'de, FVer> Visitor<'de> for VHVisitor<'_, FVer>
            where
                FVer: FnMut(&str, Vec<CheckpointVersionEntry>) -> Result<()>,
            {
                type Value = ();
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("checkpoint version_history array")
                }
                fn visit_seq<A>(self, mut seq: A) -> std::result::Result<(), A::Error>
                where
                    A: SeqAccess<'de>,
                {
                    let s = self.0;
                    let mut batch = Vec::with_capacity(if s.def_ready { s.batch_size } else { 0 });
                    while let Some(entry) = seq.next_element::<CheckpointVersionEntry>()? {
                        *s.saw_any = true;
                        if s.def_ready {
                            batch.push(entry);
                            if batch.len() >= s.batch_size {
                                let flush =
                                    std::mem::replace(&mut batch, Vec::with_capacity(s.batch_size));
                                if let Err(e) = (s.on_version_batch)(s.coll_name, flush) {
                                    return Err(stash_err(s.err_slot, e));
                                }
                            }
                        } else {
                            s.pending.push(entry);
                        }
                    }
                    if s.def_ready && !batch.is_empty() {
                        if let Err(e) = (s.on_version_batch)(s.coll_name, batch) {
                            return Err(stash_err(s.err_slot, e));
                        }
                    }
                    Ok(())
                }
            }
            deserializer.deserialize_seq(VHVisitor(self))
        }
    }

    struct CollEntrySeed<'a, FDef, FVer> {
        coll_name: &'a str,
        batch_size: usize,
        on_collection_def: &'a mut FDef,
        on_version_batch: &'a mut FVer,
        err_slot: &'a mut Option<VartaError>,
    }

    impl<'de, FDef, FVer> DeserializeSeed<'de> for CollEntrySeed<'_, FDef, FVer>
    where
        FDef: FnMut(&str, &CollectionDef) -> Result<()>,
        FVer: FnMut(&str, Vec<CheckpointVersionEntry>) -> Result<()>,
    {
        type Value = (CollectionDef, Vec<String>);

        fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct CEVisitor<'a, FDef, FVer>(CollEntrySeed<'a, FDef, FVer>);
            impl<'de, FDef, FVer> Visitor<'de> for CEVisitor<'_, FDef, FVer>
            where
                FDef: FnMut(&str, &CollectionDef) -> Result<()>,
                FVer: FnMut(&str, Vec<CheckpointVersionEntry>) -> Result<()>,
            {
                type Value = (CollectionDef, Vec<String>);
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("checkpoint collection object")
                }
                fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
                where
                    A: MapAccess<'de>,
                {
                    let s = self.0;
                    let mut def: Option<CollectionDef> = None;
                    let mut docs_canonical_json: Vec<String> = Vec::new();
                    let mut pending_versions: Vec<CheckpointVersionEntry> = Vec::new();
                    let mut saw_version_history = false;

                    while let Some(key) = map.next_key::<String>()? {
                        match key.as_str() {
                            "def" => {
                                if def.is_some() {
                                    return Err(de::Error::duplicate_field("def"));
                                }
                                let d: CollectionDef = map.next_value()?;
                                if let Err(e) = (s.on_collection_def)(s.coll_name, &d) {
                                    return Err(stash_err(s.err_slot, e));
                                }
                                if !pending_versions.is_empty() {
                                    let mut iter = pending_versions.drain(..);
                                    loop {
                                        let batch: Vec<_> =
                                            iter.by_ref().take(s.batch_size).collect();
                                        if batch.is_empty() {
                                            break;
                                        }
                                        if let Err(e) = (s.on_version_batch)(s.coll_name, batch) {
                                            return Err(stash_err(s.err_slot, e));
                                        }
                                    }
                                }
                                def = Some(d);
                            }
                            "docs_canonical_json" => {
                                let docs: Vec<String> = map.next_value()?;
                                if !saw_version_history {
                                    docs_canonical_json = docs;
                                }
                            }
                            "version_history" => {
                                let def_ready = def.is_some();
                                map.next_value_seed(VersionHistorySeed {
                                    coll_name: s.coll_name,
                                    def_ready,
                                    batch_size: s.batch_size,
                                    on_version_batch: s.on_version_batch,
                                    pending: &mut pending_versions,
                                    saw_any: &mut saw_version_history,
                                    err_slot: s.err_slot,
                                })?;
                                if saw_version_history {
                                    docs_canonical_json.clear();
                                    docs_canonical_json.shrink_to_fit();
                                }
                            }
                            _ => {
                                let _: IgnoredAny = map.next_value()?;
                            }
                        }
                    }

                    let def = def.ok_or_else(|| de::Error::missing_field("def"))?;
                    Ok((def, docs_canonical_json))
                }
            }
            deserializer.deserialize_map(CEVisitor(self))
        }
    }

    struct CollectionsMapSeed<'a, FDef, FVer> {
        batch_size: usize,
        on_collection_def: &'a mut FDef,
        on_version_batch: &'a mut FVer,
        err_slot: &'a mut Option<VartaError>,
    }

    impl<'de, FDef, FVer> DeserializeSeed<'de> for CollectionsMapSeed<'_, FDef, FVer>
    where
        FDef: FnMut(&str, &CollectionDef) -> Result<()>,
        FVer: FnMut(&str, Vec<CheckpointVersionEntry>) -> Result<()>,
    {
        type Value = (
            BTreeMap<String, CollectionDef>,
            BTreeMap<String, Vec<String>>,
        );

        fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct CMVisitor<'a, FDef, FVer>(CollectionsMapSeed<'a, FDef, FVer>);
            impl<'de, FDef, FVer> Visitor<'de> for CMVisitor<'_, FDef, FVer>
            where
                FDef: FnMut(&str, &CollectionDef) -> Result<()>,
                FVer: FnMut(&str, Vec<CheckpointVersionEntry>) -> Result<()>,
            {
                type Value = (
                    BTreeMap<String, CollectionDef>,
                    BTreeMap<String, Vec<String>>,
                );
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("checkpoint collections map")
                }
                fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
                where
                    A: MapAccess<'de>,
                {
                    let s = self.0;
                    let mut defs = BTreeMap::new();
                    let mut legacy_docs = BTreeMap::new();
                    while let Some(coll_name) = map.next_key::<String>()? {
                        let (def, docs) = map.next_value_seed(CollEntrySeed {
                            coll_name: &coll_name,
                            batch_size: s.batch_size,
                            on_collection_def: s.on_collection_def,
                            on_version_batch: s.on_version_batch,
                            err_slot: s.err_slot,
                        })?;
                        if !docs.is_empty() {
                            legacy_docs.insert(coll_name.clone(), docs);
                        }
                        defs.insert(coll_name, def);
                    }
                    Ok((defs, legacy_docs))
                }
            }
            deserializer.deserialize_map(CMVisitor(self))
        }
    }

    struct TopSeed<'a, FDef, FVer> {
        expected_seq: u64,
        batch_size: usize,
        on_collection_def: &'a mut FDef,
        on_version_batch: &'a mut FVer,
        err_slot: &'a mut Option<VartaError>,
    }

    impl<'de, FDef, FVer> DeserializeSeed<'de> for TopSeed<'_, FDef, FVer>
    where
        FDef: FnMut(&str, &CollectionDef) -> Result<()>,
        FVer: FnMut(&str, Vec<CheckpointVersionEntry>) -> Result<()>,
    {
        type Value = StreamedCheckpointMeta;

        fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct TopVisitor<'a, FDef, FVer>(TopSeed<'a, FDef, FVer>);
            impl<'de, FDef, FVer> Visitor<'de> for TopVisitor<'_, FDef, FVer>
            where
                FDef: FnMut(&str, &CollectionDef) -> Result<()>,
                FVer: FnMut(&str, Vec<CheckpointVersionEntry>) -> Result<()>,
            {
                type Value = StreamedCheckpointMeta;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("checkpoint state object")
                }
                fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
                where
                    A: MapAccess<'de>,
                {
                    let s = self.0;
                    let mut seq_opt: Option<u64> = None;
                    let mut checkpoint_commit_seq_opt: Option<Option<u64>> = None;
                    let mut collections = BTreeMap::new();
                    let mut legacy_docs = BTreeMap::new();
                    let mut branches = Vec::new();
                    let mut min_retained_seq = 0u64;
                    let mut rules = Vec::new();
                    let mut sequences = Vec::new();
                    let mut idempotency_markers = Vec::new();
                    let mut idempotency_fingerprints = Vec::new();

                    while let Some(key) = map.next_key::<String>()? {
                        match key.as_str() {
                            "seq" => {
                                if seq_opt.is_some() {
                                    return Err(de::Error::duplicate_field("seq"));
                                }
                                let v: u64 = map.next_value()?;
                                if v != s.expected_seq {
                                    return Err(stash_err(
                                        s.err_slot,
                                        VartaError::corruption(
                                            "checkpoint sequence mismatch against manifest",
                                        ),
                                    ));
                                }
                                seq_opt = Some(v);
                            }
                            "checkpoint_commit_seq" => {
                                if checkpoint_commit_seq_opt.is_some() {
                                    return Err(de::Error::duplicate_field(
                                        "checkpoint_commit_seq",
                                    ));
                                }
                                let v: Option<u64> = map.next_value()?;
                                checkpoint_commit_seq_opt = Some(v);
                            }
                            "collections" => {
                                let (defs, ldocs) = map.next_value_seed(CollectionsMapSeed {
                                    batch_size: s.batch_size,
                                    on_collection_def: s.on_collection_def,
                                    on_version_batch: s.on_version_batch,
                                    err_slot: s.err_slot,
                                })?;
                                collections = defs;
                                legacy_docs = ldocs;
                            }
                            "branches" => branches = map.next_value()?,
                            "min_retained_seq" => min_retained_seq = map.next_value()?,
                            "rules" => rules = map.next_value()?,
                            "sequences" => sequences = map.next_value()?,
                            "idempotency_markers" => idempotency_markers = map.next_value()?,
                            "idempotency_fingerprints" => {
                                idempotency_fingerprints = map.next_value()?
                            }
                            _ => {
                                let _: IgnoredAny = map.next_value()?;
                            }
                        }
                    }

                    let seq = seq_opt.ok_or_else(|| de::Error::missing_field("seq"))?;
                    Ok(StreamedCheckpointMeta {
                        seq,
                        checkpoint_commit_seq: checkpoint_commit_seq_opt.flatten(),
                        collections,
                        legacy_docs,
                        branches,
                        min_retained_seq,
                        rules,
                        sequences,
                        idempotency_markers,
                        idempotency_fingerprints,
                    })
                }
            }
            deserializer.deserialize_map(TopVisitor(self))
        }
    }

    let mut err_slot: Option<VartaError> = None;
    let mut de = serde_json::Deserializer::from_reader(reader);
    let seed = TopSeed {
        expected_seq,
        batch_size: effective_batch,
        on_collection_def: &mut on_collection_def,
        on_version_batch: &mut on_version_batch,
        err_slot: &mut err_slot,
    };
    let meta = match seed.deserialize(&mut de) {
        Ok(m) => m,
        Err(e) => {
            if let Some(ve) = err_slot {
                return Err(ve);
            }
            return Err(VartaError::corruption(format!(
                "corrupt checkpoint payload: {e}"
            )));
        }
    };
    de.end().map_err(|e| {
        VartaError::corruption(format!("trailing garbage in checkpoint payload: {e}"))
    })?;
    if meta.seq != expected_seq {
        return Err(VartaError::corruption(
            "checkpoint sequence mismatch against manifest",
        ));
    }
    Ok(meta)
}

/// Validates checkpoint JSON syntax, exact unique `seq` field match, and absence of trailing
/// non-whitespace bytes in bounded O(1) memory (used by streaming backup restore).
pub fn validate_checkpoint_json_seq_streaming<R: Read>(reader: R, expected_seq: u64) -> Result<()> {
    use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, Visitor};
    use std::fmt;

    struct SeqOnlySeed(u64);
    impl<'de> DeserializeSeed<'de> for SeqOnlySeed {
        type Value = u64;
        fn deserialize<D>(self, deserializer: D) -> std::result::Result<u64, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct SeqOnlyVisitor(u64);
            impl<'de> Visitor<'de> for SeqOnlyVisitor {
                type Value = u64;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("checkpoint state JSON object")
                }
                fn visit_map<A>(self, mut map: A) -> std::result::Result<u64, A::Error>
                where
                    A: MapAccess<'de>,
                {
                    let mut seq_opt = None;
                    while let Some(key) = map.next_key::<String>()? {
                        if key == "seq" {
                            if seq_opt.is_some() {
                                return Err(de::Error::duplicate_field("seq"));
                            }
                            let v: u64 = map.next_value()?;
                            if v != self.0 {
                                return Err(de::Error::custom(
                                    "chunked backup checkpoint sequence mismatch",
                                ));
                            }
                            seq_opt = Some(v);
                        } else {
                            let _: IgnoredAny = map.next_value()?;
                        }
                    }
                    seq_opt.ok_or_else(|| de::Error::missing_field("seq"))
                }
            }
            deserializer.deserialize_map(SeqOnlyVisitor(self.0))
        }
    }

    let mut de = serde_json::Deserializer::from_reader(reader);
    let seq = SeqOnlySeed(expected_seq)
        .deserialize(&mut de)
        .map_err(|e| VartaError::corruption(format!("corrupt chunked backup payload: {e}")))?;
    de.end().map_err(|e| {
        VartaError::corruption(format!("trailing garbage in chunked backup payload: {e}"))
    })?;
    if seq != expected_seq {
        return Err(VartaError::corruption(
            "chunked backup checkpoint sequence mismatch",
        ));
    }
    Ok(())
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample_json(seq: u64) -> String {
        format!(
            r#"{{"seq":{seq},"collections":{{"items":{{"def":{{"name":"items","schema":null,"indexes":{{}}}},"docs_canonical_json":[],"version_history":[{{"id":"a","seq":1,"doc_canonical_json":"{{\"_id\":\"a\",\"v\":1}}"}},{{"id":"b","seq":2,"doc_canonical_json":"{{\"_id\":\"b\",\"v\":2}}"}},{{"id":"c","seq":3,"doc_canonical_json":null}}]}}}},"branches":[],"min_retained_seq":0,"rules":[],"sequences":[],"idempotency_markers":[["r1",2]],"idempotency_fingerprints":[["r1","abc"]]}}"#
        )
    }

    #[test]
    fn stream_decode_checkpoint_handles_canonical_and_reversed_order_and_rejects_bad_inputs() {
        // Canonical order with batch_size=2 yields batches [2, 1].
        let payload = sample_json(7);
        let mut defs = Vec::new();
        let mut batch_sizes = Vec::new();
        let mut ids = Vec::new();
        let meta = stream_decode_checkpoint_json(
            &mut Cursor::new(payload.as_bytes()),
            7,
            2,
            |name, def| {
                defs.push((name.to_string(), def.name.clone()));
                Ok(())
            },
            |_name, batch| {
                batch_sizes.push(batch.len());
                for e in batch {
                    ids.push((e.id, e.seq, e.doc_canonical_json.is_some()));
                }
                Ok(())
            },
        )
        .expect("canonical stream decode");
        assert_eq!(meta.seq, 7);
        assert_eq!(meta.checkpoint_commit_seq, None);
        assert_eq!(defs, vec![("items".to_string(), "items".to_string())]);
        assert_eq!(batch_sizes, vec![2, 1]);
        assert_eq!(
            ids,
            vec![
                ("a".to_string(), 1, true),
                ("b".to_string(), 2, true),
                ("c".to_string(), 3, false),
            ]
        );
        assert_eq!(meta.idempotency_markers, vec![("r1".to_string(), 2)]);
        assert_eq!(
            meta.idempotency_fingerprints,
            vec![("r1".to_string(), "abc".to_string())]
        );

        // Positive: checkpoint_commit_seq present (canonical & reversed order) and explicit null.
        let with_cs = r#"{"seq":13,"checkpoint_commit_seq":5,"collections":{}}"#;
        let meta_cs = stream_decode_checkpoint_json(
            &mut Cursor::new(with_cs.as_bytes()),
            13,
            2,
            |_, _| Ok(()),
            |_, _| Ok(()),
        )
        .expect("canonical checkpoint_commit_seq");
        assert_eq!(meta_cs.seq, 13);
        assert_eq!(meta_cs.checkpoint_commit_seq, Some(5));

        let with_null_cs = r#"{"seq":13,"checkpoint_commit_seq":null,"collections":{}}"#;
        let meta_null_cs = stream_decode_checkpoint_json(
            &mut Cursor::new(with_null_cs.as_bytes()),
            13,
            2,
            |_, _| Ok(()),
            |_, _| Ok(()),
        )
        .expect("null checkpoint_commit_seq");
        assert_eq!(meta_null_cs.checkpoint_commit_seq, None);

        // Reversed key order: version_history before def, seq and checkpoint_commit_seq at end.
        let reversed = r#"{"collections":{"items":{"version_history":[{"id":"x","seq":4,"doc_canonical_json":"{\"_id\":\"x\"}"}],"def":{"name":"items","schema":null,"indexes":{}}}},"checkpoint_commit_seq":4,"seq":9}"#;
        let mut rev_ids = Vec::new();
        let meta2 = stream_decode_checkpoint_json(
            &mut Cursor::new(reversed.as_bytes()),
            9,
            2,
            |_, _| Ok(()),
            |_, batch| {
                for e in batch {
                    rev_ids.push(e.id);
                }
                Ok(())
            },
        )
        .expect("reversed stream decode");
        assert_eq!(meta2.seq, 9);
        assert_eq!(meta2.checkpoint_commit_seq, Some(4));
        assert_eq!(rev_ids, vec!["x".to_string()]);

        // Negative cases: missing seq, mismatched seq, duplicate seq, duplicate/invalid
        // checkpoint_commit_seq, trailing garbage.
        for bad in [
            r#"{"collections":{}}"#.to_string(),
            sample_json(8),
            r#"{"seq":7,"seq":7,"collections":{}}"#.to_string(),
            r#"{"seq":7,"checkpoint_commit_seq":null,"checkpoint_commit_seq":3,"collections":{}}"#
                .to_string(),
            r#"{"seq":7,"checkpoint_commit_seq":3,"checkpoint_commit_seq":3,"collections":{}}"#
                .to_string(),
            r#"{"seq":7,"checkpoint_commit_seq":"bad","collections":{}}"#.to_string(),
            format!("{} trailing", sample_json(7)),
            r#"{"seq":7,"collections":{"items":{"version_history":[]}}}"#.to_string(),
        ] {
            let err = stream_decode_checkpoint_json(
                &mut Cursor::new(bad.as_bytes()),
                7,
                2,
                |_, _| Ok(()),
                |_, _| Ok(()),
            )
            .unwrap_err();
            assert_eq!(err.code, varta_types::ErrorCode::Corruption);
        }

        // validate_checkpoint_json_seq_streaming positive & negative.
        validate_checkpoint_json_seq_streaming(Cursor::new(payload.as_bytes()), 7)
            .expect("valid seq streaming check");
        validate_checkpoint_json_seq_streaming(
            Cursor::new(format!("{}   \n", sample_json(7)).into_bytes()),
            7,
        )
        .expect("trailing whitespace allowed");
        for bad in [
            sample_json(9),
            r#"{"collections":{}}"#.to_string(),
            r#"{"seq":7,"seq":7,"collections":{}}"#.to_string(),
            format!("{} junk", sample_json(7)),
            "{broken".to_string(),
        ] {
            let err = validate_checkpoint_json_seq_streaming(Cursor::new(bad.into_bytes()), 7)
                .unwrap_err();
            assert_eq!(err.code, varta_types::ErrorCode::Corruption);
        }
    }
}
