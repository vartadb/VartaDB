//! M14 Temporal Snapshots & CoW Branches Memory/Throughput Amplification Benchmark.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::Instant;
use varta_core::{Engine, EngineConfig, QueryLanguage};
use varta_query::Params;
use varta_security::{Credentials, SecretString};
use varta_txn::TxnConfig;

fn current_rss_kib() -> Option<u64> {
    let pid = std::process::id().to_string();
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .ok()
}

#[tokio::main]
async fn main() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_branches: 64,
            max_branch_bytes: 64 * 1024 * 1024,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let eng = Engine::open(cfg).await.unwrap();
    let pass = SecretString::new("M14BenchPass#2026!");
    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE bench_kv (id BIGINT PRIMARY KEY, payload TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Seed 2,000 base rows (~256B each)
    for i in 0..2000_i64 {
        let sql = format!(
            "INSERT INTO bench_kv (id, payload) VALUES ({i}, 'base_payload_{i:06}_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx');"
        );
        sess.query_with_language(&sql, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
    }
    let rss_base = current_rss_kib().unwrap_or(0);
    println!("M14_BENCH_BASE_RSS_KIB={rss_base}");

    for branch_count in [0usize, 1, 4, 16] {
        // Create branches if needed
        let existing = sess.list_branches().unwrap().len();
        for b in existing..branch_count {
            sess.create_branch(&format!("b_{b}"), None).unwrap();
            // 50 CoW overlay writes per branch
            for k in 0..50_i64 {
                let sql = format!(
                    "UPDATE bench_kv SET payload = 'branch_{b}_{k:04}_yyyyyyyyyyyyyyyyyyyyyyyyyyyy' WHERE id = {k};"
                );
                sess.query_on_branch(&format!("b_{b}"), &sql, Params::new(), QueryLanguage::Sql)
                    .await
                    .unwrap();
            }
        }

        // Measure 500 reads + 500 updates on main
        let t0 = Instant::now();
        for i in 0..500_i64 {
            let id = i % 2000;
            sess.query_with_language(
                &format!("SELECT id, payload FROM bench_kv WHERE id = {id};"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            sess.query_with_language(
                &format!("UPDATE bench_kv SET payload = 'main_upd_{i:04}_zzzzzzzzzzzzzzzzzzzzzzzz' WHERE id = {id};"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        let elapsed = t0.elapsed().as_secs_f64();
        let ops_per_sec = 1000.0 / elapsed;
        let rss = current_rss_kib().unwrap_or(0);
        println!(
            "branches={branch_count} ops=1000 elapsed_s={elapsed:.4} throughput_ops_s={ops_per_sec:.1} rss_kib={rss} rss_delta_kib={}",
            rss.saturating_sub(rss_base)
        );
    }

    // Drop all branches and run GC
    for b in sess.list_branches().unwrap() {
        sess.drop_branch(&b.name).unwrap();
    }
    let reclaimed = eng.gc_versions().unwrap();
    let rss_after_gc = current_rss_kib().unwrap_or(0);
    println!("M14_BENCH_AFTER_DROP_GC reclaimed_versions={reclaimed} rss_kib={rss_after_gc}");
}
