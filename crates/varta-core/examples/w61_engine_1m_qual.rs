//! Wave 61 Track F (`OD-P3-W61-001`): Full-Engine 1,000,000 unique persisted document
//! qualification over encrypted disk storage, secondary index, representative SQL queries,
//! wrong-key fail-closed reopen, clean encrypted reopen reconciliation, and encrypted backup/restore.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use varta_core::{
    restore_backup, DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, Value};

struct TempGuard(PathBuf);
impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rss_kib() -> u64 {
    let pid = std::process::id().to_string();
    let Ok(out) = Command::new("ps").args(["-o", "rss=", "-p", &pid]).output() else {
        return 0;
    };
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .unwrap_or(0)
}

fn disk_cfg(dir: &Path, key: EncryptionKey, auto_maint: bool) -> EngineConfig {
    let max_frame_mb: usize = std::env::var("VARTA_MAX_FRAME_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(256);
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.to_path_buf(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                max_frame_bytes: max_frame_mb * 1024 * 1024,
                ..DiskConfig::default()
            },
        },
        lifecycle_config: LifecycleConfig {
            auto_maintenance: auto_maint,
            maintenance_interval_ms: 500,
            checkpoint_wal_bytes_threshold: 32 * 1024 * 1024,
            ..LifecycleConfig::default()
        },
        exec_limits: varta_query::ExecutionLimits {
            max_result_rows: 2_000_000,
            ..varta_query::ExecutionLimits::default()
        },
        ..EngineConfig::default()
    }
}

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

fn dir_bytes(path: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(path) else {
        return 0;
    };
    let mut sum = 0u64;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            sum += dir_bytes(&p);
        } else if let Ok(m) = entry.metadata() {
            sum += m.len();
        }
    }
    sum
}

#[tokio::main]
async fn main() {
    let total_docs: i64 = std::env::var("VARTA_ENGINE_DOCS")
        .ok()
        .and_then(|v| v.replace('_', "").parse().ok())
        .unwrap_or(1_000_000);
    let batch_size: i64 = std::env::var("VARTA_BATCH_SIZE")
        .ok()
        .and_then(|v| v.replace('_', "").parse().ok())
        .unwrap_or(500);
    let run_backup = std::env::var("VARTA_SKIP_BACKUP").as_deref() != Ok("1");

    let root = std::env::temp_dir().join(format!("varta_w61_eng1m_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let _guard = TempGuard(root.clone());
    let db_dir = root.join("db");
    let backup_dir = root.join("backup");
    let restored_dir = root.join("restored");
    fs::create_dir_all(&db_dir).unwrap();

    let key = EncryptionKey::generate();
    let backup_key = EncryptionKey::generate();
    let restored_key = EncryptionKey::generate();
    let pw = SecretString::new("Engine1MQual#2026!");

    let expected_sum: i64 = (0..total_docs).map(|i| i % 1000).sum();
    let expected_bucket_0: i64 = (total_docs + 99) / 100;

    let mut peak_rss = rss_kib();
    let t_start = Instant::now();
    {
        let engine = Engine::open(disk_cfg(&db_dir, key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pw).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            })
            .await
            .unwrap();

        sess.query_with_language(
            "CREATE TABLE items (_id TEXT PRIMARY KEY, bucket INT NOT NULL, amount INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE INDEX idx_items_bucket ON items (bucket);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        let t_ins = Instant::now();
        let mut inserted = 0i64;
        while inserted < total_docs {
            let end = (inserted + batch_size).min(total_docs);
            let tx_id = sess.begin_managed().unwrap();
            for i in inserted..end {
                let b = i % 100;
                let amt = i % 1000;
                sess.query_managed_with_language(
                    tx_id,
                    &format!(
                        "INSERT INTO items (_id, bucket, amount) VALUES ('d{i:07}', {b}, {amt});"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            }
            sess.commit_managed(tx_id).await.unwrap();
            inserted = end;
            if inserted % 100_000 == 0 || inserted == total_docs {
                let r = rss_kib();
                peak_rss = peak_rss.max(r);
                let dt = t_ins.elapsed().as_secs_f64();
                println!(
                    "progress docs={inserted}/{total_docs} elapsed_s={dt:.2} rate_docs_s={:.0} rss_kib={r} disk_bytes={}",
                    (inserted as f64) / dt.max(0.001),
                    dir_bytes(&db_dir)
                );
            }
        }

        let ckpt_seq = sess.checkpoint().await.unwrap();
        println!(
            "checkpoint_seq={ckpt_seq} disk_bytes={}",
            dir_bytes(&db_dir)
        );

        // Representative SQL queries while warm.
        let t_q = Instant::now();
        let pk_rows = rows_of(
            sess.query_with_language(
                &format!(
                    "SELECT _id, amount FROM items WHERE _id = 'd{:07}';",
                    total_docs / 2
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(pk_rows.len(), 1);
        let pk_us = t_q.elapsed().as_micros();

        let t_idx = Instant::now();
        let b0 = rows_of(
            sess.query_with_language(
                "SELECT COUNT(*) AS cnt FROM items WHERE bucket = 0;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(b0[0].get("cnt"), Some(&Value::Int(expected_bucket_0)));
        let idx_ms = t_idx.elapsed().as_millis();

        let t_agg = Instant::now();
        let agg = rows_of(
            sess.query_with_language(
                "SELECT COUNT(*) AS cnt, SUM(amount) AS total FROM items;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(agg[0].get("cnt"), Some(&Value::Int(total_docs)));
        assert_eq!(agg[0].get("total"), Some(&Value::Int(expected_sum)));
        let agg_ms = t_agg.elapsed().as_millis();

        println!("warm_queries pk_us={pk_us} idx_count_ms={idx_ms} full_agg_ms={agg_ms} expected_sum={expected_sum}");

        if run_backup {
            let t_bk = Instant::now();
            sess.backup(&backup_dir, Some(backup_key.clone()), false)
                .await
                .unwrap();
            println!(
                "backup_done elapsed_s={:.2} backup_bytes={}",
                t_bk.elapsed().as_secs_f64(),
                dir_bytes(&backup_dir)
            );
        }

        drop(sess);
        engine.shutdown_and_wait().await;
    }

    // Wrong-key reopen MUST fail closed.
    let wrong_err = Engine::open(disk_cfg(
        &db_dir,
        EncryptionKey::from_bytes([0x55; 32]),
        false,
    ))
    .await
    .unwrap_err();
    assert!(matches!(
        wrong_err.code,
        ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
    ));
    println!("wrong_key_reopen=REJECTED ({:?})", wrong_err.code);

    // Clean encrypted reopen reconciliation.
    let t_reopen = Instant::now();
    {
        let reopened = Engine::open(disk_cfg(&db_dir, key, false)).await.unwrap();
        let reopen_ms = t_reopen.elapsed().as_millis();
        reopened.bootstrap_owner("owner", &pw).unwrap();
        let sess = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            })
            .await
            .unwrap();
        let agg = rows_of(
            sess.query_with_language(
                "SELECT COUNT(*) AS cnt, SUM(amount) AS total FROM items;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(agg[0].get("cnt"), Some(&Value::Int(total_docs)));
        assert_eq!(agg[0].get("total"), Some(&Value::Int(expected_sum)));
        let b0 = rows_of(
            sess.query_with_language(
                "SELECT COUNT(*) AS cnt FROM items WHERE bucket = 0;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(b0[0].get("cnt"), Some(&Value::Int(expected_bucket_0)));
        peak_rss = peak_rss.max(rss_kib());
        println!("reopen_verified reopen_ms={reopen_ms} cnt={total_docs} sum={expected_sum} peak_rss_kib={peak_rss}");
        drop(sess);
        reopened.shutdown_and_wait().await;
    }

    if run_backup {
        let t_rst = Instant::now();
        restore_backup(
            &backup_dir,
            &restored_dir,
            Some(&backup_key),
            Some(&restored_key),
            false,
        )
        .unwrap();
        let restored = Engine::open(disk_cfg(&restored_dir, restored_key, false))
            .await
            .unwrap();
        restored.bootstrap_owner("owner", &pw).unwrap();
        let sess = restored
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw,
            })
            .await
            .unwrap();
        let agg = rows_of(
            sess.query_with_language(
                "SELECT COUNT(*) AS cnt, SUM(amount) AS total FROM items;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(agg[0].get("cnt"), Some(&Value::Int(total_docs)));
        assert_eq!(agg[0].get("total"), Some(&Value::Int(expected_sum)));
        println!(
            "backup_restore_verified elapsed_s={:.2} cnt={total_docs} sum={expected_sum}",
            t_rst.elapsed().as_secs_f64()
        );
        drop(sess);
        restored.shutdown_and_wait().await;
    }

    println!(
        "PASS w61_engine_1m_qual docs={total_docs} total_elapsed_s={:.2} peak_rss_kib={peak_rss}",
        t_start.elapsed().as_secs_f64()
    );
}
