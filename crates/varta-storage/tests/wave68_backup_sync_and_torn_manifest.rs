//! Wave 68 Q5 — Storage-layer tests for `backup_stream::atomic_write_file` parent `sync_dir`,
//! torn `manifest.vdb` (0, 3, 5, len/2 bytes) across v1/v2 encrypted & unencrypted manifests,
//! intact `manifest.vdb` + torn `manifest.tmp`, and missing `manifest.vdb` with orphan artifacts.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::{
    peek_manifest_version, read_backup_manifest_v2, write_backup_manifest_v2, BackupManifestV2,
    CheckpointState, ChunkedBackupReader, ChunkedBackupWriter, DiskConfig, DiskJournal, WalEntry,
    BACKUP_FORMAT_CHUNKED_V2, MIN_BACKUP_CHUNK_BYTES,
};
use varta_types::ErrorCode;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w68_stor_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn clone_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap().flatten() {
        let p = entry.path();
        if p.is_file() {
            fs::copy(&p, dst.join(entry.file_name())).unwrap();
        }
    }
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

#[test]
fn w68_backup_atomic_write_sync_dir_positive_and_missing_dir_fails_closed() {
    let root = temp_dir("sync_dir");
    let key = EncryptionKey::generate();
    let payload: Vec<u8> = (0..5000usize).map(|i| (i % 251) as u8).collect();

    for (label, use_cipher) in [("encrypted", true), ("plain", false)] {
        let bak_dir = root.join(label);
        fs::create_dir_all(&bak_dir).unwrap();
        let cipher = use_cipher.then(|| AeadCipher::new(&key));

        let mut writer =
            ChunkedBackupWriter::new(&bak_dir, MIN_BACKUP_CHUNK_BYTES, cipher.as_ref()).unwrap();
        writer.write_all(&payload).unwrap();
        let summary = writer.finish().unwrap();
        assert!(summary.chunks.len() >= 4);

        let manifest = BackupManifestV2 {
            format_version: BACKUP_FORMAT_CHUNKED_V2,
            encrypted: use_cipher,
            checkpoint_seq: 12,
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
        write_backup_manifest_v2(&bak_dir, &manifest, cipher.as_ref()).unwrap();

        // Atomic write + rename + sync_dir must leave zero `.tmp` leftovers.
        for entry in fs::read_dir(&bak_dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.ends_with(".tmp"),
                "unexpected leftover temp file '{name}'"
            );
        }

        let loaded = read_backup_manifest_v2(&bak_dir, cipher.as_ref()).unwrap();
        assert_eq!(loaded, manifest);
        let mut reader = ChunkedBackupReader::new(&bak_dir, &loaded, cipher.as_ref()).unwrap();
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        reader.verify_complete().unwrap();
        assert_eq!(out, payload);

        // Torn backup manifest (0, 3, 5, len/2) must fail closed on peek and read.
        let orig_len = fs::metadata(bak_dir.join("manifest.vdb")).unwrap().len();
        for cut in [0u64, 3, 5, orig_len / 2] {
            let torn_dir = root.join(format!("torn_bak_{label}_{cut}"));
            clone_dir(&bak_dir, &torn_dir);
            let m_path = torn_dir.join("manifest.vdb");
            let f = OpenOptions::new().write(true).open(&m_path).unwrap();
            f.set_len(cut).unwrap();
            drop(f);

            if cut < 6 {
                let peek_err = peek_manifest_version(&m_path).unwrap_err();
                assert_eq!(peek_err.code, ErrorCode::Corruption);
            } else {
                assert_eq!(
                    peek_manifest_version(&m_path).unwrap(),
                    BACKUP_FORMAT_CHUNKED_V2
                );
            }

            let read_err = read_backup_manifest_v2(&torn_dir, cipher.as_ref()).unwrap_err();
            assert_eq!(read_err.code, ErrorCode::Corruption);
        }
    }

    // `platform::sync_dir` succeeds on an existing directory and fails closed on a missing one.
    varta_storage::platform::sync_dir(&root).unwrap();
    let missing_err = varta_storage::platform::sync_dir(&root.join("does_not_exist")).unwrap_err();
    assert_eq!(missing_err.code, ErrorCode::StorageError);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn w68_torn_live_manifest_v1_and_v2_encrypted_and_plain_fail_closed() {
    let root = temp_dir("torn_live");
    let key = EncryptionKey::generate();

    for (label, use_key) in [("enc", Some(key.clone())), ("plain", None)] {
        // v1 live manifest.
        let v1_dir = root.join(format!("v1_{label}"));
        {
            let (mut j, _rec) = DiskJournal::open(&v1_dir, &disk_cfg(use_key.clone())).unwrap();
            assert_eq!(j.manifest().format_version, 1);
            j.append_commit(&WalEntry {
                seq: 1,
                txn_id: [1u8; 16],
                commit_seq: None,
                ops: Vec::new(),
            })
            .unwrap();
        }

        // v2 live manifest via chunked checkpoint.
        let v2_dir = root.join(format!("v2_{label}"));
        {
            let (mut j, _rec) = DiskJournal::open(&v2_dir, &disk_cfg(use_key.clone())).unwrap();
            j.append_commit(&WalEntry {
                seq: 1,
                txn_id: [2u8; 16],
                commit_seq: None,
                ops: Vec::new(),
            })
            .unwrap();
            j.checkpoint_chunked(&empty_state(1), MIN_BACKUP_CHUNK_BYTES)
                .unwrap();
            assert_eq!(j.manifest().format_version, 2);
        }

        for (ver, src_dir) in [("v1", v1_dir), ("v2", v2_dir)] {
            let orig_len = fs::metadata(src_dir.join("manifest.vdb")).unwrap().len();
            for cut in [0u64, 3, 5, orig_len / 2] {
                let d = root.join(format!("torn_{ver}_{label}_{cut}"));
                clone_dir(&src_dir, &d);
                let m_path = d.join("manifest.vdb");
                let f = OpenOptions::new().write(true).open(&m_path).unwrap();
                f.set_len(cut).unwrap();
                drop(f);
                let before = fs::read(&m_path).unwrap();

                let err = DiskJournal::open(&d, &disk_cfg(use_key.clone())).unwrap_err();
                assert_eq!(
                    err.code,
                    ErrorCode::Corruption,
                    "{ver} {label} cut={cut} must fail closed"
                );
                assert_eq!(
                    fs::read(&m_path).unwrap(),
                    before,
                    "torn manifest must not be overwritten"
                );
            }

            // Intact manifest.vdb alongside a torn manifest.tmp still reopens cleanly.
            let with_tmp = root.join(format!("intact_with_tmp_{ver}_{label}"));
            clone_dir(&src_dir, &with_tmp);
            fs::write(with_tmp.join("manifest.tmp"), b"VDBM\x02").unwrap();
            let (_j, rec) = DiskJournal::open(&with_tmp, &disk_cfg(use_key.clone())).unwrap();
            assert_eq!(rec.latest_seq, 1);
        }
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn w68_missing_manifest_with_orphan_artifacts_fails_closed() {
    let root = temp_dir("missing_manifest");
    let key = EncryptionKey::generate();

    let artifacts = [
        "wal.log",
        "wal.tmp",
        "manifest.tmp",
        "security_catalog.vdb",
        "security_catalog.initialized",
        "security_catalog.init.tmp",
        "ckpt_1_g1.vdb",
        ".security_catalog.vdb.tmp.4242",
    ];
    for artifact in artifacts {
        let dir = root.join(format!("orphan_{artifact}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(artifact), b"orphan").unwrap();
        let err = DiskJournal::open(&dir, &disk_cfg(Some(key.clone()))).unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::Corruption,
            "missing manifest with '{artifact}' must fail closed"
        );
        assert!(
            !dir.join("manifest.vdb").exists(),
            "rejected open with '{artifact}' must not create manifest.vdb"
        );
    }

    // Positive control: fresh empty directory still initializes cleanly.
    let fresh = root.join("fresh_ok");
    let (j, rec) = DiskJournal::open(&fresh, &disk_cfg(Some(key))).unwrap();
    assert_eq!(j.manifest().format_version, 1);
    assert_eq!(rec.latest_seq, 0);
    assert!(fresh.join("manifest.vdb").exists());

    let _ = fs::remove_dir_all(&root);
}
