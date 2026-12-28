#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use uuid::Uuid;
use varta_catalog::CollectionDef;
use varta_security::EncryptionKey;
use varta_storage::{
    CheckpointCollection, CheckpointState, DiskConfig, DiskJournal, Failpoint, StorageOp, WalEntry,
};
use varta_types::{Document, ErrorCode, Limits, Value};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vartadb_m3_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn make_doc(id: &str, secret: &str) -> Document {
    let mut map = BTreeMap::new();
    map.insert("_id".to_string(), Value::String(id.to_string()));
    map.insert("secret".to_string(), Value::String(secret.to_string()));
    Document::from_object(map, &Limits::default()).expect("valid doc")
}

#[test]
fn encrypted_wal_and_checkpoint_hide_plaintext_sentinel() {
    let dir = temp_dir("sentinel");
    let key = EncryptionKey::generate();
    let cfg = DiskConfig {
        encryption_key: Some(key.clone()),
        allow_unencrypted: false,
        ..DiskConfig::default()
    };

    let sentinel = "SENTINEL_TOP_SECRET_STRING_999";
    let doc1 = make_doc("d1", sentinel);
    let doc2 = make_doc("d2", sentinel);

    {
        let (mut journal, rec) = DiskJournal::open(&dir, &cfg).expect("open");
        assert_eq!(rec.latest_seq, 0);

        let entry1 = WalEntry {
            seq: 1,
            txn_id: *Uuid::new_v4().as_bytes(),
            commit_seq: None,
            ops: vec![
                StorageOp::CreateCollection {
                    name: "vault".to_string(),
                    schema: None,
                },
                StorageOp::put_document("vault", &doc1).expect("op"),
            ],
        };
        journal.append_commit(&entry1).expect("append 1");

        // Checkpoint at seq 1
        let mut collections = BTreeMap::new();
        let op1_json = match &entry1.ops[1] {
            StorageOp::PutRecord {
                doc_canonical_json, ..
            } => doc_canonical_json.clone(),
            _ => unreachable!(),
        };
        collections.insert(
            "vault".to_string(),
            CheckpointCollection {
                def: CollectionDef {
                    name: "vault".to_string(),
                    schema: None,
                    indexes: BTreeMap::new(),
                },
                docs_canonical_json: vec![op1_json],
                version_history: Vec::new(),
            },
        );
        journal
            .checkpoint(&CheckpointState {
                seq: 1,
                collections,
                branches: Vec::new(),
                min_retained_seq: 0,
                rules: Vec::new(),
                sequences: Vec::new(),
                idempotency_markers: Vec::new(),
                idempotency_fingerprints: Vec::new(),
            })
            .expect("checkpoint");

        // Append post-checkpoint commit at seq 2
        let entry2 = WalEntry {
            seq: 2,
            txn_id: *Uuid::new_v4().as_bytes(),
            commit_seq: None,
            ops: vec![StorageOp::put_document("vault", &doc2).expect("op2")],
        };
        journal.append_commit(&entry2).expect("append 2");
    }

    // Verify no on-disk file contains the plaintext sentinel.
    for entry in fs::read_dir(&dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        if path.is_file() && path.file_name().and_then(|n| n.to_str()) != Some(".varta.lock") {
            let bytes = fs::read(&path).expect("read file");
            assert!(
                !bytes
                    .windows(sentinel.len())
                    .any(|w| w == sentinel.as_bytes()),
                "plaintext sentinel leaked in {}",
                path.display()
            );
        }
    }

    // Reopen and verify checkpoint + post-checkpoint WAL replay
    let (_journal, rec) = DiskJournal::open(&dir, &cfg).expect("reopen");
    assert_eq!(rec.checkpoint_seq, 1);
    assert_eq!(rec.latest_seq, 2);
    assert!(rec.checkpoint.is_some());
    assert_eq!(rec.replayed_wal_entries.len(), 1);
    assert_eq!(rec.replayed_wal_entries[0].seq, 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wrong_key_and_missing_key_fail_closed() {
    let dir = temp_dir("wrong_key");
    let key = EncryptionKey::generate();
    let cfg = DiskConfig {
        encryption_key: Some(key),
        allow_unencrypted: false,
        ..DiskConfig::default()
    };

    {
        let (_journal, _) = DiskJournal::open(&dir, &cfg).expect("init");
    }

    // Missing key without opt-out fails with Forbidden
    let no_key_cfg = DiskConfig::default();
    assert_eq!(
        DiskJournal::open(&dir, &no_key_cfg).unwrap_err().code,
        ErrorCode::Forbidden
    );

    // Plaintext opt-out on encrypted dir fails with Corruption
    let plain_cfg = DiskConfig {
        encryption_key: None,
        allow_unencrypted: true,
        ..DiskConfig::default()
    };
    assert_eq!(
        DiskJournal::open(&dir, &plain_cfg).unwrap_err().code,
        ErrorCode::Corruption
    );

    // Wrong key fails with Corruption
    let wrong_cfg = DiskConfig {
        encryption_key: Some(EncryptionKey::generate()),
        allow_unencrypted: false,
        ..DiskConfig::default()
    };
    assert_eq!(
        DiskJournal::open(&dir, &wrong_cfg).unwrap_err().code,
        ErrorCode::Corruption
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn exclusive_directory_lock_rejects_second_writer() {
    let dir = temp_dir("lock");
    let cfg = DiskConfig {
        encryption_key: Some(EncryptionKey::generate()),
        ..DiskConfig::default()
    };

    let (_j1, _) = DiskJournal::open(&dir, &cfg).expect("first open");
    let err = DiskJournal::open(&dir, &cfg).unwrap_err();
    assert_eq!(err.code, ErrorCode::StorageError);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn torn_trailing_wal_write_is_truncated_cleanly() {
    let dir = temp_dir("torn");
    let cfg = DiskConfig {
        encryption_key: Some(EncryptionKey::generate()),
        ..DiskConfig::default()
    };

    {
        let (mut journal, _) = DiskJournal::open(&dir, &cfg).expect("open");
        journal
            .append_commit(&WalEntry {
                seq: 1,
                txn_id: *Uuid::new_v4().as_bytes(),
                commit_seq: None,
                ops: vec![StorageOp::CreateCollection {
                    name: "c".to_string(),
                    schema: None,
                }],
            })
            .expect("seq 1");
    }

    // Simulate crash mid-write of frame 2 by appending 17 garbage bytes to wal.log
    let wal_path = dir.join("wal.log");
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(&wal_path)
            .expect("wal");
        f.write_all(&[
            0x56, 0x44, 0x42, 0x57, 1, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 99,
        ])
        .expect("write torn tail");
    }

    // Reopen must recover seq 1, truncate torn tail, and allow seq 2
    let (mut journal, rec) = DiskJournal::open(&dir, &cfg).expect("reopen");
    assert_eq!(rec.latest_seq, 1);
    assert_eq!(rec.replayed_wal_entries.len(), 1);

    journal
        .append_commit(&WalEntry {
            seq: 2,
            txn_id: *Uuid::new_v4().as_bytes(),
            commit_seq: None,
            ops: vec![StorageOp::put_document("c", &make_doc("k1", "ok")).expect("op")],
        })
        .expect("append seq 2 after torn truncation");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn interior_corruption_fails_closed() {
    let dir = temp_dir("corrupt");
    let cfg = DiskConfig {
        encryption_key: Some(EncryptionKey::generate()),
        ..DiskConfig::default()
    };

    {
        let (mut journal, _) = DiskJournal::open(&dir, &cfg).expect("open");
        journal
            .append_commit(&WalEntry {
                seq: 1,
                txn_id: *Uuid::new_v4().as_bytes(),
                commit_seq: None,
                ops: vec![StorageOp::CreateCollection {
                    name: "c".to_string(),
                    schema: None,
                }],
            })
            .expect("seq 1");
    }

    // Flip a byte inside the complete frame 1 payload
    let wal_path = dir.join("wal.log");
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&wal_path)
            .expect("wal");
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).expect("read");
        let last = buf.len() - 5;
        buf[last] ^= 0xaa;
        f.seek(SeekFrom::Start(0)).expect("seek");
        f.write_all(&buf).expect("rewrite");
    }

    assert_eq!(
        DiskJournal::open(&dir, &cfg).unwrap_err().code,
        ErrorCode::Corruption
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn failpoints_and_disk_full_preserve_committed_state() {
    let dir = temp_dir("failpoints");
    let cfg = DiskConfig {
        encryption_key: Some(EncryptionKey::generate()),
        ..DiskConfig::default()
    };

    {
        let (mut journal, _) = DiskJournal::open(&dir, &cfg).expect("open");
        journal
            .append_commit(&WalEntry {
                seq: 1,
                txn_id: *Uuid::new_v4().as_bytes(),
                commit_seq: None,
                ops: vec![StorageOp::CreateCollection {
                    name: "c".to_string(),
                    schema: None,
                }],
            })
            .expect("seq 1");

        journal.set_failpoint(Failpoint::DiskFullOnWal);
        assert_eq!(
            journal
                .append_commit(&WalEntry {
                    seq: 2,
                    txn_id: *Uuid::new_v4().as_bytes(),
                    commit_seq: None,
                    ops: vec![],
                })
                .unwrap_err()
                .code,
            ErrorCode::StorageError
        );

        journal.set_failpoint(Failpoint::BeforeManifestReplace);
        assert_eq!(
            journal
                .checkpoint(&CheckpointState {
                    seq: 1,
                    collections: BTreeMap::new(),
                    branches: Vec::new(),
                    min_retained_seq: 0,
                    rules: Vec::new(),
                    sequences: Vec::new(),
                    idempotency_markers: Vec::new(),
                    idempotency_fingerprints: Vec::new(),
                })
                .unwrap_err()
                .code,
            ErrorCode::StorageError
        );
    }

    // Reopen recovers seq 1 cleanly from WAL because manifest was not replaced!
    let (_journal, rec) = DiskJournal::open(&dir, &cfg).expect("reopen");
    assert_eq!(rec.checkpoint_seq, 0);
    assert_eq!(rec.latest_seq, 1);
    assert_eq!(rec.replayed_wal_entries.len(), 1);

    let _ = fs::remove_dir_all(&dir);
}
