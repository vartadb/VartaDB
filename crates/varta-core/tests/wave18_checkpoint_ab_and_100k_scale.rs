//! Wave 18 Program A4 + C2: Concurrent vs Exclusive Checkpoint A/B & 100k Unique Docs Qualification.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use varta_core::{
    DurabilityMode, Engine, EngineConfig, LifecycleConfig, LivenessConfig, QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave18_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, lifecycle_config: LifecycleConfig) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        lifecycle_config,
        ..EngineConfig::default()
    }
}

async fn run_ab_profile(concurrent_checkpoint: bool) -> (u64, u64, u64, u64, u64) {
    let dir = temp_dir(if concurrent_checkpoint {
        "ab_conc"
    } else {
        "ab_excl"
    });
    let pass = SecretString::new("Wave18AB#2026!".to_string());
    let key = EncryptionKey::from_bytes([0x4bu8; 32]);
    let lifecycle_cfg = LifecycleConfig {
        auto_maintenance: true,
        maintenance_interval_ms: 25,
        gc_min_interval_ms: 50,
        checkpoint_wal_bytes_threshold: 64 * 1024,
        concurrent_checkpoint,
    };

    let engine = Engine::open(disk_cfg(dir.clone(), key, lifecycle_cfg))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE docs (_id TEXT PRIMARY KEY, bucket INT NOT NULL, val INT NOT NULL, payload TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE INDEX idx_ab_bucket ON docs (bucket);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    for batch in 0..40usize {
        let tx_id = sess.begin_managed().unwrap();
        for j in 0..250usize {
            let id = batch * 250 + j;
            sess.query_managed_with_language(
                tx_id,
                &format!(
                    "INSERT INTO docs (_id, bucket, val, payload) VALUES ('d_{id:05}', {}, {id}, 'wave18_ab_payload_0123456789abcdef');",
                    id % 16
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        sess.commit_managed(tx_id).await.unwrap();
    }

    let mut handles = Vec::new();
    for w in 0..4usize {
        let s = sess.clone();
        handles.push(tokio::spawn(async move {
            let mut lats = Vec::with_capacity(80);
            for i in 0..80usize {
                let id = w * 250 + i;
                let t0 = Instant::now();
                let tx_id = s.begin_managed().unwrap();
                s.query_managed_with_language(
                    tx_id,
                    &format!(
                        "UPDATE docs SET val = {} WHERE _id = 'd_{id:05}';",
                        id + 10_000
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                s.commit_managed(tx_id).await.unwrap();
                lats.push(t0.elapsed().as_micros() as u64);
            }
            lats
        }));
    }

    let mut all_lats = Vec::with_capacity(320);
    for h in handles {
        all_lats.extend(h.await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    all_lats.sort_unstable();
    let p50 = all_lats[all_lats.len() / 2];
    let p99 = all_lats[(all_lats.len() * 99) / 100];
    let live = engine.liveness_snapshot(LivenessConfig::default());
    let ckpts = engine.metrics().checkpoints_completed;
    drop(sess);
    engine.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&dir);
    (
        p50,
        p99,
        live.gate_hold_max_us,
        live.gate_wait_max_us,
        ckpts,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_concurrent_vs_exclusive_checkpoint_ab_comparison() {
    let (excl_p50, excl_p99, excl_hold, excl_wait, excl_ckpts) = run_ab_profile(false).await;
    let (conc_p50, conc_p99, conc_hold, conc_wait, conc_ckpts) = run_ab_profile(true).await;
    println!(
        "{{\"test\":\"a4_ab\",\"exclusive\":{{\"p50_us\":{excl_p50},\"p99_us\":{excl_p99},\"gate_hold_max_us\":{excl_hold},\"gate_wait_max_us\":{excl_wait},\"ckpts\":{excl_ckpts}}},\"concurrent\":{{\"p50_us\":{conc_p50},\"p99_us\":{conc_p99},\"gate_hold_max_us\":{conc_hold},\"gate_wait_max_us\":{conc_wait},\"ckpts\":{conc_ckpts}}}}}"
    );
    assert!(excl_ckpts > 0 && conc_ckpts > 0);
    assert!(
        conc_hold < excl_hold,
        "concurrent gate_hold_max_us ({conc_hold}) must be < exclusive ({excl_hold})"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c2_100k_unique_persisted_documents_scale_and_encrypted_reopen() {
    let dir = temp_dir("c2_100k_unique");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave18Scale100k#2026!".to_string());
    let lifecycle_cfg = LifecycleConfig {
        auto_maintenance: true,
        maintenance_interval_ms: 50,
        gc_min_interval_ms: 100,
        checkpoint_wal_bytes_threshold: 4 * 1024 * 1024,
        concurrent_checkpoint: true,
    };

    let t0 = Instant::now();
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), lifecycle_cfg.clone()))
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
            "CREATE TABLE scale100k (_id TEXT PRIMARY KEY, bucket INT NOT NULL, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE INDEX idx_s100k_bucket ON scale100k (bucket);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // 100 batches x 1,000 unique documents = 100,000 unique persisted documents.
        for batch in 0..100i64 {
            let tx_id = sess.begin_managed().unwrap();
            for j in 0..1000i64 {
                let id = batch * 1000 + j;
                sess.query_managed_with_language(
                    tx_id,
                    &format!(
                        "INSERT INTO scale100k (_id, bucket, val) VALUES ('u_{id:06}', {}, {id});",
                        id % 100
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            }
            sess.commit_managed(tx_id).await.unwrap();
        }
        sess.checkpoint().await.unwrap();
        drop(sess);
        engine.shutdown_and_wait().await;
    }

    // Encrypted fresh reopen + count + secondary index verification.
    let engine2 = Engine::open(disk_cfg(dir.clone(), key, lifecycle_cfg))
        .await
        .unwrap();
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let count_out = sess2
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM scale100k;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let cnt = match count_out {
        QueryOutput::Rows { chunks, .. } => match chunks[0][0].get("cnt") {
            Some(Value::Int(v)) => *v,
            other => panic!("unexpected cnt: {other:?}"),
        },
        other => panic!("unexpected out: {other:?}"),
    };
    assert_eq!(cnt, 100_000, "expected 100,000 unique persisted documents");

    let idx_out = sess2
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM scale100k WHERE bucket = 42;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let idx_cnt = match idx_out {
        QueryOutput::Rows { chunks, .. } => match chunks[0][0].get("cnt") {
            Some(Value::Int(v)) => *v,
            other => panic!("unexpected cnt: {other:?}"),
        },
        other => panic!("unexpected out: {other:?}"),
    };
    assert_eq!(idx_cnt, 1_000, "expected 1,000 rows in bucket 42");
    println!(
        "{{\"test\":\"c2_100k_unique\",\"unique_docs\":{cnt},\"bucket_42_docs\":{idx_cnt},\"elapsed_s\":{:.2}}}",
        t0.elapsed().as_secs_f64()
    );

    drop(sess2);
    engine2.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&dir);
}
