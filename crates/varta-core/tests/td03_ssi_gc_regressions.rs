//! Deterministic SSI, MVCC GC, Branch Rotation, and VartaUndo Regression Fixtures.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use varta_core::{DurabilityMode, Engine, EngineConfig, IsolationLevel, QueryLanguage, Session};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::DiskConfig;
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

async fn open_with_approver(cfg: EngineConfig) -> (Arc<Engine>, Session, Session) {
    let eng = Arc::new(Engine::open(cfg).await.unwrap());
    let pass = SecretString::new("RegOwnerPass#2026!");
    let approver_pass = SecretString::new("RegApproverPass#2026!");
    let _ = eng.bootstrap_owner("owner", &pass);
    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let mut admin_grants = BTreeMap::new();
    admin_grants.insert("*".to_string(), [Permission::Admin].into_iter().collect());
    let _ = owner.create_user("approver", &approver_pass, admin_grants);
    let approver = eng
        .authenticate(Credentials {
            username: "approver".to_string(),
            password: approver_pass,
        })
        .await
        .unwrap();
    (eng, owner, approver)
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

#[tokio::test]
async fn reg_01_long_lived_branch_without_active_txns() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_ssi_history_txns: 64,
            temporal_retention_seqs: 64,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, owner, _) = open_with_approver(cfg).await;
    owner
        .query_with_language(
            "CREATE TABLE t1 (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t1 (_id, v) VALUES ('k', 0);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    owner.create_branch("idle_br", None).unwrap();
    for i in 1..=160i64 {
        let mut tx = owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        tx.query_with_language(
            &format!("UPDATE t1 SET v = {i} WHERE _id = 'k';"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        if i % 16 == 0 {
            let _ = eng.gc_versions().unwrap();
        }
    }
    let stats = eng.ssi_stats().unwrap();
    assert!(
        stats.history_entries < 64,
        "idle branch must not pin SSI history: {stats:?}"
    );
    owner.drop_branch("idle_br").unwrap();
}

#[tokio::test]
async fn reg_02_long_lived_active_serializable_txn_pins_and_unpins_ssi() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_ssi_history_txns: 32,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, owner, _) = open_with_approver(cfg).await;
    owner
        .query_with_language(
            "CREATE TABLE t2 (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t2 (_id, v) VALUES ('k1', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t2 (_id, v) VALUES ('k2', 2);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Hold a long-lived active Serializable snapshot.
    let mut pinning_tx = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = pinning_tx
        .query_with_language(
            "SELECT v FROM t2 WHERE _id = 'k1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    for i in 1..=10i64 {
        let mut tx = owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        tx.query_with_language(
            &format!("UPDATE t2 SET v = {i} WHERE _id = 'k2';"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let _ = eng.gc_versions().unwrap();
    let pinned_stats = eng.ssi_stats().unwrap();
    assert!(
        pinned_stats.history_entries >= 10,
        "active Serializable snapshot must retain SSI history: {pinned_stats:?}"
    );

    pinning_tx.rollback();
    let _ = eng.gc_versions().unwrap();
    let unpinned_stats = eng.ssi_stats().unwrap();
    assert!(
        unpinned_stats.history_entries < pinned_stats.history_entries,
        "SSI history must be pruned once active snapshot ends: before={pinned_stats:?}, after={unpinned_stats:?}"
    );
}

#[tokio::test]
async fn reg_03_concurrent_si_and_ssi_during_history_pruning() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_ssi_history_txns: 64,
            temporal_retention_seqs: 64,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, owner, _) = open_with_approver(cfg).await;
    owner
        .query_with_language(
            "CREATE TABLE t3 (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t3 (_id, v) VALUES ('si_row', 0);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t3 (_id, v) VALUES ('a', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t3 (_id, v) VALUES ('b', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    for i in 1..=40i64 {
        let mut si = owner
            .begin_with_isolation(IsolationLevel::SnapshotIsolation)
            .await
            .unwrap();
        si.query_with_language(
            &format!("UPDATE t3 SET v = {i} WHERE _id = 'si_row';"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        si.commit().await.unwrap();

        let mut ssi = owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        ssi.query_with_language(
            &format!("UPDATE t3 SET v = {i} WHERE _id = 'a';"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        ssi.commit().await.unwrap();

        if i % 8 == 0 {
            let _ = eng.gc_versions().unwrap();
        }
    }
    assert!(eng.ssi_stats().unwrap().history_entries < 64);
}

#[tokio::test]
async fn reg_04_temporal_visibility_across_pruning_and_checkpoint_recovery() {
    let dir = temp_dir("reg04_temporal");
    let key = EncryptionKey::from_bytes([0x44u8; 32]);
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        txn_config: TxnConfig {
            max_ssi_history_txns: 32,
            temporal_retention_seqs: 16,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };

    let base_seq;
    {
        let (eng, owner, _) = open_with_approver(cfg.clone()).await;
        owner
            .query_with_language(
                "CREATE TABLE t4 (_id TEXT PRIMARY KEY, v INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO t4 (_id, v) VALUES ('k', 100);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        owner.create_branch("pin_br", None).unwrap();
        base_seq = owner
            .list_branches()
            .unwrap()
            .into_iter()
            .find(|b| b.name == "pin_br")
            .unwrap()
            .base_seq;

        // Advance main past max_ssi_history_txns while pruning SSI history.
        for i in 1..=60i64 {
            let mut tx = owner
                .begin_with_isolation(IsolationLevel::Serializable)
                .await
                .unwrap();
            tx.query_with_language(
                &format!("UPDATE t4 SET v = {} WHERE _id = 'k';", 100 + i),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            if i % 10 == 0 {
                let _ = eng.gc_versions().unwrap();
            }
        }
        owner.checkpoint().await.unwrap();
    }

    // Reopen encrypted DB and verify branch & historical AS OF visibility survived SSI pruning.
    let (_eng2, owner2, _) = open_with_approver(cfg).await;
    let br_rows = extract_rows(
        owner2
            .query_on_branch(
                "pin_br",
                "SELECT v FROM t4 WHERE _id = 'k';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(br_rows[0]["v"], Value::Int(100));

    let hist_rows = extract_rows(
        owner2
            .query_with_language(
                &format!("SELECT v FROM t4 AS OF SYSTEM TIME {base_seq} WHERE _id = 'k';"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(hist_rows[0]["v"], Value::Int(100));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn reg_05_dangerous_ssi_dependency_structures_spanning_gc_cycles() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_ssi_history_txns: 128,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, owner, _) = open_with_approver(cfg).await;
    owner
        .query_with_language(
            "CREATE TABLE t5 (_id TEXT PRIMARY KEY, grp INT NOT NULL, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t5 (_id, grp, v) VALUES ('r1', 1, 10);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t5 (_id, grp, v) VALUES ('r2', 1, 10);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t5 (_id, grp, v) VALUES ('other', 2, 0);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // T1 and T2 both read r1 and r2 under Serializable.
    let mut t1 = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = t1
        .query_with_language(
            "SELECT v FROM t5 WHERE _id = 'r1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut t2 = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = t2
        .query_with_language(
            "SELECT v FROM t5 WHERE _id = 'r2';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Run unrelated commits and multiple gc_versions() cycles while T1 and T2 span GC.
    for i in 1..=20i64 {
        let mut tx = owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        tx.query_with_language(
            &format!("UPDATE t5 SET v = {i} WHERE _id = 'other';"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let _ = eng.gc_versions().unwrap();
    }

    // Complete write-skew cycle: T1 writes r2, T2 writes r1.
    t1.query_with_language(
        "UPDATE t5 SET v = 20 WHERE _id = 'r2';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "UPDATE t5 SET v = 20 WHERE _id = 'r1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    t1.commit().await.unwrap();
    let err = t2.commit().await.unwrap_err();
    assert_eq!(
        err.code,
        ErrorCode::Conflict,
        "SSI pruning must never discard dependencies needed to reject write-skew: {err:?}"
    );
}

#[tokio::test]
async fn reg_06_ssi_history_exhaustion_and_recovery() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_ssi_history_txns: 12,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, owner, _) = open_with_approver(cfg).await;
    owner
        .query_with_language(
            "CREATE TABLE t6 (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t6 (_id, v) VALUES ('k', 0);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t6 (_id, v) VALUES ('pin', 0);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut pin = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = pin
        .query_with_language(
            "SELECT v FROM t6 WHERE _id = 'pin';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut hit_limit = false;
    for i in 1..=30i64 {
        match owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
        {
            Ok(mut tx) => {
                tx.query_with_language(
                    &format!("UPDATE t6 SET v = {i} WHERE _id = 'k';"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                match tx.commit().await {
                    Ok(_) => {}
                    Err(e) if e.code == ErrorCode::ResourceLimit => {
                        hit_limit = true;
                        break;
                    }
                    Err(e) => panic!("unexpected error: {e:?}"),
                }
            }
            Err(e) if e.code == ErrorCode::ResourceLimit => {
                hit_limit = true;
                break;
            }
            Err(e) => panic!("unexpected begin error: {e:?}"),
        }
    }
    assert!(
        hit_limit,
        "expected ResourceLimit when SSI history is pinned"
    );

    // Release pin, prune, and verify recovery.
    pin.rollback();
    let _ = eng.gc_versions().unwrap();

    let mut after = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    after
        .query_with_language(
            "UPDATE t6 SET v = 999 WHERE _id = 'k';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    after.commit().await.unwrap();
}

#[tokio::test]
async fn reg_07_branch_rotation_with_active_workers_and_deferred_cleanup() {
    let (_eng, owner, _) = open_with_approver(EngineConfig::default()).await;
    owner
        .query_with_language(
            "CREATE TABLE t7 (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner.create_branch("rot_old", None).unwrap();

    let mut active_br_tx = owner
        .begin_on_branch("rot_old", IsolationLevel::Serializable)
        .await
        .unwrap();
    active_br_tx
        .query_with_language(
            "INSERT INTO t7 (_id, v) VALUES ('b1', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Must fail closed with Conflict while an active branch txn holds rot_old.
    let drop_err = owner.drop_branch("rot_old").unwrap_err();
    assert_eq!(drop_err.code, ErrorCode::Conflict);

    // Once worker completes, deferred cleanup succeeds.
    active_br_tx.commit().await.unwrap();
    owner.drop_branch("rot_old").unwrap();
    assert!(owner
        .list_branches()
        .unwrap()
        .into_iter()
        .all(|b| b.name != "rot_old"));
}

#[tokio::test]
async fn reg_08_concurrent_undo_with_ssi_pruning_and_vartarules() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_ssi_history_txns: 64,
            temporal_retention_seqs: 64,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, owner, approver) = open_with_approver(cfg).await;
    owner
        .query_with_language(
            "CREATE TABLE t8 (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t8 (_id, bal) VALUES ('a1', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO t8 (_id, bal) VALUES ('a2', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE RULE nonneg_t8 AS SELECT FALSE FROM t8 WHERE bal < 0;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut tx = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx.query_with_language(
        "UPDATE t8 SET bal = 150 WHERE _id = 'a1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let seq_to_undo = tx.commit().await.unwrap();

    // Advance unrelated writes and prune SSI history while keeping undo target safe.
    for i in 1..=20i64 {
        let mut w = owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        w.query_with_language(
            &format!("UPDATE t8 SET bal = {} WHERE _id = 'a2';", 100 + i),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        w.commit().await.unwrap();
        let _ = eng.gc_versions().unwrap();
    }

    let prv = owner.preview_undo(seq_to_undo, None, None, 1_000).unwrap();
    approver.approve_undo(&prv.undo_preview_id, 1_010).unwrap();
    let res = owner
        .execute_undo(&prv.undo_preview_id, "reg08-undo", 1_020)
        .unwrap();
    assert!(res.affected >= 1);

    let rows = extract_rows(
        owner
            .query_with_language(
                "SELECT bal FROM t8 WHERE _id = 'a1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows[0]["bal"], Value::Int(100));
}
