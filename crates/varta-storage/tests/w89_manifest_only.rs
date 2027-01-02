//! Wave 89 Track G — Authenticated manifest-only inspection (`DiskJournal::read_manifest_only`).
//!
//! Verifies that `read_manifest_only`:
//! 1. Reads and validates encrypted and unencrypted v1 and v2 manifests without acquiring
//!    the directory lock or reading/deserializing any checkpoint payload or WAL.
//! 2. Preserves full fail-closed checks: wrong key, missing key, encryption mode mismatch,
//!    bad magic, unsupported version, header/body version & seq mismatch, CRC/AEAD tamper,
//!    truncation, trailing bytes, v1/v2 invariant violations, missing manifest, and symlinks.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{
    encode_frame, encode_frame_with_version, FORMAT_VERSION, FORMAT_VERSION_V2, MAGIC_MANIFEST,
};
use varta_storage::{
    live_ckpt_index_name, CheckpointState, DiskConfig, DiskJournal, Manifest, WalEntry,
    MIN_LIVE_CKPT_CHUNK_BYTES,
};
use varta_types::ErrorCode;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w89_manifest_{label}_{}", Uuid::new_v4()));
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

fn empty_wal(seq: u64) -> WalEntry {
    WalEntry {
        seq,
        txn_id: [seq as u8; 16],
        commit_seq: Some(seq),
        ops: Vec::new(),
    }
}

fn append_upto(j: &mut DiskJournal, target_seq: u64) {
    for seq in 1..=target_seq {
        j.append_commit(&empty_wal(seq)).unwrap();
    }
}

fn write_manifest_frame(
    dir: &Path,
    frame_version: u16,
    frame_seq: u64,
    payload: &[u8],
    cipher: Option<&AeadCipher>,
) {
    let frame = encode_frame_with_version(
        MAGIC_MANIFEST,
        frame_version,
        frame_seq,
        payload,
        16 * 1024 * 1024,
        cipher,
    )
    .unwrap();
    fs::write(dir.join("manifest.vdb"), frame).unwrap();
}

#[test]
fn w89_read_manifest_only_v1_and_v2_encrypted_and_plain_without_ckpt_or_lock() {
    let root = temp_dir("positive");
    let key = EncryptionKey::generate();

    for (label, use_key) in [("encrypted", Some(key.clone())), ("plain", None)] {
        // v1 checkpointed journal
        let v1_dir = root.join(format!("v1_{label}"));
        let cfg = disk_cfg(use_key.clone());
        let expected_v1 = {
            let (mut j, _) = DiskJournal::open(&v1_dir, &cfg).unwrap();
            append_upto(&mut j, 1);
            j.checkpoint(&empty_state(1)).unwrap();

            // Must succeed while DiskJournal holds the directory lock (no lock contention).
            let live = DiskJournal::read_manifest_only(&v1_dir, &cfg).unwrap();
            assert_eq!(live, *j.manifest());
            live
        };
        assert_eq!(expected_v1.format_version, FORMAT_VERSION);
        assert_eq!(expected_v1.checkpoint_seq, 1);
        assert_eq!(expected_v1.checkpoint_generation, 0);
        assert!(!expected_v1.checkpoint_chunked);

        // Removing checkpoint and WAL files proves read_manifest_only never opens/deserializes them.
        let v1_no_ckpt = root.join(format!("v1_no_ckpt_{label}"));
        clone_dir(&v1_dir, &v1_no_ckpt);
        if let Some(ref ckpt) = expected_v1.checkpoint_file {
            fs::remove_file(v1_no_ckpt.join(ckpt)).unwrap();
        }
        let _ = fs::remove_file(v1_no_ckpt.join("wal.log"));
        assert_eq!(
            DiskJournal::read_manifest_only(&v1_no_ckpt, &cfg).unwrap(),
            expected_v1
        );

        // v2 chunked checkpointed journal
        let v2_dir = root.join(format!("v2_{label}"));
        let expected_v2 = {
            let (mut j, _) = DiskJournal::open(&v2_dir, &cfg).unwrap();
            append_upto(&mut j, 7);
            j.checkpoint_chunked(&empty_state(7), MIN_LIVE_CKPT_CHUNK_BYTES)
                .unwrap();

            let live = DiskJournal::read_manifest_only(&v2_dir, &cfg).unwrap();
            assert_eq!(live, *j.manifest());
            live
        };
        assert_eq!(expected_v2.format_version, FORMAT_VERSION_V2);
        assert_eq!(expected_v2.checkpoint_seq, 7);
        assert!(expected_v2.checkpoint_generation >= 1);
        assert!(expected_v2.checkpoint_chunked);

        // Corrupting the v2 checkpoint index must NOT affect read_manifest_only.
        let v2_bad_ckpt = root.join(format!("v2_bad_ckpt_{label}"));
        clone_dir(&v2_dir, &v2_bad_ckpt);
        let idx_name = expected_v2.checkpoint_file.clone().unwrap();
        fs::write(v2_bad_ckpt.join(&idx_name), b"not-a-valid-checkpoint-index").unwrap();
        assert_eq!(
            DiskJournal::read_manifest_only(&v2_bad_ckpt, &cfg).unwrap(),
            expected_v2
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn w89_read_manifest_only_rejects_wrong_key_missing_key_and_mode_mismatch() {
    let root = temp_dir("auth");
    let key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::from_bytes([0x5a; 32]);
    let enc_cfg = disk_cfg(Some(key.clone()));
    let wrong_cfg = disk_cfg(Some(wrong_key));
    let plain_cfg = disk_cfg(None);
    let forbidden_cfg = DiskConfig::default();

    // v1 encrypted
    let v1_dir = root.join("v1_enc");
    {
        let (mut j, _) = DiskJournal::open(&v1_dir, &enc_cfg).unwrap();
        append_upto(&mut j, 1);
        j.checkpoint(&empty_state(1)).unwrap();
    }
    // v2 encrypted
    let v2_dir = root.join("v2_enc");
    {
        let (mut j, _) = DiskJournal::open(&v2_dir, &enc_cfg).unwrap();
        append_upto(&mut j, 3);
        j.checkpoint_chunked(&empty_state(3), MIN_LIVE_CKPT_CHUNK_BYTES)
            .unwrap();
    }

    for (label, dir) in [("v1", &v1_dir), ("v2", &v2_dir)] {
        let wrong_err = DiskJournal::read_manifest_only(dir, &wrong_cfg)
            .expect_err(&format!("{label}: wrong key must fail closed"));
        assert!(
            matches!(
                wrong_err.code,
                ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
            ),
            "{label}: unexpected wrong-key error: {wrong_err:?}"
        );

        let mode_err = DiskJournal::read_manifest_only(dir, &plain_cfg).expect_err(&format!(
            "{label}: plain config on encrypted manifest must fail"
        ));
        assert_eq!(mode_err.code, ErrorCode::Corruption);

        let missing_key_err = DiskJournal::read_manifest_only(dir, &forbidden_cfg)
            .expect_err(&format!("{label}: missing key without opt-out must fail"));
        assert_eq!(missing_key_err.code, ErrorCode::Forbidden);
    }

    // Plain manifest opened with encryption key must fail closed.
    let plain_dir = root.join("v1_plain");
    {
        let (mut j, _) = DiskJournal::open(&plain_dir, &plain_cfg).unwrap();
        j.checkpoint(&empty_state(0)).unwrap();
    }
    let err = DiskJournal::read_manifest_only(&plain_dir, &enc_cfg).unwrap_err();
    assert_eq!(err.code, ErrorCode::Corruption);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn w89_read_manifest_only_rejects_tampering_truncation_trailing_and_invariants() {
    let root = temp_dir("tamper");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let cfg = disk_cfg(Some(key.clone()));

    let v2_dir = root.join("v2_src");
    let orig_manifest = {
        let (mut j, _) = DiskJournal::open(&v2_dir, &cfg).unwrap();
        append_upto(&mut j, 5);
        j.checkpoint_chunked(&empty_state(5), MIN_LIVE_CKPT_CHUNK_BYTES)
            .unwrap();
        j.manifest().clone()
    };
    let orig_bytes = fs::read(v2_dir.join("manifest.vdb")).unwrap();

    // 1. Missing manifest must fail closed with NotFound without creating files.
    let empty_dir = root.join("empty");
    fs::create_dir_all(&empty_dir).unwrap();
    let err = DiskJournal::read_manifest_only(&empty_dir, &cfg).unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    assert!(!empty_dir.join("manifest.vdb").exists());

    // 2. Truncated manifests (0, 3, 5, len/2, len - 1).
    for cut in [0usize, 3, 5, orig_bytes.len() / 2, orig_bytes.len() - 1] {
        let d = root.join(format!("trunc_{cut}"));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("manifest.vdb"), &orig_bytes[..cut]).unwrap();
        let err = DiskJournal::read_manifest_only(&d, &cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption, "cut={cut}");
    }

    // 3. Bit flips across magic, header, nonce/CRC, and ciphertext/tag.
    for pos in [0usize, 10, 25, 45, orig_bytes.len() - 1] {
        let d = root.join(format!("flip_{pos}"));
        fs::create_dir_all(&d).unwrap();
        let mut tampered = orig_bytes.clone();
        tampered[pos] ^= 0x01;
        fs::write(d.join("manifest.vdb"), &tampered).unwrap();
        let err = DiskJournal::read_manifest_only(&d, &cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption, "pos={pos}");
    }

    // 4. Unexpected trailing byte appended after a valid manifest frame.
    {
        let d = root.join("trailing");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("manifest.vdb"), &orig_bytes).unwrap();
        let mut f = OpenOptions::new()
            .append(true)
            .open(d.join("manifest.vdb"))
            .unwrap();
        f.write_all(b"!").unwrap();
        let err = DiskJournal::read_manifest_only(&d, &cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
    }

    // 5. Unsupported format version (99).
    {
        let d = root.join("bad_ver");
        fs::create_dir_all(&d).unwrap();
        let payload = serde_json::to_vec(&orig_manifest).unwrap();
        write_manifest_frame(
            &d,
            99,
            orig_manifest.checkpoint_seq,
            &payload,
            Some(&cipher),
        );
        let err = DiskJournal::read_manifest_only(&d, &cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedVersion);
    }

    // 6. Frame header seq != inner manifest.checkpoint_seq.
    {
        let d = root.join("seq_mismatch");
        fs::create_dir_all(&d).unwrap();
        let payload = serde_json::to_vec(&orig_manifest).unwrap();
        write_manifest_frame(
            &d,
            FORMAT_VERSION_V2,
            orig_manifest.checkpoint_seq + 1,
            &payload,
            Some(&cipher),
        );
        let err = DiskJournal::read_manifest_only(&d, &cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
    }

    // 7. v1 manifest with checkpoint_chunked=true or checkpoint_generation > 0.
    {
        let d = root.join("v1_bad_flags");
        fs::create_dir_all(&d).unwrap();
        let bad = Manifest {
            format_version: FORMAT_VERSION,
            encrypted: true,
            checkpoint_seq: 5,
            checkpoint_file: Some("ckpt_5.vdb".to_string()),
            wal_file: "wal.log".to_string(),
            checkpoint_generation: 1,
            checkpoint_chunked: true,
            security_catalog_version: None,
            security_catalog_generation: None,
        };
        let payload = serde_json::to_vec(&bad).unwrap();
        let frame =
            encode_frame(MAGIC_MANIFEST, 5, &payload, 16 * 1024 * 1024, Some(&cipher)).unwrap();
        fs::write(d.join("manifest.vdb"), frame).unwrap();
        let err = DiskJournal::read_manifest_only(&d, &cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
    }

    // 8. v2 manifest with wrong checkpoint_file index name.
    {
        let d = root.join("v2_bad_idx");
        fs::create_dir_all(&d).unwrap();
        let mut bad = orig_manifest.clone();
        bad.checkpoint_file = Some(live_ckpt_index_name(
            bad.checkpoint_seq,
            bad.checkpoint_generation + 9,
        ));
        let payload = serde_json::to_vec(&bad).unwrap();
        write_manifest_frame(
            &d,
            FORMAT_VERSION_V2,
            bad.checkpoint_seq,
            &payload,
            Some(&cipher),
        );
        let err = DiskJournal::read_manifest_only(&d, &cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
    }

    // 9. Corrupt JSON payload inside properly encrypted/CRC-valid frame.
    {
        let d = root.join("bad_json");
        fs::create_dir_all(&d).unwrap();
        write_manifest_frame(&d, FORMAT_VERSION_V2, 5, b"{not json", Some(&cipher));
        let err = DiskJournal::read_manifest_only(&d, &cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
    }

    // 10. max_frame_bytes enforcement rejects oversized manifest before allocation.
    {
        let small_cfg = DiskConfig {
            max_frame_bytes: 16,
            ..cfg.clone()
        };
        let err = DiskJournal::read_manifest_only(&v2_dir, &small_cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
    }

    // 11. Symlink manifest.vdb (valid target and dangling) rejected fail-closed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym_valid = root.join("sym_valid");
        fs::create_dir_all(&sym_valid).unwrap();
        symlink(v2_dir.join("manifest.vdb"), sym_valid.join("manifest.vdb")).unwrap();
        let err = DiskJournal::read_manifest_only(&sym_valid, &cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);

        let sym_dangling = root.join("sym_dangling");
        fs::create_dir_all(&sym_dangling).unwrap();
        symlink(
            root.join("does_not_exist.vdb"),
            sym_dangling.join("manifest.vdb"),
        )
        .unwrap();
        let err = DiskJournal::read_manifest_only(&sym_dangling, &cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
    }

    let _ = fs::remove_dir_all(&root);
}
