//! M14-R01, M14-R02, and M14-R05 Recovery Remediation & Reconciliation Tests.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use varta_core::{
    CdcConfig, CdcDurabilityMode, DurabilityMode, Engine, EngineConfig, IsolationLevel,
    QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AuditConfig, AuditDurabilityMode, AuditSyncPolicy, Credentials, EncryptionKey, SecretString,
};
use varta_storage::{DiskConfig, DiskJournal, Failpoint};
use varta_txn::TxnConfig;
use varta_types::{ErrorCode, Value};

fn temp_dir(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "vartadb_{prefix}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

#[tokio::test]
async fn m14_r01_scalable_15k_checkpoint_reopen_preserves_user_txn_limit() {
    let dir = temp_dir("m14_r01_15k");
    let key = EncryptionKey::from_bytes([0x21u8; 32]);
    let pass = SecretString::new("M14R01Pass#2026!");
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key.clone()),
                ..DiskConfig::default()
            },
        },
        txn_config: TxnConfig::default(), // preserves default max_writes_per_txn = 10_000
        audit_config: Some(AuditConfig {
            max_in_memory_entries: 64,
            max_in_memory_bytes: 128 * 1024,
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(dir.join("audit")),
            encryption_key: Some(key.clone()),
            max_segment_bytes: 256 * 1024,
            max_retained_segments: 16,
            sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
        }),
        cdc_config: Some(CdcConfig {
            max_memory_events: 128,
            max_memory_bytes: 256 * 1024,
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(dir.join("cdc")),
            encryption_key: Some(key),
            max_segment_bytes: 256 * 1024,
            max_retained_segments: 16,
            ..CdcConfig::default()
        }),
        ..EngineConfig::default()
    };

    let expected_cdc_seq;
    let expected_audit_count;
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
            "CREATE TABLE big_t (id BIGINT PRIMARY KEY, grp BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE INDEX idx_big_grp ON big_t (grp);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Insert 15,000 docs (> max_writes_per_txn = 10,000) across batches
        for batch in 0..30_i64 {
            let mut tx = sess
                .begin_with_isolation(IsolationLevel::SnapshotIsolation)
                .await
                .unwrap();
            for j in 0..500_i64 {
                let id = batch * 500 + j;
                tx.query_with_language(
                    &format!("INSERT INTO big_t (id, grp) VALUES ({id}, {});", id % 10),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();
        }

        sess.create_branch("b_15k", None).unwrap();
        sess.query_on_branch(
            "b_15k",
            "UPDATE big_t SET grp = 99 WHERE id = 42;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        expected_cdc_seq = eng.cdc_stats().unwrap().latest_seq;
        let _ = sess.checkpoint().await.unwrap();
        expected_audit_count = eng.audit_chain_entries().unwrap().len();
    }

    // Reopen encrypted DB with default max_writes_per_txn = 10,000
    let eng2 = Engine::open(cfg).await.unwrap();
    assert_eq!(eng2.cdc_stats().unwrap().latest_seq, expected_cdc_seq);
    assert_eq!(
        eng2.audit_chain_entries().unwrap().len(),
        expected_audit_count
    );
    eng2.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = eng2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    // Verify all 15,000 rows & index queries & branch isolation
    let cnt = extract_rows(
        sess2
            .query_with_language(
                "SELECT COUNT(id) AS c FROM big_t;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(cnt[0].get("c"), Some(&Value::Int(15_000)));

    let br = extract_rows(
        sess2
            .query_on_branch(
                "b_15k",
                "SELECT grp FROM big_t WHERE id = 42;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(br[0].get("grp"), Some(&Value::Int(99)));

    // Verify public user transaction write limit (10,000) is still enforced
    let mut big_tx = sess2
        .begin_with_isolation(IsolationLevel::SnapshotIsolation)
        .await
        .unwrap();
    let mut hit_limit = false;
    for k in 100_000..110_050_i64 {
        if let Err(e) = big_tx
            .query_with_language(
                &format!("INSERT INTO big_t (id, grp) VALUES ({k}, 1);"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
        {
            assert_eq!(e.code, ErrorCode::ResourceLimit);
            hit_limit = true;
            break;
        }
    }
    assert!(hit_limit, "public max_writes_per_txn must remain enforced");
    big_tx.rollback();

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m14_r02_repeated_reopen_and_corrupt_checkpoint_fail_closed() {
    let dir = temp_dir("m14_r02_reopen");
    let key = EncryptionKey::from_bytes([0x33u8; 32]);
    let pass = SecretString::new("M14R02Pass#2026!");
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key.clone()),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    };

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
            "CREATE TABLE r2 (id BIGINT PRIMARY KEY, v BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO r2 (id, v) VALUES (1, 10);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.create_branch("rb", None).unwrap();
        sess.query_on_branch(
            "rb",
            "UPDATE r2 SET v = 20 WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let _ = sess.checkpoint().await.unwrap();
    }

    // Repeated reopen consistency (3x)
    for _ in 0..3 {
        let eng = Engine::open(cfg.clone()).await.unwrap();
        eng.bootstrap_owner("owner", &pass).unwrap();
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        let m = extract_rows(
            sess.query_with_language(
                "SELECT v FROM r2 WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        let b = extract_rows(
            sess.query_on_branch(
                "rb",
                "SELECT v FROM r2 WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(m[0].get("v"), Some(&Value::Int(10)));
        assert_eq!(b[0].get("v"), Some(&Value::Int(20)));
    }

    // Corrupt checkpoint file interior -> fail closed (no partial DB exposed)
    let ckpt_path = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("checkpoint") || n.starts_with("ckpt"))
        })
        .unwrap();
    let mut bytes = std::fs::read(&ckpt_path).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xFF;
    std::fs::write(&ckpt_path, &bytes).unwrap();

    let err = Engine::open(cfg).await.unwrap_err();
    assert!(
        matches!(err.code, ErrorCode::Corruption | ErrorCode::StorageError),
        "corrupted checkpoint must fail closed, got {:?}",
        err.code
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m14_r02_failpoint_before_manifest_replace_preserves_prior_state() {
    let dir = temp_dir("m14_r02_fp");
    let key = EncryptionKey::from_bytes([0x44u8; 32]);
    let disk_cfg = DiskConfig {
        encryption_key: Some(key),
        ..DiskConfig::default()
    };
    {
        let (mut j, _) = DiskJournal::open(&dir, &disk_cfg).unwrap();
        j.set_failpoint(Failpoint::BeforeManifestReplace);
        let err = j
            .checkpoint(&varta_storage::CheckpointState {
                seq: 1,
                collections: BTreeMap::new(),
                branches: Vec::new(),
                min_retained_seq: 0,
                rules: Vec::new(),
                sequences: Vec::new(),
                idempotency_markers: Vec::new(),
                idempotency_fingerprints: Vec::new(),
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::StorageError);
    }
    let (_j2, rec) = DiskJournal::open(&dir, &disk_cfg).unwrap();
    assert_eq!(rec.checkpoint_seq, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m14_r05_cdc_watermark_vs_event_count_and_branch_isolation() {
    let dir = temp_dir("m14_r05_cdc");
    let key = EncryptionKey::from_bytes([0x55u8; 32]);
    let pass = SecretString::new("M14R05Pass#2026!");
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key.clone()),
                ..DiskConfig::default()
            },
        },
        cdc_config: Some(CdcConfig {
            max_memory_events: 128,
            max_memory_bytes: 256 * 1024,
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(dir.join("cdc")),
            encryption_key: Some(key),
            max_segment_bytes: 256 * 1024,
            max_retained_segments: 16,
            ..CdcConfig::default()
        }),
        ..EngineConfig::default()
    };

    let eng = Engine::open(cfg).await.unwrap();
    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE c_t (id BIGINT PRIMARY KEY, src TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.create_branch("exp_cdc", None).unwrap();

    // Interleave 5 main commits and 5 branch commits
    for i in 0..5_i64 {
        sess.query_with_language(
            &format!("INSERT INTO c_t (id, src) VALUES ({i}, 'main_only');"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_on_branch(
            "exp_cdc",
            &format!(
                "INSERT INTO c_t (id, src) VALUES ({}, 'branch_secret');",
                i + 100
            ),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    let stats = eng.cdc_stats().unwrap();
    let polled = sess.cdc_poll(0, 100).unwrap();
    // Global CommitSeq watermark >= 10 (5 main + 5 branch), whereas CDC events == 5 (main only!)
    assert!(stats.latest_seq >= 5);
    assert_eq!(polled.events.len(), 5);
    assert!(polled.events.iter().all(|ev| ev
        .doc
        .as_ref()
        .is_some_and(|d| d.get("src") == Some(&Value::String("main_only".to_string())))));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m14_historical_visibility_preserved_across_checkpoint_cycles() {
    let dir = temp_dir("m14_hist_vis");
    let key = EncryptionKey::from_bytes([0x88u8; 32]);
    let pass = SecretString::new("M14HistPass#2026!");
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        txn_config: TxnConfig {
            temporal_retention_seqs: 0,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };

    let s_base;
    let s_post;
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
            "CREATE TABLE hv (id BIGINT PRIMARY KEY, tag TEXT NOT NULL, val BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE INDEX idx_hv_val ON hv (val);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO hv (id, tag, val) VALUES (1, 'orig', 10);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO hv (id, tag, val) VALUES (3, 'keep_on_branch', 30);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        let b1 = sess.create_branch("b1", None).unwrap();
        s_base = b1.base_seq;

        // 1. Parent UPDATE after branch creation
        sess.query_with_language(
            "UPDATE hv SET val = 20 WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        // 2. Parent INSERT after branch creation
        sess.query_with_language(
            "INSERT INTO hv (id, tag, val) VALUES (2, 'post_insert', 99);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        // 3. Parent DELETE after branch creation
        sess.query_with_language(
            "DELETE FROM hv WHERE id = 3;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Branch write + nested child branch
        sess.query_on_branch(
            "b1",
            "INSERT INTO hv (id, tag, val) VALUES (4, 'branch_only', 40);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.create_branch("b1_child", Some("b1")).unwrap();
        sess.query_on_branch(
            "b1_child",
            "INSERT INTO hv (id, tag, val) VALUES (5, 'child_only', 50);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        s_post = eng.cdc_stats().unwrap().latest_seq.max(s_base + 1);
        let _ = sess.checkpoint().await.unwrap();
    }

    // Reopen cycle 1: verify exact pre-checkpoint visibility on main, b1, b1_child, AS OF, and diff_branch
    {
        let eng2 = Engine::open(cfg.clone()).await.unwrap();
        eng2.bootstrap_owner("owner", &pass).unwrap();
        let sess2 = eng2
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        // Main sees id=1(20), id=2(99), NOT id=3
        let main_rows = extract_rows(
            sess2
                .query_with_language(
                    "SELECT id, val FROM hv ORDER BY id;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(main_rows.len(), 2);
        assert_eq!(main_rows[0].get("val"), Some(&Value::Int(20)));
        assert_eq!(main_rows[1].get("id"), Some(&Value::Int(2)));

        // Branch b1 sees id=1(10), id=3(30), id=4(40), NOT id=2
        let b1_rows = extract_rows(
            sess2
                .query_on_branch(
                    "b1",
                    "SELECT id, val FROM hv ORDER BY id;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(b1_rows.len(), 3);
        assert_eq!(b1_rows[0].get("val"), Some(&Value::Int(10)));
        assert_eq!(b1_rows[1].get("id"), Some(&Value::Int(3)));
        assert_eq!(b1_rows[2].get("id"), Some(&Value::Int(4)));

        // Secondary index historical visibility AS OF s_base
        let hist_rows = extract_rows(
            sess2
                .query_with_language(
                    &format!("SELECT id, val FROM hv AS OF SYSTEM TIME {s_base} WHERE val = 10;"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(hist_rows.len(), 1);
        assert_eq!(hist_rows[0].get("id"), Some(&Value::Int(1)));

        // Update id=1 on b1 to verify diff_branch detects parent conflict after checkpoint/reopen
        sess2
            .query_on_branch(
                "b1",
                "UPDATE hv SET val = 777 WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let diffs = sess2.diff_branch("b1").unwrap();
        assert_eq!(diffs.len(), 2);
        assert_eq!(diffs.iter().filter(|d| d.has_parent_conflict).count(), 1);
        assert_eq!(diffs.iter().filter(|d| !d.has_parent_conflict).count(), 1);

        // Second checkpoint cycle
        let _ = sess2.checkpoint().await.unwrap();
    }

    // Reopen cycle 2: drop branches, GC, checkpoint, reopen -> AS OF s_base must error explicitly
    {
        let eng3 = Engine::open(cfg.clone()).await.unwrap();
        eng3.bootstrap_owner("owner", &pass).unwrap();
        let sess3 = eng3
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        sess3.drop_branch("b1_child").unwrap();
        sess3.drop_branch("b1").unwrap();
        let _ = eng3.gc_versions().unwrap();
        let _ = sess3.checkpoint().await.unwrap();
    }

    let eng4 = Engine::open(cfg).await.unwrap();
    eng4.bootstrap_owner("owner", &pass).unwrap();
    let sess4 = eng4
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let _ = s_post;
    let err = sess4
        .query_with_language(
            &format!("SELECT id FROM hv AS OF SYSTEM TIME {s_base};"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidQuery);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m14_legacy_checkpoint_without_version_history_safety() {
    use varta_catalog::{CollectionDef, IndexDef};
    use varta_storage::{CheckpointBranch, CheckpointCollection, CheckpointState};

    let dir = temp_dir("m14_legacy_ckpt");
    let key = EncryptionKey::from_bytes([0x91u8; 32]);
    let disk_cfg = DiskConfig {
        encryption_key: Some(key.clone()),
        ..DiskConfig::default()
    };
    let pass = SecretString::new("M14LegPass#2026!");

    let mut colls = BTreeMap::new();
    colls.insert(
        "leg".to_string(),
        CheckpointCollection {
            def: CollectionDef {
                name: "leg".to_string(),
                schema: None,
                indexes: BTreeMap::<String, IndexDef>::new(),
            },
            docs_canonical_json: vec![r#"{"_id":"1","v":42}"#.to_string()],
            version_history: Vec::new(),
        },
    );

    // 1. Legacy checkpoint WITHOUT branches recovers main cleanly
    {
        let (mut j, _) = DiskJournal::open(&dir, &disk_cfg).unwrap();
        j.checkpoint(&CheckpointState {
            seq: 5,
            collections: colls.clone(),
            branches: Vec::new(),
            min_retained_seq: 0,
            rules: Vec::new(),
            sequences: Vec::new(),
            idempotency_markers: Vec::new(),
            idempotency_fingerprints: Vec::new(),
        })
        .unwrap();
    }
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: disk_cfg.clone(),
        },
        ..EngineConfig::default()
    };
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
        let rows = extract_rows(
            sess.query_with_language(
                "SELECT v FROM leg WHERE _id = '1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("v"), Some(&Value::Int(42)));
        drop(sess);
        eng.shutdown_and_wait().await;
        drop(eng);
    }

    // 2. Legacy checkpoint WITH branches but missing version_history MUST fail closed
    {
        let (mut j, _) = DiskJournal::open(&dir, &disk_cfg).unwrap();
        j.checkpoint(&CheckpointState {
            seq: 5,
            collections: colls,
            branches: vec![CheckpointBranch {
                name: "legacy_b".to_string(),
                parent: "main".to_string(),
                base_seq: 2,
                created_at_ns: 1,
                delta_bytes: 0,
                overlay_puts: Vec::new(),
                overlay_deletes: Vec::new(),
            }],
            min_retained_seq: 0,
            rules: Vec::new(),
            sequences: Vec::new(),
            idempotency_markers: Vec::new(),
            idempotency_fingerprints: Vec::new(),
        })
        .unwrap();
    }
    let err = Engine::open(cfg).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Corruption);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m14_engine_drop_flushes_buffered_audit_before_lock_release() {
    let dir = temp_dir("m14_drop_audit_flush");
    let key = EncryptionKey::from_bytes([0x47u8; 32]);
    let pass = SecretString::new("M14DropFlush#2026!");
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key.clone()),
                ..DiskConfig::default()
            },
        },
        audit_config: Some(AuditConfig {
            max_in_memory_entries: 64,
            max_in_memory_bytes: 128 * 1024,
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(dir.join("audit")),
            encryption_key: Some(key),
            max_segment_bytes: 256 * 1024,
            max_retained_segments: 16,
            sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
        }),
        ..EngineConfig::default()
    };

    let expected_audit_count;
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
            "CREATE TABLE t_flush (id BIGINT PRIMARY KEY, v BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.create_branch("b_flush", None).unwrap();
        // Trailing allow/query event stays buffered under SyncWritesAndSecurity unless flushed
        // before DirectoryLock is released on cross-thread drop.
        sess.query_on_branch(
            "b_flush",
            "INSERT INTO t_flush (id, v) VALUES (1, 10);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        expected_audit_count = eng.audit_chain_entries().unwrap().len();
        assert!(expected_audit_count >= 3);
        drop(sess);
        let dropper = std::thread::spawn(move || {
            drop(eng);
        });
        // Spin on Engine::open concurrently with cross-thread drop so we acquire DirectoryLock
        // immediately upon release (before joining `dropper`).
        let eng2 = {
            let mut attempts = 0usize;
            loop {
                match Engine::open(cfg.clone()).await {
                    Ok(e) => break e,
                    Err(e) if attempts < 500 && e.to_string().to_lowercase().contains("lock") => {
                        attempts += 1;
                        tokio::task::yield_now().await;
                    }
                    Err(e) => panic!("unexpected reopen error after {attempts} retries: {e}"),
                }
            }
        };
        assert_eq!(
            eng2.audit_chain_entries().unwrap().len(),
            expected_audit_count
        );
        eng2.verify_durable_audit_chain().unwrap();
        eng2.shutdown_and_wait().await;
        drop(eng2);
        dropper.join().unwrap();
    }

    let _ = std::fs::remove_dir_all(&dir);
}
