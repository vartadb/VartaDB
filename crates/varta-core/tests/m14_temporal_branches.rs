//! M14 Temporal Snapshots & Copy-on-Write Branches Qualification Suite (`ADR-0019`).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use varta_core::{DurabilityMode, Engine, EngineConfig, IsolationLevel, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{
    Credentials, EncryptionKey, MaskRule, Permission, RowFieldPolicy, SecretString,
};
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

async fn open_authed(cfg: EngineConfig) -> (Arc<Engine>, varta_core::Session) {
    let eng = Arc::new(Engine::open(cfg).await.unwrap());
    let pass = SecretString::new("M14QualPass#2026!");
    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    (eng, sess)
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

#[tokio::test]
async fn m14_branch_create_drop_and_child_guard() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;

    let dev = sess.create_branch("dev", None).unwrap();
    assert_eq!(dev.name, "dev");
    assert_eq!(dev.parent, "main");

    let child = sess.create_branch("dev_child", Some("dev")).unwrap();
    assert_eq!(child.parent, "dev");

    // Duplicate branch name rejected
    let dup = sess.create_branch("dev", None).unwrap_err();
    assert_eq!(dup.code, ErrorCode::AlreadyExists);

    // Dropping main rejected
    let drop_main = sess.drop_branch("main").unwrap_err();
    assert_eq!(drop_main.code, ErrorCode::InvalidQuery);

    // Dropping parent while child exists rejected
    let drop_parent = sess.drop_branch("dev").unwrap_err();
    assert_eq!(drop_parent.code, ErrorCode::Conflict);

    // Drop child first, then parent succeeds
    sess.drop_branch("dev_child").unwrap();
    sess.drop_branch("dev").unwrap();
    assert!(sess.list_branches().unwrap().is_empty());
}

#[tokio::test]
async fn m14_snapshot_visibility_and_branch_isolation() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE kv (id BIGINT PRIMARY KEY, val BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO kv (id, val) VALUES (1, 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let exp = sess.create_branch("exp", None).unwrap();
    assert!(exp.base_seq >= 1);

    // Mutate main after branch creation
    sess.query_with_language(
        "UPDATE kv SET val = 20 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO kv (id, val) VALUES (2, 30);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Create sibling branch after main's second write
    let _exp2 = sess.create_branch("exp2", None).unwrap();

    // Mutate exp: should see id=1 as 10 (not 20) and NOT see id=2
    let before = extract_rows(
        sess.query_on_branch(
            "exp",
            "SELECT id, val FROM kv ORDER BY id;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].get("val"), Some(&Value::Int(10)));

    sess.query_on_branch(
        "exp",
        "UPDATE kv SET val = 99 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_on_branch(
        "exp",
        "INSERT INTO kv (id, val) VALUES (3, 77);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let exp_rows = extract_rows(
        sess.query_on_branch(
            "exp",
            "SELECT id, val FROM kv ORDER BY id;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(exp_rows.len(), 2);
    assert_eq!(exp_rows[0].get("val"), Some(&Value::Int(99)));
    assert_eq!(exp_rows[1].get("id"), Some(&Value::Int(3)));
    assert_eq!(exp_rows[1].get("val"), Some(&Value::Int(77)));

    // main is unaffected by exp writes
    let main_rows = extract_rows(
        sess.query_with_language(
            "SELECT id, val FROM kv ORDER BY id;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(main_rows.len(), 2);
    assert_eq!(main_rows[0].get("val"), Some(&Value::Int(20)));
    assert_eq!(main_rows[1].get("id"), Some(&Value::Int(2)));

    // sibling exp2 is unaffected by exp writes
    let exp2_rows = extract_rows(
        sess.query_on_branch(
            "exp2",
            "SELECT id, val FROM kv ORDER BY id;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(exp2_rows.len(), 2);
    assert_eq!(exp2_rows[0].get("val"), Some(&Value::Int(20)));
    assert_eq!(exp2_rows[1].get("id"), Some(&Value::Int(2)));
}

#[tokio::test]
async fn m14_concurrent_parent_and_branch_operations() {
    let (eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE items (id BIGINT PRIMARY KEY, tag TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.create_branch("b_conc_1", None).unwrap();
    sess.create_branch("b_conc_2", None).unwrap();

    let pass = SecretString::new("M14QualPass#2026!");
    let mut handles = Vec::new();
    for worker in 0..3 {
        let eng_c = Arc::clone(&eng);
        let pass_c = pass.clone();
        handles.push(tokio::spawn(async move {
            let s = eng_c
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: pass_c,
                })
                .await
                .unwrap();
            for i in 0..20_i64 {
                let id = worker * 100 + i;
                let sql = format!("INSERT INTO items (id, tag) VALUES ({id}, 'w{worker}');");
                match worker {
                    0 => {
                        s.query_with_language(&sql, Params::new(), QueryLanguage::Sql)
                            .await
                            .unwrap();
                    }
                    1 => {
                        s.query_on_branch("b_conc_1", &sql, Params::new(), QueryLanguage::Sql)
                            .await
                            .unwrap();
                    }
                    _ => {
                        s.query_on_branch("b_conc_2", &sql, Params::new(), QueryLanguage::Sql)
                            .await
                            .unwrap();
                    }
                }
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    let main_rows = extract_rows(
        sess.query_with_language("SELECT id FROM items;", Params::new(), QueryLanguage::Sql)
            .await
            .unwrap(),
    );
    let b1_rows = extract_rows(
        sess.query_on_branch(
            "b_conc_1",
            "SELECT id FROM items;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    let b2_rows = extract_rows(
        sess.query_on_branch(
            "b_conc_2",
            "SELECT id FROM items;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(main_rows.len(), 20);
    assert_eq!(b1_rows.len(), 20);
    assert_eq!(b2_rows.len(), 20);
}

#[tokio::test]
async fn m14_branch_index_and_fk_consistency() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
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
        "CREATE INDEX idx_children_pid ON children (pid);",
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

    sess.create_branch("fk_b", None).unwrap();

    // Valid FK insert on branch referencing parent visible at base_seq
    sess.query_on_branch(
        "fk_b",
        "INSERT INTO children (id, pid) VALUES (10, 1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let rows = extract_rows(
        sess.query_on_branch(
            "fk_b",
            "SELECT id, pid FROM children WHERE pid = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("id"), Some(&Value::Int(10)));

    // Invalid FK insert on branch rejected
    let fk_err = sess
        .query_on_branch(
            "fk_b",
            "INSERT INTO children (id, pid) VALUES (11, 999);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(fk_err.code, ErrorCode::InvalidQuery);
}

#[tokio::test]
async fn m14_rbac_tenant_isolation_and_historical_masking() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            temporal_retention_seqs: 16,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, owner_sess) = open_authed(cfg).await;
    owner_sess
        .query_with_language(
            "CREATE TABLE secrets_tbl (id BIGINT PRIMARY KEY, ssn TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner_sess
        .query_with_language(
            "INSERT INTO secrets_tbl (id, ssn) VALUES (1, '123-45-6789');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let seq_snap = owner_sess
        .create_branch("__snap_ref", None)
        .unwrap()
        .base_seq;
    owner_sess.drop_branch("__snap_ref").unwrap();

    // Update later so historical snapshot still has '123-45-6789'
    owner_sess
        .query_with_language(
            "UPDATE secrets_tbl SET ssn = '999-99-9999' WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Create read-only user
    let reader_pass = SecretString::new("ReaderPass#2026!");
    let mut grants = BTreeMap::new();
    let mut perms = BTreeSet::new();
    perms.insert(Permission::Read);
    grants.insert("secrets_tbl".to_string(), perms.clone());
    grants.insert("*".to_string(), perms);
    owner_sess
        .create_user("reader", &reader_pass, grants)
        .unwrap();

    let reader_sess = eng
        .authenticate(Credentials {
            username: "reader".to_string(),
            password: reader_pass,
        })
        .await
        .unwrap();

    // Read-only principal cannot CREATE BRANCH or DROP BRANCH
    let create_denied = reader_sess
        .query_with_language("CREATE BRANCH unauth_b;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap_err();
    assert_eq!(create_denied.code, ErrorCode::Forbidden);

    // Mask ssn for non-admin reader and verify AS OF SYSTEM TIME still masks historical row
    let mut masks = BTreeMap::new();
    masks.insert("ssn".to_string(), (BTreeSet::new(), MaskRule::Redact));
    eng.set_row_field_policy(
        "secrets_tbl",
        RowFieldPolicy {
            owner_field: None,
            row_exempt_roles: BTreeSet::new(),
            field_masks: masks,
        },
    )
    .unwrap();
    let hist_sql =
        format!("SELECT id, ssn FROM secrets_tbl AS OF SYSTEM TIME {seq_snap} WHERE id = 1;");
    let rows = extract_rows(
        reader_sess
            .query_with_language(&hist_sql, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap(),
    );
    assert_eq!(rows.len(), 1);
    assert_ne!(
        rows[0].get("ssn"),
        Some(&Value::String("123-45-6789".to_string())),
        "field masking must apply to historical AS OF SYSTEM TIME reads"
    );
}

#[tokio::test]
async fn m14_mvcc_pin_retention_and_safe_gc_after_drop() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            temporal_retention_seqs: 0,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, sess) = open_authed(cfg).await;
    sess.query_with_language(
        "CREATE TABLE hist (id BIGINT PRIMARY KEY, v BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO hist (id, v) VALUES (1, 100);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let b = sess.create_branch("pin_b", None).unwrap();

    // Overwrite twice on main
    sess.query_with_language(
        "UPDATE hist SET v = 200 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "UPDATE hist SET v = 300 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // GC while branch is alive must retain b.base_seq version
    let _ = eng.gc_versions();
    let pin_rows = extract_rows(
        sess.query_on_branch(
            "pin_b",
            "SELECT v FROM hist WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(pin_rows[0].get("v"), Some(&Value::Int(100)));

    // Drop branch -> GC reclaims obsolete version at b.base_seq
    sess.drop_branch("pin_b").unwrap();
    let gc_reclaimed = eng.gc_versions().unwrap();
    assert!(gc_reclaimed >= 1);
    let _ = b.base_seq;
}

#[tokio::test]
async fn m14_branch_quotas_max_branches_and_max_bytes() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_branches: 2,
            max_branch_bytes: 256,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (_eng, sess) = open_authed(cfg).await;
    sess.query_with_language(
        "CREATE TABLE q (id BIGINT PRIMARY KEY, payload TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    sess.create_branch("b1", None).unwrap();
    sess.create_branch("b2", None).unwrap();
    let err_count = sess.create_branch("b3", None).unwrap_err();
    assert_eq!(err_count.code, ErrorCode::ResourceLimit);

    // Exceed max_branch_bytes on b1
    let big = "x".repeat(400);
    let err_bytes = sess
        .query_on_branch(
            "b1",
            &format!("INSERT INTO q (id, payload) VALUES (1, '{big}');"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(err_bytes.code, ErrorCode::ResourceLimit);
}

#[tokio::test]
async fn m14_ssi_write_skew_on_branch() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE doctors (id BIGINT PRIMARY KEY, on_call BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO doctors (id, on_call) VALUES (1, 1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO doctors (id, on_call) VALUES (2, 1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    sess.create_branch("ssi_b", None).unwrap();

    let mut t1 = sess
        .begin_on_branch("ssi_b", IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_on_branch("ssi_b", IsolationLevel::Serializable)
        .await
        .unwrap();

    let _ = t1
        .query_with_language(
            "SELECT id, on_call FROM doctors WHERE on_call = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = t2
        .query_with_language(
            "SELECT id, on_call FROM doctors WHERE on_call = 1;",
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

    let r1 = t1.commit().await;
    let r2 = t2.commit().await;
    assert!(
        r1.is_err() || r2.is_err(),
        "classic write-skew on branch must trigger SSI 40001 abort: r1={r1:?}, r2={r2:?}"
    );
    let err = r1.err().or_else(|| r2.err()).unwrap();
    assert_eq!(err.code, ErrorCode::Conflict);
}

#[tokio::test]
async fn m14_encrypted_wal_crash_recovery_branches() {
    let dir = temp_dir("m14_enc_wal");
    let key = EncryptionKey::from_bytes([0x42u8; 32]);
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    };
    let pass = SecretString::new("M14RecPass#2026!");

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
            "CREATE TABLE ledger (id BIGINT PRIMARY KEY, amt BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO ledger (id, amt) VALUES (1, 500);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.create_branch("rec_b", None).unwrap();
        sess.query_on_branch(
            "rec_b",
            "UPDATE ledger SET amt = 900 WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    // Reopen encrypted database and verify WAL recovery of branch + overlay writes
    let eng2 = Engine::open(cfg).await.unwrap();
    eng2.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = eng2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let branches = sess2.list_branches().unwrap();
    assert_eq!(branches.len(), 1);
    assert_eq!(branches[0].name, "rec_b");

    let main_rows = extract_rows(
        sess2
            .query_with_language(
                "SELECT amt FROM ledger WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(main_rows[0].get("amt"), Some(&Value::Int(500)));

    let br_rows = extract_rows(
        sess2
            .query_on_branch(
                "rec_b",
                "SELECT amt FROM ledger WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(br_rows[0].get("amt"), Some(&Value::Int(900)));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m14_audit_and_cdc_isolation() {
    let (eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE ev (id BIGINT PRIMARY KEY, v BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO ev (id, v) VALUES (1, 1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let cdc_before = eng.cdc_stats().unwrap().latest_seq;

    sess.create_branch("cdc_b", None).unwrap();
    sess.query_on_branch(
        "cdc_b",
        "INSERT INTO ev (id, v) VALUES (2, 2);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let cdc_after = eng.cdc_stats().unwrap().latest_seq;
    assert_eq!(
        cdc_before, cdc_after,
        "experimental branch writes must not pollute main CDC stream"
    );

    sess.drop_branch("cdc_b").unwrap();
    let audit_entries = eng.audit_chain_entries().unwrap();
    assert!(audit_entries.iter().any(|e| e.action == "branch_create"));
    assert!(audit_entries.iter().any(|e| e.action == "branch_drop"));
}

#[tokio::test]
async fn m14_sql_and_vartaql_as_of_and_branch_ddl_parity() {
    let (eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE t_par (id BIGINT PRIMARY KEY, val BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO t_par (id, val) VALUES (1, 42);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let s1 = sess.create_branch("__s1", None).unwrap().base_seq;
    // Pin s1 strictly before dropping __s1 so background maintenance GC
    // (auto_maintenance = true, temporal_retention_seqs = 0) cannot reclaim s1
    // before or between the SQL and VartaQL as_of queries.
    let s1_pin = sess.pin_temporal_seq(s1).unwrap();
    sess.drop_branch("__s1").unwrap();

    sess.query_with_language(
        "UPDATE t_par SET val = 84 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Positive control: explicit GC cycles while s1 is pinned retain s1 so
    // SQL AS OF SYSTEM TIME and VartaQL .as_of() return exact parity.
    assert_eq!(eng.gc_versions().unwrap(), 0);
    let sql_rows = extract_rows(
        sess.query_with_language(
            &format!("SELECT id, val FROM t_par AS OF SYSTEM TIME {s1} WHERE id = 1;"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(eng.gc_versions().unwrap(), 0);
    assert_eq!(eng.metrics().gc_versions_reclaimed, 0);
    let vql_rows = extract_rows(
        sess.query_with_language(
            &format!("t_par.as_of({s1}).where(id == 1).select(id, val)"),
            Params::new(),
            QueryLanguage::VartaQl,
        )
        .await
        .unwrap(),
    );
    assert_eq!(sql_rows, vql_rows);
    assert_eq!(sql_rows[0].get("val"), Some(&Value::Int(42)));

    // Negative control: after unpinning s1 and running explicit GC (latest_seq > s1),
    // both SQL AS OF SYSTEM TIME and VartaQL .as_of() fail closed with InvalidQuery.
    sess.unpin_temporal(s1_pin).unwrap();
    let _ = eng.gc_versions().unwrap();
    // Check monotonic total so this cannot flake if background GC ran right after unpin.
    assert!(
        eng.metrics().gc_versions_reclaimed >= 1,
        "expected GC to reclaim unpinned sequence {s1}"
    );
    let sql_err = sess
        .query_with_language(
            &format!("SELECT id, val FROM t_par AS OF SYSTEM TIME {s1} WHERE id = 1;"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(sql_err.code, ErrorCode::InvalidQuery);
    assert!(
        sql_err.message.contains("already reclaimed")
            && sql_err.message.contains("min_retained_seq"),
        "unexpected SQL reclaimed error: {sql_err:?}"
    );
    let vql_err = sess
        .query_with_language(
            &format!("t_par.as_of({s1}).where(id == 1).select(id, val)"),
            Params::new(),
            QueryLanguage::VartaQl,
        )
        .await
        .unwrap_err();
    assert_eq!(vql_err.code, ErrorCode::InvalidQuery);
    assert!(
        vql_err.message.contains("already reclaimed")
            && vql_err.message.contains("min_retained_seq"),
        "unexpected VartaQL reclaimed error: {vql_err:?}"
    );

    // SQL CREATE BRANCH / SHOW BRANCHES / DROP BRANCH
    sess.query_with_language("CREATE BRANCH sql_b;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap();
    let shown = extract_rows(
        sess.query_with_language("SHOW BRANCHES;", Params::new(), QueryLanguage::Sql)
            .await
            .unwrap(),
    );
    assert_eq!(shown.len(), 1);
    assert_eq!(
        shown[0].get("name"),
        Some(&Value::String("sql_b".to_string()))
    );
    sess.query_with_language("DROP BRANCH sql_b;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap();
}

#[tokio::test]
async fn m14_diff_branch_conflict_detection() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE diff_t (id BIGINT PRIMARY KEY, val BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO diff_t (id, val) VALUES (1, 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    sess.create_branch("diff_b", None).unwrap();

    // Mutate id=1 on both main and diff_b; mutate id=2 only on diff_b
    sess.query_with_language(
        "UPDATE diff_t SET val = 20 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_on_branch(
        "diff_b",
        "UPDATE diff_t SET val = 99 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_on_branch(
        "diff_b",
        "INSERT INTO diff_t (id, val) VALUES (2, 77);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let diffs = sess.diff_branch("diff_b").unwrap();
    assert_eq!(diffs.len(), 2);
    let conflicts = diffs.iter().filter(|d| d.has_parent_conflict).count();
    let non_conflicts = diffs.iter().filter(|d| !d.has_parent_conflict).count();
    assert_eq!(conflicts, 1);
    assert_eq!(non_conflicts, 1);
}

#[tokio::test]
async fn m14_active_txn_blocks_drop_branch_until_finished() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.create_branch("act_b", None).unwrap();
    let tx = sess
        .begin_on_branch("act_b", IsolationLevel::SnapshotIsolation)
        .await
        .unwrap();
    let err = sess.drop_branch("act_b").unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    tx.rollback();
    sess.drop_branch("act_b").unwrap();
}

#[tokio::test]
async fn m14_nested_branch_visibility_and_checkpoint_reopen() {
    let dir = temp_dir("m14_ckpt_nested");
    let key = EncryptionKey::from_bytes([0x55u8; 32]);
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    };
    let pass = SecretString::new("M14CkptPass#2026!");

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
            "CREATE TABLE nest (id BIGINT PRIMARY KEY, val BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO nest (id, val) VALUES (1, 10);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.create_branch("p1", None).unwrap();
        sess.query_on_branch(
            "p1",
            "UPDATE nest SET val = 20 WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.create_branch("c1", Some("p1")).unwrap();
        sess.query_on_branch(
            "c1",
            "INSERT INTO nest (id, val) VALUES (2, 30);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Force checkpoint (truncates WAL)
        let _seq = sess.checkpoint().await.unwrap();
    }

    let eng2 = Engine::open(cfg).await.unwrap();
    eng2.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = eng2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let branches = sess2.list_branches().unwrap();
    assert_eq!(branches.len(), 2);
    assert!(branches
        .iter()
        .any(|b| b.name == "p1" && b.parent == "main"));
    assert!(branches.iter().any(|b| b.name == "c1" && b.parent == "p1"));

    let c1_rows = extract_rows(
        sess2
            .query_on_branch(
                "c1",
                "SELECT id, val FROM nest ORDER BY id;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(c1_rows.len(), 2);
    assert_eq!(c1_rows[0].get("val"), Some(&Value::Int(10)));
    assert_eq!(c1_rows[1].get("val"), Some(&Value::Int(30)));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m14_abrupt_torn_wal_tail_recovery() {
    use std::io::Write;

    let dir = temp_dir("m14_torn_wal");
    let key = EncryptionKey::from_bytes([0x77u8; 32]);
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    };
    let pass = SecretString::new("M14TornPass#2026!");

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
            "CREATE TABLE torn_t (id BIGINT PRIMARY KEY, val BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.create_branch("torn_b", None).unwrap();
        sess.query_on_branch(
            "torn_b",
            "INSERT INTO torn_t (id, val) VALUES (1, 123);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    // Simulate abrupt crash mid-write by appending partial garbage to wal.log
    let wal_path = dir.join("wal.log");
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&wal_path)
        .unwrap();
    f.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02]).unwrap();
    f.sync_all().unwrap();
    drop(f);

    let eng2 = Engine::open(cfg).await.unwrap();
    eng2.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = eng2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let rows = extract_rows(
        sess2
            .query_on_branch(
                "torn_b",
                "SELECT val FROM torn_t WHERE id = 1;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows[0].get("val"), Some(&Value::Int(123)));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m14_temporal_pin_resource_limit_and_invalid_boundaries() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_temporal_pins: 2,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (_eng, sess) = open_authed(cfg).await;
    sess.query_with_language(
        "CREATE TABLE p (id BIGINT PRIMARY KEY);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO p (id) VALUES (1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Invalid future sequence rejected
    let fut_err = sess
        .query_with_language(
            "SELECT id FROM p AS OF SYSTEM TIME 999999;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(fut_err.code, ErrorCode::InvalidQuery);

    // Pin quota enforcement
    let p1 = sess.pin_temporal_seq(1).unwrap();
    let _p2 = sess.pin_temporal_seq(1).unwrap();
    let lim_err = sess.pin_temporal_seq(1).unwrap_err();
    assert_eq!(lim_err.code, ErrorCode::ResourceLimit);

    sess.unpin_temporal(p1).unwrap();
    let _p3 = sess.pin_temporal_seq(1).unwrap();
}
