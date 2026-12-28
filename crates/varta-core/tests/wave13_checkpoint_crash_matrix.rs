//! Wave 13 Checkpoint Crash Matrix, WAL Reclamation Recovery, and 100k-Scale Multi-Cycle MVCC GC Tests.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::{DiskConfig, GroupCommitConfig};
use varta_types::{RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave13_{name}_{}",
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
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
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
async fn wave13_crash_during_checkpoint_construction_recovers_from_prior_ckpt_and_wal() {
    let dir = temp_dir("crash_ckpt_tmp");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave13Crash#2026!".to_string());

    let prior_ckpt_seq = {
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
                "CREATE TABLE ledger (_id TEXT PRIMARY KEY, seq_num INT NOT NULL, note TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        for i in 1..=5i64 {
            session
                .query_with_language(
                    &format!("INSERT INTO ledger (_id, seq_num, note) VALUES ('pre_{i}', {i}, 'pre_ckpt');"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }

        let ckpt_seq = session.checkpoint().await.unwrap();

        // Post-checkpoint durable commits in WAL.
        for i in 6..=10i64 {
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
                "UPDATE ledger SET note = 'updated_after_ckpt' WHERE _id = 'pre_1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        ckpt_seq
    };

    // Simulate crash mid-checkpoint construction: orphan ckpt_*.tmp and manifest.tmp
    // left behind without updating manifest.vdb.
    let orphan_ckpt_tmp = dir.join(format!("ckpt_{}.tmp", prior_ckpt_seq + 100));
    fs::write(&orphan_ckpt_tmp, b"PARTIAL_ORPHAN_CHECKPOINT_FRAME").unwrap();
    let orphan_manifest_tmp = dir.join("manifest.tmp");
    fs::write(&orphan_manifest_tmp, b"PARTIAL_MANIFEST_TMP").unwrap();

    // Reopen must recover cleanly from prior checkpoint + WAL without losing any durable commit.
    {
        let engine2 = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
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
        assert_eq!(rows.len(), 10);
        assert_eq!(
            rows[0].get("note"),
            Some(&Value::String("updated_after_ckpt".to_string()))
        );
        assert_eq!(
            rows[9].get("_id"),
            Some(&Value::String("post_10".to_string()))
        );

        // Verify new writes and subsequent checkpoint succeed cleanly.
        session2
            .query_with_language(
                "INSERT INTO ledger (_id, seq_num, note) VALUES ('post_11', 11, 'recovered');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let next_ckpt = session2.checkpoint().await.unwrap();
        assert!(next_ckpt > prior_ckpt_seq);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wave13_crash_after_manifest_update_during_wal_reclamation_recovers_cleanly() {
    let dir = temp_dir("crash_wal_reclaim");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave13Reclaim#2026!".to_string());
    let wal_path = dir.join("wal.log");

    let pre_reclaim_wal_bytes = {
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
                "CREATE TABLE orders (_id TEXT PRIMARY KEY, amount INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        for i in 1..=10i64 {
            session
                .query_with_language(
                    &format!(
                        "INSERT INTO orders (_id, amount) VALUES ('ord_{i}', {});",
                        i * 100
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        session
            .query_with_language(
                "UPDATE orders SET amount = 999 WHERE _id = 'ord_1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        // Capture WAL bytes prior to checkpoint's WAL truncation.
        let wal_bytes = fs::read(&wal_path).unwrap();
        assert!(!wal_bytes.is_empty());

        session.checkpoint().await.unwrap();
        assert_eq!(fs::metadata(&wal_path).unwrap().len(), 0);
        wal_bytes
    };

    // Simulate crash right after manifest.vdb was updated, before WAL reclamation completed
    // (plus a torn trailing write at EOF).
    {
        let mut f = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&wal_path)
            .unwrap();
        f.write_all(&pre_reclaim_wal_bytes).unwrap();
        f.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x42]).unwrap();
        f.sync_all().unwrap();
    }

    // Reopen must skip already-checkpointed WAL entries (seq <= checkpoint_seq),
    // truncate the torn tail, and recover with zero duplicates or lost commits.
    {
        let engine2 = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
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
                    "SELECT _id, amount FROM orders ORDER BY _id ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(rows.len(), 10, "zero duplicate or lost commits allowed");
        assert_eq!(
            rows[0].get("_id"),
            Some(&Value::String("ord_1".to_string()))
        );
        assert_eq!(rows[0].get("amount"), Some(&Value::Int(999)));

        session2
            .query_with_language(
                "INSERT INTO orders (_id, amount) VALUES ('ord_11', 1100);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session2.checkpoint().await.unwrap();
        assert_eq!(fs::metadata(&wal_path).unwrap().len(), 0);
    }

    // Final reopen verification.
    {
        let engine3 = Engine::open(disk_cfg(dir.clone(), key, false))
            .await
            .unwrap();
        engine3.bootstrap_owner("owner", &pass).unwrap();
        let session3 = engine3
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        let rows = extract_rows(
            session3
                .query_with_language("SELECT _id FROM orders;", Params::new(), QueryLanguage::Sql)
                .await
                .unwrap(),
        );
        assert_eq!(rows.len(), 11);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wave13_100k_scale_multi_cycle_recovery_and_gc_versions() {
    let dir = temp_dir("100k_gc_cycles");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave13Scale#2026!".to_string());

    // Cycle 1: Seed 10,000 rows in batched transactions and perform 4 bulk updates (40k versions).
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
                "CREATE TABLE accounts (_id TEXT PRIMARY KEY, balance INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        for batch in 0..10i64 {
            let mut tx = session.begin().await.unwrap();
            for j in 0..1000i64 {
                let id = batch * 1000 + j;
                tx.query_with_language(
                    &format!("INSERT INTO accounts (_id, balance) VALUES ('acct_{id:05}', {id});"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();
        }

        for step in 1..=4i64 {
            session
                .query_with_language(
                    &format!(
                        "UPDATE accounts SET balance = {} WHERE balance >= 0;",
                        1000 + step
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        session.checkpoint().await.unwrap();
    }

    // Reopen 1 + GC + Cycle 2: 3 bulk updates (+30k versions -> 70k).
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let reclaimed_1 = engine.gc_versions().unwrap();
        assert!(
            reclaimed_1 > 0,
            "cycle 1 gc_versions() must reclaim superseded MVCC versions"
        );

        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        for step in 5..=7i64 {
            session
                .query_with_language(
                    &format!(
                        "UPDATE accounts SET balance = {} WHERE balance >= 0;",
                        1000 + step
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        session.checkpoint().await.unwrap();
    }

    // Reopen 2 + GC + Cycle 3: 3 bulk updates (+30k versions -> 100k superseded updates).
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let reclaimed_2 = engine.gc_versions().unwrap();
        assert!(
            reclaimed_2 > 0,
            "cycle 2 gc_versions() must reclaim superseded MVCC versions"
        );

        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        for step in 8..=10i64 {
            session
                .query_with_language(
                    &format!(
                        "UPDATE accounts SET balance = {} WHERE balance >= 0;",
                        1000 + step
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        session.checkpoint().await.unwrap();
    }

    // Reopen 3 + final GC + full row count & sample balance verification.
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key, true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let reclaimed_3 = engine.gc_versions().unwrap();
        assert!(
            reclaimed_3 > 0,
            "cycle 3 gc_versions() must reclaim superseded MVCC versions"
        );

        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();

        let count_rows = extract_rows(
            session
                .query_with_language(
                    "SELECT COUNT(*) AS cnt FROM accounts;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(count_rows.len(), 1);
        assert_eq!(count_rows[0].get("cnt"), Some(&Value::Int(10_000)));

        let sample = extract_rows(
            session
                .query_with_language(
                    "SELECT _id, balance FROM accounts WHERE _id = 'acct_09999';",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(sample.len(), 1);
        assert_eq!(sample[0].get("balance"), Some(&Value::Int(1010)));
    }

    let _ = fs::remove_dir_all(&dir);
}
