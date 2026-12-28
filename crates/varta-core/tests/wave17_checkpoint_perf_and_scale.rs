//! Wave 17 Program D: Checkpoint Performance & Storage Scalability.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use varta_core::{
    DurabilityMode, Engine, EngineConfig, LifecycleConfig, LivenessConfig, LivenessState,
    QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave17_d_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, lifecycle_config: LifecycleConfig) -> EngineConfig {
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

fn read_rss_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(statm) = fs::read_to_string("/proc/self/statm") {
            if let Some(rss_pages_str) = statm.split_whitespace().nth(1) {
                if let Ok(rss_pages) = rss_pages_str.parse::<u64>() {
                    return rss_pages * 4096;
                }
            }
        }
    }
    0
}

fn percentile_us(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d1_10k_docs_checkpoint_gate_latency_and_scale_profile() {
    let dir = temp_dir("d1_10k_scale");
    let pass = SecretString::new("Wave17PerfScale#2026!".to_string());
    let lifecycle_cfg = LifecycleConfig {
        auto_maintenance: true,
        maintenance_interval_ms: 25,
        gc_min_interval_ms: 50,
        checkpoint_wal_bytes_threshold: 64 * 1024,
        ..LifecycleConfig::default()
    };

    {
        let engine = Engine::open(disk_cfg(dir.clone(), lifecycle_cfg.clone()))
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
            "CREATE TABLE docs (_id TEXT PRIMARY KEY, bucket INT NOT NULL, val INT NOT NULL, payload TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE INDEX idx_docs_bucket ON docs (bucket);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Seed 10,000 persisted documents in managed batches.
        let seed_pad = "s".repeat(64);
        let total_docs = 10_000usize;
        let batch_size = 250usize;
        for batch_start in (0..total_docs).step_by(batch_size) {
            let tx_id = sess.begin_managed().unwrap();
            for i in batch_start..(batch_start + batch_size) {
                let bucket = i % 100;
                sess.query_managed_with_language(
                    tx_id,
                    &format!(
                        "INSERT INTO docs (_id, bucket, val, payload) VALUES ('doc_{i:05}', {bucket}, {i}, '{seed_pad}');"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            }
            sess.commit_managed(tx_id).await.unwrap();
        }

        // Pin an active reader snapshot while concurrent foreground updates and background checkpoints run.
        let reader_tx = sess.begin_managed().unwrap();
        let snap_out = sess
            .query_managed_with_language(
                reader_tx,
                "SELECT COUNT(*) AS cnt FROM docs;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        match snap_out {
            QueryOutput::Rows { chunks, .. } => {
                let rows: Vec<_> = chunks.into_iter().flatten().collect();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].get("cnt"), Some(&Value::Int(10_000)));
            }
            other => panic!("unexpected snapshot query output: {other:?}"),
        }

        let update_pad = "u".repeat(512);
        let workers = 4usize;
        let updates_per_worker = 80usize;

        let workload = async {
            let mut handles = Vec::with_capacity(workers);
            for w in 0..workers {
                let s = sess.clone();
                let pad = update_pad.clone();
                handles.push(tokio::spawn(async move {
                    let mut latencies_us = Vec::with_capacity(updates_per_worker);
                    for step in 1..=updates_per_worker {
                        let doc_idx = w * 100 + step;
                        let new_bucket = (doc_idx + step) % 100;
                        let tx_id = s.begin_managed().unwrap();
                        s.query_managed_with_language(
                            tx_id,
                            &format!(
                                "UPDATE docs SET bucket = {new_bucket}, val = {step}, payload = '{pad}' WHERE _id = 'doc_{doc_idx:05}';"
                            ),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await
                        .unwrap();
                        let t0 = Instant::now();
                        s.commit_managed(tx_id).await.unwrap();
                        latencies_us.push(t0.elapsed().as_micros() as u64);
                    }
                    latencies_us
                }));
            }

            let mut all_latencies = Vec::with_capacity(workers * updates_per_worker);
            for h in handles {
                all_latencies.extend(h.await.unwrap());
            }
            all_latencies
        };

        let mut latencies_us = tokio::time::timeout(Duration::from_secs(60), workload)
            .await
            .expect("concurrent 10k-doc workload timed out");

        // Verify reader snapshot still sees its consistent point-in-time state, then release it.
        let snap_after = sess
            .query_managed_with_language(
                reader_tx,
                "SELECT val FROM docs WHERE _id = 'doc_00001';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        match snap_after {
            QueryOutput::Rows { chunks, .. } => {
                let rows: Vec<_> = chunks.into_iter().flatten().collect();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].get("val"), Some(&Value::Int(1)));
            }
            other => panic!("unexpected snapshot read output: {other:?}"),
        }
        sess.rollback_managed(reader_tx).unwrap();

        // Allow one brief maintenance tick after snapshot release for GC/checkpoint accounting.
        tokio::time::sleep(Duration::from_millis(80)).await;

        latencies_us.sort_unstable();
        let p50_us = percentile_us(&latencies_us, 0.50);
        let p95_us = percentile_us(&latencies_us, 0.95);
        let p99_us = percentile_us(&latencies_us, 0.99);
        let max_us = latencies_us.last().copied().unwrap_or(0);

        let metrics = engine.metrics();
        let liveness = engine.liveness_snapshot(LivenessConfig::default());
        let rss_bytes = read_rss_bytes();

        println!(
            "{{\"test\":\"d1_10k_docs_checkpoint_gate_latency_and_scale_profile\",\"docs\":{total_docs},\"commits\":{},\"commit_p50_us\":{p50_us},\"commit_p95_us\":{p95_us},\"commit_p99_us\":{p99_us},\"commit_max_us\":{max_us},\"checkpoints_completed\":{},\"gc_runs_completed\":{},\"wal_bytes\":{},\"gate_wait_max_us\":{},\"gate_hold_max_us\":{},\"last_gate_hold_us\":{},\"last_checkpoint_epoch_ms\":{},\"liveness_state\":\"{:?}\",\"rss_bytes\":{rss_bytes}}}",
            latencies_us.len(),
            metrics.checkpoints_completed,
            metrics.gc_runs_completed,
            metrics.wal_bytes,
            liveness.gate_wait_max_us,
            liveness.gate_hold_max_us,
            liveness.last_gate_hold_us,
            liveness.last_checkpoint_epoch_ms,
            liveness.state,
        );

        assert!(
            metrics.checkpoints_completed > 0,
            "expected checkpoints_completed > 0, got 0"
        );
        assert_eq!(
            metrics.maintenance_errors,
            0,
            "expected maintenance_errors == 0, got {:?} (last_err={:?})",
            metrics.maintenance_errors,
            engine.last_maintenance_error()
        );
        assert_ne!(
            liveness.state,
            LivenessState::ProgressStalled,
            "liveness state should not be ProgressStalled: {liveness:?}"
        );

        drop(sess);
        engine.shutdown_and_wait().await;
        drop(engine);
    }

    // Encrypted reopen must preserve the exact 10,000 document count.
    let reopened = Engine::open(disk_cfg(dir.clone(), LifecycleConfig::default()))
        .await
        .unwrap();
    reopened.bootstrap_owner("owner", &pass).unwrap();
    let sess = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let out = sess
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM docs;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match out {
        QueryOutput::Rows { chunks, .. } => {
            let rows: Vec<_> = chunks.into_iter().flatten().collect();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get("cnt"), Some(&Value::Int(10_000)));
        }
        other => panic!("unexpected reopen count output: {other:?}"),
    }

    drop(sess);
    drop(reopened);
    let _ = fs::remove_dir_all(&dir);
}
