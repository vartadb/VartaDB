#![no_main]
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use libfuzzer_sys::fuzz_target;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{
    decode_frame_with_version, encode_frame_with_version, FORMAT_VERSION_V2, MAGIC_MANIFEST,
};
use varta_storage::{
    cleanup_orphan_live_checkpoints, live_ckpt_index_name, peek_live_manifest_version,
    read_chunked_live_checkpoint, read_live_checkpoint_index, write_chunked_live_checkpoint,
    CheckpointState, DiskConfig, DiskJournal, LiveCheckpointIndex, LiveChunkMeta,
    MAGIC_LIVE_CKPT_CHUNK, MAGIC_LIVE_CKPT_INDEX, MAX_LIVE_CKPT_CHUNKS, MAX_LIVE_CKPT_CHUNK_BYTES,
    MIN_LIVE_CKPT_CHUNK_BYTES,
};

const MAX_INPUT_BYTES: usize = 65_536;
const DEFAULT_FRAME_LIMIT: usize = 16 * 1024 * 1024;
const SMALL_FRAME_BOUND: usize = 65_536;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Option<Self> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("vfz_lck_{tag}_{}_{id}", std::process::id()));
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

fn check_16mib_frame_limit(payload: &[u8], cipher_a: &AeadCipher) {
    let extra = if payload.len() >= 4 {
        u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]])
    } else {
        0
    };
    let min_oversized = (DEFAULT_FRAME_LIMIT as u32).saturating_add(65);
    let claimed_len = min_oversized.saturating_add(extra % (u32::MAX - min_oversized));
    let encrypted = payload.first().copied().unwrap_or(0) & 1 != 0;
    let cipher = if encrypted { Some(cipher_a) } else { None };

    for magic in [MAGIC_LIVE_CKPT_INDEX, MAGIC_LIVE_CKPT_CHUNK] {
        let mut frame = Vec::with_capacity(48 + payload.len().min(64));
        let mut header = [0u8; 48];
        header[0..4].copy_from_slice(&magic);
        header[4..6].copy_from_slice(&FORMAT_VERSION_V2.to_le_bytes());
        header[6] = if encrypted { 1 } else { 0 };
        header[16..20].copy_from_slice(&claimed_len.to_le_bytes());
        frame.extend_from_slice(&header);
        frame.extend_from_slice(&payload[..payload.len().min(64)]);

        let mut cur = Cursor::new(&frame);
        let res = decode_frame_with_version(
            &mut cur,
            magic,
            FORMAT_VERSION_V2,
            DEFAULT_FRAME_LIMIT,
            cipher,
        );
        assert!(
            res.is_err(),
            "oversized VDLI/VDLC payload_len={claimed_len} bypassed default 16 MiB frame limit"
        );
    }
}

fn fuzz_raw_live_frames(payload: &[u8], cipher_a: &AeadCipher, cipher_b: &AeadCipher) {
    for cipher in [None, Some(cipher_a), Some(cipher_b)] {
        for magic in [MAGIC_LIVE_CKPT_INDEX, MAGIC_LIVE_CKPT_CHUNK] {
            for max_frame in [
                MIN_LIVE_CKPT_CHUNK_BYTES,
                SMALL_FRAME_BOUND,
                MAX_LIVE_CKPT_CHUNK_BYTES,
            ] {
                let mut cur = Cursor::new(payload);
                let _ = decode_frame_with_version(
                    &mut cur,
                    magic,
                    FORMAT_VERSION_V2,
                    max_frame,
                    cipher,
                );
            }
        }
    }
    check_16mib_frame_limit(payload, cipher_a);

    // Wrap payload inside a valid VDLI v2 index frame and exercise index validation.
    if payload.len() <= SMALL_FRAME_BOUND {
        let Some(root) = TempDir::new("vdli") else {
            return;
        };
        let seq = u64::from(payload.first().copied().unwrap_or(1));
        let gen = u64::from(payload.get(1).copied().unwrap_or(1));
        let idx_name = live_ckpt_index_name(seq, gen);
        if let Ok(frame) = encode_frame_with_version(
            MAGIC_LIVE_CKPT_INDEX,
            FORMAT_VERSION_V2,
            seq,
            payload,
            DEFAULT_FRAME_LIMIT,
            Some(cipher_a),
        ) {
            if fs::write(root.path().join(&idx_name), &frame).is_ok() {
                assert!(
                    read_live_checkpoint_index(
                        root.path(),
                        &idx_name,
                        seq,
                        gen,
                        DEFAULT_FRAME_LIMIT,
                        Some(cipher_b),
                    )
                    .is_err(),
                    "wrong AEAD key accepted for VDLI v2 index"
                );
                let res = read_live_checkpoint_index(
                    root.path(),
                    &idx_name,
                    seq,
                    gen,
                    DEFAULT_FRAME_LIMIT,
                    Some(cipher_a),
                );
                if gen == 0 {
                    assert!(res.is_err(), "generation 0 accepted for VDLI v2 index");
                }
                if let Ok(idx) = res {
                    assert!(idx.chunks.len() <= MAX_LIVE_CKPT_CHUNKS);
                    assert_eq!(idx.format_version, FORMAT_VERSION_V2);
                    assert_eq!(idx.seq, seq);
                    assert_eq!(idx.generation, gen);
                }
            }
        }
    }
}

fn fuzz_crafted_live_dir(payload: &[u8], cipher_a: &AeadCipher, cipher_b: &AeadCipher) {
    if payload.len() < 4 {
        return;
    }
    let Some(root) = TempDir::new("dir") else {
        return;
    };
    let dir = root.path();

    let seq = u64::from(payload[0]);
    let gen = u64::from(payload[1]);
    let idx_len = (u16::from_le_bytes([payload[2], payload[3]]) as usize).min(payload.len() - 4);
    let mut pos = 4usize;
    let idx_bytes = &payload[pos..pos + idx_len];
    pos += idx_len;

    let idx_name = live_ckpt_index_name(seq, gen);
    let _ = fs::write(dir.join(&idx_name), idx_bytes);

    let mut chunk_idx = 0usize;
    while pos + 2 <= payload.len() && chunk_idx < 4 {
        let len = (u16::from_le_bytes([payload[pos], payload[pos + 1]]) as usize)
            .min(payload.len() - pos - 2);
        pos += 2;
        let cname = format!("ckpt_{seq}_g{gen}_c{chunk_idx:06}.vdb");
        let _ = fs::write(dir.join(cname), &payload[pos..pos + len]);
        pos += len;
        chunk_idx += 1;
    }

    for cipher in [None, Some(cipher_a), Some(cipher_b)] {
        let _ = read_live_checkpoint_index(dir, &idx_name, seq, gen, DEFAULT_FRAME_LIMIT, cipher);
        let _ = read_chunked_live_checkpoint(dir, &idx_name, seq, gen, DEFAULT_FRAME_LIMIT, cipher);
        let _ = read_chunked_live_checkpoint(dir, &idx_name, seq, gen, SMALL_FRAME_BOUND, cipher);
        let _ = read_chunked_live_checkpoint(
            dir,
            &idx_name,
            seq,
            gen,
            MIN_LIVE_CKPT_CHUNK_BYTES,
            cipher,
        );
    }

    // Exercise raw LiveCheckpointIndex JSON decode and manifest version peeking.
    if let Ok(parsed) = serde_json::from_slice::<LiveCheckpointIndex>(idx_bytes) {
        let _: usize = parsed.chunks.len();
    }
    let _ = fs::write(dir.join("manifest.vdb"), idx_bytes);
    let _ = peek_live_manifest_version(&dir.join("manifest.vdb"));
}

fn make_multichunk_state(seq: u64, seed: &[u8]) -> CheckpointState {
    let hex_chars = b"0123456789abcdef";
    let mut fingerprints = Vec::with_capacity(42);
    for i in 0..42usize {
        let mut digest = String::with_capacity(64);
        for j in 0..64usize {
            let b = seed
                .get((i * 7 + j) % seed.len().max(1))
                .copied()
                .unwrap_or(j as u8);
            digest.push(hex_chars[usize::from(b & 0x0f)] as char);
        }
        fingerprints.push((format!("req-{i:03}"), digest));
    }
    CheckpointState {
        seq,
        collections: BTreeMap::new(),
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: (0..10u64)
            .map(|i| (format!("m-{i}"), seq.saturating_sub(i)))
            .collect(),
        idempotency_fingerprints: fingerprints,
    }
}

fn fuzz_mutated_live_checkpoint(payload: &[u8], cipher_a: &AeadCipher, cipher_b: &AeadCipher) {
    if payload.len() < 4 {
        return;
    }
    let Some(root) = TempDir::new("mut") else {
        return;
    };
    let dir = root.path();

    let flags = payload[0];
    let mutation = payload[1] % 11;
    let arg_a = payload[2] as usize;
    let arg_b = payload[3] as usize;
    let seed = &payload[4..];

    let encrypted = (flags & 1) != 0;
    let cipher = if encrypted { Some(cipher_a) } else { None };
    let seq = u64::from(flags) + 1;
    let gen = u64::from(payload[2] % 64) + 2; // >= 2 so older generation gen - 1 >= 1 exists.
    let state = make_multichunk_state(seq, seed);

    let Ok((idx_name, mut idx)) = write_chunked_live_checkpoint(
        dir,
        DEFAULT_FRAME_LIMIT,
        cipher,
        &state,
        gen,
        MIN_LIVE_CKPT_CHUNK_BYTES,
    ) else {
        return;
    };
    if idx.chunks.len() < 2 {
        return;
    }

    let mut read_seq = seq;
    let mut read_gen = gen;
    let mut read_cipher = cipher;
    let mut read_idx_name = idx_name.clone();

    match mutation {
        // Swap chunk 0 and chunk 1 (reordering).
        0 => {
            let p0 = dir.join(&idx.chunks[0].file_name);
            let p1 = dir.join(&idx.chunks[1].file_name);
            if let (Ok(b0), Ok(b1)) = (fs::read(&p0), fs::read(&p1)) {
                let _ = fs::write(&p0, b1);
                let _ = fs::write(&p1, b0);
            }
        }
        // Duplicate chunk 0 over chunk 1.
        1 => {
            let p0 = dir.join(&idx.chunks[0].file_name);
            let p1 = dir.join(&idx.chunks[1].file_name);
            if let Ok(b0) = fs::read(&p0) {
                let _ = fs::write(&p1, b0);
            }
        }
        // Delete chunk 1.
        2 => {
            let _ = fs::remove_file(dir.join(&idx.chunks[1].file_name));
        }
        // Truncate a chunk or index file.
        3 => {
            let target = if arg_b & 1 == 0 {
                dir.join(&idx_name)
            } else {
                dir.join(&idx.chunks[arg_a % idx.chunks.len()].file_name)
            };
            if let Ok(bytes) = fs::read(&target) {
                if !bytes.is_empty() {
                    let cut = arg_b % bytes.len();
                    let _ = fs::write(&target, &bytes[..cut]);
                }
            }
        }
        // Flip a byte in a chunk or index file.
        4 => {
            let target = if arg_b & 1 == 0 {
                dir.join(&idx_name)
            } else {
                dir.join(&idx.chunks[arg_a % idx.chunks.len()].file_name)
            };
            if let Ok(mut bytes) = fs::read(&target) {
                if !bytes.is_empty() {
                    let pos = arg_b % bytes.len();
                    bytes[pos] ^= 0x01;
                    let _ = fs::write(&target, bytes);
                }
            }
        }
        // Generation fencing mismatch (0 or gen + 1).
        5 => {
            read_gen = if arg_b & 1 == 0 { 0 } else { gen + 1 };
            read_idx_name = live_ckpt_index_name(read_seq, read_gen);
        }
        // Cross-generation chunk replay (copy valid chunk 0 from gen + 1 into gen).
        6 => {
            let Some(other_root) = TempDir::new("crossgen") else {
                return;
            };
            if let Ok((_, other_idx)) = write_chunked_live_checkpoint(
                other_root.path(),
                DEFAULT_FRAME_LIMIT,
                cipher,
                &state,
                gen + 1,
                MIN_LIVE_CKPT_CHUNK_BYTES,
            ) {
                if let Some(other_c0) = other_idx.chunks.first() {
                    if let Ok(bytes) = fs::read(other_root.path().join(&other_c0.file_name)) {
                        let _ = fs::write(dir.join(&idx.chunks[0].file_name), bytes);
                    }
                }
            }
        }
        // Wrong AEAD key / encryption mode mismatch.
        7 => {
            read_cipher = if encrypted {
                if arg_b & 1 == 0 {
                    Some(cipher_b)
                } else {
                    None
                }
            } else {
                Some(cipher_a)
            };
        }
        // Sequence mismatch.
        8 => {
            read_seq = seq.wrapping_add(1);
            read_idx_name = live_ckpt_index_name(read_seq, read_gen);
        }
        // Valid-envelope re-encoded index tampering.
        9 => {
            match arg_b % 6 {
                0 => idx.chunks.swap(0, 1),
                1 => idx.chunks[0].file_name = "../escape.vdb".to_string(),
                2 => idx.total_plain_bytes = idx.total_plain_bytes.wrapping_add(1),
                3 => idx.chunk_chain_sha256.push('f'),
                4 => idx.generation = idx.generation.saturating_sub(1),
                _ => {
                    idx.chunks.push(LiveChunkMeta {
                        index: idx.chunks.len() as u64,
                        file_name: format!("ckpt_{seq}_g{gen}_c999999.vdb"),
                        plain_len: 1,
                        sha256: "0".to_string(),
                    });
                }
            }
            if let Ok(payload_json) = serde_json::to_vec(&idx) {
                if let Ok(frame) = encode_frame_with_version(
                    MAGIC_LIVE_CKPT_INDEX,
                    FORMAT_VERSION_V2,
                    seq,
                    &payload_json,
                    DEFAULT_FRAME_LIMIT,
                    cipher,
                ) {
                    let _ = fs::write(dir.join(&idx_name), frame);
                }
            }
        }
        // Positive control + orphan cleanup fencing invariants.
        _ => {
            let recovered =
                read_chunked_live_checkpoint(dir, &idx_name, seq, gen, DEFAULT_FRAME_LIMIT, cipher);
            assert!(
                recovered.is_ok(),
                "intact VDLI/VDLC v2 live checkpoint failed to recover"
            );
            if let Ok(st) = recovered {
                assert_eq!(st.seq, seq);
                assert_eq!(
                    st.idempotency_fingerprints.len(),
                    state.idempotency_fingerprints.len()
                );
            }

            let older_name = live_ckpt_index_name(seq, gen - 1);
            let future_name = live_ckpt_index_name(seq, gen + 1);
            let legacy_name = format!("ckpt_{seq}.vdb");
            let tmp_name = format!("{idx_name}.tmp");
            let _ = fs::write(dir.join(&older_name), b"old");
            let _ = fs::write(dir.join(&future_name), b"future");
            let _ = fs::write(dir.join(&legacy_name), b"legacy");
            let _ = fs::write(dir.join(&tmp_name), b"tmp");
            let _ = cleanup_orphan_live_checkpoints(dir, gen, Some(&idx_name));
            assert!(!dir.join(&older_name).exists(), "older gen not pruned");
            assert!(!dir.join(&tmp_name).exists(), "tmp file not pruned");
            assert!(dir.join(&idx_name).exists(), "active gen deleted");
            assert!(dir.join(&future_name).exists(), "future gen deleted");
            assert!(dir.join(&legacy_name).exists(), "legacy v1 ckpt deleted");
            return;
        }
    }

    let res = read_chunked_live_checkpoint(
        dir,
        &read_idx_name,
        read_seq,
        read_gen,
        DEFAULT_FRAME_LIMIT,
        read_cipher,
    );
    assert!(
        res.is_err(),
        "mutated VDLI/VDLC v2 checkpoint (mutation={mutation}, arg_b={arg_b}) was accepted"
    );
}

fn fuzz_journal_generation_fencing(payload: &[u8], key_a: &EncryptionKey, key_b: &EncryptionKey) {
    let Some(root) = TempDir::new("gen") else {
        return;
    };
    let dir = root.path().join("db");
    let cfg = DiskConfig {
        encryption_key: Some(key_a.clone()),
        allow_unencrypted: false,
        max_frame_bytes: DEFAULT_FRAME_LIMIT,
        ..DiskConfig::default()
    };
    let Ok((mut journal, _)) = DiskJournal::open(&dir, &cfg) else {
        return;
    };
    let state = make_multichunk_state(1, payload);
    if journal
        .checkpoint_chunked(&state, MIN_LIVE_CKPT_CHUNK_BYTES)
        .is_err()
    {
        return;
    }

    let probe_gen = if payload.len() >= 8 {
        u64::from_le_bytes([
            payload[0], payload[1], payload[2], payload[3], payload[4], payload[5], payload[6],
            payload[7],
        ])
    } else {
        0
    };
    let cur_gen = journal.manifest().checkpoint_generation;
    if probe_gen == 0 || probe_gen <= cur_gen {
        let idx_name = live_ckpt_index_name(state.seq, probe_gen);
        assert!(
            journal
                .publish_chunked_checkpoint_and_reclaim_wal(state.seq, probe_gen, idx_name)
                .is_err(),
            "journal accepted non-monotonic generation {probe_gen} <= {cur_gen}"
        );
    }

    // Wrong key reopen must fail closed.
    drop(journal);
    let wrong_cfg = DiskConfig {
        encryption_key: Some(key_b.clone()),
        allow_unencrypted: false,
        max_frame_bytes: DEFAULT_FRAME_LIMIT,
        ..DiskConfig::default()
    };
    assert!(
        DiskJournal::open(&dir, &wrong_cfg).is_err(),
        "DiskJournal::open accepted wrong key on v2 chunked live checkpoint"
    );

    // Truncated v2 manifest reopen must fail closed.
    if let Ok(m_bytes) = fs::read(dir.join("manifest.vdb")) {
        if !m_bytes.is_empty() {
            let cut = usize::from(payload.first().copied().unwrap_or(0)) % m_bytes.len();
            let _ = fs::write(dir.join("manifest.vdb"), &m_bytes[..cut]);
            assert!(
                DiskJournal::open(&dir, &cfg).is_err(),
                "DiskJournal::open accepted truncated v2 manifest (cut={cut})"
            );
        }
    }

    // Also test oversized VDBM v2 frame header against default 16 MiB limit.
    let mut header = [0u8; 48];
    header[0..4].copy_from_slice(&MAGIC_MANIFEST);
    header[4..6].copy_from_slice(&FORMAT_VERSION_V2.to_le_bytes());
    header[6] = 1;
    let over = ((DEFAULT_FRAME_LIMIT as u32) + 65).to_le_bytes();
    header[16..20].copy_from_slice(&over);
    let mut cur = Cursor::new(&header);
    assert!(decode_frame_with_version(
        &mut cur,
        MAGIC_MANIFEST,
        FORMAT_VERSION_V2,
        DEFAULT_FRAME_LIMIT,
        Some(&AeadCipher::new(key_a)),
    )
    .is_err());
}

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > MAX_INPUT_BYTES {
        return;
    }
    let key_a = EncryptionKey::from_bytes([0x73u8; 32]);
    let key_b = EncryptionKey::from_bytes([0xC5u8; 32]);
    let cipher_a = AeadCipher::new(&key_a);
    let cipher_b = AeadCipher::new(&key_b);
    let mode = data[0] % 4;
    let payload = &data[1..];

    match mode {
        0 => fuzz_raw_live_frames(payload, &cipher_a, &cipher_b),
        1 => fuzz_crafted_live_dir(payload, &cipher_a, &cipher_b),
        2 => fuzz_mutated_live_checkpoint(payload, &cipher_a, &cipher_b),
        _ => fuzz_journal_generation_fencing(payload, &key_a, &key_b),
    }
});
