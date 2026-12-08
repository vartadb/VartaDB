//! Reproducible P1 benchmark harness for VartaDB (Memory vs Disk synchronous).
//!
//! Run with: `cargo run --release --example p1_bench -p varta-core`

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use uuid::Uuid;
use varta_core::{DurabilityMode, Engine, EngineConfig, Session};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::Value;

fn percentile_us(sorted_us: &[u64], pct: f64) -> u64 {
    if sorted_us.is_empty() {
        return 0;
    }
    let idx = ((sorted_us.len() as f64 - 1.0) * pct).round() as usize;
    sorted_us[idx.min(sorted_us.len() - 1)]
}

async fn bench_pk_reads(
    session: Arc<Session>,
    total_docs: usize,
    clients: usize,
    ops_per_client: usize,
) -> (f64, u64, u64) {
    let start = Instant::now();
    let mut handles = Vec::with_capacity(clients);
    for c in 0..clients {
        let s = Arc::clone(&session);
        handles.push(tokio::spawn(async move {
            let mut lats = Vec::with_capacity(ops_per_client);
            for i in 0..ops_per_client {
                let id = format!("doc_{:06}", (c * 131 + i) % total_docs);
                let mut params = BTreeMap::new();
                params.insert("id".to_string(), Value::String(id));
                let t0 = Instant::now();
                let _ = s.query("items.get($id)", params).await.expect("get");
                lats.push(t0.elapsed().as_micros() as u64);
            }
            lats
        }));
    }
    let mut all_lats = Vec::with_capacity(clients * ops_per_client);
    for h in handles {
        all_lats.extend(h.await.expect("join"));
    }
    let elapsed = start.elapsed().as_secs_f64();
    all_lats.sort_unstable();
    let ops_s = (all_lats.len() as f64) / elapsed;
    (
        ops_s,
        percentile_us(&all_lats, 0.50),
        percentile_us(&all_lats, 0.99),
    )
}

#[tokio::main]
async fn main() {
    let total_docs = 2_000usize;
    let payload = "x".repeat(900);

    // 1. Memory profile benchmark
    let mem_engine = Engine::open(EngineConfig::default())
        .await
        .expect("open mem");
    let pw = SecretString::new("BenchPass!123");
    mem_engine.bootstrap_owner("bench", &pw).expect("boot");
    let mem_sess = Arc::new(
        mem_engine
            .authenticate(Credentials {
                username: "bench".to_string(),
                password: pw.clone(),
            })
            .await
            .expect("auth"),
    );
    mem_sess
        .query("create collection items", BTreeMap::new())
        .await
        .expect("coll");
    mem_sess
        .query("create index items.n", BTreeMap::new())
        .await
        .expect("idx");
    for i in 0..total_docs {
        let mut params = BTreeMap::new();
        params.insert("id".to_string(), Value::String(format!("doc_{i:06}")));
        params.insert("n".to_string(), Value::Int(i as i64));
        params.insert("pad".to_string(), Value::String(payload.clone()));
        mem_sess
            .query(
                r#"items.insert({ "_id": $id, "n": $n, "pad": $pad })"#,
                params,
            )
            .await
            .expect("ins");
    }

    let (mem_ops, mem_p50, mem_p99) =
        bench_pk_reads(Arc::clone(&mem_sess), total_docs, 32, 200).await;
    println!(
        "Memory PK read (32 clients): {:.0} ops/s | p50={} us | p99={} us",
        mem_ops, mem_p50, mem_p99
    );

    // Indexed range scan (100 results)
    let mut range_lats = Vec::with_capacity(50);
    for _ in 0..50 {
        let t0 = Instant::now();
        let _ = mem_sess
            .query(
                "items.where(n >= 100 and n < 200).limit(100)",
                BTreeMap::new(),
            )
            .await
            .expect("range");
        range_lats.push(t0.elapsed().as_micros() as u64);
    }
    range_lats.sort_unstable();
    println!(
        "Indexed range (100 results): p50={} us | p99={} us",
        percentile_us(&range_lats, 0.50),
        percentile_us(&range_lats, 0.99)
    );

    // 2. Disk synchronous profile benchmark
    let disk_dir = std::env::temp_dir().join(format!("vartadb_bench_{}", Uuid::new_v4()));
    let disk_engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: disk_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(EncryptionKey::generate()),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .expect("open disk");
    disk_engine.bootstrap_owner("bench", &pw).expect("boot");
    let disk_sess = Arc::new(
        disk_engine
            .authenticate(Credentials {
                username: "bench".to_string(),
                password: pw,
            })
            .await
            .expect("auth"),
    );
    disk_sess
        .query("create collection items", BTreeMap::new())
        .await
        .expect("coll");

    let write_start = Instant::now();
    let mut write_handles = Vec::with_capacity(8);
    for c in 0..8usize {
        let s = Arc::clone(&disk_sess);
        let pad = payload.clone();
        write_handles.push(tokio::spawn(async move {
            let mut lats = Vec::with_capacity(20);
            for i in 0..20usize {
                let mut params = BTreeMap::new();
                params.insert(
                    "id".to_string(),
                    Value::String(format!("doc_{:06}", c * 20 + i)),
                );
                params.insert("pad".to_string(), Value::String(pad.clone()));
                let t0 = Instant::now();
                s.query(r#"items.insert({ "_id": $id, "pad": $pad })"#, params)
                    .await
                    .expect("sync write");
                lats.push(t0.elapsed().as_micros() as u64);
            }
            lats
        }));
    }
    let mut write_lats = Vec::new();
    for h in write_handles {
        write_lats.extend(h.await.expect("join"));
    }
    let write_elapsed = write_start.elapsed().as_secs_f64();
    write_lats.sort_unstable();
    println!(
        "Disk sync single-record write (8 clients): {:.0} ops/s | p50={} us | p99={} us",
        (write_lats.len() as f64) / write_elapsed,
        percentile_us(&write_lats, 0.50),
        percentile_us(&write_lats, 0.99)
    );

    let (disk_ops, disk_p50, disk_p99) = bench_pk_reads(Arc::clone(&disk_sess), 160, 32, 100).await;
    println!(
        "Disk warm PK read (32 clients): {:.0} ops/s | p50={} us | p99={} us",
        disk_ops, disk_p50, disk_p99
    );

    disk_engine.shutdown();
    let _ = Duration::from_secs(0);
    let _ = fs::remove_dir_all(&disk_dir);
}
