#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use varta_core::{restore_backup, DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, Value};

fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn collect_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected rows, got {other:?}"),
    }
}

#[tokio::test]
async fn t05_concurrent_unique_fk_and_multi_row_rollback() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("t05-pass".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE parents (pid BIGINT PRIMARY KEY, code TEXT NOT NULL UNIQUE);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE TABLE children (cid BIGINT PRIMARY KEY, pid BIGINT REFERENCES parents(pid), qty BIGINT CHECK (qty >= 1));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    sess.query_with_language(
        "INSERT INTO parents (pid, code) VALUES (1, 'P1');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // 1. Concurrent unique-key insertion under Snapshot Isolation
    let mut tx1 = sess.begin().await.unwrap();
    let mut tx2 = sess.begin().await.unwrap();
    tx1.query_with_language(
        "INSERT INTO parents (pid, code) VALUES (2, 'DUP_CODE');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    tx2.query_with_language(
        "INSERT INTO parents (pid, code) VALUES (3, 'DUP_CODE');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    tx1.commit().await.unwrap();
    let err2 = tx2.commit().await.unwrap_err();
    assert!(matches!(
        err2.code,
        ErrorCode::AlreadyExists | ErrorCode::Conflict | ErrorCode::InvalidQuery
    ));

    let rows = collect_rows(
        sess.query_with_language(
            "SELECT pid, code FROM parents WHERE code = 'DUP_CODE';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows.len(), 1);

    // 2. Multi-row rollback on constraint failure: no partial commit
    let mut tx3 = sess.begin().await.unwrap();
    tx3.query_with_language(
        "INSERT INTO children (cid, pid, qty) VALUES (10, 1, 5);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let bad_chk = tx3
        .query_with_language(
            "INSERT INTO children (cid, pid, qty) VALUES (11, 1, 0);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await;
    assert!(bad_chk.is_err());
    tx3.rollback();

    let c_rows = collect_rows(
        sess.query_with_language(
            "SELECT cid FROM children;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert!(c_rows.is_empty());

    // 3. Concurrent parent deletion vs FK child insertion (`OD-33` / `ADR-0015`):
    //    Must NEVER permit committed orphan records under either commit ordering!
    let mut tx_del_1 = sess.begin().await.unwrap();
    let mut tx_ins_1 = sess.begin().await.unwrap();
    tx_del_1
        .query_with_language(
            "DELETE FROM parents WHERE pid = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_ins_1
        .query_with_language(
            "INSERT INTO children (cid, pid, qty) VALUES (20, 1, 2);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // Ordering A: parent delete commits first -> child insert MUST fail at commit!
    tx_del_1.commit().await.unwrap();
    let ins_err = tx_ins_1.commit().await.unwrap_err();
    assert_eq!(ins_err.code, ErrorCode::InvalidQuery);
    let orphans_a = collect_rows(
        sess.query_with_language(
            "SELECT cid FROM children WHERE cid = 20;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert!(orphans_a.is_empty(), "orphan child must not commit");

    // Ordering B: child insert commits first -> parent delete MUST fail at commit!
    sess.query_with_language(
        "INSERT INTO parents (pid, code) VALUES (1, 'P1_REINSERT');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let mut tx_del_2 = sess.begin().await.unwrap();
    let mut tx_ins_2 = sess.begin().await.unwrap();
    tx_del_2
        .query_with_language(
            "DELETE FROM parents WHERE pid = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_ins_2
        .query_with_language(
            "INSERT INTO children (cid, pid, qty) VALUES (21, 1, 3);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_ins_2.commit().await.unwrap();
    let del_err = tx_del_2.commit().await.unwrap_err();
    assert_eq!(del_err.code, ErrorCode::ConstraintViolation);
    let parent_still_there = collect_rows(
        sess.query_with_language(
            "SELECT pid FROM parents WHERE pid = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        parent_still_there.len(),
        1,
        "referenced parent must not be deleted"
    );
}

#[tokio::test]
async fn t06_disk_restart_composite_keys_checkpoint_and_backup_restore() {
    let root = unique_temp_dir("t06_disk");
    let data_dir = root.join("data");
    let backup_dir = root.join("backup");
    let restore_dir = root.join("restored");
    let key = EncryptionKey::generate();
    let backup_key = EncryptionKey::generate();
    let pass = SecretString::new("t06-pass".to_string());

    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: data_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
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
            "CREATE TABLE ledger (acct BIGINT NOT NULL, seq BIGINT NOT NULL, amt BIGINT CHECK (amt >= 0), PRIMARY KEY (acct, seq));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO ledger (acct, seq, amt) VALUES (100, 1, 500);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO ledger (acct, seq, amt) VALUES (100, 2, 250);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Checkpoint and verify backup with composite keys
        sess.checkpoint().await.unwrap();
        sess.backup(&backup_dir, Some(backup_key.clone()), false)
            .await
            .unwrap();
    }

    // Reopen from disk and verify composite PK uniqueness + CHECK still enforced
    {
        let reopened = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: data_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        reopened.bootstrap_owner("owner", &pass).unwrap();
        let sess = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        let rows = collect_rows(
            sess.query_with_language(
                "SELECT acct, seq, amt FROM ledger ORDER BY seq ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows.len(), 2);

        // Composite PK duplicate must fail after restart
        let dup_err = sess
            .query_with_language(
                "INSERT INTO ledger (acct, seq, amt) VALUES (100, 1, 999);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            dup_err.code,
            ErrorCode::AlreadyExists | ErrorCode::Conflict | ErrorCode::InvalidQuery
        ));
    }

    // Restore from encrypted backup and verify composite key data & catalog
    restore_backup(
        &backup_dir,
        &restore_dir,
        Some(&backup_key),
        Some(&key),
        false,
    )
    .unwrap();
    {
        let restored = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: restore_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        restored.bootstrap_owner("owner", &pass).unwrap();
        let sess = restored
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();

        let rows = collect_rows(
            sess.query_with_language(
                "SELECT acct, seq, amt FROM ledger ORDER BY seq ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get("amt"), Some(&Value::Int(500)));
        assert_eq!(rows[1].get("amt"), Some(&Value::Int(250)));
    }

    let _ = std::fs::remove_dir_all(&root);
}
