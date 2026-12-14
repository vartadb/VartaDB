//! Controlled SI vs SSI Benchmark Suite (`M15-H`, Section 4).
#![allow(clippy::unwrap_used)]

use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use varta_core::{DurabilityMode, Engine, EngineConfig, IsolationLevel, QueryLanguage};
use varta_query::Params;
use varta_security::{Credentials, SecretString};
use varta_types::ErrorCode;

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

fn percentile(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() as f64) * pct / 100.0).floor() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[tokio::main]
async fn main() {
    let secs: u64 = std::env::var("VARTA_M15_BENCH_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    let reps: usize = std::env::var("VARTA_M15_BENCH_REPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    let scenarios = [
        "ycsb_a",
        "ycsb_b",
        "ycsb_c",
        "ycsb_f",
        "high_contention",
        "bank_transfer",
        "write_skew",
        "predicate_scan",
        "long_snapshot",
        "concurrent_fk",
    ];

    let mut report = Vec::new();
    for scenario in scenarios {
        for iso in [
            IsolationLevel::SnapshotIsolation,
            IsolationLevel::Serializable,
        ] {
            for run in 1..=reps {
                let eng = Arc::new(
                    Engine::open(EngineConfig {
                        durability: DurabilityMode::Memory,
                        ..EngineConfig::default()
                    })
                    .await
                    .unwrap(),
                );
                let pass = SecretString::new("BenchPass#2026!");
                eng.bootstrap_owner("owner", &pass).unwrap();
                let sess = eng
                    .authenticate(Credentials {
                        username: "owner".to_string(),
                        password: pass.clone(),
                    })
                    .await
                    .unwrap();
                sess.query_with_language(
                    "CREATE TABLE bench_p (id BIGINT PRIMARY KEY);",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                sess.query_with_language(
                    "CREATE TABLE bench_t (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL, pid BIGINT REFERENCES bench_p(id));",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                for i in 0..200i64 {
                    sess.query_with_language(
                        &format!("INSERT INTO bench_p (id) VALUES ({i});"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    sess.query_with_language(
                        &format!("INSERT INTO bench_t (id, bal, pid) VALUES ({i}, 1000, {i});"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                }

                let mut sessions = Vec::with_capacity(4);
                for _ in 0..4 {
                    sessions.push(
                        eng.authenticate(Credentials {
                            username: "owner".to_string(),
                            password: pass.clone(),
                        })
                        .await
                        .unwrap(),
                    );
                }

                let committed = Arc::new(AtomicU64::new(0));
                let attempted = Arc::new(AtomicU64::new(0));
                let aborts = Arc::new(AtomicU64::new(0));
                let resource_limits = Arc::new(AtomicU64::new(0));
                let errors = Arc::new(AtomicU64::new(0));
                let peak_rss = Arc::new(AtomicU64::new(sample_rss_kib()));
                let started = Instant::now();
                let dur = Duration::from_secs(secs);

                let long_snap_handle = if scenario == "long_snapshot" {
                    let ls = eng
                        .authenticate(Credentials {
                            username: "owner".to_string(),
                            password: pass.clone(),
                        })
                        .await
                        .unwrap();
                    Some(tokio::spawn(async move {
                        let tx = ls.begin_with_isolation(iso).await.unwrap();
                        tokio::time::sleep(dur).await;
                        drop(tx);
                    }))
                } else {
                    None
                };

                let mut handles = Vec::new();
                for (tid, s) in sessions.into_iter().enumerate() {
                    let c_cnt = Arc::clone(&committed);
                    let a_cnt = Arc::clone(&attempted);
                    let ab_cnt = Arc::clone(&aborts);
                    let rl_cnt = Arc::clone(&resource_limits);
                    let e_cnt = Arc::clone(&errors);
                    let prss = Arc::clone(&peak_rss);
                    let scen = scenario.to_string();
                    handles.push(tokio::spawn(async move {
                        let mut lat = Vec::with_capacity(4096);
                        let mut rng = (tid as u64 + 1) * 0x9e37_79b9_7f4a_7c15 + (run as u64);
                        let mut step = 0u64;
                        while started.elapsed() < dur {
                            rng ^= rng << 13;
                            rng ^= rng >> 7;
                            rng ^= rng << 17;
                            step += 1;
                            let op_start = Instant::now();
                            a_cnt.fetch_add(1, Ordering::Relaxed);
                            let mut tx = match s.begin_with_isolation(iso).await {
                                Ok(t) => t,
                                Err(err) if err.code == ErrorCode::ResourceLimit => {
                                    rl_cnt.fetch_add(1, Ordering::Relaxed);
                                    tokio::task::yield_now().await;
                                    continue;
                                }
                                Err(_) => {
                                    e_cnt.fetch_add(1, Ordering::Relaxed);
                                    continue;
                                }
                            };
                            let k1 = (rng % 200) as i64;
                            let k2 = ((rng / 7) % 200) as i64;
                            let hot = (rng % 4) as i64;
                            let q_ok: bool = match scen.as_str() {
                                "ycsb_a" => {
                                    if step.is_multiple_of(2) {
                                        tx.query_with_language(
                                            &format!("SELECT bal FROM bench_t WHERE id = {k1};"),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await
                                        .is_ok()
                                    } else {
                                        tx.query_with_language(
                                            &format!(
                                                "UPDATE bench_t SET bal = {step} WHERE id = {k1};"
                                            ),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await
                                        .is_ok()
                                    }
                                }
                                "ycsb_b" | "long_snapshot" => {
                                    if !step.is_multiple_of(20) {
                                        tx.query_with_language(
                                            &format!("SELECT bal FROM bench_t WHERE id = {k1};"),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await
                                        .is_ok()
                                    } else {
                                        tx.query_with_language(
                                            &format!(
                                                "UPDATE bench_t SET bal = {step} WHERE id = {k1};"
                                            ),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await
                                        .is_ok()
                                    }
                                }
                                "ycsb_c" => tx
                                    .query_with_language(
                                        &format!("SELECT bal FROM bench_t WHERE id = {k1};"),
                                        Params::new(),
                                        QueryLanguage::Sql,
                                    )
                                    .await
                                    .is_ok(),
                                "ycsb_f" => {
                                    let _ = tx
                                        .query_with_language(
                                            &format!("SELECT bal FROM bench_t WHERE id = {k1};"),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await;
                                    tx.query_with_language(
                                        &format!(
                                            "UPDATE bench_t SET bal = {step} WHERE id = {k1};"
                                        ),
                                        Params::new(),
                                        QueryLanguage::Sql,
                                    )
                                    .await
                                    .is_ok()
                                }
                                "high_contention" => {
                                    let _ = tx
                                        .query_with_language(
                                            &format!("SELECT bal FROM bench_t WHERE id = {hot};"),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await;
                                    tx.query_with_language(
                                        &format!(
                                            "UPDATE bench_t SET bal = {step} WHERE id = {hot};"
                                        ),
                                        Params::new(),
                                        QueryLanguage::Sql,
                                    )
                                    .await
                                    .is_ok()
                                }
                                "bank_transfer" => {
                                    let _ = tx
                                        .query_with_language(
                                            &format!("SELECT bal FROM bench_t WHERE id = {k1};"),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await;
                                    let _ = tx
                                        .query_with_language(
                                            &format!("SELECT bal FROM bench_t WHERE id = {k2};"),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await;
                                    let _ = tx
                                        .query_with_language(
                                            &format!(
                                                "UPDATE bench_t SET bal = 999 WHERE id = {k1};"
                                            ),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await;
                                    tx.query_with_language(
                                        &format!("UPDATE bench_t SET bal = 1001 WHERE id = {k2};"),
                                        Params::new(),
                                        QueryLanguage::Sql,
                                    )
                                    .await
                                    .is_ok()
                                }
                                "write_skew" => {
                                    let _ = tx
                                        .query_with_language(
                                            &format!("SELECT bal FROM bench_t WHERE id = {hot};"),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await;
                                    let _ = tx
                                        .query_with_language(
                                            &format!(
                                                "SELECT bal FROM bench_t WHERE id = {};",
                                                (hot + 1) % 4
                                            ),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await;
                                    tx.query_with_language(
                                        &format!(
                                            "UPDATE bench_t SET bal = {step} WHERE id = {hot};"
                                        ),
                                        Params::new(),
                                        QueryLanguage::Sql,
                                    )
                                    .await
                                    .is_ok()
                                }
                                "predicate_scan" => {
                                    let _ = tx
                                        .query_with_language(
                                            "SELECT COUNT(*) FROM bench_t WHERE bal >= 900;",
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await;
                                    tx.query_with_language(
                                        &format!("UPDATE bench_t SET bal = 1000 WHERE id = {k1};"),
                                        Params::new(),
                                        QueryLanguage::Sql,
                                    )
                                    .await
                                    .is_ok()
                                }
                                "concurrent_fk" => {
                                    let _ = tx
                                        .query_with_language(
                                            &format!("SELECT id FROM bench_p WHERE id = {k1};"),
                                            Params::new(),
                                            QueryLanguage::Sql,
                                        )
                                        .await;
                                    tx.query_with_language(
                                        &format!("UPDATE bench_t SET pid = {k2} WHERE id = {k1};"),
                                        Params::new(),
                                        QueryLanguage::Sql,
                                    )
                                    .await
                                    .is_ok()
                                }
                                _ => false,
                            };
                            if !q_ok {
                                e_cnt.fetch_add(1, Ordering::Relaxed);
                                continue;
                            }
                            match tx.commit().await {
                                Ok(_) => {
                                    c_cnt.fetch_add(1, Ordering::Relaxed);
                                    if lat.len() < 10_000 {
                                        lat.push(op_start.elapsed().as_micros() as u64);
                                    }
                                }
                                Err(err) if err.code == ErrorCode::Conflict => {
                                    ab_cnt.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(_) => {
                                    e_cnt.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                            if step.is_multiple_of(64) {
                                prss.fetch_max(sample_rss_kib(), Ordering::Relaxed);
                            }
                        }
                        lat
                    }));
                }

                let mut all_lat = Vec::new();
                for h in handles {
                    all_lat.extend(h.await.unwrap());
                }
                if let Some(lh) = long_snap_handle {
                    lh.await.unwrap();
                }
                all_lat.sort_unstable();
                let elapsed = started.elapsed().as_secs_f64();
                let comm = committed.load(Ordering::Relaxed);
                let att = attempted.load(Ordering::Relaxed);
                let ab = aborts.load(Ordering::Relaxed);
                let rl = resource_limits.load(Ordering::Relaxed);
                let err = errors.load(Ordering::Relaxed);
                let ssi = eng.ssi_stats().unwrap();
                let prss = peak_rss.load(Ordering::Relaxed).max(sample_rss_kib());
                assert_eq!(err, 0, "unexpected errors in {scenario} {iso:?} run {run}");

                report.push(json!({
                    "scenario": scenario,
                    "isolation": format!("{iso:?}"),
                    "run": run,
                    "elapsed_secs": (elapsed * 100.0).round() / 100.0,
                    "committed_ops": comm,
                    "attempted_ops": att,
                    "committed_tps": ((comm as f64 / elapsed) * 10.0).round() / 10.0,
                    "attempted_tps": ((att as f64 / elapsed) * 10.0).round() / 10.0,
                    "serialization_aborts": ab,
                    "resource_limits": rl,
                    "abort_rate_pct": if att > 0 { ((ab as f64 * 100.0 / att as f64) * 100.0).round() / 100.0 } else { 0.0 },
                    "p50_us": percentile(&all_lat, 50.0),
                    "p95_us": percentile(&all_lat, 95.0),
                    "p99_us": percentile(&all_lat, 99.0),
                    "p999_us": percentile(&all_lat, 99.9),
                    "peak_rss_kib": prss,
                    "siread_bytes": ssi.siread_bytes,
                    "history_entries": ssi.history_entries,
                    "unexpected_errors": err,
                }));
            }
        }
    }

    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}
