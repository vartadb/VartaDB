#![cfg(feature = "experimental_sql")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, deprecated)]

use std::process::Command;
use varta_engine_adapter::experimental_sql::execute_experimental_sql;
use varta_engine_adapter::{
    AdapterQueryResult, Credentials, EncryptionKey, ExperimentalEngineAdapter, Params,
    SecretString, Value,
};

#[tokio::test]
async fn wave6_advanced_sql_nested_savepoint_upsert_info_schema_and_in_subquery() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = ExperimentalEngineAdapter::open_on_disk(
        dir.path().to_path_buf(),
        EncryptionKey::from_bytes([0x67u8; 32]),
    )
    .await
    .unwrap();
    let pass = SecretString::new("adv-w6-pass".to_string());
    adapter.bootstrap_owner("admin", &pass).unwrap();
    let mut sess = adapter
        .open_session(
            Credentials {
                username: "admin".to_string(),
                password: pass,
            },
            None,
            None,
        )
        .await
        .unwrap();

    let mut sp = Vec::new();
    sess.execute_sql(
        "CREATE TABLE w6_accounts (id INT PRIMARY KEY, owner TEXT, balance INT);",
        Params::default(),
    )
    .await
    .unwrap();
    sess.execute_sql(
        "CREATE TABLE w6_vip (account_id INT PRIMARY KEY, tier TEXT);",
        Params::default(),
    )
    .await
    .unwrap();
    sess.execute_sql(
        "INSERT INTO w6_vip (account_id, tier) VALUES (1, 'gold');",
        Params::default(),
    )
    .await
    .unwrap();

    // 1. Nested SAVEPOINT + ROLLBACK TO inner + RELEASE outer
    sess.begin(None).unwrap();
    execute_experimental_sql(&mut sess, &mut sp, "SAVEPOINT sp1;")
        .await
        .unwrap();
    execute_experimental_sql(
        &mut sess,
        &mut sp,
        "INSERT INTO w6_accounts (id, owner, balance) VALUES (1, 'alice', 100);",
    )
    .await
    .unwrap();
    execute_experimental_sql(&mut sess, &mut sp, "SAVEPOINT sp2;")
        .await
        .unwrap();
    execute_experimental_sql(
        &mut sess,
        &mut sp,
        "INSERT INTO w6_accounts (id, owner, balance) VALUES (2, 'bob', 200);",
    )
    .await
    .unwrap();
    execute_experimental_sql(&mut sess, &mut sp, "ROLLBACK TO SAVEPOINT sp2;")
        .await
        .unwrap();
    execute_experimental_sql(&mut sess, &mut sp, "RELEASE SAVEPOINT sp1;")
        .await
        .unwrap();
    sess.commit().await.unwrap();

    // Only id=1 ('alice', 100) should remain
    let after_sp = sess
        .execute_sql(
            "SELECT id, owner, balance FROM w6_accounts ORDER BY id ASC;",
            Params::default(),
        )
        .await
        .unwrap();
    match &after_sp {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get("owner"), Some(&Value::String("alice".into())));
            assert_eq!(rows[0].get("balance"), Some(&Value::Int(100)));
        }
        other => panic!("expected Rows, got {other:?}"),
    }

    // 2. ON CONFLICT (id) DO UPDATE SET ...
    execute_experimental_sql(
        &mut sess,
        &mut sp,
        "INSERT INTO w6_accounts (id, owner, balance) VALUES (1, 'alice', 550) ON CONFLICT (id) DO UPDATE SET balance = EXCLUDED.balance;",
    )
    .await
    .unwrap();
    execute_experimental_sql(
        &mut sess,
        &mut sp,
        "INSERT INTO w6_accounts (id, owner, balance) VALUES (3, 'carol', 300) ON CONFLICT (id) DO UPDATE SET balance = EXCLUDED.balance;",
    )
    .await
    .unwrap();

    let after_upsert = sess
        .execute_sql(
            "SELECT id, owner, balance FROM w6_accounts ORDER BY id ASC;",
            Params::default(),
        )
        .await
        .unwrap();
    let varta_upsert_csv: Vec<String> = match after_upsert {
        AdapterQueryResult::Rows { rows, .. } => rows
            .iter()
            .map(|r| {
                format!(
                    "{},{},{}",
                    match &r["id"] {
                        Value::Int(i) => i.to_string(),
                        v => format!("{v:?}"),
                    },
                    match &r["owner"] {
                        Value::String(s) => s.clone(),
                        v => format!("{v:?}"),
                    },
                    match &r["balance"] {
                        Value::Int(i) => i.to_string(),
                        v => format!("{v:?}"),
                    }
                )
            })
            .collect(),
        other => panic!("expected Rows, got {other:?}"),
    };
    assert_eq!(varta_upsert_csv, vec!["1,alice,550", "3,carol,300"]);

    // 3. IN (SELECT ...) and NOT IN (SELECT ...) subqueries
    let in_res = execute_experimental_sql(
        &mut sess,
        &mut sp,
        "SELECT id, owner FROM w6_accounts WHERE id IN (SELECT account_id FROM w6_vip WHERE tier = 'gold') ORDER BY id ASC;",
    )
    .await
    .unwrap();
    match in_res {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get("id"), Some(&Value::Int(1)));
        }
        other => panic!("expected Rows, got {other:?}"),
    }

    let empty_in_res = execute_experimental_sql(
        &mut sess,
        &mut sp,
        "SELECT id FROM w6_accounts WHERE id IN (SELECT account_id FROM w6_vip WHERE tier = 'platinum');",
    )
    .await
    .unwrap();
    assert!(matches!(
        empty_in_res,
        AdapterQueryResult::Rows { total_rows: 0, .. }
    ));

    // 4. INFORMATION_SCHEMA.COLUMNS
    let cols_res = execute_experimental_sql(
        &mut sess,
        &mut sp,
        "SELECT table_name, column_name, data_type FROM INFORMATION_SCHEMA.COLUMNS WHERE table_name = 'w6_accounts';",
    )
    .await
    .unwrap();
    match cols_res {
        AdapterQueryResult::Rows { rows, .. } => {
            let names: Vec<String> = rows
                .iter()
                .filter_map(|r| match r.get("column_name") {
                    Some(Value::String(s)) => Some(s.clone()),
                    _ => None,
                })
                .collect();
            assert!(names.contains(&"_id".to_string()));
            assert!(names.contains(&"owner".to_string()));
            assert!(names.contains(&"balance".to_string()));
        }
        other => panic!("expected Rows, got {other:?}"),
    }

    // 5. Differential check against sqlite3 CLI (when installed)
    if Command::new("sqlite3").arg("--version").output().is_ok() {
        let sqlite_db = dir.path().join("w6_ref.sqlite");
        let sql_script = "\
            CREATE TABLE w6_accounts (id INT PRIMARY KEY, owner TEXT, balance INT);\n\
            CREATE TABLE w6_vip (account_id INT PRIMARY KEY, tier TEXT);\n\
            INSERT INTO w6_vip (account_id, tier) VALUES (1, 'gold');\n\
            BEGIN;\n\
            SAVEPOINT sp1;\n\
            INSERT INTO w6_accounts (id, owner, balance) VALUES (1, 'alice', 100);\n\
            SAVEPOINT sp2;\n\
            INSERT INTO w6_accounts (id, owner, balance) VALUES (2, 'bob', 200);\n\
            ROLLBACK TO SAVEPOINT sp2;\n\
            RELEASE SAVEPOINT sp1;\n\
            COMMIT;\n\
            INSERT INTO w6_accounts (id, owner, balance) VALUES (1, 'alice', 550) ON CONFLICT(id) DO UPDATE SET balance = excluded.balance;\n\
            INSERT INTO w6_accounts (id, owner, balance) VALUES (3, 'carol', 300) ON CONFLICT(id) DO UPDATE SET balance = excluded.balance;\n\
            SELECT id, owner, balance FROM w6_accounts ORDER BY id ASC;\n";
        let out = Command::new("sqlite3")
            .arg(&sqlite_db)
            .arg("-csv")
            .arg(sql_script)
            .output()
            .unwrap();
        assert!(out.status.success());
        let sqlite_rows: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(sqlite_rows, varta_upsert_csv);
    }
}

#[tokio::test]
async fn wave6_advanced_sql_negative_savepoint_and_rbac_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = ExperimentalEngineAdapter::open_on_disk(
        dir.path().to_path_buf(),
        EncryptionKey::from_bytes([0x68u8; 32]),
    )
    .await
    .unwrap();
    let admin_pass = SecretString::new("admin-w6".to_string());
    adapter.bootstrap_owner("admin", &admin_pass).unwrap();
    let mut admin_sess = adapter
        .open_session(
            Credentials {
                username: "admin".to_string(),
                password: admin_pass,
            },
            None,
            None,
        )
        .await
        .unwrap();

    admin_sess
        .execute_sql(
            "CREATE TABLE w6_secret (id INT PRIMARY KEY, secret TEXT);",
            Params::default(),
        )
        .await
        .unwrap();
    admin_sess
        .execute_sql(
            "INSERT INTO w6_secret (id, secret) VALUES (1, 'classified');",
            Params::default(),
        )
        .await
        .unwrap();

    // Create a non-admin reader user with no permissions on w6_secret
    let reader_pass = SecretString::new("reader-w6".to_string());
    admin_sess
        .create_user("reader", &reader_pass, std::collections::BTreeMap::new())
        .unwrap();
    let mut reader_sess = adapter
        .open_session(
            Credentials {
                username: "reader".to_string(),
                password: reader_pass,
            },
            None,
            None,
        )
        .await
        .unwrap();

    let mut sp = Vec::new();
    // Negative: empty or unknown savepoints must error
    assert!(
        execute_experimental_sql(&mut reader_sess, &mut sp, "SAVEPOINT ;")
            .await
            .is_err()
    );
    assert!(
        execute_experimental_sql(&mut reader_sess, &mut sp, "ROLLBACK TO SAVEPOINT missing;")
            .await
            .is_err()
    );
    assert!(
        execute_experimental_sql(&mut reader_sess, &mut sp, "RELEASE SAVEPOINT missing;")
            .await
            .is_err()
    );

    // Authorization: reader must not see w6_secret in INFORMATION_SCHEMA.COLUMNS
    let cols_res = execute_experimental_sql(
        &mut reader_sess,
        &mut sp,
        "SELECT table_name, column_name FROM INFORMATION_SCHEMA.COLUMNS;",
    )
    .await
    .unwrap();
    match cols_res {
        AdapterQueryResult::Rows { rows, .. } => {
            assert!(!rows
                .iter()
                .any(|r| { r.get("table_name") == Some(&Value::String("w6_secret".to_string())) }));
        }
        other => panic!("expected Rows, got {other:?}"),
    }

    // Authorization: reader cannot ON CONFLICT DO UPDATE into w6_secret
    let upsert_err = execute_experimental_sql(
        &mut reader_sess,
        &mut sp,
        "INSERT INTO w6_secret (id, secret) VALUES (1, 'hacked') ON CONFLICT (id) DO UPDATE SET secret = EXCLUDED.secret;",
    )
    .await;
    assert!(upsert_err.is_err());
}
