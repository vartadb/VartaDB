//! Sustained full-engine MVCC GC soak (`OD-115`).
#![allow(clippy::unwrap_used, clippy::panic)]
//!
//! Runs concurrent SQL writers, active snapshot readers, and background `Engine::gc_versions()`
//! on `DurabilityMode::Disk` with AEAD encryption, tracking the eligible-version denominator,
//! active snapshot protection, bounded version accumulation, and post-soak checkpoint recovery.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;

#[tokio::main]
async fn main() {
    let soak_secs: u64 = std::env::var("VARTA_GC_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);

    let root = std::env::temp_dir().join(format!(
        "varta_od115_gc_soak_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let data_dir = root.join("data");
    let key = EncryptionKey::from_bytes([0x6b; 32]);
    let pass = SecretString::new("OwnerPass123!".to_string());

    let (eligible_denominator, total_reclaimed, total_errors, elapsed, readers_done) = {
        let engine = Arc::new(
            Engine::open(EngineConfig {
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
            .unwrap(),
        );
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        sess.query_with_language(
            "CREATE TABLE gc_soak_acct (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for id in 0..16i64 {
            sess.query_with_language(
                &format!("INSERT INTO gc_soak_acct (id, bal) VALUES ({id}, 0);"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }

        let started = Instant::now();
        let target = Duration::from_secs(soak_secs);
        let stop = Arc::new(AtomicBool::new(false));
        let committed_updates = Arc::new(AtomicU64::new(0));
        let errors = Arc::new(AtomicU64::new(0));
        let reclaimed = Arc::new(AtomicU64::new(0));
        let reader_txns = Arc::new(AtomicU64::new(0));

        let mut handles = Vec::new();
        for w in 0..4i64 {
            let eng = Arc::clone(&engine);
            let p = pass.clone();
            let stp = Arc::clone(&stop);
            let ops_c = Arc::clone(&committed_updates);
            let err_c = Arc::clone(&errors);
            handles.push(tokio::spawn(async move {
                let s = eng
                    .authenticate(Credentials {
                        username: "owner".to_string(),
                        password: p,
                    })
                    .await
                    .unwrap();
                let mut val = 0i64;
                while !stp.load(Ordering::Relaxed) && started.elapsed() < target {
                    val += 1;
                    let id = w * 4 + (val % 4);
                    match s
                        .query_with_language(
                            &format!("UPDATE gc_soak_acct SET bal = {val} WHERE id = {id};"),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await
                    {
                        Ok(_) => {
                            ops_c.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(_) => {
                            err_c.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }));
        }

        let eng_r = Arc::clone(&engine);
        let p_r = pass.clone();
        let stp_r = Arc::clone(&stop);
        let r_c = Arc::clone(&reader_txns);
        handles.push(tokio::spawn(async move {
            let s = eng_r
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: p_r,
                })
                .await
                .unwrap();
            while !stp_r.load(Ordering::Relaxed) && started.elapsed() < target {
                let mut tx = s.begin().await.unwrap();
                let _ = tx
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM gc_soak_acct;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                tx.rollback();
                r_c.fetch_add(1, Ordering::Relaxed);
            }
        }));

        let eng_gc = Arc::clone(&engine);
        let stp_gc = Arc::clone(&stop);
        let rec_c = Arc::clone(&reclaimed);
        handles.push(tokio::spawn(async move {
            while !stp_gc.load(Ordering::Relaxed) && started.elapsed() < target {
                let n = eng_gc.gc_versions().unwrap() as u64;
                rec_c.fetch_add(n, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }));

        for h in handles {
            h.await.unwrap();
        }
        stop.store(true, Ordering::Relaxed);

        // Final quiescent GC with zero active readers: all superseded versions are now eligible
        let final_gc = engine.gc_versions().unwrap() as u64;
        let total_reclaimed = reclaimed.load(Ordering::Relaxed) + final_gc;
        let eligible_denominator = committed_updates.load(Ordering::Relaxed);
        let total_errors = errors.load(Ordering::Relaxed);
        let elapsed = started.elapsed().as_secs_f64();

        assert_eq!(total_errors, 0, "expected 0 errors during GC soak");
        assert_eq!(
            total_reclaimed, eligible_denominator,
            "reclaimed ({total_reclaimed}) must match eligible superseded versions ({eligible_denominator})"
        );

        sess.checkpoint().await.unwrap();
        engine.shutdown();
        drop(sess);
        drop(engine);
        (
            eligible_denominator,
            total_reclaimed,
            total_errors,
            elapsed,
            reader_txns.load(Ordering::Relaxed),
        )
    };

    let reopened = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    reopened.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let res = sess2
        .query_with_language(
            "SELECT COUNT(*) AS c FROM gc_soak_acct;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let QueryOutput::Rows { chunks, .. } = res else {
        panic!("expected rows from COUNT(*)");
    };
    let rows: Vec<_> = chunks.into_iter().flatten().collect();
    let cnt = rows[0].get("c").unwrap().clone();
    assert_eq!(cnt, varta_types::Value::Int(16));
    reopened.shutdown();

    println!(
        "{}",
        serde_json::json!({
            "od115_gc_soak": "PASS",
            "elapsed_secs": (elapsed * 100.0).round() / 100.0,
            "committed_updates_eligible_denominator": eligible_denominator,
            "reclaimed_versions": total_reclaimed,
            "reclamation_ratio": if eligible_denominator > 0 { total_reclaimed as f64 / eligible_denominator as f64 } else { 1.0 },
            "ops_per_sec": (eligible_denominator as f64 / elapsed * 10.0).round() / 10.0,
            "snapshot_reader_txns": readers_done,
            "errors": total_errors,
            "post_soak_recovery_rows": 16
        })
    );

    let _ = std::fs::remove_dir_all(&root);
}
