#![cfg(feature = "experimental_sql")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, deprecated)]

use varta_engine_adapter::experimental_sql::execute_experimental_sql;
use varta_engine_adapter::{
    AdapterQueryResult, Credentials, EncryptionKey, ExperimentalEngineAdapter, Params, SecretString,
};

#[tokio::test]
async fn wave5_od_w5_02_experimental_advanced_sql_execution() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = ExperimentalEngineAdapter::open_on_disk(
        dir.path().to_path_buf(),
        EncryptionKey::from_bytes([0x66u8; 32]),
    )
    .await
    .unwrap();
    let pass = SecretString::new("adv-sql-pass".to_string());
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
        "CREATE TABLE w5_items (id INT PRIMARY KEY, grp TEXT, val INT);",
        Params::default(),
    )
    .await
    .unwrap();
    sess.execute_sql(
        "INSERT INTO w5_items (id, grp, val) VALUES (1, 'A', 10);",
        Params::default(),
    )
    .await
    .unwrap();

    // 1. SAVEPOINT + RELEASE SAVEPOINT
    assert!(matches!(
        execute_experimental_sql(&mut sess, &mut sp, "SAVEPOINT sp1;")
            .await
            .unwrap(),
        AdapterQueryResult::Mutated { affected: 0 }
    ));
    assert!(matches!(
        execute_experimental_sql(&mut sess, &mut sp, "RELEASE SAVEPOINT sp1;")
            .await
            .unwrap(),
        AdapterQueryResult::Mutated { affected: 0 }
    ));

    // 2. ON CONFLICT DO NOTHING (duplicate key id=1 does not fail)
    let dup = execute_experimental_sql(
        &mut sess,
        &mut sp,
        "INSERT INTO w5_items (id, grp, val) VALUES (1, 'A', 99) ON CONFLICT DO NOTHING;",
    )
    .await
    .unwrap();
    assert!(matches!(dup, AdapterQueryResult::Mutated { affected: 0 }));

    // 3. WITH <cte> AS (...)
    let cte = execute_experimental_sql(
        &mut sess,
        &mut sp,
        "WITH top_items AS (SELECT id, grp, val FROM w5_items WHERE val >= 10) SELECT id, grp FROM top_items;",
    )
    .await
    .unwrap();
    assert!(matches!(
        cte,
        AdapterQueryResult::Rows { total_rows: 1, .. }
    ));

    // 4. INFORMATION_SCHEMA.TABLES
    let info = execute_experimental_sql(
        &mut sess,
        &mut sp,
        "SELECT table_schema, table_name FROM INFORMATION_SCHEMA.TABLES;",
    )
    .await
    .unwrap();
    match info {
        AdapterQueryResult::Rows { rows, .. } => {
            assert!(rows.iter().any(|r| {
                r.get("table_name")
                    .is_some_and(|v| format!("{v:?}").contains("w5_items"))
            }));
        }
        other => panic!("expected Rows, got {other:?}"),
    }
}
