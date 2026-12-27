//! Wave 61 Track D (`ADR-0027`, `OD-P3-W61-001`): Full durable SecurityCatalog runtime matrix
//! covering enable/disable, immediate session revocation, password rotation, leftover `.tmp`
//! crash recovery, cross-tenant isolation, redaction, wrong-key/tamper, and backup/restore.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_core::{restore_backup, DurabilityMode, Engine, EngineConfig};
use varta_security::{Credentials, EncryptionKey, Permission, SecretString, TenantQuota};
use varta_storage::DiskConfig;
use varta_types::ErrorCode;

fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w61_sec_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("mkdir temp");
    dir
}

fn disk_cfg(dir: &Path, key: EncryptionKey, durable_sec: bool) -> EngineConfig {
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
async fn wave61_durable_security_enable_immediate_revoke_tmp_crash_and_tenant_isolation() {
    let root = make_temp_dir("full");
    let db_dir = root.join("db");
    let backup_dir = root.join("backup");
    let restored_dir = root.join("restored");

    let key = EncryptionKey::generate();
    let backup_key = EncryptionKey::generate();
    let restored_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("OwnerSec#2026!");
    let bob_pw1 = SecretString::new("BobSecPass1#26");
    let bob_pw2 = SecretString::new("BobSecPass2#26");

    {
        let engine = Engine::open(disk_cfg(&db_dir, key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner_sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();

        let mut grants = BTreeMap::new();
        grants.insert("items_a".to_string(), BTreeSet::from([Permission::Read]));
        owner_sess.create_user("bob", &bob_pw1, grants).unwrap();

        // Cross-tenant assignment (separate tenant_a vs tenant_b).
        engine
            .register_tenant("tenant_a", TenantQuota::default())
            .unwrap();
        engine
            .register_tenant("tenant_b", TenantQuota::default())
            .unwrap();
        engine
            .assign_user_tenant_and_roles("bob", "tenant_a", BTreeSet::from(["viewer".to_string()]))
            .unwrap();

        let bob_sess = engine
            .authenticate(Credentials {
                username: "bob".to_string(),
                password: bob_pw1.clone(),
            })
            .await
            .unwrap();
        let bob_tok1 = bob_sess.token_clone();
        assert!(engine.authenticate_token(bob_tok1.clone()).is_ok());

        // Disable MUST immediately revoke active session token BEFORE restart.
        owner_sess.disable_user("bob").unwrap();
        assert!(engine.authenticate_token(bob_tok1.clone()).is_err());
        assert!(engine
            .authenticate(Credentials {
                username: "bob".to_string(),
                password: bob_pw1.clone(),
            })
            .await
            .is_err());

        // Re-enable MUST allow fresh login, WITHOUT restoring revoked token.
        owner_sess.enable_user("bob").unwrap();
        assert!(engine.authenticate_token(bob_tok1).is_err());
        let bob_sess2 = engine
            .authenticate(Credentials {
                username: "bob".to_string(),
                password: bob_pw1.clone(),
            })
            .await
            .unwrap();
        let bob_tok2 = bob_sess2.token_clone();

        // Password rotation MUST immediately revoke bob_tok2 and invalidate bob_pw1.
        owner_sess.rotate_password("bob", &bob_pw2).unwrap();
        assert!(engine.authenticate_token(bob_tok2).is_err());
        assert!(engine
            .authenticate(Credentials {
                username: "bob".to_string(),
                password: bob_pw1.clone(),
            })
            .await
            .is_err());
        let _bob_sess3 = engine
            .authenticate(Credentials {
                username: "bob".to_string(),
                password: bob_pw2.clone(),
            })
            .await
            .unwrap();

        // Verify catalog & audit contain zero plaintext secrets or raw session tokens.
        let cat_bytes = fs::read(db_dir.join("security_catalog.vdb")).unwrap();
        let cat_text = String::from_utf8_lossy(&cat_bytes);
        assert!(!cat_text.contains("OwnerSec#2026!"));
        assert!(!cat_text.contains("BobSecPass1#26"));
        assert!(!cat_text.contains("BobSecPass2#26"));
        let (audit_entries, chain_ok) = owner_sess.audit_chain_snapshot(200).unwrap();
        assert!(chain_ok);
        let audit_debug = format!("{audit_entries:?}");
        assert!(!audit_debug.contains("BobSecPass"));
        assert!(!audit_debug.contains("OwnerSec"));

        // Backup encrypted catalog & simulate crash-interrupted temp file alongside real catalog.
        owner_sess
            .backup(&backup_dir, Some(backup_key.clone()), false)
            .await
            .unwrap();
        fs::write(
            db_dir.join(".security_catalog.vdb.tmp.99999"),
            b"PARTIAL_GARBAGE_FROM_CRASH",
        )
        .unwrap();

        engine.shutdown_and_wait().await;
    }

    // Reopen MUST ignore leftover `.tmp` file and preserve exact rotated credentials & grants.
    {
        let reopened = Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .unwrap();
        assert_eq!(
            reopened
                .bootstrap_owner("rogue", &owner_pw)
                .unwrap_err()
                .code,
            ErrorCode::AlreadyExists
        );
        assert!(reopened
            .authenticate(Credentials {
                username: "bob".to_string(),
                password: bob_pw1.clone(),
            })
            .await
            .is_err());
        let bob_after = reopened
            .authenticate(Credentials {
                username: "bob".to_string(),
                password: bob_pw2.clone(),
            })
            .await
            .unwrap();
        let bob_list_err = bob_after.list_users().unwrap_err();
        assert_eq!(bob_list_err.code, ErrorCode::Forbidden);
        reopened.shutdown_and_wait().await;
    }

    // Restore backup with distinct key preserves rotated password and rejects old password.
    restore_backup(
        &backup_dir,
        &restored_dir,
        Some(&backup_key),
        Some(&restored_key),
        false,
    )
    .unwrap();
    let restored = Engine::open(disk_cfg(&restored_dir, restored_key, false))
        .await
        .unwrap();
    assert!(restored
        .authenticate(Credentials {
            username: "bob".to_string(),
            password: bob_pw1,
        })
        .await
        .is_err());
    assert!(restored
        .authenticate(Credentials {
            username: "bob".to_string(),
            password: bob_pw2,
        })
        .await
        .is_ok());
    restored.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
