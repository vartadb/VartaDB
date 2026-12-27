//! Wave 12 Isolated Checkpoint Crash Recovery, WAL Reclamation, and Post-Reopen MVCC GC Tests.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::{DiskConfig, GroupCommitConfig};
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave12_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, use_group_commit: bool) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: if use_group_commit {
                    Some(GroupCommitConfig::default())
                } else {
                    None
                },
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    }
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

#[tokio::test]
async fn wave12_checkpoint_wal_reclamation_and_crash_reopen() {
    let dir = temp_dir("ckpt_wal_reclaim");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave12Pass#2026!".to_string());
    let wal_path = dir.join("wal.log");

    // Phase 1: write WAL entries, checkpoint, verify wal.log truncated cleanly, write more entries.
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        session
            .query_with_language(
                "CREATE TABLE ledger (_id TEXT PRIMARY KEY, seq_num INT NOT NULL, note TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        for i in 1..=12i64 {
            session
                .query_with_language(
                    &format!("INSERT INTO ledger (_id, seq_num, note) VALUES ('pre_{i}', {i}, 'pre_ckpt');"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        // Update a few pre-checkpoint rows to ensure WAL has both inserts and updates.
        session
            .query_with_language(
                "UPDATE ledger SET note = 'pre_ckpt_updated' WHERE _id = 'pre_1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let wal_len_before = fs::metadata(&wal_path).unwrap().len();
        assert!(
            wal_len_before > 0,
            "wal.log must be non-empty before checkpoint"
        );

        let ckpt_seq = session.checkpoint().await.unwrap();
        assert!(ckpt_seq >= 13);

        // Verify WAL reclamation: wal.log must be truncated cleanly to 0 bytes.
        let wal_len_after_ckpt = fs::metadata(&wal_path).unwrap().len();
        assert_eq!(
            wal_len_after_ckpt, 0,
            "wal.log must be truncated cleanly to 0 bytes after checkpoint"
        );

        // Write post-checkpoint durable commits.
        for i in 13..=20i64 {
            session
                .query_with_language(
                    &format!("INSERT INTO ledger (_id, seq_num, note) VALUES ('post_{i}', {i}, 'post_ckpt');"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        session
            .query_with_language(
                "UPDATE ledger SET note = 'post_ckpt_updated' WHERE _id = 'pre_2';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        // Start an uncommitted transaction and drop it without commit (must not persist).
        let mut uncommitted = session.begin().await.unwrap();
        uncommitted
            .query_with_language(
                "INSERT INTO ledger (_id, seq_num, note) VALUES ('uncommitted_99', 99, 'lost');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        drop(uncommitted);

        let wal_len_post_writes = fs::metadata(&wal_path).unwrap().len();
        assert!(
            wal_len_post_writes > 0,
            "wal.log must contain post-checkpoint commits before simulated crash"
        );
    }

    // Simulate a torn trailing WAL write at crash time (must truncate cleanly on reopen).
    {
        let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
        f.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03])
            .unwrap();
        f.sync_all().unwrap();
    }

    // Negative check: wrong key must fail closed on reopen.
    let wrong_key = EncryptionKey::generate();
    let wrong_err = Engine::open(disk_cfg(dir.clone(), wrong_key, false))
        .await
        .expect_err("reopen with wrong encryption key must fail");
    assert_eq!(wrong_err.code, ErrorCode::Corruption);

    // Phase 2: Reopen and verify all acknowledged durable commits (pre + post checkpoint) are preserved.
    {
        let engine2 = Engine::open(disk_cfg(dir.clone(), key.clone(), true))
            .await
            .unwrap();
        engine2.bootstrap_owner("owner", &pass).unwrap();
        let session2 = engine2
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        let rows = extract_rows(
            session2
                .query_with_language(
                    "SELECT _id, seq_num, note FROM ledger ORDER BY seq_num ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(
            rows.len(),
            20,
            "all 12 pre-checkpoint + 8 post-checkpoint commits must be preserved"
        );
        assert_eq!(
            rows[0].get("_id"),
            Some(&Value::String("pre_1".to_string()))
        );
        assert_eq!(
            rows[0].get("note"),
            Some(&Value::String("pre_ckpt_updated".to_string()))
        );
        assert_eq!(
            rows[1].get("_id"),
            Some(&Value::String("pre_2".to_string()))
        );
        assert_eq!(
            rows[1].get("note"),
            Some(&Value::String("post_ckpt_updated".to_string()))
        );
        assert_eq!(
            rows[19].get("_id"),
            Some(&Value::String("post_20".to_string()))
        );
        assert_eq!(
            rows[19].get("note"),
            Some(&Value::String("post_ckpt".to_string()))
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wave12_post_reopen_gc_versions_preserves_visible_records() {
    let dir = temp_dir("reopen_gc_versions");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave12GcPass#2026!".to_string());

    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        session
            .query_with_language(
                "CREATE TABLE accounts (_id TEXT PRIMARY KEY, balance INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        for id in ["a1", "a2", "a3", "a_del"] {
            session
                .query_with_language(
                    &format!("INSERT INTO accounts (_id, balance) VALUES ('{id}', 100);"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }

        // Create multiple superseded MVCC versions per key.
        for step in 1..=5i64 {
            let bal = 100 + step * 10;
            for id in ["a1", "a2", "a3"] {
                session
                    .query_with_language(
                        &format!("UPDATE accounts SET balance = {bal} WHERE _id = '{id}';"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
            }
        }

        session
            .query_with_language(
                "DELETE FROM accounts WHERE _id = 'a_del';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        session.checkpoint().await.unwrap();

        // Post-checkpoint updates to exercise both checkpointed and WAL-replayed versions.
        session
            .query_with_language(
                "UPDATE accounts SET balance = 999 WHERE _id = 'a2';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }

    // Reopen Engine, run gc_versions(), and verify all visible records are preserved accurately.
    let engine2 = Engine::open(disk_cfg(dir.clone(), key, false))
        .await
        .unwrap();
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let _reclaimed = engine2.gc_versions().unwrap();

    let session2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let rows = extract_rows(
        session2
            .query_with_language(
                "SELECT _id, balance FROM accounts ORDER BY _id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows.len(), 3, "deleted row must stay deleted after GC");
    assert_eq!(rows[0].get("_id"), Some(&Value::String("a1".to_string())));
    assert_eq!(rows[0].get("balance"), Some(&Value::Int(150)));
    assert_eq!(rows[1].get("_id"), Some(&Value::String("a2".to_string())));
    assert_eq!(rows[1].get("balance"), Some(&Value::Int(999)));
    assert_eq!(rows[2].get("_id"), Some(&Value::String("a3".to_string())));
    assert_eq!(rows[2].get("balance"), Some(&Value::Int(150)));

    // Verify new writes and subsequent gc_versions() continue to work cleanly post-reopen.
    session2
        .query_with_language(
            "UPDATE accounts SET balance = 250 WHERE _id = 'a1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = engine2.gc_versions().unwrap();
    let a1_rows = extract_rows(
        session2
            .query_with_language(
                "SELECT balance FROM accounts WHERE _id = 'a1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(a1_rows.len(), 1);
    assert_eq!(a1_rows[0].get("balance"), Some(&Value::Int(250)));

    let _ = fs::remove_dir_all(&dir);
}
