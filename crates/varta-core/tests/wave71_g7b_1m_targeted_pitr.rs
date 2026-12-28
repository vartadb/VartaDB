//! Wave 71 (`W71-PITR-SEQ-DRIFT` Closure + `W71-G7B-01`):
//! Tests unambiguous `restore_pitr_to_commit_seq` vs `restore_pitr_to_wal_seq` semantics:
//! 1. Functional regression (`w71_pitr_commit_seq_vs_wal_seq_and_legacy_fail_closed`):
//!    - DDL + `NEXTVAL` advance `latest_wal_seq` ahead of `latest_commit_seq` by `+4`.
//!    - `restore_pitr_to_commit_seq(latest_commit_seq)` recovers ALL committed DML rows
//!      (zero silent truncation!) and excludes later commits & post-target DDL.
//!    - `restore_pitr_to_wal_seq(latest_wal_seq)` recovers identically.
//!    - Passing a legacy `WalEntry` archive containing DML with `commit_seq: None`
//!      to `restore_pitr_to_commit_seq` fails closed (`ErrorCode::UnsupportedVersion`).
//!    - Non-monotonic `commit_seq` fails closed (`ErrorCode::Corruption`).
//!    - `target_commit_seq == 0` fails closed with `ErrorCode::InvalidQuery` (`ADR-0040`).
//! 2. Heavy `1,000,000`-document targeted PITR (`#[ignore]`, `--release` on CI/lab host):
//!    - Verifies `1,000,000` docs restored exactly (`NOT 996,001`), exact `SUM`, G4 keep/drop,
//!      sequence monotonicity, secondary index parity, `VDBSECC2` (`r1m`, `disabled_1m`,
//!      `quota=0` -> `ResourceLimit`), default `16 MiB` limit, and 3 negative controls.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use uuid::Uuid;
use varta_core::{
    restore_pitr_to_commit_seq, restore_pitr_to_wal_seq, DurabilityMode, Engine, EngineConfig,
    LifecycleConfig, QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AeadCipher, Credentials, EncryptionKey, Permission, SecretString, TenantQuota,
};
use varta_storage::format::{decode_frame, encode_frame, FrameRead, MAGIC_WAL};
use varta_storage::{peek_live_manifest_version, read_backup_manifest_v2, DiskConfig, WalEntry};
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w71_pitr_fix_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&p).unwrap();
    p
}

fn disk_cfg_no_auto_ckpt(dir: PathBuf, key: EncryptionKey, auto_maintenance: bool) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                max_frame_bytes: 16 * 1024 * 1024,
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance,
            checkpoint_wal_bytes_threshold: 16 * 1024 * 1024,
            ..LifecycleConfig::default()
        },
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

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

fn clone_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap().flatten() {
        let p = entry.path();
        if p.is_file() {
            fs::copy(&p, dst.join(entry.file_name())).unwrap();
        }
    }
}

#[tokio::test]
async fn w71_pitr_commit_seq_vs_wal_seq_and_legacy_fail_closed() {
    let root = temp_dir("func");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let rst_cs = root.join("rst_cs");
    let rst_ws = root.join("rst_ws");
    let rst_zero = root.join("rst_zero");
    let bak_legacy = root.join("bak_legacy");
    let bak_nonmono = root.join("bak_nonmono");
    let rst_neg = root.join("rst_neg");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W71OwnerFunc#2026!");

    let (target_cs, target_ws, bak_cs) = {
        let eng = Engine::open(disk_cfg_no_auto_ckpt(
            src_dir.clone(),
            src_key.clone(),
            false,
        ))
        .await
        .unwrap();
        eng.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();

        // 4 pre-DML frames advance wal_seq by +4 while CommitSeq stays 0.
        owner
            .query_with_language(
                "CREATE TABLE items (_id TEXT PRIMARY KEY, val INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE INDEX idx_items_val ON items (val);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE seq_f START 10 INCREMENT 1 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "SELECT NEXTVAL('seq_f') AS v;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert_eq!(eng.metrics().latest_commit_seq, 0);
        assert_eq!(eng.metrics().latest_wal_seq, 4);

        for i in 1..=6i64 {
            owner
                .query_with_language(
                    &format!("INSERT INTO items (_id, val) VALUES ('k{i}', {i});"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        let m_target = eng.metrics();
        assert_eq!(m_target.latest_commit_seq, 6);
        assert_eq!(m_target.latest_wal_seq, 10);

        // Post-target DML and DDL that must NOT appear after restore to commit_seq=6.
        owner
            .query_with_language(
                "INSERT INTO items (_id, val) VALUES ('k7', 7);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE should_not_exist (_id TEXT PRIMARY KEY);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "DELETE FROM items WHERE _id = 'k1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let b_seq = owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
        (m_target.latest_commit_seq, m_target.latest_wal_seq, b_seq)
    };
    assert!(bak_cs > target_cs);

    // 1. restore_pitr_to_commit_seq recovers all 6 rows (NOT 2!).
    let got_cs = restore_pitr_to_commit_seq(
        &bak_dir,
        &rst_cs,
        Some(&bak_key),
        Some(&rst_key),
        target_cs,
        false,
    )
    .unwrap();
    assert_eq!(got_cs, target_cs);
    let eng_cs = Engine::open(disk_cfg_no_auto_ckpt(
        rst_cs.clone(),
        rst_key.clone(),
        false,
    ))
    .await
    .unwrap();
    let owner_cs = eng_cs
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw.clone(),
        })
        .await
        .unwrap();
    let rows_cs = rows_of(
        owner_cs
            .query_with_language(
                "SELECT _id FROM items ORDER BY _id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    let ids_cs: Vec<&str> = rows_cs
        .iter()
        .map(|r| match r.get("_id") {
            Some(Value::String(s)) => s.as_str(),
            other => panic!("unexpected _id: {other:?}"),
        })
        .collect();
    assert_eq!(ids_cs, vec!["k1", "k2", "k3", "k4", "k5", "k6"]);
    assert!(owner_cs
        .query_with_language(
            "SELECT _id FROM should_not_exist;",
            Params::new(),
            QueryLanguage::Sql
        )
        .await
        .is_err());
    drop(owner_cs);
    eng_cs.shutdown_and_wait().await;

    // 2. Explicit restore_pitr_to_wal_seq(target_ws) matches identically.
    let got_ws = restore_pitr_to_wal_seq(
        &bak_dir,
        &rst_ws,
        Some(&bak_key),
        Some(&rst_key),
        target_ws,
        false,
    )
    .unwrap();
    assert_eq!(got_ws, target_ws);
    let eng_ws = Engine::open(disk_cfg_no_auto_ckpt(
        rst_ws.clone(),
        rst_key.clone(),
        false,
    ))
    .await
    .unwrap();
    let owner_ws = eng_ws
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw.clone(),
        })
        .await
        .unwrap();
    let cnt_ws = rows_of(
        owner_ws
            .query_with_language(
                "SELECT COUNT(*) AS c FROM items;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(cnt_ws[0].get("c"), Some(&Value::Int(6)));
    drop(owner_ws);
    eng_ws.shutdown_and_wait().await;

    // 3. target_commit_seq == 0 fails closed with InvalidQuery (ADR-0040).
    let zero_err = restore_pitr_to_commit_seq(
        &bak_dir,
        &rst_zero,
        Some(&bak_key),
        Some(&rst_key),
        0,
        false,
    )
    .expect_err("target_commit_seq == 0 must fail closed with InvalidQuery");
    assert_eq!(zero_err.code, ErrorCode::InvalidQuery);
    assert!(!rst_zero.exists());

    // 4. Negative: legacy DML WAL (commit_seq: None) must fail closed on commit_seq PITR.
    clone_dir(&bak_dir, &bak_legacy);
    clone_dir(&bak_dir, &bak_nonmono);
    let cipher = AeadCipher::new(&bak_key);
    let max_f = 64 * 1024 * 1024;
    let mut legacy_bytes = Vec::new();
    let mut nonmono_bytes = Vec::new();
    {
        let mut r = BufReader::new(fs::File::open(bak_dir.join("wal_archive.log")).unwrap());
        while let FrameRead::Ok { seq, payload } =
            decode_frame(&mut r, MAGIC_WAL, max_f, Some(&cipher)).unwrap()
        {
            let mut e_leg: WalEntry = serde_json::from_slice(&payload).unwrap();
            e_leg.commit_seq = None;
            let p_leg = serde_json::to_vec(&e_leg).unwrap();
            legacy_bytes.extend_from_slice(
                &encode_frame(MAGIC_WAL, seq, &p_leg, max_f, Some(&cipher)).unwrap(),
            );

            let mut e_nm: WalEntry = serde_json::from_slice(&payload).unwrap();
            if e_nm.commit_seq == Some(3) {
                e_nm.commit_seq = Some(2); // duplicate non-monotonic commit_seq
            }
            let p_nm = serde_json::to_vec(&e_nm).unwrap();
            nonmono_bytes.extend_from_slice(
                &encode_frame(MAGIC_WAL, seq, &p_nm, max_f, Some(&cipher)).unwrap(),
            );
        }
    }
    fs::write(bak_legacy.join("wal_archive.log"), legacy_bytes).unwrap();
    fs::write(bak_nonmono.join("wal_archive.log"), nonmono_bytes).unwrap();

    let leg_err = restore_pitr_to_commit_seq(
        &bak_legacy,
        &rst_neg,
        Some(&bak_key),
        Some(&rst_key),
        target_cs,
        false,
    )
    .expect_err("legacy DML WAL lacking commit_seq must fail closed");
    assert_eq!(leg_err.code, ErrorCode::UnsupportedVersion);
    assert!(!rst_neg.exists());

    let nm_err = restore_pitr_to_commit_seq(
        &bak_nonmono,
        &rst_neg,
        Some(&bak_key),
        Some(&rst_key),
        target_cs,
        false,
    )
    .expect_err("non-monotonic commit_seq must fail closed");
    assert_eq!(nm_err.code, ErrorCode::Corruption);
    assert!(!rst_neg.exists());

    // 5. Negative: unreachable future commit_seq fails closed.
    let future_err = restore_pitr_to_commit_seq(
        &bak_dir,
        &rst_neg,
        Some(&bak_key),
        Some(&rst_key),
        bak_cs + 50,
        false,
    )
    .expect_err("unreachable future commit_seq must fail closed");
    assert_eq!(future_err.code, ErrorCode::NotFound);
    assert!(!rst_neg.exists());

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
#[ignore = "Heavy 1M-document targeted PITR qualification — run explicitly in release mode on CI/lab host"]
async fn wave71_g7b_1m_docs_targeted_pitr_security_g4_seq_and_neg_controls() {
    let total_docs: i64 = 1_000_000;
    let extra_docs: i64 = 3_000;
    let batch_size: i64 = 1_000;
    let expected_sum: i64 = 499_500_000;

    let root = temp_dir("scale");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let bak_post_ckpt_dir = root.join("bak_post_ckpt");
    let rst_dir = root.join("rst_pitr");
    let rst_neg_dir = root.join("rst_neg");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::from_bytes([0x5a; 32]);

    let owner_pw = SecretString::new("W71OwnerPitr#2026!");
    let reader_pw = SecretString::new("W71ReaderPitr#2026!");
    let disabled_pw = SecretString::new("W71DisabledPitr#2026!");
    let quota_pw = SecretString::new("W71QuotaPitr#2026!");

    let mut peak_rss = rss_kib();
    let t_write = Instant::now();

    let (target_cs, target_ws, bak_cs, pre_seq_val, req_keep_seq, bak_elapsed_s, post_ckpt_seq) = {
        let engine = Engine::open(disk_cfg_no_auto_ckpt(
            src_dir.clone(),
            src_key.clone(),
            false,
        ))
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
                "CREATE SEQUENCE seq_1m START 5000 INCREMENT 1 NO CYCLE;",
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
            other => panic!("expected Int nextval, got {other:?}"),
        };

        owner
            .query_with_language(
                "CREATE TABLE quota_items (_id TEXT PRIMARY KEY, val INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let read_grants =
            BTreeMap::from([("items".to_string(), BTreeSet::from([Permission::Read]))]);
        let quota_grants = BTreeMap::from([(
            "quota_items".to_string(),
            BTreeSet::from([Permission::Read]),
        )]);
        owner
            .create_user("r1m", &reader_pw, read_grants.clone())
            .unwrap();
        owner
            .create_user("disabled_1m", &disabled_pw, read_grants)
            .unwrap();
        owner.disable_user("disabled_1m").unwrap();
        owner
            .create_user("quota_1m", &quota_pw, quota_grants)
            .unwrap();
        engine
            .register_tenant(
                "tenant_blocked",
                TenantQuota {
                    max_collections: 4,
                    max_storage_bytes: 4096,
                    max_concurrent_queries: 0,
                },
            )
            .unwrap();
        engine
            .set_collection_tenant("quota_items", "tenant_blocked")
            .unwrap();
        engine
            .assign_user_tenant_and_roles("quota_1m", "tenant_blocked", BTreeSet::new())
            .unwrap();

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
        let req_keep = owner
            .commit_managed_idempotent(tx0, "w71-1m-pitr-keep")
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

        let m_target = engine.metrics();
        assert_eq!(m_target.latest_wal_seq, m_target.latest_commit_seq + 5);

        let mut extra = 0i64;
        while extra < extra_docs {
            let end = (extra + batch_size).min(extra_docs);
            let tx = owner.begin_managed().unwrap();
            for j in extra..end {
                let id = total_docs + j;
                owner
                    .query_managed_with_language(
                        tx,
                        &format!(
                            "INSERT INTO items (_id, bucket, amount) VALUES ('d{id:07}', {}, {});",
                            id % 100,
                            id % 1000
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
            }
            owner.commit_managed(tx).await.unwrap();
            extra = end;
        }
        owner
            .query_with_language(
                "UPDATE items SET amount = 999999 WHERE _id = 'd0000000';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "DELETE FROM items WHERE _id = 'd0000001';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let tx_drop = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                tx_drop,
                "INSERT INTO items (_id, bucket, amount) VALUES ('d_after_target', 0, 777);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let drop_seq = owner
            .commit_managed_idempotent(tx_drop, "w71-1m-pitr-dropped")
            .await
            .unwrap();
        assert!(drop_seq > m_target.latest_commit_seq);

        let t_bk = Instant::now();
        let b_seq = owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        let bk_s = t_bk.elapsed().as_secs_f64();
        assert!(b_seq > m_target.latest_commit_seq);
        peak_rss = peak_rss.max(rss_kib());

        let ckpt_seq = owner.checkpoint().await.unwrap();
        owner
            .query_with_language(
                "INSERT INTO items (_id, bucket, amount) VALUES ('d_post_ckpt', 0, 123);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .backup(&bak_post_ckpt_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();

        drop(owner);
        engine.shutdown_and_wait().await;
        (
            m_target.latest_commit_seq,
            m_target.latest_wal_seq,
            b_seq,
            pre_val,
            req_keep,
            bk_s,
            ckpt_seq,
        )
    };
    let write_elapsed_s = t_write.elapsed().as_secs_f64();

    let manifest = read_backup_manifest_v2(&bak_dir, Some(&AeadCipher::new(&bak_key))).unwrap();
    assert!(manifest.wal_archive_file.is_some());
    let wal_archive_bytes = fs::metadata(bak_dir.join("wal_archive.log")).unwrap().len();
    let bak_disk_bytes = dir_bytes(&bak_dir);

    // Negative Control A: future commit_seq > bak_cs fails closed.
    let future_err = restore_pitr_to_commit_seq(
        &bak_dir,
        &rst_neg_dir,
        Some(&bak_key),
        Some(&rst_key),
        bak_cs + 100,
        false,
    )
    .expect_err("future target_commit_seq must fail closed");
    assert_eq!(future_err.code, ErrorCode::NotFound);
    assert!(!rst_neg_dir.exists());

    // Negative Control B: wrong backup key fails closed.
    let wrong_err = restore_pitr_to_commit_seq(
        &bak_dir,
        &rst_neg_dir,
        Some(&wrong_key),
        Some(&rst_key),
        target_cs,
        false,
    )
    .expect_err("wrong backup key must fail closed");
    assert!(matches!(
        wrong_err.code,
        ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
    ));

    // Negative Control C: post-checkpoint backup (WAL reclaimed) fails closed for earlier commit_seq.
    let post_ckpt_err = restore_pitr_to_commit_seq(
        &bak_post_ckpt_dir,
        &rst_neg_dir,
        Some(&bak_key),
        Some(&rst_key),
        target_cs,
        false,
    )
    .expect_err("post-checkpoint backup without historical WAL archive must fail closed");
    assert!(matches!(
        post_ckpt_err.code,
        ErrorCode::NotFound | ErrorCode::Corruption
    ));

    // Positive 1M Targeted PITR by CommitSeq (NOT wal_seq!)
    let t_rst = Instant::now();
    let r_cs = restore_pitr_to_commit_seq(
        &bak_dir,
        &rst_dir,
        Some(&bak_key),
        Some(&rst_key),
        target_cs,
        false,
    )
    .unwrap();
    let pitr_copy_s = t_rst.elapsed().as_secs_f64();
    assert_eq!(r_cs, target_cs);
    assert_eq!(
        peek_live_manifest_version(&rst_dir.join("manifest.vdb")).unwrap(),
        1
    );

    let t_open = Instant::now();
    let eng = Engine::open(disk_cfg_no_auto_ckpt(rst_dir.clone(), rst_key, true))
        .await
        .unwrap();
    let reopen_s = t_open.elapsed().as_secs_f64();
    peak_rss = peak_rss.max(rss_kib());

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

    let d0 = rows_of(
        owner
            .query_with_language(
                "SELECT amount FROM items WHERE _id = 'd0000000';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(d0.len(), 1);
    assert_eq!(d0[0].get("amount"), Some(&Value::Int(0)));

    let d1 = rows_of(
        owner
            .query_with_language(
                "SELECT amount FROM items WHERE _id = 'd0000001';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(d1.len(), 1);
    assert_eq!(d1[0].get("amount"), Some(&Value::Int(1)));

    let absent_extra = rows_of(
        owner
            .query_with_language(
                "SELECT _id FROM items WHERE _id = 'd1000000' OR _id = 'd_after_target';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert!(absent_extra.is_empty());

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
        owner.lookup_request_id("w71-1m-pitr-keep").unwrap(),
        Some(req_keep_seq)
    );
    assert_eq!(
        owner.lookup_request_id("w71-1m-pitr-dropped").unwrap(),
        None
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
        other => panic!("expected Int nextval, got {other:?}"),
    };
    assert!(post_val > pre_seq_val);

    let reader = eng
        .authenticate(Credentials {
            username: "r1m".to_string(),
            password: reader_pw,
        })
        .await
        .unwrap();
    let r_b0 = rows_of(
        reader
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM items WHERE bucket = 0;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(r_b0[0].get("cnt"), Some(&Value::Int(10_000)));

    assert_eq!(
        eng.authenticate(Credentials {
            username: "disabled_1m".to_string(),
            password: disabled_pw,
        })
        .await
        .unwrap_err()
        .code,
        ErrorCode::Unauthenticated
    );

    let quota_sess = eng
        .authenticate(Credentials {
            username: "quota_1m".to_string(),
            password: quota_pw,
        })
        .await
        .unwrap();
    assert_eq!(
        quota_sess
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM quota_items;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::ResourceLimit
    );
    assert_eq!(
        reader
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM quota_items;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    let rto_s = t_rst.elapsed().as_secs_f64();
    peak_rss = peak_rss.max(rss_kib());
    let rst_disk_bytes = dir_bytes(&rst_dir);

    println!(
        "{{\"kind\":\"wave71_g7b_1m_targeted_pitr_fixed\",\"docs\":{total_docs},\"extra_excluded\":{extra_docs},\"max_frame_bytes\":16777216,\"target_commit_seq\":{target_cs},\"target_wal_seq\":{target_ws},\"bak_commit_seq\":{bak_cs},\"post_ckpt_seq\":{post_ckpt_seq},\"backup_chunks\":{},\"wal_archive_bytes\":{wal_archive_bytes},\"bak_disk_bytes\":{bak_disk_bytes},\"rst_disk_bytes\":{rst_disk_bytes},\"write_elapsed_s\":{write_elapsed_s:.2},\"backup_elapsed_s\":{bak_elapsed_s:.2},\"pitr_copy_elapsed_s\":{pitr_copy_s:.2},\"reopen_elapsed_s\":{reopen_s:.2},\"rto_s\":{rto_s:.2},\"peak_rss_kib\":{peak_rss},\"neg_future_rejected\":true,\"neg_wrong_key_rejected\":true,\"neg_post_ckpt_rejected\":true,\"g4_keep_ok\":true,\"g4_drop_ok\":true,\"seq_ok\":true,\"idx_ok\":true,\"sec_ok\":true,\"quota_zero_ok\":true,\"passed\":true}}",
        manifest.chunks.len(),
    );

    drop(quota_sess);
    drop(reader);
    drop(owner);
    eng.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
