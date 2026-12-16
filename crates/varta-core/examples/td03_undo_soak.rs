//! TD03 Full-Engine Sustained VartaUndo Soak — Profile A (`3,600s` default).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use varta_core::{
    CdcConfig, CdcDurabilityMode, DurabilityMode, Engine, EngineConfig, IsolationLevel,
    QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AuditConfig, AuditDurabilityMode, AuditSyncPolicy, Credentials, EncryptionKey, Permission,
    SecretString,
};
use varta_storage::DiskConfig;
use varta_txn::TxnConfig;
use varta_types::{ErrorCode, Value};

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

fn percentile(sorted: &[u128], p: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

fn record_unexpected(
    site: &str,
    err: Option<&varta_types::VartaError>,
    elapsed_s: u64,
    ue: &AtomicU64,
    samples: &std::sync::Mutex<Vec<String>>,
    code_counts: &std::sync::Mutex<BTreeMap<String, u64>>,
) {
    ue.fetch_add(1, Ordering::Relaxed);
    let code_key = err.map_or_else(|| "UnexpectedOk".to_string(), |e| format!("{:?}", e.code));
    if let Ok(mut cc) = code_counts.lock() {
        *cc.entry(format!("{site}:{code_key}")).or_insert(0) += 1;
    }
    if let Ok(mut s) = samples.lock() {
        if s.len() < 20 {
            let msg = err.map_or_else(
                || "unexpected Ok".to_string(),
                |e| e.message.chars().take(160).collect(),
            );
            s.push(format!("[{elapsed_s}s] {site} {code_key}: {msg}"));
        }
    }
}

#[tokio::main]
async fn main() {
    let soak_secs: u64 = std::env::var("TD03_SOAK_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3600);
    let data_dir = std::env::temp_dir().join(format!("vartadb_td03_soak_{}", std::process::id()));
    let key = EncryptionKey::from_bytes([0x91u8; 32]);
    let pass = SecretString::new("Td03SoakPass#2026!");
    let approver_pass = SecretString::new("Td03ApproverSoak#2026!");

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
    let owner = Arc::new(
        eng.authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap(),
    );
    let mut admin_grants = BTreeMap::new();
    admin_grants.insert("*".to_string(), [Permission::Admin].into_iter().collect());
    owner
        .create_user("approver", &approver_pass, admin_grants)
        .unwrap();
    let approver = Arc::new(
        eng.authenticate(Credentials {
            username: "approver".to_string(),
            password: approver_pass.clone(),
        })
        .await
        .unwrap(),
    );

    owner
        .query_with_language(
            "CREATE TABLE accounts (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    for i in 0..20 {
        owner
            .query_with_language(
                &format!("INSERT INTO accounts (_id, bal) VALUES ('a{i}', 1000);"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }
    owner
        .create_rule(
            "acct_non_negative",
            "SELECT FALSE FROM accounts WHERE bal < 0",
        )
        .unwrap();
    owner
        .create_rule(
            "acct_total_floor",
            "SELECT FALSE FROM accounts HAVING SUM(bal) < 10000",
        )
        .unwrap();

    owner.create_branch("branch_soak_0", None).unwrap();
    let active_branch = Arc::new(RwLock::new("branch_soak_0".to_string()));

    let stop = Arc::new(AtomicBool::new(false));
    let logical_ops = Arc::new(AtomicU64::new(0));
    let tx_attempts = Arc::new(AtomicU64::new(0));
    let normal_commits = Arc::new(AtomicU64::new(0));
    let undo_commits = Arc::new(AtomicU64::new(0));
    let rule_rejections = Arc::new(AtomicU64::new(0));
    let serialization_aborts = Arc::new(AtomicU64::new(0));
    let retries = Arc::new(AtomicU64::new(0));
    let undo_conflicts = Arc::new(AtomicU64::new(0));
    let unexpected_errors = Arc::new(AtomicU64::new(0));
    let error_samples = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let error_code_counts = Arc::new(std::sync::Mutex::new(BTreeMap::<String, u64>::new()));
    let start_instant = Instant::now();
    let per_worker_commits = Arc::new([
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
    ]);
    let last_undo_info = Arc::new(std::sync::Mutex::new(Option::<(String, String, u64)>::None));
    let peak_rss = Arc::new(AtomicU64::new(current_rss_kib().unwrap_or(0)));
    let lat_samples = Arc::new(std::sync::Mutex::new(Vec::<u128>::new()));

    let mut handles = Vec::new();
    for worker in 0..4usize {
        let s = Arc::clone(&owner);
        let ap = Arc::clone(&approver);
        let br = Arc::clone(&active_branch);
        let st = Arc::clone(&stop);
        let lo = Arc::clone(&logical_ops);
        let ta = Arc::clone(&tx_attempts);
        let nc = Arc::clone(&normal_commits);
        let uc = Arc::clone(&undo_commits);
        let rr = Arc::clone(&rule_rejections);
        let sa = Arc::clone(&serialization_aborts);
        let rt = Arc::clone(&retries);
        let ucf = Arc::clone(&undo_conflicts);
        let ue = Arc::clone(&unexpected_errors);
        let es = Arc::clone(&error_samples);
        let ecc = Arc::clone(&error_code_counts);
        let si = start_instant;
        let pwc = Arc::clone(&per_worker_commits);
        let lui = Arc::clone(&last_undo_info);
        let ls = Arc::clone(&lat_samples);

        handles.push(tokio::spawn(async move {
            let mut rng = 0x9E37_79B9_7F4A_7C15u64 ^ (worker as u64 + 1);
            let mut step = 0u64;
            while !st.load(Ordering::Relaxed) {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                step += 1;
                lo.fetch_add(1, Ordering::Relaxed);
                let op_t0 = Instant::now();

                if step.is_multiple_of(8) {
                    // Dedicated undo cycle on worker's own key
                    let key_id = format!("a{}", worker * 5 + ((rng % 4) as usize));
                    let bal = 1000 + ((rng % 50) as i64);
                    ta.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut tx) = s.begin_with_isolation(IsolationLevel::Serializable).await {
                        if tx
                            .query_with_language(
                                &format!("UPDATE accounts SET bal = {bal} WHERE _id = '{key_id}';"),
                                Params::new(),
                                QueryLanguage::Sql,
                            )
                            .await
                            .is_ok()
                        {
                            if let Ok(target_seq) = tx.commit().await {
                                nc.fetch_add(1, Ordering::Relaxed);
                                pwc[worker].fetch_add(1, Ordering::Relaxed);
                                ta.fetch_add(1, Ordering::Relaxed);
                                let now_ms = step * 100 + worker as u64;
                                match s.preview_undo(target_seq, None, None, now_ms) {
                                    Ok(prv) => {
                                        if ap.approve_undo(&prv.undo_preview_id, now_ms + 1).is_ok()
                                        {
                                            let req_id = format!("soak-undo-{worker}-{step}");
                                            match s.execute_undo(
                                                &prv.undo_preview_id,
                                                &req_id,
                                                now_ms + 2,
                                            ) {
                                                Ok(out) => {
                                                    uc.fetch_add(1, Ordering::Relaxed);
                                                    pwc[worker].fetch_add(1, Ordering::Relaxed);
                                                    if let Ok(mut g) = lui.lock() {
                                                        *g = Some((
                                                            prv.undo_preview_id,
                                                            req_id,
                                                            out.compensating_commit_seq,
                                                        ));
                                                    }
                                                }
                                                Err(e)
                                                    if matches!(
                                                        e.code,
                                                        ErrorCode::Conflict
                                                            | ErrorCode::ConstraintViolation
                                                            | ErrorCode::SnapshotExpired
                                                    ) =>
                                                {
                                                    ucf.fetch_add(1, Ordering::Relaxed);
                                                }
                                                Err(e) => {
                                                    record_unexpected(
                                                        "execute_undo",
                                                        Some(&e),
                                                        si.elapsed().as_secs(),
                                                        &ue,
                                                        &es,
                                                        &ecc,
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    Err(e)
                                        if matches!(
                                            e.code,
                                            ErrorCode::SnapshotExpired | ErrorCode::Conflict
                                        ) =>
                                    {
                                        ucf.fetch_add(1, Ordering::Relaxed);
                                    }
                                    Err(e) => {
                                        record_unexpected(
                                            "preview_undo",
                                            Some(&e),
                                            si.elapsed().as_secs(),
                                            &ue,
                                            &es,
                                            &ecc,
                                        );
                                    }
                                }
                            } else {
                                sa.fetch_add(1, Ordering::Relaxed);
                            }
                        } else {
                            tx.rollback();
                            sa.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                } else if step.is_multiple_of(11) {
                    // Intentional rule rejection
                    ta.fetch_add(1, Ordering::Relaxed);
                    let key_id = format!("a{}", rng % 20);
                    match s
                        .query_with_language(
                            &format!("UPDATE accounts SET bal = $1 WHERE _id = '{key_id}';"),
                            Params::from([("1".to_string(), Value::Int(-25))]),
                            QueryLanguage::Sql,
                        )
                        .await
                    {
                        Err(e) if e.code == ErrorCode::ConstraintViolation => {
                            rr.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) if e.code == ErrorCode::Conflict => {
                            sa.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => {
                            record_unexpected(
                                "rule_rejection_query",
                                Some(&e),
                                si.elapsed().as_secs(),
                                &ue,
                                &es,
                                &ecc,
                            );
                        }
                        Ok(_) => {
                            record_unexpected(
                                "rule_rejection_query",
                                None,
                                si.elapsed().as_secs(),
                                &ue,
                                &es,
                                &ecc,
                            );
                        }
                    }
                } else if step.is_multiple_of(7) {
                    // Branch write
                    ta.fetch_add(1, Ordering::Relaxed);
                    let branch_name = br.read().unwrap().clone();
                    let key_id = format!("a{}", rng % 20);
                    let bal = 1000 + ((rng % 80) as i64);
                    match s
                        .query_on_branch(
                            &branch_name,
                            &format!("UPDATE accounts SET bal = {bal} WHERE _id = '{key_id}';"),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await
                    {
                        Ok(_) => {
                            nc.fetch_add(1, Ordering::Relaxed);
                            pwc[worker].fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) if matches!(e.code, ErrorCode::Conflict | ErrorCode::NotFound) => {
                            sa.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => {
                            record_unexpected(
                                "branch_write",
                                Some(&e),
                                si.elapsed().as_secs(),
                                &ue,
                                &es,
                                &ecc,
                            );
                        }
                    }
                } else {
                    // Normal Serializable write with retry
                    let key_id = format!("a{}", rng % 20);
                    let bal = 1000 + ((rng % 50) as i64);
                    for attempt in 0..3 {
                        ta.fetch_add(1, Ordering::Relaxed);
                        if attempt > 0 {
                            rt.fetch_add(1, Ordering::Relaxed);
                        }
                        match s.begin_with_isolation(IsolationLevel::Serializable).await {
                            Ok(mut tx) => {
                                if tx
                                    .query_with_language(
                                        &format!(
                                            "UPDATE accounts SET bal = {bal} WHERE _id = '{key_id}';"
                                        ),
                                        Params::new(),
                                        QueryLanguage::Sql,
                                    )
                                    .await
                                    .is_ok()
                                {
                                    match tx.commit().await {
                                        Ok(_) => {
                                            nc.fetch_add(1, Ordering::Relaxed);
                                            pwc[worker].fetch_add(1, Ordering::Relaxed);
                                            break;
                                        }
                                        Err(e) if e.code == ErrorCode::Conflict => {
                                            sa.fetch_add(1, Ordering::Relaxed);
                                        }
                                        Err(e) => {
                                            record_unexpected(
                                                "normal_commit",
                                                Some(&e),
                                                si.elapsed().as_secs(),
                                                &ue,
                                                &es,
                                                &ecc,
                                            );
                                            break;
                                        }
                                    }
                                } else {
                                    tx.rollback();
                                    sa.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                            Err(e) => {
                                record_unexpected(
                                    "normal_begin",
                                    Some(&e),
                                    si.elapsed().as_secs(),
                                    &ue,
                                    &es,
                                    &ecc,
                                );
                                break;
                            }
                        }
                    }
                }
                if step.is_multiple_of(25) {
                    if let Ok(mut guard) = ls.lock() {
                        if guard.len() < 10_000 {
                            guard.push(op_t0.elapsed().as_micros());
                        }
                    }
                }
                tokio::task::yield_now().await;
            }
        }));
    }

    let start = Instant::now();
    let mut next_gc = 10u64;
    let mut next_rotate = 180u64;
    let mut next_progress = 300u64;
    let mut branch_gen = 0u64;
    let mut gc_reclaimed = 0u64;

    while start.elapsed().as_secs() < soak_secs {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if let Some(rss) = current_rss_kib() {
            peak_rss.fetch_max(rss, Ordering::Relaxed);
        }
        let elapsed = start.elapsed().as_secs();
        if elapsed >= next_rotate {
            next_rotate += 180;
            let next_gen = branch_gen + 1;
            let next_name = format!("branch_soak_{next_gen}");
            if owner.create_branch(&next_name, None).is_ok() {
                let old = {
                    let mut g = active_branch.write().unwrap();
                    let prev = g.clone();
                    *g = next_name;
                    prev
                };
                let mut dropped = false;
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    match owner.drop_branch(&old) {
                        Ok(()) => {
                            dropped = true;
                            break;
                        }
                        Err(e) if e.code == ErrorCode::Conflict => continue,
                        Err(e) => {
                            record_unexpected(
                                "drop_branch",
                                Some(&e),
                                start.elapsed().as_secs(),
                                &unexpected_errors,
                                &error_samples,
                                &error_code_counts,
                            );
                            break;
                        }
                    }
                }
                if !dropped {
                    println!("TD03_SOAK_WARN failed to drop rotated branch {old} after retries");
                }
                branch_gen = next_gen;
            }
        }
        if elapsed >= next_gc {
            next_gc += 10;
            if let Ok(rec) = eng.gc_versions() {
                gc_reclaimed += rec as u64;
            }
        }
        if elapsed >= next_progress {
            next_progress += 300;
            let ecc_snap = error_code_counts
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            println!(
                "TD03_SOAK_PROGRESS elapsed_s={elapsed} normal_commits={} undo_commits={} undo_conflicts={} rule_rejections={} serialization_aborts={} unexpected_errors={} error_codes={ecc_snap:?} gc_reclaimed={gc_reclaimed} peak_rss_kib={}",
                normal_commits.load(Ordering::Relaxed),
                undo_commits.load(Ordering::Relaxed),
                undo_conflicts.load(Ordering::Relaxed),
                rule_rejections.load(Ordering::Relaxed),
                serialization_aborts.load(Ordering::Relaxed),
                unexpected_errors.load(Ordering::Relaxed),
                peak_rss.load(Ordering::Relaxed),
            );
            if let Ok(samples) = error_samples.lock() {
                for line in samples.iter() {
                    println!("  UNEXPECTED_ERR_SAMPLE: {line}");
                }
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    for h in handles {
        h.await.unwrap();
    }
    let elapsed_s = start.elapsed().as_secs_f64();

    let sum_rows = extract_rows(
        owner
            .query_with_language(
                "SELECT SUM(bal) AS total FROM accounts;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    let total_bal = match sum_rows[0].get("total") {
        Some(Value::Int(v)) => *v,
        other => panic!("unexpected total: {other:?}"),
    };
    assert!(total_bal >= 10_000);

    owner.checkpoint().await.unwrap();

    // Perform one final undo in the post-checkpoint WAL tail to verify post-recovery idempotency
    let mut tail_tx = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tail_tx
        .query_with_language(
            "UPDATE accounts SET bal = 1010 WHERE _id = 'a0';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let tail_seq = tail_tx.commit().await.unwrap();
    let tail_prv = owner.preview_undo(tail_seq, None, None, 800_000).unwrap();
    approver
        .approve_undo(&tail_prv.undo_preview_id, 800_001)
        .unwrap();
    let tail_out = owner
        .execute_undo(&tail_prv.undo_preview_id, "soak-tail-idem", 800_002)
        .unwrap();
    let last_undo = Some((
        tail_prv.undo_preview_id,
        "soak-tail-idem".to_string(),
        tail_out.compensating_commit_seq,
    ));

    let audit_before = eng.verify_audit_chain().is_ok();
    let cdc_before = eng.cdc_stats().map(|s| s.latest_seq).unwrap_or(0);
    let _ = last_undo_info;
    drop(owner);
    drop(approver);
    drop(eng);

    let reopen_t0 = Instant::now();
    let reopened = Engine::open(cfg).await.unwrap();
    let reopen_ms = reopen_t0.elapsed().as_millis();
    let _ = reopened.bootstrap_owner("owner", &pass);
    let r_owner = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let audit_after = reopened.verify_audit_chain().is_ok();
    let cdc_after = reopened.cdc_stats().map(|s| s.latest_seq).unwrap_or(0);

    // Post-recovery idempotency verification
    let mut post_recovery_idem_ok = true;
    if let Some((pid, req_id, comp_seq)) = last_undo {
        let replay = r_owner.execute_undo(&pid, &req_id, 999_999).unwrap();
        post_recovery_idem_ok = replay.compensating_commit_seq == comp_seq
            && reopened.cdc_stats().unwrap().latest_seq == cdc_after;
    }

    let mut lats = lat_samples.lock().unwrap().clone();
    lats.sort_unstable();
    let nc = normal_commits.load(Ordering::Relaxed);
    let uc = undo_commits.load(Ordering::Relaxed);
    let ue = unexpected_errors.load(Ordering::Relaxed);
    let w_commits: Vec<u64> = per_worker_commits
        .iter()
        .map(|a| a.load(Ordering::Relaxed))
        .collect();

    let ecc_final = error_code_counts
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if let Ok(samples) = error_samples.lock() {
        for line in samples.iter() {
            println!("  UNEXPECTED_ERR_SAMPLE: {line}");
        }
    }
    println!(
        "TD03_SOAK_COMPLETE duration_s={elapsed_s:.2} logical_ops={} tx_attempts={} normal_commits={nc} undo_commits={uc} undo_conflicts={} rule_rejections={} serialization_aborts={} retries={} unexpected_errors={ue} error_codes={ecc_final:?} throughput_ops_s={:.1} p50_us={} p95_us={} p99_us={} peak_rss_kib={} gc_reclaimed={gc_reclaimed} total_bal={total_bal} audit_before={audit_before} audit_after={audit_after} cdc_before={cdc_before} cdc_after={cdc_after} reopen_ms={reopen_ms} post_recovery_idem={post_recovery_idem_ok} worker_commits={w_commits:?}",
        logical_ops.load(Ordering::Relaxed),
        tx_attempts.load(Ordering::Relaxed),
        undo_conflicts.load(Ordering::Relaxed),
        rule_rejections.load(Ordering::Relaxed),
        serialization_aborts.load(Ordering::Relaxed),
        retries.load(Ordering::Relaxed),
        (nc + uc) as f64 / elapsed_s,
        percentile(&lats, 0.50),
        percentile(&lats, 0.95),
        percentile(&lats, 0.99),
        peak_rss.load(Ordering::Relaxed),
    );
    assert_eq!(ue, 0);
    assert!(audit_before && audit_after && post_recovery_idem_ok);
    assert!(w_commits.iter().all(|&c| c > 0));
    let _ = std::fs::remove_dir_all(&data_dir);
}
