#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use uuid::Uuid;
use varta_core::{restore_backup, DurabilityMode, Engine, EngineConfig};
use varta_query::QueryOutput;
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::ErrorCode;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vartadb_m6_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[tokio::test]
async fn encrypted_backup_restore_equivalence_and_safety() {
    let live_dir = temp_dir("live");
    let backup_dir = temp_dir("backup");
    let restored_dir = temp_dir("restored");

    let live_key = EncryptionKey::generate();
    let backup_key = EncryptionKey::generate();
    let restored_key = EncryptionKey::generate();

    let engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: live_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(live_key.clone()),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .expect("open live");

    let pw = SecretString::new("BackupOwner!123");
    engine.bootstrap_owner("admin", &pw).expect("bootstrap");
    let session = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: pw.clone(),
        })
        .await
        .expect("auth");

    session
        .query("create collection users", BTreeMap::new())
        .await
        .expect("create coll");
    session
        .query("create index users.age", BTreeMap::new())
        .await
        .expect("create index");
    session
        .query(
            r#"users.insert({ "_id": "u1", "name": "Ayu", "age": 28 })"#,
            BTreeMap::new(),
        )
        .await
        .expect("ins u1");
    session
        .query(
            r#"users.insert({ "_id": "u2", "name": "Budi", "age": 35 })"#,
            BTreeMap::new(),
        )
        .await
        .expect("ins u2");

    assert_eq!(engine.metrics().latest_commit_seq, 2);
    assert!(engine.is_ready());

    // Backup with separate backup_key
    let seq = session
        .backup(&backup_dir, Some(backup_key.clone()), false)
        .await
        .expect("backup");
    assert_eq!(seq, 2);

    // Wrong backup key fails closed on restore
    let wrong_key = EncryptionKey::generate();
    assert_eq!(
        restore_backup(
            &backup_dir,
            &restored_dir,
            Some(&wrong_key),
            Some(&restored_key),
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );

    // Restore refuses to overwrite existing live_dir
    assert_eq!(
        restore_backup(
            &backup_dir,
            &live_dir,
            Some(&backup_key),
            Some(&live_key),
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::AlreadyExists
    );

    // Restore into fresh restored_dir with restored_key
    let restored_seq = restore_backup(
        &backup_dir,
        &restored_dir,
        Some(&backup_key),
        Some(&restored_key),
        false,
    )
    .expect("restore");
    assert_eq!(restored_seq, 2);

    engine.shutdown();
    assert!(!engine.is_ready());
    assert!(engine.metrics().shutting_down);
    drop(session);
    drop(engine);

    // Open restored DB and verify exact logical equivalence (records + secondary index)
    let restored_engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: restored_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(restored_key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .expect("open restored");

    restored_engine
        .bootstrap_owner("admin", &pw)
        .expect("bootstrap restored");
    let r_sess = restored_engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: pw,
        })
        .await
        .expect("auth restored");

    let out = r_sess
        .query("users.where(age >= 30).select(_id, name)", BTreeMap::new())
        .await
        .expect("query restored");
    match out {
        QueryOutput::Rows { total_rows, chunks } => {
            assert_eq!(total_rows, 1);
            assert_eq!(
                chunks[0][0].get("_id").expect("_id"),
                &varta_types::Value::String("u2".to_string())
            );
        }
        _ => unreachable!(),
    }

    let _ = fs::remove_dir_all(&live_dir);
    let _ = fs::remove_dir_all(&backup_dir);
    let _ = fs::remove_dir_all(&restored_dir);
}
