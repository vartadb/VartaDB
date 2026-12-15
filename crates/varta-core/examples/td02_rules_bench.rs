//! TD02 VartaRules Controlled Performance Qualification Benchmark (Section 10).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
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

#[allow(clippy::too_many_arguments)]
async fn run_profile(
    name: &str,
    iso: IsolationLevel,
    num_rules: usize,
    on_branch: bool,
    indexed_rule: bool,
    dataset_rows: usize,
    writers: usize,
    iters_per_writer: usize,
) {
    let eng = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("BenchPass#2026!");
    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = Arc::new(
        eng.authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap(),
    );

    sess.query_with_language(
        "CREATE TABLE bench_acct (_id TEXT PRIMARY KEY, tag TEXT NOT NULL, bal INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    if indexed_rule {
        sess.query_with_language(
            "CREATE INDEX idx_bench_tag ON bench_acct (tag);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    for i in 0..dataset_rows {
        let tag = if i < 2 { "hot" } else { "cold" };
        sess.query_with_language(
            &format!("INSERT INTO bench_acct (_id, tag, bal) VALUES ('a{i}', '{tag}', 10000);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    let rule_sql = if indexed_rule {
        "SELECT FALSE FROM bench_acct WHERE tag = 'hot' AND bal < 0"
    } else {
        "SELECT FALSE FROM bench_acct WHERE bal < 0"
    };
    for r in 0..num_rules {
        sess.create_rule(&format!("rule_{r}"), rule_sql).unwrap();
    }
    if on_branch {
        sess.create_branch("bench_branch", None).unwrap();
    }

    let t0 = Instant::now();
    let mut handles = Vec::with_capacity(writers);
    for w in 0..writers {
        let s = Arc::clone(&sess);
        handles.push(tokio::spawn(async move {
            let mut lats = Vec::with_capacity(iters_per_writer);
            let mut commits = 0usize;
            let mut conflicts = 0usize;
            for i in 0..iters_per_writer {
                let key = format!("a{}", w % dataset_rows.max(1));
                let val = if i % 2 == 0 { 10001 } else { 10000 };
                let sql = format!("UPDATE bench_acct SET bal = {val} WHERE _id = '{key}';");
                let op_t0 = Instant::now();
                let res = if on_branch {
                    s.query_on_branch("bench_branch", &sql, Params::new(), QueryLanguage::Sql)
                        .await
                        .map(|_| 0)
                } else {
                    match s.begin_with_isolation(iso).await {
                        Ok(mut tx) => match tx
                            .query_with_language(&sql, Params::new(), QueryLanguage::Sql)
                            .await
                        {
                            Ok(_) => tx.commit().await,
                            Err(e) => {
                                tx.rollback();
                                Err(e)
                            }
                        },
                        Err(e) => Err(e),
                    }
                };
                lats.push(op_t0.elapsed().as_micros());
                if res.is_ok() {
                    commits += 1;
                } else {
                    conflicts += 1;
                }
            }
            (lats, commits, conflicts)
        }));
    }

    let mut all_lats = Vec::with_capacity(writers * iters_per_writer);
    let mut total_commits = 0usize;
    let mut total_conflicts = 0usize;
    for h in handles {
        let (l, c, cf) = h.await.unwrap();
        all_lats.extend(l);
        total_commits += c;
        total_conflicts += cf;
    }
    let total_s = t0.elapsed().as_secs_f64();
    all_lats.sort_unstable();
    println!(
        "profile={name} rows={dataset_rows} writers={writers} commits={total_commits} conflicts={total_conflicts} ops_per_sec={:.1} p50_us={} p95_us={} p99_us={}",
        total_commits as f64 / total_s,
        percentile(&all_lats, 0.50),
        percentile(&all_lats, 0.95),
        percentile(&all_lats, 0.99),
    );
}

#[tokio::main]
async fn main() {
    let iters = 150;
    for rep in 1..=3 {
        println!("--- repetition {rep}/3 ---");
        run_profile(
            "0_rules_si_100",
            IsolationLevel::SnapshotIsolation,
            0,
            false,
            false,
            100,
            1,
            iters,
        )
        .await;
        run_profile(
            "0_rules_ssi_100",
            IsolationLevel::Serializable,
            0,
            false,
            false,
            100,
            1,
            iters,
        )
        .await;
        run_profile(
            "1_rule_unindexed_100",
            IsolationLevel::Serializable,
            1,
            false,
            false,
            100,
            1,
            iters,
        )
        .await;
        run_profile(
            "1_rule_indexed_100",
            IsolationLevel::Serializable,
            1,
            false,
            true,
            100,
            1,
            iters,
        )
        .await;
        run_profile(
            "3_rules_indexed_100",
            IsolationLevel::Serializable,
            3,
            false,
            true,
            100,
            1,
            iters,
        )
        .await;
        run_profile(
            "1_rule_branch_100",
            IsolationLevel::Serializable,
            1,
            true,
            true,
            100,
            1,
            iters,
        )
        .await;
        run_profile(
            "1_rule_indexed_1000",
            IsolationLevel::Serializable,
            1,
            false,
            true,
            1000,
            1,
            iters,
        )
        .await;
        run_profile(
            "1_rule_4writers_100",
            IsolationLevel::Serializable,
            1,
            false,
            true,
            100,
            4,
            75,
        )
        .await;
    }
}
