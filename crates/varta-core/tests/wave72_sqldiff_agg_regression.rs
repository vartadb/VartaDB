//! Wave 72 Track J (`OD-P3-W72-ADDENDUM-001` §3): SQL Differential Aggregate Regression Suite.
//!
//! Covers:
//! - Exact `external_evidence_aggfunc.test` queries under VartaDB strict typing (`42804`)
//! - Empty and zero-match filtered aggregates (`COUNT = 0`, `SUM/AVG/MIN/MAX = NULL`)
//! - `NULL` skipping, negative integers, ASCII text `MIN`/`MAX` (`'NULL' < 'false' < 'true'`)
//! - Rejection of stacked multi-statement SQL blocks (`INVALID_QUERY`, `42000`) with zero side effects
//! - `GROUP BY` (including `NULL` key bucket), `HAVING`, `ORDER BY ... NULLS FIRST`
//! - Exact `DECIMAL` sum precision and `i64` sum overflow (`NUMERIC_OVERFLOW`, `22003`)
//! - Mixed `Decimal` + `Float` aggregate fail-closed rejection (`TYPE_ERROR`, `42804`)
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use varta_core::{Engine, EngineConfig, QueryLanguage, Session};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, SecretString};
use varta_types::{Decimal, ErrorCode, FiniteF64, Value};

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

async fn open_memory_owner() -> (Engine, Session) {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pw = SecretString::new("Wave72TrackJ#2026!".to_string());
    engine.bootstrap_owner("owner", &pw).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();
    (engine, sess)
}

#[tokio::test]
async fn w72_trackj_aggfunc_strict_typing_nulls_and_residual_sum() {
    let (_engine, sess) = open_memory_owner().await;

    sess.query_with_language(
        "CREATE TABLE t1 (_id TEXT PRIMARY KEY, x INTEGER, y TEXT);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    for sql in [
        "INSERT INTO t1 (_id, x, y) VALUES ('r1', 1, 'true');",
        "INSERT INTO t1 (_id, x, y) VALUES ('r2', 0, 'false');",
        "INSERT INTO t1 (_id, x, y) VALUES ('r3', NULL, 'NULL');",
        "INSERT INTO t1 (_id, x, y) VALUES ('r4', 2, 'true');",
        "INSERT INTO t1 (_id, x, y) VALUES ('r5', 2, 'true');",
    ] {
        sess.query_with_language(sql, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
    }

    // Text column: COUNT=5, MIN='NULL' (string, NOT SQL NULL), MAX='true' (ASCII order matching SQLite3 SQL & PG16).
    let y_rows = rows_of(
        sess.query_with_language(
            "SELECT COUNT(y) AS cy, MIN(y) AS min_y, MAX(y) AS max_y FROM t1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(y_rows.len(), 1);
    assert_eq!(y_rows[0].get("cy"), Some(&Value::Int(5)));
    assert_eq!(y_rows[0].get("min_y"), Some(&Value::String("NULL".into())));
    assert_eq!(y_rows[0].get("max_y"), Some(&Value::String("true".into())));

    // Text column SUM/AVG fail closed with SQLSTATE 42804 (matching PostgreSQL 16 strict typing).
    for sql in ["SELECT SUM(y) AS s FROM t1;", "SELECT AVG(y) AS a FROM t1;"] {
        let err = sess
            .query_with_language(sql, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::TypeError);
        assert_eq!(err.code.sqlstate(), "42804");
    }

    // Base integer rows: SUM=5, AVG=1.25, MIN=0, MAX=2, COUNT(x)=4, COUNT(*)=5.
    let base = rows_of(
        sess.query_with_language(
            "SELECT COUNT(*) AS ca, COUNT(x) AS cx, SUM(x) AS sx, AVG(x) AS ax, MIN(x) AS mn, MAX(x) AS mx FROM t1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(base.len(), 1);
    assert_eq!(base[0].get("ca"), Some(&Value::Int(5)));
    assert_eq!(base[0].get("cx"), Some(&Value::Int(4)));
    assert_eq!(base[0].get("sx"), Some(&Value::Int(5)));
    assert_eq!(
        base[0].get("ax"),
        Some(&Value::Float(FiniteF64::new(1.25).unwrap()))
    );
    assert_eq!(base[0].get("mn"), Some(&Value::Int(0)));
    assert_eq!(base[0].get("mx"), Some(&Value::Int(2)));

    // Zero-match filtered aggregate (case-sensitive 'null' != 'NULL'): COUNT=0, others NULL.
    let empty_f = rows_of(
        sess.query_with_language(
            "SELECT COUNT(*) AS ca, COUNT(x) AS cx, SUM(x) AS sx, AVG(x) AS ax, MIN(x) AS mn, MAX(x) AS mx FROM t1 WHERE y = 'null';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(empty_f.len(), 1);
    assert_eq!(empty_f[0].get("ca"), Some(&Value::Int(0)));
    assert_eq!(empty_f[0].get("cx"), Some(&Value::Int(0)));
    for alias in ["sx", "ax", "mn", "mx"] {
        assert_eq!(empty_f[0].get(alias), Some(&Value::Null));
    }

    // Float literal into INTEGER column is rejected strictly with 42804 and leaves t1 untouched.
    let float_err = sess
        .query_with_language(
            "INSERT INTO t1 (_id, x, y) VALUES ('r6', 4.0, 'true');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(float_err.code, ErrorCode::TypeError);
    assert_eq!(float_err.code.sqlstate(), "42804");

    // Stacked multi-statement block is rejected with INVALID_QUERY (42000) and zero side effects.
    let stacked_err = sess
        .query_with_language(
            "INSERT INTO t1 (_id, x, y) VALUES ('r7', -1, 'true');\nDROP INDEX t1i1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(stacked_err.code, ErrorCode::InvalidQuery);
    assert_eq!(stacked_err.code.sqlstate(), "42000");

    let still_5 = rows_of(
        sess.query_with_language(
            "SELECT COUNT(*) AS ca, SUM(x) AS sx FROM t1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(still_5[0].get("ca"), Some(&Value::Int(5)));
    assert_eq!(still_5[0].get("sx"), Some(&Value::Int(5)));

    // Single negative-integer INSERT succeeds: residual sum becomes 1 + 0 + 2 + 2 + (-1) = 4.
    sess.query_with_language(
        "INSERT INTO t1 (_id, x, y) VALUES ('r7', -1, 'true');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let after_neg = rows_of(
        sess.query_with_language(
            "SELECT COUNT(*) AS ca, COUNT(x) AS cx, SUM(x) AS sx, AVG(x) AS ax, MIN(x) AS mn, MAX(x) AS mx FROM t1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(after_neg[0].get("ca"), Some(&Value::Int(6)));
    assert_eq!(after_neg[0].get("cx"), Some(&Value::Int(5)));
    assert_eq!(after_neg[0].get("sx"), Some(&Value::Int(4)));
    assert_eq!(
        after_neg[0].get("ax"),
        Some(&Value::Float(FiniteF64::new(0.8).unwrap()))
    );
    assert_eq!(after_neg[0].get("mn"), Some(&Value::Int(-1)));
    assert_eq!(after_neg[0].get("mx"), Some(&Value::Int(2)));
}

#[tokio::test]
async fn w72_trackj_empty_grouped_having_decimal_overflow_and_mixed_types() {
    let (_engine, sess) = open_memory_owner().await;

    // Empty table: ungrouped returns 1 NULL/0 row; grouped returns 0 rows.
    sess.query_with_language(
        "CREATE TABLE empty_tbl (_id TEXT PRIMARY KEY, grp TEXT, amt BIGINT);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let empty_u = rows_of(
        sess.query_with_language(
            "SELECT COUNT(*) AS ca, SUM(amt) AS s, AVG(amt) AS a, MIN(amt) AS mn, MAX(amt) AS mx FROM empty_tbl;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(empty_u.len(), 1);
    assert_eq!(empty_u[0].get("ca"), Some(&Value::Int(0)));
    for alias in ["s", "a", "mn", "mx"] {
        assert_eq!(empty_u[0].get(alias), Some(&Value::Null));
    }
    let empty_g = rows_of(
        sess.query_with_language(
            "SELECT grp, COUNT(*) AS ca FROM empty_tbl GROUP BY grp;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert!(empty_g.is_empty());

    // GROUP BY with NULL group key, WHERE filter, HAVING, and ORDER BY NULLS FIRST.
    sess.query_with_language(
        "CREATE TABLE orders (_id TEXT PRIMARY KEY, cid BIGINT, amt BIGINT, status TEXT);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for sql in [
        "INSERT INTO orders (_id, cid, amt, status) VALUES ('o1', 1, 150, 'paid');",
        "INSERT INTO orders (_id, cid, amt, status) VALUES ('o2', 1, 120, 'paid');",
        "INSERT INTO orders (_id, cid, amt, status) VALUES ('o3', 2, 80, 'open');",
        "INSERT INTO orders (_id, cid, amt, status) VALUES ('o4', NULL, 300, 'paid');",
        "INSERT INTO orders (_id, cid, amt, status) VALUES ('o5', 2, NULL, 'paid');",
    ] {
        sess.query_with_language(sql, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
    }
    let grp_rows = rows_of(
        sess.query_with_language(
            "SELECT cid, SUM(amt) AS tot FROM orders WHERE status = 'paid' GROUP BY cid HAVING SUM(amt) >= 200 ORDER BY cid ASC NULLS FIRST;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(grp_rows.len(), 2);
    assert_eq!(grp_rows[0].get("cid"), Some(&Value::Null));
    assert_eq!(grp_rows[0].get("tot"), Some(&Value::Int(300)));
    assert_eq!(grp_rows[1].get("cid"), Some(&Value::Int(1)));
    assert_eq!(grp_rows[1].get("tot"), Some(&Value::Int(270)));

    // Exact DECIMAL precision across scales (no binary float drift).
    sess.query_with_language(
        "CREATE TABLE ledger (_id TEXT PRIMARY KEY, amt DECIMAL(18, 2));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for sql in [
        "INSERT INTO ledger (_id, amt) VALUES ('l1', DECIMAL '0.10');",
        "INSERT INTO ledger (_id, amt) VALUES ('l2', DECIMAL '0.20');",
        "INSERT INTO ledger (_id, amt) VALUES ('l3', DECIMAL '10.00');",
    ] {
        sess.query_with_language(sql, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
    }
    let dec_rows = rows_of(
        sess.query_with_language(
            "SELECT SUM(amt) AS s, MIN(amt) AS mn, MAX(amt) AS mx FROM ledger;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        dec_rows[0].get("s"),
        Some(&Value::Decimal(Decimal::parse("10.30").unwrap()))
    );
    assert_eq!(
        dec_rows[0].get("mn"),
        Some(&Value::Decimal(Decimal::parse("0.10").unwrap()))
    );
    assert_eq!(
        dec_rows[0].get("mx"),
        Some(&Value::Decimal(Decimal::parse("10.00").unwrap()))
    );

    // Checked i64 SUM overflow returns NUMERIC_OVERFLOW (22003).
    sess.query_with_language(
        "CREATE TABLE ovf (_id TEXT PRIMARY KEY, v BIGINT);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO ovf (_id, v) VALUES ('a', 9223372036854775807);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO ovf (_id, v) VALUES ('b', 1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let ovf_err = sess
        .query_with_language(
            "SELECT SUM(v) AS s FROM ovf;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(ovf_err.code, ErrorCode::NumericOverflow);
    assert_eq!(ovf_err.code.sqlstate(), "22003");

    // Schemaless VartaQL collection mixing Decimal + Float must fail closed with TYPE_ERROR (42804).
    sess.query("create collection mix_df", Params::new())
        .await
        .unwrap();
    let mut p1 = Params::new();
    p1.insert("id".to_string(), Value::String("m1".into()));
    p1.insert(
        "v".to_string(),
        Value::Decimal(Decimal::parse("1.50").unwrap()),
    );
    sess.query(r#"mix_df.insert({"_id": $id, "v": $v})"#, p1)
        .await
        .unwrap();
    let mut p2 = Params::new();
    p2.insert("id".to_string(), Value::String("m2".into()));
    p2.insert("v".to_string(), Value::Float(FiniteF64::new(2.5).unwrap()));
    sess.query(r#"mix_df.insert({"_id": $id, "v": $v})"#, p2)
        .await
        .unwrap();
    for sql in [
        "SELECT SUM(v) AS s FROM mix_df;",
        "SELECT AVG(v) AS a FROM mix_df;",
    ] {
        let mix_err = sess
            .query_with_language(sql, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap_err();
        assert_eq!(mix_err.code, ErrorCode::TypeError);
        assert_eq!(mix_err.code.sqlstate(), "42804");
    }
}
