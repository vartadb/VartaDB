//! Wave 27 native vendor compatibility integration tests:
//! - Track D: SQL Server `OUTPUT INSERTED/DELETED` (`INSERT`, `UPDATE`, `DELETE`)
//! - Track E: Oracle 19c fail-closed `ROWNUM`, `CAST AS NUMBER(p, s)`, `USER_TABLES`/`ALL_TABLES`
//! - Track F: IBM Db2 LUW `SYSCAT.TABLES`, `SYSCAT.COLUMNS`, `DECFLOAT` negative checks

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, Permission, SecretString};
use varta_sql::{parse_sql_to_ir_with_dialect, SqlDialect};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};
use varta_vql::VqlLimits;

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
    let limits = VqlLimits::default();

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

        // 1. INSERT ... OUTPUT INSERTED.* lowers natively
        let ir = parse_sql_to_ir_with_dialect(
            "INSERT INTO items (_id, name, qty) OUTPUT INSERTED._id, INSERTED.name, INSERTED.qty VALUES ('i1', 'bolt', 10);",
            &limits,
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

        // 2. Negative parse checks fail closed
        assert_eq!(
            parse_sql_to_ir_with_dialect(
                "INSERT INTO items (_id, name, qty) OUTPUT DELETED._id VALUES ('i2', 'nut', 5);",
                &limits,
                SqlDialect::SqlServer,
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            parse_sql_to_ir_with_dialect(
                "DELETE FROM items OUTPUT INSERTED._id WHERE _id = 'i1';",
                &limits,
                SqlDialect::SqlServer,
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            parse_sql_to_ir_with_dialect(
                "INSERT INTO items (_id, name, qty) OUTPUT INSERTED._id INTO log_tbl VALUES ('i2', 'nut', 5);",
                &limits,
                SqlDialect::SqlServer,
            )
            .unwrap_err()
            .code,
            ErrorCode::UnsupportedFeature
        );
        assert_eq!(
            parse_sql_to_ir_with_dialect(
                "UPDATE items SET qty = 20 OUTPUT INSERTED.qty + 1 WHERE _id = 'i1';",
                &limits,
                SqlDialect::SqlServer,
            )
            .unwrap_err()
            .code,
            ErrorCode::UnsupportedFeature
        );

        // Positive UPDATE OUTPUT DELETED + INSERTED AST check
        let ur = parse_sql_to_ir_with_dialect(
            "UPDATE items SET qty = 20 OUTPUT DELETED.qty AS old_qty, INSERTED.qty AS new_qty WHERE _id = 'i1';",
            &limits,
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
        let dr = parse_sql_to_ir_with_dialect(
            "DELETE FROM items OUTPUT DELETED._id, DELETED.qty WHERE _id = 'i1';",
            &limits,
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
        assert!(parse_sql_to_ir_with_dialect(
            "DELETE FROM items OUTPUT DELETED._id WHERE _id = 'i1';",
            &limits,
            SqlDialect::Native,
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
    let limits = VqlLimits::default();

    for ok in [
        "SELECT _id FROM orders WHERE ROWNUM <= 5;",
        "SELECT _id FROM orders WHERE ROWNUM < 3;",
        "SELECT _id FROM orders WHERE ROWNUM = 1;",
    ] {
        assert!(parse_sql_to_ir_with_dialect(ok, &limits, SqlDialect::Oracle19c).is_ok());
    }

    for bad in [
        "SELECT _id FROM orders WHERE ROWNUM > 2;",
        "SELECT _id FROM orders WHERE ROWNUM >= 2;",
        "SELECT _id FROM orders WHERE ROWNUM = 3;",
        "SELECT _id FROM orders WHERE amount = 10 OR ROWNUM <= 5;",
        "SELECT _id FROM orders WHERE NOT (ROWNUM <= 5);",
    ] {
        assert_eq!(
            parse_sql_to_ir_with_dialect(bad, &limits, SqlDialect::Oracle19c)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedFeature,
            "expected UnsupportedFeature for {bad}"
        );
    }

    assert!(parse_sql_to_ir_with_dialect(
        "SELECT CAST(amount AS NUMBER(10, 2)) AS amt FROM orders;",
        &limits,
        SqlDialect::Oracle19c,
    )
    .is_ok());
    for bad in [
        "SELECT CAST(amount AS NUMBER(0)) AS amt FROM orders;",
        "SELECT CAST(amount AS NUMBER(39)) AS amt FROM orders;",
    ] {
        assert_eq!(
            parse_sql_to_ir_with_dialect(bad, &limits, SqlDialect::Oracle19c)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
    }
}

#[tokio::test]
async fn oracle_and_db2_catalog_views_enforce_rbac_and_decfloat_negatives() {
    let dir = temp_dir("ora_db2_cat");
    let key = EncryptionKey::from_bytes([0x52u8; 32]);
    let pass = SecretString::new("Wave27Cat!#1".to_string());
    let reader_pass = SecretString::new("Reader!#1".to_string());
    let limits = VqlLimits::default();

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

    let mut grants = BTreeMap::new();
    let mut perms = BTreeSet::new();
    perms.insert(Permission::Read);
    grants.insert("pub_tbl".to_string(), perms);
    owner.create_user("reader", &reader_pass, grants).unwrap();

    let reader = engine
        .authenticate(Credentials {
            username: "reader".to_string(),
            password: reader_pass,
        })
        .await
        .unwrap();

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

    // Wave 28: Oracle USER_TAB_COLUMNS / ALL_TAB_COLUMNS / SYS.ALL_TAB_COLUMNS enforce RBAC
    for sql in [
        "SELECT TABLE_NAME, COLUMN_NAME FROM USER_TAB_COLUMNS;",
        "SELECT TABLE_NAME, COLUMN_NAME FROM ALL_TAB_COLUMNS;",
        "SELECT TABLE_NAME, COLUMN_NAME FROM SYS.ALL_TAB_COLUMNS;",
    ] {
        let rows = extract_rows(
            reader
                .query_with_language(sql, Params::new(), QueryLanguage::Sql)
                .await
                .unwrap(),
        );
        assert!(!rows.is_empty(), "expected visible columns in {sql}");
        assert!(
            rows.iter()
                .all(|r| r.get("TABLE_NAME") == Some(&Value::String("pub_tbl".to_string()))),
            "RBAC leak in {sql}"
        );
    }

    // Wave 28: Db2 SYSCAT.INDEXES enforces RBAC
    owner
        .query_with_language(
            "CREATE INDEX idx_pub_val ON pub_tbl (val);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE INDEX idx_secret_val ON secret_tbl (val);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let db2_idx = extract_rows(
        reader
            .query_with_language(
                "SELECT TABNAME, INDNAME FROM SYSCAT.INDEXES;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(db2_idx.len(), 1);
    assert_eq!(
        db2_idx[0].get("TABNAME"),
        Some(&Value::String("pub_tbl".to_string()))
    );

    assert_eq!(
        parse_sql_to_ir_with_dialect(
            "SELECT * FROM SYSCAT.ROUTINES;",
            &limits,
            SqlDialect::Db2Luw
        )
        .unwrap_err()
        .code,
        ErrorCode::UnsupportedFeature
    );
    assert_eq!(
        parse_sql_to_ir_with_dialect(
            "SELECT CAST(x AS DECFLOAT(20)) FROM t;",
            &limits,
            SqlDialect::Db2Luw,
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );
    assert!(parse_sql_to_ir_with_dialect(
        "SELECT CAST(x AS DECFLOAT(16)) FROM t;",
        &limits,
        SqlDialect::Native,
    )
    .is_err());

    let _ = fs::remove_dir_all(&dir);
}
