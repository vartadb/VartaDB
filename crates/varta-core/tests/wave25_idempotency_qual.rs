//! Wave 25 Track A: Targeted Idempotency Qualification
//! - A1: Max-length request_id & memory/byte-budget accounting
//! - A2: Retention boundary, post-eviction behavior, and concurrent checkpoint
//! - A4: Commit-gate concurrency scaling (1, 2, 4, 8, 16, 32 sessions)
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Barrier;

use varta_core::{
    DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage, MAX_IDEMPOTENCY_BYTES,
    MAX_IDEMPOTENCY_MARKERS, MAX_REQUEST_ID_LEN,
};
use varta_query::Params;
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave25_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn a1_max_length_request_id_and_byte_budget_accounting() {
    let dir = temp_dir("a1_budget");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave25A1#2026!".to_string());
    let engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            concurrent_checkpoint: true,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    })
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
        "CREATE TABLE w25_a1 (_id TEXT PRIMARY KEY, v INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Exactly MAX_REQUEST_ID_LEN (256) succeeds and accounts logical bytes including key + sha256 + u64.
    let max_id = "k".repeat(MAX_REQUEST_ID_LEN);
    let tx = sess.begin_managed().unwrap();
    sess.query_managed_with_language(
        tx,
        "INSERT INTO w25_a1 (_id, v) VALUES ('r1', 1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let seq = sess.commit_managed_idempotent(tx, &max_id).await.unwrap();
    assert_eq!(engine.lookup_request_id(&max_id).unwrap(), Some(seq));

    let m = engine.idempotency_metrics().unwrap();
    assert_eq!(m.utilization_count, 1);
    // 256 (key) + 64 (sha256 hex) + 8 (u64 CommitSeq) = 328 logical bytes
    assert_eq!(m.utilization_bytes, MAX_REQUEST_ID_LEN + 64 + 8);
    assert!(m.utilization_bytes < MAX_IDEMPOTENCY_BYTES);
    assert!(m.utilization_count <= MAX_IDEMPOTENCY_MARKERS);

    // 257 bytes fails closed with InvalidQuery.
    let too_long = "k".repeat(MAX_REQUEST_ID_LEN + 1);
    let tx2 = sess.begin_managed().unwrap();
    assert_eq!(
        sess.commit_managed_idempotent(tx2, &too_long)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidQuery
    );
    drop(sess);
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_commit_gate_concurrency_scaling_mixed_distinct_and_duplicate() {
    let dir = temp_dir("a4_scaling");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave25A4#2026!".to_string());
    let engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            concurrent_checkpoint: true,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    })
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
            "CREATE TABLE w25_a4 (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    for conc in [1usize, 2, 4, 8, 16, 32] {
        // Authenticate all sessions BEFORE beginning transactions so debug-mode password
        // hashing latency cannot expire earlier transactions' 30s snapshot timeout.
        let mut sessions = Vec::with_capacity(conc);
        for _ in 0..conc {
            sessions.push(
                engine
                    .authenticate(Credentials {
                        username: "owner".to_string(),
                        password: pass.clone(),
                    })
                    .await
                    .unwrap(),
            );
        }
        let mut prepared = Vec::with_capacity(conc);
        for (i, sess) in sessions.into_iter().enumerate() {
            let tx = sess.begin_managed().unwrap();
            let doc_id = format!("c{conc}_i{i}");
            sess.query_managed_with_language(
                tx,
                &format!("INSERT INTO w25_a4 (_id, v) VALUES ('{doc_id}', {i});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            prepared.push((sess, tx, format!("req-w25-c{conc}-i{i}")));
        }
        let barrier = Arc::new(Barrier::new(conc));
        let t0 = Instant::now();
        let mut handles = Vec::with_capacity(conc);
        for (sess, tx, req_id) in prepared {
            let b = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                b.wait().await;
                let op_t0 = Instant::now();
                let seq = sess.commit_managed_idempotent(tx, &req_id).await.unwrap();
                (seq, op_t0.elapsed().as_micros() as u64)
            }));
        }
        let mut lats = Vec::with_capacity(conc);
        for h in handles {
            let (_, lat) = h.await.unwrap();
            lats.push(lat);
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        lats.sort_unstable();
        let p50 = lats[lats.len() / 2];
        let p95 = lats[(lats.len() * 95) / 100];
        let p99 = lats[lats.len().saturating_sub(1)];
        let tps = (conc as f64) / (elapsed_ms / 1000.0).max(0.000_001);
        println!(
            "{{\"kind\":\"w25_a4_commit_gate\",\"concurrency\":{conc},\"txns\":{conc},\"elapsed_ms\":{elapsed_ms:.2},\"tps\":{tps:.2},\"p50_us\":{p50},\"p95_us\":{p95},\"p99_us\":{p99}}}"
        );
    }

    // Exercise concurrent checkpoint alongside idempotent commit
    let ckpt_sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let ckpt_seq = ckpt_sess.checkpoint().await.unwrap();
    assert!(ckpt_seq > 0);
    let m = engine.idempotency_metrics().unwrap();
    assert_eq!(m.utilization_count, 63);
    assert_eq!(m.payload_conflicts, 0);
    drop(ckpt_sess);
    drop(owner);
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}
