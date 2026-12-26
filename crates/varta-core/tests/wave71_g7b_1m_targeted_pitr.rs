//! Wave 71 (`OD-P3-W71-ADDENDUM-001`, `W71-G7B-01`):
//! 1,000,000-document targeted Point-in-Time Recovery (`restore_pitr(target_seq = Some(t) < bak_seq)`)
//! against unmodified frozen RC7 (`ddbde5f3be24c00dc597802a6b18fc6f11c94f5e`).
//!
//! Zero production edits. Verifies:
//! 1. Default `max_frame_bytes = 16 MiB` throughout write, backup (`VDBK v2` + `wal_archive.log`),
//!    targeted PITR (`target_seq < bak_seq`), and encrypted reopen.
//! 2. Exact `1,000,000`-row state restored (post-target `+3,000` inserts, `UPDATE` on `d0000000`,
//!    and `DELETE` on `d0000001` cleanly excluded).
//! 3. Secondary index parity (`WHERE bucket = 0` -> `10,000`).
//! 4. G4 request-ID idempotency fingerprint (`w71-1m-pitr-keep` present, `w71-1m-pitr-dropped` absent).
//! 5. Durable sequence monotonicity (`NEXTVAL('seq_1m') > pre_seq_val`).
//! 6. Durable `VDBSECC2` security catalog recovery (`bootstrap_owner` blocked, `r1m` reader allowed,
//!    `disabled_1m` rejected, `quota=0` tenant returns `ResourceLimit`).
//! 7. Negative controls: future `target_seq > bak_seq` fails closed; wrong backup key fails closed;
//!    post-checkpoint backup (where `wal.log` was reclaimed) fails closed for earlier `target_seq`
//!    (documenting the WAL-archival contract prior to `ADR-0040`).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use uuid::Uuid;
use varta_core::{
    restore_pitr, DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AeadCipher, Credentials, EncryptionKey, Permission, SecretString, TenantQuota,
};
use varta_storage::{peek_live_manifest_version, read_backup_manifest_v2, DiskConfig};
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w71_1m_pitr_{label}_{}", Uuid::new_v4()));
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

#[tokio::test]
#[ignore = "Heavy 1M-document targeted PITR qualification — run explicitly in release mode on CI/lab host"]
async fn wave71_g7b_1m_docs_targeted_pitr_security_g4_seq_and_neg_controls() {
    let total_docs: i64 = 1_000_000;
    let extra_docs: i64 = 3_000;
    let batch_size: i64 = 1_000;
    let expected_sum: i64 = 499_500_000; // sum_{i=0..1_000_000} (i % 1000)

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

    let (target_seq, bak_seq, pre_seq_val, req_keep_seq, bak_elapsed_s, post_ckpt_seq) = {
        // auto_maintenance=false keeps ALL WAL frames 1..=bak_seq intact for genuine
        // targeted PITR strictly earlier than backup sequence without intervening compaction.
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

        // Seed durable VDBSECC2 users, disabled account, and zero-quota tenant.
        let read_grants =
            BTreeMap::from([("items".to_string(), BTreeSet::from([Permission::Read]))]);
        owner
            .create_user("r1m", &reader_pw, read_grants.clone())
            .unwrap();
        owner
            .create_user("disabled_1m", &disabled_pw, read_grants.clone())
            .unwrap();
        owner.disable_user("disabled_1m").unwrap();
        owner
            .create_user("quota_1m", &quota_pw, read_grants)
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
            .assign_user_tenant_and_roles("quota_1m", "tenant_blocked", BTreeSet::new())
            .unwrap();

        // G4 request-ID tx before target_seq (MUST survive targeted PITR).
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

        // Populate remaining rows up to exactly 1,000,000 docs (1,000-doc batches << 16 MiB).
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

        // Capture exact PITR target at 1,000,000 documents.
        let t_seq = engine.metrics().latest_commit_seq;
        assert!(t_seq >= 1000, "unexpected target_seq={t_seq}");

        // Post-target erroneous writes that targeted PITR MUST cleanly exclude:
        //   - +3,000 extra rows
        //   - UPDATE d0000000 amount -> 999999
        //   - DELETE d0000001
        //   - G4 idempotent tx 'w71-1m-pitr-dropped'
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
        assert!(drop_seq > t_seq);

        // Backup contains chunked 1M+3k checkpoint AND full wal_archive.log (1..=bak_seq).
        let t_bk = Instant::now();
        let b_seq = owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        let bk_s = t_bk.elapsed().as_secs_f64();
        assert!(
            b_seq > t_seq,
            "bak_seq={b_seq} must exceed target_seq={t_seq}"
        );
        peak_rss = peak_rss.max(rss_kib());

        // Now checkpoint (reclaiming WAL 1..=b_seq), append one more write, and take a
        // post-checkpoint backup to verify targeted PITR to earlier target_seq fails closed.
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
        (t_seq, b_seq, pre_val, req_keep, bk_s, ckpt_seq)
    };
    let write_elapsed_s = t_write.elapsed().as_secs_f64();

    let manifest = read_backup_manifest_v2(&bak_dir, Some(&AeadCipher::new(&bak_key))).unwrap();
    assert!(
        manifest.wal_archive_file.is_some(),
        "backup must declare wal_archive.log for targeted PITR"
    );
    let wal_archive_bytes = fs::metadata(bak_dir.join("wal_archive.log")).unwrap().len();
    let bak_disk_bytes = dir_bytes(&bak_dir);

    // Negative Control A: unreachable future target_seq > bak_seq must fail closed.
    let future_err = restore_pitr(
        &bak_dir,
        &rst_neg_dir,
        Some(&bak_key),
        Some(&rst_key),
        Some(bak_seq + 100),
        false,
    )
    .expect_err("future target_seq must fail closed");
    assert!(
        matches!(future_err.code, ErrorCode::NotFound | ErrorCode::Corruption),
        "unexpected future target_seq error: {future_err:?}"
    );
    assert!(
        !rst_neg_dir.exists(),
        "failed restore must clean up staging dir"
    );

    // Negative Control B: wrong backup key must fail closed.
    let wrong_err = restore_pitr(
        &bak_dir,
        &rst_neg_dir,
        Some(&wrong_key),
        Some(&rst_key),
        Some(target_seq),
        false,
    )
    .expect_err("wrong backup key must fail closed");
    assert!(
        matches!(
            wrong_err.code,
            ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
        ),
        "unexpected wrong-key error: {wrong_err:?}"
    );

    // Negative Control C: post-checkpoint backup (WAL reclaimed) must fail closed for earlier target_seq.
    let post_ckpt_err = restore_pitr(
        &bak_post_ckpt_dir,
        &rst_neg_dir,
        Some(&bak_key),
        Some(&rst_key),
        Some(target_seq),
        false,
    )
    .expect_err("post-checkpoint backup without historical WAL archive must fail closed");
    assert!(
        matches!(
            post_ckpt_err.code,
            ErrorCode::NotFound | ErrorCode::Corruption
        ),
        "unexpected post-checkpoint PITR error: {post_ckpt_err:?}"
    );

    // Positive 1M Targeted PITR strictly earlier than backup sequence!
    let t_rst = Instant::now();
    let r_seq = restore_pitr(
        &bak_dir,
        &rst_dir,
        Some(&bak_key),
        Some(&rst_key),
        Some(target_seq),
        false,
    )
    .unwrap();
    let pitr_copy_s = t_rst.elapsed().as_secs_f64();
    assert_eq!(r_seq, target_seq);
    assert_eq!(
        peek_live_manifest_version(&rst_dir.join("manifest.vdb")).unwrap(),
        1,
        "WAL-only targeted PITR must emit canonical v1 manifest"
    );

    let t_open = Instant::now();
    let eng = Engine::open(disk_cfg_no_auto_ckpt(rst_dir.clone(), rst_key, true))
        .await
        .unwrap();
    let reopen_s = t_open.elapsed().as_secs_f64();
    peak_rss = peak_rss.max(rss_kib());

    // Security check: bootstrap_owner must fail closed.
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

    // Exact 1,000,000-row count & SUM (all post-target inserts excluded).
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

    // Verify pre-UPDATE d0000000, surviving d0000001, absent d1000000 & d_after_target.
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
    assert!(
        absent_extra.is_empty(),
        "post-target rows leaked: {absent_extra:?}"
    );

    // Secondary index parity.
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

    // G4 idempotency fingerprints: pre-target kept, post-target dropped.
    assert_eq!(
        owner.lookup_request_id("w71-1m-pitr-keep").unwrap(),
        Some(req_keep_seq)
    );
    assert_eq!(
        owner.lookup_request_id("w71-1m-pitr-dropped").unwrap(),
        None
    );

    // Durable sequence monotonicity.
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
    assert!(
        post_val > pre_seq_val,
        "post_val={post_val} must exceed pre={pre_seq_val}"
    );

    // Durable VDBSECC2 checks: reader allowed, disabled rejected, quota=0 ResourceLimit.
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

    let dis_err = eng
        .authenticate(Credentials {
            username: "disabled_1m".to_string(),
            password: disabled_pw,
        })
        .await
        .expect_err("disabled user must stay rejected after 1M targeted PITR");
    assert_eq!(dis_err.code, ErrorCode::Unauthenticated);

    let quota_sess = eng
        .authenticate(Credentials {
            username: "quota_1m".to_string(),
            password: quota_pw,
        })
        .await
        .unwrap();
    let quota_err = quota_sess
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM items WHERE bucket = 0;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .expect_err("quota=0 tenant must fail closed after 1M targeted PITR");
    assert_eq!(quota_err.code, ErrorCode::ResourceLimit);

    let rto_s = t_rst.elapsed().as_secs_f64();
    peak_rss = peak_rss.max(rss_kib());
    let rst_disk_bytes = dir_bytes(&rst_dir);

    println!(
        "{{\"kind\":\"wave71_g7b_1m_targeted_pitr\",\"docs\":{total_docs},\"extra_excluded\":{extra_docs},\"max_frame_bytes\":16777216,\"target_seq\":{target_seq},\"bak_seq\":{bak_seq},\"post_ckpt_seq\":{post_ckpt_seq},\"backup_chunks\":{},\"wal_archive_bytes\":{wal_archive_bytes},\"bak_disk_bytes\":{bak_disk_bytes},\"rst_disk_bytes\":{rst_disk_bytes},\"write_elapsed_s\":{write_elapsed_s:.2},\"backup_elapsed_s\":{bak_elapsed_s:.2},\"pitr_copy_elapsed_s\":{pitr_copy_s:.2},\"reopen_elapsed_s\":{reopen_s:.2},\"rto_s\":{rto_s:.2},\"peak_rss_kib\":{peak_rss},\"neg_future_rejected\":true,\"neg_wrong_key_rejected\":true,\"neg_post_ckpt_rejected\":true,\"g4_keep_ok\":true,\"g4_drop_ok\":true,\"seq_ok\":true,\"idx_ok\":true,\"sec_ok\":true,\"quota_zero_ok\":true,\"passed\":true}}",
        manifest.chunks.len(),
    );

    drop(quota_sess);
    drop(reader);
    drop(owner);
    eng.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
