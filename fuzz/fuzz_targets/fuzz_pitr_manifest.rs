#![no_main]
#![forbid(unsafe_code)]

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use libfuzzer_sys::fuzz_target;
use varta_core::{restore_pitr, SECURITY_CATALOG_FILE, SECURITY_CATALOG_INIT_MARKER};
use varta_security::{AeadCipher, EncryptionKey, SecurityConfig, SecurityManager};
use varta_storage::format::{
    decode_frame, decode_frame_with_version, encode_frame, encode_frame_with_version,
    FORMAT_VERSION, FORMAT_VERSION_V2, MAGIC_CHECKPOINT, MAGIC_MANIFEST, MAGIC_WAL,
};
use varta_storage::{
    live_ckpt_index_name, peek_manifest_version, read_backup_manifest_v2, stream_pitr_wal_restore,
    BackupManifestV2, CheckpointState, DiskConfig, DiskJournal, Manifest, BACKUP_FORMAT_CHUNKED_V2,
    MAX_BACKUP_CHUNK_BYTES, MIN_BACKUP_CHUNK_BYTES,
};

const MAX_INPUT_BYTES: usize = 65_536;
const MAX_WRAP_BYTES: usize = 32_768;
const SMALL_FRAME_BOUND: usize = 65_536;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Option<Self> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("vfz_pitr_{tag}_{}_{id}", std::process::id()));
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

fn has_invalid_archive_name(name: &str) -> bool {
    if name.is_empty() || name.contains('\0') || name.contains('/') || name.contains('\\') {
        return true;
    }
    let mut comps = Path::new(name).components();
    !matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

fn write_framed_manifest_and_restore(
    payload: &[u8],
    version: u16,
    seq: u64,
    key_a: &EncryptionKey,
    key_b: &EncryptionKey,
    target_seq: Option<u64>,
    encrypted: bool,
    trailing: &[u8],
    companion_bytes: &[u8],
) {
    let Some(root) = TempDir::new("wrap") else {
        return;
    };
    let backup_dir = root.path().join("bak");
    if fs::create_dir(&backup_dir).is_err() {
        return;
    }

    let cipher_a = AeadCipher::new(key_a);
    let seal_cipher = if encrypted { Some(&cipher_a) } else { None };
    let Ok(mut frame) = encode_frame_with_version(
        MAGIC_MANIFEST,
        version,
        seq,
        payload,
        SMALL_FRAME_BOUND,
        seal_cipher,
    ) else {
        return;
    };
    if !trailing.is_empty() {
        frame.extend_from_slice(&trailing[..trailing.len().min(256)]);
    }
    if fs::write(backup_dir.join("manifest.vdb"), &frame).is_err() {
        return;
    }

    if !companion_bytes.is_empty() {
        let _ = fs::write(backup_dir.join("backup.vdb"), companion_bytes);
        let _ = fs::write(backup_dir.join("wal_archive.log"), companion_bytes);
        let _ = fs::write(backup_dir.join(SECURITY_CATALOG_FILE), companion_bytes);
    }

    let _ = peek_manifest_version(&backup_dir.join("manifest.vdb"));
    let _ = read_backup_manifest_v2(&backup_dir, seal_cipher);

    // Wrong key / encryption mismatch must fail closed without publishing manifest.vdb.
    let target_wrong = root.path().join("dst_wrong");
    let wrong_res = if encrypted {
        restore_pitr(
            &backup_dir,
            &target_wrong,
            Some(key_b),
            Some(key_b),
            target_seq,
            false,
        )
    } else {
        restore_pitr(
            &backup_dir,
            &target_wrong,
            Some(key_a),
            Some(key_a),
            target_seq,
            false,
        )
    };
    assert!(
        wrong_res.is_err(),
        "restore_pitr accepted wrong key or encryption mismatch"
    );
    assert!(
        !target_wrong.join("manifest.vdb").exists(),
        "failed restore_pitr leaked manifest.vdb"
    );

    // Check semantic traversal rejection before invoking restore_pitr with matching key.
    let must_reject_traversal = match version {
        FORMAT_VERSION => serde_json::from_slice::<Manifest>(payload)
            .ok()
            .and_then(|m| m.checkpoint_file)
            .is_some_and(|name| has_invalid_archive_name(&name)),
        BACKUP_FORMAT_CHUNKED_V2 => serde_json::from_slice::<BackupManifestV2>(payload)
            .ok()
            .and_then(|m| m.wal_archive_file)
            .is_some_and(|name| has_invalid_archive_name(&name)),
        _ => true,
    };

    let target_match = root.path().join("dst_match");
    let match_res = if encrypted {
        restore_pitr(
            &backup_dir,
            &target_match,
            Some(key_a),
            Some(key_a),
            target_seq,
            false,
        )
    } else {
        restore_pitr(&backup_dir, &target_match, None, None, target_seq, true)
    };
    if must_reject_traversal {
        assert!(
            match_res.is_err(),
            "restore_pitr failed to reject traversal filename in v{version} manifest"
        );
    }
    if match_res.is_err() {
        assert!(
            !target_match.join("manifest.vdb").exists(),
            "failed restore_pitr left published manifest.vdb"
        );
    }
}

fn fuzz_raw_bytes(payload: &[u8], key_a: &EncryptionKey, key_b: &EncryptionKey) {
    let cipher_a = AeadCipher::new(key_a);
    let cipher_b = AeadCipher::new(key_b);

    // In-memory frame decodes across v1/v2 manifests, checkpoints, and WAL frames.
    for cipher in [None, Some(&cipher_a), Some(&cipher_b)] {
        for magic in [MAGIC_MANIFEST, MAGIC_CHECKPOINT, MAGIC_WAL] {
            let mut c1 = Cursor::new(payload);
            let _ = decode_frame(&mut c1, magic, SMALL_FRAME_BOUND, cipher);
            let mut c2 = Cursor::new(payload);
            let _ = decode_frame_with_version(
                &mut c2,
                magic,
                FORMAT_VERSION_V2,
                MAX_BACKUP_CHUNK_BYTES,
                cipher,
            );
        }
    }

    // Raw JSON structural decode checks.
    let _ = serde_json::from_slice::<Manifest>(payload);
    let _ = serde_json::from_slice::<BackupManifestV2>(payload);
    let _ = serde_json::from_slice::<CheckpointState>(payload);

    // Direct filesystem-backed raw manifest / catalog decode.
    let Some(root) = TempDir::new("raw") else {
        return;
    };
    let backup_dir = root.path().join("bak");
    if fs::create_dir(&backup_dir).is_err() {
        return;
    }
    if fs::write(backup_dir.join("manifest.vdb"), payload).is_err() {
        return;
    }
    let _ = peek_manifest_version(&backup_dir.join("manifest.vdb"));
    let _ = read_backup_manifest_v2(&backup_dir, None);
    let _ = read_backup_manifest_v2(&backup_dir, Some(&cipher_a));
    let _ = read_backup_manifest_v2(&backup_dir, Some(&cipher_b));

    let target_enc = root.path().join("dst_enc");
    if restore_pitr(
        &backup_dir,
        &target_enc,
        Some(key_a),
        Some(key_a),
        None,
        false,
    )
    .is_err()
    {
        assert!(!target_enc.join("manifest.vdb").exists());
    }
    let target_plain = root.path().join("dst_plain");
    if restore_pitr(&backup_dir, &target_plain, None, None, Some(1), true).is_err() {
        assert!(!target_plain.join("manifest.vdb").exists());
    }

    // Exercise VDBSECC1 security catalog decoder directly (right key & wrong key).
    let cat_path = backup_dir.join(SECURITY_CATALOG_FILE);
    if fs::write(&cat_path, payload).is_ok() {
        let _ =
            SecurityManager::load_encrypted_catalog(SecurityConfig::default(), &cat_path, key_a);
        let _ =
            SecurityManager::load_encrypted_catalog(SecurityConfig::default(), &cat_path, key_b);
    }
}

fn fuzz_multifile_backup(payload: &[u8], key_a: &EncryptionKey, key_b: &EncryptionKey) {
    let Some(root) = TempDir::new("multi") else {
        return;
    };
    let backup_dir = root.path().join("bak");
    if fs::create_dir(&backup_dir).is_err() {
        return;
    }

    let names = [
        "manifest.vdb",
        "backup.vdb",
        "backup_chunk_000000.vdb",
        "backup_chunk_000001.vdb",
        "backup_chunk_000002.vdb",
        "wal_archive.log",
        SECURITY_CATALOG_FILE,
        SECURITY_CATALOG_INIT_MARKER,
        "manifest.tmp",
    ];

    let mut pos = 0usize;
    let target_seq = payload
        .first()
        .copied()
        .and_then(|b| (b != 0).then_some(u64::from(b % 16)));
    if !payload.is_empty() {
        pos = 1;
    }
    let mut written = 0usize;
    while pos + 3 <= payload.len() && written < 8 {
        let tag = payload[pos] as usize % names.len();
        let len = u16::from_le_bytes([payload[pos + 1], payload[pos + 2]]) as usize;
        pos += 3;
        let end = pos.saturating_add(len).min(payload.len());
        let _ = fs::write(backup_dir.join(names[tag]), &payload[pos..end]);
        pos = end;
        written += 1;
    }

    let cipher_a = AeadCipher::new(key_a);
    let cipher_b = AeadCipher::new(key_b);
    if backup_dir.join("manifest.vdb").exists() {
        let _ = peek_manifest_version(&backup_dir.join("manifest.vdb"));
        let _ = read_backup_manifest_v2(&backup_dir, Some(&cipher_a));
        let _ = read_backup_manifest_v2(&backup_dir, Some(&cipher_b));
        let _ = read_backup_manifest_v2(&backup_dir, None);
    }

    for (label, bk, tk, tseq, allow_plain) in [
        ("enc_full", Some(key_a), Some(key_a), None, false),
        ("enc_pitr", Some(key_a), Some(key_a), target_seq, false),
        ("wrong_key", Some(key_b), Some(key_b), target_seq, false),
        ("plain_pitr", None, None, target_seq, true),
    ] {
        let dst = root.path().join(label);
        if restore_pitr(&backup_dir, &dst, bk, tk, tseq, allow_plain).is_err() {
            assert!(
                !dst.join("manifest.vdb").exists(),
                "failed restore_pitr ({label}) left manifest.vdb behind"
            );
        }
    }
}

fn fuzz_orphan_and_generation_monotonicity(payload: &[u8], key_a: &EncryptionKey) {
    let Some(root) = TempDir::new("orphan") else {
        return;
    };
    let mask = payload.first().copied().unwrap_or(1);
    let tail = if payload.len() > 1 {
        &payload[1..]
    } else {
        &[]
    };

    // Part A: Missing manifest.vdb alongside any orphan artifact MUST fail closed.
    let orphan_dir = root.path().join("orphan");
    if fs::create_dir(&orphan_dir).is_ok() {
        let orphans = [
            "wal.log",
            "wal.tmp",
            "manifest.tmp",
            SECURITY_CATALOG_FILE,
            SECURITY_CATALOG_INIT_MARKER,
            "security_catalog.init.tmp",
            "ckpt_1_g1.vdb",
            ".security_catalog.vdb.tmp.99",
        ];
        let bits = if mask == 0 { 1 } else { mask };
        for (i, name) in orphans.iter().enumerate() {
            if (bits & (1u8 << i)) != 0 {
                let _ = fs::write(orphan_dir.join(name), &tail[..tail.len().min(64)]);
            }
        }
        let cfg = DiskConfig {
            encryption_key: Some(key_a.clone()),
            allow_unencrypted: false,
            max_frame_bytes: SMALL_FRAME_BOUND,
            ..DiskConfig::default()
        };
        let res = DiskJournal::open(&orphan_dir, &cfg);
        assert!(
            res.is_err(),
            "DiskJournal::open failed open with missing manifest and orphan artifacts (mask={bits:#x})"
        );
        assert!(
            !orphan_dir.join("manifest.vdb").exists(),
            "rejected DiskJournal::open created manifest.vdb"
        );
    }

    // Part B: Generation monotonicity and v1/v2 manifest flag invariants.
    if tail.len() >= 8 {
        let gen_probe = u64::from_le_bytes([
            tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6], tail[7],
        ]);
        let live_dir = root.path().join("live");
        let cfg = DiskConfig {
            encryption_key: Some(key_a.clone()),
            allow_unencrypted: false,
            max_frame_bytes: DiskConfig::default().max_frame_bytes,
            ..DiskConfig::default()
        };
        if let Ok((mut journal, _)) = DiskJournal::open(&live_dir, &cfg) {
            let state = CheckpointState {
                seq: 1,
                collections: std::collections::BTreeMap::new(),
                branches: Vec::new(),
                min_retained_seq: 0,
                rules: Vec::new(),
                sequences: Vec::new(),
                idempotency_markers: Vec::new(),
                idempotency_fingerprints: Vec::new(),
            };
            if journal
                .checkpoint_chunked(&state, MIN_BACKUP_CHUNK_BYTES)
                .is_ok()
            {
                let cur_gen = journal.manifest().checkpoint_generation;
                if gen_probe == 0 || gen_probe <= cur_gen {
                    let bad_idx = live_ckpt_index_name(state.seq, gen_probe);
                    let res = journal
                        .publish_chunked_checkpoint_and_reclaim_wal(state.seq, gen_probe, bad_idx);
                    assert!(
                        res.is_err(),
                        "non-monotonic generation {gen_probe} <= {cur_gen} was accepted"
                    );
                }
            }
        }

        // Wrapped fuzzed Manifest JSON into DiskJournal::open (safe wal_file only).
        let json_slice = &tail[8..tail.len().min(8 + MAX_WRAP_BYTES)];
        if let Ok(m) = serde_json::from_slice::<Manifest>(json_slice) {
            if m.wal_file == "wal.log"
                && !m
                    .checkpoint_file
                    .as_deref()
                    .is_some_and(has_invalid_archive_name)
            {
                let m_dir = root.path().join("mdir");
                if fs::create_dir(&m_dir).is_ok() {
                    let cipher = AeadCipher::new(key_a);
                    let frame_ver = if m.format_version == FORMAT_VERSION_V2 {
                        FORMAT_VERSION_V2
                    } else {
                        FORMAT_VERSION
                    };
                    if let Ok(frame) = encode_frame_with_version(
                        MAGIC_MANIFEST,
                        frame_ver,
                        m.checkpoint_seq,
                        json_slice,
                        SMALL_FRAME_BOUND,
                        Some(&cipher),
                    ) {
                        if fs::write(m_dir.join("manifest.vdb"), &frame).is_ok() {
                            let res = DiskJournal::open(&m_dir, &cfg);
                            let bad_v1 = m.format_version == FORMAT_VERSION
                                && (m.checkpoint_chunked || m.checkpoint_generation != 0);
                            let bad_v2 = m.format_version == FORMAT_VERSION_V2
                                && (!m.checkpoint_chunked || m.checkpoint_generation == 0);
                            if bad_v1 || bad_v2 {
                                assert!(
                                    res.is_err(),
                                    "invalid manifest v{} flags accepted by DiskJournal::open",
                                    m.format_version
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn fuzz_wal_pitr_stream(payload: &[u8], key_a: &EncryptionKey, key_b: &EncryptionKey) {
    let Some(root) = TempDir::new("wal") else {
        return;
    };
    let target_seq = payload.first().map(|b| u64::from(*b % 8) + 1).unwrap_or(1);
    let data = if payload.len() > 1 {
        &payload[1..]
    } else {
        &[]
    };
    let wal_path = root.path().join("wal_archive.log");
    let dst_path = root.path().join("wal.log");
    if fs::write(&wal_path, data).is_err() {
        return;
    }

    let cipher_a = AeadCipher::new(key_a);
    let cipher_b = AeadCipher::new(key_b);
    let _ = stream_pitr_wal_restore(
        &wal_path,
        &dst_path,
        target_seq,
        None,
        None,
        SMALL_FRAME_BOUND,
    );
    let _ = stream_pitr_wal_restore(
        &wal_path,
        &dst_path,
        target_seq,
        Some(&cipher_a),
        Some(&cipher_a),
        SMALL_FRAME_BOUND,
    );
    let _ = stream_pitr_wal_restore(
        &wal_path,
        &dst_path,
        target_seq,
        Some(&cipher_b),
        Some(&cipher_a),
        SMALL_FRAME_BOUND,
    );

    // Also try wrapping `data` as a valid WAL frame with a fuzzed sequence to exercise gap logic.
    if data.len() <= MAX_WRAP_BYTES {
        let seq = u64::from(payload.first().copied().unwrap_or(0));
        if let Ok(frame) = encode_frame(MAGIC_WAL, seq, data, SMALL_FRAME_BOUND, Some(&cipher_a)) {
            if fs::write(&wal_path, &frame).is_ok() {
                let res = stream_pitr_wal_restore(
                    &wal_path,
                    &dst_path,
                    target_seq,
                    Some(&cipher_a),
                    Some(&cipher_a),
                    SMALL_FRAME_BOUND,
                );
                if seq != 1 {
                    assert!(
                        res.is_err(),
                        "stream_pitr_wal_restore accepted WAL not starting at seq 1 (got {seq})"
                    );
                }
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > MAX_INPUT_BYTES {
        return;
    }
    let key_a = EncryptionKey::from_bytes([0x51u8; 32]);
    let key_b = EncryptionKey::from_bytes([0xA9u8; 32]);
    let mode = data[0] % 5;
    let payload = &data[1..];

    match mode {
        0 => fuzz_raw_bytes(payload, &key_a, &key_b),
        1 => {
            let flags = payload.first().copied().unwrap_or(0);
            let rest = if payload.len() > 1 {
                &payload[1..]
            } else {
                &[]
            };
            let encrypted = (flags & 1) != 0;
            let version = if (flags & 2) != 0 {
                BACKUP_FORMAT_CHUNKED_V2
            } else {
                FORMAT_VERSION
            };
            let seq = u64::from((flags >> 2) & 0x0f);
            let target_seq = ((flags & 0x40) != 0).then_some(seq);
            let split = rest.len().min(MAX_WRAP_BYTES);
            let json_bytes = &rest[..split];
            let trailing = &rest[split..];
            write_framed_manifest_and_restore(
                json_bytes, version, seq, &key_a, &key_b, target_seq, encrypted, trailing, trailing,
            );
        }
        2 => fuzz_multifile_backup(payload, &key_a, &key_b),
        3 => fuzz_orphan_and_generation_monotonicity(payload, &key_a),
        _ => fuzz_wal_pitr_stream(payload, &key_a, &key_b),
    }
});
