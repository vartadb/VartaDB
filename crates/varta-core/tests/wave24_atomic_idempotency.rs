//! Wave 24 Track A1–A4: Atomic Commit-Time Idempotency, Payload Conflict Detection,
//! Cross-Tenant Namespace Isolation, Request Length Bounds, and Legacy Upgrade Tests.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Barrier;

use varta_core::{
    DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage, MAX_REQUEST_ID_LEN,
};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, Permission, SecretString, TenantQuota};
use varta_storage::{CheckpointState, DiskConfig};
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave24_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, concurrent_checkpoint: bool) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            concurrent_checkpoint,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_concurrent_identical_requests_commit_exactly_once_and_return_same_seq() {
    let root = temp_dir("a1_concurrent_dup");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave24Atomic#2026!".to_string());
    let engine = Engine::open(disk_cfg(root.clone(), key, true))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE orders (_id TEXT PRIMARY KEY, amount INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let n = 8usize;
    let mut tx_ids = Vec::with_capacity(n);
    for _ in 0..n {
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        let tx = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx,
            "INSERT INTO orders (_id, amount) VALUES ('ord_1', 250);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        tx_ids.push((sess, tx));
    }
    let barrier = Arc::new(Barrier::new(n));
    let mut handles = Vec::with_capacity(n);
    for (sess, tx) in tx_ids {
        let b = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            b.wait().await;
            sess.commit_managed_idempotent(tx, "req-w24-concurrent-dup")
                .await
                .unwrap()
        }));
    }

    let mut seqs = Vec::with_capacity(n);
    for h in handles {
        seqs.push(h.await.unwrap());
    }
    let first = seqs[0];
    assert!(
        seqs.iter().all(|&s| s == first),
        "all concurrent duplicate commits must return identical CommitSeq: {seqs:?}"
    );

    let metrics = engine.idempotency_metrics().unwrap();
    assert_eq!(metrics.duplicate_hits, (n - 1) as u64);
    assert_eq!(metrics.payload_conflicts, 0);

    let out = owner
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM orders;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match out {
        QueryOutput::Rows { chunks, .. } => {
            assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(1)));
        }
        other => panic!("expected Rows, got {other:?}"),
    }

    drop(owner);
    drop(engine);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a2_payload_conflict_rejected_across_concurrent_and_encrypted_reopen() {
    let root = temp_dir("a2_payload_conflict");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave24Conflict#2026!".to_string());
    let first_seq: u64;

    {
        let engine = Engine::open(disk_cfg(root.clone(), key.clone(), true))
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
            "CREATE TABLE ledger (_id TEXT PRIMARY KEY, amount INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        let tx1 = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx1,
            "INSERT INTO ledger (_id, amount) VALUES ('tx_1', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        first_seq = sess
            .commit_managed_idempotent(tx1, "req-w24-fp")
            .await
            .unwrap();

        // Same req_id + DIFFERENT payload before checkpoint -> Conflict (40001)
        let tx_bad = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx_bad,
            "INSERT INTO ledger (_id, amount) VALUES ('tx_1_diff', 999);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let err = sess
            .commit_managed_idempotent(tx_bad, "req-w24-fp")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert_eq!(err.sqlstate(), "40001");

        // Checkpoint & reclaim WAL
        sess.checkpoint().await.unwrap();
        drop(sess);
        drop(engine);
    }

    // Reopen encrypted DB: fingerprint MUST survive checkpoint!
    let engine2 = Engine::open(disk_cfg(root.clone(), key, true))
        .await
        .unwrap();
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    // Equivalent payload after reopen returns original CommitSeq
    // (use DO UPDATE so the staged write_set matches the original { _id: 'tx_1', amount: 100 } row)
    let tx_ok = sess2.begin_managed().unwrap();
    sess2
        .query_managed_with_language(
            tx_ok,
            "INSERT INTO ledger (_id, amount) VALUES ('tx_1', 100) ON CONFLICT (_id) DO UPDATE SET amount = EXCLUDED.amount;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(
        sess2
            .commit_managed_idempotent(tx_ok, "req-w24-fp")
            .await
            .unwrap(),
        first_seq
    );

    // Different payload after reopen MUST fail closed with Conflict (40001)
    let tx_bad2 = sess2.begin_managed().unwrap();
    sess2
        .query_managed_with_language(
            tx_bad2,
            "INSERT INTO ledger (_id, amount) VALUES ('tx_1_diff2', 777);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let err2 = sess2
        .commit_managed_idempotent(tx_bad2, "req-w24-fp")
        .await
        .unwrap_err();
    assert_eq!(err2.code, ErrorCode::Conflict);
    assert_eq!(err2.sqlstate(), "40001");

    let metrics = engine2.idempotency_metrics().unwrap();
    assert_eq!(metrics.duplicate_hits, 1);
    assert_eq!(metrics.payload_conflicts, 1);

    drop(sess2);
    drop(engine2);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a2_cross_tenant_isolation_and_a3_request_id_length_bounds() {
    let engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Memory,
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    let owner_pw = SecretString::new("OwnerW24#2026!".to_string());
    engine.bootstrap_owner("owner", &owner_pw).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw,
        })
        .await
        .unwrap();

    for (tenant, tbl) in [("tenant_a", "ta_items"), ("tenant_b", "tb_items")] {
        engine
            .register_tenant(tenant, TenantQuota::default())
            .unwrap();
        owner
            .query_with_language(
                &format!("CREATE TABLE {tbl} (_id TEXT PRIMARY KEY, v INT NOT NULL);"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        engine.set_collection_tenant(tbl, tenant).unwrap();

        let pw = SecretString::new(format!("Pass-{tenant}-#2026!"));
        let mut grants = BTreeMap::new();
        grants.insert(
            tbl.to_string(),
            BTreeSet::from([Permission::Read, Permission::Write]),
        );
        let uname = format!("u_{tenant}");
        owner.create_user(&uname, &pw, grants).unwrap();
        engine
            .assign_user_tenant_and_roles(&uname, tenant, BTreeSet::new())
            .unwrap();
    }

    let sa = engine
        .authenticate(Credentials {
            username: "u_tenant_a".to_string(),
            password: SecretString::new("Pass-tenant_a-#2026!".to_string()),
        })
        .await
        .unwrap();
    let sb = engine
        .authenticate(Credentials {
            username: "u_tenant_b".to_string(),
            password: SecretString::new("Pass-tenant_b-#2026!".to_string()),
        })
        .await
        .unwrap();

    // Both tenants submit the EXACT SAME request_id with different tables & payloads
    let ta = sa.begin_managed().unwrap();
    sa.query_managed_with_language(
        ta,
        "INSERT INTO ta_items (_id, v) VALUES ('a1', 1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let seq_a = sa
        .commit_managed_idempotent(ta, "shared-req-001")
        .await
        .unwrap();

    let tb = sb.begin_managed().unwrap();
    sb.query_managed_with_language(
        tb,
        "INSERT INTO tb_items (_id, v) VALUES ('b1', 2);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let seq_b = sb
        .commit_managed_idempotent(tb, "shared-req-001")
        .await
        .unwrap();

    assert_ne!(
        seq_a, seq_b,
        "tenants must have isolated request_id namespaces"
    );
    assert_eq!(
        engine
            .lookup_request_id_for_tenant("tenant_a", "shared-req-001")
            .unwrap(),
        Some(seq_a)
    );
    assert_eq!(
        engine
            .lookup_request_id_for_tenant("tenant_b", "shared-req-001")
            .unwrap(),
        Some(seq_b)
    );

    // Request ID length bounds (A3)
    let tx_empty = owner.begin_managed().unwrap();
    assert_eq!(
        owner
            .commit_managed_idempotent(tx_empty, "")
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidQuery
    );
    let tx_long = owner.begin_managed().unwrap();
    let too_long = "x".repeat(MAX_REQUEST_ID_LEN + 1);
    assert_eq!(
        owner
            .commit_managed_idempotent(tx_long, &too_long)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidQuery
    );
}

#[test]
fn a4_legacy_checkpoint_json_deserializes_without_fabricating_markers_or_fingerprints() {
    let legacy_json = r#"{
        "seq": 10,
        "collections": {},
        "branches": [],
        "min_retained_seq": 0,
        "rules": []
    }"#;
    let decoded: CheckpointState = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(decoded.seq, 10);
    assert!(decoded.idempotency_markers.is_empty());
    assert!(decoded.idempotency_fingerprints.is_empty());
}
