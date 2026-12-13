//! S03 SQL S1/S2 & Dual-Language Conformance Suite (`SQL-01..SQL-07`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_s03_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn sql_s1_ddl_crud_shared_state_and_null_semantics() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("owner-s03-pass".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let session = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    // SQL-01: CREATE TABLE (strict schema), CREATE INDEX, INSERT, SELECT, UPDATE, DELETE
    session
        .query_with_language(
            "CREATE TABLE users (_id TEXT PRIMARY KEY, name TEXT NOT NULL, age BIGINT);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE INDEX users_age ON users (age);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    session
        .query_with_language(
            "INSERT INTO users (_id, name, age) VALUES ('u1', 'Ayu', 28);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let mut p2 = Params::new();
    p2.insert("1".to_string(), Value::String("u2".to_string()));
    p2.insert("2".to_string(), Value::String("Budi".to_string()));
    p2.insert("3".to_string(), Value::Null);
    session
        .query_with_language(
            "INSERT INTO users (_id, name, age) VALUES ($1, $2, $3);",
            p2,
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Strict table rejects unknown column in SELECT
    let bad_col = session
        .query_with_language(
            "SELECT nonexistent FROM users;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_col.code, ErrorCode::UnknownField);

    // SQL-02: SQL insert -> VartaQL read/update -> SQL read -> VartaQL delete -> SQL read
    let vql_read = session
        .query(
            r#"users.where(_id == "u1").select(name, age)"#,
            Params::new(),
        )
        .await
        .unwrap();
    match vql_read {
        QueryOutput::Rows { chunks, total_rows } => {
            assert_eq!(total_rows, 1);
            assert_eq!(chunks[0][0].get("age"), Some(&Value::Int(28)));
        }
        _ => panic!("expected rows"),
    }

    session
        .query(
            r#"users.where(_id == "u1").update({"age": 31})"#,
            Params::new(),
        )
        .await
        .unwrap();

    let mut p_min = Params::new();
    p_min.insert("1".to_string(), Value::Int(30));
    let sql_read = session
        .query_with_language(
            "SELECT _id, name, age FROM users WHERE age >= $1 ORDER BY age DESC LIMIT 5;",
            p_min,
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match sql_read {
        QueryOutput::Rows { chunks, total_rows } => {
            assert_eq!(total_rows, 1);
            assert_eq!(chunks[0][0].get("age"), Some(&Value::Int(31)));
        }
        _ => panic!("expected rows"),
    }

    // SQL-04: SQL IS NULL matches present NULL ('u2')
    let null_rows = session
        .query_with_language(
            "SELECT _id FROM users WHERE age IS NULL;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match null_rows {
        QueryOutput::Rows { total_rows, .. } => assert_eq!(total_rows, 1),
        _ => panic!("expected rows"),
    }

    // Delete via VartaQL, verify via SQL
    session
        .query(r#"users.where(_id == "u1").delete()"#, Params::new())
        .await
        .unwrap();
    let after_del = session
        .query_with_language(
            "SELECT _id FROM users WHERE _id = 'u1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match after_del {
        QueryOutput::Rows { total_rows, .. } => assert_eq!(total_rows, 0),
        _ => panic!("expected rows"),
    }

    // SQL-05: RBAC enforced identically for SQL
    let mut grants = BTreeMap::new();
    let mut perms = BTreeSet::new();
    perms.insert(Permission::Read);
    grants.insert("other_coll".to_string(), perms);
    let reader_pass = SecretString::new("reader-pass".to_string());
    session.create_user("reader", &reader_pass, grants).unwrap();
    let reader_session = engine
        .authenticate(Credentials {
            username: "reader".to_string(),
            password: reader_pass,
        })
        .await
        .unwrap();
    let denied = reader_session
        .query_with_language("SELECT * FROM users;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::Forbidden);
}

#[tokio::test]
async fn sql_mixed_transaction_disk_recovery_and_s2_join_group() {
    let dir = temp_dir("mixed_disk");
    let key = EncryptionKey::generate();

    // Session 1: Create collections, run mixed SQL + VartaQL transaction, commit, reopen
    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        let pass = SecretString::new("owner-s03-disk".to_string());
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();

        session
            .query_with_language(
                "CREATE TABLE customers (_id TEXT PRIMARY KEY, name TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE TABLE orders (_id TEXT PRIMARY KEY, cust_id TEXT NOT NULL, amount BIGINT);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        // SQL-03: Mixed SQL + VartaQL in one atomic transaction
        let mut tx = session.begin().await.unwrap();
        tx.query_with_language(
            "INSERT INTO customers (_id, name) VALUES ('c1', 'Citra');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        tx.query(
            r#"orders.insert({"_id": "o1", "cust_id": "c1", "amount": 250})"#,
            Params::new(),
        )
        .await
        .unwrap();
        tx.query_with_language(
            "INSERT INTO orders (_id, cust_id, amount) VALUES ('o2', 'c1', 150);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    // Reopen from Disk and verify both SQL and VartaQL writes survived + S2 JOIN/GROUP BY works
    let engine2 = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    let pass2 = SecretString::new("owner-s03-disk".to_string());
    engine2.bootstrap_owner("owner", &pass2).unwrap();
    let session2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass2,
        })
        .await
        .unwrap();

    // S2 GROUP BY + SUM + COUNT
    let agg_res = session2
        .query_with_language(
            "SELECT COUNT(*) AS cnt, SUM(amount) AS total FROM orders GROUP BY cust_id;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match agg_res {
        QueryOutput::Rows { chunks, total_rows } => {
            assert_eq!(total_rows, 1);
            assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(2)));
            assert_eq!(chunks[0][0].get("total"), Some(&Value::Int(400)));
        }
        _ => panic!("expected rows"),
    }

    // S2 INNER JOIN
    let join_res = session2
        .query_with_language(
            "SELECT amount FROM orders INNER JOIN customers ON orders.cust_id = customers._id;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match join_res {
        QueryOutput::Rows { total_rows, .. } => assert_eq!(total_rows, 2),
        _ => panic!("expected rows"),
    }

    // VQL07: S2 LEFT JOIN emits SQL NULL for unmatched right columns
    session2
        .query_with_language(
            "INSERT INTO customers (_id, name) VALUES ('c_no_order', 'Dewi');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let left_join_res = session2
        .query_with_language(
            "SELECT c._id, o.amount FROM customers c LEFT JOIN orders o ON c._id = o.cust_id ORDER BY _id ASC;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match left_join_res {
        QueryOutput::Rows { chunks, total_rows } => {
            assert_eq!(total_rows, 3);
            let flat: Vec<_> = chunks.into_iter().flatten().collect();
            let dewi = flat
                .iter()
                .find(|r| r.get("_id") == Some(&Value::String("c_no_order".to_string())))
                .expect("unmatched left row present");
            assert_eq!(dewi.get("amount"), Some(&Value::Null));
        }
        _ => panic!("expected rows"),
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn vql08_vl26_019_shared_ir_null_missing_sort_group_and_error_parity() {
    let dir = temp_dir("vql08");
    let config = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(EncryptionKey::generate()),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    };

    let pass = SecretString::new("owner-vql08-pass".to_string());
    {
        let engine = Engine::open(config.clone()).await.unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        // Flexible collection holds present ints, explicit null, and missing `age`
        session
            .query("create collection profiles", Params::new())
            .await
            .unwrap();
        for q in [
            r#"profiles.insert({"_id": "p1", "name": "Ayu", "age": 30})"#,
            r#"profiles.insert({"_id": "p2", "name": "Budi", "age": 10})"#,
            r#"profiles.insert({"_id": "p3", "name": "Citra", "age": null})"#,
            r#"profiles.insert({"_id": "p4", "name": "Dewi"})"#,
        ] {
            session.query(q, Params::new()).await.unwrap();
        }

        // 1. Sort parity & documented NULL/MISSING order:
        //    VartaQL places Null then Missing LAST in both `asc` and `desc`.
        let vql_asc = session
            .query("profiles.sort(age asc).select(_id)", Params::new())
            .await
            .unwrap();
        assert_eq!(extract_ids(vql_asc), vec!["p2", "p1", "p3", "p4"]);

        let vql_desc = session
            .query("profiles.sort(age desc).select(_id)", Params::new())
            .await
            .unwrap();
        assert_eq!(extract_ids(vql_desc), vec!["p1", "p2", "p3", "p4"]);

        //    SQL places NULL/Missing LAST on `ASC`, and FIRST on `DESC` (`_id` tie-break between p3/p4).
        let sql_asc = session
            .query_with_language(
                "SELECT _id FROM profiles ORDER BY age ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert_eq!(extract_ids(sql_asc), vec!["p2", "p1", "p3", "p4"]);

        let sql_desc = session
            .query_with_language(
                "SELECT _id FROM profiles ORDER BY age DESC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert_eq!(extract_ids(sql_desc), vec!["p3", "p4", "p1", "p2"]);

        // 2. Group-by parity:
        //    VartaQL keeps Null and Missing in distinct groups (4 groups),
        //    while SQL merges Null and Missing into a single NULL group (3 groups, count = 2).
        let vql_grp = session
            .query("profiles.group(age).aggregate(n = count())", Params::new())
            .await
            .unwrap();
        match vql_grp {
            QueryOutput::Rows { chunks, total_rows } => {
                assert_eq!(total_rows, 4);
                let flat: Vec<_> = chunks.into_iter().flatten().collect();
                assert_eq!(flat.len(), 4);
            }
            _ => panic!("expected rows"),
        }

        let sql_grp = session
            .query_with_language(
                "SELECT COUNT(*) AS n FROM profiles GROUP BY age;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        match sql_grp {
            QueryOutput::Rows { chunks, total_rows } => {
                assert_eq!(total_rows, 3);
                let mut counts: Vec<i64> = chunks
                    .into_iter()
                    .flatten()
                    .map(|r| match r.get("n") {
                        Some(Value::Int(i)) => *i,
                        other => panic!("expected int count, got {other:?}"),
                    })
                    .collect();
                counts.sort();
                assert_eq!(counts, vec![1, 1, 2]);
            }
            _ => panic!("expected rows"),
        }

        // 3. Mixed VartaQL + SQL transaction atomicity & WAL persistence across reopen
        let mut tx = session.begin().await.unwrap();
        tx.query(
            r#"profiles.insert({"_id": "p5", "name": "Eko", "age": 25})"#,
            Params::new(),
        )
        .await
        .unwrap();
        tx.query_with_language(
            "UPDATE profiles SET age = 26 WHERE _id = 'p5';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // 4. LS17 ErrorCode parity across SQL & VartaQL frontends
        session
            .query_with_language(
                "CREATE TABLE strict_items (_id TEXT PRIMARY KEY, qty BIGINT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert_eq!(
            session
                .query_with_language(
                    "SELECT nonexistent FROM strict_items;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap_err()
                .code,
            ErrorCode::UnknownField
        );
        assert_eq!(
            session
                .query_with_language(
                    "SELECT _id FROM strict_items INNER JOIN strict_items ON strict_items._id = strict_items._id;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap_err()
                .code,
            ErrorCode::AmbiguousReference
        );
        assert_eq!(
            session
                .query_with_language(
                    "SELECT * FROM profiles WINDOW w AS (ORDER BY age);",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedFeature
        );
        assert_eq!(
            session
                .query_with_language(
                    "SELECT * FROM profiles; DROP TABLE profiles;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
    }

    // Reopen from disk and confirm identical state via SQL and VartaQL
    {
        let reopened = Engine::open(config).await.unwrap();
        reopened.bootstrap_owner("owner", &pass).unwrap();
        let session = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        let vql_p5 = session
            .query("profiles.get(\"p5\")", Params::new())
            .await
            .unwrap();
        let sql_p5 = session
            .query_with_language(
                "SELECT _id, name, age FROM profiles WHERE _id = 'p5';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        match (vql_p5, sql_p5) {
            (QueryOutput::Rows { chunks: vc, .. }, QueryOutput::Rows { chunks: sc, .. }) => {
                assert_eq!(vc[0][0].get("age"), Some(&Value::Int(26)));
                assert_eq!(sc[0][0].get("age"), Some(&Value::Int(26)));
            }
            _ => panic!("expected rows"),
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

fn extract_ids(out: QueryOutput) -> Vec<String> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks
            .into_iter()
            .flatten()
            .map(|r| match r.get("_id") {
                Some(Value::String(s)) => s.clone(),
                other => panic!("expected _id string, got {other:?}"),
            })
            .collect(),
        other => panic!("expected rows, got {other:?}"),
    }
}

#[tokio::test]
async fn t03_sqlc03_types_casts_case_coalesce_nullif_like_and_arithmetic() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("sqlc03-pass".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE invoices (_id TEXT PRIMARY KEY, code TEXT NOT NULL, amount DECIMAL(12, 2), note TEXT, due DATE);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    for sql in [
        "INSERT INTO invoices (_id, code, amount, note, due) VALUES ('i1', 'INV-001', DECIMAL '100.25', 'Alpha_10%', DATE '2026-12-01');",
        "INSERT INTO invoices (_id, code, amount, note, due) VALUES ('i2', 'INV-002', DECIMAL '50.75', NULL, DATE '2026-12-15');",
        "INSERT INTO invoices (_id, code, amount, note, due) VALUES ('i3', 'MEMO-9', DECIMAL '0.00', 'zero', TIMESTAMP '2026-12-20T00:00:00Z');",
    ] {
        sess.query_with_language(sql, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
    }

    // 1. Computed projections: DECIMAL arithmetic, COALESCE, NULLIF, CASE, CAST, ROUND, LOWER
    let out = sess
        .query_with_language(
            "SELECT _id, \
             amount + DECIMAL '10.00' AS with_fee, \
             COALESCE(note, 'N/A') AS safe_note, \
             NULLIF(code, 'MEMO-9') AS non_memo, \
             CASE WHEN amount >= DECIMAL '100.00' THEN 'high' ELSE 'low' END AS tier, \
             ROUND(amount, 1) AS rounded, \
             CAST(amount AS TEXT) AS amt_text \
             FROM invoices ORDER BY _id ASC;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match out {
        QueryOutput::Rows { chunks, .. } => {
            let rows: Vec<_> = chunks.into_iter().flatten().collect();
            assert_eq!(rows.len(), 3);
            assert_eq!(
                rows[0].get("with_fee"),
                Some(&Value::Decimal(
                    varta_types::Decimal::parse("110.25").unwrap()
                ))
            );
            assert_eq!(
                rows[0].get("tier"),
                Some(&Value::String("high".to_string()))
            );
            assert_eq!(
                rows[0].get("rounded"),
                Some(&Value::Decimal(
                    varta_types::Decimal::parse("100.2").unwrap()
                ))
            );
            assert_eq!(
                rows[0].get("amt_text"),
                Some(&Value::String("100.25".to_string()))
            );

            assert_eq!(
                rows[1].get("safe_note"),
                Some(&Value::String("N/A".to_string()))
            );
            assert_eq!(rows[1].get("tier"), Some(&Value::String("low".to_string())));

            assert_eq!(rows[2].get("non_memo"), Some(&Value::Null));
        }
        _ => panic!("expected rows"),
    }

    // 2. LIKE / ILIKE / ESCAPE, IS [NOT] DISTINCT FROM, BETWEEN, IN
    let like_res = sess
        .query_with_language(
            "SELECT _id FROM invoices WHERE note LIKE '%\\_10\\%%' ESCAPE '\\';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(extract_ids(like_res), vec!["i1"]);

    let ilike_res = sess
        .query_with_language(
            "SELECT _id FROM invoices WHERE code ILIKE 'inv-%' ORDER BY _id ASC;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(extract_ids(ilike_res), vec!["i1", "i2"]);

    let distinct_null = sess
        .query_with_language(
            "SELECT _id FROM invoices WHERE note IS NOT DISTINCT FROM NULL;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(extract_ids(distinct_null), vec!["i2"]);

    let between_in = sess
        .query_with_language(
            "SELECT _id FROM invoices WHERE due BETWEEN DATE '2026-12-01' AND DATE '2026-12-16' AND code IN ('INV-001', 'INV-002') ORDER BY _id ASC;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(extract_ids(between_in), vec!["i1", "i2"]);

    // 3. Negative: implicit mixed arithmetic (Int + Float) fails with TypeError (no silent coercion)
    let mix_err = sess
        .query_with_language(
            "SELECT 1 + 2.5 AS bad FROM invoices;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(mix_err.code, ErrorCode::TypeError);

    // 4. Negative: decimal overflow fails closed with NumericOverflow
    let ovf_err = sess
        .query_with_language(
            "SELECT DECIMAL '99999999999999999999999999999999999999' + DECIMAL '1' AS ovf FROM invoices;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(ovf_err.code, ErrorCode::NumericOverflow);
}

fn collect_rows(out: QueryOutput) -> Vec<std::collections::BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected rows, got {other:?}"),
    }
}

#[tokio::test]
async fn t04_sqlc04_s2_closure_setops_subqueries_ctes_joins_and_constraints() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("sqlc04-pass".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    // 1. Arbitrary PK, UNIQUE, CHECK, and FOREIGN KEY DDL + negative constraint tests
    sess.query_with_language(
        "CREATE TABLE depts (dept_id BIGINT PRIMARY KEY, code TEXT NOT NULL UNIQUE, budget BIGINT CHECK (budget >= 0));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE TABLE staff (emp_id BIGINT PRIMARY KEY, name TEXT NOT NULL, dept_id BIGINT REFERENCES depts(dept_id), salary BIGINT CHECK (salary >= 100));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    sess.query_with_language(
        "INSERT INTO depts (dept_id, code, budget) VALUES (10, 'ENG', 5000);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO depts (dept_id, code, budget) VALUES (20, 'FIN', 3000);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO depts (dept_id, code, budget) VALUES (30, 'HR', 1000);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Negative: UNIQUE violation on depts.code
    let uq_err = sess
        .query_with_language(
            "INSERT INTO depts (dept_id, code, budget) VALUES (40, 'ENG', 200);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        uq_err.code,
        ErrorCode::AlreadyExists | ErrorCode::Conflict | ErrorCode::InvalidQuery
    ));

    // Negative: CHECK violation on depts.budget < 0
    let chk_err = sess
        .query_with_language(
            "INSERT INTO depts (dept_id, code, budget) VALUES (40, 'OPS', -1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(chk_err.code, ErrorCode::InvalidQuery);

    // Negative: FOREIGN KEY violation on staff.dept_id
    let fk_err = sess
        .query_with_language(
            "INSERT INTO staff (emp_id, name, dept_id, salary) VALUES (1, 'Ayu', 999, 500);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(fk_err.code, ErrorCode::InvalidQuery);

    // Valid staff inserts (note: emp 4 has NULL salary for NULLS FIRST/LAST test)
    for q in [
        "INSERT INTO staff (emp_id, name, dept_id, salary) VALUES (1, 'Ayu', 10, 800);",
        "INSERT INTO staff (emp_id, name, dept_id, salary) VALUES (2, 'Budi', 10, 600);",
        "INSERT INTO staff (emp_id, name, dept_id, salary) VALUES (3, 'Citra', 20, 700);",
        "INSERT INTO staff (emp_id, name, dept_id, salary) VALUES (4, 'Dewi', 20, NULL);",
    ] {
        sess.query_with_language(q, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
    }

    // 2. HAVING + GROUP BY + Aggregate
    let having_res = sess
        .query_with_language(
            "SELECT dept_id, COUNT(*) AS cnt FROM staff GROUP BY dept_id HAVING COUNT(*) >= 2 ORDER BY dept_id ASC;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let having_rows = collect_rows(having_res);
    assert_eq!(having_rows.len(), 2);
    assert_eq!(having_rows[0].get("dept_id"), Some(&Value::Int(10)));
    assert_eq!(having_rows[1].get("dept_id"), Some(&Value::Int(20)));

    // 3. DISTINCT + ORDER BY ... NULLS FIRST / NULLS LAST + OFFSET
    let dist_res = sess
        .query_with_language(
            "SELECT DISTINCT dept_id FROM staff ORDER BY dept_id ASC;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let dist_rows = collect_rows(dist_res);
    assert_eq!(dist_rows.len(), 2);

    let nulls_first_res = sess
        .query_with_language(
            "SELECT name, salary FROM staff ORDER BY salary ASC NULLS FIRST LIMIT 2 OFFSET 0;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let nf_rows = collect_rows(nulls_first_res);
    assert_eq!(
        nf_rows[0].get("name"),
        Some(&Value::String("Dewi".to_string()))
    );

    let offset_res = sess
        .query_with_language(
            "SELECT name FROM staff ORDER BY emp_id ASC LIMIT 2 OFFSET 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let off_rows = collect_rows(offset_res);
    assert_eq!(off_rows.len(), 2);
    assert_eq!(
        off_rows[0].get("name"),
        Some(&Value::String("Budi".to_string()))
    );
    assert_eq!(
        off_rows[1].get("name"),
        Some(&Value::String("Citra".to_string()))
    );

    // 4. Set operations: UNION, UNION ALL, INTERSECT, EXCEPT
    let union_res = sess
        .query_with_language(
            "SELECT dept_id FROM staff UNION SELECT dept_id FROM depts;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(collect_rows(union_res).len(), 3);

    let union_all_res = sess
        .query_with_language(
            "SELECT dept_id FROM staff UNION ALL SELECT dept_id FROM depts;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(collect_rows(union_all_res).len(), 7);

    let inter_res = sess
        .query_with_language(
            "SELECT dept_id FROM depts INTERSECT SELECT dept_id FROM staff;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(collect_rows(inter_res).len(), 2);

    let except_res = sess
        .query_with_language(
            "SELECT dept_id FROM depts EXCEPT SELECT dept_id FROM staff;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let except_rows = collect_rows(except_res);
    assert_eq!(except_rows.len(), 1);
    assert_eq!(except_rows[0].get("dept_id"), Some(&Value::Int(30)));

    // 5. RIGHT JOIN, FULL OUTER JOIN, CROSS JOIN
    let right_res = sess
        .query_with_language(
            "SELECT s.name, d.code FROM staff s RIGHT JOIN depts d ON s.dept_id = d.dept_id;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let right_rows = collect_rows(right_res);
    assert_eq!(right_rows.len(), 5);
    assert!(right_rows
        .iter()
        .any(|r| r.get("code") == Some(&Value::String("HR".to_string()))
            && r.get("name") == Some(&Value::Null)));

    let full_res = sess
        .query_with_language(
            "SELECT s.name, d.code FROM staff s FULL OUTER JOIN depts d ON s.dept_id = d.dept_id;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(collect_rows(full_res).len(), 5);

    let cross_res = sess
        .query_with_language(
            "SELECT s.name, d.code FROM staff s CROSS JOIN depts d;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(collect_rows(cross_res).len(), 12);

    // 6. Scalar, IN, EXISTS, and correlated subqueries
    let scalar_sub = sess
        .query_with_language(
            "SELECT name FROM staff WHERE dept_id = (SELECT dept_id FROM depts WHERE code = 'ENG');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(collect_rows(scalar_sub).len(), 2);

    let in_sub = sess
        .query_with_language(
            "SELECT code FROM depts WHERE dept_id IN (SELECT dept_id FROM staff WHERE salary >= 700);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(collect_rows(in_sub).len(), 2);

    let corr_exists = sess
        .query_with_language(
            "SELECT d.code FROM depts d WHERE EXISTS (SELECT s.emp_id FROM staff s WHERE s.dept_id = d.dept_id);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(collect_rows(corr_exists).len(), 2);

    // 7. Nonrecursive WITH CTE + negative WITH RECURSIVE
    let cte_res = sess
        .query_with_language(
            "WITH high_paid AS (SELECT name, dept_id FROM staff WHERE salary >= 700) SELECT name FROM high_paid ORDER BY name ASC;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let cte_rows = collect_rows(cte_res);
    assert_eq!(cte_rows.len(), 2);
    assert_eq!(
        cte_rows[0].get("name"),
        Some(&Value::String("Ayu".to_string()))
    );
    assert_eq!(
        cte_rows[1].get("name"),
        Some(&Value::String("Citra".to_string()))
    );

    let rec_err = sess
        .query_with_language(
            "WITH RECURSIVE r AS (SELECT dept_id FROM depts) SELECT * FROM r;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(rec_err.code, ErrorCode::UnsupportedFeature);
}

#[tokio::test]
async fn t05_sqlc05_information_schema_and_sqlstate() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("sqlc05-pass".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();

    // Create parent + child tables with PK, UNIQUE, CHECK, and FK
    owner
        .query_with_language(
            "CREATE TABLE orgs (org_id BIGINT PRIMARY KEY, code TEXT NOT NULL UNIQUE);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE members (mem_id BIGINT PRIMARY KEY, email TEXT NOT NULL, org_id BIGINT REFERENCES orgs(org_id), secret_note TEXT, age BIGINT CHECK (age >= 18));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Mask `secret_note` via RowFieldPolicy and assign `orgs` to `tenant_b`
    let mut field_masks = std::collections::BTreeMap::new();
    field_masks.insert(
        "secret_note".to_string(),
        (
            std::collections::BTreeSet::new(),
            varta_security::MaskRule::Redact,
        ),
    );
    engine
        .set_row_field_policy(
            "members",
            varta_security::RowFieldPolicy {
                field_masks,
                ..Default::default()
            },
        )
        .unwrap();
    engine.set_collection_tenant("orgs", "tenant_b").unwrap();
    engine.set_collection_tenant("members", "tenant_a").unwrap();

    // Create a non-admin reader in `tenant_a` with Read on `members` only
    let reader_pass = SecretString::new("reader-pass".to_string());
    let mut grants = std::collections::BTreeMap::new();
    let mut perms = std::collections::BTreeSet::new();
    perms.insert(varta_security::Permission::Read);
    grants.insert("members".to_string(), perms);
    owner.create_user("reader_a", &reader_pass, grants).unwrap();
    engine
        .assign_user_tenant_and_roles("reader_a", "tenant_a", std::collections::BTreeSet::new())
        .unwrap();
    let reader = engine
        .authenticate(Credentials {
            username: "reader_a".to_string(),
            password: reader_pass,
        })
        .await
        .unwrap();

    // 1. Admin sees all tables, columns (including hidden), constraints, and SQL_FEATURES
    let adm_tables = collect_rows(
        owner
            .query_with_language(
                "SELECT table_name FROM INFORMATION_SCHEMA.TABLES ORDER BY table_name ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(adm_tables.len(), 2);

    let adm_fk = collect_rows(
        owner
            .query_with_language(
                "SELECT table_name, referenced_table_name, referenced_column_name FROM INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(adm_fk.len(), 1);
    assert_eq!(
        adm_fk[0].get("referenced_table_name"),
        Some(&Value::String("orgs".to_string()))
    );

    let sql_feat = collect_rows(
        owner
            .query_with_language(
                "SELECT feature_id, is_supported FROM INFORMATION_SCHEMA.SQL_FEATURES WHERE feature_id = 'VSQL-META-01';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(sql_feat.len(), 1);
    assert_eq!(
        sql_feat[0].get("is_supported"),
        Some(&Value::String("YES".to_string()))
    );

    // 2. Non-admin `reader_a` sees ONLY `members` (not `orgs` in tenant_b), and `secret_note` is omitted!
    let r_tables = collect_rows(
        reader
            .query_with_language(
                "SELECT table_name FROM INFORMATION_SCHEMA.TABLES;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(r_tables.len(), 1);
    assert_eq!(
        r_tables[0].get("table_name"),
        Some(&Value::String("members".to_string()))
    );

    let r_cols = collect_rows(
        reader
            .query_with_language(
                "SELECT column_name FROM INFORMATION_SCHEMA.COLUMNS WHERE table_name = 'members' ORDER BY ordinal_position ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert!(!r_cols
        .iter()
        .any(|c| c.get("column_name") == Some(&Value::String("secret_note".to_string()))));
    assert!(r_cols
        .iter()
        .any(|c| c.get("column_name") == Some(&Value::String("email".to_string()))));

    // Check SCHEMATA, TABLE_CONSTRAINTS, KEY_COLUMN_USAGE, TABLE_PRIVILEGES
    for view_sql in [
        "SELECT schema_name FROM INFORMATION_SCHEMA.SCHEMATA ORDER BY schema_name ASC;",
        "SELECT constraint_type FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS;",
        "SELECT column_name FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE;",
        "SELECT privilege_type FROM INFORMATION_SCHEMA.TABLE_PRIVILEGES;",
    ] {
        let rows = collect_rows(
            reader
                .query_with_language(view_sql, Params::new(), QueryLanguage::Sql)
                .await
                .unwrap(),
        );
        assert!(!rows.is_empty());
    }

    // 3. Unsupported INFORMATION_SCHEMA view fails closed with 0A000
    let bad_view = owner
        .query_with_language(
            "SELECT * FROM INFORMATION_SCHEMA.NONEXISTENT;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_view.code, ErrorCode::UnsupportedFeature);
    assert_eq!(bad_view.sqlstate(), "0A000");

    // 4. SQLSTATE diagnostic mapping verification
    assert_eq!(ErrorCode::InvalidQuery.sqlstate(), "42000");
    assert_eq!(ErrorCode::TypeError.sqlstate(), "42804");
    assert_eq!(ErrorCode::UnknownField.sqlstate(), "42703");
    assert_eq!(ErrorCode::AlreadyExists.sqlstate(), "23505");
    assert_eq!(ErrorCode::Forbidden.sqlstate(), "42501");
    assert_eq!(ErrorCode::NotFound.sqlstate(), "42P01");
}

#[tokio::test]
async fn od34_derived_tables_composite_fk_and_general_check() {
    let dir = temp_dir("od34_sql");
    let key = EncryptionKey::generate();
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
    let engine = std::sync::Arc::new(Engine::open(cfg.clone()).await.unwrap());
    let pass = SecretString::new("OwnerPass!1".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();

    // 1. Composite Primary Key + Composite Foreign Key + General multi-column CHECK
    owner
        .query_with_language(
            "CREATE TABLE tenants (org_id TEXT, dept_id TEXT, name TEXT, PRIMARY KEY (org_id, dept_id));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    owner
        .query_with_language(
            "CREATE TABLE budgets (
                id TEXT PRIMARY KEY,
                org_id TEXT,
                dept_id TEXT,
                allocated INT,
                spent INT,
                status TEXT,
                secret_note TEXT,
                FOREIGN KEY (org_id, dept_id) REFERENCES tenants(org_id, dept_id),
                CHECK (allocated >= spent AND status IN ('open', 'paid'))
            );",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Insert parent composite keys
    owner
        .query_with_language(
            "INSERT INTO tenants (org_id, dept_id, name) VALUES ('acme', 'eng', 'Engineering');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO tenants (org_id, dept_id, name) VALUES ('acme', 'fin', 'Finance');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Valid child insert
    owner
        .query_with_language(
            "INSERT INTO budgets (id, org_id, dept_id, allocated, spent, status, secret_note) VALUES ('b1', 'acme', 'eng', 1000, 400, 'open', 'confidential-1');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO budgets (id, org_id, dept_id, allocated, spent, status, secret_note) VALUES ('b2', 'acme', 'fin', 500, 500, 'paid', 'confidential-2');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Negative: Composite FK violation (org_id exists, dept_id exists in another org, tuple does not)
    let bad_fk = owner
        .query_with_language(
            "INSERT INTO budgets (id, org_id, dept_id, allocated, spent, status) VALUES ('b_bad', 'acme', 'hr', 100, 0, 'open');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        bad_fk.code,
        ErrorCode::InvalidQuery | ErrorCode::ConstraintViolation
    ));

    // Negative: Delete parent referenced by composite FK fails
    let bad_del = owner
        .query_with_language(
            "DELETE FROM tenants WHERE org_id = 'acme' AND dept_id = 'eng';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_del.code, ErrorCode::ConstraintViolation);
    assert_eq!(bad_del.sqlstate(), "23000");

    // Negative: General CHECK violation on INSERT (allocated < spent)
    let bad_chk_ins = owner
        .query_with_language(
            "INSERT INTO budgets (id, org_id, dept_id, allocated, spent, status) VALUES ('b_chk', 'acme', 'eng', 100, 200, 'open');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_chk_ins.code, ErrorCode::ConstraintViolation);
    assert_eq!(bad_chk_ins.sqlstate(), "23000");

    // Negative: General CHECK violation on UPDATE (status not in ('open', 'paid'))
    let bad_chk_upd = owner
        .query_with_language(
            "UPDATE budgets SET status = 'cancelled' WHERE id = 'b1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_chk_upd.code, ErrorCode::ConstraintViolation);
    assert_eq!(bad_chk_upd.sqlstate(), "23000");

    // Negative: General CHECK violation on UPDATE (allocated < spent across two columns)
    let bad_chk_upd2 = owner
        .query_with_language(
            "UPDATE budgets SET spent = 1500 WHERE id = 'b1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_chk_upd2.code, ErrorCode::ConstraintViolation);

    // Positive: 3VL SQL CHECK with NULL passes (UNKNOWN does not violate CHECK)
    owner
        .query_with_language(
            "INSERT INTO budgets (id, org_id, dept_id, allocated, spent, status) VALUES ('b3', 'acme', 'eng', NULL, 10, 'open');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // 2. INFORMATION_SCHEMA reflects composite FK and CHECK
    let info_fk = collect_rows(
        owner
            .query_with_language(
                "SELECT constraint_name, column_name, ordinal_position FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE WHERE table_name = 'budgets' ORDER BY constraint_name ASC, ordinal_position ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert!(info_fk
        .iter()
        .any(|r| r.get("column_name") == Some(&Value::String("dept_id".to_string()))));

    let info_chk = collect_rows(
        owner
            .query_with_language(
                "SELECT constraint_type FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS WHERE table_name = 'budgets';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert!(info_chk
        .iter()
        .any(|r| r.get("constraint_type") == Some(&Value::String("CHECK".to_string()))));

    // 3. Derived tables: FROM (SELECT ...) with alias, outer WHERE, ORDER BY
    let derived = collect_rows(
        owner
            .query_with_language(
                "SELECT d.id, d.remaining FROM (SELECT id, allocated - spent AS remaining, status FROM budgets WHERE allocated IS NOT NULL) AS d WHERE d.status = 'open' ORDER BY d.id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(derived.len(), 1);
    assert_eq!(derived[0].get("id"), Some(&Value::String("b1".to_string())));
    assert_eq!(derived[0].get("remaining"), Some(&Value::Int(600)));

    // 4. OD-35 Security regression: derived table over masked field fails closed for non-admin
    let mut field_masks = std::collections::BTreeMap::new();
    field_masks.insert(
        "secret_note".to_string(),
        (
            std::collections::BTreeSet::new(),
            varta_security::MaskRule::Redact,
        ),
    );
    engine
        .set_row_field_policy(
            "budgets",
            varta_security::RowFieldPolicy {
                field_masks,
                ..Default::default()
            },
        )
        .unwrap();

    let reader_pass = SecretString::new("reader-pass".to_string());
    let mut grants = std::collections::BTreeMap::new();
    let mut perms = std::collections::BTreeSet::new();
    perms.insert(varta_security::Permission::Read);
    grants.insert("budgets".to_string(), perms);
    owner
        .create_user("reader_od34", &reader_pass, grants)
        .unwrap();
    let reader = engine
        .authenticate(Credentials {
            username: "reader_od34".to_string(),
            password: reader_pass,
        })
        .await
        .unwrap();

    let masked_derived_err = reader
        .query_with_language(
            "SELECT x.id FROM (SELECT id, secret_note FROM budgets) AS x WHERE x.secret_note = 'confidential-1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(masked_derived_err.code, ErrorCode::Forbidden);
    assert_eq!(masked_derived_err.sqlstate(), "42501");

    let forbidden_tbl_derived = reader
        .query_with_language(
            "SELECT t.org_id FROM (SELECT org_id FROM tenants) AS t;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(forbidden_tbl_derived.code, ErrorCode::Forbidden);

    // 5. Persistence across restart: CHECK expression and composite FK survive reopen
    drop(reader);
    drop(owner);
    drop(engine);

    let engine2 = std::sync::Arc::new(Engine::open(cfg).await.unwrap());
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let owner2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: SecretString::new("OwnerPass!1".to_string()),
        })
        .await
        .unwrap();

    let persisted_chk = owner2
        .query_with_language(
            "INSERT INTO budgets (id, org_id, dept_id, allocated, spent, status) VALUES ('b_restart_bad', 'acme', 'eng', 10, 50, 'open');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(persisted_chk.code, ErrorCode::ConstraintViolation);

    let persisted_fk = owner2
        .query_with_language(
            "INSERT INTO budgets (id, org_id, dept_id, allocated, spent, status) VALUES ('b_restart_fk', 'acme', 'unknown', 50, 10, 'open');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        persisted_fk.code,
        ErrorCode::InvalidQuery | ErrorCode::ConstraintViolation
    ));
}
