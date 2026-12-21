//! Wave 16 Program D: Storage Lifecycle, Deadlock Regression, MVCC Safe Reclamation & Negative Control.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave16_lc_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: std::path::PathBuf, lifecycle_config: LifecycleConfig) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(EncryptionKey::from_bytes([0x5au8; 32])),
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        lifecycle_config,
        ..EngineConfig::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d1_concurrent_commits_and_rapid_checkpoints_no_deadlock() {
    let dir = temp_dir("d1_deadlock");
    let cfg = disk_cfg(
        dir.clone(),
        LifecycleConfig {
            auto_maintenance: true,
            maintenance_interval_ms: 10,
            gc_min_interval_ms: 15,
            checkpoint_wal_bytes_threshold: 4 * 1024,
            ..LifecycleConfig::default()
        },
    );
    let engine = Engine::open(cfg).await.unwrap();
    let pass = SecretString::new("Wave16Lifecycle#2026!".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE kv (_id TEXT PRIMARY KEY, val INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for k in ["k0", "k1", "k2", "k3"] {
        sess.query_with_language(
            &format!("INSERT INTO kv (_id, val) VALUES ('{k}', 0);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    // Drive concurrent transactions while background maintenance triggers rapid checkpoints & GC.
    // Timeout guards against the Wave 15 AB-BA lock inversion regression (txn_mgr <-> journal_arc).
    let work = async {
        let mut handles = Vec::new();
        for w in 0..4 {
            let s = sess.clone();
            handles.push(tokio::spawn(async move {
                for i in 1..=75 {
                    let key = format!("k{w}");
                    let tx_id = s.begin_managed().unwrap();
                    s.query_managed_with_language(
                        tx_id,
                        &format!("UPDATE kv SET val = {i} WHERE _id = '{key}';"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    s.commit_managed(tx_id).await.unwrap();
                }
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
    };

    tokio::time::timeout(Duration::from_secs(30), work)
        .await
        .expect("concurrent commit + background checkpoint deadlocked");

    let metrics = engine.metrics();
    assert!(
        metrics.checkpoints_completed > 0,
        "expected background checkpoints to execute, got 0"
    );
    assert!(
        metrics.gc_runs_completed > 0,
        "expected background GC runs to execute, got 0"
    );
    assert_eq!(
        metrics.maintenance_errors,
        0,
        "unexpected background maintenance errors: {:?}",
        engine.last_maintenance_error()
    );
    drop(sess);
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn d2_mvcc_safe_reclamation_respects_active_snapshot_and_temporal_boundary() {
    let dir = temp_dir("d2_mvcc");
    let cfg = disk_cfg(
        dir.clone(),
        LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
    );
    let engine = Engine::open(cfg).await.unwrap();
    let pass = SecretString::new("Wave16Mvcc#2026!".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE items (_id TEXT PRIMARY KEY, v INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO items (_id, v) VALUES ('r1', 1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Pin an active snapshot at v=1.
    let pinned_snap = sess.begin_managed().unwrap();
    let snap_seq = engine.metrics().latest_commit_seq;

    for v in 2..=25 {
        sess.query_with_language(
            &format!("UPDATE items SET v = {v} WHERE _id = 'r1';"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    // While pinned_snap is open, GC must NOT reclaim the version visible to pinned_snap.
    let _ = engine.gc_versions().unwrap();
    let out = sess
        .query_managed_with_language(
            pinned_snap,
            "SELECT v FROM items WHERE _id = 'r1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match out {
        QueryOutput::Rows { chunks, .. } => {
            let rows: Vec<_> = chunks.into_iter().flatten().collect();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get("v"), Some(&Value::Int(1)));
        }
        other => panic!("unexpected output: {other:?}"),
    }

    // Release snapshot, then run GC: superseded versions below latest should be reclaimed.
    sess.rollback_managed(pinned_snap).unwrap();
    let reclaimed_after = engine.gc_versions().unwrap();
    assert!(
        reclaimed_after > 0,
        "expected superseded MVCC versions to be reclaimed after snapshot release"
    );

    // Temporal read at reclaimed sequence must return an explicit reclaimed/expired error.
    let err = sess
        .query_with_language(
            &format!("SELECT v FROM items AS OF SYSTEM TIME {snap_seq} WHERE _id = 'r1';"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    let msg = err.to_string().to_lowercase();
    assert!(
        msg.contains("reclaimed") || msg.contains("expired") || msg.contains("history"),
        "expected explicit temporal reclamation error, got: {err}"
    );
    drop(sess);
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d4_lifecycle_disabled_vs_enabled_negative_control() {
    async fn run_workload(lifecycle_config: LifecycleConfig) -> (u64, u64, u64) {
        let dir = temp_dir("d4_ctrl");
        let engine = Engine::open(disk_cfg(dir.clone(), lifecycle_config))
            .await
            .unwrap();
        let pass = SecretString::new("Wave16Ctrl#2026!".to_string());
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        sess.query_with_language(
            "CREATE TABLE ctr (_id TEXT PRIMARY KEY, val INT NOT NULL, pad TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO ctr (_id, val, pad) VALUES ('c1', 0, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for i in 1..=200 {
            sess.query_with_language(
                &format!("UPDATE ctr SET val = {i} WHERE _id = 'c1';"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            if i % 50 == 0 {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
        let m = engine.metrics();
        drop(sess);
        drop(engine);
        let _ = fs::remove_dir_all(&dir);
        (
            m.wal_bytes,
            m.checkpoints_completed,
            m.gc_versions_reclaimed,
        )
    }

    let (disabled_wal, disabled_ckpts, disabled_gc) = run_workload(LifecycleConfig {
        auto_maintenance: false,
        ..LifecycleConfig::default()
    })
    .await;
    let (enabled_wal, enabled_ckpts, enabled_gc) = run_workload(LifecycleConfig {
        auto_maintenance: true,
        maintenance_interval_ms: 10,
        gc_min_interval_ms: 15,
        checkpoint_wal_bytes_threshold: 8 * 1024,
        ..LifecycleConfig::default()
    })
    .await;

    assert_eq!(disabled_ckpts, 0);
    assert_eq!(disabled_gc, 0);
    assert!(
        enabled_ckpts > 0,
        "enabled lifecycle must perform checkpoints"
    );
    assert!(
        enabled_gc > 0,
        "enabled lifecycle must reclaim superseded MVCC versions"
    );
    assert!(
        enabled_wal < disabled_wal,
        "expected enabled WAL ({enabled_wal}) < disabled negative-control WAL ({disabled_wal})"
    );
}
