//! Wave 34 Program B — Deterministic database directory lock lifecycle qualification:
//! - Legitimate concurrent-open rejection while Engine is alive
//! - Deterministic lock release after `shutdown_and_wait()` (zero sleeps, zero retries)
//! - 50 repeated encrypted close/reopen cycles with `auto_maintenance: true`
//! - Reopen immediately after concurrent checkpoint activity

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;

use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage};
use varta_query::Params;
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_w34_lock_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, auto_maintenance: bool) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        lifecycle_config: LifecycleConfig {
            auto_maintenance,
            concurrent_checkpoint: true,
            maintenance_interval_ms: 10,
            gc_min_interval_ms: 10,
            checkpoint_wal_bytes_threshold: 4096,
        },
        ..EngineConfig::default()
    }
}

#[tokio::test]
async fn wave34_concurrent_open_rejected_and_50_close_reopen_cycles() {
    let root = temp_dir("cycles_50");
    let key = EncryptionKey::from_bytes([0x34u8; 32]);
    let pass = SecretString::new("Wave34Lock!#1".to_string());

    // 1. Legitimate concurrent-open MUST be rejected while engine holds the directory lock.
    let eng = Engine::open(disk_cfg(root.clone(), key.clone(), true))
        .await
        .unwrap();
    let err = Engine::open(disk_cfg(root.clone(), key.clone(), true))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::StorageError);

    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();
    sess.query_with_language(
        "CREATE TABLE ltest (_id TEXT PRIMARY KEY, n INT);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.checkpoint().await.unwrap();
    eng.shutdown_and_wait().await;
    drop(sess);
    drop(eng);

    // 2. 50 repeated encrypted close/reopen cycles with auto_maintenance enabled.
    for i in 0..50 {
        let e = Engine::open(disk_cfg(root.clone(), key.clone(), true))
            .await
            .unwrap_or_else(|err| panic!("cycle {i} failed to reopen: {err:?}"));
        // Documented in-memory SecurityManager startup-bootstrap contract.
        e.bootstrap_owner("owner", &pass).unwrap();
        if i == 0 {
            // Negative control: repeated owner bootstrap MUST fail closed.
            assert!(
                e.bootstrap_owner("attacker", &pass).is_err(),
                "repeated bootstrap_owner must fail closed"
            );
            // Negative control: wrong password MUST fail closed.
            assert!(
                e.authenticate(Credentials {
                    username: "owner".to_string(),
                    password: SecretString::new("WrongPass!#999".to_string()),
                })
                .await
                .is_err(),
                "wrong password must fail closed"
            );
        }
        let s = e
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        s.query_with_language(
            &format!("INSERT INTO ltest (_id, n) VALUES ('k_{i}', {i});"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        if i % 5 == 0 {
            s.checkpoint().await.unwrap();
        }
        e.shutdown_and_wait().await;
        drop(s);
        drop(e);
    }

    // Final reopen verifies all 50 rows persisted intact across 50 shutdown/reopen cycles.
    let e_final = Engine::open(disk_cfg(root.clone(), key, true))
        .await
        .unwrap();
    e_final.bootstrap_owner("owner", &pass).unwrap();
    let s_final = e_final
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    match s_final
        .query_with_language("SELECT _id FROM ltest;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap()
    {
        varta_query::QueryOutput::Rows { total_rows, .. } => assert_eq!(total_rows, 50),
        other => panic!("expected Rows output, got {other:?}"),
    }
    e_final.shutdown_and_wait().await;
    drop(s_final);
    drop(e_final);

    let _ = fs::remove_dir_all(&root);
}
