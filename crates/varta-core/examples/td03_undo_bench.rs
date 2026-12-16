//! TD03 VartaUndo Controlled Performance Benchmark (`TD03-R05`).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;
use varta_core::{DurabilityMode, Engine, EngineConfig, IsolationLevel, QueryLanguage};
use varta_query::Params;
use varta_security::{Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::DiskConfig;

fn percentile(sorted: &[u128], p: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[allow(clippy::too_many_arguments)]
async fn run_undo_bench(
    name: &str,
    durable: bool,
    with_rule: bool,
    records_per_txn: usize,
    workers: usize,
    iters_per_worker: usize,
) {
    let dir =
        std::env::temp_dir().join(format!("vartadb_td03_bench_{name}_{}", std::process::id()));
    let cfg = if durable {
        EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(EncryptionKey::from_bytes([0x55u8; 32])),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        }
    } else {
        EngineConfig::default()
    };

    let eng = Engine::open(cfg).await.unwrap();
    let pass = SecretString::new("Td03BenchPass#2026!");
    let approver_pass = SecretString::new("Td03ApproverBench#2026!");
    eng.bootstrap_owner("owner", &pass).unwrap();
    let owner = Arc::new(
        eng.authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap(),
    );
    let mut grants = BTreeMap::new();
    grants.insert("*".to_string(), [Permission::Admin].into_iter().collect());
    owner
        .create_user("approver", &approver_pass, grants)
        .unwrap();
    let approver = Arc::new(
        eng.authenticate(Credentials {
            username: "approver".to_string(),
            password: approver_pass,
        })
        .await
        .unwrap(),
    );

    owner
        .query_with_language(
            "CREATE TABLE u_bench (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let total_rows = (workers * records_per_txn).max(records_per_txn);
    for i in 0..total_rows {
        owner
            .query_with_language(
                &format!("INSERT INTO u_bench (_id, bal) VALUES ('b{i}', 1000);"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }
    if with_rule {
        owner
            .create_rule("u_bench_pos", "SELECT FALSE FROM u_bench WHERE bal < 0")
            .unwrap();
    }

    let t0 = Instant::now();
    let mut handles = Vec::with_capacity(workers);
    for w in 0..workers {
        let ow = Arc::clone(&owner);
        let ap = Arc::clone(&approver);
        handles.push(tokio::spawn(async move {
            let mut lats_prv = Vec::with_capacity(iters_per_worker);
            let mut lats_app = Vec::with_capacity(iters_per_worker);
            let mut lats_exe = Vec::with_capacity(iters_per_worker);
            let mut lats_e2e = Vec::with_capacity(iters_per_worker);
            let mut commits = 0usize;
            let mut aborts = 0usize;
            for i in 0..iters_per_worker {
                let mut tx = ow
                    .begin_with_isolation(IsolationLevel::Serializable)
                    .await
                    .unwrap();
                for r in 0..records_per_txn {
                    let idx = w * records_per_txn + r;
                    tx.query_with_language(
                        &format!(
                            "UPDATE u_bench SET bal = {} WHERE _id = 'b{idx}';",
                            2000 + i
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                }
                let Ok(target_seq) = tx.commit().await else {
                    aborts += 1;
                    continue;
                };

                let e2e_t0 = Instant::now();
                let p_t0 = Instant::now();
                let prv = ow
                    .preview_undo(target_seq, None, None, (i as u64 + 1) * 10)
                    .unwrap();
                lats_prv.push(p_t0.elapsed().as_micros());

                let a_t0 = Instant::now();
                ap.approve_undo(&prv.undo_preview_id, (i as u64 + 1) * 10 + 1)
                    .unwrap();
                lats_app.push(a_t0.elapsed().as_micros());

                let x_t0 = Instant::now();
                match ow.execute_undo(
                    &prv.undo_preview_id,
                    &format!("bench-{w}-{i}"),
                    (i as u64 + 1) * 10 + 2,
                ) {
                    Ok(_) => {
                        lats_exe.push(x_t0.elapsed().as_micros());
                        lats_e2e.push(e2e_t0.elapsed().as_micros());
                        commits += 1;
                    }
                    Err(_) => {
                        aborts += 1;
                    }
                }
            }
            (lats_prv, lats_app, lats_exe, lats_e2e, commits, aborts)
        }));
    }

    let (mut all_prv, mut all_app, mut all_exe, mut all_e2e) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut commits, mut aborts) = (0usize, 0usize);
    for h in handles {
        let (p, a, x, e, c, ab) = h.await.unwrap();
        all_prv.extend(p);
        all_app.extend(a);
        all_exe.extend(x);
        all_e2e.extend(e);
        commits += c;
        aborts += ab;
    }
    let elapsed_s = t0.elapsed().as_secs_f64();
    all_prv.sort_unstable();
    all_app.sort_unstable();
    all_exe.sort_unstable();
    all_e2e.sort_unstable();
    println!(
        "profile={name} durable={durable} rule={with_rule} recs={records_per_txn} writers={workers} commits={commits} aborts={aborts} ops_per_sec={:.1} prv_p50_us={} app_p50_us={} exe_p50_us={} e2e_p50_us={} e2e_p95_us={} e2e_p99_us={} e2e_p999_us={}",
        commits as f64 / elapsed_s,
        percentile(&all_prv, 0.50),
        percentile(&all_app, 0.50),
        percentile(&all_exe, 0.50),
        percentile(&all_e2e, 0.50),
        percentile(&all_e2e, 0.95),
        percentile(&all_e2e, 0.99),
        percentile(&all_e2e, 0.999),
    );
    if durable {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::main]
async fn main() {
    for rep in 1..=3 {
        println!("--- repetition {rep}/3 ---");
        run_undo_bench("mem_0rule_1rec_1w", false, false, 1, 1, 50).await;
        run_undo_bench("disk_0rule_1rec_1w", true, false, 1, 1, 30).await;
        run_undo_bench("mem_rule_1rec_1w", false, true, 1, 1, 50).await;
        run_undo_bench("disk_rule_1rec_1w", true, true, 1, 1, 30).await;
        run_undo_bench("mem_rule_10rec_1w", false, true, 10, 1, 20).await;
        run_undo_bench("mem_rule_100rec_1w", false, true, 100, 1, 10).await;
        run_undo_bench("mem_rule_1000rec_1w", false, true, 1000, 1, 3).await;
        run_undo_bench("mem_rule_1rec_4w", false, true, 1, 4, 25).await;
        run_undo_bench("mem_rule_1rec_8w", false, true, 1, 8, 15).await;
        run_undo_bench("mem_rule_1rec_16w", false, true, 1, 16, 10).await;
    }
}
