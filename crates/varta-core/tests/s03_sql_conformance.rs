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

    let _ = fs::remove_dir_all(&dir);
}
