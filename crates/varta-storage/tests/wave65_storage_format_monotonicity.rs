//! Wave 65 Addendum-002 Section 2: Storage Format Monotonicity & Malformed Manifest Tests.
//!
//! Covers:
//! - Low-level v2 -> v1 downgrade rejection in `DiskJournal::checkpoint()` and
//!   `DiskJournal::publish_checkpoint_and_reclaim_wal()`.
//! - Valid v1 -> v1 checkpointing before promotion and exact RC4-style v1 manifest JSON upgrade.
//! - Explicit rejection of malformed v1 (`checkpoint_chunked=true` or `checkpoint_generation > 0`)
//!   and malformed v2 (`checkpoint_chunked=false`, `checkpoint_generation=0`, missing/empty
//!   `checkpoint_file`, mismatched index name, missing index file on disk) manifests.
//! - Wrong-key, unencrypted-mode, bit-flip, truncation, and cross-generation splice rejection
//!   under default `max_frame_bytes = 16 MiB`.
//! - Monotonic generation fencing, `BeforeManifestReplace` failpoint safety, and
//!   `cleanup_orphan_live_checkpoints` pruning rules.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_catalog::CollectionDef;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{
    encode_frame, encode_frame_with_version, FORMAT_VERSION, FORMAT_VERSION_V2, MAGIC_MANIFEST,
};
use varta_storage::{
    cleanup_orphan_live_checkpoints, live_ckpt_index_name, peek_live_manifest_version,
    read_live_checkpoint_index, write_checkpoint_artifact, write_chunked_live_checkpoint,
    CheckpointCollection, CheckpointState, DiskConfig, DiskJournal, Failpoint, Manifest, StorageOp,
    WalEntry,
};
use varta_types::ErrorCode;

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w65_mono_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&p).unwrap();
    p
}

fn clone_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap().flatten() {
        let path = entry.path();
        if path.is_file() {
            fs::copy(&path, dst.join(entry.file_name())).unwrap();
        }
    }
}

fn sample_state(seq: u64, docs_count: usize, body_bytes: usize) -> CheckpointState {
    let mut collections = BTreeMap::new();
    let blob = "M".repeat(body_bytes);
    let mut docs = Vec::with_capacity(docs_count);
    for i in 0..docs_count {
        docs.push(format!(r#"{{"_id":"doc_{i:03}","body":"{blob}"}}"#));
    }
    collections.insert(
        "accounts".to_string(),
        CheckpointCollection {
            def: CollectionDef {
                name: "accounts".to_string(),
                schema: None,
                indexes: BTreeMap::new(),
            },
            docs_canonical_json: docs,
            version_history: Vec::new(),
        },
    );
    CheckpointState {
        seq,
        collections,
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: vec![(format!("req-{seq}"), seq)],
        idempotency_fingerprints: vec![(format!("req-{seq}"), "abcd1234".to_string())],
    }
}

fn wal_marker(seq: u64, req_id: &str) -> WalEntry {
    WalEntry {
        seq,
        txn_id: [seq as u8; 16],
        commit_seq: None,
        ops: vec![StorageOp::IdempotencyMarker {
            request_id: req_id.to_string(),
            commit_seq: seq,
            payload_sha256: Some(format!("fp-{seq}")),
        }],
    }
}

fn write_manifest_raw(
    dir: &Path,
    frame_version: u16,
    manifest: &Manifest,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) {
    let payload = serde_json::to_vec(manifest).unwrap();
    let frame = encode_frame_with_version(
        MAGIC_MANIFEST,
        frame_version,
        manifest.checkpoint_seq,
        &payload,
        max_frame_bytes,
        cipher,
    )
    .unwrap();
    fs::write(dir.join("manifest.vdb"), frame).unwrap();
}

#[test]
fn w65_low_level_checkpoint_apis_refuse_v2_to_v1_downgrade() {
    let root = temp_dir("downgrade_guard");
    let dir = root.join("db");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let cfg = DiskConfig {
        encryption_key: Some(key),
        ..DiskConfig::default()
    };
    assert_eq!(cfg.max_frame_bytes, 16 * 1024 * 1024);

    // Pre-promotion v1 operations continue to work cleanly.
    let s1 = sample_state(1, 2, 128);
    let s2 = sample_state(2, 2, 128);
    {
        let (mut j, _) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION);
        j.append_commit(&wal_marker(1, "v1-1")).unwrap();
        j.checkpoint(&s1).unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION);
        assert!(!j.manifest().checkpoint_chunked);
        assert_eq!(j.manifest().checkpoint_generation, 0);

        j.append_commit(&wal_marker(2, "v1-2")).unwrap();
        let ckpt2 =
            write_checkpoint_artifact(&dir, cfg.max_frame_bytes, Some(&cipher), &s2).unwrap();
        j.publish_checkpoint_and_reclaim_wal(2, ckpt2).unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION);
        assert_eq!(j.manifest().checkpoint_seq, 2);

        // Promote directory to v2 chunked live checkpoint (gen=1).
        j.append_commit(&wal_marker(3, "pre-upgrade-3")).unwrap();
        let s3 = sample_state(3, 4, 2048);
        j.checkpoint_chunked(&s3, 4096).unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION_V2);
        assert!(j.manifest().checkpoint_chunked);
        assert_eq!(j.manifest().checkpoint_generation, 1);

        // Append tail WAL entry that must survive rejected downgrade attempts.
        j.append_commit(&wal_marker(4, "post-upgrade-tail-4"))
            .unwrap();

        let manifest_before = fs::read(dir.join("manifest.vdb")).unwrap();

        // Attempt 1: DiskJournal::checkpoint() must fail closed without creating ckpt_4.vdb.
        let s4 = sample_state(4, 2, 128);
        let err1 = j.checkpoint(&s4).unwrap_err();
        assert_eq!(err1.code, ErrorCode::UnsupportedVersion);
        assert!(!dir.join("ckpt_4.vdb").exists());
        assert!(!dir.join("ckpt_4.tmp").exists());
        assert_eq!(j.manifest().format_version, FORMAT_VERSION_V2);
        assert_eq!(j.manifest().checkpoint_generation, 1);
        assert!(j.manifest().checkpoint_chunked);

        // Attempt 2: publish_checkpoint_and_reclaim_wal() must fail closed even with a pre-written artifact.
        let forged_v1_name =
            write_checkpoint_artifact(&dir, cfg.max_frame_bytes, Some(&cipher), &s4).unwrap();
        let err2 = j
            .publish_checkpoint_and_reclaim_wal(4, forged_v1_name)
            .unwrap_err();
        assert_eq!(err2.code, ErrorCode::UnsupportedVersion);
        assert_eq!(j.manifest().format_version, FORMAT_VERSION_V2);
        assert_eq!(j.manifest().checkpoint_generation, 1);
        assert!(j.manifest().checkpoint_chunked);
        assert_eq!(j.manifest().checkpoint_seq, 3);
        assert_eq!(fs::read(dir.join("manifest.vdb")).unwrap(), manifest_before);

        // Failpoint does not mask downgrade refusal.
        j.set_failpoint(Failpoint::BeforeManifestReplace);
        let err3 = j
            .publish_checkpoint_and_reclaim_wal(4, "ckpt_4.vdb".to_string())
            .unwrap_err();
        assert_eq!(err3.code, ErrorCode::UnsupportedVersion);
        j.set_failpoint(Failpoint::None);
    }

    // Reopen must recover authoritative v2 gen=1 (seq=3) + tail WAL seq=4.
    {
        let (j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(
            peek_live_manifest_version(&dir.join("manifest.vdb")).unwrap(),
            2
        );
        assert_eq!(j.manifest().format_version, FORMAT_VERSION_V2);
        assert_eq!(j.manifest().checkpoint_generation, 1);
        assert!(j.manifest().checkpoint_chunked);
        assert_eq!(rec.checkpoint_seq, 3);
        assert_eq!(rec.latest_seq, 4);
        assert_eq!(
            rec.replayed_wal_entries
                .iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            vec![4]
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn w65_disk_journal_open_rejects_malformed_v1_and_v2_manifests() {
    let root = temp_dir("malformed_manifests");
    let base_dir = root.join("base_v2");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let cfg = DiskConfig {
        encryption_key: Some(key),
        ..DiskConfig::default()
    };

    let s10 = sample_state(10, 4, 2048);
    {
        let (mut j, _) = DiskJournal::open(&base_dir, &cfg).unwrap();
        j.checkpoint_chunked(&s10, 4096).unwrap();
    }
    let valid_idx = live_ckpt_index_name(10, 1);

    // Defense in depth: read_live_checkpoint_index rejects generation == 0 directly.
    let err_idx_gen0 = read_live_checkpoint_index(
        &base_dir,
        &valid_idx,
        10,
        0,
        cfg.max_frame_bytes,
        Some(&cipher),
    )
    .unwrap_err();
    assert_eq!(err_idx_gen0.code, ErrorCode::Corruption);

    let cases: Vec<(&str, u16, Manifest)> = vec![
        (
            "v1_chunked_true_gen0",
            FORMAT_VERSION,
            Manifest {
                format_version: FORMAT_VERSION,
                encrypted: true,
                checkpoint_seq: 10,
                checkpoint_file: Some(valid_idx.clone()),
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 0,
                checkpoint_chunked: true,
                security_catalog_version: None,
                security_catalog_generation: None,
            },
        ),
        (
            "v1_chunked_true_gen1",
            FORMAT_VERSION,
            Manifest {
                format_version: FORMAT_VERSION,
                encrypted: true,
                checkpoint_seq: 10,
                checkpoint_file: Some(valid_idx.clone()),
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 1,
                checkpoint_chunked: true,
                security_catalog_version: None,
                security_catalog_generation: None,
            },
        ),
        (
            "v1_chunked_true_no_file",
            FORMAT_VERSION,
            Manifest {
                format_version: FORMAT_VERSION,
                encrypted: true,
                checkpoint_seq: 0,
                checkpoint_file: None,
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 0,
                checkpoint_chunked: true,
                security_catalog_version: None,
                security_catalog_generation: None,
            },
        ),
        (
            "v1_nonzero_generation",
            FORMAT_VERSION,
            Manifest {
                format_version: FORMAT_VERSION,
                encrypted: true,
                checkpoint_seq: 10,
                checkpoint_file: Some("ckpt_10.vdb".to_string()),
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 1,
                checkpoint_chunked: false,
                security_catalog_version: None,
                security_catalog_generation: None,
            },
        ),
        (
            "v2_chunked_false",
            FORMAT_VERSION_V2,
            Manifest {
                format_version: FORMAT_VERSION_V2,
                encrypted: true,
                checkpoint_seq: 10,
                checkpoint_file: Some(valid_idx.clone()),
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 1,
                checkpoint_chunked: false,
                security_catalog_version: None,
                security_catalog_generation: None,
            },
        ),
        (
            "v2_generation_zero",
            FORMAT_VERSION_V2,
            Manifest {
                format_version: FORMAT_VERSION_V2,
                encrypted: true,
                checkpoint_seq: 10,
                checkpoint_file: Some(valid_idx.clone()),
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 0,
                checkpoint_chunked: true,
                security_catalog_version: None,
                security_catalog_generation: None,
            },
        ),
        (
            "v2_missing_checkpoint_file",
            FORMAT_VERSION_V2,
            Manifest {
                format_version: FORMAT_VERSION_V2,
                encrypted: true,
                checkpoint_seq: 10,
                checkpoint_file: None,
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 1,
                checkpoint_chunked: true,
                security_catalog_version: None,
                security_catalog_generation: None,
            },
        ),
        (
            "v2_empty_checkpoint_file",
            FORMAT_VERSION_V2,
            Manifest {
                format_version: FORMAT_VERSION_V2,
                encrypted: true,
                checkpoint_seq: 10,
                checkpoint_file: Some(String::new()),
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 1,
                checkpoint_chunked: true,
                security_catalog_version: None,
                security_catalog_generation: None,
            },
        ),
        (
            "v2_mismatched_checkpoint_file",
            FORMAT_VERSION_V2,
            Manifest {
                format_version: FORMAT_VERSION_V2,
                encrypted: true,
                checkpoint_seq: 10,
                checkpoint_file: Some(live_ckpt_index_name(99, 1)),
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 1,
                checkpoint_chunked: true,
                security_catalog_version: None,
                security_catalog_generation: None,
            },
        ),
        (
            "v2_inner_v1_header_mismatch",
            FORMAT_VERSION_V2,
            Manifest {
                format_version: FORMAT_VERSION,
                encrypted: true,
                checkpoint_seq: 10,
                checkpoint_file: Some(valid_idx.clone()),
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 1,
                checkpoint_chunked: true,
                security_catalog_version: None,
                security_catalog_generation: None,
            },
        ),
    ];

    for (label, frame_ver, manifest) in cases {
        let d = root.join(label);
        clone_dir(&base_dir, &d);
        write_manifest_raw(&d, frame_ver, &manifest, cfg.max_frame_bytes, Some(&cipher));
        let err = DiskJournal::open(&d, &cfg).expect_err(label);
        assert_eq!(err.code, ErrorCode::Corruption, "case {label}: {err}");
    }

    // v2 manifest referencing an index file missing from disk fails closed.
    let d_missing_idx = root.join("v2_index_missing_on_disk");
    clone_dir(&base_dir, &d_missing_idx);
    fs::remove_file(d_missing_idx.join(&valid_idx)).unwrap();
    let err = DiskJournal::open(&d_missing_idx, &cfg).unwrap_err();
    assert_eq!(err.code, ErrorCode::Corruption);

    // Exact legacy RC4 v1 manifest JSON (omitting new serde(default) fields) still opens & upgrades.
    let d_rc4 = root.join("exact_rc4_v1");
    fs::create_dir_all(&d_rc4).unwrap();
    let rc4_s = sample_state(5, 2, 256);
    let _ = write_checkpoint_artifact(&d_rc4, cfg.max_frame_bytes, Some(&cipher), &rc4_s).unwrap();
    let rc4_manifest_json = br#"{"format_version":1,"encrypted":true,"checkpoint_seq":5,"checkpoint_file":"ckpt_5.vdb","wal_file":"wal.log"}"#;
    let rc4_frame = encode_frame(
        MAGIC_MANIFEST,
        5,
        rc4_manifest_json,
        cfg.max_frame_bytes,
        Some(&cipher),
    )
    .unwrap();
    fs::write(d_rc4.join("manifest.vdb"), rc4_frame).unwrap();
    {
        let (mut j, rec) = DiskJournal::open(&d_rc4, &cfg).unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION);
        assert_eq!(j.manifest().checkpoint_generation, 0);
        assert!(!j.manifest().checkpoint_chunked);
        assert_eq!(rec.checkpoint_seq, 5);

        j.checkpoint_chunked(&sample_state(6, 3, 2048), 4096)
            .unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION_V2);
        assert_eq!(j.manifest().checkpoint_generation, 1);
        assert!(j.manifest().checkpoint_chunked);
        // Legacy v1 checkpoint file is intentionally preserved unreferenced.
        assert!(d_rc4.join("ckpt_5.vdb").exists());
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn w65_wrong_key_corruption_generation_fencing_and_orphan_cleanup() {
    let root = temp_dir("integrity_and_fencing");
    let dir = root.join("db");
    let key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let cfg = DiskConfig {
        encryption_key: Some(key),
        ..DiskConfig::default()
    };

    let s1 = sample_state(10, 6, 2048);
    let s2 = sample_state(12, 6, 2048);
    {
        let (mut j, _) = DiskJournal::open(&dir, &cfg).unwrap();
        j.checkpoint_chunked(&s1, 4096).unwrap();
        assert_eq!(j.manifest().checkpoint_generation, 1);

        // Leave stale files representing: legacy v1, .tmp, same-gen wrong-seq, and future gen=3.
        fs::write(dir.join("ckpt_5.vdb"), b"LEGACY_V1").unwrap();
        fs::write(dir.join("ckpt_99_g2_c000000.vdb.tmp"), b"TEMP_ORPHAN").unwrap();
        fs::write(dir.join("ckpt_11_g2.idx.vdb"), b"ABORTED_SAME_GEN_DIFF_SEQ").unwrap();
        fs::write(
            dir.join("ckpt_11_g2_c000000.vdb"),
            b"ABORTED_SAME_GEN_CHUNK",
        )
        .unwrap();
        fs::write(dir.join("ckpt_99_g3_c000000.vdb"), b"FUTURE_GEN_3").unwrap();

        // Fail BeforeManifestReplace for gen=2 -> gen=1 remains authoritative.
        let (idx2, _) =
            write_chunked_live_checkpoint(&dir, cfg.max_frame_bytes, Some(&cipher), &s2, 2, 4096)
                .unwrap();
        j.set_failpoint(Failpoint::BeforeManifestReplace);
        assert!(j
            .publish_chunked_checkpoint_and_reclaim_wal(12, 2, idx2.clone())
            .is_err());
        j.set_failpoint(Failpoint::None);
        assert_eq!(j.manifest().checkpoint_generation, 1);

        // Reject generation 0 and generation <= active (1).
        assert_eq!(
            j.publish_chunked_checkpoint_and_reclaim_wal(12, 0, idx2.clone())
                .unwrap_err()
                .code,
            ErrorCode::Corruption
        );
        assert_eq!(
            j.publish_chunked_checkpoint_and_reclaim_wal(12, 1, idx2.clone())
                .unwrap_err()
                .code,
            ErrorCode::Corruption
        );

        // Clean publish of gen=2 prunes .tmp, gen=1, and stale ckpt_11_g2*, preserving legacy v1 and gen=3.
        j.publish_chunked_checkpoint_and_reclaim_wal(12, 2, idx2)
            .unwrap();
        assert_eq!(j.manifest().checkpoint_generation, 2);
        assert!(!dir.join("ckpt_99_g2_c000000.vdb.tmp").exists());
        assert!(!dir.join("ckpt_10_g1.idx.vdb").exists());
        assert!(!dir.join("ckpt_11_g2.idx.vdb").exists());
        assert!(!dir.join("ckpt_11_g2_c000000.vdb").exists());
        assert!(dir.join("ckpt_12_g2.idx.vdb").exists());
        assert!(dir.join("ckpt_12_g2_c000000.vdb").exists());
        assert!(dir.join("ckpt_5.vdb").exists());
        assert!(dir.join("ckpt_99_g3_c000000.vdb").exists());
    }

    // Wrong-key and unencrypted downgrade-mode reopen fail closed.
    let wrong_cfg = DiskConfig {
        encryption_key: Some(wrong_key),
        ..DiskConfig::default()
    };
    assert!(DiskJournal::open(&dir, &wrong_cfg).is_err());

    let plain_cfg = DiskConfig {
        encryption_key: None,
        allow_unencrypted: true,
        ..DiskConfig::default()
    };
    assert_eq!(
        DiskJournal::open(&dir, &plain_cfg).unwrap_err().code,
        ErrorCode::Corruption
    );

    // Bit-flips in manifest, VDLI index, chunk 0, and chunk 1 all fail closed.
    for rel in [
        "manifest.vdb",
        "ckpt_12_g2.idx.vdb",
        "ckpt_12_g2_c000000.vdb",
        "ckpt_12_g2_c000001.vdb",
    ] {
        let d = root.join(format!("flip_{rel}"));
        clone_dir(&dir, &d);
        let target = d.join(rel);
        let mut bytes = fs::read(&target).unwrap();
        let pos = bytes.len() / 2;
        bytes[pos] ^= 0x5A;
        fs::write(&target, bytes).unwrap();
        assert!(
            DiskJournal::open(&d, &cfg).is_err(),
            "expected bit-flip rejection on {rel}"
        );
    }

    // Truncated chunk fails closed.
    let d_trunc = root.join("trunc_c0");
    clone_dir(&dir, &d_trunc);
    let c0 = d_trunc.join("ckpt_12_g2_c000000.vdb");
    let len0 = fs::metadata(&c0).unwrap().len();
    OpenOptions::new()
        .write(true)
        .open(&c0)
        .unwrap()
        .set_len(len0 / 2)
        .unwrap();
    assert!(DiskJournal::open(&d_trunc, &cfg).is_err());

    // Cross-generation chunk splice fails closed.
    let d_splice = root.join("splice");
    clone_dir(&dir, &d_splice);
    let g1_fixture = root.join("g1_fixture");
    fs::create_dir_all(&g1_fixture).unwrap();
    let _ = write_chunked_live_checkpoint(
        &g1_fixture,
        cfg.max_frame_bytes,
        Some(&cipher),
        &s1,
        1,
        4096,
    )
    .unwrap();
    fs::copy(
        g1_fixture.join("ckpt_10_g1_c000000.vdb"),
        d_splice.join("ckpt_12_g2_c000000.vdb"),
    )
    .unwrap();
    assert!(DiskJournal::open(&d_splice, &cfg).is_err());

    // Explicit cleanup check with mismatched active_checkpoint_file generation never deletes active gen.
    let d_clean = root.join("clean_mismatch");
    fs::create_dir_all(&d_clean).unwrap();
    fs::write(d_clean.join("ckpt_12_g2_c000000.vdb"), b"KEEP").unwrap();
    fs::write(
        d_clean.join("ckpt_10_g2_c000000.vdb"),
        b"KEEP_WHEN_MISMATCH",
    )
    .unwrap();
    let removed = cleanup_orphan_live_checkpoints(&d_clean, 2, Some("ckpt_12_g9.idx.vdb"));
    assert_eq!(removed, 0);
    assert!(d_clean.join("ckpt_12_g2_c000000.vdb").exists());
    assert!(d_clean.join("ckpt_10_g2_c000000.vdb").exists());

    let _ = fs::remove_dir_all(&root);
}
