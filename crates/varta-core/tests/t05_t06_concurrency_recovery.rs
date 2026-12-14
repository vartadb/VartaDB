#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use varta_core::{restore_backup, DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, Value};

fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn collect_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected rows, got {other:?}"),
    }
}

#[tokio::test]
async fn t05_concurrent_unique_fk_and_multi_row_rollback() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("t05-pass".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE parents (pid BIGINT PRIMARY KEY, code TEXT NOT NULL UNIQUE);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE TABLE children (cid BIGINT PRIMARY KEY, pid BIGINT REFERENCES parents(pid), qty BIGINT CHECK (qty >= 1));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    sess.query_with_language(
        "INSERT INTO parents (pid, code) VALUES (1, 'P1');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // 1. Concurrent unique-key insertion under Snapshot Isolation
    let mut tx1 = sess.begin().await.unwrap();
    let mut tx2 = sess.begin().await.unwrap();
    tx1.query_with_language(
        "INSERT INTO parents (pid, code) VALUES (2, 'DUP_CODE');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    tx2.query_with_language(
        "INSERT INTO parents (pid, code) VALUES (3, 'DUP_CODE');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    tx1.commit().await.unwrap();
    let err2 = tx2.commit().await.unwrap_err();
    assert!(matches!(
        err2.code,
        ErrorCode::AlreadyExists | ErrorCode::Conflict | ErrorCode::InvalidQuery
    ));

    let rows = collect_rows(
        sess.query_with_language(
            "SELECT pid, code FROM parents WHERE code = 'DUP_CODE';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows.len(), 1);

    // 2. Multi-row rollback on constraint failure: no partial commit
    let mut tx3 = sess.begin().await.unwrap();
    tx3.query_with_language(
        "INSERT INTO children (cid, pid, qty) VALUES (10, 1, 5);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let bad_chk = tx3
        .query_with_language(
            "INSERT INTO children (cid, pid, qty) VALUES (11, 1, 0);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await;
    assert!(bad_chk.is_err());
    tx3.rollback();

    let c_rows = collect_rows(
        sess.query_with_language(
            "SELECT cid FROM children;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert!(c_rows.is_empty());

    // 3. Concurrent parent deletion vs FK child insertion (`OD-33` / `ADR-0015`):
    //    Must NEVER permit committed orphan records under either commit ordering!
    let mut tx_del_1 = sess.begin().await.unwrap();
    let mut tx_ins_1 = sess.begin().await.unwrap();
    tx_del_1
        .query_with_language(
            "DELETE FROM parents WHERE pid = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_ins_1
        .query_with_language(
            "INSERT INTO children (cid, pid, qty) VALUES (20, 1, 2);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // Ordering A: parent delete commits first -> child insert MUST fail at commit!
    tx_del_1.commit().await.unwrap();
    let ins_err = tx_ins_1.commit().await.unwrap_err();
    assert_eq!(ins_err.code, ErrorCode::InvalidQuery);
    let orphans_a = collect_rows(
        sess.query_with_language(
            "SELECT cid FROM children WHERE cid = 20;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert!(orphans_a.is_empty(), "orphan child must not commit");

    // Ordering B: child insert commits first -> parent delete MUST fail at commit!
    sess.query_with_language(
        "INSERT INTO parents (pid, code) VALUES (1, 'P1_REINSERT');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let mut tx_del_2 = sess.begin().await.unwrap();
    let mut tx_ins_2 = sess.begin().await.unwrap();
    tx_del_2
        .query_with_language(
            "DELETE FROM parents WHERE pid = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_ins_2
        .query_with_language(
            "INSERT INTO children (cid, pid, qty) VALUES (21, 1, 3);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_ins_2.commit().await.unwrap();
    let del_err = tx_del_2.commit().await.unwrap_err();
    assert_eq!(del_err.code, ErrorCode::ConstraintViolation);
    let parent_still_there = collect_rows(
        sess.query_with_language(
            "SELECT pid FROM parents WHERE pid = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        parent_still_there.len(),
        1,
        "referenced parent must not be deleted"
    );
}

#[tokio::test]
async fn t06_disk_restart_composite_keys_checkpoint_and_backup_restore() {
    let root = unique_temp_dir("t06_disk");
    let data_dir = root.join("data");
    let backup_dir = root.join("backup");
    let restore_dir = root.join("restored");
    let key = EncryptionKey::generate();
    let backup_key = EncryptionKey::generate();
    let pass = SecretString::new("t06-pass".to_string());

    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: data_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        sess.query_with_language(
            "CREATE TABLE ledger (acct BIGINT NOT NULL, seq BIGINT NOT NULL, amt BIGINT CHECK (amt >= 0), PRIMARY KEY (acct, seq));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO ledger (acct, seq, amt) VALUES (100, 1, 500);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO ledger (acct, seq, amt) VALUES (100, 2, 250);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Checkpoint and verify backup with composite keys
        sess.checkpoint().await.unwrap();
        sess.backup(&backup_dir, Some(backup_key.clone()), false)
            .await
            .unwrap();
    }

    // Reopen from disk and verify composite PK uniqueness + CHECK still enforced
    {
        let reopened = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: data_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        reopened.bootstrap_owner("owner", &pass).unwrap();
        let sess = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        let rows = collect_rows(
            sess.query_with_language(
                "SELECT acct, seq, amt FROM ledger ORDER BY seq ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows.len(), 2);

        // Composite PK duplicate must fail after restart
        let dup_err = sess
            .query_with_language(
                "INSERT INTO ledger (acct, seq, amt) VALUES (100, 1, 999);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            dup_err.code,
            ErrorCode::AlreadyExists | ErrorCode::Conflict | ErrorCode::InvalidQuery
        ));
    }

    // Restore from encrypted backup and verify composite key data & catalog
    restore_backup(
        &backup_dir,
        &restore_dir,
        Some(&backup_key),
        Some(&key),
        false,
    )
    .unwrap();
    {
        let restored = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: restore_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        restored.bootstrap_owner("owner", &pass).unwrap();
        let sess = restored
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();

        let rows = collect_rows(
            sess.query_with_language(
                "SELECT acct, seq, amt FROM ledger ORDER BY seq ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get("amt"), Some(&Value::Int(500)));
        assert_eq!(rows[1].get("amt"), Some(&Value::Int(250)));
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn od45_adr0015_referential_integrity_matrix() {
    let engine = std::sync::Arc::new(Engine::open(EngineConfig::default()).await.unwrap());
    let pass = SecretString::new("od45-pass".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();

    // 1. Self-referencing FK: employees(emp_id PK, mgr_id REFERENCES employees(emp_id))
    sess.query_with_language(
        "CREATE TABLE employees (emp_id BIGINT PRIMARY KEY, mgr_id BIGINT REFERENCES employees(emp_id), name TEXT);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    // Root employee with NULL mgr_id passes
    sess.query_with_language(
        "INSERT INTO employees (emp_id, mgr_id, name) VALUES (1, NULL, 'CEO');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    // Subordinate referencing CEO passes
    sess.query_with_language(
        "INSERT INTO employees (emp_id, mgr_id, name) VALUES (2, 1, 'VP');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    // Negative: Deleting CEO while VP references CEO fails
    let del_ceo = sess
        .query_with_language(
            "DELETE FROM employees WHERE emp_id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(del_ceo.code, ErrorCode::ConstraintViolation);

    // Concurrent manager delete vs subordinate insert (both commit orders -> zero orphans)
    sess.query_with_language(
        "INSERT INTO employees (emp_id, mgr_id, name) VALUES (10, 1, 'MgrA');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let mut tx_del_mgr = sess.begin().await.unwrap();
    let mut tx_ins_sub = sess.begin().await.unwrap();
    tx_del_mgr
        .query_with_language(
            "DELETE FROM employees WHERE emp_id = 10;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_ins_sub
        .query_with_language(
            "INSERT INTO employees (emp_id, mgr_id, name) VALUES (11, 10, 'SubA');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_ins_sub.commit().await.unwrap();
    let mgr_del_err = tx_del_mgr.commit().await.unwrap_err();
    assert_eq!(mgr_del_err.code, ErrorCode::ConstraintViolation);

    // 2. Composite FK with NULL-containing composite keys (MATCH SIMPLE)
    sess.query_with_language(
        "CREATE TABLE c_parents (k1 BIGINT, k2 BIGINT, PRIMARY KEY (k1, k2));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE TABLE c_children (id BIGINT PRIMARY KEY, k1 BIGINT, k2 BIGINT, FOREIGN KEY (k1, k2) REFERENCES c_parents(k1, k2));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO c_parents (k1, k2) VALUES (1, 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    // NULL-containing composite key passes without matching parent
    sess.query_with_language(
        "INSERT INTO c_children (id, k1, k2) VALUES (100, 1, NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    // Deleting parent (1, 10) succeeds when only (1, NULL) child exists
    sess.query_with_language(
        "DELETE FROM c_parents WHERE k1 = 1 AND k2 = 10;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // 3. Parent-child creation in same transaction + parent-key UPDATE vs child INSERT race
    let mut tx_same = sess.begin().await.unwrap();
    tx_same
        .query_with_language(
            "INSERT INTO c_parents (k1, k2) VALUES (2, 20);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_same
        .query_with_language(
            "INSERT INTO c_children (id, k1, k2) VALUES (200, 2, 20);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_same.commit().await.unwrap();

    // Concurrent parent-key UPDATE vs child INSERT
    sess.query_with_language(
        "INSERT INTO c_parents (k1, k2) VALUES (3, 30);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let mut tx_upd_p = sess.begin().await.unwrap();
    let mut tx_ins_c = sess.begin().await.unwrap();
    tx_upd_p
        .query_with_language(
            "UPDATE c_parents SET k2 = 31 WHERE k1 = 3 AND k2 = 30;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_ins_c
        .query_with_language(
            "INSERT INTO c_children (id, k1, k2) VALUES (300, 3, 30);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_upd_p.commit().await.unwrap();
    let ins_c_err = tx_ins_c.commit().await.unwrap_err();
    assert!(matches!(
        ins_c_err.code,
        ErrorCode::InvalidQuery | ErrorCode::ConstraintViolation
    ));

    // 4. High-contention concurrent tasks: 8 tasks racing parent delete vs child insert -> ZERO orphans
    for round in 0..8_i64 {
        let pkey = 1000 + round;
        sess.query_with_language(
            &format!("INSERT INTO c_parents (k1, k2) VALUES ({pkey}, 1);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        let mut handles = Vec::new();
        for tid in 0..8_i64 {
            let eng = std::sync::Arc::clone(&engine);
            let pw = pass.clone();
            handles.push(tokio::spawn(async move {
                let s = eng
                    .authenticate(Credentials {
                        username: "owner".to_string(),
                        password: pw,
                    })
                    .await
                    .unwrap();
                let mut tx = s.begin().await.unwrap();
                if tid % 2 == 0 {
                    let _ = tx
                        .query_with_language(
                            &format!("DELETE FROM c_parents WHERE k1 = {pkey} AND k2 = 1;"),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await;
                } else {
                    let cid = pkey * 100 + tid;
                    let _ = tx
                        .query_with_language(
                            &format!(
                                "INSERT INTO c_children (id, k1, k2) VALUES ({cid}, {pkey}, 1);"
                            ),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await;
                }
                let _ = tx.commit().await;
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
    }

    // Verify zero committed orphans across all rounds
    let orphans = collect_rows(
        sess.query_with_language(
            "SELECT c.id FROM c_children c LEFT JOIN c_parents p ON c.k1 = p.k1 WHERE c.k1 >= 1000 AND p.k1 IS NULL;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert!(
        orphans.is_empty(),
        "found committed orphan rows: {orphans:?}"
    );
}

#[tokio::test]
async fn od90_mvcc_gc_snapshot_protection_and_recovery() {
    let root = unique_temp_dir("od90_gc");
    let data_dir = root.join("data");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("od90-pass".to_string());

    {
        let engine = std::sync::Arc::new(
            Engine::open(EngineConfig {
                durability: DurabilityMode::Disk {
                    data_dir: data_dir.clone(),
                    disk_config: DiskConfig {
                        encryption_key: Some(key.clone()),
                        ..DiskConfig::default()
                    },
                },
                ..EngineConfig::default()
            })
            .await
            .unwrap(),
        );
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        sess.query_with_language(
            "CREATE TABLE gc_parents (p1 BIGINT, p2 BIGINT, code TEXT NOT NULL UNIQUE, PRIMARY KEY (p1, p2));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE TABLE gc_items (id BIGINT PRIMARY KEY, p1 BIGINT, p2 BIGINT, ver BIGINT, FOREIGN KEY (p1, p2) REFERENCES gc_parents(p1, p2));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        sess.query_with_language(
            "INSERT INTO gc_parents (p1, p2, code) VALUES (1, 10, 'P10');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO gc_items (id, p1, p2, ver) VALUES (1, 1, 10, 0);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // 1. Long-running reader pins oldest active snapshot (ver == 0)
        let mut tx_long_read = sess.begin().await.unwrap();
        let snap_before = collect_rows(
            tx_long_read
                .query_with_language(
                    "SELECT ver FROM gc_items WHERE id = 1;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(snap_before[0].get("ver"), Some(&Value::Int(0)));

        // 2. Concurrent updates + concurrent gc_versions() while tx_long_read is active
        for v in 1..=25_i64 {
            sess.query_with_language(
                &format!("UPDATE gc_items SET ver = {v} WHERE id = 1;"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            if v % 5 == 0 {
                let _ = engine.gc_versions().unwrap();
            }
        }

        // Oldest active snapshot MUST still see ver == 0 (never reclaimed!)
        let snap_during_gc = collect_rows(
            tx_long_read
                .query_with_language(
                    "SELECT ver FROM gc_items WHERE id = 1;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(snap_during_gc[0].get("ver"), Some(&Value::Int(0)));

        // 3. Release long-running reader; subsequent gc_versions() MUST reclaim superseded versions
        tx_long_read.rollback();
        let reclaimed = engine.gc_versions().unwrap();
        assert!(
            reclaimed >= 20,
            "expected >= 20 superseded versions reclaimed after reader exit, got {reclaimed}"
        );

        // 4. Latest committed value, unique constraint, and FK integrity remain intact after GC
        let latest = collect_rows(
            sess.query_with_language(
                "SELECT ver FROM gc_items WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(latest[0].get("ver"), Some(&Value::Int(25)));

        // Rollback after GC leaves state intact
        let mut tx_rb = sess.begin().await.unwrap();
        tx_rb
            .query_with_language(
                "UPDATE gc_items SET ver = 999 WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        tx_rb.rollback();

        // FK delete of referenced parent still rejected after GC
        let fk_err = sess
            .query_with_language(
                "DELETE FROM gc_parents WHERE p1 = 1 AND p2 = 10;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(fk_err.code, ErrorCode::ConstraintViolation);

        // Unique constraint on gc_parents.code still enforced after GC
        let uniq_err = sess
            .query_with_language(
                "INSERT INTO gc_parents (p1, p2, code) VALUES (2, 20, 'P10');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(uniq_err.code, ErrorCode::AlreadyExists);

        // 5. Concurrent GC + writers stress
        let eng_bg = std::sync::Arc::clone(&engine);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = std::sync::Arc::clone(&stop);
        let gc_task = tokio::spawn(async move {
            while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = eng_bg.gc_versions();
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        });
        for v in 26..=40_i64 {
            sess.query_with_language(
                &format!("UPDATE gc_items SET ver = {v} WHERE id = 1;"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        gc_task.await.unwrap();

        // Checkpoint + shutdown
        sess.checkpoint().await.unwrap();
        engine.shutdown();
    }

    // 6. Restart recovery verifies WAL/checkpoint durability after GC
    {
        let reopened = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir,
                disk_config: DiskConfig {
                    encryption_key: Some(key),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        reopened.bootstrap_owner("owner", &pass).unwrap();
        let sess = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        let rows = collect_rows(
            sess.query_with_language(
                "SELECT ver FROM gc_items WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows[0].get("ver"), Some(&Value::Int(40)));
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn od100_checkpoint_fk_graph_self_ref_corrupt_and_gc_integrity() {
    let root = std::env::temp_dir().join(format!(
        "varta_od100_ckpt_fk_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let data_dir = root.join("data");
    let key = EncryptionKey::from_bytes([0x5a; 32]);
    let pass = SecretString::new("OwnerPass123!".to_string());

    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: data_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        // Alphabetically reverse of topological parent -> child order:
        // c_root <- b_mid <- a_leaf, plus z_other_parent, self-ref b_self, composite z_comp_parent <- a_comp_child
        for ddl in [
            "CREATE TABLE c_root (id BIGINT PRIMARY KEY, name TEXT NOT NULL);",
            "CREATE TABLE z_other_parent (id BIGINT PRIMARY KEY, tag TEXT NOT NULL);",
            "CREATE TABLE b_mid (id BIGINT PRIMARY KEY, root_id BIGINT NOT NULL REFERENCES c_root(id));",
            "CREATE TABLE a_leaf (id BIGINT PRIMARY KEY, mid_id BIGINT NOT NULL REFERENCES b_mid(id));",
            "CREATE TABLE a_multi_child (id BIGINT PRIMARY KEY, r_id BIGINT NOT NULL REFERENCES c_root(id), o_id BIGINT NOT NULL REFERENCES z_other_parent(id));",
            "CREATE TABLE b_self (id BIGINT PRIMARY KEY, parent_id BIGINT REFERENCES b_self(id));",
            "CREATE TABLE z_comp_parent (k1 BIGINT NOT NULL, k2 TEXT NOT NULL, v BIGINT NOT NULL, PRIMARY KEY (k1, k2));",
            "CREATE TABLE a_comp_child (id BIGINT PRIMARY KEY, p1 BIGINT NOT NULL, p2 TEXT NOT NULL, FOREIGN KEY (p1, p2) REFERENCES z_comp_parent(k1, k2));",
        ] {
            sess.query_with_language(ddl, Params::new(), QueryLanguage::Sql)
                .await
                .unwrap();
        }

        // Circular FK forward reference: verify both tables can be created with NULLable cycle,
        // checkpointed, and reopened cleanly without topological sort failure
        for ddl in [
            "CREATE TABLE x_cyc (id BIGINT PRIMARY KEY, y_id BIGINT REFERENCES y_cyc(id));",
            "CREATE TABLE y_cyc (id BIGINT PRIMARY KEY, x_id BIGINT REFERENCES x_cyc(id));",
        ] {
            sess.query_with_language(ddl, Params::new(), QueryLanguage::Sql)
                .await
                .unwrap();
        }

        for ins in [
            "INSERT INTO c_root (id, name) VALUES (1, 'root1');",
            "INSERT INTO z_other_parent (id, tag) VALUES (10, 't10');",
            "INSERT INTO b_mid (id, root_id) VALUES (2, 1);",
            "INSERT INTO a_leaf (id, mid_id) VALUES (3, 2);",
            "INSERT INTO a_multi_child (id, r_id, o_id) VALUES (4, 1, 10);",
            "INSERT INTO b_self (id, parent_id) VALUES (100, NULL);",
            "INSERT INTO b_self (id, parent_id) VALUES (101, 100);",
            "INSERT INTO z_comp_parent (k1, k2, v) VALUES (7, 'us', 99);",
            "INSERT INTO a_comp_child (id, p1, p2) VALUES (8, 7, 'us');",
            "INSERT INTO x_cyc (id, y_id) VALUES (1, NULL);",
            "INSERT INTO y_cyc (id, x_id) VALUES (2, 1);",
        ] {
            sess.query_with_language(ins, Params::new(), QueryLanguage::Sql)
                .await
                .unwrap();
        }

        sess.checkpoint().await.unwrap();
        engine.shutdown();
    }

    // Reopen from checkpoint: topological restoration must succeed and enforce all FK constraints
    {
        let reopened = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: data_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        reopened.bootstrap_owner("owner", &pass).unwrap();
        let sess = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();

        let rows = collect_rows(
            sess.query_with_language(
                "SELECT id, p1, p2 FROM a_comp_child;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("p1"), Some(&Value::Int(7)));

        let fk_err = sess
            .query_with_language(
                "INSERT INTO a_leaf (id, mid_id) VALUES (99, 999);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            fk_err.code,
            ErrorCode::InvalidQuery | ErrorCode::ConstraintViolation
        ));

        let self_err = sess
            .query_with_language(
                "INSERT INTO b_self (id, parent_id) VALUES (102, 999);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            self_err.code,
            ErrorCode::InvalidQuery | ErrorCode::ConstraintViolation
        ));

        let comp_err = sess
            .query_with_language(
                "INSERT INTO a_comp_child (id, p1, p2) VALUES (9, 7, 'eu');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            comp_err.code,
            ErrorCode::InvalidQuery | ErrorCode::ConstraintViolation
        ));

        let cyc_fk_err = sess
            .query_with_language(
                "INSERT INTO x_cyc (id, y_id) VALUES (99, 999);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            cyc_fk_err.code,
            ErrorCode::InvalidQuery | ErrorCode::ConstraintViolation
        ));
        reopened.shutdown();
    }

    // Corrupt checkpoint file(s) in data_dir so Engine::open must fail closed (never silently drop constraints/data)
    let mut corrupted = 0usize;
    for entry in std::fs::read_dir(&data_dir).unwrap() {
        let p = entry.unwrap().path();
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            if name.starts_with("ckpt_") {
                std::fs::write(&p, b"CORRUPTED_CHECKPOINT_BYTES").unwrap();
                corrupted += 1;
            }
        }
    }
    assert!(
        corrupted >= 1,
        "expected at least one ckpt_* file in data_dir to corrupt"
    );
    let open_err = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await;
    assert!(
        open_err.is_err(),
        "corrupted checkpoint must fail closed on reopen"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn od108_sustained_full_engine_mvcc_gc_workload() {
    let root = std::env::temp_dir().join(format!(
        "varta_od108_mvcc_sustained_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let data_dir = root.join("data");
    let key = EncryptionKey::from_bytes([0x7c; 32]);
    let pass = SecretString::new("OwnerPass123!".to_string());

    let engine = std::sync::Arc::new(
        Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: data_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap(),
    );
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE sus_acct (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for id in 0..8i64 {
        sess.query_with_language(
            &format!("INSERT INTO sus_acct (id, bal) VALUES ({id}, 0);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    // Pre-authenticate sessions before starting the 5-second workload clock so debug-mode
    // Argon2id password verification on slower CI runners does not consume the workload window.
    let mut writer_sessions = Vec::with_capacity(4);
    for _ in 0..4 {
        writer_sessions.push(
            engine
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: pass.clone(),
                })
                .await
                .unwrap(),
        );
    }
    let reader_sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();

    let started = std::time::Instant::now();
    let duration = std::time::Duration::from_secs(5);
    let ops = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let conflicts = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let reclaimed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));

    // 4 concurrent writers updating disjoint accounts + 1 reader cycling snapshots + 1 GC task
    let mut handles = Vec::new();
    for (w, s) in writer_sessions.into_iter().enumerate() {
        let w = w as i64;
        let ops_c = std::sync::Arc::clone(&ops);
        let conf_c = std::sync::Arc::clone(&conflicts);
        handles.push(tokio::spawn(async move {
            let mut val = 0i64;
            while started.elapsed() < duration {
                val += 1;
                let id = w * 2 + (val % 2);
                match s
                    .query_with_language(
                        &format!("UPDATE sus_acct SET bal = {val} WHERE id = {id};"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                {
                    Ok(_) => {
                        ops_c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    Err(_) => {
                        conf_c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
        }));
    }

    let rec_c_reader = reader_sess;
    handles.push(tokio::spawn(async move {
        let s = rec_c_reader;
        while started.elapsed() < duration {
            let mut tx = s.begin().await.unwrap();
            let _ = tx
                .query_with_language(
                    "SELECT COUNT(*) AS c FROM sus_acct;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            tx.rollback();
        }
    }));

    let eng_gc = std::sync::Arc::clone(&engine);
    let rec_c = std::sync::Arc::clone(&reclaimed);
    handles.push(tokio::spawn(async move {
        while started.elapsed() < duration {
            let n = eng_gc.gc_versions().unwrap() as u64;
            rec_c.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }));

    for h in handles {
        h.await.unwrap();
    }

    let elapsed = started.elapsed().as_secs_f64();
    let final_gc = engine.gc_versions().unwrap() as u64;
    let total_reclaimed =
        reclaimed.fetch_add(final_gc, std::sync::atomic::Ordering::Relaxed) + final_gc;
    let total_ops = ops.load(std::sync::atomic::Ordering::Relaxed);
    let total_conflicts = conflicts.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        total_ops >= 20,
        "expected sustained updates, got {total_ops}"
    );
    assert!(
        total_reclaimed >= total_ops / 2,
        "expected bounded version reclamation: reclaimed={total_reclaimed}, ops={total_ops}"
    );
    eprintln!(
        "OD108_SUSTAINED_FULL_ENGINE: elapsed={elapsed:.2}s ops={total_ops} ops_per_sec={:.1} conflicts={total_conflicts} reclaimed_versions={total_reclaimed}",
        total_ops as f64 / elapsed
    );

    sess.checkpoint().await.unwrap();
    let _ = engine;
    let _ = std::fs::remove_dir_all(&root);
}
