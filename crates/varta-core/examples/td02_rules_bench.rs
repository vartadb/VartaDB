//! TD02 VartaRules Performance Overhead Benchmark (0 vs 1 vs multiple vs branch rules).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::Instant;
use varta_core::{Engine, EngineConfig, IsolationLevel, QueryLanguage};
use varta_query::Params;
use varta_security::{Credentials, SecretString};

fn percentile(sorted: &[u128], p: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

async fn run_profile(name: &str, num_rules: usize, on_branch: bool, iters: usize) {
    let eng = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("BenchPass#2026!");
    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE bench_acct (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO bench_acct (_id, bal) VALUES ('a1', 10000);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO bench_acct (_id, bal) VALUES ('a2', 10000);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    for r in 0..num_rules {
        sess.create_rule(
            &format!("rule_{r}"),
            "SELECT FALSE FROM bench_acct HAVING SUM(bal) < 0",
        )
        .unwrap();
    }
    if on_branch {
        sess.create_branch("bench_branch", None).unwrap();
    }

    let mut lats_us = Vec::with_capacity(iters);
    let t0 = Instant::now();
    for i in 0..iters {
        let sql = if i % 2 == 0 {
            "UPDATE bench_acct SET bal = 10001 WHERE _id = 'a1';"
        } else {
            "UPDATE bench_acct SET bal = 10000 WHERE _id = 'a1';"
        };
        let op_t0 = Instant::now();
        if on_branch {
            sess.query_on_branch("bench_branch", sql, Params::new(), QueryLanguage::Sql)
                .await
                .unwrap();
        } else {
            let mut tx = sess
                .begin_with_isolation(IsolationLevel::Serializable)
                .await
                .unwrap();
            tx.query_with_language(sql, Params::new(), QueryLanguage::Sql)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        lats_us.push(op_t0.elapsed().as_micros());
    }
    let total_s = t0.elapsed().as_secs_f64();
    lats_us.sort_unstable();
    println!(
        "profile={name} iters={iters} ops_per_sec={:.1} p50_us={} p95_us={} p99_us={}",
        iters as f64 / total_s,
        percentile(&lats_us, 0.50),
        percentile(&lats_us, 0.95),
        percentile(&lats_us, 0.99),
    );
}

#[tokio::main]
async fn main() {
    let iters = 200;
    run_profile("0_rules_main", 0, false, iters).await;
    run_profile("1_rule_main", 1, false, iters).await;
    run_profile("3_rules_main", 3, false, iters).await;
    run_profile("1_rule_branch", 1, true, iters).await;
}
