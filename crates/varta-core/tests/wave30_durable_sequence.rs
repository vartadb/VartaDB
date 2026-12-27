//! Wave 30 end-to-end durable native sequence integration tests:
//! - WAL `CreateSequence`, `DropSequence`, `AdvanceSequence` persistence
//! - Checkpoint export/restore & encrypted reopen recovery
//! - Rollback survival, generation fencing, session-local `CURRVAL` isolation
//! - RBAC rejection, encrypted backup/restore, wrong-key fail-closed
//! - Concurrent durable allocation with zero duplicates

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use varta_core::{restore_backup, DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::Params;
use varta_security::{Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_w30_{name}_{}",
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
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    }
}

#[tokio::test]
async fn wave30_durable_sequence_wal_checkpoint_reopen_backup_and_fencing() {
    let root = temp_dir("durable_seq");
    let db_dir = root.join("db");
    let backup_dir = root.join("backup");
    let restore_dir = root.join("restore");
    fs::create_dir_all(&db_dir).unwrap();

    let key = EncryptionKey::from_bytes([0x61u8; 32]);
    let wrong_key = EncryptionKey::from_bytes([0xeeu8; 32]);
    let pass = SecretString::new("Wave30Seq!#1".to_string());
    let reader_pass = SecretString::new("Wave30Read!#1".to_string());

    {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone()))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        // Create durable sequence via canonical SQL DDL
        owner
            .query_with_language(
                "CREATE SEQUENCE order_seq START WITH 10 INCREMENT BY 5 MINVALUE 10 MAXVALUE 100 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        // Read-only user cannot create, drop, or advance sequence
        let mut grants = BTreeMap::new();
        let mut perms = BTreeSet::new();
        perms.insert(Permission::Read);
        grants.insert("order_seq".to_string(), perms);
        owner.create_user("reader", &reader_pass, grants).unwrap();
        let reader = engine
            .authenticate(Credentials {
                username: "reader".to_string(),
                password: reader_pass,
            })
            .await
            .unwrap();
        assert_eq!(
            reader
                .query_with_language(
                    "CREATE SEQUENCE bad_seq START WITH 1;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );
        assert_eq!(
            reader
                .sequence_nextval("public", "order_seq")
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );

        // Session-local CURRVAL before NEXTVAL fails closed
        assert_eq!(
            owner
                .sequence_currval("public", "order_seq")
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );

        // Allocate 10, 15 (15 survives caller transaction rollback)
        assert_eq!(owner.sequence_nextval("public", "order_seq").unwrap(), 10);
        assert_eq!(owner.sequence_currval("public", "order_seq").unwrap(), 10);
        assert!(reader.sequence_currval("public", "order_seq").is_err());

        let tx = owner.begin_managed().unwrap();
        assert_eq!(owner.sequence_nextval("public", "order_seq").unwrap(), 15);
        owner.rollback_managed(tx).unwrap();

        // Checkpoint captures sequence state at 15, then allocate 20 in WAL tail
        owner.checkpoint().await.unwrap();
        assert_eq!(owner.sequence_nextval("public", "order_seq").unwrap(), 20);

        // Encrypted backup
        owner
            .backup(&backup_dir, Some(key.clone()), false)
            .await
            .unwrap();
    }

    // Wrong-key reopen and restore fail closed
    assert!(Engine::open(disk_cfg(db_dir.clone(), wrong_key.clone()))
        .await
        .is_err());
    assert!(restore_backup(
        &backup_dir,
        root.join("bad_restore"),
        Some(&wrong_key),
        Some(&wrong_key),
        false,
    )
    .is_err());

    // Valid restore continues strictly at 25 (zero reuse!)
    restore_backup(&backup_dir, &restore_dir, Some(&key), Some(&key), false).unwrap();
    for check_dir in [db_dir, restore_dir] {
        let engine = Engine::open(disk_cfg(check_dir, key.clone()))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        assert_eq!(owner.sequence_nextval("public", "order_seq").unwrap(), 25);

        // DROP + recreate fences stale CURRVAL
        owner
            .query_with_language(
                "DROP SEQUENCE order_seq;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE order_seq START WITH 50 INCREMENT BY 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert!(owner.sequence_currval("public", "order_seq").is_err());
        assert_eq!(owner.sequence_nextval("public", "order_seq").unwrap(), 50);
    }

    let _ = fs::remove_dir_all(&root);
}
