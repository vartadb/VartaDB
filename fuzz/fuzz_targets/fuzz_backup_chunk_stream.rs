#![no_main]
#![forbid(unsafe_code)]

use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use libfuzzer_sys::fuzz_target;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{
    decode_frame_with_version, encode_frame_with_version, FORMAT_VERSION_V2, MAGIC_WAL,
};
use varta_storage::{
    read_backup_manifest_v2, stream_pitr_wal_restore, stream_wal_archive, write_backup_manifest_v2,
    BackupChunkMeta, BackupManifestV2, ChunkedBackupReader, ChunkedBackupWriter,
    BACKUP_FORMAT_CHUNKED_V2, MAGIC_BACKUP_CHUNK, MAX_BACKUP_CHUNKS, MAX_BACKUP_CHUNK_BYTES,
    MIN_BACKUP_CHUNK_BYTES,
};

const MAX_INPUT_BYTES: usize = 65_536;
const MAX_READ_BYTES: u64 = 1024 * 1024;
const SMALL_FRAME_BOUND: usize = 65_536;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Option<Self> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("vfz_bak_{tag}_{}_{id}", std::process::id()));
        if fs::create_dir(&path).is_err() {
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).ok()?;
        }
        Some(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn read_bounded(reader: &mut ChunkedBackupReader<'_>) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    reader
        .by_ref()
        .take(MAX_READ_BYTES)
        .read_to_end(&mut out)
        .map_err(|_| ())?;
    reader.verify_complete().map_err(|_| ())?;
    Ok(out)
}

fn check_oversized_header_rejected(payload: &[u8], cipher_a: &AeadCipher) {
    let extra = if payload.len() >= 4 {
        u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]])
    } else {
        0
    };
    let min_oversized = (MAX_BACKUP_CHUNK_BYTES as u32).saturating_add(65);
    let claimed_len = min_oversized.saturating_add(extra % (u32::MAX - min_oversized));
    let mut header = [0u8; 48];
    header[0..4].copy_from_slice(&MAGIC_BACKUP_CHUNK);
    header[4..6].copy_from_slice(&BACKUP_FORMAT_CHUNKED_V2.to_le_bytes());
    header[6] = if payload.first().copied().unwrap_or(0) & 1 != 0 {
        1
    } else {
        0
    };
    header[16..20].copy_from_slice(&claimed_len.to_le_bytes());

    let mut frame = Vec::with_capacity(48 + payload.len().min(64));
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&payload[..payload.len().min(64)]);

    let cipher = if header[6] == 1 { Some(cipher_a) } else { None };
    let mut cur = Cursor::new(&frame);
    let res = decode_frame_with_version(
        &mut cur,
        MAGIC_BACKUP_CHUNK,
        BACKUP_FORMAT_CHUNKED_V2,
        MAX_BACKUP_CHUNK_BYTES,
        cipher,
    );
    assert!(
        res.is_err(),
        "oversized VDBK v2 payload_len={claimed_len} was not rejected before allocation"
    );
}

fn fuzz_raw_vdbk_framing(payload: &[u8], cipher_a: &AeadCipher, cipher_b: &AeadCipher) {
    for cipher in [None, Some(cipher_a), Some(cipher_b)] {
        for max_frame in [
            MIN_BACKUP_CHUNK_BYTES,
            SMALL_FRAME_BOUND,
            MAX_BACKUP_CHUNK_BYTES,
        ] {
            let mut cur = Cursor::new(payload);
            let _ = decode_frame_with_version(
                &mut cur,
                MAGIC_BACKUP_CHUNK,
                BACKUP_FORMAT_CHUNKED_V2,
                max_frame,
                cipher,
            );
        }
    }
    check_oversized_header_rejected(payload, cipher_a);

    // Also try reading a framed VDBK chunk with corrupted inner JSON manifest.
    if payload.len() <= SMALL_FRAME_BOUND {
        if let Ok(frame) = encode_frame_with_version(
            MAGIC_BACKUP_CHUNK,
            BACKUP_FORMAT_CHUNKED_V2,
            0,
            payload,
            SMALL_FRAME_BOUND,
            Some(cipher_a),
        ) {
            let mut bad_cur = Cursor::new(&frame);
            assert!(
                decode_frame_with_version(
                    &mut bad_cur,
                    MAGIC_BACKUP_CHUNK,
                    BACKUP_FORMAT_CHUNKED_V2,
                    SMALL_FRAME_BOUND,
                    Some(cipher_b),
                )
                .is_err(),
                "wrong AEAD key accepted for VDBK v2 frame"
            );
        }
    }
}

fn fuzz_reader_with_crafted_manifest(payload: &[u8], cipher_a: &AeadCipher, cipher_b: &AeadCipher) {
    let Some(root) = TempDir::new("crafted") else {
        return;
    };
    let dir = root.path();

    let mut pos = 0usize;
    let manifest_len = if payload.len() >= 2 {
        (u16::from_le_bytes([payload[0], payload[1]]) as usize).min(payload.len() - 2)
    } else {
        return;
    };
    pos += 2;
    let manifest_bytes = &payload[pos..pos + manifest_len];
    pos += manifest_len;

    let mut chunk_idx = 0usize;
    while pos + 2 <= payload.len() && chunk_idx < 6 {
        let len = (u16::from_le_bytes([payload[pos], payload[pos + 1]]) as usize)
            .min(payload.len() - pos - 2);
        pos += 2;
        let name = if chunk_idx == 5 {
            "backup_chunk_000099.vdb".to_string()
        } else {
            format!("backup_chunk_{chunk_idx:06}.vdb")
        };
        let _ = fs::write(dir.join(name), &payload[pos..pos + len]);
        pos += len;
        chunk_idx += 1;
    }

    let _ = fs::write(dir.join("manifest.vdb"), manifest_bytes);
    let _ = read_backup_manifest_v2(dir, None);
    let _ = read_backup_manifest_v2(dir, Some(cipher_a));
    let _ = read_backup_manifest_v2(dir, Some(cipher_b));

    if let Ok(manifest) = serde_json::from_slice::<BackupManifestV2>(manifest_bytes) {
        if manifest.chunks.len() > MAX_BACKUP_CHUNKS {
            assert!(
                write_backup_manifest_v2(dir, &manifest, Some(cipher_a)).is_err(),
                "manifest exceeding MAX_BACKUP_CHUNKS was accepted"
            );
            return;
        }
        for cipher in [None, Some(cipher_a), Some(cipher_b)] {
            if let Ok(mut reader) = ChunkedBackupReader::new(dir, &manifest, cipher) {
                let _ = read_bounded(&mut reader);
            }
        }
    }
}

fn fuzz_mutated_chunk_stream(payload: &[u8], cipher_a: &AeadCipher, cipher_b: &AeadCipher) {
    if payload.len() < 4 {
        return;
    }
    let Some(root) = TempDir::new("mut") else {
        return;
    };
    let dir = root.path();

    let flags = payload[0];
    let mutation = payload[1] % 9;
    let arg_a = payload[2] as usize;
    let arg_b = payload[3] as usize;
    let raw_data = &payload[4..];

    let encrypted = (flags & 1) != 0;
    let cipher = if encrypted { Some(cipher_a) } else { None };

    // Construct at least 2,500 bytes (<= 16 KiB) so we always get >= 3 chunks at 1 KiB chunk size.
    let target_len = raw_data.len().clamp(2_500, 16_384);
    let mut data = Vec::with_capacity(target_len);
    if raw_data.is_empty() {
        data.resize(target_len, flags);
    } else {
        while data.len() < target_len {
            let take = (target_len - data.len()).min(raw_data.len());
            data.extend_from_slice(&raw_data[..take]);
        }
    }

    let Ok(mut writer) = ChunkedBackupWriter::new(dir, MIN_BACKUP_CHUNK_BYTES, cipher) else {
        return;
    };
    if writer.write_all(&data).is_err() {
        return;
    }
    let Ok(summary) = writer.finish() else {
        return;
    };
    if summary.chunks.len() < 2 {
        return;
    }

    let mut manifest = BackupManifestV2 {
        format_version: BACKUP_FORMAT_CHUNKED_V2,
        encrypted,
        checkpoint_seq: u64::from(flags) + 1,
        chunk_size_bytes: MIN_BACKUP_CHUNK_BYTES,
        total_payload_bytes: summary.total_payload_bytes,
        chunk_chain_sha256: summary.chunk_chain_sha256,
        chunks: summary.chunks,
        wal_archive_file: None,
        has_security_catalog: false,
        wal_archive_first_seq: None,
        wal_archive_last_seq: None,
        checkpoint_generation: None,
        checkpoint_commit_seq: None,
    };

    if write_backup_manifest_v2(dir, &manifest, cipher).is_err() {
        return;
    }

    let read_cipher = match mutation {
        // Reorder chunks (swap chunk 0 and chunk 1 files).
        0 => {
            let p0 = dir.join(&manifest.chunks[0].file_name);
            let p1 = dir.join(&manifest.chunks[1].file_name);
            if let (Ok(b0), Ok(b1)) = (fs::read(&p0), fs::read(&p1)) {
                let _ = fs::write(&p0, b1);
                let _ = fs::write(&p1, b0);
            }
            cipher
        }
        // Duplicate chunk 0 over chunk 1.
        1 => {
            let p0 = dir.join(&manifest.chunks[0].file_name);
            let p1 = dir.join(&manifest.chunks[1].file_name);
            if let Ok(b0) = fs::read(&p0) {
                let _ = fs::write(&p1, b0);
            }
            cipher
        }
        // Drop chunk 1.
        2 => {
            let _ = fs::remove_file(dir.join(&manifest.chunks[1].file_name));
            cipher
        }
        // Truncate a chunk file.
        3 => {
            let idx = arg_a % manifest.chunks.len();
            let p = dir.join(&manifest.chunks[idx].file_name);
            if let Ok(bytes) = fs::read(&p) {
                if !bytes.is_empty() {
                    let cut = arg_b % bytes.len();
                    let _ = fs::write(&p, &bytes[..cut]);
                }
            }
            cipher
        }
        // Flip a single byte inside a chunk file.
        4 => {
            let idx = arg_a % manifest.chunks.len();
            let p = dir.join(&manifest.chunks[idx].file_name);
            if let Ok(mut bytes) = fs::read(&p) {
                if !bytes.is_empty() {
                    let pos = arg_b % bytes.len();
                    bytes[pos] ^= 0x01;
                    let _ = fs::write(&p, bytes);
                }
            }
            cipher
        }
        // Inject unexpected extra chunk file.
        5 => {
            let _ = fs::write(dir.join("backup_chunk_000099.vdb"), b"VDBK\x02extra");
            cipher
        }
        // Wrong AEAD key / encryption mode mismatch.
        6 => {
            if encrypted {
                if arg_a & 1 == 0 {
                    Some(cipher_b)
                } else {
                    None
                }
            } else {
                Some(cipher_a)
            }
        }
        // Mutate manifest chunk metadata or chunk_size_bytes.
        7 => {
            match arg_a % 6 {
                0 => manifest.chunks.swap(0, 1),
                1 => {
                    let dup = manifest.chunks[0].clone();
                    manifest.chunks.push(dup);
                }
                2 => manifest.chunks[0].file_name = "../evil.vdb".to_string(),
                3 => manifest.chunks[0].plain_len = manifest.chunks[0].plain_len.wrapping_add(1),
                4 => manifest.chunk_chain_sha256.push('0'),
                _ => manifest.chunk_size_bytes = MAX_BACKUP_CHUNK_BYTES + 1,
            }
            cipher
        }
        // Positive control: intact multi-chunk backup must round-trip identically.
        _ => {
            let loaded = read_backup_manifest_v2(dir, cipher);
            assert!(loaded.is_ok(), "intact BackupManifestV2 failed to load");
            if let Ok(m) = loaded {
                let mut reader = match ChunkedBackupReader::new(dir, &m, cipher) {
                    Ok(r) => r,
                    Err(e) => panic!("intact ChunkedBackupReader failed: {e}"),
                };
                let got = read_bounded(&mut reader);
                assert_eq!(got.ok().as_deref(), Some(data.as_slice()));
            }
            return;
        }
    };

    let res = ChunkedBackupReader::new(dir, &manifest, read_cipher)
        .map_err(|_| ())
        .and_then(|mut r| read_bounded(&mut r));
    assert!(
        res.is_err(),
        "mutated VDBK v2 chunk stream (mutation={mutation}, arg_a={arg_a}) was accepted"
    );

    // Occasional MAX_BACKUP_CHUNKS manifest-bomb guard check.
    if flags == 0xff {
        let bomb = BackupManifestV2 {
            chunks: vec![
                BackupChunkMeta {
                    index: 0,
                    file_name: "backup_chunk_000000.vdb".to_string(),
                    plain_len: 1,
                    sha256: "0".to_string(),
                };
                MAX_BACKUP_CHUNKS + 1
            ],
            ..manifest
        };
        assert!(
            write_backup_manifest_v2(dir, &bomb, cipher).is_err(),
            "manifest bomb exceeding MAX_BACKUP_CHUNKS was accepted"
        );
    }
}

fn fuzz_wal_stream_archive(payload: &[u8], cipher_a: &AeadCipher, cipher_b: &AeadCipher) {
    let Some(root) = TempDir::new("wal") else {
        return;
    };
    let src = root.path().join("src.wal");
    let dst = root.path().join("dst.wal");
    let restored = root.path().join("restored.wal");
    if fs::write(&src, payload).is_err() {
        return;
    }

    let _ = stream_wal_archive(&src, &dst, None, None, SMALL_FRAME_BOUND);
    let _ = stream_wal_archive(
        &src,
        &dst,
        Some(cipher_a),
        Some(cipher_b),
        SMALL_FRAME_BOUND,
    );
    let _ = stream_pitr_wal_restore(
        &src,
        &restored,
        2,
        Some(cipher_a),
        Some(cipher_a),
        SMALL_FRAME_BOUND,
    );

    // Ensure non-v2 version bytes in VDBK frames are rejected cleanly.
    if payload.len() >= 6 && payload[0..4] == MAGIC_WAL {
        let mut cur = Cursor::new(payload);
        let _ = decode_frame_with_version(
            &mut cur,
            MAGIC_WAL,
            FORMAT_VERSION_V2,
            SMALL_FRAME_BOUND,
            Some(cipher_a),
        );
    }
}

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > MAX_INPUT_BYTES {
        return;
    }
    let key_a = EncryptionKey::from_bytes([0x62u8; 32]);
    let key_b = EncryptionKey::from_bytes([0xB7u8; 32]);
    let cipher_a = AeadCipher::new(&key_a);
    let cipher_b = AeadCipher::new(&key_b);
    let mode = data[0] % 4;
    let payload = &data[1..];

    match mode {
        0 => fuzz_raw_vdbk_framing(payload, &cipher_a, &cipher_b),
        1 => fuzz_reader_with_crafted_manifest(payload, &cipher_a, &cipher_b),
        2 => fuzz_mutated_chunk_stream(payload, &cipher_a, &cipher_b),
        _ => fuzz_wal_stream_archive(payload, &cipher_a, &cipher_b),
    }
});
