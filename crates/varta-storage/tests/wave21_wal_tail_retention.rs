//! Wave 21 Program A3: Non-empty retained WAL tail verification across sequence-bounded reclamation.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use varta_security::EncryptionKey;
use varta_storage::{
    write_checkpoint_artifact, CheckpointState, DiskConfig, DiskJournal, StorageOp, WalEntry,
};
use varta_types::{Document, Limits, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave21_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_entry(seq: u64) -> WalEntry {
    let mut fields = BTreeMap::new();
    fields.insert("_id".to_string(), Value::String(format!("rec_{seq:03}")));
    fields.insert("seq".to_string(), Value::Int(seq as i64));
    let doc = Document::from_object(fields, &Limits::default()).unwrap();
    WalEntry {
        seq,
        txn_id: [seq as u8; 16],
        commit_seq: None,
        ops: vec![StorageOp::put_document("tail_tbl", &doc).unwrap()],
    }
}

#[test]
fn a3_non_empty_retained_wal_tail_survives_reclamation_and_reopen() {
    let dir = temp_dir("wal_tail");
    let key = EncryptionKey::generate();
    let cfg = DiskConfig {
        encryption_key: Some(key.clone()),
        group_commit: None,
        ..DiskConfig::default()
    };

    let (mut journal, _rec) = DiskJournal::open(&dir, &cfg).unwrap();
    // Write sequences 1..=10 before checkpointing at watermark S = 5.
    for seq in 1..=10u64 {
        journal.append_commit(&make_entry(seq)).unwrap();
    }
    let wal_before = fs::metadata(dir.join("wal.log")).unwrap().len();
    assert!(wal_before > 0);

    // Pre-write checkpoint artifact at watermark S = 5 (simulating concurrent snapshot export).
    let cipher = varta_security::AeadCipher::new(&key);
    let ckpt_state = CheckpointState {
        seq: 5,
        collections: BTreeMap::new(),
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: Vec::new(),
        idempotency_fingerprints: Vec::new(),
    };
    let ckpt_name = write_checkpoint_artifact(
        journal.dir(),
        journal.max_frame_bytes(),
        Some(&cipher),
        &ckpt_state,
    )
    .unwrap();

    // Publish checkpoint S = 5 and reclaim WAL: sequences 6..=10 MUST be retained!
    journal
        .publish_checkpoint_and_reclaim_wal(5, ckpt_name)
        .unwrap();
    let wal_after = fs::metadata(dir.join("wal.log")).unwrap().len();
    assert!(
        wal_after > 0,
        "retained WAL tail (seq 6..=10) must be non-empty"
    );
    assert!(
        wal_after < wal_before,
        "reclaimed WAL ({wal_after}) must be smaller than pre-reclamation WAL ({wal_before})"
    );

    // Append seq 11 after reclamation to verify reopened FD/position stays contiguous.
    journal.append_commit(&make_entry(11)).unwrap();
    drop(journal);

    // Negative check: wrong key must fail closed on reopen.
    let wrong_cfg = DiskConfig {
        encryption_key: Some(EncryptionKey::generate()),
        group_commit: None,
        ..DiskConfig::default()
    };
    assert!(DiskJournal::open(&dir, &wrong_cfg).is_err());

    // Positive check: reopen recovers checkpoint S = 5 and replays exact tail 6..=11.
    let (journal2, recovered) = DiskJournal::open(&dir, &cfg).unwrap();
    assert_eq!(journal2.manifest().checkpoint_seq, 5);
    assert_eq!(journal2.last_seq(), 11);
    let replayed_seqs: Vec<u64> = recovered
        .replayed_wal_entries
        .iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(
        replayed_seqs,
        vec![6, 7, 8, 9, 10, 11],
        "expected exact contiguous retained tail [6..=11]"
    );

    drop(journal2);
    let _ = fs::remove_dir_all(&dir);
}
