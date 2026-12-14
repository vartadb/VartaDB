//! Independent Hermitage Transaction Isolation Qualification Suite (`M15-H`, `ADR-0018`).
//! Derived from Martin Kleppmann's `ept/hermitage` PostgreSQL/SQL serializability suite:
//! G0 (Dirty Write), G1a (Aborted Read), G1b (Intermediate Read), G1c (Circular Information Flow),
//! OTV (Observed Transaction Vanishes), PMP (Predicate-Many-Preceders), P4 (Lost Update),
//! G-single (Read Skew), G2-item (Write Skew), and G2 (Anti-Dependency Cycles / Phantom).
#![allow(clippy::unwrap_used)]

use varta_core::{Engine, EngineConfig, IsolationLevel, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, SecretString};
use varta_txn::{TransactionManager, TxnConfig};
use varta_types::{ErrorCode, Value};

async fn setup_hermitage() -> (Engine, varta_core::Session) {
    let eng = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("Hermitage#2026!");
    eng.bootstrap_owner("owner", &pass).unwrap();
    let sess = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    sess.query_with_language(
        "CREATE TABLE test (id BIGINT PRIMARY KEY, val BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO test (id, val) VALUES (1, 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO test (id, val) VALUES (2, 20);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    (eng, sess)
}

async fn read_val(tx: &mut varta_core::SessionTransaction, id: i64) -> i64 {
    let res = tx
        .query_with_language(
            &format!("SELECT val FROM test WHERE id = {id};"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let QueryOutput::Rows { chunks, .. } = res else {
        unreachable!("expected rows");
    };
    let Some(Value::Int(v)) = chunks
        .into_iter()
        .flatten()
        .next()
        .and_then(|r| r.get("val").cloned())
    else {
        unreachable!("expected int val");
    };
    v
}

#[tokio::test]
async fn hermitage_g0_g1a_g1b_g1c_and_otv() {
    let (_eng, sess) = setup_hermitage().await;

    // G0: Dirty Write (T1 writes id=1,2; T2 writes id=1,2 -> one must fail, no interleaved state).
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    t1.query_with_language(
        "UPDATE test SET val = 11 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "UPDATE test SET val = 12 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t1.query_with_language(
        "UPDATE test SET val = 21 WHERE id = 2;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "UPDATE test SET val = 22 WHERE id = 2;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t1.commit().await.unwrap();
    assert_eq!(t2.commit().await.unwrap_err().code, ErrorCode::Conflict);

    // G1a: Aborted Read (T1 writes id=1 then rolls back; T2 must never observe 99).
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    t1.query_with_language(
        "UPDATE test SET val = 99 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    assert_eq!(read_val(&mut t2, 1).await, 11);
    t1.rollback();
    assert_eq!(read_val(&mut t2, 1).await, 11);
    t2.commit().await.unwrap();

    // G1b: Intermediate Read (T1 writes 99 then 100; T2 must never observe intermediate 99).
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    t1.query_with_language(
        "UPDATE test SET val = 99 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    assert_eq!(read_val(&mut t2, 1).await, 11);
    t1.query_with_language(
        "UPDATE test SET val = 100 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t1.commit().await.unwrap();
    assert_eq!(read_val(&mut t2, 1).await, 11);
    t2.commit().await.unwrap();

    // G1c: Circular Information Flow (T1 reads id=2, writes id=1; T2 reads id=1, writes id=2 -> one aborts 40001).
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    assert_eq!(read_val(&mut t1, 2).await, 21);
    assert_eq!(read_val(&mut t2, 1).await, 100);
    t1.query_with_language(
        "UPDATE test SET val = 101 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "UPDATE test SET val = 202 WHERE id = 2;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t1.commit().await.unwrap();
    let err = t2.commit().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(err.sqlstate(), "40001");

    // OTV: Observed Transaction Vanishes (T1 updates 1&2, T2 updates 1&2, T3 reads 1 then 2 -> snapshot/SSI prevents OTV).
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t3 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    t1.query_with_language(
        "UPDATE test SET val = 110 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t1.query_with_language(
        "UPDATE test SET val = 210 WHERE id = 2;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t1.commit().await.unwrap();
    let v1 = read_val(&mut t3, 1).await;
    let v2 = read_val(&mut t3, 2).await;
    assert_eq!((v1, v2), (101, 21));
    t2.query_with_language(
        "UPDATE test SET val = 120 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    assert_eq!(t2.commit().await.unwrap_err().code, ErrorCode::Conflict);
    t3.commit().await.unwrap();
}

#[tokio::test]
async fn hermitage_pmp_p4_gsingle_g2item_g2_and_fail_closed_history_bound() {
    let (_eng, sess) = setup_hermitage().await;

    // PMP: Predicate-Many-Preceders (T1 scans val == 20, T2 inserts val == 20 -> one aborts 40001).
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
            "SELECT * FROM test WHERE val = 20;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = t2
        .query_with_language(
            "SELECT * FROM test WHERE val = 20;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    t2.query_with_language(
        "INSERT INTO test (id, val) VALUES (3, 20);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.commit().await.unwrap();
    let _ = t1
        .query_with_language(
            "SELECT * FROM test WHERE val = 20;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    t1.query_with_language(
        "UPDATE test SET val = 21 WHERE id = 2;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    assert_eq!(t1.commit().await.unwrap_err().sqlstate(), "40001");

    // P4: Lost Update (T1 and T2 both read id=1 then update id=1 -> second aborts).
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let v1 = read_val(&mut t1, 1).await;
    let v2 = read_val(&mut t2, 1).await;
    t1.query_with_language(
        &format!("UPDATE test SET val = {} WHERE id = 1;", v1 + 1),
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        &format!("UPDATE test SET val = {} WHERE id = 1;", v2 + 1),
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t1.commit().await.unwrap();
    assert_eq!(t2.commit().await.unwrap_err().sqlstate(), "40001");

    // G-single: Read Skew (T1 reads 1; T2 updates 1 & 2 and commits; T1 reads 2 -> T1 sees consistent snapshot).
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    assert_eq!(read_val(&mut t1, 1).await, 11);
    t2.query_with_language(
        "UPDATE test SET val = 55 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "UPDATE test SET val = 66 WHERE id = 2;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.commit().await.unwrap();
    assert_eq!(read_val(&mut t1, 2).await, 20);
    t1.commit().await.unwrap();

    // G2-item (Write Skew) & G2 (Predicate Write Skew): second transaction must abort with 40001.
    let mut a1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut a2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = a1
        .query_with_language(
            "SELECT * FROM test WHERE val >= 50;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = a2
        .query_with_language(
            "SELECT * FROM test WHERE val >= 50;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    a1.query_with_language(
        "INSERT INTO test (id, val) VALUES (4, 77);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    a2.query_with_language(
        "INSERT INTO test (id, val) VALUES (5, 88);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    a1.commit().await.unwrap();
    assert_eq!(a2.commit().await.unwrap_err().sqlstate(), "40001");

    // Fail-closed dependency history bound (Section 2): never silently discard active dependencies.
    let tm = TransactionManager::new(TxnConfig {
        max_ssi_history_txns: 16,
        ..TxnConfig::default()
    });
    tm.create_collection("h", None).unwrap();
    let pinner = tm
        .begin_with_isolation(IsolationLevel::Serializable)
        .unwrap();
    for i in 0..15 {
        let mut t = tm
            .begin_with_isolation(IsolationLevel::Serializable)
            .unwrap();
        let mut m = std::collections::BTreeMap::new();
        m.insert("_id".to_string(), Value::String(format!("r{i}")));
        t.insert(
            "h",
            varta_types::Document::from_object(m, &varta_types::Limits::default()).unwrap(),
        )
        .unwrap();
        t.commit().unwrap();
    }
    let err = tm
        .begin_with_isolation(IsolationLevel::Serializable)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ResourceLimit);
    pinner.rollback();
    assert!(tm
        .begin_with_isolation(IsolationLevel::Serializable)
        .is_ok());
}
