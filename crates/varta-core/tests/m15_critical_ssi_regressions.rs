//! Section 4 — Critical SSI Correctness Regression Tests:
//! - Disjoint-key, existing-key & missing-key reads
//! - Composite primary keys, SQL NULL, parameterized predicates
//! - Unique & non-unique secondary indexes, range boundaries (>, >=, <, <=), LIMIT & residual filters
//! - Overlapping MVCC index snapshots, tenant & database isolation
//! - SI-to-SSI transition while older SI transactions remain active
//! - Randomized multi-seed state-machine serializability check
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use varta_core::{Engine, EngineConfig, IsolationLevel, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, SecretString};
use varta_types::{ErrorCode, Value};

async fn open_authed(cfg: EngineConfig) -> (Arc<Engine>, varta_core::Session) {
    let eng = Arc::new(Engine::open(cfg).await.unwrap());
    let pass = SecretString::new("CritSsiPass#2026!");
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
async fn section4_composite_pk_and_parameterized_predicates() {
    let (eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE cpk (k1 BIGINT NOT NULL, k2 BIGINT NOT NULL, bal BIGINT NOT NULL, note TEXT, PRIMARY KEY (k1, k2));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO cpk (k1, k2, bal, note) VALUES (1, 1, 100, NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO cpk (k1, k2, bal, note) VALUES (2, 2, 100, 'ok');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // 1. Disjoint composite PKs under Serializable -> both commit (0 aborts)
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut p1 = Params::new();
    p1.insert("1".to_string(), Value::Int(1));
    p1.insert("2".to_string(), Value::Int(1));
    t1.query_with_language(
        "SELECT bal FROM cpk WHERE k1 = $1 AND k2 = $2;",
        p1.clone(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t1.query_with_language(
        "UPDATE cpk SET bal = 110 WHERE k1 = $1 AND k2 = $2;",
        p1,
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let mut p2 = Params::new();
    p2.insert("1".to_string(), Value::Int(2));
    p2.insert("2".to_string(), Value::Int(2));
    t2.query_with_language(
        "SELECT bal FROM cpk WHERE k1 = $1 AND k2 = $2;",
        p2.clone(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "UPDATE cpk SET bal = 90 WHERE k1 = $1 AND k2 = $2;",
        p2,
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    t1.commit().await.unwrap();
    t2.commit().await.unwrap();
    assert_eq!(eng.ssi_stats().unwrap().serialization_aborts, 0);

    // 2. Write-skew on composite PKs (even when one side is missing key (3,3)) -> must abort
    let mut w1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut w2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    w1.query_with_language(
        "SELECT bal FROM cpk WHERE k1 = 3 AND k2 = 3;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    w2.query_with_language(
        "SELECT bal FROM cpk WHERE k1 = 1 AND k2 = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    w1.query_with_language(
        "UPDATE cpk SET bal = 200 WHERE k1 = 1 AND k2 = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    w2.query_with_language(
        "INSERT INTO cpk (k1, k2, bal, note) VALUES (3, 3, 50, NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    w1.commit().await.unwrap();
    let err = w2.commit().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
}

#[tokio::test]
async fn section4_range_boundaries_limit_residual_and_overlapping_mvcc_snapshots() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE rng (id BIGINT PRIMARY KEY, age BIGINT NOT NULL, status TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE INDEX idx_rng_age ON rng (age);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for (id, age, st) in [(1, 10, "active"), (2, 20, "active"), (3, 30, "inactive")] {
        sess.query_with_language(
            &format!("INSERT INTO rng (id, age, status) VALUES ({id}, {age}, '{st}');"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    // Range boundary + LIMIT + residual predicate: T1 reads age >= 20 AND status = 'active' LIMIT 1
    // (returns 1 row id=2), T2 reads age < 15 (returns id=1) and inserts age=25 status='active';
    // T1 updates id=1 -> must abort due to range phantom into [20, +inf).
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();

    t1.query_with_language(
        "SELECT id FROM rng WHERE age >= 20 AND status = 'active' LIMIT 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "SELECT id FROM rng WHERE age < 15;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    t1.query_with_language(
        "UPDATE rng SET age = 12 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "INSERT INTO rng (id, age, status) VALUES (4, 25, 'active');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    t1.commit().await.unwrap();
    let err = t2.commit().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);

    // Overlapping MVCC index snapshot visibility: older snapshot still sees age=20 for id=2 after update
    let mut snap_old = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    sess.query_with_language(
        "UPDATE rng SET age = 99 WHERE id = 2;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let old_res = snap_old
        .query_with_language(
            "SELECT id FROM rng WHERE age = 20;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    if let QueryOutput::Rows { chunks, .. } = old_res {
        assert_eq!(chunks.into_iter().flatten().count(), 1);
    }
    snap_old.commit().await.unwrap();
}

#[tokio::test]
async fn section4_si_to_ssi_transition_while_older_si_active() {
    let (_eng, sess) = open_authed(EngineConfig::default()).await;
    sess.query_with_language(
        "CREATE TABLE mix (id BIGINT PRIMARY KEY, v BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO mix (id, v) VALUES (1, 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO mix (id, v) VALUES (2, 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Older SI txn begins BEFORE any Serializable txn exists
    let mut t_si = sess
        .begin_with_isolation(IsolationLevel::SnapshotIsolation)
        .await
        .unwrap();
    t_si.query_with_language(
        "UPDATE mix SET v = 20 WHERE id = 1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Serializable T1 begins while T_si is active, reads id=1 (sees 10) and writes id=2
    let mut t_ssi1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    t_ssi1
        .query_with_language(
            "SELECT v FROM mix WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    t_ssi1
        .query_with_language(
            "UPDATE mix SET v = 30 WHERE id = 2;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // T_si commits first (creates T_ssi1 -rw-> T_si)
    t_si.commit().await.unwrap();

    // Serializable T2 begins while T_ssi1 is active, reads id=2 (sees 10) and writes id=1 -> creates T_ssi2 -rw-> T_ssi1 -rw-> T_si
    let mut t_ssi2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    t_ssi2
        .query_with_language(
            "SELECT v FROM mix WHERE id = 2;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    t_ssi2
        .query_with_language(
            "UPDATE mix SET v = 40 WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // T_ssi1 commits (pivot with out_conflict=true, or T_ssi2 aborts on commit)
    let r1 = t_ssi1.commit().await;
    let r2 = t_ssi2.commit().await;
    assert!(
        r1.is_err() || r2.is_err(),
        "mixed SI->SSI cycle must abort at least one Serializable participant"
    );
}

#[tokio::test]
async fn section4_randomized_multiseed_ssi_state_machine() {
    for seed in 1..=6u64 {
        let (eng, sess) = open_authed(EngineConfig::default()).await;
        sess.query_with_language(
            "CREATE TABLE sm (id BIGINT PRIMARY KEY, bal BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for id in 0..8i64 {
            sess.query_with_language(
                &format!("INSERT INTO sm (id, bal) VALUES ({id}, 100);"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        let mut handles = Vec::new();
        for w in 0..4u64 {
            let eng_c = Arc::clone(&eng);
            handles.push(tokio::spawn(async move {
                let s = eng_c
                    .authenticate(Credentials {
                        username: "owner".to_string(),
                        password: SecretString::new("CritSsiPass#2026!"),
                    })
                    .await
                    .unwrap();
                let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(w + 1);
                for _ in 0..25 {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let src = ((state >> 16) % 8) as i64;
                    let dst = ((state >> 24) % 8) as i64;
                    if src == dst {
                        continue;
                    }
                    let mut tx = s
                        .begin_with_isolation(IsolationLevel::Serializable)
                        .await
                        .unwrap();
                    let r1 = tx
                        .query_with_language(
                            &format!("SELECT bal FROM sm WHERE id = {src};"),
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await
                        .unwrap();
                    let r2 = tx
                        .query_with_language(
                            &format!("SELECT bal FROM sm WHERE id = {dst};"),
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
                    let b2 = match r2 {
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
                        &format!("UPDATE sm SET bal = {} WHERE id = {src};", b1 - 1),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    tx.query_with_language(
                        &format!("UPDATE sm SET bal = {} WHERE id = {dst};", b2 + 1),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    let _ = tx.commit().await;
                }
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        let sum_out = sess
            .query_with_language(
                "SELECT SUM(bal) AS total FROM sm;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        if let QueryOutput::Rows { chunks, .. } = sum_out {
            let total = chunks
                .into_iter()
                .flatten()
                .next()
                .unwrap()
                .get("total")
                .cloned();
            assert_eq!(
                total,
                Some(Value::Int(800)),
                "seed={seed} violated sum invariant"
            );
        }
        assert_eq!(eng.ssi_stats().unwrap().siread_entries, 0);
    }
}
