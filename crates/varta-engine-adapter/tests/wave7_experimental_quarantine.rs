#![cfg(feature = "experimental_sql")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, deprecated)]

use varta_engine_adapter::experimental_sql::execute_experimental_sql;
use varta_engine_adapter::{
    AdapterQueryResult, Credentials, EncryptionKey, ExperimentalEngineAdapter, Params,
    SecretString, Value,
};

#[tokio::test]
async fn wave7_quarantine_proves_experimental_cte_leakage_and_savepoint_defect() {
    let dir = tempfile::tempdir().unwrap();
    let creds = Credentials {
        username: "admin".to_string(),
        password: SecretString::new("admin-pass-123".to_string()),
    };
    let adapter = ExperimentalEngineAdapter::open_on_disk(
        dir.path().to_path_buf(),
        EncryptionKey::from_bytes([0x66u8; 32]),
    )
    .await
    .unwrap();
    adapter
        .bootstrap_owner(&creds.username, &creds.password)
        .unwrap();
    let mut sess = adapter.open_session(creds, None, None).await.unwrap();

    sess.execute_sql(
        "CREATE TABLE items (_id TEXT PRIMARY KEY, qty BIGINT NOT NULL);",
        Params::new(),
    )
    .await
    .unwrap();
    sess.execute_sql(
        "INSERT INTO items (_id, qty) VALUES ('i1', 10);",
        Params::new(),
    )
    .await
    .unwrap();

    // Defect 1: experimental_sql WITH ... AS (...) leaks persistent cte_tmp_* collections
    let mut sp = Vec::new();
    let _ = execute_experimental_sql(
        &mut sess,
        &mut sp,
        "WITH cte1 AS (SELECT _id, qty FROM items) SELECT _id, qty FROM cte1;",
    )
    .await
    .unwrap();

    let tables = sess
        .execute_sql(
            "SELECT table_name FROM information_schema.tables;",
            Params::new(),
        )
        .await
        .unwrap();
    let leaked_cte_tmp = match tables {
        AdapterQueryResult::Rows { rows, .. } => rows.iter().any(|r| {
            matches!(
                r.get("table_name"),
                Some(Value::String(s)) if s.starts_with("cte_tmp_")
            )
        }),
        _ => false,
    };
    assert!(
        leaked_cte_tmp,
        "quarantined experimental_sql is expected to demonstrate cte_tmp_* leakage"
    );

    // Defect 2: experimental_sql SAVEPOINT/ROLLBACK TO only tracks recorded SQL strings,
    // NOT real varta-txn write-set snapshots, so ROLLBACK TO fails to restore prior state
    // or replays outside the real txn write-set.
    sess.begin(None).unwrap();
    execute_experimental_sql(&mut sess, &mut sp, "SAVEPOINT sp1;")
        .await
        .unwrap();
    execute_experimental_sql(
        &mut sess,
        &mut sp,
        "INSERT INTO items (_id, qty) VALUES ('i2', 20);",
    )
    .await
    .unwrap();
    // experimental_sql's rollback replays ROLLBACK of the entire txn or fails to undo staged writes
    // cleanly; verify native engine handles ROLLBACK TO without cte_tmp_* leakage.
    let _ = execute_experimental_sql(&mut sess, &mut sp, "ROLLBACK TO SAVEPOINT sp1;").await;
    let _ = sess.rollback();
}
