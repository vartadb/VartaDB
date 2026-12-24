//! Wave 64 Track A (`ADR-0031`): Proves default-configuration (`DiskConfig::default()`,
//! `max_frame_bytes = 16 MiB` UNCHANGED!) encrypted reopen of live datasets exceeding `16 MiB`,
//! `64 MiB`, and `1,000,000` documents using chunked live checkpoints (`VDLC`/`VDLI` v2).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use uuid::Uuid;
use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w64_deflim_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&p).unwrap();
    p
}

/// Strictly uses `DiskConfig::default()` (`max_frame_bytes == 16 MiB`) — never raises frame cap!
fn default_limit_encrypted_cfg(dir: PathBuf, key: EncryptionKey) -> EngineConfig {
    let disk_cfg = DiskConfig {
        encryption_key: Some(key),
        ..DiskConfig::default()
    };
    assert_eq!(
        disk_cfg.max_frame_bytes,
        16 * 1024 * 1024,
        "must preserve default 16 MiB max_frame_bytes"
    );
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: disk_cfg,
        },
        durable_security_catalog: true,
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

async fn run_default_limit_size_proof(label: &str, doc_count: usize, body_bytes: usize) {
    let root = temp_dir(label);
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let pw = SecretString::new("W64DefLim#2026!");
    let body = "M".repeat(body_bytes);

    let (ckpt_seq, req_seq) = {
        let engine = Engine::open(default_limit_encrypted_cfg(db_dir.clone(), key.clone()))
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
            "CREATE TABLE blobs (_id TEXT PRIMARY KEY, data TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let tx0 = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx0,
            &format!("INSERT INTO blobs (_id, data) VALUES ('b_0000', '{body}');"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let rs = sess
            .commit_managed_idempotent(tx0, "w64-def-req-0")
            .await
            .unwrap();
        for i in 1..doc_count {
            sess.query_with_language(
                &format!("INSERT INTO blobs (_id, data) VALUES ('b_{i:04}', '{body}');"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        let cs = sess.checkpoint().await.unwrap();
        drop(sess);
        engine.shutdown_and_wait().await;
        (cs, rs)
    };

    // Every single checkpoint file MUST be strictly <= 16 MiB (default max_frame_bytes).
    let mut chunk_files = 0usize;
    let mut total_bytes = 0u64;
    for e in fs::read_dir(&db_dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("ckpt_") && name.ends_with(".vdb") && name.contains("_c") {
            let len = e.metadata().unwrap().len();
            assert!(
                len <= 16 * 1024 * 1024,
                "chunk '{name}' size {len} exceeded default 16 MiB"
            );
            chunk_files += 1;
            total_bytes += len;
        }
    }
    assert!(
        chunk_files >= 5,
        "expected >= 5 chunks for {label}, got {chunk_files}"
    );
    assert!(
        total_bytes > (doc_count * body_bytes) as u64,
        "total chunk bytes {total_bytes} unexpectedly small"
    );

    // Wrong key MUST fail closed.
    assert!(
        Engine::open(default_limit_encrypted_cfg(db_dir.clone(), wrong_key))
            .await
            .is_err()
    );

    // Clean default-config encrypted reopen MUST succeed!
    let reopened = Engine::open(default_limit_encrypted_cfg(db_dir, key))
        .await
        .unwrap();
    let sess = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();
    let rows = rows_of(
        sess.query_with_language(
            "SELECT COUNT(*) AS cnt FROM blobs;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows[0].get("cnt"), Some(&Value::Int(doc_count as i64)));
    assert_eq!(
        sess.lookup_request_id("w64-def-req-0").unwrap(),
        Some(req_seq)
    );
    let tx_bad = sess.begin_managed().unwrap();
    sess.query_managed_with_language(
        tx_bad,
        "INSERT INTO blobs (_id, data) VALUES ('b_conflict', 'other');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    assert_eq!(
        sess.commit_managed_idempotent(tx_bad, "w64-def-req-0")
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    println!("{{\"label\":\"{label}\",\"ckpt_seq\":{ckpt_seq},\"chunks\":{chunk_files},\"total_ckpt_bytes\":{total_bytes},\"docs\":{doc_count},\"peak_rss_kib\":{}}}", rss_kib());
    drop(sess);
    reopened.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave64_default_16mib_frame_limit_reopens_gt16mib_encrypted_dataset() {
    // 360 * 56 KiB ≈ 20.16 MiB raw payload (> 16 MiB default single-frame cap; each SQL < 64 KiB).
    run_default_limit_size_proof("gt16mib", 360, 56 * 1024).await;
}

#[tokio::test]
#[ignore = ">64 MiB default-config live checkpoint test; run explicitly on lab host"]
async fn wave64_default_16mib_frame_limit_reopens_gt64mib_encrypted_dataset() {
    // 1,220 * 56 KiB ≈ 68.32 MiB raw payload (> 64 MiB!).
    run_default_limit_size_proof("gt64mib", 1220, 56 * 1024).await;
}

#[tokio::test]
#[ignore = "full 1,000,000-doc default-16MiB live checkpoint reopen proof; run explicitly on lab host"]
async fn wave64_default_16mib_frame_limit_reopens_1m_docs_encrypted() {
    let root = temp_dir("1m");
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let pw = SecretString::new("W64OneM#2026!");
    let total_docs: i64 = 1_000_000;
    let batch_size: i64 = 500;
    let expected_sum: i64 = (0..total_docs).map(|i| i % 1000).sum();
    let mut peak_rss = rss_kib();
    let t0 = Instant::now();

    let ckpt_seq = {
        let engine = Engine::open(default_limit_encrypted_cfg(db_dir.clone(), key.clone()))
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
        let mut i = 0i64;
        while i < total_docs {
            let end = (i + batch_size).min(total_docs);
            let tx = sess.begin_managed().unwrap();
            for k in i..end {
                sess.query_managed_with_language(
                    tx,
                    &format!(
                        "INSERT INTO items (_id, bucket, amount) VALUES ('d{k:07}', {}, {});",
                        k % 100,
                        k % 1000
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            }
            sess.commit_managed(tx).await.unwrap();
            i = end;
            if i % 250_000 == 0 || i == total_docs {
                peak_rss = peak_rss.max(rss_kib());
            }
        }
        let t_ck = Instant::now();
        let cs = sess.checkpoint().await.unwrap();
        let ck_s = t_ck.elapsed().as_secs_f64();
        peak_rss = peak_rss.max(rss_kib());
        println!("checkpoint_done ckpt_seq={cs} elapsed_s={ck_s:.2} peak_rss_kib={peak_rss}");
        drop(sess);
        engine.shutdown_and_wait().await;
        cs
    };

    let mut chunks = 0usize;
    let mut total_ckpt_bytes = 0u64;
    for e in fs::read_dir(&db_dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("ckpt_") && name.ends_with(".vdb") && name.contains("_c") {
            let len = e.metadata().unwrap().len();
            assert!(len <= 16 * 1024 * 1024);
            chunks += 1;
            total_ckpt_bytes += len;
        }
    }
    assert!(
        chunks >= 20,
        "expected >=20 chunks for 1M docs, got {chunks}"
    );

    let t_reopen = Instant::now();
    let reopened = Engine::open(default_limit_encrypted_cfg(db_dir, key))
        .await
        .unwrap();
    let reopen_s = t_reopen.elapsed().as_secs_f64();
    let sess = reopened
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
    let b0 = rows_of(
        sess.query_with_language(
            "SELECT COUNT(*) AS cnt FROM items WHERE bucket = 0;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(b0[0].get("cnt"), Some(&Value::Int(10_000)));
    peak_rss = peak_rss.max(rss_kib());
    println!("{{\"kind\":\"wave64_1m_default_16mib_live_ckpt\",\"docs\":{total_docs},\"ckpt_seq\":{ckpt_seq},\"chunks\":{chunks},\"total_ckpt_bytes\":{total_ckpt_bytes},\"reopen_s\":{reopen_s:.2},\"total_elapsed_s\":{:.2},\"peak_rss_kib\":{peak_rss}}}", t0.elapsed().as_secs_f64());
    drop(sess);
    reopened.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
