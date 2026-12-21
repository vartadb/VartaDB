//! Wave 33/34 Program E — Native SQL sequence expression tests through the canonical
//! `varta-sql -> varta-ir -> varta-query -> varta-core -> varta-storage` pipeline.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;

use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_sql::SqlDialect;
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_w33_seq_{name}_{}",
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

fn first_int(out: QueryOutput, col: &str) -> i64 {
    match out {
        QueryOutput::Rows { chunks, total_rows } => {
            assert_eq!(total_rows, 1, "expected 1 row");
            let row = &chunks[0][0];
            match row.get(col) {
                Some(Value::Int(v)) => *v,
                other => panic!("expected Int for column '{col}', got {other:?} in {row:?}"),
            }
        }
        other => panic!("expected Rows output, got {other:?}"),
    }
}

#[tokio::test]
async fn wave33_sql_sequence_expressions_all_dialects_and_explain_no_advance() {
    let root = temp_dir("all_dialects");
    let key = EncryptionKey::from_bytes([0x33u8; 32]);
    let pass = SecretString::new("Wave33Seq!#1".to_string());

    let engine = Engine::open(disk_cfg(root.clone(), key.clone()))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();

    owner
        .query_with_language(
            "CREATE SEQUENCE ord_seq START WITH 10 INCREMENT BY 5 NO CYCLE;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Negative: currval before nextval in this session must fail closed.
    let err = owner
        .query_with_sql_dialect(
            "SELECT currval('ord_seq');",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await;
    assert!(err.is_err(), "currval before nextval must return error");

    // Negative: missing sequence must fail closed.
    let missing = owner
        .query_with_sql_dialect(
            "SELECT nextval('no_such_seq');",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await;
    assert!(missing.is_err(), "missing sequence must return error");

    // Negative: Db2-specific PREVIOUS VALUE FOR must be rejected in unrelated dialects.
    for d in [
        SqlDialect::Native,
        SqlDialect::Postgres,
        SqlDialect::SqlServer,
    ] {
        let rej = owner
            .query_with_sql_dialect("SELECT PREVIOUS VALUE FOR ord_seq;", Params::new(), d)
            .await
            .unwrap_err();
        assert_eq!(
            rej.code,
            ErrorCode::UnsupportedFeature,
            "PREVIOUS VALUE FOR must be rejected in {d:?}"
        );
    }

    // 1. PostgreSQL syntax
    let out = owner
        .query_with_sql_dialect(
            "SELECT nextval('ord_seq');",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
    assert_eq!(first_int(out, "nextval"), 10);

    let out = owner
        .query_with_sql_dialect(
            "SELECT currval('public.ord_seq') AS cur;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
    assert_eq!(first_int(out, "cur"), 10);

    // 2. EXPLAIN must NOT advance the sequence.
    let _explain = owner
        .query_with_language(
            "EXPLAIN SELECT nextval('ord_seq');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let out = owner
        .query_with_sql_dialect(
            "SELECT currval('ord_seq');",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
    assert_eq!(
        first_int(out, "currval"),
        10,
        "EXPLAIN must not advance sequence"
    );

    // 3. Oracle 19c syntax
    let out = owner
        .query_with_sql_dialect(
            "SELECT ord_seq.NEXTVAL FROM DUAL;",
            Params::new(),
            SqlDialect::Oracle19c,
        )
        .await
        .unwrap();
    assert_eq!(first_int(out, "nextval"), 15);

    let out = owner
        .query_with_sql_dialect(
            "SELECT ord_seq.CURRVAL AS ora_cur FROM DUAL;",
            Params::new(),
            SqlDialect::Oracle19c,
        )
        .await
        .unwrap();
    assert_eq!(first_int(out, "ora_cur"), 15);

    // 4. SQL Server & Db2 LUW syntax
    let out = owner
        .query_with_sql_dialect(
            "SELECT NEXT VALUE FOR ord_seq AS sqls_next;",
            Params::new(),
            SqlDialect::SqlServer,
        )
        .await
        .unwrap();
    assert_eq!(first_int(out, "sqls_next"), 20);

    let out = owner
        .query_with_sql_dialect(
            "SELECT PREVIOUS VALUE FOR ord_seq FROM SYSIBM.SYSDUMMY1;",
            Params::new(),
            SqlDialect::Db2Luw,
        )
        .await
        .unwrap();
    assert_eq!(first_int(out, "currval"), 20);

    // Deterministic shutdown & encrypted reopen preserves monotonic allocation.
    engine.shutdown_and_wait().await;
    drop(owner);
    drop(engine);

    let engine2 = Engine::open(disk_cfg(root.clone(), key)).await.unwrap();
    // Current documented contract: SecurityManager is initialized in-memory per Engine::open.
    // Re-invoke one-time owner bootstrap before authenticating against the reopened DB.
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let owner2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let out = owner2
        .query_with_sql_dialect(
            "SELECT nextval('public.ord_seq') AS after_reopen;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
    assert_eq!(first_int(out, "after_reopen"), 25);

    engine2.shutdown_and_wait().await;
    drop(owner2);
    drop(engine2);

    let _ = fs::remove_dir_all(&root);
}
