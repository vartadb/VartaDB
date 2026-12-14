//! VQL14 Concurrent 8-Writer MVCC GroupCommit & Failpoint Recovery (`VL26-030`).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use varta_core::{DurabilityMode, Engine, EngineConfig};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::{DiskConfig, Failpoint, GroupCommitConfig};
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_vql14_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn vql14_vl26_030_concurrent_8_writer_mvcc_group_commit_and_failpoint_recovery() {
    let dir_a = temp_dir("mvcc_8w");
    let key_a = EncryptionKey::generate();
    let pass_a = SecretString::new("vql14-owner-pass".to_string());
    let committed_hot_increments = Arc::new(AtomicI64::new(0));

    // Phase A: 8 concurrent MVCC writers + 2 concurrent readers under encrypted Disk + GroupCommitter.
    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir_a.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key_a.clone()),
                    group_commit: Some(GroupCommitConfig::default()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        engine.bootstrap_owner("owner", &pass_a).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass_a.clone(),
            })
            .await
            .unwrap();

        session
            .query("create collection ledger", Params::new())
            .await
            .unwrap();
        session
            .query(
                r#"ledger.insert({"_id": "hot_0", "bal": 0, "step": 0})"#,
                Params::new(),
            )
            .await
            .unwrap();
        for w in 0..8usize {
            let mut p = Params::new();
            p.insert("id".to_string(), Value::String(format!("acc_{w}")));
            session
                .query(r#"ledger.insert({"_id": $id, "bal": 100})"#, p)
                .await
                .unwrap();
        }

        let mut writers = Vec::new();
        for w in 0..8usize {
            let sess = session.clone();
            let hot_counter = committed_hot_increments.clone();
            writers.push(tokio::spawn(async move {
                let acc_id = format!("acc_{w}");
                for round in 0..5i64 {
                    // 1. Disjoint per-writer account increment (must commit 100%).
                    let mut tx = sess.begin().await.unwrap();
                    let mut p = Params::new();
                    p.insert("id".to_string(), Value::String(acc_id.clone()));
                    p.insert("new_bal".to_string(), Value::Int(100 + (round + 1) * 10));
                    tx.query(r#"ledger.get($id).update({"bal": $new_bal})"#, p)
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();

                    // 2. Contended read-modify-write on `hot_0` (write-write conflict must return Conflict).
                    let mut htx = sess.begin().await.unwrap();
                    let row = htx
                        .query(r#"ledger.get("hot_0")"#, Params::new())
                        .await
                        .unwrap();
                    let cur_bal = match row {
                        QueryOutput::Rows { chunks, .. } => match chunks[0][0].get("bal") {
                            Some(Value::Int(v)) => *v,
                            other => panic!("unexpected bal: {other:?}"),
                        },
                        other => panic!("unexpected output: {other:?}"),
                    };
                    let mut hp = Params::new();
                    hp.insert("next_bal".to_string(), Value::Int(cur_bal + 1));
                    htx.query(r#"ledger.get("hot_0").update({"bal": $next_bal})"#, hp)
                        .await
                        .unwrap();
                    match htx.commit().await {
                        Ok(_) => {
                            hot_counter.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(e) => {
                            assert_eq!(
                                e.code,
                                ErrorCode::Conflict,
                                "contended commit must fail only with Conflict, got {e:?}"
                            );
                        }
                    }
                }
            }));
        }

        let mut readers = Vec::new();
        for _ in 0..2usize {
            let sess = session.clone();
            readers.push(tokio::spawn(async move {
                for _ in 0..20usize {
                    let out = sess
                        .query("ledger.select(_id, bal)", Params::new())
                        .await
                        .unwrap();
                    if let QueryOutput::Rows { chunks, .. } = out {
                        for chunk in chunks {
                            for row in chunk {
                                let id = match row.get("_id") {
                                    Some(Value::String(s)) => s.as_str(),
                                    _ => continue,
                                };
                                let bal = match row.get("bal") {
                                    Some(Value::Int(b)) => *b,
                                    other => panic!("unexpected bal for {id}: {other:?}"),
                                };
                                if id == "hot_0" {
                                    assert!(bal >= 0);
                                } else if id.starts_with("acc_") {
                                    assert!(
                                        (100..=150).contains(&bal) && bal % 10 == 0,
                                        "dirty/partial read on {id}: {bal}"
                                    );
                                }
                            }
                        }
                    }
                    tokio::task::yield_now().await;
                }
            }));
        }

        for w in writers {
            w.await.unwrap();
        }
        for r in readers {
            r.await.unwrap();
        }

        let stats = engine.group_commit_stats().unwrap();
        assert!(stats.total_commits > 0);
        assert!(stats.total_fsyncs <= stats.total_commits);

        let expected_hot = committed_hot_increments.load(Ordering::SeqCst);
        assert!(expected_hot >= 1, "at least one hot_0 update must commit");
        let hot_out = session
            .query(r#"ledger.get("hot_0")"#, Params::new())
            .await
            .unwrap();
        match hot_out {
            QueryOutput::Rows { chunks, .. } => {
                assert_eq!(chunks[0][0].get("bal"), Some(&Value::Int(expected_hot)));
            }
            _ => panic!("expected hot_0 row"),
        }
    }

    // Reopen from Disk and verify exact durable WAL recovery of hot_0 and acc_0..acc_7.
    {
        let engine2 = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir_a.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key_a),
                    group_commit: Some(GroupCommitConfig::default()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        engine2.bootstrap_owner("owner", &pass_a).unwrap();
        let sess2 = engine2
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass_a,
            })
            .await
            .unwrap();

        let expected_hot = committed_hot_increments.load(Ordering::SeqCst);
        let hot_out = sess2
            .query(r#"ledger.get("hot_0")"#, Params::new())
            .await
            .unwrap();
        match hot_out {
            QueryOutput::Rows { chunks, .. } => {
                assert_eq!(chunks[0][0].get("bal"), Some(&Value::Int(expected_hot)));
            }
            _ => panic!("expected recovered hot_0"),
        }

        for w in 0..8usize {
            let mut p = Params::new();
            p.insert("id".to_string(), Value::String(format!("acc_{w}")));
            let acc_out = sess2.query("ledger.get($id)", p).await.unwrap();
            match acc_out {
                QueryOutput::Rows { chunks, .. } => {
                    assert_eq!(chunks[0][0].get("bal"), Some(&Value::Int(150)));
                }
                _ => panic!("expected recovered acc_{w}"),
            }
        }
    }
    let _ = fs::remove_dir_all(&dir_a);

    // Phase B: Disk Failpoints under GroupCommitter (BeforeWalWrite & AfterWalWriteBeforeSync).
    let dir_b = temp_dir("fp_group_commit");
    let key_b = EncryptionKey::generate();
    let pass_b = SecretString::new("vql14-fp-pass".to_string());
    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir_b.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key_b.clone()),
                    group_commit: Some(GroupCommitConfig::default()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        engine.bootstrap_owner("owner", &pass_b).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass_b.clone(),
            })
            .await
            .unwrap();

        sess.query("create collection fp_items", Params::new())
            .await
            .unwrap();
        sess.query(
            r#"fp_items.insert({"_id": "base_1", "v": 1})"#,
            Params::new(),
        )
        .await
        .unwrap();

        // 1. BeforeWalWrite failpoint -> write fails, record absent.
        engine
            .set_storage_failpoint(Failpoint::BeforeWalWrite)
            .unwrap();
        let err_before = sess
            .query(
                r#"fp_items.insert({"_id": "pre_fail", "v": 2})"#,
                Params::new(),
            )
            .await
            .unwrap_err();
        assert_ne!(err_before.code, ErrorCode::UnknownCommit);

        // Clear failpoint -> subsequent commit succeeds.
        engine.set_storage_failpoint(Failpoint::None).unwrap();
        sess.query(
            r#"fp_items.insert({"_id": "ok_after_clear", "v": 3})"#,
            Params::new(),
        )
        .await
        .unwrap();

        // 2. AfterWalWriteBeforeSync -> UnknownCommit & write_disabled.
        engine
            .set_storage_failpoint(Failpoint::AfterWalWriteBeforeSync)
            .unwrap();
        let err_after = sess
            .query(
                r#"fp_items.insert({"_id": "post_sync_fail", "v": 4})"#,
                Params::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(err_after.code, ErrorCode::UnknownCommit);
        assert!(engine.metrics().write_disabled);
    }

    // Reopen from Disk after failpoints and verify exact durable state.
    {
        let engine2 = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir_b.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key_b),
                    group_commit: Some(GroupCommitConfig::default()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        engine2.bootstrap_owner("owner", &pass_b).unwrap();
        let sess2 = engine2
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass_b,
            })
            .await
            .unwrap();

        let out = sess2
            .query("fp_items.sort(_id asc).select(_id)", Params::new())
            .await
            .unwrap();
        match out {
            QueryOutput::Rows { chunks, .. } => {
                let ids: Vec<&str> = chunks
                    .iter()
                    .flatten()
                    .filter_map(|r| match r.get("_id") {
                        Some(Value::String(s)) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                assert!(ids.contains(&"base_1"));
                assert!(ids.contains(&"ok_after_clear"));
                assert!(!ids.contains(&"pre_fail"));
            }
            _ => panic!("expected recovered fp_items"),
        }
    }
    let _ = fs::remove_dir_all(&dir_b);
}
