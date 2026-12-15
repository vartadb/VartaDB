//! M14 Mandatory 1,000,000-Record Encrypted Checkpoint & Reopen Qualification.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;
use varta_core::{
    CdcConfig, CdcDurabilityMode, DurabilityMode, Engine, EngineConfig, IsolationLevel,
    QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AuditConfig, AuditDurabilityMode, AuditSyncPolicy, Credentials, EncryptionKey, SecretString,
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

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(rd) = std::fs::read_dir(path) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total = total.saturating_add(dir_size_bytes(&p));
            } else if let Ok(m) = entry.metadata() {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

#[tokio::main]
async fn main() {
    let records: i64 = std::env::var("M14_1M_RECORDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1_000_000);
    let data_dir = std::env::temp_dir().join(format!("vartadb_m14_1m_{}", std::process::id()));
    let key = EncryptionKey::from_bytes([0x73u8; 32]);
    let pass = SecretString::new("M14OneMillionPass#2026!");
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key.clone()),
                max_frame_bytes: 512 * 1024 * 1024,
                ..DiskConfig::default()
            },
        },
        txn_config: TxnConfig {
            max_branches: 16,
            max_branch_bytes: 64 * 1024 * 1024,
            temporal_retention_seqs: 0,
            ..TxnConfig::default()
        },
        exec_limits: varta_query::ExecutionLimits {
            max_scanned_rows: Some(2_000_000),
            max_result_rows: 2_000_000,
            ..varta_query::ExecutionLimits::default()
        },
        audit_config: Some(AuditConfig {
            max_in_memory_entries: 64,
            max_in_memory_bytes: 128 * 1024,
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(data_dir.join("audit")),
            encryption_key: Some(key.clone()),
            max_segment_bytes: 1024 * 1024,
            max_retained_segments: 32,
            sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
        }),
        cdc_config: Some(CdcConfig {
            max_memory_events: 256,
            max_memory_bytes: 512 * 1024,
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(data_dir.join("cdc")),
            encryption_key: Some(key),
            max_segment_bytes: 1024 * 1024,
            max_retained_segments: 32,
            ..CdcConfig::default()
        }),
        ..EngineConfig::default()
    };

    let s_base;
    let ckpt_ms;
    let ckpt_bytes: u64;
    let expected_cdc_seq;
    let mut peak_rss = current_rss_kib().unwrap_or(0);

    {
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
            "CREATE TABLE p_tbl (id BIGINT PRIMARY KEY);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE TABLE rec_tbl (id BIGINT PRIMARY KEY, grp BIGINT NOT NULL, pid BIGINT REFERENCES p_tbl(id));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE INDEX idx_rec_grp ON rec_tbl (grp);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        let mut tx_p = sess
            .begin_with_isolation(IsolationLevel::SnapshotIsolation)
            .await
            .unwrap();
        for p in 0..100_i64 {
            tx_p.query_with_language(
                &format!("INSERT INTO p_tbl (id) VALUES ({p});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        tx_p.commit().await.unwrap();

        let seed_t0 = Instant::now();
        for batch_start in (0..records).step_by(5_000) {
            let mut tx = sess
                .begin_with_isolation(IsolationLevel::SnapshotIsolation)
                .await
                .unwrap();
            let batch_end = (batch_start + 5_000).min(records);
            for i in batch_start..batch_end {
                tx.query_with_language(
                    &format!(
                        "INSERT INTO rec_tbl (id, grp, pid) VALUES ({i}, {}, {});",
                        i % 100,
                        i % 100
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();
        }
        let seed_s = seed_t0.elapsed().as_secs_f64();
        peak_rss = peak_rss.max(current_rss_kib().unwrap_or(0));
        println!("M14_1M_SEED records={records} seed_s={seed_s:.2} peak_rss_kib={peak_rss}");

        // Create parent branch + nested child branch, then mutate main (update, insert, delete)
        let b1 = sess.create_branch("b_main_exp", None).unwrap();
        s_base = b1.base_seq;

        sess.query_with_language(
            "UPDATE rec_tbl SET grp = 777 WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            &format!("INSERT INTO rec_tbl (id, grp, pid) VALUES ({records}, 888, 1);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "DELETE FROM rec_tbl WHERE id = 2;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        sess.query_on_branch(
            "b_main_exp",
            "UPDATE rec_tbl SET grp = 999 WHERE id = 3;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.create_branch("b_nested", Some("b_main_exp")).unwrap();
        sess.query_on_branch(
            "b_nested",
            "DELETE FROM rec_tbl WHERE id = 4;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        expected_cdc_seq = eng.cdc_stats().unwrap().latest_seq;
        let ckpt_t0 = Instant::now();
        let _ = sess.checkpoint().await.unwrap();
        ckpt_ms = ckpt_t0.elapsed().as_millis();
        ckpt_bytes = std::fs::read_dir(&data_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("checkpoint") || n.starts_with("ckpt"))
            })
            .filter_map(|e| e.metadata().ok().map(|m| m.len()))
            .sum();
        peak_rss = peak_rss.max(current_rss_kib().unwrap_or(0));
    }

    let disk_bytes = dir_size_bytes(&data_dir);
    let rec_t0 = Instant::now();
    let eng2 = Engine::open(cfg).await.unwrap();
    let reopen_ms = rec_t0.elapsed().as_millis();
    peak_rss = peak_rss.max(current_rss_kib().unwrap_or(0));

    eng2.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = eng2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    // 1. Main count & checksum spot checks (records - 1 deleted + 1 inserted = records)
    let cnt = extract_rows(
        sess2
            .query_with_language(
                "SELECT COUNT(id) AS c FROM rec_tbl;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(cnt[0].get("c"), Some(&Value::Int(records)));

    let m1 = extract_rows(
        sess2
            .query_with_language(
                "SELECT grp FROM rec_tbl WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(m1[0].get("grp"), Some(&Value::Int(777)));
    let m2 = extract_rows(
        sess2
            .query_with_language(
                "SELECT grp FROM rec_tbl WHERE id = 2;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert!(m2.is_empty());

    // 2. Branch visibility: b_main_exp sees original id=1 (1), id=2 (2), updated id=3 (999), NOT post-branch insert
    let b1_r1 = extract_rows(
        sess2
            .query_on_branch(
                "b_main_exp",
                "SELECT grp FROM rec_tbl WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(b1_r1[0].get("grp"), Some(&Value::Int(1)));
    let b1_r2 = extract_rows(
        sess2
            .query_on_branch(
                "b_main_exp",
                "SELECT grp FROM rec_tbl WHERE id = 2;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(b1_r2[0].get("grp"), Some(&Value::Int(2)));
    let b1_r3 = extract_rows(
        sess2
            .query_on_branch(
                "b_main_exp",
                "SELECT grp FROM rec_tbl WHERE id = 3;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(b1_r3[0].get("grp"), Some(&Value::Int(999)));
    let b1_post = extract_rows(
        sess2
            .query_on_branch(
                "b_main_exp",
                &format!("SELECT grp FROM rec_tbl WHERE id = {records};"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert!(b1_post.is_empty());

    // 3. Nested branch tombstone (id=4 deleted on b_nested)
    let bn_r4 = extract_rows(
        sess2
            .query_on_branch(
                "b_nested",
                "SELECT grp FROM rec_tbl WHERE id = 4;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert!(bn_r4.is_empty());

    // 4. Historical AS OF query at s_base + secondary index lookup
    let hist = extract_rows(
        sess2
            .query_with_language(
                &format!(
                    "SELECT id FROM rec_tbl AS OF SYSTEM TIME {s_base} WHERE grp = 1 AND id = 1;"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(hist.len(), 1);

    // 5. Foreign key integrity preserved on reopened DB
    let fk_err = sess2
        .query_with_language(
            "INSERT INTO rec_tbl (id, grp, pid) VALUES (9999999, 1, 999999);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(fk_err.code, ErrorCode::InvalidQuery);

    // 6. Audit integrity & CDC offset preserved
    eng2.verify_durable_audit_chain().unwrap();
    assert_eq!(eng2.cdc_stats().unwrap().latest_seq, expected_cdc_seq);

    // 7. Drop branches & GC -> AS OF s_base errors explicitly
    sess2.drop_branch("b_nested").unwrap();
    sess2.drop_branch("b_main_exp").unwrap();
    let reclaimed = eng2.gc_versions().unwrap();
    let err_ret = sess2
        .query_with_language(
            &format!("SELECT id FROM rec_tbl AS OF SYSTEM TIME {s_base};"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(err_ret.code, ErrorCode::InvalidQuery);

    drop(sess2);
    drop(eng2);
    let _ = std::fs::remove_dir_all(&data_dir);
    println!(
        "M14_1M_SUMMARY records={records} ckpt_ms={ckpt_ms} ckpt_bytes={ckpt_bytes} reopen_ms={reopen_ms} disk_bytes={disk_bytes} reclaimed={reclaimed} peak_rss_kib={peak_rss}"
    );
}
