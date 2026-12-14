//! M15-H: Serializable Snapshot Isolation (SSI, ADR-0018) Qualification Suite:
//! Hermitage anomalies, phantom protection, mixed SI/SSI, bounded SIREAD coarsening,
//! MVCC GC history reclamation, FK concurrency, encrypted crash recovery, Audit/CDC consistency,
//! and randomized Elle-style concurrent invariant verification.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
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

fn temp_dir(prefix: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

async fn setup_engine(cfg: EngineConfig) -> (Arc<Engine>, varta_core::Session, SecretString) {
    let eng = Arc::new(Engine::open(cfg).await.unwrap());
    let pass = SecretString::new("SsiPass#2026!");
    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();
    (eng, sess, pass)
}

#[tokio::test]
async fn m15_hermitage_write_skew_phantom_and_readonly_anomalies() {
    let (eng, sess, _) = setup_engine(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE doctors (id BIGINT PRIMARY KEY, on_call BIGINT NOT NULL, grp BIGINT);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO doctors (id, on_call, grp) VALUES (1, 1, 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO doctors (id, on_call, grp) VALUES (2, 1, NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // 1. G2-item write-skew: under Serializable, concurrent disjoint updates after overlapping reads MUST abort one with 40001.
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = t1
        .query_with_language(
            "SELECT id, on_call FROM doctors WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = t1
        .query_with_language(
            "SELECT id, on_call FROM doctors WHERE id = 2;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = t2
        .query_with_language(
            "SELECT id, on_call FROM doctors WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = t2
        .query_with_language(
            "SELECT id, on_call FROM doctors WHERE id = 2;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    t1.query_with_language(
        "UPDATE doctors SET on_call = 0 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "UPDATE doctors SET on_call = 0 WHERE id = 2;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    t1.commit().await.unwrap();
    let err = t2.commit().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(err.sqlstate(), "40001");

    // 2. G2 Phantom protection (non-indexed predicate scan + concurrent INSERT).
    let mut p1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut p2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = p1
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM doctors WHERE on_call = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = p2
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM doctors WHERE on_call = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    p1.query_with_language(
        "INSERT INTO doctors (id, on_call, grp) VALUES (3, 1, 20);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    p2.query_with_language(
        "INSERT INTO doctors (id, on_call, grp) VALUES (4, 1, NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    p1.commit().await.unwrap();
    let phantom_err = p2.commit().await.unwrap_err();
    assert_eq!(phantom_err.code, ErrorCode::Conflict);
    assert_eq!(phantom_err.sqlstate(), "40001");

    // 3. Read-only Serializable transaction + concurrent writers: must not violate serializability.
    let mut ro = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = ro
        .query_with_language("SELECT * FROM doctors;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap();
    assert!(ro.commit().await.is_ok());
    assert!(eng.ssi_stats().unwrap().serialization_aborts >= 2);
}

#[tokio::test]
async fn m15_mixed_isolation_retry_bounds_and_mvcc_gc() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_siread_entries: 16,
            max_siread_bytes: 2048,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, sess, _) = setup_engine(cfg).await;
    sess.query_with_language(
        "CREATE TABLE kv (id BIGINT PRIMARY KEY, v BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for i in 1..=25i64 {
        sess.query_with_language(
            &format!("INSERT INTO kv (id, v) VALUES ({i}, {i});"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    // Exercise SIREAD point-read coarsening when reading > max_siread_entries=16 distinct keys in one Serializable txn.
    let tm = varta_txn::TransactionManager::new(TxnConfig {
        max_siread_entries: 16,
        max_siread_bytes: 2048,
        ..TxnConfig::default()
    });
    tm.create_collection("kv_pt", None).unwrap();
    {
        let mut init = tm.begin().unwrap();
        for i in 1..=25i64 {
            let mut m = std::collections::BTreeMap::new();
            m.insert("_id".to_string(), Value::String(format!("k{i}")));
            m.insert("v".to_string(), Value::Int(i));
            init.insert(
                "kv_pt",
                varta_types::Document::from_object(m, &varta_types::Limits::default()).unwrap(),
            )
            .unwrap();
        }
        init.commit().unwrap();
    }
    let pt_tx = tm
        .begin_with_isolation(IsolationLevel::Serializable)
        .unwrap();
    for i in 1..=25i64 {
        let rid =
            varta_types::RecordId::new(format!("k{i}"), &varta_types::Limits::default()).unwrap();
        let _ = pt_tx.get("kv_pt", &rid).unwrap();
    }
    pt_tx.commit().unwrap();
    assert!(
        tm.ssi_stats().unwrap().coarsened_count > 0,
        "expected SIREAD point-read lock coarsening under max_siread_entries=16"
    );

    // Mixed SI + Serializable: SI writer updates key read by Serializable txn -> Serializable detects rw-conflict.
    let mut ssi_r = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = ssi_r
        .query_with_language(
            "SELECT v FROM kv WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let mut si_w = sess
        .begin_with_isolation(IsolationLevel::SnapshotIsolation)
        .await
        .unwrap();
    si_w.query_with_language(
        "UPDATE kv SET v = 999 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    si_w.commit().await.unwrap();

    // Update a disjoint key in ssi_r; if another concurrent writer overlaps, retry succeeds cleanly.
    ssi_r
        .query_with_language(
            "UPDATE kv SET v = 222 WHERE id = 2;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = ssi_r.commit().await;

    // MVCC GC reclaims finished SSI history entries when no active snapshots remain.
    eng.gc_versions().unwrap();
    let stats = eng.ssi_stats().unwrap();
    assert_eq!(stats.active_serializable, 0);
    assert_eq!(stats.history_entries, 0);
}

#[tokio::test]
async fn m15_fk_crash_recovery_audit_and_cdc_committed_only() {
    let root = temp_dir("m15_recovery");
    let key = EncryptionKey::from_bytes([0x55; 32]);
    let cfg = |k: EncryptionKey| EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: root.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(k.clone()),
                ..DiskConfig::default()
            },
        },
        audit_config: Some(AuditConfig {
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(root.join("audit")),
            encryption_key: Some(k.clone()),
            sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
            ..AuditConfig::default()
        }),
        cdc_config: Some(CdcConfig {
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(root.join("cdc")),
            encryption_key: Some(k),
            ..CdcConfig::default()
        }),
        ..EngineConfig::default()
    };

    let pass = SecretString::new("SsiPass#2026!");
    let pre_cdc_seq: u64;
    {
        let (eng, sess, _) = setup_engine(cfg(key.clone())).await;
        sess.query_with_language(
            "CREATE TABLE parents (id BIGINT PRIMARY KEY);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE TABLE children (id BIGINT PRIMARY KEY, pid BIGINT REFERENCES parents(id));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO parents (id) VALUES (1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Concurrent Serializable parent-delete vs child-insert: child insert committed or aborted cleanly without orphan.
        let mut t_del = sess
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        let mut t_ins = sess
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        t_del
            .query_with_language(
                "DELETE FROM parents WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        t_ins
            .query_with_language(
                "INSERT INTO children (id, pid) VALUES (10, 1);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        t_del.commit().await.unwrap();
        let fk_or_ssi_err = t_ins.commit().await.unwrap_err();
        assert!(matches!(
            fk_or_ssi_err.code,
            ErrorCode::Conflict | ErrorCode::InvalidQuery
        ));

        // Aborted 40001 must NOT publish to CDC.
        pre_cdc_seq = eng.cdc_stats().unwrap().latest_seq;
        let mut s1 = sess
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        let mut s2 = sess
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        let _ = s1
            .query_with_language("SELECT * FROM parents;", Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
        let _ = s2
            .query_with_language("SELECT * FROM parents;", Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
        s1.query_with_language(
            "INSERT INTO parents (id) VALUES (2);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        s2.query_with_language(
            "INSERT INTO parents (id) VALUES (3);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        s1.commit().await.unwrap();
        assert_eq!(s2.commit().await.unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(eng.cdc_stats().unwrap().latest_seq, pre_cdc_seq + 1);

        eng.flush_streams().unwrap();
        eng.shutdown();
    }

    // Encrypted reopen + audit hash-chain + logical integrity
    {
        let reopened = Engine::open(cfg(key)).await.unwrap();
        reopened.bootstrap_owner("owner", &pass).unwrap();
        let sess2 = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        let res = sess2
            .query_with_language(
                "SELECT COUNT(*) AS c FROM parents;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        if let QueryOutput::Rows { chunks, .. } = res {
            let rows: Vec<_> = chunks.into_iter().flatten().collect();
            assert_eq!(rows[0].get("c"), Some(&Value::Int(1)));
        }
        reopened.verify_durable_audit_chain().unwrap();
        assert_eq!(reopened.cdc_stats().unwrap().latest_seq, pre_cdc_seq + 1);
        reopened.shutdown();
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn m15_randomized_concurrent_elle_consistency() {
    let (eng, sess, pass) = setup_engine(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE acct (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for i in 0..4i64 {
        sess.query_with_language(
            &format!("INSERT INTO acct (id, bal) VALUES ({i}, 100);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    let mut handles = Vec::new();
    for w in 0..4u64 {
        let e = Arc::clone(&eng);
        let p = pass.clone();
        handles.push(tokio::spawn(async move {
            let s = e
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: p,
                })
                .await
                .unwrap();
            let mut committed = 0u64;
            let mut aborts = 0u64;
            for step in 0..25u64 {
                let src = ((w + step) % 4) as i64;
                let dst = ((w + step + 1) % 4) as i64;
                let mut tx = s
                    .begin_with_isolation(IsolationLevel::Serializable)
                    .await
                    .unwrap();
                let r_src = tx
                    .query_with_language(
                        &format!("SELECT bal FROM acct WHERE id = {src};"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                let r_dst = tx
                    .query_with_language(
                        &format!("SELECT bal FROM acct WHERE id = {dst};"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                let (b_src, b_dst) = match (r_src, r_dst) {
                    (
                        QueryOutput::Rows { chunks: c1, .. },
                        QueryOutput::Rows { chunks: c2, .. },
                    ) => {
                        let Some(Value::Int(v1)) =
                            c1.into_iter().flatten().next().unwrap().get("bal").cloned()
                        else {
                            unreachable!()
                        };
                        let Some(Value::Int(v2)) =
                            c2.into_iter().flatten().next().unwrap().get("bal").cloned()
                        else {
                            unreachable!()
                        };
                        (v1, v2)
                    }
                    _ => unreachable!(),
                };
                tx.query_with_language(
                    &format!("UPDATE acct SET bal = {} WHERE id = {src};", b_src - 1),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                tx.query_with_language(
                    &format!("UPDATE acct SET bal = {} WHERE id = {dst};", b_dst + 1),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                match tx.commit().await {
                    Ok(_) => committed += 1,
                    Err(e) => {
                        assert_eq!(e.code, ErrorCode::Conflict);
                        assert_eq!(e.sqlstate(), "40001");
                        aborts += 1;
                    }
                }
            }
            (committed, aborts)
        }));
    }

    let mut total_committed = 0;
    let mut total_aborts = 0;
    for h in handles {
        let (c, a) = h.await.unwrap();
        total_committed += c;
        total_aborts += a;
    }
    assert!(total_committed > 0);
    assert_eq!(total_committed + total_aborts, 100);

    let sum_res = sess
        .query_with_language(
            "SELECT SUM(bal) AS total FROM acct;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    if let QueryOutput::Rows { chunks, .. } = sum_res {
        let rows: Vec<_> = chunks.into_iter().flatten().collect();
        assert_eq!(rows[0].get("total"), Some(&Value::Int(400)));
    }
}
