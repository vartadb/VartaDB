//! Wave 64 Track A (`ADR-0031`): Chunked, generation-fenced, AEAD-authenticated live checkpoint
//! positive, negative, crash-failpoint, orphan-cleanup, and legacy v1 recovery tests.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::PathBuf;

use uuid::Uuid;
use varta_catalog::CollectionDef;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{encode_frame_with_version, FORMAT_VERSION_V2, MAGIC_MANIFEST};
use varta_storage::{
    write_checkpoint_artifact, write_chunked_live_checkpoint, CheckpointCollection,
    CheckpointState, DiskConfig, DiskJournal, Failpoint, Manifest, StorageOp,
    MIN_LIVE_CKPT_CHUNK_BYTES,
};
use varta_types::ErrorCode;

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w64_lckpt_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&p).unwrap();
    p
}

fn sample_state(seq: u64, payload_kb: usize) -> CheckpointState {
    let mut collections = BTreeMap::new();
    let mut docs = Vec::new();
    let blob = "K".repeat(payload_kb * 1024);
    for i in 0..8 {
        docs.push(format!(r#"{{"_id":"r_{i:02}","body":"{blob}"}}"#));
    }
    collections.insert(
        "items".to_string(),
        CheckpointCollection {
            def: CollectionDef {
                name: "items".to_string(),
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
        idempotency_markers: vec![("req-w64-1".to_string(), seq)],
        idempotency_fingerprints: vec![("req-w64-1".to_string(), "deadbeef".to_string())],
    }
}

fn clone_dir(src: &PathBuf, dst: &PathBuf) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap().flatten() {
        fs::copy(e.path(), dst.join(e.file_name())).unwrap();
    }
}

#[test]
fn wave64_chunked_live_checkpoint_matrix_ordering_generation_and_failpoints() {
    let root = temp_dir("matrix");
    let dir = root.join("db");
    let key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let cfg = DiskConfig {
        encryption_key: Some(key.clone()),
        ..DiskConfig::default()
    };

    // Invalid chunk size fails closed.
    let s1 = sample_state(10, 4);
    let cipher = AeadCipher::new(&key);
    assert_eq!(
        write_chunked_live_checkpoint(
            &dir,
            cfg.max_frame_bytes,
            Some(&cipher),
            &s1,
            1,
            MIN_LIVE_CKPT_CHUNK_BYTES - 1
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );

    // Generation 0 rejected.
    fs::create_dir_all(&dir).unwrap();
    assert!(
        write_chunked_live_checkpoint(&dir, cfg.max_frame_bytes, Some(&cipher), &s1, 0, 4096)
            .is_err()
    );

    // Write gen=1 (seq=10), then append tail WAL seq=11, and publish cleanly with forced 4 KiB chunks.
    {
        let (mut j, _) = DiskJournal::open(&dir, &cfg).unwrap();
        j.checkpoint_chunked(&s1, 4096).unwrap();
        let entry = varta_storage::WalEntry {
            seq: 11,
            txn_id: [1u8; 16],
            commit_seq: None,
            ops: vec![StorageOp::IdempotencyMarker {
                request_id: "tail-11".to_string(),
                commit_seq: 11,
                payload_sha256: Some("abc123".to_string()),
            }],
        };
        j.append_commit(&entry).unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION_V2);
        assert_eq!(j.manifest().checkpoint_generation, 1);
        assert!(j.manifest().checkpoint_chunked);

        // Leave an orphan .tmp from a crashed future write.
        fs::write(dir.join("ckpt_99_g2_c000000.vdb.tmp"), b"PARTIAL_ORPHAN").unwrap();

        // Failpoint BeforeManifestReplace leaves gen=1 authoritative.
        let s2 = sample_state(12, 4);
        let gen2 = j.next_checkpoint_generation();
        assert_eq!(gen2, 2);
        let (idx2, _) = write_chunked_live_checkpoint(
            &dir,
            cfg.max_frame_bytes,
            Some(&cipher),
            &s2,
            gen2,
            4096,
        )
        .unwrap();
        j.set_failpoint(Failpoint::BeforeManifestReplace);
        assert!(j
            .publish_chunked_checkpoint_and_reclaim_wal(12, gen2, idx2.clone())
            .is_err());
        j.set_failpoint(Failpoint::None);
        assert_eq!(j.manifest().checkpoint_generation, 1);

        // Non-monotonic generation rejected.
        assert!(j
            .publish_chunked_checkpoint_and_reclaim_wal(12, 1, idx2)
            .is_err());
    }

    // Reopen MUST ignore aborted gen=2/tmp files and recover gen=1 (seq=10) + tail WAL seq=11!
    {
        let (mut j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 10);
        assert_eq!(rec.replayed_wal_entries.len(), 1);
        assert_eq!(rec.replayed_wal_entries[0].seq, 11);
        let ckpt = rec.checkpoint.unwrap();
        assert_eq!(ckpt.idempotency_markers, s1.idempotency_markers);
        assert_eq!(ckpt.idempotency_fingerprints, s1.idempotency_fingerprints);

        // Now publish gen=2 cleanly and confirm gen=1 + .tmp orphans are pruned!
        let s2 = sample_state(12, 4);
        j.checkpoint_chunked(&s2, 4096).unwrap();
        assert_eq!(j.manifest().checkpoint_generation, 2);
        assert!(!dir.join("ckpt_99_g2_c000000.vdb.tmp").exists());
        assert!(!dir.join("ckpt_10_g1.idx.vdb").exists());
    }

    // Negative test 1: wrong key fails closed.
    let wrong_cfg = DiskConfig {
        encryption_key: Some(wrong_key),
        ..DiskConfig::default()
    };
    assert!(DiskJournal::open(&dir, &wrong_cfg).is_err());

    // Negative test 2: tampered byte in chunk 1 fails closed.
    let d_tamper = root.join("neg_tamper");
    clone_dir(&dir, &d_tamper);
    let c1 = d_tamper.join("ckpt_12_g2_c000001.vdb");
    let mut b = fs::read(&c1).unwrap();
    let mid = b.len() / 2;
    b[mid] ^= 0x33;
    fs::write(&c1, b).unwrap();
    assert!(DiskJournal::open(&d_tamper, &cfg).is_err());

    // Negative test 3: missing chunk 1 fails closed.
    let d_miss = root.join("neg_miss");
    clone_dir(&dir, &d_miss);
    fs::remove_file(d_miss.join("ckpt_12_g2_c000001.vdb")).unwrap();
    assert!(DiskJournal::open(&d_miss, &cfg).is_err());

    // Negative test 4: truncated chunk 0 fails closed.
    let d_trunc = root.join("neg_trunc");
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

    // Negative test 5: reordered/swapped chunks 0 <-> 1 fail closed.
    let d_swap = root.join("neg_swap");
    clone_dir(&dir, &d_swap);
    fs::copy(
        dir.join("ckpt_12_g2_c000001.vdb"),
        d_swap.join("ckpt_12_g2_c000000.vdb"),
    )
    .unwrap();
    fs::copy(
        dir.join("ckpt_12_g2_c000000.vdb"),
        d_swap.join("ckpt_12_g2_c000001.vdb"),
    )
    .unwrap();
    assert!(DiskJournal::open(&d_swap, &cfg).is_err());

    // Negative test 6: duplicated chunk (chunk 0 over chunk 1) fails closed.
    let d_dup = root.join("neg_dup");
    clone_dir(&dir, &d_dup);
    fs::copy(
        dir.join("ckpt_12_g2_c000000.vdb"),
        d_dup.join("ckpt_12_g2_c000001.vdb"),
    )
    .unwrap();
    assert!(DiskJournal::open(&d_dup, &cfg).is_err());

    // Negative test 7: cross-generation splice (gen=1 chunk 0 copied over gen=2 chunk 0) fails closed.
    let d_splice = root.join("neg_splice");
    clone_dir(&dir, &d_splice);
    let tmp_old = root.join("old_gen");
    fs::create_dir_all(&tmp_old).unwrap();
    let _ =
        write_chunked_live_checkpoint(&tmp_old, cfg.max_frame_bytes, Some(&cipher), &s1, 1, 4096)
            .unwrap();
    fs::copy(
        tmp_old.join("ckpt_10_g1_c000000.vdb"),
        d_splice.join("ckpt_12_g2_c000000.vdb"),
    )
    .unwrap();
    assert!(DiskJournal::open(&d_splice, &cfg).is_err());

    // Negative test 8: v2 manifest with generation=0 fails closed.
    let d_badgen = root.join("neg_badgen");
    clone_dir(&dir, &d_badgen);
    let bad_m = Manifest {
        format_version: FORMAT_VERSION_V2,
        encrypted: true,
        checkpoint_seq: 12,
        checkpoint_file: Some("ckpt_12_g2.idx.vdb".to_string()),
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 0,
        checkpoint_chunked: true,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    let bad_frame = encode_frame_with_version(
        MAGIC_MANIFEST,
        FORMAT_VERSION_V2,
        12,
        &serde_json::to_vec(&bad_m).unwrap(),
        cfg.max_frame_bytes,
        Some(&cipher),
    )
    .unwrap();
    fs::write(d_badgen.join("manifest.vdb"), bad_frame).unwrap();
    assert!(DiskJournal::open(&d_badgen, &cfg).is_err());

    // Legacy v1 single-frame checkpoint still recovers cleanly and upgrades to v2.
    let d_legacy = root.join("legacy_v1");
    fs::create_dir_all(&d_legacy).unwrap();
    {
        let (mut j, _) = DiskJournal::open(&d_legacy, &cfg).unwrap();
        let legacy_s = sample_state(5, 1);
        let ckpt_name =
            write_checkpoint_artifact(&d_legacy, cfg.max_frame_bytes, Some(&cipher), &legacy_s)
                .unwrap();
        j.publish_checkpoint_and_reclaim_wal(5, ckpt_name).unwrap();
        assert_eq!(j.manifest().format_version, 1);
    }
    {
        let (mut j, rec) = DiskJournal::open(&d_legacy, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 5);
        assert_eq!(j.manifest().format_version, 1);
        let upgraded_s = sample_state(6, 2);
        j.checkpoint_chunked(&upgraded_s, 4096).unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION_V2);
        assert_eq!(j.manifest().checkpoint_generation, 1);
    }

    let _ = fs::remove_dir_all(&root);
}
