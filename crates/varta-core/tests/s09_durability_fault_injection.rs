//! S09 Integrated Group Commit, VDBS v2 Hybrid Cache, Fault-Injection & Concurrency Tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;

use varta_core::{DurabilityMode, Engine, EngineConfig};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::{DiskConfig, Failpoint, GroupCommitConfig};
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_s09_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn s09_integrated_group_commit_reopen_checkpoint_and_vdbs_cache() {
    let dir = temp_dir("group_commit");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("s09-owner-pass".to_string());

    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    group_commit: Some(GroupCommitConfig::default()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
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
            .query("create collection items", Params::new())
            .await
            .unwrap();

        // 8 concurrent writers x 3 commits = 24 durable commits through GroupCommitter
        let mut handles = Vec::new();
        for w in 0..8usize {
            let sess = session.clone();
            handles.push(tokio::spawn(async move {
                for i in 0..3usize {
                    let id = format!("w{w}_{i}");
                    let mut p = Params::new();
                    p.insert("id".to_string(), Value::String(id));
                    p.insert("v".to_string(), Value::Int((w * 10 + i) as i64));
                    sess.query(r#"items.insert({"_id": $id, "v": $v})"#, p)
                        .await
                        .unwrap();
                }
            }));
        }
        for h in handles {
            h.await.unwrap();
        }

        let stats = engine.group_commit_stats().unwrap();
        assert!(stats.total_commits >= 24);
        assert!(stats.total_fsyncs <= stats.total_commits);

        // Checkpoint rotates WAL and refreshes GroupCommitter cleanly
        let ckpt_seq = session.checkpoint().await.unwrap();
        assert!(ckpt_seq >= 24);

        // Write VDBS v2 segment and read twice through Engine HybridBlockCache
        let seg_path = dir.join("items.vdbs");
        let count = engine.write_v2_segment("items", &seg_path).unwrap();
        assert_eq!(count, 24);

        let rec1 = engine
            .read_v2_segment_record(&seg_path, "items", "w0_0")
            .unwrap();
        assert!(rec1.is_some());
        let rec2 = engine
            .read_v2_segment_record(&seg_path, "items", "w0_0")
            .unwrap();
        assert_eq!(rec1, rec2);
        assert!(engine.hybrid_cache_stats().hits >= 1);
    }

    // Reopen from Disk and verify all 24 group-committed records survived
    let engine2 = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: Some(GroupCommitConfig::default()),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let session2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let res = session2
        .query("items.aggregate(cnt = count())", Params::new())
        .await
        .unwrap();
    match res {
        QueryOutput::Rows { chunks, .. } => {
            assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(24)));
        }
        _ => panic!("expected rows"),
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn s09_failpoint_unknown_commit_disables_writes_and_si_conflict() {
    let dir = temp_dir("failpoint");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("s09-fp-pass".to_string());

    let engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: Some(GroupCommitConfig::default()),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let session = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    session
        .query("create collection accounts", Params::new())
        .await
        .unwrap();
    session
        .query(
            r#"accounts.insert({"_id": "a1", "bal": 100})"#,
            Params::new(),
        )
        .await
        .unwrap();

    // Snapshot Isolation: concurrent write-write conflict on same key aborts second committer
    let mut tx1 = session.begin().await.unwrap();
    let mut tx2 = session.begin().await.unwrap();
    tx1.query(
        r#"accounts.where(_id == "a1").update({"bal": 150})"#,
        Params::new(),
    )
    .await
    .unwrap();
    tx2.query(
        r#"accounts.where(_id == "a1").update({"bal": 200})"#,
        Params::new(),
    )
    .await
    .unwrap();
    tx1.commit().await.unwrap();
    let conflict = tx2.commit().await.unwrap_err();
    assert_eq!(conflict.code, ErrorCode::Conflict);

    // Inject AfterWalWriteBeforeSync -> UnknownCommit + write_disabled
    engine
        .set_storage_failpoint(Failpoint::AfterWalWriteBeforeSync)
        .unwrap();
    let err = session
        .query(
            r#"accounts.insert({"_id": "a2", "bal": 50})"#,
            Params::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnknownCommit);
    assert!(!engine.is_ready());
    assert!(engine.metrics().write_disabled);

    // Subsequent writes remain blocked
    let blocked = session
        .query(
            r#"accounts.insert({"_id": "a3", "bal": 10})"#,
            Params::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(blocked.code, ErrorCode::StorageError);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn s09_group_commit_post_checkpoint_writes_and_wal_rotation_recovery() {
    let dir = temp_dir("gc_post_ckpt");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("s09-ckpt-pass".to_string());

    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    group_commit: Some(GroupCommitConfig::default()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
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
            .query("create collection orders", Params::new())
            .await
            .unwrap();

        for i in 0..5 {
            let mut p = Params::new();
            p.insert("id".to_string(), Value::String(format!("pre1_{i}")));
            p.insert("n".to_string(), Value::Int(i));
            session
                .query(r#"orders.insert({"_id": $id, "n": $n})"#, p)
                .await
                .unwrap();
        }

        // First checkpoint rotates WAL and preserves sequence continuity.
        let ckpt1 = session.checkpoint().await.unwrap();
        assert!(ckpt1 >= 6);

        // Post-checkpoint writes and DDL must continue seamlessly through refreshed GroupCommitter.
        for i in 0..5 {
            let mut p = Params::new();
            p.insert("id".to_string(), Value::String(format!("post1_{i}")));
            p.insert("n".to_string(), Value::Int(100 + i));
            session
                .query(r#"orders.insert({"_id": $id, "n": $n})"#, p)
                .await
                .unwrap();
        }

        // Second checkpoint + further post-checkpoint writes (including DDL).
        let ckpt2 = session.checkpoint().await.unwrap();
        assert!(ckpt2 > ckpt1);
        session
            .query("create collection audit_items", Params::new())
            .await
            .unwrap();
        session
            .query(
                r#"orders.insert({"_id": "post2_0", "n": 999})"#,
                Params::new(),
            )
            .await
            .unwrap();
        session
            .query(
                r#"audit_items.insert({"_id": "au_1", "ok": true})"#,
                Params::new(),
            )
            .await
            .unwrap();
    }

    // Reopen from Disk and verify all pre-checkpoint, post-ckpt1, and post-ckpt2 writes survived cleanly.
    let engine2 = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: Some(GroupCommitConfig::default()),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let session2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let res = session2
        .query("orders.aggregate(cnt = count())", Params::new())
        .await
        .unwrap();
    match res {
        QueryOutput::Rows { chunks, .. } => {
            assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(11)));
        }
        _ => panic!("expected rows"),
    }

    let res_audit = session2
        .query("audit_items.aggregate(cnt = count())", Params::new())
        .await
        .unwrap();
    match res_audit {
        QueryOutput::Rows { chunks, .. } => {
            assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(1)));
        }
        _ => panic!("expected rows"),
    }

    let _ = fs::remove_dir_all(&dir);
}
