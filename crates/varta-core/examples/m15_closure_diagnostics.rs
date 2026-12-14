//! M15 Final Closure Diagnostics:
//! - Track 1: SSI conflict & abort breakdown (disjoint-key, low, medium, high, extreme-hotspot)
//! - Track 2: Controlled SI vs SSI 3x benchmark (YCSB-B + multi-statement transactional workload)
//! - Track 3: Memory & Audit/CDC attribution across load, steady-state, post-GC, post-drain.
#![allow(clippy::unwrap_used, clippy::panic)]

use serde_json::json;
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
    0
}

fn percentile_us(sorted: &[u64], num: usize, den: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) * num) / den;
    sorted[idx]
}

async fn run_contention_profile(
    label: &str,
    num_keys: i64,
    disjoint_per_worker: bool,
    secs: u64,
) -> serde_json::Value {
    let engine = Arc::new(Engine::open(EngineConfig::default()).await.unwrap());
    let pass = SecretString::new("DiagPass#2026!");
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE acct (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for id in 0..num_keys {
        sess.query_with_language(
            &format!("INSERT INTO acct (id, bal) VALUES ({id}, 100);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    let stop = Arc::new(AtomicBool::new(false));
    let committed = Arc::new(AtomicU64::new(0));
    let attempts_total = Arc::new(AtomicU64::new(0));
    let aborts_40001 = Arc::new(AtomicU64::new(0));
    let aborts_resource = Arc::new(AtomicU64::new(0));
    let retries_succeeded = Arc::new(AtomicU64::new(0));
    let max_retries_exhausted = Arc::new(AtomicU64::new(0));

    let mut handles = Vec::new();
    for w in 0..4i64 {
        let eng = Arc::clone(&engine);
        let p = pass.clone();
        let stop_c = Arc::clone(&stop);
        let comm_c = Arc::clone(&committed);
        let att_c = Arc::clone(&attempts_total);
        let ab_c = Arc::clone(&aborts_40001);
        let res_c = Arc::clone(&aborts_resource);
        let ret_c = Arc::clone(&retries_succeeded);
        let exh_c = Arc::clone(&max_retries_exhausted);
        handles.push(tokio::spawn(async move {
            let s = eng
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: p,
                })
                .await
                .unwrap();
            let mut step = 0i64;
            while !stop_c.load(Ordering::Relaxed) {
                step += 1;
                let (src, dst) = if disjoint_per_worker {
                    let base = w * (num_keys / 4);
                    let span = (num_keys / 4).max(2);
                    (base + (step % span), base + ((step + 1) % span))
                } else {
                    ((w * 7 + step) % num_keys, (w * 7 + step + 1) % num_keys)
                };
                let mut attempts = 0u32;
                loop {
                    attempts += 1;
                    att_c.fetch_add(1, Ordering::Relaxed);
                    let mut tx = match s.begin_with_isolation(IsolationLevel::Serializable).await {
                        Ok(t) => t,
                        Err(e) => {
                            if e.code == ErrorCode::ResourceLimit {
                                res_c.fetch_add(1, Ordering::Relaxed);
                            }
                            break;
                        }
                    };
                    let r1 = tx
                        .query_with_language(
                            &format!("SELECT bal FROM acct WHERE id = {src};"),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await;
                    let r2 = tx
                        .query_with_language(
                            &format!("SELECT bal FROM acct WHERE id = {dst};"),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await;
                    let (
                        Ok(QueryOutput::Rows { chunks: c1, .. }),
                        Ok(QueryOutput::Rows { chunks: c2, .. }),
                    ) = (r1, r2)
                    else {
                        break;
                    };
                    let b1 = match c1
                        .into_iter()
                        .flatten()
                        .next()
                        .and_then(|r| r.get("bal").cloned())
                    {
                        Some(Value::Int(v)) => v,
                        _ => break,
                    };
                    let b2 = match c2
                        .into_iter()
                        .flatten()
                        .next()
                        .and_then(|r| r.get("bal").cloned())
                    {
                        Some(Value::Int(v)) => v,
                        _ => break,
                    };
                    if tx
                        .query_with_language(
                            &format!("UPDATE acct SET bal = {} WHERE id = {src};", b1 - 1),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await
                        .is_err()
                        || tx
                            .query_with_language(
                                &format!("UPDATE acct SET bal = {} WHERE id = {dst};", b2 + 1),
                                Params::new(),
                                QueryLanguage::Sql,
                            )
                            .await
                            .is_err()
                    {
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
                                if attempts >= 5 {
                                    exh_c.fetch_add(1, Ordering::Relaxed);
                                }
                                break;
                            }
                        }
                        Err(e) => {
                            if e.code == ErrorCode::ResourceLimit {
                                res_c.fetch_add(1, Ordering::Relaxed);
                            }
                            break;
                        }
                    }
                }
            }
        }));
    }

    tokio::time::sleep(Duration::from_secs(secs)).await;
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        h.await.unwrap();
    }
    let _ = engine.gc_versions();
    let ssi = engine.ssi_stats().unwrap();
    let att = attempts_total.load(Ordering::Relaxed);
    let comm = committed.load(Ordering::Relaxed);
    let ab = aborts_40001.load(Ordering::Relaxed);
    json!({
        "profile": label,
        "num_keys": num_keys,
        "disjoint_per_worker": disjoint_per_worker,
        "attempts": att,
        "committed": comm,
        "aborts_40001_total": ab,
        "ssi_serialization_aborts": ssi.serialization_aborts,
        "si_write_write_conflicts": ab.saturating_sub(ssi.serialization_aborts),
        "aborts_resource_limit": aborts_resource.load(Ordering::Relaxed),
        "retries_succeeded": retries_succeeded.load(Ordering::Relaxed),
        "max_retries_exhausted": max_retries_exhausted.load(Ordering::Relaxed),
        "abort_rate_pct": if att > 0 { (ab as f64 * 100.0) / att as f64 } else { 0.0 },
        "coarsened_count": ssi.coarsened_count,
        "post_drain_history_entries": ssi.history_entries,
        "post_drain_siread_entries": ssi.siread_entries,
    })
}

async fn run_multi_stmt_bench(iso: IsolationLevel, secs: u64) -> serde_json::Value {
    let engine = Arc::new(Engine::open(EngineConfig::default()).await.unwrap());
    let pass = SecretString::new("BenchPass#2026!");
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();
    sess.query_with_language(
        "CREATE TABLE m_acct (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for id in 0..1000i64 {
        sess.query_with_language(
            &format!("INSERT INTO m_acct (id, bal) VALUES ({id}, 1000);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    let stop = Arc::new(AtomicBool::new(false));
    let committed = Arc::new(AtomicU64::new(0));
    let attempted = Arc::new(AtomicU64::new(0));
    let aborts = Arc::new(AtomicU64::new(0));
    let retries_dist = Arc::new([
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
    ]);

    let start = Instant::now();
    let mut handles = Vec::new();
    for w in 0..4i64 {
        let eng = Arc::clone(&engine);
        let p = pass.clone();
        let stop_c = Arc::clone(&stop);
        let comm_c = Arc::clone(&committed);
        let att_c = Arc::clone(&attempted);
        let ab_c = Arc::clone(&aborts);
        let rd = Arc::clone(&retries_dist);
        handles.push(tokio::spawn(async move {
            let s = eng
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: p,
                })
                .await
                .unwrap();
            let mut lats = Vec::new();
            let mut step = 0i64;
            while !stop_c.load(Ordering::Relaxed) {
                step += 1;
                let src = (w * 250 + (step % 250)) % 1000;
                let dst = (w * 250 + ((step + 1) % 250)) % 1000;
                let mut attempts = 0usize;
                loop {
                    attempts += 1;
                    att_c.fetch_add(1, Ordering::Relaxed);
                    let t0 = Instant::now();
                    let mut tx = s.begin_with_isolation(iso).await.unwrap();
                    let r1 = tx
                        .query_with_language(
                            &format!("SELECT bal FROM m_acct WHERE id = {src};"),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await
                        .unwrap();
                    let r2 = tx
                        .query_with_language(
                            &format!("SELECT bal FROM m_acct WHERE id = {dst};"),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await
                        .unwrap();
                    let b1 = match r1 {
                        QueryOutput::Rows { chunks, .. } => {
                            match chunks
                                .into_iter()
                                .flatten()
                                .next()
                                .unwrap()
                                .get("bal")
                                .unwrap()
                            {
                                Value::Int(v) => *v,
                                _ => 0,
                            }
                        }
                        _ => 0,
                    };
                    let b2 = match r2 {
                        QueryOutput::Rows { chunks, .. } => {
                            match chunks
                                .into_iter()
                                .flatten()
                                .next()
                                .unwrap()
                                .get("bal")
                                .unwrap()
                            {
                                Value::Int(v) => *v,
                                _ => 0,
                            }
                        }
                        _ => 0,
                    };
                    tx.query_with_language(
                        &format!("UPDATE m_acct SET bal = {} WHERE id = {src};", b1 - 1),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    tx.query_with_language(
                        &format!("UPDATE m_acct SET bal = {} WHERE id = {dst};", b2 + 1),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    match tx.commit().await {
                        Ok(_) => {
                            lats.push(t0.elapsed().as_micros() as u64);
                            comm_c.fetch_add(1, Ordering::Relaxed);
                            let idx = (attempts - 1).min(4);
                            rd[idx].fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        Err(e) if e.code == ErrorCode::Conflict => {
                            ab_c.fetch_add(1, Ordering::Relaxed);
                            if attempts >= 5 || stop_c.load(Ordering::Relaxed) {
                                break;
                            }
                        }
                        Err(e) => panic!("unexpected err: {e}"),
                    }
                }
            }
            lats
        }));
    }

    tokio::time::sleep(Duration::from_secs(secs)).await;
    stop.store(true, Ordering::Relaxed);
    let mut all_lats = Vec::new();
    for h in handles {
        all_lats.extend(h.await.unwrap());
    }
    let elapsed = start.elapsed().as_secs_f64();
    all_lats.sort_unstable();
    let reclaimed = engine.gc_versions().unwrap_or(0);
    let ssi = engine.ssi_stats().unwrap();
    let rss = sample_rss_kib();
    let comm = committed.load(Ordering::Relaxed);
    let att = attempted.load(Ordering::Relaxed);
    json!({
        "isolation": format!("{iso:?}"),
        "elapsed_secs": elapsed,
        "attempted_tps": att as f64 / elapsed,
        "committed_tps": comm as f64 / elapsed,
        "aborts_40001": aborts.load(Ordering::Relaxed),
        "retry_dist": retries_dist.iter().map(|x| x.load(Ordering::Relaxed)).collect::<Vec<_>>(),
        "p50_us": percentile_us(&all_lats, 50, 100),
        "p95_us": percentile_us(&all_lats, 95, 100),
        "p99_us": percentile_us(&all_lats, 99, 100),
        "p999_us": percentile_us(&all_lats, 999, 1000),
        "reclaimed_versions": reclaimed,
        "rss_kib": rss,
        "siread_bytes": ssi.siread_bytes,
        "history_entries": ssi.history_entries,
    })
}

async fn run_memory_audit_cdc_attribution() -> serde_json::Value {
    let rss_start = sample_rss_kib();
    let data_dir = std::env::temp_dir().join(format!("m15_mem_attr_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data_dir);
    std::fs::create_dir_all(&data_dir).unwrap();
    let key = EncryptionKey::from_bytes([0x64; 32]);
    let pass = SecretString::new("MemAttrPass#2026!");

    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: varta_storage::DiskConfig {
                encryption_key: Some(key.clone()),
                ..Default::default()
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
            encryption_key: Some(key),
            max_segment_bytes: 4 * 1024 * 1024,
            max_retained_segments: 32,
            max_consumer_lag_events: None,
            backpressure: CdcBackpressurePolicy::EvictWithGap,
        }),
        ..EngineConfig::default()
    };

    let engine = Arc::new(Engine::open(cfg).await.unwrap());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();
    sess.query_with_language(
        "CREATE TABLE m_attr (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for id in 0..32i64 {
        sess.query_with_language(
            &format!("INSERT INTO m_attr (id, bal) VALUES ({id}, 100);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    let rss_post_load = sample_rss_kib();

    for step in 0..500i64 {
        let mut tx = sess
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        let k = step % 32;
        tx.query_with_language(
            &format!("UPDATE m_attr SET bal = {} WHERE id = {k};", 100 + step),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let rss_post_dml = sample_rss_kib();
    let reclaimed = engine.gc_versions().unwrap_or(0);
    let rss_post_gc = sample_rss_kib();
    let a = engine.audit_stats().unwrap();
    let c = engine.cdc_stats().unwrap();
    let ssi = engine.ssi_stats().unwrap();
    drop(sess);
    drop(engine);
    let _ = std::fs::remove_dir_all(&data_dir);

    json!({
        "rss_start_kib": rss_start,
        "rss_post_load_kib": rss_post_load,
        "rss_post_500_txns_kib": rss_post_dml,
        "rss_post_gc_kib": rss_post_gc,
        "reclaimed_versions": reclaimed,
        "audit_last_seq": a.last_seq,
        "audit_durable_written_seq": a.durable_written_seq,
        "audit_queue_bytes": a.queue_bytes,
        "audit_durable_bytes_on_disk": a.durable_bytes_on_disk,
        "cdc_latest_seq": c.latest_seq,
        "cdc_queue_events": c.queue_events,
        "cdc_queue_bytes": c.queue_bytes,
        "cdc_durable_bytes_on_disk": c.durable_bytes_on_disk,
        "ssi_siread_bytes": ssi.siread_bytes,
        "ssi_history_entries": ssi.history_entries,
    })
}

#[tokio::main]
async fn main() {
    let mut t1 = Vec::new();
    for (name, keys, disjoint) in [
        ("disjoint_key_1000", 1000, true),
        ("low_contention_1000", 1000, false),
        ("medium_contention_128", 128, false),
        ("high_contention_32", 32, false),
        ("extreme_hotspot_4", 4, false),
    ] {
        t1.push(run_contention_profile(name, keys, disjoint, 2).await);
    }

    let mut t2 = Vec::new();
    for rep in 1..=3 {
        let si = run_multi_stmt_bench(IsolationLevel::SnapshotIsolation, 2).await;
        let ssi = run_multi_stmt_bench(IsolationLevel::Serializable, 2).await;
        t2.push(json!({ "rep": rep, "si": si, "ssi": ssi }));
    }

    let t3 = run_memory_audit_cdc_attribution().await;
    let out =
        json!({ "track1_contention": t1, "track2_multi_stmt_3x": t2, "track3_attribution": t3 });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
