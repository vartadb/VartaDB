//! Wave 70 (`OD-P3-W69-001` Option 2): Storage-layer regression tests for:
//! - `DiskJournal::open` legacy v1 `manifest.checkpoint_file` single-component & symlink guards
//! - `DiskJournal::open` v1 and v2 `manifest.wal_file` single-component & symlink guards
//!   (verifying external files are neither created nor truncated)
//! - `DiskJournal::publish_checkpoint_and_reclaim_wal` traversal rejection
//! - Missing `manifest.vdb` with orphan `wal.log.reclaim.tmp` fail-closed detection
//! - `read_live_checkpoint_index` `chunk_size_bytes` bounds enforcement
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{
    encode_frame, encode_frame_with_version, FORMAT_VERSION, FORMAT_VERSION_V2, MAGIC_CHECKPOINT,
    MAGIC_MANIFEST,
};
use varta_storage::{
    live_ckpt_index_name, read_live_checkpoint_index, write_chunked_live_checkpoint,
    CheckpointState, DiskConfig, DiskJournal, LiveCheckpointIndex, Manifest,
    DEFAULT_LIVE_CKPT_CHUNK_BYTES, MAGIC_LIVE_CKPT_INDEX, MAX_LIVE_CKPT_CHUNK_BYTES,
    MIN_LIVE_CKPT_CHUNK_BYTES,
};
use varta_types::ErrorCode;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w70_stor_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(key: Option<EncryptionKey>) -> DiskConfig {
    DiskConfig {
        allow_unencrypted: key.is_none(),
        encryption_key: key,
        ..DiskConfig::default()
    }
}

fn empty_state(seq: u64) -> CheckpointState {
    CheckpointState {
        seq,
        collections: BTreeMap::new(),
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: Vec::new(),
        idempotency_fingerprints: Vec::new(),
    }
}

fn write_manifest(dir: &Path, manifest: &Manifest, cipher: Option<&AeadCipher>) {
    fs::create_dir_all(dir).unwrap();
    let payload = serde_json::to_vec(manifest).unwrap();
    let frame = if manifest.format_version == FORMAT_VERSION_V2 {
        encode_frame_with_version(
            MAGIC_MANIFEST,
            FORMAT_VERSION_V2,
            manifest.checkpoint_seq,
            &payload,
            16 * 1024 * 1024,
            cipher,
        )
        .unwrap()
    } else {
        encode_frame(
            MAGIC_MANIFEST,
            manifest.checkpoint_seq,
            &payload,
            16 * 1024 * 1024,
            cipher,
        )
        .unwrap()
    };
    fs::write(dir.join("manifest.vdb"), frame).unwrap();
}

#[test]
fn w70_journal_open_rejects_v1_checkpoint_file_and_wal_file_traversal() {
    let root = temp_dir("traversal");
    let key = EncryptionKey::generate();
    let escape_ckpt = root.join("escape_ckpt.vdb");
    let escape_wal = root.join("escape_wal.log");
    let sentinel = b"DO_NOT_TOUCH_OR_TRUNCATE";
    fs::write(&escape_wal, sentinel).unwrap();

    for (label, use_key) in [("enc", Some(key.clone())), ("plain", None)] {
        let cipher = use_key.as_ref().map(AeadCipher::new);
        let ckpt_frame = encode_frame(
            MAGIC_CHECKPOINT,
            5,
            &serde_json::to_vec(&empty_state(5)).unwrap(),
            16 * 1024 * 1024,
            cipher.as_ref(),
        )
        .unwrap();
        fs::write(&escape_ckpt, &ckpt_frame).unwrap();

        let abs_ckpt = escape_ckpt.to_string_lossy().into_owned();
        let abs_wal = escape_wal.to_string_lossy().into_owned();
        let bad_ckpt_names = [
            "../escape_ckpt.vdb",
            abs_ckpt.as_str(),
            "sub/ckpt.vdb",
            "sub\\ckpt.vdb",
            "bad\0name.vdb",
            "",
            ".",
            "..",
        ];
        for (idx, bad) in bad_ckpt_names.iter().enumerate() {
            let db = root.join(format!("v1_ckpt_{label}_{idx}"));
            write_manifest(
                &db,
                &Manifest {
                    format_version: FORMAT_VERSION,
                    encrypted: cipher.is_some(),
                    checkpoint_seq: 5,
                    checkpoint_file: Some((*bad).to_string()),
                    wal_file: "wal.log".to_string(),
                    checkpoint_generation: 0,
                    checkpoint_chunked: false,
                    security_catalog_version: None,
                    security_catalog_generation: None,
                },
                cipher.as_ref(),
            );
            let err = DiskJournal::open(&db, &disk_cfg(use_key.clone())).unwrap_err();
            assert_eq!(err.code, ErrorCode::Corruption, "v1 ckpt {label} {bad:?}");
        }

        // v1 and v2 wal_file traversal must fail closed without creating or truncating external files.
        let nonexist_outside = root.join(format!("must_not_exist_{label}.log"));
        let nonexist_abs = nonexist_outside.to_string_lossy().into_owned();
        let bad_wal_names = [
            "../escape_wal.log",
            abs_wal.as_str(),
            nonexist_abs.as_str(),
            "sub/wal.log",
            "sub\\wal.log",
            "bad\0wal.log",
            "",
            ".",
            "..",
        ];
        for (idx, bad) in bad_wal_names.iter().enumerate() {
            let db_v1 = root.join(format!("v1_wal_{label}_{idx}"));
            write_manifest(
                &db_v1,
                &Manifest {
                    format_version: FORMAT_VERSION,
                    encrypted: cipher.is_some(),
                    checkpoint_seq: 0,
                    checkpoint_file: None,
                    wal_file: (*bad).to_string(),
                    checkpoint_generation: 0,
                    checkpoint_chunked: false,
                    security_catalog_version: None,
                    security_catalog_generation: None,
                },
                cipher.as_ref(),
            );
            let err = DiskJournal::open(&db_v1, &disk_cfg(use_key.clone())).unwrap_err();
            assert_eq!(err.code, ErrorCode::Corruption, "v1 wal {label} {bad:?}");

            let db_v2 = root.join(format!("v2_wal_{label}_{idx}"));
            fs::create_dir_all(&db_v2).unwrap();
            let (idx_name, _) = write_chunked_live_checkpoint(
                &db_v2,
                16 * 1024 * 1024,
                cipher.as_ref(),
                &empty_state(3),
                1,
                DEFAULT_LIVE_CKPT_CHUNK_BYTES,
            )
            .unwrap();
            write_manifest(
                &db_v2,
                &Manifest {
                    format_version: FORMAT_VERSION_V2,
                    encrypted: cipher.is_some(),
                    checkpoint_seq: 3,
                    checkpoint_file: Some(idx_name),
                    wal_file: (*bad).to_string(),
                    checkpoint_generation: 1,
                    checkpoint_chunked: true,
                    security_catalog_version: None,
                    security_catalog_generation: None,
                },
                cipher.as_ref(),
            );
            let err = DiskJournal::open(&db_v2, &disk_cfg(use_key.clone())).unwrap_err();
            assert_eq!(err.code, ErrorCode::Corruption, "v2 wal {label} {bad:?}");
        }
        assert!(
            !nonexist_outside.exists(),
            "wal_file traversal created file outside data dir"
        );
        assert_eq!(
            fs::read(&escape_wal).unwrap(),
            sentinel,
            "wal_file traversal modified or truncated external file"
        );
    }

    // `publish_checkpoint_and_reclaim_wal` rejects invalid checkpoint_file names before manifest replace.
    let pub_dir = root.join("pub_reject");
    let (mut j, _) = DiskJournal::open(&pub_dir, &disk_cfg(Some(key))).unwrap();
    for bad in ["../escape.vdb", "sub/ckpt.vdb", "a\\b.vdb", "", ".."] {
        let err = j
            .publish_checkpoint_and_reclaim_wal(1, bad.to_string())
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption, "publish {bad:?}");
    }

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn w70_journal_open_rejects_leaf_symlink_ckpt_and_wal() {
    let root = temp_dir("symlinks");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let ext_ckpt = root.join("ext_ckpt.vdb");
    let ext_wal = root.join("ext_wal.log");
    let ckpt_frame = encode_frame(
        MAGIC_CHECKPOINT,
        2,
        &serde_json::to_vec(&empty_state(2)).unwrap(),
        16 * 1024 * 1024,
        Some(&cipher),
    )
    .unwrap();
    fs::write(&ext_ckpt, ckpt_frame).unwrap();
    fs::write(&ext_wal, b"EXT_SENTINEL").unwrap();

    let db_ckpt = root.join("db_ckpt_link");
    write_manifest(
        &db_ckpt,
        &Manifest {
            format_version: FORMAT_VERSION,
            encrypted: true,
            checkpoint_seq: 2,
            checkpoint_file: Some("ckpt_2.vdb".to_string()),
            wal_file: "wal.log".to_string(),
            checkpoint_generation: 0,
            checkpoint_chunked: false,
            security_catalog_version: None,
            security_catalog_generation: None,
        },
        Some(&cipher),
    );
    std::os::unix::fs::symlink(&ext_ckpt, db_ckpt.join("ckpt_2.vdb")).unwrap();
    let err = DiskJournal::open(&db_ckpt, &disk_cfg(Some(key.clone()))).unwrap_err();
    assert_eq!(err.code, ErrorCode::Corruption);

    let db_wal = root.join("db_wal_link");
    write_manifest(
        &db_wal,
        &Manifest {
            format_version: FORMAT_VERSION,
            encrypted: true,
            checkpoint_seq: 0,
            checkpoint_file: None,
            wal_file: "wal.log".to_string(),
            checkpoint_generation: 0,
            checkpoint_chunked: false,
            security_catalog_version: None,
            security_catalog_generation: None,
        },
        Some(&cipher),
    );
    std::os::unix::fs::symlink(&ext_wal, db_wal.join("wal.log")).unwrap();
    let err = DiskJournal::open(&db_wal, &disk_cfg(Some(key))).unwrap_err();
    assert_eq!(err.code, ErrorCode::Corruption);
    assert_eq!(fs::read(&ext_wal).unwrap(), b"EXT_SENTINEL");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn w70_orphan_wal_reclaim_tmp_and_index_chunk_size_bounds_fail_closed() {
    let root = temp_dir("orphan_and_idx");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);

    // Missing manifest.vdb with wal.log.reclaim.tmp must fail closed.
    let orphan_dir = root.join("orphan_reclaim");
    fs::create_dir_all(&orphan_dir).unwrap();
    fs::write(orphan_dir.join("wal.log.reclaim.tmp"), b"stale").unwrap();
    let err = DiskJournal::open(&orphan_dir, &disk_cfg(Some(key.clone()))).unwrap_err();
    assert_eq!(err.code, ErrorCode::Corruption);

    // Invalid chunk_size_bytes in VDLI index must fail closed with Corruption.
    for (idx, bad_chunk_size) in [
        0usize,
        MIN_LIVE_CKPT_CHUNK_BYTES - 1,
        MAX_LIVE_CKPT_CHUNK_BYTES + 1,
    ]
    .iter()
    .enumerate()
    {
        let dir = root.join(format!("bad_idx_{idx}"));
        fs::create_dir_all(&dir).unwrap();
        let idx_name = live_ckpt_index_name(4, 1);
        let meta = LiveCheckpointIndex {
            format_version: FORMAT_VERSION_V2,
            seq: 4,
            generation: 1,
            chunk_size_bytes: *bad_chunk_size,
            total_plain_bytes: 0,
            chunk_chain_sha256: "GENESIS".to_string(),
            chunks: Vec::new(),
        };
        let frame = encode_frame_with_version(
            MAGIC_LIVE_CKPT_INDEX,
            FORMAT_VERSION_V2,
            4,
            &serde_json::to_vec(&meta).unwrap(),
            16 * 1024 * 1024,
            Some(&cipher),
        )
        .unwrap();
        fs::write(dir.join(&idx_name), frame).unwrap();
        let err =
            read_live_checkpoint_index(&dir, &idx_name, 4, 1, 16 * 1024 * 1024, Some(&cipher))
                .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::Corruption,
            "bad chunk_size_bytes={bad_chunk_size}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}
