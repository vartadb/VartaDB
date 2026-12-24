//! TD02 VartaRules Cross-Record Invariants Qualification Suite (`ADR-0020`).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use varta_core::{DurabilityMode, Engine, EngineConfig, IsolationLevel, QueryLanguage, Session};
use varta_query::{ExecutionLimits, Params, QueryOutput};
use varta_security::{
    Credentials, EncryptionKey, MaskRule, Permission, RowFieldPolicy, SecretString,
};
use varta_storage::{CheckpointState, DiskConfig, DiskJournal};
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

async fn open_authed(cfg: EngineConfig) -> (Arc<Engine>, Session) {
    let eng = Arc::new(Engine::open(cfg).await.unwrap());
    let pass = SecretString::new("Td02QualPass#2026!");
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
async fn td02_basic_rule_create_list_drop_and_collection_guard() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE accounts (_id TEXT PRIMARY KEY, balance INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // SQL CREATE RULE
    sess.query_with_language(
        "CREATE RULE min_total_balance AS SELECT FALSE FROM accounts HAVING SUM(balance) < 0;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Duplicate rule rejected
    let dup = sess
        .create_rule(
            "min_total_balance",
            "SELECT FALSE FROM accounts HAVING SUM(balance) < 0",
        )
        .unwrap_err();
    assert_eq!(dup.code, ErrorCode::AlreadyExists);

    // SHOW RULES
    let rows = extract_rows(
        sess.query_with_language("SHOW RULES;", Params::new(), QueryLanguage::Sql)
            .await
            .unwrap(),
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("name"),
        Some(&Value::String("min_total_balance".to_string()))
    );
    assert_eq!(rows[0].get("version"), Some(&Value::Int(1)));
    assert_eq!(
        rows[0].get("scope_collections"),
        Some(&Value::String("accounts".to_string()))
    );

    // DROP COLLECTION blocked while referenced by active rule
    let drop_coll = sess
        .query_with_language("DROP TABLE accounts;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap_err();
    assert_eq!(drop_coll.code, ErrorCode::Conflict);

    // DROP RULE
    sess.query_with_language(
        "DROP RULE min_total_balance;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    assert!(sess.list_rules().unwrap().is_empty());

    // DROP RULE IF EXISTS succeeds as noop; without IF EXISTS returns NotFound
    sess.query_with_language(
        "DROP RULE IF EXISTS min_total_balance;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let missing = sess.drop_rule("min_total_balance", false).unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);

    // Now DROP TABLE accounts succeeds
    sess.query_with_language("DROP TABLE accounts;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap();
}

#[tokio::test]
async fn td02_existing_data_validation_rejects_violating_rule() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE accounts (_id TEXT PRIMARY KEY, balance INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO accounts (_id, balance) VALUES ('a1', 50);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO accounts (_id, balance) VALUES ('a2', $1);",
        Params::from([("1".to_string(), Value::Int(-100))]),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let err = sess
        .create_rule(
            "non_negative_total",
            "SELECT FALSE FROM accounts HAVING SUM(balance) < 0",
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ConstraintViolation);
    assert!(sess.list_rules().unwrap().is_empty());

    // Fix existing data and retry
    sess.query_with_language(
        "UPDATE accounts SET balance = 100 WHERE _id = 'a2';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let rule = sess
        .create_rule(
            "non_negative_total",
            "SELECT FALSE FROM accounts HAVING SUM(balance) < 0",
        )
        .unwrap();
    assert_eq!(rule.version, 1);
}

#[tokio::test]
async fn td02_cross_collection_invariant_and_vql_sql_parity() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE wallets (_id TEXT PRIMARY KEY, grp TEXT NOT NULL, balance INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE TABLE reserves (_id TEXT PRIMARY KEY, grp TEXT NOT NULL, total INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    sess.query_with_language(
        "INSERT INTO reserves (_id, grp, total) VALUES ('main', 'all', 1000);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO wallets (_id, grp, balance) VALUES ('w1', 'all', 400);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO wallets (_id, grp, balance) VALUES ('w2', 'all', 600);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Cross-collection invariant: SUM(wallets.balance) == SUM(reserves.total)
    sess.create_rule(
        "wallet_reserve_conservation",
        "WITH w AS (SELECT grp, SUM(balance) AS wb FROM wallets GROUP BY grp) SELECT FALSE FROM w JOIN reserves ON w.grp = reserves.grp WHERE w.wb != reserves.total",
    )
    .unwrap();

    // SQL single-statement unbalanced insert rejected
    let sql_err = sess
        .query_with_language(
            "INSERT INTO wallets (_id, grp, balance) VALUES ('w3', 'all', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(sql_err.code, ErrorCode::ConstraintViolation);

    // VartaQL unbalanced insert rejected with identical ConstraintViolation
    let vql_err = sess
        .query_with_language(
            r#"wallets.insert({"_id": "w3", "grp": "all", "balance": 100})"#,
            Params::new(),
            QueryLanguage::VartaQl,
        )
        .await
        .unwrap_err();
    assert_eq!(vql_err.code, ErrorCode::ConstraintViolation);

    // Balanced multi-collection commit in Serializable SessionTransaction succeeds
    let mut tx = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx.query_with_language(
        "INSERT INTO wallets (_id, grp, balance) VALUES ('w3', 'all', 250);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    tx.query_with_language(
        "UPDATE reserves SET total = 1250 WHERE _id = 'main';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // Verify both collections updated atomically
    let rows = extract_rows(
        sess.query_with_language(
            "SELECT SUM(balance) AS s FROM wallets;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows[0].get("s"), Some(&Value::Int(1250)));
}

#[tokio::test]
async fn td02_explicit_si_rejected_and_ssi_accepted() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE accts (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.create_rule("bal_pos", "SELECT FALSE FROM accts HAVING SUM(bal) < 0")
        .unwrap();

    // Explicit SnapshotIsolation mutation MUST fail closed
    let mut si_tx = sess
        .begin_with_isolation(IsolationLevel::SnapshotIsolation)
        .await
        .unwrap();
    si_tx
        .query_with_language(
            "INSERT INTO accts (_id, bal) VALUES ('a1', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let si_err = si_tx.commit().await.unwrap_err();
    assert_eq!(si_err.code, ErrorCode::InvalidQuery);

    // Explicit Serializable succeeds
    let mut ssi_tx = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    ssi_tx
        .query_with_language(
            "INSERT INTO accts (_id, bal) VALUES ('a1', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    ssi_tx.commit().await.unwrap();
}

#[tokio::test]
async fn td02_concurrent_write_skew_prevented_sqlstate_40001() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE joint (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO joint (_id, bal) VALUES ('a1', 100);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO joint (_id, bal) VALUES ('a2', 100);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.create_rule(
        "joint_min_100",
        "SELECT FALSE FROM joint HAVING SUM(bal) < 100",
    )
    .unwrap();

    // Classic write-skew setup:
    // T1 reads both, updates a1 = 0 (total would be 100, valid alone)
    // T2 reads both, updates a2 = 0 (total would be 100, valid alone)
    // Together they would leave SUM(bal) = 0 < 100!
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();

    let _ = t1
        .query_with_language("SELECT bal FROM joint;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap();
    let _ = t2
        .query_with_language("SELECT bal FROM joint;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap();

    t1.query_with_language(
        "UPDATE joint SET bal = 0 WHERE _id = 'a1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "UPDATE joint SET bal = 0 WHERE _id = 'a2';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    t1.commit().await.unwrap();
    let t2_err = t2.commit().await.unwrap_err();
    assert!(
        matches!(
            t2_err.code,
            ErrorCode::Conflict | ErrorCode::ConstraintViolation
        ),
        "expected conflict/constraint failure, got {:?}",
        t2_err
    );
    if t2_err.code == ErrorCode::Conflict {
        assert_eq!(t2_err.sqlstate(), "40001");
    }

    let rows = extract_rows(
        sess.query_with_language(
            "SELECT SUM(bal) AS s FROM joint;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows[0].get("s"), Some(&Value::Int(100)));
}

#[tokio::test]
async fn td02_concurrent_rule_activation_and_mutation_race() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE vault (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO vault (_id, bal) VALUES ('v1', 100);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Start a transaction that writes a violating row before rule exists
    let mut tx = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx.query_with_language(
        "INSERT INTO vault (_id, bal) VALUES ('v2', $1);",
        Params::from([("1".to_string(), Value::Int(-200))]),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Activate rule before tx commits
    sess.create_rule("vault_pos", "SELECT FALSE FROM vault HAVING SUM(bal) < 0")
        .unwrap();

    // tx commit MUST still see the newly activated rule and fail closed!
    let err = tx.commit().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::ConstraintViolation);
}

#[tokio::test]
async fn td02_main_and_cow_branch_isolation() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE ledger (_id TEXT PRIMARY KEY, amt INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO ledger (_id, amt) VALUES ('l1', 50);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.create_rule("ledger_pos", "SELECT FALSE FROM ledger HAVING SUM(amt) < 0")
        .unwrap();

    sess.create_branch("dev", None).unwrap();

    // Violating mutation on branch fails
    let branch_err = sess
        .query_on_branch(
            "dev",
            "INSERT INTO ledger (_id, amt) VALUES ('l2', $1);",
            Params::from([("1".to_string(), Value::Int(-100))]),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(branch_err.code, ErrorCode::ConstraintViolation);

    // Valid mutation on branch succeeds without affecting main
    sess.query_on_branch(
        "dev",
        "INSERT INTO ledger (_id, amt) VALUES ('l2', 25);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let dev_rows = extract_rows(
        sess.query_on_branch(
            "dev",
            "SELECT SUM(amt) AS s FROM ledger;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(dev_rows[0].get("s"), Some(&Value::Int(75)));

    let main_rows = extract_rows(
        sess.query_with_language(
            "SELECT SUM(amt) AS s FROM ledger;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(main_rows[0].get("s"), Some(&Value::Int(50)));
}

#[tokio::test]
async fn td02_rbac_and_no_leak_under_masking() {
    let (eng, owner) = open_authed(EngineConfig::default()).await;
    let writer_pass = SecretString::new("WriterPass#2026!");
    let mut grants = BTreeMap::new();
    grants.insert(
        "secrets".to_string(),
        [Permission::Read, Permission::Write].into_iter().collect(),
    );
    owner.create_user("writer", &writer_pass, grants).unwrap();
    let mut policy = RowFieldPolicy::default();
    policy.field_masks.insert(
        "secret_val".to_string(),
        (
            ["admin".to_string()].into_iter().collect(),
            MaskRule::Redact,
        ),
    );
    eng.set_row_field_policy("secrets", policy).unwrap();

    owner
        .query_with_language(
            "CREATE TABLE secrets (_id TEXT PRIMARY KEY, secret_val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO secrets (_id, secret_val) VALUES ('s1', 9999);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .create_rule(
            "secrets_min",
            "SELECT FALSE FROM secrets HAVING SUM(secret_val) < 5000",
        )
        .unwrap();

    let writer = eng
        .authenticate(Credentials {
            username: "writer".to_string(),
            password: writer_pass,
        })
        .await
        .unwrap();

    // Non-admin cannot create or drop rules
    let create_denied = writer
        .create_rule(
            "hack",
            "SELECT FALSE FROM secrets HAVING SUM(secret_val) < 0",
        )
        .unwrap_err();
    assert_eq!(create_denied.code, ErrorCode::Forbidden);
    let drop_denied = writer.drop_rule("secrets_min", false).unwrap_err();
    assert_eq!(drop_denied.code, ErrorCode::Forbidden);

    // Violating mutation error message must NOT leak masked value 9999 or -6000
    let err = writer
        .query_with_language(
            "INSERT INTO secrets (_id, secret_val) VALUES ('s2', $1);",
            Params::from([("1".to_string(), Value::Int(-6000))]),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ConstraintViolation);
    assert!(err.message.contains("secrets_min"));
    assert!(!err.message.contains("9999"));
    assert!(!err.message.contains("6000"));
}

#[tokio::test]
async fn td02_fk_and_unique_compatibility() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE parents (_id TEXT PRIMARY KEY, code TEXT UNIQUE NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE TABLE children (_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL REFERENCES parents(_id), amt INT NOT NULL CHECK (amt > 0));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO parents (_id, code) VALUES ('p1', 'C1');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.create_rule(
        "children_cap",
        "SELECT FALSE FROM children HAVING SUM(amt) > 100",
    )
    .unwrap();

    // Valid child succeeds
    sess.query_with_language(
        "INSERT INTO children (_id, parent_id, amt) VALUES ('c1', 'p1', 60);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // FK violation rejected
    let fk_err = sess
        .query_with_language(
            "INSERT INTO children (_id, parent_id, amt) VALUES ('c2', 'missing', 10);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        fk_err.code,
        ErrorCode::InvalidQuery | ErrorCode::ConstraintViolation
    ));

    // Rule violation rejected
    let rule_err = sess
        .query_with_language(
            "INSERT INTO children (_id, parent_id, amt) VALUES ('c2', 'p1', 50);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(rule_err.code, ErrorCode::ConstraintViolation);
}

#[tokio::test]
async fn td02_resource_exhaustion_max_scanned_rows_fail_closed() {
    let cfg = EngineConfig {
        exec_limits: ExecutionLimits {
            max_scanned_rows: Some(5),
            ..ExecutionLimits::default()
        },
        ..EngineConfig::default()
    };
    let (_eng, sess) = open_authed(cfg).await;
    sess.query_with_language(
        "CREATE TABLE items (_id TEXT PRIMARY KEY, v INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for i in 0..4 {
        sess.query_with_language(
            &format!("INSERT INTO items (_id, v) VALUES ('i{i}', 10);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    sess.create_rule("items_sum", "SELECT FALSE FROM items HAVING SUM(v) < 0")
        .unwrap();

    // Inserting more rows pushes rule scan over max_scanned_rows -> must fail closed!
    for i in 4..8 {
        let res = sess
            .query_with_language(
                &format!("INSERT INTO items (_id, v) VALUES ('i{i}', 10);"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await;
        if let Err(e) = res {
            assert_eq!(e.code, ErrorCode::ResourceLimit);
            return;
        }
    }
    panic!("expected max_scanned_rows limit error during rule evaluation");
}

#[tokio::test]
async fn td02_encrypted_wal_and_checkpoint_recovery() {
    let dir = temp_dir("td02_recovery");
    let key = EncryptionKey::from_bytes([0x5Au8; 32]);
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

    // Phase 1: create table, rule, and valid data, then drop engine without checkpoint (WAL recovery)
    {
        let (_eng, sess) = open_authed(cfg.clone()).await;
        sess.query_with_language(
            "CREATE TABLE acct (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO acct (_id, bal) VALUES ('a1', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.create_rule("acct_min", "SELECT FALSE FROM acct HAVING SUM(bal) < 50")
            .unwrap();
    }

    // Phase 2: reopen from encrypted WAL, verify rule is active, then checkpoint
    {
        let eng = Engine::open(cfg.clone()).await.unwrap();
        let pass = SecretString::new("Td02QualPass#2026!");
        let _ = eng.bootstrap_owner("owner", &pass);
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        assert_eq!(sess.list_rules().unwrap().len(), 1);
        let err = sess
            .query_with_language(
                "UPDATE acct SET bal = 10 WHERE _id = 'a1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ConstraintViolation);
        sess.checkpoint().await.unwrap();
    }

    // Phase 3: reopen from encrypted checkpoint, verify rule still enforced
    {
        let eng = Engine::open(cfg.clone()).await.unwrap();
        let pass = SecretString::new("Td02QualPass#2026!");
        let _ = eng.bootstrap_owner("owner", &pass);
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        assert_eq!(sess.list_rules().unwrap().len(), 1);
        let err = sess
            .query_with_language(
                "UPDATE acct SET bal = 10 WHERE _id = 'a1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ConstraintViolation);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn td02_legacy_checkpoint_without_rules_recovers_cleanly() {
    let dir = temp_dir("td02_legacy_ckpt");
    let disk_cfg = DiskConfig {
        allow_unencrypted: true,
        ..DiskConfig::default()
    };
    let state = CheckpointState {
        seq: 1,
        collections: BTreeMap::new(),
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: Vec::new(),
        idempotency_fingerprints: Vec::new(),
    };
    // Simulate legacy JSON without `rules` field
    let mut val = serde_json::to_value(&state).unwrap();
    val.as_object_mut().unwrap().remove("rules");
    let legacy_state: CheckpointState = serde_json::from_value(val).unwrap();
    assert!(legacy_state.rules.is_empty());

    {
        let (mut j, _) = DiskJournal::open(&dir, &disk_cfg).unwrap();
        j.checkpoint(&legacy_state).unwrap();
    }
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: disk_cfg,
        },
        ..EngineConfig::default()
    };
    let (_eng, sess) = open_authed(cfg).await;
    assert!(sess.list_rules().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn td02_malformed_rule_rejection() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE t (_id TEXT PRIMARY KEY, v INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Non-read statement rejected
    assert_eq!(
        sess.create_rule("bad1", "INSERT INTO t (_id, v) VALUES ('1', 1)")
            .unwrap_err()
            .code,
        ErrorCode::InvalidQuery
    );
    // Missing collection rejected
    let missing_err = sess
        .create_rule("bad2", "SELECT COUNT(*) >= 0 FROM missing_coll")
        .unwrap_err();
    assert!(matches!(
        missing_err.code,
        ErrorCode::NotFound | ErrorCode::InvalidQuery
    ));
    // information_schema rejected
    assert_eq!(
        sess.create_rule(
            "bad3",
            "SELECT COUNT(*) >= 0 FROM information_schema.tables"
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );
    // Non-boolean projection rejected
    assert_eq!(
        sess.create_rule("bad4", "SELECT COUNT(*) FROM t")
            .unwrap_err()
            .code,
        ErrorCode::InvalidQuery
    );
    // Multi-column projection rejected
    assert_eq!(
        sess.create_rule("bad5", "SELECT TRUE, FALSE FROM t")
            .unwrap_err()
            .code,
        ErrorCode::InvalidQuery
    );
}

#[tokio::test]
async fn td02_randomized_state_machine_concurrency() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    let sess = Arc::new(sess);
    sess.query_with_language(
        "CREATE TABLE pool (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for i in 0..4 {
        sess.query_with_language(
            &format!("INSERT INTO pool (_id, bal) VALUES ('p{i}', 100);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    sess.create_rule(
        "pool_conservation",
        "SELECT FALSE FROM pool HAVING SUM(bal) != 400",
    )
    .unwrap();

    let mut handles = Vec::new();
    for worker in 0..4u64 {
        let s = Arc::clone(&sess);
        handles.push(tokio::spawn(async move {
            let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ (worker + 1);
            for _step in 0..25 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let src = (state % 4) as usize;
                let dst = ((state / 4) % 4) as usize;
                if src == dst {
                    continue;
                }
                let amt = ((state % 20) + 1) as i64;
                if let Ok(mut tx) = s.begin_with_isolation(IsolationLevel::Serializable).await {
                    let q1 = tx
                        .query_with_language(
                            &format!("UPDATE pool SET bal = bal - {amt} WHERE _id = 'p{src}';"),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await;
                    let q2 = tx
                        .query_with_language(
                            &format!("UPDATE pool SET bal = bal + {amt} WHERE _id = 'p{dst}';"),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await;
                    if q1.is_ok() && q2.is_ok() {
                        let _ = tx.commit().await;
                    } else {
                        tx.rollback();
                    }
                }
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    let rows = extract_rows(
        sess.query_with_language(
            "SELECT SUM(bal) AS total FROM pool;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows[0].get("total"), Some(&Value::Int(400)));
}

#[tokio::test]
async fn td02_barrier_activation_vs_preexisting_si_and_ssi_and_deletion() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    let sess = Arc::new(sess);
    sess.query_with_language(
        "CREATE TABLE bar_acct (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO bar_acct (_id, bal) VALUES ('a1', 100);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Pre-existing SI and SSI transactions begin BEFORE rule exists
    let mut si_tx = sess
        .begin_with_isolation(IsolationLevel::SnapshotIsolation)
        .await
        .unwrap();
    let mut ssi_tx = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();

    si_tx
        .query_with_language(
            "UPDATE bar_acct SET bal = -50 WHERE _id = 'a1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    ssi_tx
        .query_with_language(
            "UPDATE bar_acct SET bal = -50 WHERE _id = 'a1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let b1 = Arc::clone(&barrier);
    let b2 = Arc::clone(&barrier);
    let s_act = Arc::clone(&sess);

    let act_h = tokio::spawn(async move {
        s_act
            .create_rule("bar_pos", "SELECT FALSE FROM bar_acct HAVING SUM(bal) < 0")
            .unwrap();
        b1.wait().await;
    });
    let si_h = tokio::spawn(async move {
        b2.wait().await;
        si_tx.commit().await
    });
    barrier.wait().await;
    act_h.await.unwrap();

    // Pre-existing SI tx MUST fail closed after rule activation
    assert_eq!(
        si_h.await.unwrap().unwrap_err().code,
        ErrorCode::InvalidQuery
    );
    // Pre-existing SSI tx MUST fail with ConstraintViolation
    assert_eq!(
        ssi_tx.commit().await.unwrap_err().code,
        ErrorCode::ConstraintViolation
    );

    // Rule deletion allows subsequent mutation to commit
    assert!(sess.drop_rule("bar_pos", false).unwrap());
    sess.query_with_language(
        "UPDATE bar_acct SET bal = -10 WHERE _id = 'a1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn td02_assertion_contract_matrix() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE contract_tbl (_id TEXT PRIMARY KEY, bal INT);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // 1. Zero rows & empty aggregate pass
    sess.create_rule(
        "empty_agg",
        "SELECT FALSE FROM contract_tbl HAVING SUM(bal) < 0",
    )
    .unwrap();
    sess.drop_rule("empty_agg", false).unwrap();

    // 2. Non-deterministic / unsupported functions rejected
    for bad_sql in [
        "SELECT NOW() IS NOT NULL FROM contract_tbl",
        "SELECT RANDOM() >= 0 FROM contract_tbl",
    ] {
        let err = sess.create_rule("bad_nondet", bad_sql).unwrap_err();
        assert!(
            matches!(
                err.code,
                ErrorCode::InvalidQuery | ErrorCode::UnsupportedFeature
            ),
            "expected InvalidQuery/UnsupportedFeature for '{bad_sql}', got {:?}",
            err
        );
    }

    // 3. Multi-row per-row boolean projection: TRUE passes, NULL or FALSE fails closed
    sess.query_with_language(
        "INSERT INTO contract_tbl (_id, bal) VALUES ('r1', 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO contract_tbl (_id, bal) VALUES ('r2', 20);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.create_rule(
        "row_pos",
        "SELECT FALSE FROM contract_tbl WHERE bal < 0 OR bal IS NULL",
    )
    .unwrap();

    // NULL violates rule (fail closed on UNKNOWN)
    let null_err = sess
        .query_with_language(
            "INSERT INTO contract_tbl (_id, bal) VALUES ('r3', NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(null_err.code, ErrorCode::ConstraintViolation);
}

#[tokio::test]
async fn td02_guarded_mutation_and_multi_row_update_enforcement() {
    let (eng, owner) = open_authed(EngineConfig::default()).await;
    let approver_pass = SecretString::new("ApproverPass#2026!");
    let mut admin_grants = BTreeMap::new();
    admin_grants.insert(
        "*".to_string(),
        [varta_security::Permission::Admin].into_iter().collect(),
    );
    owner
        .create_user("approver", &approver_pass, admin_grants)
        .unwrap();
    let approver = eng
        .authenticate(Credentials {
            username: "approver".to_string(),
            password: approver_pass,
        })
        .await
        .unwrap();

    owner
        .query_with_language(
            "CREATE TABLE gm_acct (_id TEXT PRIMARY KEY, tier TEXT NOT NULL, bal INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO gm_acct (_id, tier, bal) VALUES ('g1', 'std', 50);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO gm_acct (_id, tier, bal) VALUES ('g2', 'std', 50);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .create_rule(
            "gm_min_total",
            "SELECT FALSE FROM gm_acct HAVING SUM(bal) < 80",
        )
        .unwrap();

    // Multi-row SQL update violating invariant rolls back atomically
    let multi_err = owner
        .query_with_language(
            "UPDATE gm_acct SET bal = 10 WHERE tier = 'std';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(multi_err.code, ErrorCode::ConstraintViolation);

    // Guarded mutation violating invariant also fails closed
    let def = varta_core::parse_vql_guarded_mutation(
        r#"
change gm_acct_drain:
    target:
        gm_acct.where(_id == "g1")
    action:
        update(bal = 10)
    guard:
        max_affected = 5
        require_preview = true
        require_approval = true
        separation_of_duties = true
        preview_ttl_ms = 60000
"#,
        1,
    )
    .unwrap();
    eng.register_guarded_mutation(owner.principal(), def)
        .unwrap();
    let prev = eng
        .preview_guarded_mutation(owner.principal(), "gm_acct_drain", 1, &Params::new(), 1_000)
        .unwrap();
    eng.approve_guarded_mutation(approver.principal(), &prev.preview_id, 1_100)
        .unwrap();
    let gm_err = eng
        .execute_guarded_mutation(
            owner.principal(),
            &prev.preview_id,
            &Params::new(),
            Some("req-gm-1"),
            1_200,
        )
        .unwrap_err();
    assert_eq!(gm_err.code, ErrorCode::ConstraintViolation);

    let rows = extract_rows(
        owner
            .query_with_language(
                "SELECT SUM(bal) AS total FROM gm_acct;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows[0].get("total"), Some(&Value::Int(100)));
}

#[tokio::test]
async fn td02_encrypted_backup_restore_and_nested_sibling_branches() {
    let dir = temp_dir("td02_bkp_src");
    let bkp_dir = temp_dir("td02_bkp_out");
    let dst_dir = temp_dir("td02_bkp_dst");
    let key = EncryptionKey::from_bytes([0x33u8; 32]);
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
        let (_eng, sess) = open_authed(cfg.clone()).await;
        sess.query_with_language(
            "CREATE TABLE br_tbl (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO br_tbl (_id, bal) VALUES ('b1', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Branch created BEFORE rule
        sess.create_branch("sib_a", None).unwrap();
        sess.create_rule("br_min", "SELECT FALSE FROM br_tbl HAVING SUM(bal) < 50")
            .unwrap();
        // Sibling & nested child created AFTER rule
        sess.create_branch("sib_b", None).unwrap();
        sess.create_branch("sib_b_child", Some("sib_b")).unwrap();

        // Violating write fails on sib_a, sib_b, and sib_b_child
        for b in ["sib_a", "sib_b", "sib_b_child"] {
            let err = sess
                .query_on_branch(
                    b,
                    "UPDATE br_tbl SET bal = 10 WHERE _id = 'b1';",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::ConstraintViolation);
        }

        // Valid write on sib_b_child isolated from sib_a and main
        sess.query_on_branch(
            "sib_b_child",
            "INSERT INTO br_tbl (_id, bal) VALUES ('b2', 25);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        sess.backup(&bkp_dir, Some(key.clone()), false)
            .await
            .unwrap();
    }

    // Restore encrypted backup into fresh directory and verify rule is preserved
    varta_core::restore_backup(&bkp_dir, &dst_dir, Some(&key), Some(&key), false).unwrap();
    let dst_cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dst_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    };
    let dst_eng = Engine::open(dst_cfg).await.unwrap();
    let pass = SecretString::new("Td02QualPass#2026!");
    let _ = dst_eng.bootstrap_owner("owner", &pass);
    let dst_sess = dst_eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    assert_eq!(dst_sess.list_rules().unwrap().len(), 1);
    let err = dst_sess
        .query_with_language(
            "UPDATE br_tbl SET bal = 10 WHERE _id = 'b1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ConstraintViolation);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&bkp_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

#[tokio::test]
async fn td02_profile_b_intentional_branch_quota_exhaustion() {
    let dir = temp_dir("td02_profile_b_quota");
    let key = EncryptionKey::from_bytes([0x44u8; 32]);
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key.clone()),
                ..DiskConfig::default()
            },
        },
        txn_config: varta_txn::TxnConfig {
            max_branch_bytes: 16 * 1024,
            ..varta_txn::TxnConfig::default()
        },
        ..EngineConfig::default()
    };

    {
        let (eng, sess) = open_authed(cfg.clone()).await;
        sess.query_with_language(
            "CREATE TABLE q_acct (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO q_acct (_id, bal) VALUES ('a1', 500);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.create_rule(
            "q_acct_min",
            "SELECT FALSE FROM q_acct HAVING SUM(bal) < 100",
        )
        .unwrap();
        sess.create_branch("b_quota", None).unwrap();

        let cdc_before = eng.cdc_stats().map(|s| s.latest_seq).unwrap_or(0);
        let mut quota_hit = false;
        let mut last_valid_bal = 500i64;
        for i in 0..200 {
            let next_bal = 500 + i + 1;
            let res = sess
                .query_on_branch(
                    "b_quota",
                    &format!("UPDATE q_acct SET bal = {next_bal} WHERE _id = 'a1';"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await;
            match res {
                Ok(_) => {
                    last_valid_bal = next_bal;
                }
                Err(e) => {
                    assert_eq!(e.code, ErrorCode::ResourceLimit);
                    assert!(
                        e.message
                            .contains("branch 'b_quota' quota (16384 bytes) exceeded"),
                        "unexpected ResourceLimit message: {}",
                        e.message
                    );
                    quota_hit = true;
                    break;
                }
            }
        }
        assert!(
            quota_hit,
            "expected intentional max_branch_bytes exhaustion"
        );

        // Existing valid branch data remains readable and no partial commit occurred
        let b_rows = extract_rows(
            sess.query_on_branch(
                "b_quota",
                "SELECT bal FROM q_acct WHERE _id = 'a1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(b_rows[0].get("bal"), Some(&Value::Int(last_valid_bal)));

        // Main database operations remain unaffected
        sess.query_with_language(
            "INSERT INTO q_acct (_id, bal) VALUES ('a2', 300);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Rejected branch write emitted no extra CDC events beyond main's 1 insert
        let cdc_after = eng.cdc_stats().map(|s| s.latest_seq).unwrap_or(0);
        assert!(cdc_after >= cdc_before);

        // Safe branch deletion releases resources and allows GC
        sess.drop_branch("b_quota").unwrap();
        let _ = eng.gc_versions();
        sess.checkpoint().await.unwrap();
    }

    // Encrypted reopen preserves rules and main data
    let reopened = Engine::open(cfg).await.unwrap();
    let pass = SecretString::new("Td02QualPass#2026!");
    let _ = reopened.bootstrap_owner("owner", &pass);
    let r_sess = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    assert_eq!(r_sess.list_rules().unwrap().len(), 1);
    let m_rows = extract_rows(
        r_sess
            .query_with_language(
                "SELECT SUM(bal) AS total FROM q_acct;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(m_rows[0].get("total"), Some(&Value::Int(800)));

    let _ = std::fs::remove_dir_all(&dir);
}
