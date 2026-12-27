//! Wave 22 Track A3 (Storage Layer): Remaining WAL Crash Consistency Matrix.
//!
//! Covers storage-level (`DiskJournal`) invariants against frozen production source:
//! - WAL file descriptor and inode/generation transition across `publish_checkpoint_and_reclaim_wal`
//! - Crash before manifest replacement (`Failpoint::BeforeManifestReplace` + orphan `.tmp` artifacts)
//! - Crash after manifest replacement (`manifest.vdb -> ckpt_S.vdb`) before WAL replacement
//!   (old `wal.log` retains `1..=N` where `S < N`, plus orphan `wal.log.reclaim.tmp`)
//! - Crash after WAL replacement with a torn trailing WAL frame on the newly replaced `wal.log`
//! - Disk-full (`Failpoint::DiskFullOnWal`) and pre-fsync (`Failpoint::AfterWalWriteBeforeSync`)
//!   fault injection preserving prior durable state across reopen
//! - Multiple repeated checkpoint + retained-tail + crash recovery cycles

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use varta_catalog::CollectionDef;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::{
    write_checkpoint_artifact, CheckpointCollection, CheckpointState, CheckpointVersionEntry,
    DiskConfig, DiskJournal, Failpoint, StorageOp, WalEntry,
};
use varta_types::{to_canonical_json_string, Document, ErrorCode, Limits, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave22_storage_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_doc(seq: u64, note: &str) -> Document {
    let mut fields = BTreeMap::new();
    fields.insert("_id".to_string(), Value::String(format!("rec_{seq:04}")));
    fields.insert("seq".to_string(), Value::Int(seq as i64));
    fields.insert("note".to_string(), Value::String(note.to_string()));
    Document::from_object(fields, &Limits::default()).unwrap()
}

fn make_entry(seq: u64, note: &str) -> WalEntry {
    let doc = make_doc(seq, note);
    let mut txn_id = [0u8; 16];
    txn_id[..8].copy_from_slice(&seq.to_le_bytes());
    WalEntry {
        seq,
        txn_id,
        commit_seq: None,
        ops: vec![StorageOp::put_document("wal_matrix", &doc).unwrap()],
    }
}

fn build_checkpoint_state(upto_seq: u64, note: &str) -> CheckpointState {
    let mut version_history = Vec::with_capacity(upto_seq as usize);
    for s in 1..=upto_seq {
        let doc = make_doc(s, note);
        let json = to_canonical_json_string(&Value::Object(doc.to_object())).unwrap();
        version_history.push(CheckpointVersionEntry {
            id: format!("rec_{s:04}"),
            seq: s,
            doc_canonical_json: Some(json),
        });
    }
    let mut collections = BTreeMap::new();
    collections.insert(
        "wal_matrix".to_string(),
        CheckpointCollection {
            def: CollectionDef {
                name: "wal_matrix".to_string(),
                schema: None,
                indexes: BTreeMap::new(),
            },
            docs_canonical_json: Vec::new(),
            version_history,
        },
    );
    CheckpointState {
        seq: upto_seq,
        collections,
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: Vec::new(),
        idempotency_fingerprints: Vec::new(),
    }
}

#[test]
fn a3_4_wal_fd_and_inode_generation_transition_preserves_sequence_continuity() {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    let dir = temp_dir("inode_transition");
    let key = EncryptionKey::generate();
    let cfg = DiskConfig {
        encryption_key: Some(key.clone()),
        group_commit: None,
        ..DiskConfig::default()
    };
    let wal_path = dir.join("wal.log");

    let (mut journal, _rec) = DiskJournal::open(&dir, &cfg).unwrap();
    for seq in 1..=12u64 {
        journal.append_commit(&make_entry(seq, "pre_swap")).unwrap();
    }

    #[cfg(unix)]
    let old_ino = fs::metadata(&wal_path).unwrap().ino();
    let old_len = fs::metadata(&wal_path).unwrap().len();
    assert!(old_len > 0);

    // Pre-write checkpoint at S = 7 while WAL already holds 1..=12.
    let cipher = AeadCipher::new(&key);
    let ckpt_state = build_checkpoint_state(7, "pre_swap");
    let ckpt_name = write_checkpoint_artifact(
        journal.dir(),
        journal.max_frame_bytes(),
        Some(&cipher),
        &ckpt_state,
    )
    .unwrap();

    // Atomic WAL replacement must switch wal.log to a new inode and reopen journal.wal_file at EOF.
    journal
        .publish_checkpoint_and_reclaim_wal(7, ckpt_name)
        .unwrap();

    #[cfg(unix)]
    {
        let new_ino = fs::metadata(&wal_path).unwrap().ino();
        assert_ne!(
            new_ino, old_ino,
            "atomic WAL replacement via wal.log.reclaim.tmp must transition wal.log to a new inode"
        );
    }
    assert!(
        !dir.join("wal.log.reclaim.tmp").exists(),
        "temporary reclaim artifact must be renamed away cleanly"
    );
    let reclaimed_len = fs::metadata(&wal_path).unwrap().len();
    assert!(
        reclaimed_len > 0 && reclaimed_len < old_len,
        "retained WAL (8..=12) must be non-empty and smaller than 1..=12 ({reclaimed_len} vs {old_len})"
    );

    // Append N+1..=N+5 (13..=17) through the transitioned DiskJournal::wal_file handle.
    for seq in 13..=17u64 {
        journal
            .append_commit(&make_entry(seq, "post_swap_fd"))
            .unwrap();
    }
    // Negative sequence monotonicity check on transitioned FD.
    let dup_err = journal
        .append_commit(&make_entry(17, "dup_seq"))
        .unwrap_err();
    assert_eq!(dup_err.code, ErrorCode::Internal);
    drop(journal);

    // Wrong key fails closed.
    let wrong_cfg = DiskConfig {
        encryption_key: Some(EncryptionKey::generate()),
        group_commit: None,
        ..DiskConfig::default()
    };
    assert_eq!(
        DiskJournal::open(&dir, &wrong_cfg).unwrap_err().code,
        ErrorCode::Corruption
    );

    // Reopen and verify checkpoint S = 7 plus exact contiguous WAL tail 8..=17.
    let (journal2, rec2) = DiskJournal::open(&dir, &cfg).unwrap();
    assert_eq!(rec2.checkpoint_seq, 7);
    assert_eq!(rec2.latest_seq, 17);
    assert_eq!(journal2.last_seq(), 17);
    assert_eq!(
        rec2.checkpoint
            .as_ref()
            .unwrap()
            .collections
            .get("wal_matrix")
            .unwrap()
            .version_history
            .len(),
        7
    );
    let replayed: Vec<u64> = rec2.replayed_wal_entries.iter().map(|e| e.seq).collect();
    assert_eq!(replayed, (8..=17).collect::<Vec<u64>>());

    drop(journal2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a3_3_crash_before_and_after_manifest_and_wal_replacement_matrix() {
    let dir = temp_dir("crash_replace_matrix");
    let key = EncryptionKey::generate();
    let cfg = DiskConfig {
        encryption_key: Some(key.clone()),
        group_commit: None,
        ..DiskConfig::default()
    };
    let cipher = AeadCipher::new(&key);
    let wal_path = dir.join("wal.log");

    // --- Phase A: Crash BEFORE manifest replacement (Failpoint::BeforeManifestReplace) ---
    let full_wal_1_to_10 = {
        let (mut journal, _) = DiskJournal::open(&dir, &cfg).unwrap();
        for seq in 1..=10u64 {
            journal.append_commit(&make_entry(seq, "phase_a")).unwrap();
        }
        let pre_bytes = fs::read(&wal_path).unwrap();

        let ckpt_6 = build_checkpoint_state(6, "phase_a");
        let ckpt_6_name = write_checkpoint_artifact(
            journal.dir(),
            journal.max_frame_bytes(),
            Some(&cipher),
            &ckpt_6,
        )
        .unwrap();

        journal.set_failpoint(Failpoint::BeforeManifestReplace);
        let err = journal
            .publish_checkpoint_and_reclaim_wal(6, ckpt_6_name)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::StorageError);
        assert_eq!(journal.manifest().checkpoint_seq, 0);
        pre_bytes
    };

    // Leave orphan manifest.tmp and ckpt_6.tmp as if killed mid-write before manifest rename.
    fs::write(dir.join("manifest.tmp"), b"ORPHAN_PARTIAL_MANIFEST").unwrap();
    fs::write(dir.join("ckpt_6.tmp"), b"ORPHAN_PARTIAL_CKPT").unwrap();

    {
        let (mut journal, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 0);
        assert_eq!(rec.latest_seq, 10);
        let seqs: Vec<u64> = rec.replayed_wal_entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, (1..=10).collect::<Vec<u64>>());

        // Now complete the manifest + WAL replacement for S = 6 so manifest.vdb points to ckpt_6.vdb.
        journal
            .publish_checkpoint_and_reclaim_wal(6, "ckpt_6.vdb".to_string())
            .unwrap();
    }

    // --- Phase B: Crash AFTER manifest replacement (S = 6) BEFORE WAL replacement completes ---
    // Restore old wal.log containing 1..=10 (where S = 6 < N = 10) and leave an orphan wal.log.reclaim.tmp.
    fs::write(&wal_path, &full_wal_1_to_10).unwrap();
    fs::write(
        dir.join("wal.log.reclaim.tmp"),
        b"PARTIAL_UNRENAMED_RECLAIM_TMP",
    )
    .unwrap();

    {
        let (mut journal, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 6);
        assert_eq!(rec.latest_seq, 10);
        let replayed: Vec<u64> = rec.replayed_wal_entries.iter().map(|e| e.seq).collect();
        assert_eq!(
            replayed,
            vec![7, 8, 9, 10],
            "DiskJournal::open must skip seq <= 6 and replay exact uncheckpointed tail 7..=10"
        );

        // New post-recovery commit N+1 (seq = 11) must append cleanly at valid EOF.
        journal
            .append_commit(&make_entry(11, "post_phase_b"))
            .unwrap();

        // Publish checkpoint S = 8, retaining 9..=11 in newly replaced wal.log.
        let ckpt_8 = build_checkpoint_state(8, "phase_c");
        let ckpt_8_name = write_checkpoint_artifact(
            journal.dir(),
            journal.max_frame_bytes(),
            Some(&cipher),
            &ckpt_8,
        )
        .unwrap();
        journal
            .publish_checkpoint_and_reclaim_wal(8, ckpt_8_name)
            .unwrap();
    }

    // --- Phase C: Crash AFTER WAL replacement with a torn trailing frame on newly replaced wal.log ---
    let clean_replaced_len = fs::metadata(&wal_path).unwrap().len();
    assert!(clean_replaced_len > 0);
    {
        let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
        // Partial VDBW header + truncated payload for hypothetical seq 12.
        f.write_all(&[
            0x56, 0x44, 0x42, 0x57, 1, 0, 1, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0xaa, 0xbb, 0xcc,
        ])
        .unwrap();
        f.sync_all().unwrap();
    }
    assert!(fs::metadata(&wal_path).unwrap().len() > clean_replaced_len);

    {
        let (mut journal, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(
            fs::metadata(&wal_path).unwrap().len(),
            clean_replaced_len,
            "torn trailing frame on replaced wal.log must be truncated back to clean_replaced_len"
        );
        assert_eq!(rec.checkpoint_seq, 8);
        assert_eq!(rec.latest_seq, 11);
        let replayed: Vec<u64> = rec.replayed_wal_entries.iter().map(|e| e.seq).collect();
        assert_eq!(replayed, vec![9, 10, 11]);

        // Subsequent commit seq = 12 succeeds cleanly after torn-frame truncation.
        journal
            .append_commit(&make_entry(12, "after_torn_trunc"))
            .unwrap();
    }

    let (_journal_final, rec_final) = DiskJournal::open(&dir, &cfg).unwrap();
    assert_eq!(rec_final.checkpoint_seq, 8);
    assert_eq!(rec_final.latest_seq, 12);
    let final_seqs: Vec<u64> = rec_final
        .replayed_wal_entries
        .iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(final_seqs, vec![9, 10, 11, 12]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a3_5_disk_full_and_fsync_failure_preserve_prior_durable_state() {
    let dir = temp_dir("disk_full_and_fsync");
    let key = EncryptionKey::generate();
    let cfg = DiskConfig {
        encryption_key: Some(key),
        group_commit: None,
        ..DiskConfig::default()
    };
    let wal_path = dir.join("wal.log");

    // 1. Commit baseline 1..=4, then inject DiskFullOnWal on seq 5.
    {
        let (mut journal, _) = DiskJournal::open(&dir, &cfg).unwrap();
        for seq in 1..=4u64 {
            journal.append_commit(&make_entry(seq, "baseline")).unwrap();
        }
        let len_after_4 = fs::metadata(&wal_path).unwrap().len();

        journal.set_failpoint(Failpoint::DiskFullOnWal);
        let err = journal
            .append_commit(&make_entry(5, "disk_full"))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::StorageError);
        assert_eq!(journal.last_seq(), 4);
        assert_eq!(
            fs::metadata(&wal_path).unwrap().len(),
            len_after_4,
            "DiskFullOnWal must not append partial garbage or advance last_seq"
        );

        // Clear failpoint -> seq 5 succeeds cleanly.
        journal.set_failpoint(Failpoint::None);
        journal
            .append_commit(&make_entry(5, "recovered_from_enospc"))
            .unwrap();
        assert_eq!(journal.last_seq(), 5);

        // 2. Inject AfterWalWriteBeforeSync on seq 6 (frame written to OS buffer, fsync failed -> UnknownCommit).
        journal.set_failpoint(Failpoint::AfterWalWriteBeforeSync);
        let sync_err = journal
            .append_commit(&make_entry(6, "unsynced_complete_frame"))
            .unwrap_err();
        assert_eq!(sync_err.code, ErrorCode::UnknownCommit);
        // journal.last_seq remains 5 in memory because fsync did not complete.
        assert_eq!(journal.last_seq(), 5);
    }

    // Case 2a: Unsynced frame 6 flushed intact before power loss -> reopen replays 1..=6 cleanly.
    let len_after_6 = {
        let (mut journal, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.latest_seq, 6);
        assert_eq!(rec.replayed_wal_entries.len(), 6);

        journal
            .append_commit(&make_entry(7, "post_unknown_intact"))
            .unwrap();
        let len_after_7 = fs::metadata(&wal_path).unwrap().len();

        // Case 2b: Inject AfterWalWriteBeforeSync on seq 8, then simulate partial page loss on crash.
        journal.set_failpoint(Failpoint::AfterWalWriteBeforeSync);
        let sync_err = journal
            .append_commit(&make_entry(8, "unsynced_torn_on_power_loss"))
            .unwrap_err();
        assert_eq!(sync_err.code, ErrorCode::UnknownCommit);
        len_after_7
    };

    // Simulate power loss dropping the last 11 bytes of unsynced frame 8.
    {
        let full_len = fs::metadata(&wal_path).unwrap().len();
        assert!(full_len > len_after_6 + 11);
        let f = OpenOptions::new().write(true).open(&wal_path).unwrap();
        f.set_len(full_len - 11).unwrap();
        f.sync_all().unwrap();
    }

    // Reopen must truncate torn unsynced frame 8, preserve 1..=7 intact, and accept a fresh seq 8.
    {
        let (mut journal, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.latest_seq, 7);
        assert_eq!(
            fs::metadata(&wal_path).unwrap().len(),
            len_after_6,
            "torn unsynced frame 8 must be truncated back to frame 7 boundary"
        );
        journal
            .append_commit(&make_entry(8, "fresh_seq_8_after_recovery"))
            .unwrap();
        assert_eq!(journal.last_seq(), 8);
    }

    let (_j_final, rec_final) = DiskJournal::open(&dir, &cfg).unwrap();
    assert_eq!(rec_final.latest_seq, 8);
    let seqs: Vec<u64> = rec_final
        .replayed_wal_entries
        .iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(seqs, (1..=8).collect::<Vec<u64>>());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a3_7_storage_repeated_checkpoint_and_retained_tail_recovery_cycles() {
    let dir = temp_dir("repeated_cycles");
    let key = EncryptionKey::generate();
    let cfg = DiskConfig {
        encryption_key: Some(key.clone()),
        group_commit: None,
        ..DiskConfig::default()
    };
    let cipher = AeadCipher::new(&key);
    let wal_path = dir.join("wal.log");

    let mut next_seq = 1u64;
    for cycle in 1..=8u64 {
        let (mut journal, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.latest_seq, next_seq - 1);

        // Write 6 pre-checkpoint entries + 4 post-watermark entries, checkpointing at watermark S.
        for _ in 0..6 {
            journal
                .append_commit(&make_entry(next_seq, &format!("c{cycle}_pre")))
                .unwrap();
            next_seq += 1;
        }
        let ckpt_seq = next_seq - 1;
        for _ in 0..4 {
            journal
                .append_commit(&make_entry(next_seq, &format!("c{cycle}_tail")))
                .unwrap();
            next_seq += 1;
        }

        let ckpt_state = build_checkpoint_state(ckpt_seq, &format!("c{cycle}"));
        let ckpt_name = write_checkpoint_artifact(
            journal.dir(),
            journal.max_frame_bytes(),
            Some(&cipher),
            &ckpt_state,
        )
        .unwrap();
        journal
            .publish_checkpoint_and_reclaim_wal(ckpt_seq, ckpt_name)
            .unwrap();

        // Append 2 more commits after WAL inode transition.
        for _ in 0..2 {
            journal
                .append_commit(&make_entry(next_seq, &format!("c{cycle}_post_swap")))
                .unwrap();
            next_seq += 1;
        }
        drop(journal);

        // On even cycles, simulate a torn trailing crash byte sequence at EOF.
        if cycle % 2 == 0 {
            let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
            f.write_all(&[0x56, 0x44, 0x42, 0x57, 0x01, 0x00, 0x99])
                .unwrap();
            f.sync_all().unwrap();
        }

        let (_verify_j, verify_rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(verify_rec.checkpoint_seq, ckpt_seq);
        assert_eq!(verify_rec.latest_seq, next_seq - 1);
        let expected_tail: Vec<u64> = ((ckpt_seq + 1)..next_seq).collect();
        let actual_tail: Vec<u64> = verify_rec
            .replayed_wal_entries
            .iter()
            .map(|e| e.seq)
            .collect();
        assert_eq!(
            actual_tail, expected_tail,
            "cycle {cycle} retained WAL tail mismatch"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
