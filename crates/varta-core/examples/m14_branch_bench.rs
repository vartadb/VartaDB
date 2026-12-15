//! M14 Temporal Snapshots & CoW Branches Scalability Benchmark (`10k` / `100k`).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::Instant;
use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::Params;
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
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
    let records: i64 = std::env::var("M14_BENCH_RECORDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10_000);
    let data_dir = std::env::temp_dir().join(format!("vartadb_m14_bench_{}", std::process::id()));
    let key = EncryptionKey::from_bytes([0x31u8; 32]);
    let pass = SecretString::new("M14BenchPass#2026!");
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                max_frame_bytes: 64 * 1024 * 1024,
                ..DiskConfig::default()
            },
        },
        txn_config: TxnConfig {
            max_branches: 64,
            max_branch_bytes: 128 * 1024 * 1024,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let eng = Engine::open(cfg.clone()).await.unwrap();
    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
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

    // Seed in batches of 500 via SessionTransaction for fast setup
    let seed_t0 = Instant::now();
    for batch_start in (0..records).step_by(500) {
        let mut tx = sess
            .begin_with_isolation(varta_core::IsolationLevel::SnapshotIsolation)
            .await
            .unwrap();
        let batch_end = (batch_start + 500).min(records);
        for i in batch_start..batch_end {
            tx.query_with_language(
                &format!("INSERT INTO bench_kv (id, payload) VALUES ({i}, 'base_payload_{i:06}_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx');"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
    }
    let seed_s = seed_t0.elapsed().as_secs_f64();
    let rss_base = current_rss_kib().unwrap_or(0);
    println!("M14_BENCH records={records} seed_s={seed_s:.2} base_rss_kib={rss_base}");

    for branch_count in [0usize, 1, 4, 16] {
        let existing = sess.list_branches().unwrap().len();
        let mut create_us_sum = 0.0;
        let mut created_here = 0usize;
        for b in existing..branch_count {
            let ct = Instant::now();
            sess.create_branch(&format!("b_{b}"), None).unwrap();
            create_us_sum += ct.elapsed().as_secs_f64() * 1e6;
            created_here += 1;
            for k in 0..50_i64 {
                let sql = format!(
                    "UPDATE bench_kv SET payload = 'branch_{b}_{k:04}_yyyyyyyyyyyyyyyyyyyyyyyyyyyy' WHERE id = {k};"
                );
                sess.query_on_branch(&format!("b_{b}"), &sql, Params::new(), QueryLanguage::Sql)
                    .await
                    .unwrap();
            }
        }
        let avg_create_us = if created_here > 0 {
            create_us_sum / created_here as f64
        } else {
            0.0
        };

        let t0 = Instant::now();
        for i in 0..500_i64 {
            let id = i % records;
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
            "branches={branch_count} avg_create_us={avg_create_us:.1} ops=1000 elapsed_s={elapsed:.4} throughput_ops_s={ops_per_sec:.1} rss_kib={rss} rss_delta_kib={}",
            rss.saturating_sub(rss_base)
        );
    }

    let ckpt_t0 = Instant::now();
    let _ = sess.checkpoint().await.unwrap();
    let ckpt_ms = ckpt_t0.elapsed().as_millis();
    let ckpt_bytes: u64 = std::fs::read_dir(&data_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("checkpoint") || n.starts_with("ckpt"))
        })
        .filter_map(|e| e.metadata().ok().map(|m| m.len()))
        .sum();

    let mut drop_us_sum = 0.0;
    let active_branches = sess.list_branches().unwrap();
    let dropped_n = active_branches.len();
    for b in active_branches {
        let dt = Instant::now();
        sess.drop_branch(&b.name).unwrap();
        drop_us_sum += dt.elapsed().as_secs_f64() * 1e6;
    }
    let avg_drop_us = drop_us_sum / dropped_n.max(1) as f64;
    let reclaimed = eng.gc_versions().unwrap();
    let rss_after_gc = current_rss_kib().unwrap_or(0);
    drop(sess);
    drop(eng);

    let rec_t0 = Instant::now();
    let eng2 = Engine::open(cfg).await.unwrap();
    let rec_ms = rec_t0.elapsed().as_millis();
    drop(eng2);

    let _ = std::fs::remove_dir_all(&data_dir);
    println!(
        "M14_BENCH_SUMMARY records={records} avg_drop_us={avg_drop_us:.1} reclaimed_versions={reclaimed} ckpt_ms={ckpt_ms} ckpt_bytes={ckpt_bytes} reopen_ms={rec_ms} rss_after_gc_kib={rss_after_gc}"
    );
}
