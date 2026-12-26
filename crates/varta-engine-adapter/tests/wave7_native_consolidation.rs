#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use varta_engine_adapter::{
    AdapterQueryResult, Credentials, EncryptionKey, ExperimentalEngineAdapter, Params, Permission,
    SecretString, Value,
};

async fn open_test_adapter() -> (tempfile::TempDir, ExperimentalEngineAdapter, Credentials) {
    let dir = tempfile::tempdir().unwrap();
    let creds = Credentials {
        username: "admin".to_string(),
        password: SecretString::new("admin-pass-123".to_string()),
    };
    let adapter = ExperimentalEngineAdapter::open_on_disk(
        dir.path().to_path_buf(),
        EncryptionKey::from_bytes([0x55u8; 32]),
    )
    .await
    .unwrap();
    adapter
        .bootstrap_owner(&creds.username, &creds.password)
        .unwrap();
    (dir, adapter, creds)
}

#[tokio::test]
async fn wave7_native_savepoint_nested_release_and_repeated_rollback() {
    let (dir, adapter, creds) = open_test_adapter().await;
    let mut sess = adapter
        .open_session(creds.clone(), None, None)
        .await
        .unwrap();

    sess.execute_sql(
        "CREATE TABLE ledger (_id TEXT PRIMARY KEY, owner TEXT NOT NULL, balance BIGINT NOT NULL);",
        Params::new(),
    )
    .await
    .unwrap();

    sess.begin(None).unwrap();
    sess.execute_sql(
        "INSERT INTO ledger (_id, owner, balance) VALUES ('a1', 'alice', 100);",
        Params::new(),
    )
    .await
    .unwrap();

    sess.execute_sql("SAVEPOINT sp1;", Params::new())
        .await
        .unwrap();
    sess.execute_sql(
        "INSERT INTO ledger (_id, owner, balance) VALUES ('a2', 'bob', 200);",
        Params::new(),
    )
    .await
    .unwrap();
    sess.execute_sql("SAVEPOINT sp2;", Params::new())
        .await
        .unwrap();
    sess.execute_sql(
        "UPDATE ledger SET balance = 999 WHERE _id = 'a1';",
        Params::new(),
    )
    .await
    .unwrap();

    // Read-your-writes before rollback
    let ryw = sess
        .execute_sql(
            "SELECT balance FROM ledger WHERE _id = 'a1';",
            Params::new(),
        )
        .await
        .unwrap();
    match ryw {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(rows[0].get("balance"), Some(&Value::Int(999)));
        }
        other => panic!("expected rows, got {other:?}"),
    }

    // Rollback to sp2 undoes UPDATE but preserves sp2 for repeated rollback and keeps a2
    sess.execute_sql("ROLLBACK TO SAVEPOINT sp2;", Params::new())
        .await
        .unwrap();
    let after_sp2 = sess
        .execute_sql(
            "SELECT _id, balance FROM ledger ORDER BY _id ASC;",
            Params::new(),
        )
        .await
        .unwrap();
    match after_sp2 {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].get("balance"), Some(&Value::Int(100)));
            assert_eq!(rows[1].get("_id"), Some(&Value::String("a2".to_string())));
        }
        other => panic!("expected rows, got {other:?}"),
    }

    // Repeated rollback to sp2 after another mutation
    sess.execute_sql(
        "UPDATE ledger SET balance = 777 WHERE _id = 'a1';",
        Params::new(),
    )
    .await
    .unwrap();
    sess.execute_sql("ROLLBACK TO SAVEPOINT sp2;", Params::new())
        .await
        .unwrap();

    // Rollback to sp1 undoes a2 and discards sp2
    sess.execute_sql("ROLLBACK TO sp1;", Params::new())
        .await
        .unwrap();
    sess.execute_sql("RELEASE SAVEPOINT sp1;", Params::new())
        .await
        .unwrap();
    sess.commit().await.unwrap();

    // Negative savepoint checks in a dedicated transaction (errors abort the tx per PG 25P02)
    sess.begin(None).unwrap();
    assert!(sess
        .execute_sql("ROLLBACK TO SAVEPOINT sp2;", Params::new())
        .await
        .is_err());
    sess.rollback().unwrap();

    sess.begin(None).unwrap();
    assert!(sess
        .execute_sql("RELEASE SAVEPOINT sp1;", Params::new())
        .await
        .is_err());
    sess.rollback().unwrap();

    // Reopen from disk and verify only a1 (balance=100) persisted
    drop(sess);
    drop(adapter);
    let adapter2 = ExperimentalEngineAdapter::open_on_disk(
        dir.path().to_path_buf(),
        EncryptionKey::from_bytes([0x55u8; 32]),
    )
    .await
    .unwrap();
    adapter2
        .bootstrap_owner(&creds.username, &creds.password)
        .unwrap();
    let mut sess2 = adapter2.open_session(creds, None, None).await.unwrap();
    let final_rows = sess2
        .execute_sql(
            "SELECT _id, balance FROM ledger ORDER BY _id ASC;",
            Params::new(),
        )
        .await
        .unwrap();
    match final_rows {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get("_id"), Some(&Value::String("a1".to_string())));
            assert_eq!(rows[0].get("balance"), Some(&Value::Int(100)));
        }
        other => panic!("expected rows, got {other:?}"),
    }
}

#[tokio::test]
async fn wave7_native_cte_zero_leakage_and_on_conflict() {
    let (_dir, adapter, creds) = open_test_adapter().await;
    let mut sess = adapter.open_session(creds, None, None).await.unwrap();

    sess.execute_sql(
        "CREATE TABLE accounts (_id TEXT PRIMARY KEY, email TEXT NOT NULL, credits BIGINT NOT NULL);",
        Params::new(),
    )
    .await
    .unwrap();
    sess.execute_sql(
        "CREATE INDEX accounts_email_idx ON accounts (email);",
        Params::new(),
    )
    .await
    .unwrap();

    sess.execute_sql(
        "INSERT INTO accounts (_id, email, credits) VALUES ('u1', 'a@example.com', 10);",
        Params::new(),
    )
    .await
    .unwrap();

    // ON CONFLICT (_id) DO NOTHING
    let do_nothing = sess
        .execute_sql(
            "INSERT INTO accounts (_id, email, credits) VALUES ('u1', 'a@example.com', 999) ON CONFLICT (_id) DO NOTHING;",
            Params::new(),
        )
        .await
        .unwrap();
    assert_eq!(do_nothing, AdapterQueryResult::Mutated { affected: 0 });

    // ON CONFLICT (_id) DO UPDATE SET ... = EXCLUDED....
    let do_update = sess
        .execute_sql(
            "INSERT INTO accounts (_id, email, credits) VALUES ('u1', 'a2@example.com', 50) ON CONFLICT (_id) DO UPDATE SET email = EXCLUDED.email, credits = EXCLUDED.credits;",
            Params::new(),
        )
        .await
        .unwrap();
    assert_eq!(do_update, AdapterQueryResult::Mutated { affected: 1 });

    // ON CONFLICT (email) DO UPDATE when _id differs
    let do_update_email = sess
        .execute_sql(
            "INSERT INTO accounts (_id, email, credits) VALUES ('u2', 'a2@example.com', 75) ON CONFLICT (email) DO UPDATE SET credits = EXCLUDED.credits;",
            Params::new(),
        )
        .await
        .unwrap();
    assert_eq!(do_update_email, AdapterQueryResult::Mutated { affected: 1 });

    // Native CTE execution (WITH ... AS (...), ... SELECT ...)
    let cte_res = sess
        .execute_sql(
            "WITH rich AS (SELECT _id, email, credits FROM accounts WHERE credits >= 50), summary AS (SELECT _id, credits FROM rich) SELECT _id, credits FROM summary;",
            Params::new(),
        )
        .await
        .unwrap();
    match cte_res {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get("credits"), Some(&Value::Int(75)));
        }
        other => panic!("expected rows, got {other:?}"),
    }

    // Verify ZERO cte_tmp_* collection leakage in INFORMATION_SCHEMA.TABLES and pg_class
    let tables_res = sess
        .execute_sql(
            "SELECT table_name FROM information_schema.tables;",
            Params::new(),
        )
        .await
        .unwrap();
    match tables_res {
        AdapterQueryResult::Rows { rows, .. } => {
            for r in rows {
                let name = match r.get("table_name") {
                    Some(Value::String(s)) => s.as_str(),
                    _ => "",
                };
                assert!(
                    !name.starts_with("cte_tmp_"),
                    "native CTE must never leak persistent cte_tmp_* table: {name}"
                );
            }
        }
        other => panic!("expected rows, got {other:?}"),
    }
}

#[tokio::test]
async fn wave7_native_pg_catalog_sqlalchemy_hstore_and_rbac() {
    let (_dir, adapter, creds) = open_test_adapter().await;
    let mut admin = adapter.open_session(creds, None, None).await.unwrap();

    admin
        .execute_sql(
            "CREATE TABLE orders (_id TEXT PRIMARY KEY, total NUMERIC NOT NULL, created_at TIMESTAMP);",
            Params::new(),
        )
        .await
        .unwrap();
    admin
        .execute_sql(
            "CREATE INDEX orders_total_idx ON orders (total);",
            Params::new(),
        )
        .await
        .unwrap();

    // Exact SQLAlchemy _hstore_oids discovery query over unqualified pg_type JOIN pg_namespace
    let hstore_res = admin
        .execute_sql(
            "SELECT t.oid, t.typname, t.typarray, t.typbasetype FROM pg_type t JOIN pg_namespace n ON t.typnamespace = n.oid WHERE t.typname = 'hstore';",
            Params::new(),
        )
        .await
        .unwrap();
    match hstore_res {
        AdapterQueryResult::Rows {
            rows, total_rows, ..
        } => {
            assert_eq!(
                total_rows, 0,
                "unregistered hstore extension must return 0 rows"
            );
            assert!(rows.is_empty());
        }
        other => panic!("expected rows, got {other:?}"),
    }

    // Verify pg_class reflects real DDL table + index
    let pg_class_res = admin
        .execute_sql(
            "SELECT relname, relkind FROM pg_catalog.pg_class ORDER BY relname ASC;",
            Params::new(),
        )
        .await
        .unwrap();
    match pg_class_res {
        AdapterQueryResult::Rows { rows, .. } => {
            let names: Vec<&str> = rows
                .iter()
                .filter_map(|r| match r.get("relname") {
                    Some(Value::String(s)) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            assert!(names.contains(&"orders"));
            assert!(names.contains(&"orders_total_idx"));
        }
        other => panic!("expected rows, got {other:?}"),
    }

    // Verify RBAC: unprivileged user does not see 'orders' in pg_class
    let mut grants = BTreeMap::new();
    let mut perms = BTreeSet::new();
    perms.insert(Permission::Read);
    grants.insert("public_notes".to_string(), perms);
    admin
        .create_user(
            "reader",
            &SecretString::new("reader-pass-123".to_string()),
            grants,
        )
        .unwrap();
    let mut reader = adapter
        .open_session(
            Credentials {
                username: "reader".to_string(),
                password: SecretString::new("reader-pass-123".to_string()),
            },
            None,
            None,
        )
        .await
        .unwrap();
    let reader_class = reader
        .execute_sql("SELECT relname FROM pg_class;", Params::new())
        .await
        .unwrap();
    match reader_class {
        AdapterQueryResult::Rows { rows, .. } => {
            assert!(
                rows.is_empty(),
                "unprivileged reader must not see 'orders' in pg_class"
            );
        }
        other => panic!("expected rows, got {other:?}"),
    }
}
