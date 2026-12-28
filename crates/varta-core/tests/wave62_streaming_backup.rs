//! Wave 62 Workstream 5 (`ADR-0029`): Isolated chunked streaming backup & restore tests.
//! Covers >64 MiB backups, multi-chunk AEAD/SHA-256 chain integrity, wrong-key/tamper/missing/
//! truncated/reordered/extra-chunk fail-closed rejection, PITR WAL streaming, and legacy v1 restore.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use varta_core::{
    restore_backup, restore_pitr, DurabilityMode, Engine, EngineConfig, QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{AeadCipher, Credentials, EncryptionKey, SecretString};
use varta_storage::format::{encode_frame, FORMAT_VERSION, MAGIC_CHECKPOINT, MAGIC_MANIFEST};
use varta_storage::{
    read_backup_manifest_v2, CheckpointState, DiskConfig, DiskJournal, Manifest,
    BACKUP_FORMAT_CHUNKED_V2, MAX_BACKUP_CHUNK_BYTES, MIN_BACKUP_CHUNK_BYTES,
};
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_w62_bak_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, max_frame_bytes: usize) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                max_frame_bytes,
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    }
}

#[tokio::test]
async fn chunked_backup_positive_negative_tamper_and_legacy_v1_restore() {
    let root = temp_dir("matrix");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak_v2");
    let restore_ok = root.join("restored_ok");
    let key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let pass = SecretString::new("Wave62Backup#2026!".to_string());

    {
        let engine = Engine::open(disk_cfg(src_dir.clone(), key.clone(), 16 * 1024 * 1024))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        sess.query_with_language(
            "CREATE TABLE docs (_id TEXT PRIMARY KEY, body TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let payload = "x".repeat(512);
        for i in 0..40 {
            sess.query_with_language(
                &format!("INSERT INTO docs (_id, body) VALUES ('d_{i:03}', '{payload}');"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        // Invalid chunk sizes fail closed.
        assert_eq!(
            sess.backup_chunked(
                root.join("bad_small"),
                Some(bak_key.clone()),
                false,
                MIN_BACKUP_CHUNK_BYTES - 1
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            sess.backup_chunked(
                root.join("bad_big"),
                Some(bak_key.clone()),
                false,
                MAX_BACKUP_CHUNK_BYTES + 1
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );

        // Force many small encrypted chunks (4 KiB each).
        let seq = sess
            .backup_chunked(&bak_dir, Some(bak_key.clone()), false, 4096)
            .await
            .unwrap();
        assert_eq!(seq, 40, "expected exact commit seq for 40 inserts");
        drop(sess);
        engine.shutdown_and_wait().await;
    }

    let manifest = read_backup_manifest_v2(&bak_dir, Some(&AeadCipher::new(&bak_key))).unwrap();
    assert_eq!(manifest.format_version, BACKUP_FORMAT_CHUNKED_V2);
    assert!(
        manifest.chunks.len() >= 4,
        "expected multi-chunk backup, got {}",
        manifest.chunks.len()
    );

    // Live DiskJournal::open MUST refuse to open a backup directory (version 2 != 1).
    let open_err = DiskJournal::open(
        &bak_dir,
        &DiskConfig {
            encryption_key: Some(bak_key.clone()),
            ..DiskConfig::default()
        },
    )
    .unwrap_err();
    assert!(matches!(
        open_err.code,
        ErrorCode::UnsupportedVersion | ErrorCode::Corruption
    ));

    // Wrong key fails closed.
    assert!(restore_backup(
        &bak_dir,
        root.join("r_wrong"),
        Some(&wrong_key),
        Some(&key),
        false
    )
    .is_err());

    // Valid restore succeeds & preserves all 40 docs.
    let r_seq = restore_backup(&bak_dir, &restore_ok, Some(&bak_key), Some(&key), false).unwrap();
    assert_eq!(r_seq, manifest.checkpoint_seq);
    {
        let eng = Engine::open(disk_cfg(restore_ok.clone(), key.clone(), 16 * 1024 * 1024))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", &pass).unwrap();
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        let QueryOutput::Rows { chunks, .. } = sess
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM docs;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap()
        else {
            panic!("expected rows");
        };
        assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(40)));
        drop(sess);
        eng.shutdown_and_wait().await;
    }

    // Streaming PITR restore works against chunked backup manifest.
    let pitr_dir = root.join("restored_pitr");
    let pitr_seq = restore_pitr(
        &bak_dir,
        &pitr_dir,
        Some(&bak_key),
        Some(&key),
        Some(5),
        false,
    )
    .unwrap();
    assert_eq!(pitr_seq, 5);

    // Helper to copy bak_dir for destructive negative tests.
    let clone_bak = |name: &str| {
        let d = root.join(name);
        fs::create_dir_all(&d).unwrap();
        for e in fs::read_dir(&bak_dir).unwrap().flatten() {
            fs::copy(e.path(), d.join(e.file_name())).unwrap();
        }
        d
    };

    // 1. Tampered byte in chunk 1.
    let d_tamper = clone_bak("neg_tamper");
    let c1 = d_tamper.join("backup_chunk_000001.vdb");
    let mut b = fs::read(&c1).unwrap();
    let mid = b.len() / 2;
    b[mid] ^= 0x5a;
    fs::write(&c1, b).unwrap();
    assert!(restore_backup(
        &d_tamper,
        root.join("out_tamper"),
        Some(&bak_key),
        Some(&key),
        false
    )
    .is_err());

    // 2. Missing chunk 1.
    let d_miss = clone_bak("neg_miss");
    fs::remove_file(d_miss.join("backup_chunk_000001.vdb")).unwrap();
    assert!(restore_backup(
        &d_miss,
        root.join("out_miss"),
        Some(&bak_key),
        Some(&key),
        false
    )
    .is_err());

    // 3. Truncated chunk 0.
    let d_trunc = clone_bak("neg_trunc");
    let c0 = d_trunc.join("backup_chunk_000000.vdb");
    let len0 = fs::metadata(&c0).unwrap().len();
    let f = OpenOptions::new().write(true).open(&c0).unwrap();
    f.set_len(len0 / 2).unwrap();
    assert!(restore_backup(
        &d_trunc,
        root.join("out_trunc"),
        Some(&bak_key),
        Some(&key),
        false
    )
    .is_err());

    // 4. Reordered/swapped chunks 0 <-> 1.
    let d_swap = clone_bak("neg_swap");
    fs::copy(
        bak_dir.join("backup_chunk_000001.vdb"),
        d_swap.join("backup_chunk_000000.vdb"),
    )
    .unwrap();
    fs::copy(
        bak_dir.join("backup_chunk_000000.vdb"),
        d_swap.join("backup_chunk_000001.vdb"),
    )
    .unwrap();
    assert!(restore_backup(
        &d_swap,
        root.join("out_swap"),
        Some(&bak_key),
        Some(&key),
        false
    )
    .is_err());

    // 5. Unexpected extra chunk file.
    let d_extra = clone_bak("neg_extra");
    let mut ef = fs::File::create(d_extra.join("backup_chunk_999999.vdb")).unwrap();
    ef.write_all(b"evil").unwrap();
    assert!(restore_backup(
        &d_extra,
        root.join("out_extra"),
        Some(&bak_key),
        Some(&key),
        false
    )
    .is_err());

    // 6. Legacy v1 single-frame backup.vdb continues restoring cleanly.
    let v1_bak = root.join("bak_v1_legacy");
    fs::create_dir_all(&v1_bak).unwrap();
    let v1_cipher = AeadCipher::new(&bak_key);
    let legacy_state = CheckpointState {
        seq: 7,
        collections: BTreeMap::new(),
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: vec![("legacy-bak-req".to_string(), 7)],
        idempotency_fingerprints: Vec::new(),
    };
    let legacy_frame = encode_frame(
        MAGIC_CHECKPOINT,
        7,
        &serde_json::to_vec(&legacy_state).unwrap(),
        16 * 1024 * 1024,
        Some(&v1_cipher),
    )
    .unwrap();
    fs::write(v1_bak.join("backup.vdb"), legacy_frame).unwrap();
    let v1_manifest = Manifest {
        format_version: FORMAT_VERSION,
        encrypted: true,
        checkpoint_seq: 7,
        checkpoint_file: Some("backup.vdb".to_string()),
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 0,
        checkpoint_chunked: false,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    let m_frame = encode_frame(
        MAGIC_MANIFEST,
        7,
        &serde_json::to_vec(&v1_manifest).unwrap(),
        16 * 1024 * 1024,
        Some(&v1_cipher),
    )
    .unwrap();
    fs::write(v1_bak.join("manifest.vdb"), m_frame).unwrap();
    let v1_restored = root.join("restored_v1");
    assert_eq!(
        restore_backup(&v1_bak, &v1_restored, Some(&bak_key), Some(&key), false).unwrap(),
        7
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
#[ignore = "large >64 MiB backup/restore test; run explicitly on lab host"]
async fn chunked_backup_exceeds_64mib_single_frame_limit() {
    let root = temp_dir("gt64mib");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak_gt64");
    let restore_dir = root.join("restored_gt64");
    let key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let pass = SecretString::new("Wave62BigBak#2026!".to_string());

    // ~70.3 MiB payload (> legacy 64 MiB single-frame backup ceiling!) with each SQL query < 64 KiB default limit.
    let doc_count = 1200usize;
    let body = "A".repeat(60 * 1024);

    let seq = {
        let engine = Engine::open(disk_cfg(src_dir.clone(), key.clone(), 128 * 1024 * 1024))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        sess.query_with_language(
            "CREATE TABLE blobs (_id TEXT PRIMARY KEY, data TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for i in 0..doc_count {
            sess.query_with_language(
                &format!("INSERT INTO blobs (_id, data) VALUES ('b_{i:03}', '{body}');"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        let s = sess
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(sess);
        engine.shutdown_and_wait().await;
        s
    };

    let manifest = read_backup_manifest_v2(&bak_dir, Some(&AeadCipher::new(&bak_key))).unwrap();
    assert!(
        manifest.total_payload_bytes > 64 * 1024 * 1024,
        "expected >64 MiB payload, got {}",
        manifest.total_payload_bytes
    );
    assert!(manifest.chunks.len() >= 17);

    let r_seq = restore_backup(&bak_dir, &restore_dir, Some(&bak_key), Some(&key), false).unwrap();
    assert_eq!(r_seq, seq);
    let eng = Engine::open(disk_cfg(restore_dir, key, 128 * 1024 * 1024))
        .await
        .unwrap();
    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let QueryOutput::Rows { chunks, .. } = sess
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM blobs;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap()
    else {
        panic!("expected rows");
    };
    assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(doc_count as i64)));
    println!(
        "{{\"kind\":\"wave62_gt64mib_backup\",\"payload_bytes\":{},\"chunks\":{},\"docs\":{doc_count}}}",
        manifest.total_payload_bytes,
        manifest.chunks.len()
    );
    drop(sess);
    eng.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
