//! Wave 63 Track C (`OD-P3-W63-001`): Streaming backup (VDBK v2, ADR-0029) extended matrix
//! covering concurrent mutations, interrupted backup/restore, duplicated chunk rejection,
//! G4 request-ID fingerprints, durable sequence monotonicity, secondary index parity,
//! durable SecurityCatalog recovery, and an explicit 1,000,000-document throughput/RSS/RPO/RTO test.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use uuid::Uuid;
use varta_core::{restore_backup, DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{AeadCipher, Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::{read_backup_manifest_v2, DiskConfig};
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w63_bak_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&p).unwrap();
    p
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, durable_sec: bool) -> EngineConfig {
    disk_cfg_max_frame(dir, key, durable_sec, 16)
}

fn disk_cfg_max_frame(
    dir: PathBuf,
    key: EncryptionKey,
    durable_sec: bool,
    max_frame_mb: usize,
) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                max_frame_bytes: max_frame_mb * 1024 * 1024,
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: durable_sec,
        exec_limits: varta_query::ExecutionLimits {
            max_result_rows: 2_000_000,
            ..varta_query::ExecutionLimits::default()
        },
        ..EngineConfig::default()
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

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

#[tokio::test]
async fn wave63_streaming_backup_concurrent_g4_seq_idx_sec_and_interrupted() {
    let root = temp_dir("matrix");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let restored_dir = root.join("restored");
    let key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W63OwnerBak#2026!");
    let reader_pw = SecretString::new("W63ReaderBak#2026!");
    let dis_pw = SecretString::new("W63DisabledBak#2026!");

    let (bak_seq, pre_seq_val, req_seq) = {
        let engine = Engine::open(disk_cfg(src_dir.clone(), key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();

        owner
            .query_with_language(
                "CREATE TABLE items (_id TEXT PRIMARY KEY, grp INT NOT NULL, note TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE INDEX idx_items_grp ON items (grp);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE seq_w63 START 100 INCREMENT 1 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let n0 = rows_of(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_w63') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        let pre_val = match n0[0].get("v") {
            Some(Value::Int(v)) => *v,
            other => panic!("expected int nextval, got {other:?}"),
        };

        // Durable SecurityCatalog users.
        let mut grants = BTreeMap::new();
        grants.insert("items".to_string(), BTreeSet::from([Permission::Read]));
        owner.create_user("bak_reader", &reader_pw, grants).unwrap();
        owner
            .create_user("bak_disabled", &dis_pw, BTreeMap::new())
            .unwrap();
        owner.disable_user("bak_disabled").unwrap();

        // G4 request_id with payload fingerprint (use UPSERT-free row creation + UPDATE for
        // idempotent replay testing without colliding on PK during statement execution).
        owner
            .query_with_language(
                "INSERT INTO items (_id, grp, note) VALUES ('g4_doc', 7, 'initial');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let tx = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                tx,
                "UPDATE items SET note = 'alpha_payload' WHERE _id = 'g4_doc';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let req_s = owner
            .commit_managed_idempotent(tx, "w63-bak-req-001")
            .await
            .unwrap();

        // Seed base rows so multi-chunk backup is forced.
        let payload = "z".repeat(512);
        for i in 0..32 {
            owner
                .query_with_language(
                    &format!(
                        "INSERT INTO items (_id, grp, note) VALUES ('seed_{i:03}', {}, '{payload}');",
                        i % 4
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }

        // Concurrent mutations running alongside chunked streaming backup.
        let writer = owner.clone();
        let w_task = tokio::spawn(async move {
            for i in 0..16 {
                writer
                    .query_with_language(
                        &format!("INSERT INTO items (_id, grp, note) VALUES ('conc_{i:03}', 9, 'concurrent');"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
            }
        });
        let b_seq = owner
            .backup_chunked(&bak_dir, Some(bak_key.clone()), false, 4096)
            .await
            .unwrap();
        w_task.await.unwrap();

        drop(owner);
        engine.shutdown_and_wait().await;
        (b_seq, pre_val, req_s)
    };

    // Negative 1: Interrupted backup (manifest removed) fails closed.
    let d_interrupted = root.join("bak_interrupted");
    fs::create_dir_all(&d_interrupted).unwrap();
    for e in fs::read_dir(&bak_dir).unwrap().flatten() {
        if e.file_name() != "manifest.vdb" {
            fs::copy(e.path(), d_interrupted.join(e.file_name())).unwrap();
        }
    }
    assert!(restore_backup(
        &d_interrupted,
        root.join("out_interrupted"),
        Some(&bak_key),
        Some(&rst_key),
        false
    )
    .is_err());

    // Negative 2: Duplicated chunk (chunk 0 copied over chunk 1) fails closed.
    let d_dup = root.join("bak_dup");
    fs::create_dir_all(&d_dup).unwrap();
    for e in fs::read_dir(&bak_dir).unwrap().flatten() {
        fs::copy(e.path(), d_dup.join(e.file_name())).unwrap();
    }
    fs::copy(
        bak_dir.join("backup_chunk_000000.vdb"),
        d_dup.join("backup_chunk_000001.vdb"),
    )
    .unwrap();
    assert!(restore_backup(
        &d_dup,
        root.join("out_dup"),
        Some(&bak_key),
        Some(&rst_key),
        false
    )
    .is_err());

    // Negative 3: Interrupted/pre-populated non-empty restore destination fails closed.
    let pre_exist = root.join("out_exists");
    fs::create_dir_all(&pre_exist).unwrap();
    fs::write(pre_exist.join("sentinel.dat"), b"keep").unwrap();
    assert!(restore_backup(&bak_dir, &pre_exist, Some(&bak_key), Some(&rst_key), false).is_err());

    // Positive: clean restore into fresh encrypted directory.
    let r_seq = restore_backup(
        &bak_dir,
        &restored_dir,
        Some(&bak_key),
        Some(&rst_key),
        false,
    )
    .unwrap();
    assert_eq!(r_seq, bak_seq);

    let eng = Engine::open(disk_cfg(restored_dir, rst_key, true))
        .await
        .unwrap();
    // Durable SecurityCatalog was restored — re-bootstrapping owner MUST fail closed.
    assert_eq!(
        eng.bootstrap_owner("owner", &owner_pw).unwrap_err().code,
        ErrorCode::AlreadyExists
    );
    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw,
        })
        .await
        .unwrap();

    // Verify secondary index parity.
    let g7 = rows_of(
        owner
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM items WHERE grp = 7;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(g7[0].get("cnt"), Some(&Value::Int(1)));

    // Verify G4 request_id preserved + payload conflict fails closed (40001).
    assert_eq!(
        owner.lookup_request_id("w63-bak-req-001").unwrap(),
        Some(req_seq)
    );
    let tx_ok = owner.begin_managed().unwrap();
    owner
        .query_managed_with_language(
            tx_ok,
            "UPDATE items SET note = 'alpha_payload' WHERE _id = 'g4_doc';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(
        owner
            .commit_managed_idempotent(tx_ok, "w63-bak-req-001")
            .await
            .unwrap(),
        req_seq
    );
    let tx_bad = owner.begin_managed().unwrap();
    owner
        .query_managed_with_language(
            tx_bad,
            "UPDATE items SET note = 'DIFFERENT_PAYLOAD' WHERE _id = 'g4_doc';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let conflict = owner
        .commit_managed_idempotent(tx_bad, "w63-bak-req-001")
        .await
        .unwrap_err();
    assert_eq!(conflict.code, ErrorCode::Conflict);

    // Verify sequence monotonicity after restore.
    let n1 = rows_of(
        owner
            .query_with_language(
                "SELECT NEXTVAL('seq_w63') AS v;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    let post_val = match n1[0].get("v") {
        Some(Value::Int(v)) => *v,
        other => panic!("expected int nextval, got {other:?}"),
    };
    assert!(
        post_val > pre_seq_val,
        "sequence regressed across backup/restore: pre={pre_seq_val} post={post_val}"
    );

    // Verify durable SecurityCatalog recovery.
    let reader = eng
        .authenticate(Credentials {
            username: "bak_reader".to_string(),
            password: reader_pw,
        })
        .await
        .unwrap();
    let r_rows = rows_of(
        reader
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM items WHERE grp = 7;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(r_rows[0].get("cnt"), Some(&Value::Int(1)));
    assert!(reader
        .query_with_language(
            "INSERT INTO items (_id, grp, note) VALUES ('denied', 1, 'no');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .is_err());
    assert!(eng
        .authenticate(Credentials {
            username: "bak_disabled".to_string(),
            password: dis_pw,
        })
        .await
        .is_err());

    drop(reader);
    drop(owner);
    eng.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}

fn dir_bytes(path: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(path) else {
        return 0;
    };
    rd.flatten()
        .map(|e| {
            let p = e.path();
            if p.is_dir() {
                dir_bytes(&p)
            } else {
                e.metadata().map(|m| m.len()).unwrap_or(0)
            }
        })
        .sum()
}

#[tokio::test]
#[ignore = "full 1,000,000-document VDBK v2 streaming backup/restore benchmark; run explicitly on lab host"]
async fn wave63_streaming_backup_1m_docs_throughput_rss_rpo_rto() {
    let root = temp_dir("1m");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak_1m");
    let rst_dir = root.join("rst_1m");
    let key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W63Owner1MBak#2026!");
    let reader_pw = SecretString::new("W63Reader1MBak#2026!");
    let total_docs: i64 = 1_000_000;
    let batch_size: i64 = 500;
    let expected_sum: i64 = (0..total_docs).map(|i| i % 1000).sum();
    let mut peak_rss = rss_kib();

    let (bak_seq, latest_seq, pre_seq_val, req_seq, backup_elapsed_s) = {
        let engine = Engine::open(disk_cfg_max_frame(src_dir.clone(), key.clone(), true, 256))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE items (_id TEXT PRIMARY KEY, bucket INT NOT NULL, amount INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE INDEX idx_items_bucket ON items (bucket);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE seq_1m START 1000 INCREMENT 1 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let n0 = rows_of(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_1m') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        let pre_val = match n0[0].get("v") {
            Some(Value::Int(v)) => *v,
            other => panic!("expected int, got {other:?}"),
        };
        let mut grants = BTreeMap::new();
        grants.insert("items".to_string(), BTreeSet::from([Permission::Read]));
        owner.create_user("r1m", &reader_pw, grants).unwrap();

        let tx0 = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                tx0,
                "INSERT INTO items (_id, bucket, amount) VALUES ('d0000000', 0, 0);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let req_s = owner
            .commit_managed_idempotent(tx0, "w63-1m-g4-req")
            .await
            .unwrap();

        let mut inserted = 1i64;
        while inserted < total_docs {
            let end = (inserted + batch_size).min(total_docs);
            let tx = owner.begin_managed().unwrap();
            for i in inserted..end {
                owner
                    .query_managed_with_language(
                        tx,
                        &format!(
                            "INSERT INTO items (_id, bucket, amount) VALUES ('d{i:07}', {}, {});",
                            i % 100,
                            i % 1000
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
            }
            owner.commit_managed(tx).await.unwrap();
            inserted = end;
            if inserted % 250_000 == 0 || inserted == total_docs {
                peak_rss = peak_rss.max(rss_kib());
            }
        }
        let m_before = engine.metrics();
        let t_bk = Instant::now();
        let b_seq = owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        let bk_s = t_bk.elapsed().as_secs_f64();
        peak_rss = peak_rss.max(rss_kib());
        drop(owner);
        engine.shutdown_and_wait().await;
        (b_seq, m_before.latest_commit_seq, pre_val, req_s, bk_s)
    };

    let manifest = read_backup_manifest_v2(&bak_dir, Some(&AeadCipher::new(&bak_key))).unwrap();
    let payload_bytes = manifest.total_payload_bytes;
    let bak_disk_bytes = dir_bytes(&bak_dir);
    let rpo_seq_delta = latest_seq.saturating_sub(bak_seq);

    let t_rst = Instant::now();
    let r_seq = restore_backup(&bak_dir, &rst_dir, Some(&bak_key), Some(&rst_key), false).unwrap();
    let rst_copy_s = t_rst.elapsed().as_secs_f64();
    assert_eq!(r_seq, bak_seq);

    // Wave 64 Track C: restored 1M-doc backup MUST reopen with default 16 MiB max_frame_bytes!
    let mut live_rst_chunks = 0usize;
    for e in fs::read_dir(&rst_dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("ckpt_") && name.ends_with(".vdb") && name.contains("_c") {
            let len = e.metadata().unwrap().len();
            assert!(
                len <= 16 * 1024 * 1024,
                "restored live chunk '{name}' ({len} B) exceeded default 16 MiB"
            );
            live_rst_chunks += 1;
        }
    }
    assert!(
        live_rst_chunks >= 20,
        "expected >=20 chunked live checkpoint files in restored dir, got {live_rst_chunks}"
    );
    let eng = Engine::open(disk_cfg_max_frame(rst_dir, rst_key, true, 16))
        .await
        .unwrap();
    assert_eq!(
        eng.bootstrap_owner("owner", &owner_pw).unwrap_err().code,
        ErrorCode::AlreadyExists
    );
    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw,
        })
        .await
        .unwrap();
    let agg = rows_of(
        owner
            .query_with_language(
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
        owner
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM items WHERE bucket = 0;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(b0[0].get("cnt"), Some(&Value::Int(10_000)));
    assert_eq!(
        owner.lookup_request_id("w63-1m-g4-req").unwrap(),
        Some(req_seq)
    );
    let n1 = rows_of(
        owner
            .query_with_language(
                "SELECT NEXTVAL('seq_1m') AS v;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    let post_val = match n1[0].get("v") {
        Some(Value::Int(v)) => *v,
        other => panic!("expected int, got {other:?}"),
    };
    assert!(post_val > pre_seq_val);
    let reader = eng
        .authenticate(Credentials {
            username: "r1m".to_string(),
            password: reader_pw,
        })
        .await
        .unwrap();
    assert!(reader
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM items WHERE bucket = 0;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .is_ok());
    let rto_s = t_rst.elapsed().as_secs_f64();
    peak_rss = peak_rss.max(rss_kib());
    let payload_mib = (payload_bytes as f64) / (1024.0 * 1024.0);
    println!(
        "{{\"kind\":\"wave63_1m_streaming_backup\",\"docs\":{total_docs},\"payload_bytes\":{payload_bytes},\"bak_disk_bytes\":{bak_disk_bytes},\"chunks\":{},\"backup_elapsed_s\":{backup_elapsed_s:.2},\"backup_mib_s\":{:.2},\"restore_elapsed_s\":{rst_copy_s:.2},\"restore_mib_s\":{:.2},\"rto_s\":{rto_s:.2},\"rpo_seq_delta\":{rpo_seq_delta},\"peak_rss_kib\":{peak_rss},\"g4_fp_ok\":true,\"seq_ok\":true,\"idx_ok\":true,\"sec_ok\":true}}",
        manifest.chunks.len(),
        payload_mib / backup_elapsed_s.max(0.001),
        payload_mib / rst_copy_s.max(0.001),
    );
    drop(reader);
    drop(owner);
    eng.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
