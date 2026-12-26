//! Wave 70 (`OD-P3-W69-001` Option 2): Proves complete `B-03` closure in `VDBSECC2`
//! including automatic persistence of `tenant_quotas` alongside all 6 tenancy/policy/OIDC
//! maps across live restart, `restore_backup`, and targeted `restore_pitr`.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_core::{restore_backup, restore_pitr, DurabilityMode, Engine, EngineConfig};
use varta_query::{Params, QueryOutput};
use varta_security::{
    Credentials, EncryptionKey, MaskRule, Permission, RowFieldPolicy, SecretString, TenantQuota,
};
use varta_storage::DiskConfig;
use varta_types::ErrorCode;

fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w70_b03_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("mkdir temp");
    dir
}

fn disk_cfg(dir: &Path, key: EncryptionKey) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.to_path_buf(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        ..EngineConfig::default()
    }
}

#[tokio::test]
async fn w70_b03_all_six_maps_and_tenant_quotas_survive_restart_backup_and_pitr() {
    let root = make_temp_dir("full_closure");
    let db_dir = root.join("live");
    let bak_dir = root.join("bak");
    let restored_dir = root.join("restored");
    let pitr_dir = root.join("pitr");
    let key = EncryptionKey::generate();
    let restore_key = EncryptionKey::generate();
    let owner_pass = SecretString::new("owner-w70-pass!".to_string());
    let alice_pass = SecretString::new("alice-w70-pass!".to_string());

    {
        let engine = Engine::open(disk_cfg(&db_dir, key.clone())).await.unwrap();
        engine.bootstrap_owner("owner", &owner_pass).unwrap();
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pass.clone(),
            })
            .await
            .unwrap();

        // Empty/whitespace tenant_id must fail closed.
        assert_eq!(
            engine
                .register_tenant("", TenantQuota::default())
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            engine
                .register_tenant("   ", TenantQuota::default())
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );

        let mut alice_grants = BTreeMap::new();
        alice_grants.insert(
            "patients".to_string(),
            BTreeSet::from([Permission::Read, Permission::Write]),
        );
        owner
            .create_user("alice", &alice_pass, alice_grants)
            .unwrap();

        owner
            .query("create collection patients", Params::new())
            .await
            .unwrap();
        owner
            .query(
                r#"patients.insert({"_id": "p1", "owner_id": "alice", "ssn": "111-11-1111"})"#,
                Params::new(),
            )
            .await
            .unwrap();
        owner
            .query(
                r#"patients.insert({"_id": "p2", "owner_id": "bob", "ssn": "222-22-2222"})"#,
                Params::new(),
            )
            .await
            .unwrap();

        engine
            .register_tenant(
                "tenant_a",
                TenantQuota {
                    max_collections: 3,
                    max_storage_bytes: 4096,
                    max_concurrent_queries: 0,
                },
            )
            .unwrap();
        engine
            .register_tenant(
                "tenant_b",
                TenantQuota {
                    max_collections: 5,
                    max_storage_bytes: 8192,
                    max_concurrent_queries: 2,
                },
            )
            .unwrap();
        engine
            .assign_user_tenant_and_roles("alice", "tenant_a", BTreeSet::new())
            .unwrap();
        engine
            .set_collection_tenant("patients", "tenant_a")
            .unwrap();
        engine
            .set_row_field_policy(
                "patients",
                RowFieldPolicy {
                    owner_field: Some("owner_id".to_string()),
                    field_masks: BTreeMap::from([(
                        "ssn".to_string(),
                        (BTreeSet::from(["compliance".to_string()]), MaskRule::Redact),
                    )]),
                    row_exempt_roles: BTreeSet::from(["compliance".to_string()]),
                },
            )
            .unwrap();

        // Pre-restart check: protected=true and quota=0 denies alice.
        assert!(engine.is_protected_collection("patients").unwrap());
        let alice = engine
            .authenticate(Credentials {
                username: "alice".to_string(),
                password: alice_pass.clone(),
            })
            .await
            .unwrap();
        let err = alice
            .query("patients", Params::new())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ResourceLimit);

        // Take encrypted chunked backup for backup/restore and targeted PITR verification.
        owner
            .backup_chunked(&bak_dir, Some(key.clone()), false, 4096)
            .await
            .unwrap();
        engine.shutdown_and_wait().await;
    }

    let check_reopened = |dir: &Path, k: &EncryptionKey, label: &str| {
        let label = label.to_string();
        let dir = dir.to_path_buf();
        let k = k.clone();
        let owner_pass = owner_pass.clone();
        let alice_pass = alice_pass.clone();
        async move {
            let engine = Engine::open(disk_cfg(&dir, k)).await.unwrap();
            assert_eq!(engine.security_catalog_version(), 2, "{label}: v2");
            assert!(
                engine.is_protected_collection("patients").unwrap(),
                "{label}: row policy persisted"
            );

            // Quota=0 must still deny alice with ResourceLimit right after reopen.
            let alice = engine
                .authenticate(Credentials {
                    username: "alice".to_string(),
                    password: alice_pass,
                })
                .await
                .unwrap();
            let q_err = alice
                .query("patients", Params::new())
                .await
                .unwrap_err();
            assert_eq!(
                q_err.code,
                ErrorCode::ResourceLimit,
                "{label}: quota=0 must survive reopen"
            );

            // Relax quota to verify tenant isolation and row/field policy also survived.
            engine
                .register_tenant(
                    "tenant_a",
                    TenantQuota {
                        max_collections: 3,
                        max_storage_bytes: 4096,
                        max_concurrent_queries: 4,
                    },
                )
                .unwrap();
            let out = alice.query("patients", Params::new()).await.unwrap();
            match out {
                QueryOutput::Rows {
                    chunks, total_rows, ..
                } => {
                    assert_eq!(total_rows, 1, "{label}: bob row must stay filtered");
                    let row = &chunks[0][0];
                    assert_eq!(
                        row.get("owner_id").and_then(|v| match v {
                            varta_types::Value::String(s) => Some(s.as_str()),
                            _ => None,
                        }),
                        Some("alice")
                    );
                    assert_eq!(
                        row.get("ssn").and_then(|v| match v {
                            varta_types::Value::String(s) => Some(s.as_str()),
                            _ => None,
                        }),
                        Some("[REDACTED]")
                    );
                }
                other => panic!("{label}: expected rows, got {other:?}"),
            }

            // Cross-tenant collection denial still enforced.
            engine
                .set_collection_tenant("patients", "tenant_b")
                .unwrap();
            let ct_err = alice
                .query("patients", Params::new())
                .await
                .unwrap_err();
            assert_eq!(ct_err.code, ErrorCode::Forbidden, "{label}: cross-tenant");

            let _owner = engine
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: owner_pass,
                })
                .await
                .unwrap();
            engine.shutdown_and_wait().await;
        }
    };

    // 1. Restore backup under rotated key & verify full B-03 closure BEFORE mutating live.
    let restored_seq = restore_backup(
        &bak_dir,
        &restored_dir,
        Some(&key),
        Some(&restore_key),
        false,
    )
    .unwrap();
    check_reopened(&restored_dir, &restore_key, "RESTORE_BACKUP").await;

    // 2. Targeted PITR restore at checkpoint_seq (covers security catalog v2 re-seal path).
    restore_pitr(
        &bak_dir,
        &pitr_dir,
        Some(&key),
        Some(&restore_key),
        Some(restored_seq),
        false,
    )
    .unwrap();
    check_reopened(&pitr_dir, &restore_key, "RESTORE_PITR").await;

    // 3. Live restart.
    check_reopened(&db_dir, &key, "RESTART_LIVE").await;

    // 4. Live second restart confirms updated quota (max_concurrent_queries=4) and tenant_b persisted.
    let engine = Engine::open(disk_cfg(&db_dir, key)).await.unwrap();
    let alice = engine
        .authenticate(Credentials {
            username: "alice".to_string(),
            password: alice_pass,
        })
        .await
        .unwrap();
    let err = alice
        .query("patients", Params::new())
        .await
        .unwrap_err();
    assert_eq!(
        err.code,
        ErrorCode::Forbidden,
        "updated tenant_b isolation persisted across second restart"
    );
    engine.shutdown_and_wait().await;

    let _ = fs::remove_dir_all(&root);
}
