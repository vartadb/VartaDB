//! M11 integration tests: durable `request_id` idempotency, Point-in-Time Recovery (PITR),
//! and RBAC-filtered Change Data Capture (CDC) stream.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use varta_core::{restore_pitr, CdcOp, DurabilityMode, Engine, EngineConfig};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_m11_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    }
}

#[tokio::test]
async fn durable_request_id_idempotency_survives_retry_and_engine_reopen() {
    let dir = temp_dir("idempotency");
    let key = EncryptionKey::generate();

    let seq1 = {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone()))
            .await
            .unwrap();
        let pw = SecretString::new("owner-pass-123");
        engine.bootstrap_owner("admin", &pw).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "admin".to_string(),
                password: pw,
            })
            .await
            .unwrap();

        session
            .query("create collection ledger", Params::new())
            .await
            .unwrap();

        let tx1 = session.begin_managed().unwrap();
        session
            .query_managed(
                tx1,
                r#"ledger.insert({"_id": "e1", "amount": 100})"#,
                Params::new(),
            )
            .await
            .unwrap();
        let seq = session
            .commit_managed_idempotent(tx1, "client-req-001")
            .await
            .unwrap();

        // Wave 24 atomic idempotency contract:
        // 1. Equivalent payload replay with same request_id returns prior seq.
        let tx_retry_equiv = session.begin_managed().unwrap();
        session
            .query_managed(
                tx_retry_equiv,
                r#"ledger.insert({"_id": "e1", "amount": 100})"#,
                Params::new(),
            )
            .await
            .unwrap();
        let retry_seq = session
            .commit_managed_idempotent(tx_retry_equiv, "client-req-001")
            .await
            .unwrap();
        assert_eq!(retry_seq, seq);

        // 2. Conflicting payload replay with same request_id fails closed with Conflict without inserting e2.
        let tx_retry_conflict = session.begin_managed().unwrap();
        session
            .query_managed(
                tx_retry_conflict,
                r#"ledger.insert({"_id": "e2", "amount": 999})"#,
                Params::new(),
            )
            .await
            .unwrap();
        let err = session
            .commit_managed_idempotent(tx_retry_conflict, "client-req-001")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);

        let rows = session
            .query("ledger.select(_id)", Params::new())
            .await
            .unwrap();
        let QueryOutput::Rows { total_rows, .. } = rows else {
            panic!("expected rows");
        };
        assert_eq!(total_rows, 1);

        engine.shutdown();
        seq
    };

    // Reopen from disk and confirm request_id is durably recovered.
    let reopened = Engine::open(disk_cfg(dir.clone(), key)).await.unwrap();
    assert_eq!(
        reopened.lookup_request_id("client-req-001").unwrap(),
        Some(seq1)
    );
    assert_eq!(reopened.lookup_request_id("unknown-req").unwrap(), None);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn online_backup_and_pitr_restore_to_earlier_seq() {
    let data_dir = temp_dir("pitr_src");
    let backup_dir = temp_dir("pitr_bak");
    let restore_dir = temp_dir("pitr_dst");
    let data_key = EncryptionKey::generate();
    let backup_key = EncryptionKey::generate();
    let target_key = EncryptionKey::generate();

    {
        let engine = Engine::open(disk_cfg(data_dir.clone(), data_key.clone()))
            .await
            .unwrap();
        let pw = SecretString::new("owner-pass-123");
        engine.bootstrap_owner("admin", &pw).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "admin".to_string(),
                password: pw,
            })
            .await
            .unwrap();

        session
            .query("create collection users", Params::new())
            .await
            .unwrap();
        // seq 1
        session
            .query(
                r#"users.insert({"_id": "u1", "name": "Alice"})"#,
                Params::new(),
            )
            .await
            .unwrap();
        // seq 2
        session
            .query(
                r#"users.insert({"_id": "u2", "name": "Bob"})"#,
                Params::new(),
            )
            .await
            .unwrap();
        // seq 3: accidental delete of u1
        session
            .query(r#"users.where(_id == "u1").delete()"#, Params::new())
            .await
            .unwrap();

        let bak_seq = session
            .backup(&backup_dir, Some(backup_key.clone()), false)
            .await
            .unwrap();
        assert_eq!(bak_seq, 3);
        engine.shutdown();
    }

    // Restore PITR to seq=3 (seq 1=create collection, seq 2=insert u1, seq 3=insert u2;
    // excludes accidental delete at seq=4).
    let restored_seq = restore_pitr(
        &backup_dir,
        &restore_dir,
        Some(&backup_key),
        Some(&target_key),
        Some(3),
        false,
    )
    .unwrap();
    assert_eq!(restored_seq, 3);

    let restored_engine = Engine::open(disk_cfg(restore_dir.clone(), target_key))
        .await
        .unwrap();
    let pw = SecretString::new("owner-pass-123");
    restored_engine.bootstrap_owner("admin", &pw).unwrap();
    let session = restored_engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: pw,
        })
        .await
        .unwrap();
    let QueryOutput::Rows { total_rows, .. } = session
        .query("users.select(_id)", Params::new())
        .await
        .unwrap()
    else {
        panic!("expected rows");
    };
    assert_eq!(total_rows, 2);

    let _ = fs::remove_dir_all(&data_dir);
    let _ = fs::remove_dir_all(&backup_dir);
    let _ = fs::remove_dir_all(&restore_dir);
}

#[tokio::test]
async fn cdc_stream_emits_ordered_events_and_enforces_rbac() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let admin_pw = SecretString::new("owner-pass-123");
    engine.bootstrap_owner("admin", &admin_pw).unwrap();
    let admin = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: admin_pw,
        })
        .await
        .unwrap();

    let mut reader_grants = BTreeMap::new();
    let mut pub_perms = BTreeSet::new();
    pub_perms.insert(Permission::Read);
    reader_grants.insert("public_items".to_string(), pub_perms);
    let reader_pw = SecretString::new("reader-pass-123");
    admin
        .create_user("reader", &reader_pw, reader_grants)
        .unwrap();

    admin
        .query("create collection public_items", Params::new())
        .await
        .unwrap();
    admin
        .query("create collection secret_items", Params::new())
        .await
        .unwrap();

    admin
        .query(
            r#"public_items.insert({"_id": "p1", "v": 1})"#,
            Params::new(),
        )
        .await
        .unwrap();
    admin
        .query(
            r#"secret_items.insert({"_id": "s1", "v": 99})"#,
            Params::new(),
        )
        .await
        .unwrap();
    admin
        .query(r#"public_items.where(_id == "p1").delete()"#, Params::new())
        .await
        .unwrap();

    let admin_cdc = admin.cdc_since(0, 100).unwrap();
    assert_eq!(admin_cdc.len(), 3);
    assert_eq!(admin_cdc[0].op, CdcOp::Put);
    assert_eq!(admin_cdc[1].collection, "secret_items");
    assert_eq!(admin_cdc[2].op, CdcOp::Delete);

    let reader = engine
        .authenticate(Credentials {
            username: "reader".to_string(),
            password: reader_pw,
        })
        .await
        .unwrap();
    let reader_cdc = reader.cdc_since(0, 100).unwrap();
    assert_eq!(reader_cdc.len(), 2);
    assert!(reader_cdc.iter().all(|e| e.collection == "public_items"));
}
