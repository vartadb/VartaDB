//! Wave 19 Program C: Authentication & Session Lifecycle Qualification (short TTL).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, Permission, SecretString, SecurityConfig};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave19_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, session_ttl: Duration) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        security_config: SecurityConfig {
            token_ttl: session_ttl,
            ..SecurityConfig::default()
        },
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    }
}

#[tokio::test]
async fn c1_token_expiry_reauth_renewal_cycles_and_encrypted_reopen() {
    let dir = temp_dir("c1_session_ttl");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave19Session#2026!".to_string());
    let reader_pass = SecretString::new("Wave19Reader#2026!".to_string());

    {
        let engine = Engine::open(disk_cfg(
            dir.clone(),
            key.clone(),
            Duration::from_millis(1200),
        ))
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

        owner
            .query_with_language(
                "CREATE TABLE sess_t (_id TEXT PRIMARY KEY, val INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let mut r_grants = BTreeMap::new();
        r_grants.insert(
            "sess_t".to_string(),
            [Permission::Read].into_iter().collect(),
        );
        owner.create_user("reader", &reader_pass, r_grants).unwrap();

        // Commit a durable row, then let the token expire.
        owner
            .query_with_language(
                "INSERT INTO sess_t (_id, val) VALUES ('k1', 100);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(1300)).await;

        // Expired token must fail closed with Unauthenticated.
        let exp_err = owner
            .query_with_language(
                "SELECT val FROM sess_t WHERE _id = 'k1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(exp_err.code, ErrorCode::Unauthenticated);

        // Fresh re-authentication restores access and preserves committed row (no replay).
        let owner2 = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        let out = owner2
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM sess_t;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        match out {
            QueryOutput::Rows { chunks, .. } => {
                assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(1)));
            }
            other => panic!("unexpected output: {other:?}"),
        }

        // 20 rapid renewal cycles preserve RBAC (reader cannot write).
        for _ in 0..20 {
            let r_sess = engine
                .authenticate(Credentials {
                    username: "reader".to_string(),
                    password: reader_pass.clone(),
                })
                .await
                .unwrap();
            let denied = r_sess
                .query_with_language(
                    "INSERT INTO sess_t (_id, val) VALUES ('denied', 1);",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap_err();
            assert_eq!(denied.code, ErrorCode::Forbidden);
            let _ = r_sess.logout();
            let after_logout = r_sess
                .query_with_language(
                    "SELECT val FROM sess_t WHERE _id = 'k1';",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap_err();
            assert_eq!(after_logout.code, ErrorCode::Unauthenticated);
        }
        drop(owner);
        drop(owner2);
        drop(engine);
    }

    // Encrypted fresh-process reopen with newly authenticated session.
    let engine2 = Engine::open(disk_cfg(dir.clone(), key, Duration::from_secs(60)))
        .await
        .unwrap();
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let owner3 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let out = owner3
        .query_with_language(
            "SELECT val FROM sess_t WHERE _id = 'k1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match out {
        QueryOutput::Rows { chunks, .. } => {
            assert_eq!(chunks[0][0].get("val"), Some(&Value::Int(100)));
        }
        other => panic!("unexpected output: {other:?}"),
    }
    drop(owner3);
    drop(engine2);
    let _ = fs::remove_dir_all(&dir);
}
