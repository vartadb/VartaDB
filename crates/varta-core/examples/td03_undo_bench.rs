//! TD03 VartaUndo Controlled Performance Benchmark.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::time::Instant;
use varta_core::{Engine, EngineConfig, IsolationLevel, QueryLanguage};
use varta_query::Params;
use varta_security::{Credentials, Permission, SecretString};

fn percentile(sorted: &[u128], p: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

async fn run_undo_bench(name: &str, with_rule: bool, iters: usize) {
    let eng = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("Td03BenchPass#2026!");
    let approver_pass = SecretString::new("Td03ApproverBench#2026!");
    eng.bootstrap_owner("owner", &pass).unwrap();
    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let mut grants = BTreeMap::new();
    grants.insert("*".to_string(), [Permission::Admin].into_iter().collect());
    owner
        .create_user("approver", &approver_pass, grants)
        .unwrap();
    let approver = eng
        .authenticate(Credentials {
            username: "approver".to_string(),
            password: approver_pass,
        })
        .await
        .unwrap();

    owner
        .query_with_language(
            "CREATE TABLE u_bench (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO u_bench (_id, bal) VALUES ('b1', 1000);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    if with_rule {
        owner
            .create_rule("u_bench_pos", "SELECT FALSE FROM u_bench WHERE bal < 0")
            .unwrap();
    }

    let mut lats = Vec::with_capacity(iters);
    let t0 = Instant::now();
    for i in 0..iters {
        let mut tx = owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        tx.query_with_language(
            &format!("UPDATE u_bench SET bal = {} WHERE _id = 'b1';", 2000 + i),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let target_seq = tx.commit().await.unwrap();

        let op_t0 = Instant::now();
        let prv = owner
            .preview_undo(target_seq, None, None, (i as u64 + 1) * 10)
            .unwrap();
        approver
            .approve_undo(&prv.undo_preview_id, (i as u64 + 1) * 10 + 1)
            .unwrap();
        owner
            .execute_undo(
                &prv.undo_preview_id,
                &format!("bench-undo-{i}"),
                (i as u64 + 1) * 10 + 2,
            )
            .unwrap();
        lats.push(op_t0.elapsed().as_micros());
    }
    let elapsed_s = t0.elapsed().as_secs_f64();
    lats.sort_unstable();
    println!(
        "profile={name} iters={iters} ops_per_sec={:.1} p50_us={} p95_us={} p99_us={}",
        iters as f64 / elapsed_s,
        percentile(&lats, 0.50),
        percentile(&lats, 0.95),
        percentile(&lats, 0.99),
    );
}

#[tokio::main]
async fn main() {
    for rep in 1..=3 {
        println!("--- repetition {rep}/3 ---");
        run_undo_bench("undo_0_rules", false, 100).await;
        run_undo_bench("undo_with_td02_rule", true, 100).await;
    }
}
