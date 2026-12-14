//! OD-122: Sustained full-engine qualification workload (concurrent snapshot readers,
//! concurrent writers, MVCC GC, durable audit logging, multiple CDC consumers with lag &
//! reconnect, RSS time-series, and post-soak checkpoint + recovery).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use varta_core::{
    CdcBackpressurePolicy, CdcConfig, CdcDurabilityMode, DurabilityMode, Engine, EngineConfig,
    QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AuditConfig, AuditDurabilityMode, AuditSyncPolicy, Credentials, EncryptionKey, SecretString,
};
use varta_storage::DiskConfig;

fn sample_rss_kib() -> u64 {
    let pid = std::process::id().to_string();
    let Ok(out) = Command::new("ps").args(["-o", "rss=", "-p", &pid]).output() else {
        return 0;
    };
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .unwrap_or(0)
}

#[tokio::main]
async fn main() {
    let soak_secs: u64 = std::env::var("VARTA_OD122_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3600);

    let root = std::env::temp_dir().join(format!(
        "varta_od122_soak_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let data_dir = root.join("data");
    let key = EncryptionKey::from_bytes([0x6d; 32]);
    let pass = SecretString::new("OwnerPass123!".to_string());

    let (
        elapsed,
        committed_updates,
        reclaimed,
        errors,
        reader_txns,
        rss_series,
        audit_stats,
        cdc_stats,
        c1_offset,
        c2_offset,
    ) = {
        let engine = Arc::new(
            Engine::open(EngineConfig {
                durability: DurabilityMode::Disk {
                    data_dir: data_dir.clone(),
                    disk_config: DiskConfig {
                        encryption_key: Some(key.clone()),
                        ..DiskConfig::default()
                    },
                },
                audit_config: Some(AuditConfig {
                    max_in_memory_entries: 4_096,
                    max_in_memory_bytes: 8 * 1024 * 1024,
                    durability: AuditDurabilityMode::DurableSegments,
                    segment_dir: Some(data_dir.join("audit")),
                    encryption_key: Some(key.clone()),
                    max_segment_bytes: 4 * 1024 * 1024,
                    max_retained_segments: 32,
                    sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
                }),
                cdc_config: Some(CdcConfig {
                    max_memory_events: 4_096,
                    max_memory_bytes: 8 * 1024 * 1024,
                    durability: CdcDurabilityMode::DurableSegments,
                    segment_dir: Some(data_dir.join("cdc")),
                    encryption_key: Some(key.clone()),
                    max_segment_bytes: 4 * 1024 * 1024,
                    max_retained_segments: 32,
                    max_consumer_lag_events: None,
                    backpressure: CdcBackpressurePolicy::EvictWithGap,
                }),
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
            "CREATE TABLE od122_acct (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for id in 0..32i64 {
            sess.query_with_language(
                &format!("INSERT INTO od122_acct (id, bal) VALUES ({id}, 0);"),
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
        let mut rss_series = Vec::new();
        rss_series.push((0u64, sample_rss_kib()));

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
                    let id = w * 8 + (val % 8);
                    match s
                        .query_with_language(
                            &format!("UPDATE od122_acct SET bal = {val} WHERE id = {id};"),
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

        // Snapshot reader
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
                        "SELECT COUNT(*) AS c FROM od122_acct;",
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

        // MVCC GC task
        let eng_gc = Arc::clone(&engine);
        let stp_gc = Arc::clone(&stop);
        let rec_c = Arc::clone(&reclaimed);
        handles.push(tokio::spawn(async move {
            while !stp_gc.load(Ordering::Relaxed) && started.elapsed() < target {
                let n = eng_gc.gc_versions().unwrap() as u64;
                rec_c.fetch_add(n, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }));

        // Two CDC consumers (c1 active, c2 lagging + reconnecting)
        let eng_c1 = Arc::clone(&engine);
        let p_c1 = pass.clone();
        let stp_c1 = Arc::clone(&stop);
        handles.push(tokio::spawn(async move {
            let s = eng_c1
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: p_c1,
                })
                .await
                .unwrap();
            let mut off = 0u64;
            while !stp_c1.load(Ordering::Relaxed) && started.elapsed() < target {
                if let Ok(poll) = s.cdc_poll(off, 256) {
                    if let Some(last) = poll.events.last() {
                        off = last.seq;
                        let _ = s.cdc_commit_offset("c1_fast", off);
                    }
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }));

        let eng_c2 = Arc::clone(&engine);
        let p_c2 = pass.clone();
        let stp_c2 = Arc::clone(&stop);
        handles.push(tokio::spawn(async move {
            let mut off = 0u64;
            while !stp_c2.load(Ordering::Relaxed) && started.elapsed() < target {
                let s = eng_c2
                    .authenticate(Credentials {
                        username: "owner".to_string(),
                        password: p_c2.clone(),
                    })
                    .await
                    .unwrap();
                if let Ok(Some(saved)) = s.cdc_get_offset("c2_lag_reconnect") {
                    off = saved;
                }
                if let Ok(poll) = s.cdc_poll(off, 128) {
                    if let Some(last) = poll.events.last() {
                        off = last.seq;
                        let _ = s.cdc_commit_offset("c2_lag_reconnect", off);
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }));

        // RSS sampler every 60s
        let mut next_sample = Duration::from_secs(60);
        while started.elapsed() < target {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if started.elapsed() >= next_sample {
                let r = sample_rss_kib();
                let secs = started.elapsed().as_secs();
                rss_series.push((secs, r));
                eprintln!(
                    "OD122_WINDOW t={secs}s rss_kib={r} ops={} reclaimed={}",
                    committed_updates.load(Ordering::Relaxed),
                    reclaimed.load(Ordering::Relaxed)
                );
                next_sample += Duration::from_secs(60);
            }
        }
        stop.store(true, Ordering::Relaxed);
        for h in handles {
            h.await.unwrap();
        }

        let final_gc = engine.gc_versions().unwrap() as u64;
        let total_reclaimed = reclaimed.load(Ordering::Relaxed) + final_gc;
        let eligible_denominator = committed_updates.load(Ordering::Relaxed);
        let total_errors = errors.load(Ordering::Relaxed);
        let elapsed = started.elapsed().as_secs_f64();
        rss_series.push((elapsed.round() as u64, sample_rss_kib()));

        assert_eq!(total_errors, 0);
        assert_eq!(total_reclaimed, eligible_denominator);

        engine.flush_streams().unwrap();
        let post_sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        post_sess.checkpoint().await.unwrap();
        let a_stats = engine.audit_stats().unwrap();
        let c_stats = engine.cdc_stats().unwrap();
        let c1_off = post_sess.cdc_get_offset("c1_fast").unwrap().unwrap_or(0);
        let c2_off = post_sess
            .cdc_get_offset("c2_lag_reconnect")
            .unwrap()
            .unwrap_or(0);

        engine.shutdown();
        drop(post_sess);
        drop(sess);
        drop(engine);
        (
            elapsed,
            eligible_denominator,
            total_reclaimed,
            total_errors,
            reader_txns.load(Ordering::Relaxed),
            rss_series,
            a_stats,
            c_stats,
            c1_off,
            c2_off,
        )
    };

    let rec_start = Instant::now();
    let reopened = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key.clone()),
                ..DiskConfig::default()
            },
        },
        audit_config: Some(AuditConfig {
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(data_dir.join("audit")),
            encryption_key: Some(key.clone()),
            ..AuditConfig::default()
        }),
        cdc_config: Some(CdcConfig {
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(data_dir.join("cdc")),
            encryption_key: Some(key),
            ..CdcConfig::default()
        }),
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    let recovery_ms = rec_start.elapsed().as_millis();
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
            "SELECT COUNT(*) AS c FROM od122_acct;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let QueryOutput::Rows { chunks, .. } = res else {
        panic!("expected rows");
    };
    let rows: Vec<_> = chunks.into_iter().flatten().collect();
    assert_eq!(rows[0].get("c").unwrap(), &varta_types::Value::Int(32));
    assert!(reopened.verify_durable_audit_chain().is_ok());
    reopened.shutdown();

    println!(
        "{}",
        serde_json::json!({
            "od122_soak": "PASS",
            "elapsed_secs": (elapsed * 100.0).round() / 100.0,
            "committed_updates": committed_updates,
            "reclaimed_versions": reclaimed,
            "reclamation_ratio": if committed_updates > 0 { reclaimed as f64 / committed_updates as f64 } else { 1.0 },
            "ops_per_sec": (committed_updates as f64 / elapsed * 10.0).round() / 10.0,
            "snapshot_reader_txns": reader_txns,
            "errors": errors,
            "recovery_ms": recovery_ms,
            "rss_kib_series": rss_series,
            "audit_stats": audit_stats,
            "cdc_queue_events": cdc_stats.queue_events,
            "cdc_queue_bytes": cdc_stats.queue_bytes,
            "cdc_durable_bytes": cdc_stats.durable_bytes_on_disk,
            "cdc_c1_offset": c1_offset,
            "cdc_c2_offset": c2_offset,
        })
    );

    let _ = std::fs::remove_dir_all(&root);
}
