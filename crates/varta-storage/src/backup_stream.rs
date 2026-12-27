//! Versioned, AEAD-encrypted, bounded-memory chunked streaming backup & restore (`ADR-0029`).
//!
//! Eliminates the 64 MiB single-frame ceiling in `backup()` / `restore_pitr()` by splitting
//! serialized checkpoint state into fixed-cap AEAD-encrypted `VDBK` v2 chunks chained by
//! SHA-256 digests (`GENESIS -> H(chain || index || len || chunk_sha256)`), and streaming
//! WAL archives frame-by-frame without buffering the entire archive in memory.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use varta_security::{sha256_hex, AeadCipher};
use varta_types::{Result, VartaError};

use crate::format::{
    decode_frame, decode_frame_with_version, encode_frame, encode_frame_with_version, FrameRead,
    MAGIC_MANIFEST, MAGIC_WAL,
};
use crate::journal::{StorageOp, WalEntry};

/// Magic bytes for chunked backup frames.
pub const MAGIC_BACKUP_CHUNK: [u8; 4] = *b"VDBK";
/// Format version for chunked backup manifests & frames (`backup.vdb` v1 remains readable).
pub const BACKUP_FORMAT_CHUNKED_V2: u16 = 2;
/// Default chunk plaintext size (4 MiB).
pub const DEFAULT_BACKUP_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Minimum allowed chunk plaintext size (1 KiB; useful for deterministic multi-chunk tests).
pub const MIN_BACKUP_CHUNK_BYTES: usize = 1024;
/// Maximum allowed chunk plaintext size (16 MiB).
pub const MAX_BACKUP_CHUNK_BYTES: usize = 16 * 1024 * 1024;
/// Hard upper bound on chunk count to guard against manifest bombs (256 GiB at 4 MiB chunks).
pub const MAX_BACKUP_CHUNKS: usize = 65_536;

/// Metadata for a single encrypted backup chunk file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupChunkMeta {
    pub index: u64,
    pub file_name: String,
    pub plain_len: u64,
    pub sha256: String,
}

/// Version 2 chunked backup manifest stored inside `manifest.vdb` (magic `VDBM`, version `2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifestV2 {
    pub format_version: u16,
    pub encrypted: bool,
    pub checkpoint_seq: u64,
    pub chunk_size_bytes: usize,
    pub total_payload_bytes: u64,
    pub chunk_chain_sha256: String,
    pub chunks: Vec<BackupChunkMeta>,
    pub wal_archive_file: Option<String>,
    pub has_security_catalog: bool,
}

/// Summary returned by [`ChunkedBackupWriter::finish`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupStreamSummary {
    pub total_payload_bytes: u64,
    pub chunk_chain_sha256: String,
    pub chunks: Vec<BackupChunkMeta>,
}

fn validate_chunk_size(chunk_size_bytes: usize) -> Result<usize> {
    if !(MIN_BACKUP_CHUNK_BYTES..=MAX_BACKUP_CHUNK_BYTES).contains(&chunk_size_bytes) {
        return Err(VartaError::invalid_query(format!(
            "backup chunk_size_bytes {chunk_size_bytes} outside allowed range {MIN_BACKUP_CHUNK_BYTES}..={MAX_BACKUP_CHUNK_BYTES}"
        )));
    }
    Ok(chunk_size_bytes)
}

fn advance_chain_hash(prev: &str, index: u64, plain_len: u64, chunk_sha256: &str) -> String {
    let mut material = Vec::with_capacity(prev.len() + 16 + chunk_sha256.len());
    material.extend_from_slice(prev.as_bytes());
    material.extend_from_slice(&index.to_be_bytes());
    material.extend_from_slice(&plain_len.to_be_bytes());
    material.extend_from_slice(chunk_sha256.as_bytes());
    sha256_hex(&material)
}

fn atomic_write_file(tmp_path: &Path, final_path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = File::create(tmp_path).map_err(|e| {
        VartaError::storage_error(format!(
            "failed creating temp backup file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    f.write_all(bytes).map_err(|e| {
        VartaError::storage_error(format!(
            "failed writing temp backup file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    f.sync_all().map_err(|e| {
        VartaError::storage_error(format!(
            "failed syncing temp backup file '{}': {e}",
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
    })?;
    if let Some(parent) = final_path.parent() {
        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        crate::platform::sync_dir(dir)?;
    }
    Ok(())
}

/// Peeks the 2-byte little-endian frame version from `manifest.vdb` without loading its payload.
pub fn peek_manifest_version(manifest_path: &Path) -> Result<u16> {
    let mut f = File::open(manifest_path).map_err(|e| {
        VartaError::not_found(format!(
            "backup manifest not found at '{}': {e}",
            manifest_path.display()
        ))
    })?;
    let mut prefix = [0u8; 6];
    f.read_exact(&mut prefix)
        .map_err(|e| VartaError::corruption(format!("backup manifest header truncated: {e}")))?;
    if prefix[0..4] != MAGIC_MANIFEST {
        return Err(VartaError::corruption(
            "invalid backup manifest magic bytes",
        ));
    }
    Ok(u16::from_le_bytes([prefix[4], prefix[5]]))
}

/// Writes an AEAD-encrypted (or explicit plaintext) `BackupManifestV2` atomically.
pub fn write_backup_manifest_v2(
    dest_dir: &Path,
    manifest: &BackupManifestV2,
    cipher: Option<&AeadCipher>,
) -> Result<()> {
    if manifest.chunks.len() > MAX_BACKUP_CHUNKS {
        return Err(VartaError::resource_limit(format!(
            "backup chunk count {} exceeds MAX_BACKUP_CHUNKS ({MAX_BACKUP_CHUNKS})",
            manifest.chunks.len()
        )));
    }
    let payload = serde_json::to_vec(manifest)
        .map_err(|e| VartaError::internal(format!("backup v2 manifest encode error: {e}")))?;
    let frame = encode_frame_with_version(
        MAGIC_MANIFEST,
        BACKUP_FORMAT_CHUNKED_V2,
        manifest.checkpoint_seq,
        &payload,
        MAX_BACKUP_CHUNK_BYTES,
        cipher,
    )?;
    atomic_write_file(
        &dest_dir.join("manifest.tmp"),
        &dest_dir.join("manifest.vdb"),
        &frame,
    )
}

/// Reads and verifies a `BackupManifestV2` from `manifest.vdb`.
pub fn read_backup_manifest_v2(
    backup_dir: &Path,
    cipher: Option<&AeadCipher>,
) -> Result<BackupManifestV2> {
    let f = File::open(backup_dir.join("manifest.vdb"))
        .map_err(|e| VartaError::not_found(format!("backup manifest not found: {e}")))?;
    let mut reader = BufReader::new(f);
    match decode_frame_with_version(
        &mut reader,
        MAGIC_MANIFEST,
        BACKUP_FORMAT_CHUNKED_V2,
        MAX_BACKUP_CHUNK_BYTES,
        cipher,
    )? {
        FrameRead::Ok { seq, payload } => {
            let m: BackupManifestV2 = serde_json::from_slice(&payload)
                .map_err(|e| VartaError::corruption(format!("corrupt backup v2 manifest: {e}")))?;
            if m.format_version != BACKUP_FORMAT_CHUNKED_V2 || m.checkpoint_seq != seq {
                return Err(VartaError::corruption(
                    "backup v2 manifest version or sequence mismatch",
                ));
            }
            if m.chunks.len() > MAX_BACKUP_CHUNKS {
                return Err(VartaError::corruption(
                    "backup v2 manifest exceeds MAX_BACKUP_CHUNKS",
                ));
            }
            if m.encrypted != cipher.is_some() {
                return Err(VartaError::corruption(
                    "backup v2 manifest encryption flag mismatch",
                ));
            }
            Ok(m)
        }
        FrameRead::Eof | FrameRead::TornTrailingWrite => {
            Err(VartaError::corruption("backup v2 manifest is truncated"))
        }
    }
}

/// Streaming writer that partitions bytes into bounded AEAD-encrypted `VDBK` v2 chunk files.
#[derive(Debug)]
pub struct ChunkedBackupWriter<'a> {
    dest_dir: PathBuf,
    chunk_size_bytes: usize,
    cipher: Option<&'a AeadCipher>,
    buf: Vec<u8>,
    next_index: u64,
    total_payload_bytes: u64,
    chain_sha256: String,
    chunks: Vec<BackupChunkMeta>,
}

impl<'a> ChunkedBackupWriter<'a> {
    /// Creates a new chunked writer targeting `dest_dir`.
    pub fn new(
        dest_dir: impl AsRef<Path>,
        chunk_size_bytes: usize,
        cipher: Option<&'a AeadCipher>,
    ) -> Result<Self> {
        let cap = validate_chunk_size(chunk_size_bytes)?;
        Ok(Self {
            dest_dir: dest_dir.as_ref().to_path_buf(),
            chunk_size_bytes: cap,
            cipher,
            buf: Vec::with_capacity(cap.min(64 * 1024)),
            next_index: 0,
            total_payload_bytes: 0,
            chain_sha256: "GENESIS".to_string(),
            chunks: Vec::new(),
        })
    }

    fn flush_chunk(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        if self.chunks.len() >= MAX_BACKUP_CHUNKS {
            return Err(VartaError::resource_limit(format!(
                "backup exceeded MAX_BACKUP_CHUNKS ({MAX_BACKUP_CHUNKS})"
            )));
        }
        let idx = self.next_index;
        let plain_len = self.buf.len() as u64;
        let sha = sha256_hex(&self.buf);
        let file_name = format!("backup_chunk_{idx:06}.vdb");
        let tmp_name = format!("backup_chunk_{idx:06}.tmp");
        let frame = encode_frame_with_version(
            MAGIC_BACKUP_CHUNK,
            BACKUP_FORMAT_CHUNKED_V2,
            idx,
            &self.buf,
            self.chunk_size_bytes,
            self.cipher,
        )?;
        atomic_write_file(
            &self.dest_dir.join(tmp_name),
            &self.dest_dir.join(&file_name),
            &frame,
        )?;
        self.chain_sha256 = advance_chain_hash(&self.chain_sha256, idx, plain_len, &sha);
        self.total_payload_bytes = self.total_payload_bytes.saturating_add(plain_len);
        self.chunks.push(BackupChunkMeta {
            index: idx,
            file_name,
            plain_len,
            sha256: sha,
        });
        self.next_index = idx.saturating_add(1);
        self.buf.clear();
        Ok(())
    }

    /// Flushes any remaining partial chunk and returns the final manifest summary.
    pub fn finish(mut self) -> Result<BackupStreamSummary> {
        self.flush_chunk()?;
        if self.chunks.is_empty() {
            return Err(VartaError::corruption(
                "cannot finish empty chunked backup stream",
            ));
        }
        Ok(BackupStreamSummary {
            total_payload_bytes: self.total_payload_bytes,
            chunk_chain_sha256: self.chain_sha256,
            chunks: self.chunks,
        })
    }
}

impl Write for ChunkedBackupWriter<'_> {
    fn write(&mut self, mut src: &[u8]) -> io::Result<usize> {
        let total = src.len();
        while !src.is_empty() {
            let room = self.chunk_size_bytes.saturating_sub(self.buf.len());
            if room == 0 {
                self.flush_chunk()
                    .map_err(|e| io::Error::other(e.to_string()))?;
                continue;
            }
            let take = room.min(src.len());
            self.buf.extend_from_slice(&src[..take]);
            src = &src[take..];
            if self.buf.len() == self.chunk_size_bytes {
                self.flush_chunk()
                    .map_err(|e| io::Error::other(e.to_string()))?;
            }
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Streaming reader that verifies chunk order, length, CRC32, AEAD tag, SHA-256,
/// chain digest, and absence of unexpected extra chunk files (`ADR-0029`).
#[derive(Debug)]
pub struct ChunkedBackupReader<'a> {
    backup_dir: PathBuf,
    manifest: &'a BackupManifestV2,
    cipher: Option<&'a AeadCipher>,
    next_chunk_pos: usize,
    cur_buf: Vec<u8>,
    cur_offset: usize,
    total_read: u64,
    chain_sha256: String,
    finished: bool,
}

impl<'a> ChunkedBackupReader<'a> {
    /// Creates a verifying streaming reader for `manifest` in `backup_dir`.
    pub fn new(
        backup_dir: impl AsRef<Path>,
        manifest: &'a BackupManifestV2,
        cipher: Option<&'a AeadCipher>,
    ) -> Result<Self> {
        let _ = validate_chunk_size(manifest.chunk_size_bytes)?;
        let dir = backup_dir.as_ref().to_path_buf();

        // Fail closed on unexpected extra `backup_chunk_*.vdb` files.
        let expected: BTreeSet<&str> = manifest
            .chunks
            .iter()
            .map(|c| c.file_name.as_str())
            .collect();
        for entry in fs::read_dir(&dir)
            .map_err(|e| VartaError::storage_error(format!("failed reading backup dir: {e}")))?
        {
            let entry = entry.map_err(|e| {
                VartaError::storage_error(format!("failed scanning backup dir entry: {e}"))
            })?;
            let fname = entry.file_name();
            let s = fname.to_string_lossy();
            if s.starts_with("backup_chunk_")
                && s.ends_with(".vdb")
                && !expected.contains(s.as_ref())
            {
                return Err(VartaError::corruption(format!(
                    "unexpected extra backup chunk file '{s}' in backup directory"
                )));
            }
        }

        Ok(Self {
            backup_dir: dir,
            manifest,
            cipher,
            next_chunk_pos: 0,
            cur_buf: Vec::new(),
            cur_offset: 0,
            total_read: 0,
            chain_sha256: "GENESIS".to_string(),
            finished: false,
        })
    }

    fn load_next_chunk(&mut self) -> Result<bool> {
        if self.next_chunk_pos >= self.manifest.chunks.len() {
            return Ok(false);
        }
        let expected_idx = self.next_chunk_pos as u64;
        let meta = &self.manifest.chunks[self.next_chunk_pos];
        if meta.index != expected_idx {
            return Err(VartaError::corruption(format!(
                "backup chunk index mismatch: expected {expected_idx}, got {}",
                meta.index
            )));
        }
        let expected_name = format!("backup_chunk_{expected_idx:06}.vdb");
        if meta.file_name != expected_name {
            return Err(VartaError::corruption(format!(
                "backup chunk filename mismatch: expected '{expected_name}', got '{}'",
                meta.file_name
            )));
        }
        let chunk_path = self.backup_dir.join(&meta.file_name);
        let f = File::open(&chunk_path).map_err(|e| {
            VartaError::corruption(format!("missing backup chunk '{}': {e}", meta.file_name))
        })?;
        let mut reader = BufReader::new(f);
        let (seq, payload) = match decode_frame_with_version(
            &mut reader,
            MAGIC_BACKUP_CHUNK,
            BACKUP_FORMAT_CHUNKED_V2,
            self.manifest.chunk_size_bytes,
            self.cipher,
        )? {
            FrameRead::Ok { seq, payload } => (seq, payload),
            FrameRead::Eof | FrameRead::TornTrailingWrite => {
                return Err(VartaError::corruption(format!(
                    "backup chunk '{}' is truncated",
                    meta.file_name
                )));
            }
        };
        if seq != meta.index {
            return Err(VartaError::corruption(format!(
                "backup chunk '{}' sequence mismatch (reordered?): expected {}, got {seq}",
                meta.file_name, meta.index
            )));
        }
        if payload.len() as u64 != meta.plain_len {
            return Err(VartaError::corruption(format!(
                "backup chunk '{}' length mismatch: expected {}, got {}",
                meta.file_name,
                meta.plain_len,
                payload.len()
            )));
        }
        let actual_sha = sha256_hex(&payload);
        if actual_sha != meta.sha256 {
            return Err(VartaError::corruption(format!(
                "backup chunk '{}' SHA-256 verification failed",
                meta.file_name
            )));
        }
        self.chain_sha256 =
            advance_chain_hash(&self.chain_sha256, meta.index, meta.plain_len, &actual_sha);
        self.total_read = self.total_read.saturating_add(meta.plain_len);
        self.cur_buf = payload;
        self.cur_offset = 0;
        self.next_chunk_pos += 1;
        Ok(true)
    }

    /// Consumes any remaining chunks (if needed) and verifies total length and chain digest.
    pub fn verify_complete(&mut self) -> Result<()> {
        while self.next_chunk_pos < self.manifest.chunks.len() {
            let _ = self.load_next_chunk()?;
        }
        if !self.finished {
            if self.total_read != self.manifest.total_payload_bytes {
                return Err(VartaError::corruption(format!(
                    "backup total payload length mismatch: expected {}, got {}",
                    self.manifest.total_payload_bytes, self.total_read
                )));
            }
            if self.chain_sha256 != self.manifest.chunk_chain_sha256 {
                return Err(VartaError::corruption(
                    "backup chunk chain SHA-256 mismatch",
                ));
            }
            self.finished = true;
        }
        Ok(())
    }
}

impl Read for ChunkedBackupReader<'_> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.cur_offset < self.cur_buf.len() {
                let avail = &self.cur_buf[self.cur_offset..];
                let take = avail.len().min(dst.len());
                dst[..take].copy_from_slice(&avail[..take]);
                self.cur_offset += take;
                return Ok(take);
            }
            match self.load_next_chunk() {
                Ok(true) => continue,
                Ok(false) => return Ok(0),
                Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, e.to_string())),
            }
        }
    }
}

struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Streams WAL frames from `src_wal` to `dest_wal` one frame at a time without buffering
/// the entire WAL archive in RAM. Returns the number of frames copied.
///
/// Fails closed on truncated/torn trailing frames so corrupt WAL tails are never silently
/// archived, and fsyncs the parent directory after atomic publication.
pub fn stream_wal_archive(
    src_wal: &Path,
    dest_wal: &Path,
    src_cipher: Option<&AeadCipher>,
    dest_cipher: Option<&AeadCipher>,
    max_wal_frame_bytes: usize,
) -> Result<u64> {
    let in_file = File::open(src_wal)
        .map_err(|e| VartaError::storage_error(format!("failed opening WAL for archive: {e}")))?;
    let mut reader = BufReader::new(in_file);
    let tmp_path = dest_wal.with_extension("tmp");
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    let out_file = File::create(&tmp_path).map_err(|e| {
        VartaError::storage_error(format!("failed creating WAL archive temp file: {e}"))
    })?;
    let mut writer = BufWriter::new(out_file);
    let mut copied = 0u64;

    loop {
        match decode_frame(&mut reader, MAGIC_WAL, max_wal_frame_bytes, src_cipher)? {
            FrameRead::Ok { seq, payload } => {
                let re_framed =
                    encode_frame(MAGIC_WAL, seq, &payload, max_wal_frame_bytes, dest_cipher)?;
                writer.write_all(&re_framed).map_err(|e| {
                    VartaError::storage_error(format!("failed writing WAL archive: {e}"))
                })?;
                copied = copied.saturating_add(1);
            }
            FrameRead::Eof => break,
            FrameRead::TornTrailingWrite => {
                return Err(VartaError::corruption(
                    "WAL contains truncated or torn trailing frame; refusing incomplete archive",
                ));
            }
        }
    }

    if copied == 0 {
        drop(writer);
        return Ok(0);
    }
    writer
        .flush()
        .map_err(|e| VartaError::storage_error(format!("failed flushing WAL archive: {e}")))?;
    let inner = writer
        .into_inner()
        .map_err(|e| VartaError::storage_error(format!("failed finalizing WAL archive: {e}")))?;
    inner
        .sync_all()
        .map_err(|e| VartaError::storage_error(format!("failed syncing WAL archive: {e}")))?;
    drop(inner);
    fs::rename(&tmp_path, dest_wal)
        .map_err(|e| VartaError::storage_error(format!("failed publishing WAL archive: {e}")))?;
    tmp_guard.disarm();
    if let Some(parent) = dest_wal.parent() {
        let sync_parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        crate::platform::sync_dir(sync_parent)?;
    }
    Ok(copied)
}

/// Streams PITR WAL frames `1..=target_seq` directly to `dest_wal` without buffering in RAM.
///
/// Fails closed if:
/// - the archive contains any sequence gap, duplicate, out-of-order frame, or missing initial
///   segment (must start at sequence `1` for base-0 WAL replay),
/// - the archive contains a truncated/torn trailing frame or corrupt frame, or
/// - `target_seq` is unreachable (the archive ends before `target_seq`).
///
/// Returns `target_seq` on success after fsyncing both the WAL file and its parent directory.
pub fn stream_pitr_wal_restore(
    wal_archive: &Path,
    dest_wal: &Path,
    target_seq: u64,
    backup_cipher: Option<&AeadCipher>,
    target_cipher: Option<&AeadCipher>,
    max_wal_frame_bytes: usize,
) -> Result<u64> {
    let in_file = File::open(wal_archive)
        .map_err(|e| VartaError::storage_error(format!("failed opening WAL archive: {e}")))?;
    let mut reader = BufReader::new(in_file);
    let tmp_path = dest_wal.with_extension("tmp");
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    let out_file = File::create(&tmp_path).map_err(|e| {
        VartaError::storage_error(format!("failed creating restored WAL temp file: {e}"))
    })?;
    let mut writer = BufWriter::new(out_file);
    let mut expected_seq = 1u64;
    let mut last_seq = 0u64;

    loop {
        match decode_frame(&mut reader, MAGIC_WAL, max_wal_frame_bytes, backup_cipher)? {
            FrameRead::Ok { seq, payload } => {
                if seq != expected_seq {
                    return Err(VartaError::corruption(format!(
                        "WAL archive sequence gap, duplicate, or missing segment: expected {expected_seq}, got {seq}"
                    )));
                }
                if seq <= target_seq {
                    let frame =
                        encode_frame(MAGIC_WAL, seq, &payload, max_wal_frame_bytes, target_cipher)?;
                    writer.write_all(&frame).map_err(|e| {
                        VartaError::storage_error(format!("failed writing restored WAL: {e}"))
                    })?;
                    last_seq = seq;
                }
                expected_seq = expected_seq
                    .checked_add(1)
                    .ok_or_else(|| VartaError::corruption("WAL archive sequence overflow"))?;
            }
            FrameRead::Eof => break,
            FrameRead::TornTrailingWrite => {
                return Err(VartaError::corruption(
                    "WAL archive contains truncated or torn trailing frame",
                ));
            }
        }
    }

    if last_seq != target_seq {
        return Err(VartaError::not_found(format!(
            "target_seq {target_seq} is unreachable in WAL archive (highest contiguous sequence is {last_seq})"
        )));
    }

    writer
        .flush()
        .map_err(|e| VartaError::storage_error(format!("failed flushing restored WAL: {e}")))?;
    let inner = writer
        .into_inner()
        .map_err(|e| VartaError::storage_error(format!("failed finalizing restored WAL: {e}")))?;
    inner
        .sync_all()
        .map_err(|e| VartaError::storage_error(format!("failed syncing restored WAL: {e}")))?;
    drop(inner);
    fs::rename(&tmp_path, dest_wal)
        .map_err(|e| VartaError::storage_error(format!("failed publishing restored WAL: {e}")))?;
    tmp_guard.disarm();
    if let Some(parent) = dest_wal.parent() {
        let sync_parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        crate::platform::sync_dir(sync_parent)?;
    }
    Ok(last_seq)
}

fn wal_entry_has_dml_op(entry: &WalEntry) -> bool {
    entry.ops.iter().any(|op| {
        matches!(
            op,
            StorageOp::PutRecord { .. }
                | StorageOp::DeleteRecord { .. }
                | StorageOp::BranchPutRecord { .. }
                | StorageOp::BranchDeleteRecord { .. }
                | StorageOp::IdempotencyMarker { .. }
        )
    })
}

/// Streams PITR WAL frames up to and including logical DML `target_commit_seq`
/// (`EngineMetrics::latest_commit_seq`) directly to `dest_wal` without buffering in RAM.
///
/// Unlike [`stream_pitr_wal_restore`] (which indexes 1-based WAL frame numbers), this
/// function matches `WalEntry::commit_seq`, ensuring DDL and sequence frames never shift
/// the recovery target or silently truncate committed transactions (`W71-PITR-SEQ-DRIFT`).
///
/// Fails closed if:
/// - any frame contains a WAL sequence gap, duplicate, torn tail, or corrupt payload,
/// - any frame containing DML lacks `commit_seq` (legacy pre-RC8 WAL format),
/// - `commit_seq` values are zero or non-strictly-monotonic, or
/// - `target_commit_seq` is not reached by the archive.
pub fn stream_pitr_wal_restore_by_commit_seq(
    wal_archive: &Path,
    dest_wal: &Path,
    target_commit_seq: u64,
    backup_cipher: Option<&AeadCipher>,
    target_cipher: Option<&AeadCipher>,
    max_wal_frame_bytes: usize,
) -> Result<u64> {
    let in_file = File::open(wal_archive)
        .map_err(|e| VartaError::storage_error(format!("failed opening WAL archive: {e}")))?;
    let mut reader = BufReader::new(in_file);
    let tmp_path = dest_wal.with_extension("tmp");
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    let out_file = File::create(&tmp_path).map_err(|e| {
        VartaError::storage_error(format!("failed creating restored WAL temp file: {e}"))
    })?;
    let mut writer = BufWriter::new(out_file);

    let mut expected_seq = 1u64;
    let mut prev_commit_seq = 0u64;
    let mut highest_commit_seq = 0u64;
    let mut reached_target = target_commit_seq == 0;
    let mut matched_target = target_commit_seq == 0;

    loop {
        match decode_frame(&mut reader, MAGIC_WAL, max_wal_frame_bytes, backup_cipher)? {
            FrameRead::Ok { seq, payload } => {
                if seq != expected_seq {
                    return Err(VartaError::corruption(format!(
                        "WAL archive sequence gap, duplicate, or missing segment: expected {expected_seq}, got {seq}"
                    )));
                }
                let entry: WalEntry = serde_json::from_slice(&payload).map_err(|e| {
                    VartaError::corruption(format!("corrupt WAL entry JSON at frame {seq}: {e}"))
                })?;
                if entry.seq != seq {
                    return Err(VartaError::corruption(format!(
                        "WAL entry seq mismatch at frame {seq}: payload seq {}",
                        entry.seq
                    )));
                }
                let write_frame = match entry.commit_seq {
                    Some(cs) => {
                        if cs == 0 || cs <= prev_commit_seq {
                            return Err(VartaError::corruption(format!(
                                "WAL archive commit_seq must be strictly monotonic and >= 1 (frame {seq}: {cs} after {prev_commit_seq})"
                            )));
                        }
                        prev_commit_seq = cs;
                        highest_commit_seq = cs;
                        if cs == target_commit_seq {
                            matched_target = true;
                            reached_target = true;
                            true
                        } else if cs < target_commit_seq {
                            true
                        } else {
                            reached_target = true;
                            false
                        }
                    }
                    None => {
                        if wal_entry_has_dml_op(&entry) {
                            return Err(VartaError::unsupported(format!(
                                "WAL frame {seq} contains DML without commit_seq metadata (legacy WAL format); use restore_pitr_to_wal_seq"
                            )));
                        }
                        !reached_target
                    }
                };
                if write_frame {
                    let frame =
                        encode_frame(MAGIC_WAL, seq, &payload, max_wal_frame_bytes, target_cipher)?;
                    writer.write_all(&frame).map_err(|e| {
                        VartaError::storage_error(format!("failed writing restored WAL: {e}"))
                    })?;
                }
                expected_seq = expected_seq
                    .checked_add(1)
                    .ok_or_else(|| VartaError::corruption("WAL archive sequence overflow"))?;
            }
            FrameRead::Eof => break,
            FrameRead::TornTrailingWrite => {
                return Err(VartaError::corruption(
                    "WAL archive contains truncated or torn trailing frame",
                ));
            }
        }
    }

    if !matched_target {
        return Err(VartaError::not_found(format!(
            "target_commit_seq {target_commit_seq} is unreachable in WAL archive (highest commit_seq is {highest_commit_seq})"
        )));
    }

    writer
        .flush()
        .map_err(|e| VartaError::storage_error(format!("failed flushing restored WAL: {e}")))?;
    let inner = writer
        .into_inner()
        .map_err(|e| VartaError::storage_error(format!("failed finalizing restored WAL: {e}")))?;
    inner
        .sync_all()
        .map_err(|e| VartaError::storage_error(format!("failed syncing restored WAL: {e}")))?;
    drop(inner);
    fs::rename(&tmp_path, dest_wal)
        .map_err(|e| VartaError::storage_error(format!("failed publishing restored WAL: {e}")))?;
    tmp_guard.disarm();
    if let Some(parent) = dest_wal.parent() {
        let sync_parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        crate::platform::sync_dir(sync_parent)?;
    }
    Ok(target_commit_seq)
}
