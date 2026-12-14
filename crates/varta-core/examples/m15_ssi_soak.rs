//! Full 60-Minute Serializable Snapshot Isolation (SSI) Sustained Soak & Recovery (`M15-H`, Section 5).
#![allow(clippy::unwrap_used)]

use serde_json::json;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use varta_core::{
    CdcBackpressurePolicy, CdcConfig, CdcDurabilityMode, DurabilityMode, Engine, EngineConfig,
    IsolationLevel, QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AuditConfig, AuditDurabilityMode, AuditSyncPolicy, Credentials, EncryptionKey, SecretString,
};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, Value};

fn sample_rss_kib() -> u64 {
    #[cfg(target_os = "linux")]
    if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
        for line in s.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(num) = rest.split_whitespace().next() {
                    if let Ok(v) = num.parse::<u64>() {
                        return v;
                    }
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
        {
            if let Ok(s) = String::from_utf8(out.stdout) {
                if let Ok(v) = s.trim().parse::<u64>() {
                    return v;
                }
            }
        }
    }
    0
}

#[tokio::main]
async fn main() {
    let soak_secs: u64 = std::env::var("VARTA_M15_SOAK_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3600);
    let data_dir = std::env::temp_dir().join(format!("m15_ssi_soak_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data_dir);
    std::fs::create_dir_all(&data_dir).unwrap();

    let key = EncryptionKey::from_bytes([0x63; 32]);
    let pass = SecretString::new("M15SoakPass#2026!");

    let cfg = |k: EncryptionKey| EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(k.clone()),
                ..DiskConfig::default()
            },
        },
        audit_config: Some(AuditConfig {
            max_in_memory_entries: 4_096,
            max_in_memory_bytes: 8 * 1024 * 1024,
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(data_dir.join("audit")),
            encryption_key: Some(k.clone()),
            max_segment_bytes: 4 * 1024 * 1024,
            max_retained_segments: 32,
            sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
        }),
        cdc_config: Some(CdcConfig {
            max_memory_events: 4_096,
            max_memory_bytes: 8 * 1024 * 1024,
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(data_dir.join("cdc")),
            encryption_key: Some(k),
            max_segment_bytes: 4 * 1024 * 1024,
            max_retained_segments: 32,
            max_consumer_lag_events: None,
            backpressure: CdcBackpressurePolicy::EvictWithGap,
        }),
        ..EngineConfig::default()
    };

    let (
        elapsed,
        committed_txns,
        aborts_40001,
        retries_ok,
        unexpected_errors,
        reclaimed_versions,
        rss_series,
        a_stats,
        c_stats,
        ssi_stats,
        c1_offset,
        c2_offset,
    ) = {
        let engine = Arc::new(Engine::open(cfg(key.clone())).await.unwrap());
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        sess.query_with_language(
            "CREATE TABLE m15_acct (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for id in 0..32i64 {
            sess.query_with_language(
                &format!("INSERT INTO m15_acct (id, bal) VALUES ({id}, 100);"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }

        let stop = Arc::new(AtomicBool::new(false));
        let committed_txns = Arc::new(AtomicU64::new(0));
        let aborts_40001 = Arc::new(AtomicU64::new(0));
        let retries_ok = Arc::new(AtomicU64::new(0));
        let unexpected_errors = Arc::new(AtomicU64::new(0));
        let reclaimed = Arc::new(AtomicU64::new(0));

        let mut handles = Vec::new();
        // 4 concurrent Serializable writers doing invariant-preserving transfers + predicate scans
        for w in 0..4u64 {
            let eng = Arc::clone(&engine);
            let p = pass.clone();
            let stop_c = Arc::clone(&stop);
            let comm_c = Arc::clone(&committed_txns);
            let ab_c = Arc::clone(&aborts_40001);
            let ret_c = Arc::clone(&retries_ok);
            let err_c = Arc::clone(&unexpected_errors);
            handles.push(tokio::spawn(async move {
                let mut s = eng
                    .authenticate(Credentials {
                        username: "owner".to_string(),
                        password: p,
                    })
                    .await
                    .unwrap();
                let mut next_reauth = Instant::now() + Duration::from_secs(1800);
                let mut step = 0u64;
                while !stop_c.load(Ordering::Relaxed) {
                    if Instant::now() >= next_reauth {
                        s = eng
                            .authenticate(Credentials {
                                username: "owner".to_string(),
                                password: SecretString::new("M15SoakPass#2026!"),
                            })
                            .await
                            .unwrap();
                        next_reauth = Instant::now() + Duration::from_secs(1800);
                    }
                    step += 1;
                    let src = ((w * 7 + step) % 32) as i64;
                    let dst = ((w * 7 + step + 1) % 32) as i64;
                    let mut attempts = 0u32;
                    loop {
                        attempts += 1;
                        let mut tx =
                            match s.begin_with_isolation(IsolationLevel::Serializable).await {
                                Ok(t) => t,
                                Err(_) => {
                                    err_c.fetch_add(1, Ordering::Relaxed);
                                    break;
                                }
                            };
                        if step.is_multiple_of(10) {
                            let _ = tx
                                .query_with_language(
                                    "SELECT COUNT(*) FROM m15_acct WHERE bal >= 0;",
                                    Params::new(),
                                    QueryLanguage::Sql,
                                )
                                .await;
                        }
                        let r1 = tx
                            .query_with_language(
                                &format!("SELECT bal FROM m15_acct WHERE id = {src};"),
                                Params::new(),
                                QueryLanguage::Sql,
                            )
                            .await;
                        let r2 = tx
                            .query_with_language(
                                &format!("SELECT bal FROM m15_acct WHERE id = {dst};"),
                                Params::new(),
                                QueryLanguage::Sql,
                            )
                            .await;
                        let (
                            Ok(QueryOutput::Rows { chunks: c1, .. }),
                            Ok(QueryOutput::Rows { chunks: c2, .. }),
                        ) = (r1, r2)
                        else {
                            err_c.fetch_add(1, Ordering::Relaxed);
                            break;
                        };
                        let Some(Value::Int(b1)) = c1
                            .into_iter()
                            .flatten()
                            .next()
                            .and_then(|r| r.get("bal").cloned())
                        else {
                            err_c.fetch_add(1, Ordering::Relaxed);
                            break;
                        };
                        let Some(Value::Int(b2)) = c2
                            .into_iter()
                            .flatten()
                            .next()
                            .and_then(|r| r.get("bal").cloned())
                        else {
                            err_c.fetch_add(1, Ordering::Relaxed);
                            break;
                        };
                        if tx
                            .query_with_language(
                                &format!("UPDATE m15_acct SET bal = {} WHERE id = {src};", b1 - 1),
                                Params::new(),
                                QueryLanguage::Sql,
                            )
                            .await
                            .is_err()
                            || tx
                                .query_with_language(
                                    &format!(
                                        "UPDATE m15_acct SET bal = {} WHERE id = {dst};",
                                        b2 + 1
                                    ),
                                    Params::new(),
                                    QueryLanguage::Sql,
                                )
                                .await
                                .is_err()
                        {
                            err_c.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        match tx.commit().await {
                            Ok(_) => {
                                comm_c.fetch_add(1, Ordering::Relaxed);
                                if attempts > 1 {
                                    ret_c.fetch_add(1, Ordering::Relaxed);
                                }
                                break;
                            }
                            Err(e) if e.code == ErrorCode::Conflict => {
                                ab_c.fetch_add(1, Ordering::Relaxed);
                                if attempts >= 5 || stop_c.load(Ordering::Relaxed) {
                                    break;
                                }
                            }
                            Err(_) => {
                                err_c.fetch_add(1, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                }
            }));
        }

        // Long-running & periodic Serializable snapshot reader
        let eng_r = Arc::clone(&engine);
        let p_r = pass.clone();
        let stop_r = Arc::clone(&stop);
        handles.push(tokio::spawn(async move {
            let mut s = eng_r
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: p_r,
                })
                .await
                .unwrap();
            let mut next_reauth = Instant::now() + Duration::from_secs(1800);
            while !stop_r.load(Ordering::Relaxed) {
                if Instant::now() >= next_reauth {
                    s = eng_r
                        .authenticate(Credentials {
                            username: "owner".to_string(),
                            password: SecretString::new("M15SoakPass#2026!"),
                        })
                        .await
                        .unwrap();
                    next_reauth = Instant::now() + Duration::from_secs(1800);
                }
                if let Ok(mut tx) = s.begin_with_isolation(IsolationLevel::Serializable).await {
                    let _ = tx
                        .query_with_language(
                            "SELECT SUM(bal) AS total FROM m15_acct;",
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let _ = tx.commit().await;
                }
            }
        }));

        // Periodic MVCC + SSI dependency reclamation & 2 CDC consumers
        let eng_gc = Arc::clone(&engine);
        let stop_gc = Arc::clone(&stop);
        let rec_c = Arc::clone(&reclaimed);
        handles.push(tokio::spawn(async move {
            while !stop_gc.load(Ordering::Relaxed) {
                if let Ok(n) = eng_gc.gc_versions() {
                    rec_c.fetch_add(n as u64, Ordering::Relaxed);
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }));

        let eng_cdc = Arc::clone(&engine);
        let p_cdc = pass.clone();
        let stop_cdc = Arc::clone(&stop);
        handles.push(tokio::spawn(async move {
            let mut s = eng_cdc
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: p_cdc,
                })
                .await
                .unwrap();
            let mut c1 = 0u64;
            let mut c2 = 0u64;
            let mut tick = 0u64;
            let mut next_reauth = Instant::now() + Duration::from_secs(1800);
            while !stop_cdc.load(Ordering::Relaxed) {
                if Instant::now() >= next_reauth {
                    s = eng_cdc
                        .authenticate(Credentials {
                            username: "owner".to_string(),
                            password: SecretString::new("M15SoakPass#2026!"),
                        })
                        .await
                        .unwrap();
                    next_reauth = Instant::now() + Duration::from_secs(1800);
                }
                tick += 1;
                if let Ok(res) = s.cdc_poll(c1, 128) {
                    if let Some(last) = res.events.last() {
                        c1 = last.seq;
                        let _ = s.cdc_commit_offset("m15_c1_fast", c1);
                    }
                }
                if tick.is_multiple_of(20) {
                    if let Ok(res) = s.cdc_poll(c2, 32) {
                        if let Some(last) = res.events.last() {
                            c2 = last.seq;
                            let _ = s.cdc_commit_offset("m15_c2_slow", c2);
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }));

        let started = Instant::now();
        let target = Duration::from_secs(soak_secs);
        let mut rss_series = vec![(0u64, sample_rss_kib())];
        let mut next_sample = Duration::from_secs(60);
        let mut next_ckpt = Duration::from_secs(600);
        while started.elapsed() < target {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let e = started.elapsed();
            if e >= next_ckpt {
                if let Ok(ck_s) = engine
                    .authenticate(Credentials {
                        username: "owner".to_string(),
                        password: pass.clone(),
                    })
                    .await
                {
                    let _ = ck_s.checkpoint().await;
                }
                next_ckpt += Duration::from_secs(600);
            }
            if e >= next_sample {
                let r = sample_rss_kib();
                rss_series.push((e.as_secs(), r));
                let c = committed_txns.load(Ordering::Relaxed);
                let ab = aborts_40001.load(Ordering::Relaxed);
                println!(
                    "M15_SOAK_WINDOW t={}s rss_kib={} committed={} aborts_40001={}",
                    e.as_secs(),
                    r,
                    c,
                    ab
                );
                let _ = std::io::stdout().flush();
                next_sample += Duration::from_secs(60);
            }
        }
        stop.store(true, Ordering::Relaxed);
        for h in handles {
            h.await.unwrap();
        }

        let final_gc = engine.gc_versions().unwrap() as u64;
        let total_rec = reclaimed.load(Ordering::Relaxed) + final_gc;
        let elapsed = started.elapsed().as_secs_f64();
        rss_series.push((elapsed.round() as u64, sample_rss_kib()));

        assert_eq!(unexpected_errors.load(Ordering::Relaxed), 0);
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
        let ssi_stats = engine.ssi_stats().unwrap();
        assert_eq!(
            ssi_stats.active_serializable, 0,
            "leaked active_serializable txns"
        );
        let c1_off = post_sess
            .cdc_get_offset("m15_c1_fast")
            .unwrap()
            .unwrap_or(0);
        let c2_off = post_sess
            .cdc_get_offset("m15_c2_slow")
            .unwrap()
            .unwrap_or(0);
        engine.shutdown();
        (
            elapsed,
            committed_txns.load(Ordering::Relaxed),
            aborts_40001.load(Ordering::Relaxed),
            retries_ok.load(Ordering::Relaxed),
            unexpected_errors.load(Ordering::Relaxed),
            total_rec,
            rss_series,
            a_stats,
            c_stats,
            ssi_stats,
            c1_off,
            c2_off,
        )
    };

    let rec_start = Instant::now();
    let reopened = Engine::open(cfg(key)).await.unwrap();
    let recovery_ms = rec_start.elapsed().as_millis();
    reopened.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let sum_res = sess2
        .query_with_language(
            "SELECT SUM(bal) AS total FROM m15_acct;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let QueryOutput::Rows { chunks, .. } = sum_res else {
        unreachable!("expected rows");
    };
    let rows: Vec<_> = chunks.into_iter().flatten().collect();
    assert_eq!(rows[0].get("total"), Some(&Value::Int(3200)));
    reopened.verify_durable_audit_chain().unwrap();
    assert_eq!(
        sess2.cdc_get_offset("m15_c1_fast").unwrap(),
        Some(c1_offset)
    );
    assert_eq!(
        sess2.cdc_get_offset("m15_c2_slow").unwrap(),
        Some(c2_offset)
    );
    reopened.shutdown();
    let _ = std::fs::remove_dir_all(&data_dir);

    println!(
        "{}",
        json!({
            "m15_ssi_soak": "PASS",
            "elapsed_secs": (elapsed * 100.0).round() / 100.0,
            "committed_txns": committed_txns,
            "aborts_40001": aborts_40001,
            "retries_succeeded": retries_ok,
            "unexpected_errors": unexpected_errors,
            "reclaimed_versions": reclaimed_versions,
            "recovery_ms": recovery_ms,
            "rss_kib_series": rss_series,
            "audit_stats": a_stats,
            "cdc_queue_events": c_stats.queue_events,
            "cdc_queue_bytes": c_stats.queue_bytes,
            "cdc_durable_bytes": c_stats.durable_bytes_on_disk,
            "cdc_latest_seq": c_stats.latest_seq,
            "cdc_earliest_seq": c_stats.earliest_available_seq,
            "ssi_stats": ssi_stats,
            "cdc_c1_offset": c1_offset,
            "cdc_c2_offset": c2_offset,
        })
    );
}
