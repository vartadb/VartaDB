#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::ErrorCode;

#[tokio::test]
async fn gap08_drop_table_and_collection_disk_wal_persistence_and_guards() {
    let dir = std::env::temp_dir().join(format!(
        "varta_gap08_drop_{}_{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let key = EncryptionKey::from_bytes([0x42; 32]);

    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        let pass = SecretString::new("gap08-pass".to_string());
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();

        // Create both Strict SQL table and Flexible collection and insert data
        session
            .query_with_language(
                "CREATE TABLE invoices (_id TEXT PRIMARY KEY, total BIGINT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO invoices (_id, total) VALUES ('inv1', 500);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query("create collection scratch", Params::new())
            .await
            .unwrap();
        session
            .query(
                r#"scratch.insert({"_id": "s1", "note": "temp"})"#,
                Params::new(),
            )
            .await
            .unwrap();

        // Checkpoint first so Disk reload exercises Checkpoint + subsequent WAL DropCollection replay
        session.checkpoint().await.unwrap();

        // Missing drop without IF EXISTS -> NotFound
        let err = session
            .query_with_language(
                "DROP TABLE does_not_exist;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);

        // Missing drop WITH IF EXISTS -> Ok(affected: 0)
        let out = session
            .query("drop collection if exists does_not_exist", Params::new())
            .await
            .unwrap();
        assert_eq!(out, QueryOutput::Mutated { affected: 0 });

        // Guarded collection policy blocks DROP
        engine
            .set_guarded_mutation_required(session.principal(), "invoices", true)
            .unwrap();
        let guarded_err = session
            .query_with_language("DROP TABLE invoices;", Params::new(), QueryLanguage::Sql)
            .await
            .unwrap_err();
        assert_eq!(guarded_err.code, ErrorCode::Forbidden);
        engine
            .set_guarded_mutation_required(session.principal(), "invoices", false)
            .unwrap();

        // Drop invoices (SQL) & scratch (VartaQL)
        let drop_sql = session
            .query_with_language("DROP TABLE invoices;", Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
        assert_eq!(drop_sql, QueryOutput::Mutated { affected: 1 });

        let drop_vql = session
            .query("drop collection scratch", Params::new())
            .await
            .unwrap();
        assert_eq!(drop_vql, QueryOutput::Mutated { affected: 1 });

        // Dropping again with IF EXISTS -> 0
        let drop_again = session
            .query_with_language(
                "DROP TABLE IF EXISTS invoices;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert_eq!(drop_again, QueryOutput::Mutated { affected: 0 });

        // Can re-create with same name cleanly without stale data
        session
            .query("create collection scratch", Params::new())
            .await
            .unwrap();
        let rows = session
            .query("scratch.where(_id == \"s1\")", Params::new())
            .await
            .unwrap();
        assert!(matches!(rows, QueryOutput::Rows { total_rows: 0, .. }));
    }

    // Reopen from Disk: `invoices` stays dropped (even though it was in checkpoint!), `scratch` stays empty
    let engine2 = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    let pass2 = SecretString::new("gap08-pass".to_string());
    engine2.bootstrap_owner("owner", &pass2).unwrap();
    let session2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass2,
        })
        .await
        .unwrap();

    let cat = engine2.catalog_snapshot().unwrap();
    assert!(!cat.list_collections().contains(&"invoices"));
    assert!(cat.list_collections().contains(&"scratch"));

    let rows2 = session2
        .query("scratch.where(_id == \"s1\")", Params::new())
        .await
        .unwrap();
    assert!(matches!(rows2, QueryOutput::Rows { total_rows: 0, .. }));

    let _ = fs::remove_dir_all(&dir);
}
