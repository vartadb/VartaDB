//! Wave 60 Track D (`ADR-0027`, `OD-P3-W60-001`): Durable encrypted SecurityCatalog integration.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use uuid::Uuid;
use varta_core::{restore_backup, DurabilityMode, Engine, EngineConfig};
use varta_security::{Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::DiskConfig;
use varta_types::ErrorCode;

fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w60_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("mkdir temp");
    dir
}

fn disk_cfg(dir: &std::path::Path, key: EncryptionKey, durable_sec: bool) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.to_path_buf(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: durable_sec,
        ..EngineConfig::default()
    }
}

#[tokio::test]
async fn wave60_durable_security_catalog_lifecycle_tamper_and_backup() {
    let root = make_temp_dir("sec_cat");
    let db_dir = root.join("db");
    let backup_dir = root.join("backup");
    let restored_dir = root.join("restored");

    let key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let backup_key = EncryptionKey::generate();
    let restored_key = EncryptionKey::generate();

    let owner_pw = SecretString::new("OwnerPass#2026");
    let owner_pw_v2 = SecretString::new("OwnerPassV2#26");
    let alice_pw = SecretString::new("AlicePass#2026");

    let alice_tok_before_restart;
    {
        let engine = Engine::open(disk_cfg(&db_dir, key.clone(), true))
            .await
            .expect("open 1");
        engine
            .bootstrap_owner("owner", &owner_pw)
            .expect("bootstrap");
        assert_eq!(
            engine.bootstrap_owner("rogue", &owner_pw).unwrap_err().code,
            ErrorCode::AlreadyExists
        );

        let owner_sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .expect("owner auth");

        let mut grants = BTreeMap::new();
        let mut perms = BTreeSet::new();
        perms.insert(Permission::Read);
        grants.insert("docs".to_string(), perms);
        owner_sess
            .create_user("alice", &alice_pw, grants)
            .expect("create alice");

        let alice_sess = engine
            .authenticate(Credentials {
                username: "alice".to_string(),
                password: alice_pw.clone(),
            })
            .await
            .expect("alice auth");
        alice_tok_before_restart = alice_sess.token_clone();

        owner_sess.disable_user("alice").expect("disable alice");
        owner_sess
            .rotate_password("owner", &owner_pw_v2)
            .expect("rotate owner");

        let cat_path = db_dir.join("security_catalog.vdb");
        let marker_path = db_dir.join("security_catalog.initialized");
        assert!(cat_path.exists());
        assert!(marker_path.exists());
        let raw = fs::read(&cat_path).expect("read cat");
        let text = String::from_utf8_lossy(&raw);
        assert!(!text.contains("OwnerPass"));
        assert!(!text.contains("AlicePass"));
        assert!(!text.contains("argon2"));

        let owner_sess2 = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw_v2.clone(),
            })
            .await
            .expect("owner auth v2");
        owner_sess2
            .backup(&backup_dir, Some(backup_key.clone()), false)
            .await
            .expect("backup");
        engine.shutdown_and_wait().await;
    }

    assert_eq!(
        Engine::open(disk_cfg(&db_dir, wrong_key, false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );

    {
        let reopened = Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .expect("reopen");
        assert_eq!(
            reopened
                .bootstrap_owner("owner", &owner_pw)
                .unwrap_err()
                .code,
            ErrorCode::AlreadyExists
        );
        assert!(reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .is_err());
        assert!(reopened
            .authenticate_token(alice_tok_before_restart)
            .is_err());
        assert!(reopened
            .authenticate(Credentials {
                username: "alice".to_string(),
                password: alice_pw.clone(),
            })
            .await
            .is_err());
        let owner_sess = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw_v2.clone(),
            })
            .await
            .expect("reopened owner v2");
        assert_eq!(owner_sess.list_users().expect("list").len(), 2);
        reopened.shutdown_and_wait().await;
    }

    let backup_cat = root.join("saved_cat.vdb");
    fs::rename(db_dir.join("security_catalog.vdb"), &backup_cat).expect("move cat");
    assert_eq!(
        Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );
    let mut tampered = fs::read(&backup_cat).expect("read saved cat");
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    fs::write(db_dir.join("security_catalog.vdb"), &tampered).expect("write tampered");
    assert_eq!(
        Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );

    restore_backup(
        &backup_dir,
        &restored_dir,
        Some(&backup_key),
        Some(&restored_key),
        false,
    )
    .expect("restore backup");
    let restored = Engine::open(disk_cfg(&restored_dir, restored_key, false))
        .await
        .expect("open restored");
    assert_eq!(
        restored
            .bootstrap_owner("rogue", &owner_pw_v2)
            .unwrap_err()
            .code,
        ErrorCode::AlreadyExists
    );
    assert!(restored
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw_v2,
        })
        .await
        .is_ok());
    assert!(restored
        .authenticate(Credentials {
            username: "alice".to_string(),
            password: alice_pw,
        })
        .await
        .is_err());
    restored.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
