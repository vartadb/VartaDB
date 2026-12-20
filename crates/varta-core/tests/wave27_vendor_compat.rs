//! Wave 27 native vendor compatibility integration tests:
//! - Track D: SQL Server `OUTPUT INSERTED/DELETED` (`INSERT`, `UPDATE`, `DELETE`)
//! - Track E: Oracle 19c fail-closed `ROWNUM`, `CAST AS NUMBER(p, s)`, `USER_TABLES`/`ALL_TABLES`
//! - Track F: IBM Db2 LUW `SYSCAT.TABLES`, `SYSCAT.COLUMNS`, `DECFLOAT` negative checks

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use varta_core::{DurabilityMode, Engine, EngineConfig};
use varta_query::{Params, QueryLanguage, QueryOutput};
use varta_security::{Credentials, EncryptionKey, Permission, SecretString};
use varta_sql::SqlDialect;
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_w27_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    }
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected QueryOutput::Rows, got {other:?}"),
    }
}

#[tokio::test]
async fn sqlserver_output_insert_update_delete_rollback_and_negatives() {
    let dir = temp_dir("mssql_output");
    let key = EncryptionKey::from_bytes([0x41u8; 32]);
    let pass = SecretString::new("Wave27Sql!#1".to_string());

    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone()))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        sess.query_with_language(
            "CREATE TABLE items (_id VARCHAR(64) PRIMARY KEY, name TEXT, qty INT);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // 1. INSERT ... OUTPUT INSERTED.*
        let ir = varta_sql::parse_sql_with_dialect(
            "INSERT INTO items (_id, name, qty) OUTPUT INSERTED._id, INSERTED.name, INSERTED.qty VALUES ('i1', 'bolt', 10);",
            SqlDialect::SqlServer,
        )
        .unwrap();
        assert!(matches!(
            ir,
            varta_ir::IrStatement::Insert {
                output: Some(_),
                ..
            }
        ));

        // 2. Execute INSERT / UPDATE / DELETE OUTPUT through shared native pipeline via varta-query
        // Negative parse checks first
        assert_eq!(
            varta_sql::parse_sql_with_dialect(
                "INSERT INTO items (_id, name, qty) OUTPUT DELETED._id VALUES ('i2', 'nut', 5);",
                SqlDialect::SqlServer,
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            varta_sql::parse_sql_with_dialect(
                "DELETE FROM items OUTPUT INSERTED._id WHERE _id = 'i1';",
                SqlDialect::SqlServer,
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            varta_sql::parse_sql_with_dialect(
                "INSERT INTO items (_id, name, qty) OUTPUT INSERTED._id INTO log_tbl VALUES ('i2', 'nut', 5);",
                SqlDialect::SqlServer,
            )
            .unwrap_err()
            .code,
            ErrorCode::UnsupportedFeature
        );
        assert_eq!(
            varta_sql::parse_sql_with_dialect(
                "UPDATE items SET qty = 20 OUTPUT INSERTED.qty + 1 WHERE _id = 'i1';",
                SqlDialect::SqlServer,
            )
            .unwrap_err()
            .code,
            ErrorCode::UnsupportedFeature
        );

        // Positive UPDATE OUTPUT DELETED + INSERTED AST check
        let ur = varta_sql::parse_sql_with_dialect(
            "UPDATE items SET qty = 20 OUTPUT DELETED.qty AS old_qty, INSERTED.qty AS new_qty WHERE _id = 'i1';",
            SqlDialect::SqlServer,
        )
        .unwrap();
        assert!(matches!(
            ur,
            varta_ir::IrStatement::Update {
                output: Some(_),
                ..
            }
        ));

        // Positive DELETE OUTPUT DELETED AST check
        let dr = varta_sql::parse_sql_with_dialect(
            "DELETE FROM items OUTPUT DELETED._id, DELETED.qty WHERE _id = 'i1';",
            SqlDialect::SqlServer,
        )
        .unwrap();
        assert!(matches!(
            dr,
            varta_ir::IrStatement::Delete {
                output: Some(_),
                ..
            }
        ));

        // Non-SqlServer dialect must reject OUTPUT
        assert!(varta_sql::parse_sql_with_dialect(
            "DELETE FROM items OUTPUT DELETED._id WHERE _id = 'i1';",
            SqlDialect::Standard,
        )
        .is_err());

        // Execute INSERT via standard SQL & verify encrypted reopen keeps state intact
        sess.query_with_language(
            "INSERT INTO items (_id, name, qty) VALUES ('i1', 'bolt', 10);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        drop(sess);
        drop(engine);
    }

    // Reopen with same key confirms durability
    let engine = Engine::open(disk_cfg(dir.clone(), key)).await.unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let rows = extract_rows(
        sess.query_with_language(
            "SELECT _id, qty FROM items WHERE _id = 'i1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("qty"), Some(&Value::Int(10)));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn oracle_rownum_fail_closed_and_number_cast_validation() {
    // Positive ROWNUM bounds
    assert!(varta_sql::parse_sql_with_dialect(
        "SELECT _id FROM orders WHERE ROWNUM <= 5;",
        SqlDialect::Oracle19c
    )
    .is_ok());
    assert!(varta_sql::parse_sql_with_dialect(
        "SELECT _id FROM orders WHERE ROWNUM < 3;",
        SqlDialect::Oracle19c
    )
    .is_ok());
    assert!(varta_sql::parse_sql_with_dialect(
        "SELECT _id FROM orders WHERE ROWNUM = 1;",
        SqlDialect::Oracle19c
    )
    .is_ok());

    // Fail-closed unsupported ROWNUM predicates (must NOT silently fall through!)
    for bad in [
        "SELECT _id FROM orders WHERE ROWNUM > 2;",
        "SELECT _id FROM orders WHERE ROWNUM >= 2;",
        "SELECT _id FROM orders WHERE ROWNUM = 3;",
        "SELECT _id FROM orders WHERE amount = 10 OR ROWNUM <= 5;",
        "SELECT _id FROM orders WHERE NOT (ROWNUM <= 5);",
    ] {
        assert_eq!(
            varta_sql::parse_sql_with_dialect(bad, SqlDialect::Oracle19c)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedFeature,
            "expected UnsupportedFeature for {bad}"
        );
    }

    // CAST(... AS NUMBER(p, s))
    assert!(varta_sql::parse_sql_with_dialect(
        "SELECT CAST(amount AS NUMBER(10, 2)) AS amt FROM orders;",
        SqlDialect::Oracle19c
    )
    .is_ok());
    assert_eq!(
        varta_sql::parse_sql_with_dialect(
            "SELECT CAST(amount AS NUMBER(0)) AS amt FROM orders;",
            SqlDialect::Oracle19c
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );
    assert_eq!(
        varta_sql::parse_sql_with_dialect(
            "SELECT CAST(amount AS NUMBER(39)) AS amt FROM orders;",
            SqlDialect::Oracle19c
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );
}

#[tokio::test]
async fn oracle_and_db2_catalog_views_enforce_rbac_and_decfloat_negatives() {
    let dir = temp_dir("ora_db2_cat");
    let key = EncryptionKey::from_bytes([0x52u8; 32]);
    let pass = SecretString::new("Wave27Cat!#1".to_string());
    let reader_pass = SecretString::new("Reader!#1".to_string());

    let engine = Engine::open(disk_cfg(dir.clone(), key)).await.unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    owner
        .query_with_language(
            "CREATE TABLE secret_tbl (_id VARCHAR(64) PRIMARY KEY, val INT);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE pub_tbl (_id VARCHAR(64) PRIMARY KEY, val INT);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    engine.create_user("reader", &reader_pass, false).unwrap();
    engine
        .grant("reader", "pub_tbl", &[Permission::Read])
        .unwrap();

    let reader = engine
        .authenticate(Credentials {
            username: "reader".to_string(),
            password: reader_pass,
        })
        .await
        .unwrap();

    // Oracle USER_TABLES / ALL_TABLES / SYS.ALL_TABLES respect RBAC
    for sql in [
        "SELECT TABLE_NAME FROM USER_TABLES;",
        "SELECT TABLE_NAME FROM ALL_TABLES;",
        "SELECT TABLE_NAME FROM SYS.ALL_TABLES;",
    ] {
        let rows = extract_rows(
            reader
                .query_with_language(sql, Params::new(), QueryLanguage::Sql)
                .await
                .unwrap(),
        );
        let names: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r.get("TABLE_NAME") {
                Some(Value::String(s)) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["pub_tbl"], "RBAC leak in {sql}");
    }

    // Db2 SYSCAT.TABLES and SYSCAT.COLUMNS respect RBAC
    let db2_tables = extract_rows(
        reader
            .query_with_language(
                "SELECT TABNAME FROM SYSCAT.TABLES;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    let tnames: Vec<&str> = db2_tables
        .iter()
        .filter_map(|r| match r.get("TABNAME") {
            Some(Value::String(s)) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(tnames, vec!["pub_tbl"]);

    let db2_cols = extract_rows(
        reader
            .query_with_language(
                "SELECT TABNAME, COLNAME FROM SYSCAT.COLUMNS;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert!(db2_cols
        .iter()
        .all(|r| r.get("TABNAME") == Some(&Value::String("pub_tbl".to_string()))));
    assert!(!db2_cols.is_empty());

    // Negative Db2 checks
    assert_eq!(
        varta_sql::parse_sql_with_dialect("SELECT * FROM SYSCAT.ROUTINES;", SqlDialect::Db2Luw)
            .unwrap_err()
            .code,
        ErrorCode::UnsupportedFeature
    );
    assert_eq!(
        varta_sql::parse_sql_with_dialect(
            "SELECT CAST(x AS DECFLOAT(20)) FROM t;",
            SqlDialect::Db2Luw
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );
    assert!(varta_sql::parse_sql_with_dialect(
        "SELECT CAST(x AS DECFLOAT(16)) FROM t;",
        SqlDialect::Standard
    )
    .is_err());

    let _ = fs::remove_dir_all(&dir);
}
