//! M14 Full-Engine Sustained Branch & Temporal Soak (`3,600s` default).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use varta_core::{
    CdcConfig, CdcDurabilityMode, DurabilityMode, Engine, EngineConfig, IsolationLevel,
    QueryLanguage,
};
use varta_query::Params;
use varta_security::{
    AuditConfig, AuditDurabilityMode, AuditSyncPolicy, Credentials, EncryptionKey, SecretString,
};
use varta_storage::DiskConfig;
use varta_txn::TxnConfig;
use varta_types::ErrorCode;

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
    let soak_secs: u64 = std::env::var("M14_SOAK_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3600);
    let data_dir = std::env::temp_dir().join(format!("vartadb_m14_soak_{}", std::process::id()));
    let key = EncryptionKey::from_bytes([0x61u8; 32]);
    let pass = SecretString::new("M14SoakPass#2026!");

    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key.clone()),
                max_frame_bytes: 256 * 1024 * 1024,
                ..DiskConfig::default()
            },
        },
        txn_config: TxnConfig {
            max_branches: 16,
            max_branch_bytes: 32 * 1024 * 1024,
            max_temporal_pins: 32,
            temporal_retention_seqs: 64,
            ..TxnConfig::default()
        },
        security_config: varta_security::SecurityConfig {
            token_ttl: Duration::from_secs(7200),
            ..varta_security::SecurityConfig::default()
        },
        audit_config: Some(AuditConfig {
            max_in_memory_entries: 64,
            max_in_memory_bytes: 128 * 1024,
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(data_dir.join("audit")),
            encryption_key: Some(key.clone()),
            max_segment_bytes: 256 * 1024,
            max_retained_segments: 32,
            sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
        }),
        cdc_config: Some(CdcConfig {
            max_memory_events: 512,
            max_memory_bytes: 512 * 1024,
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(data_dir.join("cdc")),
            encryption_key: Some(key),
            max_segment_bytes: 256 * 1024,
            max_retained_segments: 32,
            ..CdcConfig::default()
        }),
        ..EngineConfig::default()
    };

    let eng = Arc::new(Engine::open(cfg.clone()).await.unwrap());
    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE soak_kv (id BIGINT PRIMARY KEY, val BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for i in 0..200_i64 {
        sess.query_with_language(
            &format!("INSERT INTO soak_kv (id, val) VALUES ({i}, {i});"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    for b in 0..4 {
        sess.create_branch(&format!("steady_b{b}"), None).unwrap();
    }

    let stop = Arc::new(AtomicBool::new(false));
    let committed_main = Arc::new(AtomicU64::new(0));
    let committed_branch = Arc::new(AtomicU64::new(0));
    let temporal_reads = Arc::new(AtomicU64::new(0));
    let expected_conflicts = Arc::new(AtomicU64::new(0));
    let quota_rejections = Arc::new(AtomicU64::new(0));
    let unexpected_errors = Arc::new(AtomicU64::new(0));
    let branches_cycled = Arc::new(AtomicU64::new(0));
    let gc_reclaimed_total = Arc::new(AtomicU64::new(0));

    let mut workers = Vec::new();
    for w in 0..4 {
        let eng_w = Arc::clone(&eng);
        let pass_w = pass.clone();
        let stop_w = Arc::clone(&stop);
        let cm = Arc::clone(&committed_main);
        let cb = Arc::clone(&committed_branch);
        let tr = Arc::clone(&temporal_reads);
        let ec = Arc::clone(&expected_conflicts);
        let qr = Arc::clone(&quota_rejections);
        let ue = Arc::clone(&unexpected_errors);
        workers.push(tokio::spawn(async move {
            let mut s = eng_w
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: pass_w.clone(),
                })
                .await
                .unwrap();
            let mut iter = 0_u64;
            while !stop_w.load(Ordering::Relaxed) {
                iter += 1;
                if iter.is_multiple_of(500) {
                    if let Ok(ns) = eng_w
                        .authenticate(Credentials {
                            username: "owner".to_string(),
                            password: pass_w.clone(),
                        })
                        .await
                    {
                        s = ns;
                    }
                }
                let id = ((w as u64 * 50 + (iter % 50)) % 200) as i64;
                let branch = format!("steady_b{w}");
                // 1. Main SSI write
                match s.begin_with_isolation(IsolationLevel::Serializable).await {
                    Ok(mut tx) => {
                        let _ = tx
                            .query_with_language(
                                &format!("SELECT val FROM soak_kv WHERE id = {id};"),
                                Params::new(),
                                QueryLanguage::Sql,
                            )
                            .await;
                        let upd = tx
                            .query_with_language(
                                &format!("UPDATE soak_kv SET val = {iter} WHERE id = {id};"),
                                Params::new(),
                                QueryLanguage::Sql,
                            )
                            .await;
                        if upd.is_ok() {
                            match tx.commit().await {
                                Ok(_) => {
                                    cm.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(e) if e.code == ErrorCode::Conflict => {
                                    ec.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(_) => {
                                    ue.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    Err(e) if e.code == ErrorCode::ResourceLimit => {
                        qr.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(_) => {
                        ue.fetch_add(1, Ordering::Relaxed);
                    }
                }
                // 2. Branch-specific update
                match s
                    .query_on_branch(
                        &branch,
                        &format!("UPDATE soak_kv SET val = {iter} WHERE id = {id};"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                {
                    Ok(_) => {
                        cb.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) if e.code == ErrorCode::Conflict => {
                        ec.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) if e.code == ErrorCode::ResourceLimit => {
                        qr.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(_) => {
                        ue.fetch_add(1, Ordering::Relaxed);
                    }
                }
                // 3. Temporal AS OF query
                if iter.is_multiple_of(5) {
                    let seq = eng_w.cdc_stats().map(|c| c.latest_seq).unwrap_or(1).max(1);
                    match s
                        .query_with_language(
                            &format!(
                                "SELECT val FROM soak_kv AS OF SYSTEM TIME {seq} WHERE id = {id};"
                            ),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await
                    {
                        Ok(_) => {
                            tr.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) if e.code == ErrorCode::InvalidQuery => {}
                        Err(_) => {
                            ue.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        }));
    }

    // Lifecycle & GC coordinator loop
    let start = Instant::now();
    let mut last_log = Instant::now();
    let mut cycle = 0_u64;
    let mut peak_rss = current_rss_kib().unwrap_or(0);
    while start.elapsed() < Duration::from_secs(soak_secs) {
        tokio::time::sleep(Duration::from_secs(2)).await;
        cycle += 1;
        let bname = format!("eph_{cycle}");
        if sess.create_branch(&bname, None).is_ok() {
            let _ = sess
                .query_on_branch(
                    &bname,
                    &format!("UPDATE soak_kv SET val = {cycle} WHERE id = 1;"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await;
            let _ = sess.drop_branch(&bname);
            branches_cycled.fetch_add(1, Ordering::Relaxed);
        }
        if cycle.is_multiple_of(5) {
            if let Ok(pid) = sess.pin_temporal_seq(1) {
                let _ = sess.unpin_temporal(pid);
            }
            if let Ok(rec) = eng.gc_versions() {
                gc_reclaimed_total.fetch_add(rec as u64, Ordering::Relaxed);
            }
        }
        if let Some(r) = current_rss_kib() {
            peak_rss = peak_rss.max(r);
        }
        if last_log.elapsed() >= Duration::from_secs(300) {
            println!(
                "M14_SOAK_PROGRESS elapsed_s={:.1} main_commits={} branch_commits={} temporal_reads={} conflicts={} unexpected_errors={} peak_rss_kib={peak_rss}",
                start.elapsed().as_secs_f64(),
                committed_main.load(Ordering::Relaxed),
                committed_branch.load(Ordering::Relaxed),
                temporal_reads.load(Ordering::Relaxed),
                expected_conflicts.load(Ordering::Relaxed),
                unexpected_errors.load(Ordering::Relaxed),
            );
            last_log = Instant::now();
        }
    }

    stop.store(true, Ordering::Relaxed);
    for w in workers {
        w.await.unwrap();
    }
    let elapsed_s = start.elapsed().as_secs_f64();
    let ckpt_t0 = Instant::now();
    let _ = sess.checkpoint().await.unwrap();
    let ckpt_ms = ckpt_t0.elapsed().as_millis();
    eng.verify_durable_audit_chain().unwrap();
    let cdc_stats = eng.cdc_stats().unwrap();
    drop(sess);
    drop(eng);

    // Reopen encrypted database and verify recovery
    let rec_t0 = Instant::now();
    let eng2 = Engine::open(cfg).await.unwrap();
    let rec_ms = rec_t0.elapsed().as_millis();
    eng2.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = eng2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let recovered_branches = sess2.list_branches().unwrap().len();
    eng2.verify_durable_audit_chain().unwrap();
    drop(sess2);
    drop(eng2);

    let _ = std::fs::remove_dir_all(&data_dir);
    println!(
        "M14_SOAK_FINAL elapsed_s={elapsed_s:.2} main_commits={} branch_commits={} temporal_reads={} branches_cycled={} gc_reclaimed={} conflicts={} quota_rejections={} unexpected_errors={} peak_rss_kib={peak_rss} ckpt_ms={ckpt_ms} reopen_ms={rec_ms} recovered_branches={recovered_branches} cdc_latest_seq={}",
        committed_main.load(Ordering::Relaxed),
        committed_branch.load(Ordering::Relaxed),
        temporal_reads.load(Ordering::Relaxed),
        branches_cycled.load(Ordering::Relaxed),
        gc_reclaimed_total.load(Ordering::Relaxed),
        expected_conflicts.load(Ordering::Relaxed),
        quota_rejections.load(Ordering::Relaxed),
        unexpected_errors.load(Ordering::Relaxed),
        cdc_stats.latest_seq,
    );
    assert_eq!(unexpected_errors.load(Ordering::Relaxed), 0);
    assert_eq!(recovered_branches, 4);
}
