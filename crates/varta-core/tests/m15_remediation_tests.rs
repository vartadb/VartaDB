//! M15-R01..R07 Remediation Qualification Tests:
//! - M15-R01: EXPLAIN access paths (PK equality, composite PK, secondary index range, parameterized)
//! - M15-R02: Missing-key phantom, index-key movement, composite key, and lock coarsening
//! - M15-R04: Disjoint-key Serializable workload produces zero false-positive 40001 aborts
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use varta_core::{Engine, EngineConfig, IsolationLevel, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, SecretString};
use varta_txn::TxnConfig;
use varta_types::{ErrorCode, Value};

async fn open_authed(cfg: EngineConfig) -> (Arc<Engine>, varta_core::Session) {
    let eng = Arc::new(Engine::open(cfg).await.unwrap());
    let pass = SecretString::new("M15RemPass#2026!");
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

#[tokio::test]
async fn m15_r01_explain_selects_precise_access_paths_sql_and_vartaql() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE items (id BIGINT PRIMARY KEY, email TEXT UNIQUE, age BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE INDEX idx_items_age ON items (age);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE TABLE comp_pk (k1 BIGINT NOT NULL, k2 BIGINT NOT NULL, v BIGINT NOT NULL, PRIMARY KEY (k1, k2));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // 1. Primary-key equality in SQL & parameterized SQL
    let ex1 = sess
        .query_with_language(
            "EXPLAIN SELECT age FROM items WHERE id = 42;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let QueryOutput::Explain { plan: s1 } = ex1 else {
        panic!("expected Explain");
    };
    assert!(
        s1.contains("IndexRangeScan") && !s1.contains("CollectionScan"),
        "expected IndexRangeScan for PK eq, got: {s1}"
    );

    let mut params = Params::new();
    params.insert("1".to_string(), Value::Int(42));
    let ex2 = sess
        .query_with_language(
            "EXPLAIN SELECT age FROM items WHERE id = $1;",
            params,
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let QueryOutput::Explain { plan: s2 } = ex2 else {
        panic!("expected Explain");
    };
    assert!(
        s2.contains("IndexRangeScan") && !s2.contains("CollectionScan"),
        "expected IndexRangeScan for parameterized PK eq, got: {s2}"
    );

    // 2. VartaQL parity on same table
    let ex3 = sess
        .query_with_language(
            "explain items.where(id == 42)",
            Params::new(),
            QueryLanguage::VartaQl,
        )
        .await
        .unwrap();
    let QueryOutput::Explain { plan: s3 } = ex3 else {
        panic!("expected Explain");
    };
    assert!(
        s3.contains("IndexRangeScan") && !s3.contains("CollectionScan"),
        "expected IndexRangeScan in VartaQL, got: {s3}"
    );

    // 3. Secondary index range
    let ex4 = sess
        .query_with_language(
            "EXPLAIN SELECT id FROM items WHERE age >= 21;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let QueryOutput::Explain { plan: s4 } = ex4 else {
        panic!("expected Explain");
    };
    assert!(
        s4.contains("IndexRangeScan") && !s4.contains("CollectionScan"),
        "expected IndexRangeScan for age >= 21, got: {s4}"
    );

    // 4. Composite primary key equality
    let ex5 = sess
        .query_with_language(
            "EXPLAIN SELECT v FROM comp_pk WHERE k1 = 1 AND k2 = 2;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let QueryOutput::Explain { plan: s5 } = ex5 else {
        panic!("expected Explain");
    };
    assert!(
        s5.contains("CompositeIndexLookup") && !s5.contains("CollectionScan"),
        "expected CompositeIndexLookup for composite PK, got: {s5}"
    );
}

#[tokio::test]
async fn m15_r02_missing_key_phantom_and_index_key_movement_prevented() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE inv (id BIGINT PRIMARY KEY, tag BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE INDEX idx_inv_tag ON inv (tag);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO inv (id, tag) VALUES (1, 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Missing-key write-skew / phantom: T1 reads missing id=99 (0 rows), inserts id=100;
    // T2 reads missing id=100 (0 rows), inserts id=99. One must abort with 40001.
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();

    let r1 = t1
        .query_with_language(
            "SELECT id FROM inv WHERE id = 99;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let r2 = t2
        .query_with_language(
            "SELECT id FROM inv WHERE id = 100;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    if let (QueryOutput::Rows { chunks: c1, .. }, QueryOutput::Rows { chunks: c2, .. }) = (r1, r2) {
        assert_eq!(c1.into_iter().flatten().count(), 0);
        assert_eq!(c2.into_iter().flatten().count(), 0);
    }
    t1.query_with_language(
        "INSERT INTO inv (id, tag) VALUES (100, 1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "INSERT INTO inv (id, tag) VALUES (99, 2);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    t1.commit().await.unwrap();
    let err = t2.commit().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);

    // Index-key movement: T3 reads tag=10, T4 reads tag=20 (0 rows) and moves id=1 from tag=10->20,
    // while T3 inserts id=2 with tag=20 -> one must abort.
    let mut t3 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t4 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    t3.query_with_language(
        "SELECT id FROM inv WHERE tag = 10;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t4.query_with_language(
        "SELECT id FROM inv WHERE tag = 20;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t3.query_with_language(
        "INSERT INTO inv (id, tag) VALUES (2, 20);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t4.query_with_language(
        "UPDATE inv SET tag = 20 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t3.commit().await.unwrap();
    let err2 = t4.commit().await.unwrap_err();
    assert_eq!(err2.code, ErrorCode::Conflict);
}

#[tokio::test]
async fn m15_r02_siread_lock_coarsening_under_pressure_preserves_correctness() {
    let cfg = EngineConfig {
        txn_config: TxnConfig {
            max_siread_entries: 16,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, sess) = open_authed(cfg).await;
    sess.query_with_language(
        "CREATE TABLE c_tbl (id BIGINT PRIMARY KEY, v BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for i in 0..40i64 {
        sess.query_with_language(
            &format!("INSERT INTO c_tbl (id, v) VALUES ({i}, 0);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    let mut tx = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    for i in 0..25i64 {
        tx.query_with_language(
            &format!("SELECT v FROM c_tbl WHERE id = {i};"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    assert!(eng.ssi_stats().unwrap().coarsened_count >= 1);
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn m15_r04_disjoint_keys_have_zero_false_positive_ssi_aborts() {
    let (eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE disj (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for i in 0..40i64 {
        sess.query_with_language(
            &format!("INSERT INTO disj (id, bal) VALUES ({i}, 100);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    let aborts = Arc::new(AtomicU64::new(0));
    let committed = Arc::new(AtomicU64::new(0));
    let mut handles = Vec::new();
    for w in 0..4i64 {
        let eng_c = Arc::clone(&eng);
        let ab_c = Arc::clone(&aborts);
        let cm_c = Arc::clone(&committed);
        handles.push(tokio::spawn(async move {
            let s = eng_c
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: SecretString::new("M15RemPass#2026!"),
                })
                .await
                .unwrap();
            for step in 0..30i64 {
                let src = w * 10 + (step % 10);
                let dst = w * 10 + ((step + 1) % 10);
                let mut tx = s
                    .begin_with_isolation(IsolationLevel::Serializable)
                    .await
                    .unwrap();
                let r1 = tx
                    .query_with_language(
                        &format!("SELECT bal FROM disj WHERE id = {src};"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                let b1 = match r1 {
                    QueryOutput::Rows { chunks, .. } => {
                        match chunks
                            .into_iter()
                            .flatten()
                            .next()
                            .unwrap()
                            .get("bal")
                            .unwrap()
                        {
                            Value::Int(v) => *v,
                            _ => 0,
                        }
                    }
                    _ => 0,
                };
                tx.query_with_language(
                    &format!("UPDATE disj SET bal = {} WHERE id = {src};", b1 - 1),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                tx.query_with_language(
                    &format!("UPDATE disj SET bal = {} WHERE id = {dst};", b1 + 1),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                match tx.commit().await {
                    Ok(_) => {
                        cm_c.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) if e.code == ErrorCode::Conflict => {
                        ab_c.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => panic!("unexpected err: {e}"),
                }
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(aborts.load(Ordering::Relaxed), 0);
    assert_eq!(committed.load(Ordering::Relaxed), 120);
    let stats = eng.ssi_stats().unwrap();
    assert_eq!(stats.serialization_aborts, 0);
    assert_eq!(stats.coarsened_count, 0);
    assert_eq!(stats.siread_entries, 0);
}
