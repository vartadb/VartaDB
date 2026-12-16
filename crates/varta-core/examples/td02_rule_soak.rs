//! TD02 Full-Engine Sustained VartaRules Soak — Profile A (`3,600s` default).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use varta_core::{
    parse_vql_contract_def, parse_vql_guarded_mutation, CdcConfig, CdcDurabilityMode,
    DurabilityMode, Engine, EngineConfig, IsolationLevel, QueryLanguage,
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

fn is_branch_quota_error(msg: &str) -> bool {
    msg.contains("branch '") && msg.contains("quota (") && msg.contains("bytes) exceeded")
}

#[tokio::main]
async fn main() {
    let soak_secs: u64 = std::env::var("TD02_SOAK_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3600);
    let data_dir = std::env::temp_dir().join(format!("vartadb_td02_soak_{}", std::process::id()));
    let key = EncryptionKey::from_bytes([0x72u8; 32]);
    let pass = SecretString::new("Td02SoakPass#2026!");
    let approver_pass = SecretString::new("Td02Approver#2026!");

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
    let sess = Arc::new(
        eng.authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap(),
    );
    let mut admin_grants = BTreeMap::new();
    admin_grants.insert("*".to_string(), [Permission::Admin].into_iter().collect());
    sess.create_user("approver", &approver_pass, admin_grants)
        .unwrap();
    let approver = Arc::new(
        eng.authenticate(Credentials {
            username: "approver".to_string(),
            password: approver_pass.clone(),
        })
        .await
        .unwrap(),
    );

    sess.query_with_language(
        "CREATE TABLE accounts (_id TEXT PRIMARY KEY, grp TEXT NOT NULL, bal INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE INDEX idx_acct_grp ON accounts (grp);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE TABLE scratch_rules (_id TEXT PRIMARY KEY, v INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    for i in 0..20 {
        sess.query_with_language(
            &format!("INSERT INTO accounts (_id, grp, bal) VALUES ('a{i}', 'core', 1000);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    sess.query_with_language(
        "INSERT INTO scratch_rules (_id, v) VALUES ('s1', 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    sess.create_rule(
        "acct_non_negative",
        "SELECT FALSE FROM accounts WHERE bal < 0",
    )
    .unwrap();
    sess.create_rule(
        "acct_total_floor",
        "SELECT FALSE FROM accounts HAVING SUM(bal) < 10000",
    )
    .unwrap();

    sess.create_branch("branch_soak_0", None).unwrap();
    let active_branch = Arc::new(RwLock::new("branch_soak_0".to_string()));

    let contract_def = parse_vql_contract_def(
        r#"
query acct_read(target_grp: string) -> List<{_id: string, bal: int}>:
    contract:
        access = read_only
        timeout = 500ms
        memory = 16MiB
        max_rows = 50
        max_scanned_rows = 500
    accounts.where(grp == $target_grp).select(_id, bal)
"#,
        1,
    )
    .unwrap();
    eng.register_query_contract(sess.principal(), contract_def)
        .unwrap();

    let gm_def = parse_vql_guarded_mutation(
        r#"
change gm_bump_a0:
    target:
        accounts.where(_id == "a0")
    action:
        update(bal = 1005)
    guard:
        max_affected = 5
        require_preview = true
        require_approval = true
        separation_of_duties = true
        preview_ttl_ms = 60000
"#,
        1,
    )
    .unwrap();
    eng.register_guarded_mutation(sess.principal(), gm_def)
        .unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let logical_ops = Arc::new(AtomicU64::new(0));
    let tx_attempts = Arc::new(AtomicU64::new(0));
    let committed_main = Arc::new(AtomicU64::new(0));
    let committed_branch = Arc::new(AtomicU64::new(0));
    let rule_rejections = Arc::new(AtomicU64::new(0));
    let serialization_aborts = Arc::new(AtomicU64::new(0));
    let retries = Arc::new(AtomicU64::new(0));
    let branch_quota_rejections = Arc::new(AtomicU64::new(0));
    let other_resource_limits = Arc::new(AtomicU64::new(0));
    let unexpected_errors = Arc::new(AtomicU64::new(0));
    let per_worker_commits = Arc::new([
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
    ]);
    let peak_rss = Arc::new(AtomicU64::new(current_rss_kib().unwrap_or(0)));
    let lat_samples = Arc::new(std::sync::Mutex::new(Vec::<u128>::new()));

    let mut handles = Vec::new();
    for worker in 0..4usize {
        let s = Arc::clone(&sess);
        let br = Arc::clone(&active_branch);
        let st = Arc::clone(&stop);
        let lo = Arc::clone(&logical_ops);
        let ta = Arc::clone(&tx_attempts);
        let cm_main = Arc::clone(&committed_main);
        let cm_br = Arc::clone(&committed_branch);
        let rr = Arc::clone(&rule_rejections);
        let sa = Arc::clone(&serialization_aborts);
        let rt = Arc::clone(&retries);
        let bqr = Arc::clone(&branch_quota_rejections);
        let orl = Arc::clone(&other_resource_limits);
        let ue = Arc::clone(&unexpected_errors);
        let pwc = Arc::clone(&per_worker_commits);
        let ls = Arc::clone(&lat_samples);

        handles.push(tokio::spawn(async move {
            let mut rng = 0x517C_C1B7_2722_0A95u64 ^ (worker as u64 + 1);
            let mut step = 0u64;
            while !st.load(Ordering::Relaxed) {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                step += 1;
                lo.fetch_add(1, Ordering::Relaxed);

                let op_t0 = Instant::now();
                if step.is_multiple_of(10) {
                    ta.fetch_add(1, Ordering::Relaxed);
                    let key_id = format!("a{}", rng % 20);
                    let res = s
                        .query_with_language(
                            &format!("UPDATE accounts SET bal = $1 WHERE _id = '{key_id}';"),
                            Params::from([("1".to_string(), Value::Int(-50))]),
                            QueryLanguage::Sql,
                        )
                        .await;
                    match res {
                        Err(e) if e.code == ErrorCode::ConstraintViolation => {
                            rr.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) if e.code == ErrorCode::Conflict => {
                            sa.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {
                            ue.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                } else if step.is_multiple_of(7) {
                    ta.fetch_add(1, Ordering::Relaxed);
                    let branch_name = br.read().unwrap().clone();
                    let key_id = format!("a{}", rng % 20);
                    let bal = 1000 + ((rng % 100) as i64);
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
                            cm_br.fetch_add(1, Ordering::Relaxed);
                            pwc[worker].fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) if e.code == ErrorCode::Conflict => {
                            sa.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) if e.code == ErrorCode::ResourceLimit => {
                            if is_branch_quota_error(&e.message) {
                                bqr.fetch_add(1, Ordering::Relaxed);
                            } else {
                                orl.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        // Expected transient race during branch rotation drop
                        Err(e) if e.code == ErrorCode::NotFound => {}
                        Err(_) => {
                            ue.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                } else {
                    let key_id = format!("a{}", rng % 20);
                    let bal = 1000 + ((rng % 50) as i64);
                    for attempt in 0..3 {
                        ta.fetch_add(1, Ordering::Relaxed);
                        if attempt > 0 {
                            rt.fetch_add(1, Ordering::Relaxed);
                        }
                        match s
                            .begin_with_isolation(IsolationLevel::Serializable)
                            .await
                        {
                            Ok(mut tx) => {
                                let q = tx
                                    .query_with_language(
                                        &format!(
                                            "UPDATE accounts SET bal = {bal} WHERE _id = '{key_id}';"
                                        ),
                                        Params::new(),
                                        QueryLanguage::Sql,
                                    )
                                    .await;
                                match q {
                                    Ok(_) => match tx.commit().await {
                                        Ok(_) => {
                                            cm_main.fetch_add(1, Ordering::Relaxed);
                                            pwc[worker].fetch_add(1, Ordering::Relaxed);
                                            break;
                                        }
                                        Err(e) if e.code == ErrorCode::Conflict => {
                                            sa.fetch_add(1, Ordering::Relaxed);
                                        }
                                        Err(e) if e.code == ErrorCode::ResourceLimit => {
                                            orl.fetch_add(1, Ordering::Relaxed);
                                            break;
                                        }
                                        Err(_) => {
                                            ue.fetch_add(1, Ordering::Relaxed);
                                            break;
                                        }
                                    },
                                    Err(e) if e.code == ErrorCode::Conflict => {
                                        tx.rollback();
                                        sa.fetch_add(1, Ordering::Relaxed);
                                    }
                                    Err(_) => {
                                        tx.rollback();
                                        ue.fetch_add(1, Ordering::Relaxed);
                                        break;
                                    }
                                }
                            }
                            Err(_) => {
                                ue.fetch_add(1, Ordering::Relaxed);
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
    let mut next_rule_cycle = 60u64;
    let mut next_branch_rotate = 180u64;
    let mut next_progress = 300u64;
    let mut branch_gen = 0u64;
    let mut branches_created = 1u64;
    let mut branches_dropped = 0u64;
    let mut rule_toggle = false;
    let mut gc_reclaimed = 0u64;

    while start.elapsed().as_secs() < soak_secs {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if let Some(rss) = current_rss_kib() {
            peak_rss.fetch_max(rss, Ordering::Relaxed);
        }
        let elapsed = start.elapsed().as_secs();

        if elapsed >= next_branch_rotate {
            next_branch_rotate += 180;
            let next_gen = branch_gen + 1;
            let next_name = format!("branch_soak_{next_gen}");
            if sess.create_branch(&next_name, None).is_ok() {
                branches_created += 1;
                let old_name = {
                    let mut guard = active_branch.write().unwrap();
                    let old = guard.clone();
                    *guard = next_name;
                    old
                };
                // Brief drain before dropping previous branch
                tokio::time::sleep(Duration::from_millis(50)).await;
                if sess.drop_branch(&old_name).is_ok() {
                    branches_dropped += 1;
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

        if elapsed >= next_rule_cycle {
            next_rule_cycle += 60;
            if rule_toggle {
                let _ = sess.drop_rule("scratch_pos", true);
            } else {
                let _ =
                    sess.create_rule("scratch_pos", "SELECT FALSE FROM scratch_rules WHERE v < 0");
            }
            rule_toggle = !rule_toggle;

            // Periodic invariant check mid-soak
            let sum_rows = extract_rows(
                sess.query_with_language(
                    "SELECT SUM(bal) AS total FROM accounts;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            );
            if let Some(Value::Int(v)) = sum_rows[0].get("total") {
                assert!(*v >= 10_000, "mid-soak invariant broken: {v}");
            }

            let mut c_params = Params::new();
            c_params.insert("target_grp".to_string(), Value::String("core".to_string()));
            if eng
                .execute_query_contract(sess.principal(), "acct_read", 1, &c_params)
                .is_err()
            {
                unexpected_errors.fetch_add(1, Ordering::Relaxed);
            }
            if let Ok(prev) = eng.preview_guarded_mutation(
                sess.principal(),
                "gm_bump_a0",
                1,
                &Params::new(),
                elapsed * 1000,
            ) {
                if eng
                    .approve_guarded_mutation(
                        approver.principal(),
                        &prev.preview_id,
                        elapsed * 1000 + 1,
                    )
                    .is_ok()
                {
                    match eng.execute_guarded_mutation(
                        sess.principal(),
                        &prev.preview_id,
                        &Params::new(),
                        Some(&format!("soak-gm-{elapsed}")),
                        elapsed * 1000 + 2,
                    ) {
                        Ok(_) => {
                            committed_main.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) if e.code == ErrorCode::Conflict => {
                            serialization_aborts.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(_) => {
                            unexpected_errors.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        }

        if elapsed >= next_progress {
            next_progress += 300;
            println!(
                "TD02_SOAK_PROGRESS elapsed_s={elapsed} main_commits={} branch_commits={} rule_rejections={} serialization_aborts={} branch_quota_rejections={} other_resource_limits={} unexpected_errors={} branches_created={branches_created} branches_dropped={branches_dropped} gc_reclaimed={gc_reclaimed} peak_rss_kib={}",
                committed_main.load(Ordering::Relaxed),
                committed_branch.load(Ordering::Relaxed),
                rule_rejections.load(Ordering::Relaxed),
                serialization_aborts.load(Ordering::Relaxed),
                branch_quota_rejections.load(Ordering::Relaxed),
                other_resource_limits.load(Ordering::Relaxed),
                unexpected_errors.load(Ordering::Relaxed),
                peak_rss.load(Ordering::Relaxed),
            );
        }
    }

    stop.store(true, Ordering::Relaxed);
    for h in handles {
        h.await.unwrap();
    }

    let elapsed_s = start.elapsed().as_secs_f64();
    let _ = sess.drop_rule("scratch_pos", true);

    let sum_rows = extract_rows(
        sess.query_with_language(
            "SELECT SUM(bal) AS total FROM accounts;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    let neg_rows = extract_rows(
        sess.query_with_language(
            "SELECT _id FROM accounts WHERE bal < 0;",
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
    assert!(total_bal >= 10_000, "invariant broken: total={total_bal}");
    assert!(neg_rows.is_empty(), "negative bal rows found: {neg_rows:?}");

    sess.checkpoint().await.unwrap();
    let audit_valid_before = eng.verify_audit_chain().is_ok();
    let cdc_before = eng.cdc_stats().map(|s| s.latest_seq).unwrap_or(0);
    drop(sess);
    drop(approver);
    drop(eng);

    let reopen_t0 = Instant::now();
    let reopened = Engine::open(cfg).await.unwrap();
    let reopen_ms = reopen_t0.elapsed().as_millis();
    let _ = reopened.bootstrap_owner("owner", &pass);
    let r_sess = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let active_rules = r_sess.list_rules().unwrap();
    let audit_valid_after = reopened.verify_audit_chain().is_ok();
    let cdc_after = reopened.cdc_stats().map(|s| s.latest_seq).unwrap_or(0);

    let mut lats = lat_samples.lock().unwrap().clone();
    lats.sort_unstable();
    let lo = logical_ops.load(Ordering::Relaxed);
    let ta = tx_attempts.load(Ordering::Relaxed);
    let cm_m = committed_main.load(Ordering::Relaxed);
    let cm_b = committed_branch.load(Ordering::Relaxed);
    let cm = cm_m + cm_b;
    let rr = rule_rejections.load(Ordering::Relaxed);
    let sa = serialization_aborts.load(Ordering::Relaxed);
    let rt = retries.load(Ordering::Relaxed);
    let bqr = branch_quota_rejections.load(Ordering::Relaxed);
    let orl = other_resource_limits.load(Ordering::Relaxed);
    let ue = unexpected_errors.load(Ordering::Relaxed);
    let pr = peak_rss.load(Ordering::Relaxed);
    let w_commits: Vec<u64> = per_worker_commits
        .iter()
        .map(|a| a.load(Ordering::Relaxed))
        .collect();

    println!(
        "TD02_SOAK_COMPLETE duration_s={elapsed_s:.2} logical_ops={lo} tx_attempts={ta} committed_total={cm} committed_main={cm_m} committed_branch={cm_b} rule_rejections={rr} serialization_aborts={sa} retries={rt} branch_quota_rejections={bqr} other_resource_limits={orl} unexpected_errors={ue} branches_created={branches_created} branches_dropped={branches_dropped} throughput_ops_s={:.1} p50_us={} p95_us={} p99_us={} peak_rss_kib={pr} gc_reclaimed={gc_reclaimed} total_bal={total_bal} active_rules={} audit_before={audit_valid_before} audit_after={audit_valid_after} cdc_before={cdc_before} cdc_after={cdc_after} reopen_ms={reopen_ms} worker_commits={w_commits:?}",
        cm as f64 / elapsed_s,
        percentile(&lats, 0.50),
        percentile(&lats, 0.95),
        percentile(&lats, 0.99),
        active_rules.len(),
    );
    assert_eq!(ue, 0, "unexpected errors must be zero");
    assert_eq!(orl, 0, "other resource limits must be zero");
    assert_eq!(bqr, 0, "branch quota rejections must be zero with rotation");
    assert!(
        w_commits.iter().all(|&c| c > 0),
        "all workers must make progress"
    );
    assert!(audit_valid_before && audit_valid_after);
    assert_eq!(active_rules.len(), 2);

    let _ = std::fs::remove_dir_all(&data_dir);
}
