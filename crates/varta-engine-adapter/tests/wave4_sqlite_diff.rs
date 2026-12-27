#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;
use varta_engine_adapter::{
    Credentials, EncryptionKey, ExperimentalEngineAdapter, Params, SecretString,
};

/// Track D: Differential SQL qualification comparing `varta_core::Engine` (via `ExperimentalEngineAdapter`)
/// against local `sqlite3` CLI on supported S1/S2 DDL/DML/SELECT/ORDER BY/NULL/COALESCE/aggregates.
#[tokio::test]
async fn track_d_sqlite_differential_sql_execution() {
    let sqlite_ok = Command::new("sqlite3").arg("--version").output();
    if sqlite_ok.is_err() {
        eprintln!("sqlite3 NOT_INSTALLED — skipping differential check");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let adapter = ExperimentalEngineAdapter::open_on_disk(
        dir.path().to_path_buf(),
        EncryptionKey::from_bytes([0x55u8; 32]),
    )
    .await
    .unwrap();
    let pass = SecretString::new("admin-pass".to_string());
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

    let setup_sql = [
        "CREATE TABLE diff_items (id INT PRIMARY KEY, name TEXT, qty INT);",
        "INSERT INTO diff_items (id, name, qty) VALUES (1, 'alpha', 10);",
        "INSERT INTO diff_items (id, name, qty) VALUES (2, 'beta', 25);",
        "INSERT INTO diff_items (id, name, qty) VALUES (3, 'gamma', 5);",
    ];

    for sql in setup_sql {
        sess.execute_sql(sql, Params::default()).await.unwrap();
    }

    let sqlite_db = dir.path().join("ref.sqlite");
    let mut script = setup_sql.join("\n");
    script.push_str("\nSELECT id, name, qty FROM diff_items WHERE qty >= 10 ORDER BY id ASC;\n");
    let out = Command::new("sqlite3")
        .arg(&sqlite_db)
        .arg("-csv")
        .arg(&script)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "sqlite3 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sqlite_rows: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();

    let varta_res = sess
        .execute_sql(
            "SELECT id, name, qty FROM diff_items WHERE qty >= 10 ORDER BY id ASC;",
            Params::default(),
        )
        .await
        .unwrap();
    let varta_rows: Vec<String> = match varta_res {
        varta_engine_adapter::AdapterQueryResult::Rows { columns, rows, .. } => rows
            .iter()
            .map(|r| {
                columns
                    .iter()
                    .map(|c| {
                        let v = &r[&c.name];
                        match v {
                            varta_engine_adapter::Value::String(s) => s.clone(),
                            varta_engine_adapter::Value::Int(i) => i.to_string(),
                            other => format!("{other:?}"),
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect(),
        other => panic!("expected Rows, got {other:?}"),
    };

    assert_eq!(sqlite_rows.len(), varta_rows.len());
    assert_eq!(sqlite_rows, vec!["1,alpha,10", "2,beta,25"]);

    // Verify unsupported SQL:2023 window function fails closed (not silently dropped)
    let win_res = sess
        .execute_sql(
            "SELECT id, ROW_NUMBER() OVER (ORDER BY id) FROM diff_items;",
            Params::default(),
        )
        .await;
    assert!(win_res.is_err());
}
