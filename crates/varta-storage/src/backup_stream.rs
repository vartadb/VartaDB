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
    /// First contiguous physical WAL frame sequence expected in `wal_archive_file`
    /// (`1` for base-0 backups; `checkpoint_seq + 1` for post-checkpoint delta backups).
    /// `None` in pre-`ADR-0040` manifests, which strictly enforce `expected_seq = 1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal_archive_first_seq: Option<u64>,
    /// Last contiguous physical WAL frame sequence recorded in `wal_archive_file` at backup time.
    /// When present, restore enforces exact EOF sequence equality to reject frame-aligned tail truncation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal_archive_last_seq: Option<u64>,
    /// Live checkpoint generation of the base checkpoint payload (`0` for base-0 or legacy v1
    /// checkpoints; `>= 1` for `VDLI` v2 chunked checkpoints).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_generation: Option<u64>,
    /// Logical DML `CommitSeq` watermark captured at `checkpoint_seq` inside the base checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_commit_seq: Option<u64>,
}

/// Summary returned by [`stream_wal_archive_after_seq`] (`ADR-0040`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalArchiveSummary {
    pub frames_copied: u64,
    pub first_seq: Option<u64>,
    pub last_seq: Option<u64>,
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

/// Validates checkpoint JSON syntax, exact unique `seq` field match, optional unique
/// `checkpoint_commit_seq` field (`ADR-0040`), and absence of trailing non-whitespace bytes
/// in bounded O(1) memory.
pub fn validate_checkpoint_json_meta_streaming<R: Read>(
    reader: R,
    expected_seq: u64,
) -> Result<Option<u64>> {
    use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, Visitor};
    use std::fmt;

    struct MetaSeed(u64);
    impl<'de> DeserializeSeed<'de> for MetaSeed {
        type Value = (u64, Option<u64>);
        fn deserialize<D>(
            self,
            deserializer: D,
        ) -> std::result::Result<(u64, Option<u64>), D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct MetaVisitor(u64);
            impl<'de> Visitor<'de> for MetaVisitor {
                type Value = (u64, Option<u64>);
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("checkpoint state JSON object")
                }
                fn visit_map<A>(
                    self,
                    mut map: A,
                ) -> std::result::Result<(u64, Option<u64>), A::Error>
                where
                    A: MapAccess<'de>,
                {
                    let mut seq_opt: Option<u64> = None;
                    let mut commit_seq_opt: Option<Option<u64>> = None;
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
                        } else if key == "checkpoint_commit_seq" {
                            if commit_seq_opt.is_some() {
                                return Err(de::Error::duplicate_field("checkpoint_commit_seq"));
                            }
                            let v: Option<u64> = map.next_value()?;
                            commit_seq_opt = Some(v);
                        } else {
                            let _: IgnoredAny = map.next_value()?;
                        }
                    }
                    let seq = seq_opt.ok_or_else(|| de::Error::missing_field("seq"))?;
                    Ok((seq, commit_seq_opt.flatten()))
                }
            }
            deserializer.deserialize_map(MetaVisitor(self.0))
        }
    }

    let mut de = serde_json::Deserializer::from_reader(reader);
    let (seq, commit_seq_opt) = MetaSeed(expected_seq)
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
    Ok(commit_seq_opt)
}

/// Streams WAL frames strictly after `base_ckpt_seq` (`base_ckpt_seq + 1..`) from `src_wal`
/// to `dest_wal` one frame at a time without buffering the archive in RAM (`ADR-0040`).
///
/// Pre-reclamation frames with `seq <= base_ckpt_seq` are skipped (matching `DiskJournal::open`).
/// All frames with `seq > base_ckpt_seq` must be strictly contiguous starting at
/// `base_ckpt_seq + 1` with zero gaps, duplicates, or torn trailing frames.
pub fn stream_wal_archive_after_seq(
    src_wal: &Path,
    dest_wal: &Path,
    base_ckpt_seq: u64,
    src_cipher: Option<&AeadCipher>,
    dest_cipher: Option<&AeadCipher>,
    max_wal_frame_bytes: usize,
) -> Result<WalArchiveSummary> {
    let in_file = File::open(src_wal)
        .map_err(|e| VartaError::storage_error(format!("failed opening WAL for archive: {e}")))?;
    let mut reader = BufReader::new(in_file);
    let tmp_path = dest_wal.with_extension("tmp");
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    let out_file = File::create(&tmp_path).map_err(|e| {
        VartaError::storage_error(format!("failed creating WAL archive temp file: {e}"))
    })?;
    let mut writer = BufWriter::new(out_file);
    let mut expected_seq = base_ckpt_seq
        .checked_add(1)
        .ok_or_else(|| VartaError::corruption("WAL archive sequence overflow"))?;
    let mut frames_copied = 0u64;
    let mut first_seq = None;
    let mut last_seq = None;

    loop {
        match decode_frame(&mut reader, MAGIC_WAL, max_wal_frame_bytes, src_cipher)? {
            FrameRead::Ok { seq, payload } => {
                if seq <= base_ckpt_seq {
                    continue;
                }
                if seq != expected_seq {
                    return Err(VartaError::corruption(format!(
                        "WAL archive sequence gap, duplicate, or missing segment after checkpoint_seq {base_ckpt_seq}: expected {expected_seq}, got {seq}"
                    )));
                }
                let re_framed =
                    encode_frame(MAGIC_WAL, seq, &payload, max_wal_frame_bytes, dest_cipher)?;
                writer.write_all(&re_framed).map_err(|e| {
                    VartaError::storage_error(format!("failed writing WAL archive: {e}"))
                })?;
                if first_seq.is_none() {
                    first_seq = Some(seq);
                }
                last_seq = Some(seq);
                frames_copied = frames_copied.saturating_add(1);
                expected_seq = expected_seq
                    .checked_add(1)
                    .ok_or_else(|| VartaError::corruption("WAL archive sequence overflow"))?;
            }
            FrameRead::Eof => break,
            FrameRead::TornTrailingWrite => {
                return Err(VartaError::corruption(
                    "WAL contains truncated or torn trailing frame; refusing incomplete archive",
                ));
            }
        }
    }

    if frames_copied == 0 {
        drop(writer);
        return Ok(WalArchiveSummary {
            frames_copied: 0,
            first_seq: None,
            last_seq: None,
        });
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
    Ok(WalArchiveSummary {
        frames_copied,
        first_seq,
        last_seq,
    })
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

fn publish_wal_writer(
    mut writer: BufWriter<File>,
    tmp_path: &Path,
    dest_wal: &Path,
    tmp_guard: &mut TempFileGuard,
) -> Result<()> {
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
    fs::rename(tmp_path, dest_wal)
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
    Ok(())
}

/// Streams PITR WAL frames `expected_floor..=target_seq` directly to `dest_wal` without
/// buffering in RAM (`ADR-0040`).
///
/// `expected_floor` MUST come from the AEAD-authenticated backup manifest (`1` for base-0 /
/// legacy backups, or `checkpoint_seq + 1` for post-checkpoint delta backups) — never guessed
/// from the first WAL frame in `wal_archive`.
///
/// Fails closed if:
/// - `expected_floor == 0`,
/// - `target_seq < expected_floor - 1` (pre-floor target -> `NotFound`),
/// - the archive is empty or contains any gap, duplicate, out-of-order frame, or missing
///   segment starting at `expected_floor`,
/// - `expected_last_seq` is `Some(want)` and the archive EOF sequence differs (frame-aligned
///   tail truncation -> `Corruption`),
/// - the archive contains a truncated/torn trailing frame or corrupt frame, or
/// - `target_seq` exceeds the highest contiguous sequence in the archive (`NotFound`).
#[allow(clippy::too_many_arguments)]
pub fn stream_pitr_wal_restore_from_floor(
    wal_archive: &Path,
    dest_wal: &Path,
    expected_floor: u64,
    target_seq: u64,
    expected_last_seq: Option<u64>,
    backup_cipher: Option<&AeadCipher>,
    target_cipher: Option<&AeadCipher>,
    max_wal_frame_bytes: usize,
) -> Result<u64> {
    if expected_floor == 0 {
        return Err(VartaError::corruption(
            "WAL archive expected_floor must be >= 1",
        ));
    }
    let base_seq = expected_floor - 1;
    if target_seq < base_seq {
        return Err(VartaError::not_found(format!(
            "target_seq {target_seq} precedes checkpoint floor {base_seq}"
        )));
    }
    let in_file = File::open(wal_archive)
        .map_err(|e| VartaError::storage_error(format!("failed opening WAL archive: {e}")))?;
    let mut reader = BufReader::new(in_file);
    let tmp_path = dest_wal.with_extension("tmp");
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    let out_file = File::create(&tmp_path).map_err(|e| {
        VartaError::storage_error(format!("failed creating restored WAL temp file: {e}"))
    })?;
    let mut writer = BufWriter::new(out_file);
    let mut expected_seq = expected_floor;
    let mut frames_seen = 0u64;
    let mut last_seen = base_seq;
    let mut last_written = base_seq;
    let mut frames_written = 0u64;

    loop {
        match decode_frame(&mut reader, MAGIC_WAL, max_wal_frame_bytes, backup_cipher)? {
            FrameRead::Ok { seq, payload } => {
                if seq != expected_seq {
                    return Err(VartaError::corruption(format!(
                        "WAL archive sequence gap, duplicate, or missing segment: expected {expected_seq}, got {seq}"
                    )));
                }
                frames_seen = frames_seen.saturating_add(1);
                last_seen = seq;
                if seq <= target_seq {
                    let frame =
                        encode_frame(MAGIC_WAL, seq, &payload, max_wal_frame_bytes, target_cipher)?;
                    writer.write_all(&frame).map_err(|e| {
                        VartaError::storage_error(format!("failed writing restored WAL: {e}"))
                    })?;
                    last_written = seq;
                    frames_written = frames_written.saturating_add(1);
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

    if frames_seen == 0 {
        return Err(VartaError::corruption(
            "WAL archive is empty; expected frames starting at authenticated floor",
        ));
    }
    if let Some(want_last) = expected_last_seq {
        if last_seen != want_last {
            return Err(VartaError::corruption(format!(
                "WAL archive truncated or modified: expected final sequence {want_last}, got {last_seen}"
            )));
        }
    }
    if last_written != target_seq {
        return Err(VartaError::not_found(format!(
            "target_seq {target_seq} is unreachable in WAL archive (highest contiguous sequence is {last_seen})"
        )));
    }

    if frames_written == 0 {
        drop(writer);
        return Ok(base_seq);
    }
    publish_wal_writer(writer, &tmp_path, dest_wal, &mut tmp_guard)?;
    Ok(last_written)
}

/// Streams all contiguous WAL delta frames starting at authenticated `expected_floor` to
/// `dest_wal` for full post-checkpoint restore (`ADR-0040`).
///
/// Validates contiguity, `entry.seq == frame.seq`, optional `commit_seq` monotonicity,
/// `expected_last_seq` EOF match, and absence of torn trailing frames.
/// Returns `(last_wal_seq, last_dml_commit_seq)`.
#[allow(clippy::too_many_arguments)]
pub fn stream_pitr_wal_restore_full_from_floor(
    wal_archive: &Path,
    dest_wal: &Path,
    expected_floor: u64,
    base_commit_seq: Option<u64>,
    expected_last_seq: Option<u64>,
    backup_cipher: Option<&AeadCipher>,
    target_cipher: Option<&AeadCipher>,
    max_wal_frame_bytes: usize,
) -> Result<(u64, Option<u64>)> {
    if expected_floor == 0 {
        return Err(VartaError::corruption(
            "WAL archive expected_floor must be >= 1",
        ));
    }
    let in_file = File::open(wal_archive)
        .map_err(|e| VartaError::storage_error(format!("failed opening WAL archive: {e}")))?;
    let mut reader = BufReader::new(in_file);
    let tmp_path = dest_wal.with_extension("tmp");
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    let out_file = File::create(&tmp_path).map_err(|e| {
        VartaError::storage_error(format!("failed creating restored WAL temp file: {e}"))
    })?;
    let mut writer = BufWriter::new(out_file);
    let mut expected_seq = expected_floor;
    let mut frames_seen = 0u64;
    let mut last_seen = expected_floor - 1;
    let mut prev_commit_seq = base_commit_seq.unwrap_or(0);
    let mut last_dml_commit_seq = None;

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
                if let Some(cs) = entry.commit_seq {
                    if cs == 0 || cs <= prev_commit_seq {
                        return Err(VartaError::corruption(format!(
                            "WAL archive commit_seq must be strictly monotonic and > {prev_commit_seq} (frame {seq}: {cs})"
                        )));
                    }
                    prev_commit_seq = cs;
                    last_dml_commit_seq = Some(cs);
                }
                let frame =
                    encode_frame(MAGIC_WAL, seq, &payload, max_wal_frame_bytes, target_cipher)?;
                writer.write_all(&frame).map_err(|e| {
                    VartaError::storage_error(format!("failed writing restored WAL: {e}"))
                })?;
                frames_seen = frames_seen.saturating_add(1);
                last_seen = seq;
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

    if frames_seen == 0 {
        return Err(VartaError::corruption(
            "WAL archive is empty; expected frames starting at authenticated floor",
        ));
    }
    if let Some(want_last) = expected_last_seq {
        if last_seen != want_last {
            return Err(VartaError::corruption(format!(
                "WAL archive truncated or modified: expected final sequence {want_last}, got {last_seen}"
            )));
        }
    }

    publish_wal_writer(writer, &tmp_path, dest_wal, &mut tmp_guard)?;
    Ok((last_seen, last_dml_commit_seq))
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
    stream_pitr_wal_restore_from_floor(
        wal_archive,
        dest_wal,
        1,
        target_seq,
        None,
        backup_cipher,
        target_cipher,
        max_wal_frame_bytes,
    )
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

/// Streams PITR WAL frames from authenticated `expected_floor` up to and including logical DML
/// `target_commit_seq` (`EngineMetrics::latest_commit_seq`) directly to `dest_wal` without
/// buffering in RAM (`ADR-0040`).
///
/// Fails closed if:
/// - `target_commit_seq == 0` (`ErrorCode::InvalidQuery`),
/// - `expected_floor == 0` (`ErrorCode::Corruption`),
/// - `target_commit_seq < base_commit_seq` (`ErrorCode::NotFound`),
/// - the archive is empty, contains a WAL sequence gap, duplicate, missing segment, torn tail,
///   corrupt payload, or mismatches `expected_last_seq`,
/// - any frame containing DML lacks `commit_seq` (legacy pre-RC8 WAL format),
/// - `commit_seq` values are zero or not strictly `> base_commit_seq` and monotonic, or
/// - `target_commit_seq` is not reached by the archive (`ErrorCode::NotFound`).
#[allow(clippy::too_many_arguments)]
pub fn stream_pitr_wal_restore_by_commit_seq_from_floor(
    wal_archive: &Path,
    dest_wal: &Path,
    expected_floor: u64,
    base_commit_seq: u64,
    target_commit_seq: u64,
    expected_last_seq: Option<u64>,
    backup_cipher: Option<&AeadCipher>,
    target_cipher: Option<&AeadCipher>,
    max_wal_frame_bytes: usize,
) -> Result<u64> {
    if target_commit_seq == 0 {
        return Err(VartaError::invalid_query(
            "target_commit_seq must be >= 1 (0 is not a valid commit target)",
        ));
    }
    if expected_floor == 0 {
        return Err(VartaError::corruption(
            "WAL archive expected_floor must be >= 1",
        ));
    }
    if target_commit_seq < base_commit_seq {
        return Err(VartaError::not_found(format!(
            "target_commit_seq {target_commit_seq} precedes checkpoint commit floor {base_commit_seq}"
        )));
    }
    let in_file = File::open(wal_archive)
        .map_err(|e| VartaError::storage_error(format!("failed opening WAL archive: {e}")))?;
    let mut reader = BufReader::new(in_file);
    let tmp_path = dest_wal.with_extension("tmp");
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    let out_file = File::create(&tmp_path).map_err(|e| {
        VartaError::storage_error(format!("failed creating restored WAL temp file: {e}"))
    })?;
    let mut writer = BufWriter::new(out_file);

    let mut expected_seq = expected_floor;
    let mut prev_commit_seq = base_commit_seq;
    let mut highest_commit_seq = base_commit_seq;
    let mut frames_seen = 0u64;
    let mut last_seen_seq = expected_floor - 1;
    let mut frames_written = 0u64;
    let mut reached_target = target_commit_seq == base_commit_seq;
    let mut matched_target = target_commit_seq == base_commit_seq;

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
                frames_seen = frames_seen.saturating_add(1);
                last_seen_seq = seq;
                let write_frame = match entry.commit_seq {
                    Some(cs) => {
                        if cs == 0 || cs <= prev_commit_seq {
                            return Err(VartaError::corruption(format!(
                                "WAL archive commit_seq must be strictly monotonic and > {prev_commit_seq} (frame {seq}: {cs})"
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
                    frames_written = frames_written.saturating_add(1);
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

    if frames_seen == 0 {
        return Err(VartaError::corruption(
            "WAL archive is empty; expected frames starting at authenticated floor",
        ));
    }
    if let Some(want_last) = expected_last_seq {
        if last_seen_seq != want_last {
            return Err(VartaError::corruption(format!(
                "WAL archive truncated or modified: expected final sequence {want_last}, got {last_seen_seq}"
            )));
        }
    }
    if !matched_target {
        return Err(VartaError::not_found(format!(
            "target_commit_seq {target_commit_seq} is unreachable in WAL archive (highest commit_seq is {highest_commit_seq})"
        )));
    }

    if frames_written == 0 {
        drop(writer);
        return Ok(target_commit_seq);
    }
    publish_wal_writer(writer, &tmp_path, dest_wal, &mut tmp_guard)?;
    Ok(target_commit_seq)
}

/// Streams PITR WAL frames up to and including logical DML `target_commit_seq`
/// (`EngineMetrics::latest_commit_seq`) directly to `dest_wal` without buffering in RAM.
///
/// Rejects `target_commit_seq == 0` with `ErrorCode::InvalidQuery` (`ADR-0040`).
/// Enforces base-0 `expected_floor = 1`.
pub fn stream_pitr_wal_restore_by_commit_seq(
    wal_archive: &Path,
    dest_wal: &Path,
    target_commit_seq: u64,
    backup_cipher: Option<&AeadCipher>,
    target_cipher: Option<&AeadCipher>,
    max_wal_frame_bytes: usize,
) -> Result<u64> {
    stream_pitr_wal_restore_by_commit_seq_from_floor(
        wal_archive,
        dest_wal,
        1,
        0,
        target_commit_seq,
        None,
        backup_cipher,
        target_cipher,
        max_wal_frame_bytes,
    )
}
