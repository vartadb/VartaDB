//! Wave 61 Track A (`OD-P3-W61-001`): PostgreSQL-dialect contextual quoted-literal coercion
//! (never weakens native SQL S1/S2 or VartaQL) and GORM AutoMigrate metadata SQL primitives.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use varta_core::{Engine, EngineConfig, QueryLanguage, SqlDialect};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, SecretString};
use varta_types::{ErrorCode, FiniteF64, Value};

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

#[tokio::test]
async fn wave61_pg_contextual_coercion_positive_negative_and_native_strict() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pw = SecretString::new("Wave61SqlPass#26");
    engine.bootstrap_owner("owner", &pw).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE w61_typed (_id TEXT PRIMARY KEY, name TEXT NOT NULL, qty BIGINT NOT NULL, active BOOLEAN NOT NULL, score DOUBLE PRECISION NOT NULL, created_at TIMESTAMP NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // 1. Native SQL MUST continue rejecting quoted scalars strictly (42804).
    let native_err = sess
        .query_with_sql_dialect(
            "INSERT INTO w61_typed (_id, name, qty, active, score, created_at) VALUES ('n1', 'A', '10', 't', '4.5', '2026-12-21 12:30:00Z');",
            Params::new(),
            SqlDialect::Native,
        )
        .await
        .unwrap_err();
    assert_eq!(native_err.code, ErrorCode::TypeError);

    // 2. PostgreSQL dialect coerces valid quoted scalar literals against strict target schema.
    sess.query_with_sql_dialect(
        "INSERT INTO w61_typed (_id, name, qty, active, score, created_at) VALUES ('p1', 'Alpha', '10', 't', '4.5', '2026-12-21 12:30:00Z');",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();

    // Arithmetic update with quoted integer RHS and LHS under Postgres dialect.
    sess.query_with_sql_dialect(
        "UPDATE w61_typed SET qty = qty + '4', active = 'false' WHERE _id = 'p1';",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    sess.query_with_sql_dialect(
        "UPDATE w61_typed SET qty = '6' + qty WHERE _id = 'p1';",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();

    let rows = rows_of(
        sess.query_with_sql_dialect(
            "SELECT _id, qty, active, score FROM w61_typed WHERE _id = 'p1';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("qty"), Some(&Value::Int(20)));
    assert_eq!(rows[0].get("active"), Some(&Value::Bool(false)));
    assert_eq!(
        rows[0].get("score"),
        Some(&Value::Float(FiniteF64::new(4.5).unwrap()))
    );

    // 3. Negative controls under Postgres dialect MUST fail closed.
    let bad_cases = [
        ("float_into_int", "INSERT INTO w61_typed (_id, name, qty, active, score, created_at) VALUES ('b1', 'X', '4.5', 't', '1.0', '2026-12-21 12:30:00Z');", ErrorCode::TypeError),
        ("int_overflow", "INSERT INTO w61_typed (_id, name, qty, active, score, created_at) VALUES ('b2', 'X', '99999999999999999999', 't', '1.0', '2026-12-21 12:30:00Z');", ErrorCode::NumericOverflow),
        ("bad_bool", "INSERT INTO w61_typed (_id, name, qty, active, score, created_at) VALUES ('b3', 'X', '1', 'maybe', '1.0', '2026-12-21 12:30:00Z');", ErrorCode::TypeError),
        ("nan_float", "INSERT INTO w61_typed (_id, name, qty, active, score, created_at) VALUES ('b4', 'X', '1', 't', 'NaN', '2026-12-21 12:30:00Z');", ErrorCode::TypeError),
        ("inf_float", "INSERT INTO w61_typed (_id, name, qty, active, score, created_at) VALUES ('b5', 'X', '1', 't', 'Infinity', '2026-12-21 12:30:00Z');", ErrorCode::TypeError),
        ("invalid_date_ts", "INSERT INTO w61_typed (_id, name, qty, active, score, created_at) VALUES ('b6', 'X', '1', 't', '1.0', '2026-02-30 12:30:00Z');", ErrorCode::TypeError),
        ("ambiguous_arith", "UPDATE w61_typed SET qty = '4' + '5' WHERE _id = 'p1';", ErrorCode::TypeError),
        ("bad_arith_rhs", "UPDATE w61_typed SET qty = qty + '4.5' WHERE _id = 'p1';", ErrorCode::TypeError),
        ("native_arith_quoted", "UPDATE w61_typed SET qty = qty + '1' WHERE _id = 'p1';", ErrorCode::TypeError),
    ];
    for (label, sql, expected) in bad_cases {
        let dialect = if label == "native_arith_quoted" {
            SqlDialect::Native
        } else {
            SqlDialect::Postgres
        };
        let err = sess
            .query_with_sql_dialect(sql, Params::new(), dialect)
            .await
            .expect_err(&format!("case {label} must fail"));
        assert_eq!(err.code, expected, "case {label} got {err:?}");
    }
}

#[tokio::test]
async fn wave61_metadata_comparison_multi_join_and_pg_description() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pw = SecretString::new("Wave61MetaPass#26");
    engine.bootstrap_owner("owner", &pw).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE w61_meta_tbl (_id TEXT PRIMARY KEY, label TEXT, qty BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Comparison expression in SELECT list + extended information_schema.columns fields + multi-JOIN.
    let rows = rows_of(
        sess.query_with_sql_dialect(
            "SELECT c.column_name, c.is_nullable = 'YES' AS nullable_bool, c.udt_name, c.numeric_precision, pgt.typlen FROM information_schema.columns AS c JOIN pg_catalog.pg_type AS pgt ON c.udt_name = pgt.typname LEFT JOIN pg_catalog.pg_description AS pd ON pd.objsubid = c.ordinal_position WHERE c.table_name = 'w61_meta_tbl' ORDER BY c.ordinal_position;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0].get("column_name"),
        Some(&Value::String("_id".to_string()))
    );
    assert_eq!(rows[0].get("nullable_bool"), Some(&Value::Bool(false)));
    let label_row = rows
        .iter()
        .find(|r| r.get("column_name") == Some(&Value::String("label".to_string())))
        .expect("label column");
    assert_eq!(label_row.get("nullable_bool"), Some(&Value::Bool(true)));
    let qty_row = rows
        .iter()
        .find(|r| r.get("column_name") == Some(&Value::String("qty".to_string())))
        .expect("qty column");
    assert_eq!(
        qty_row.get("udt_name"),
        Some(&Value::String("int8".to_string()))
    );
    assert_eq!(qty_row.get("numeric_precision"), Some(&Value::Int(64)));
    assert_eq!(qty_row.get("typlen"), Some(&Value::Int(8)));

    // Exact GORM v1.25.12 AutoMigrate ColumnTypes query (multi-JOIN, LEFT JOIN ... AND scalar subquery, 8 * typlen, table_catalog='default').
    let gorm_meta = rows_of(
        sess.query_with_sql_dialect(
            "SELECT c.column_name, c.is_nullable = 'YES', c.udt_name, c.character_maximum_length, c.numeric_precision, c.numeric_precision_radix, c.numeric_scale, c.datetime_precision, 8 * typlen, c.column_default, pd.description, c.identity_increment FROM information_schema.columns AS c JOIN pg_type AS pgt ON c.udt_name = pgt.typname LEFT JOIN pg_catalog.pg_description as pd ON pd.objsubid = c.ordinal_position AND pd.objoid = (SELECT oid FROM pg_catalog.pg_class WHERE relname = c.table_name AND relnamespace = (SELECT oid FROM pg_catalog.pg_namespace WHERE nspname = c.table_schema)) where table_catalog = 'default' AND table_schema = CURRENT_SCHEMA() AND table_name = 'w61_meta_tbl';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(gorm_meta.len(), 3);
    assert!(
        gorm_meta.iter().all(|r| r.len() == 12),
        "all GORM AutoMigrate ColumnTypes rows must contain 12 columns (incl. NULL pd.description), got {gorm_meta:?}"
    );

    // Exact GORM v1.25.12 AutoMigrate GetConstraints query (JOIN ... USING + constraint_column_usage + multi-AND ON).
    let gorm_constraints = rows_of(
        sess.query_with_sql_dialect(
            "SELECT constraint_name FROM information_schema.table_constraints tc JOIN information_schema.constraint_column_usage AS ccu USING (constraint_schema, constraint_catalog, table_name, constraint_name) JOIN information_schema.columns AS c ON c.table_schema = tc.constraint_schema AND tc.table_name = c.table_name AND ccu.column_name = c.column_name WHERE constraint_type IN ('PRIMARY KEY', 'UNIQUE') AND c.table_catalog = 'default' AND c.table_schema = CURRENT_SCHEMA() AND c.table_name = 'w61_meta_tbl' AND constraint_type = 'PRIMARY KEY';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(gorm_constraints.len(), 1);
    assert_eq!(
        gorm_constraints[0].get("constraint_name"),
        Some(&Value::String("pk_w61_meta_tbl".to_string()))
    );
    // Negative control: empty USING () must be rejected cleanly.
    assert_eq!(
        sess.query_with_sql_dialect(
            "SELECT * FROM information_schema.table_constraints tc JOIN information_schema.constraint_column_usage ccu USING ();",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );

    // Exact GORM v1.25.12 AutoMigrate pg_attribute + format_type() query.
    let fmt_rows = rows_of(
        sess.query_with_sql_dialect(
            "SELECT a.attname as column_name, format_type(a.atttypid, a.atttypmod) AS data_type FROM pg_attribute a JOIN pg_class b ON a.attrelid = b.oid AND relnamespace = (SELECT oid FROM pg_catalog.pg_namespace WHERE nspname = CURRENT_SCHEMA()) WHERE a.attnum > 0 -- hide internal columns\nAND NOT a.attisdropped -- hide deleted columns\nAND b.relname = 'w61_meta_tbl';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(fmt_rows.len(), 3);
    let qty_fmt = fmt_rows
        .iter()
        .find(|r| r.get("column_name") == Some(&Value::String("qty".to_string())))
        .expect("qty format_type row");
    assert_eq!(
        qty_fmt.get("data_type"),
        Some(&Value::String("bigint".to_string()))
    );
    // Negative control: format_type() is PG-dialect only (rejected in Native SQL).
    assert_eq!(
        sess.query_with_sql_dialect(
            "SELECT format_type(a.atttypid, a.atttypmod) FROM pg_attribute a LIMIT 1;",
            Params::new(),
            SqlDialect::Native,
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::UnsupportedFeature
    );

    // Empty-table SELECT * and explicit SELECT column schema headers (GORM AutoMigrate RowDescription parity).
    sess.query_with_language(
        "CREATE TABLE w61_empty_hdr (_id TEXT PRIMARY KEY, qty BIGINT NOT NULL, note TEXT);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let star_hdr =
        sess.sql_select_column_schema("SELECT * FROM w61_empty_hdr LIMIT 1;", SqlDialect::Postgres);
    assert_eq!(
        star_hdr,
        vec![
            ("_id".to_string(), varta_types::FieldType::String, false),
            ("note".to_string(), varta_types::FieldType::String, true),
            ("qty".to_string(), varta_types::FieldType::Int, false),
        ]
    );
    let proj_hdr = sess.sql_select_column_schema(
        "SELECT qty, note AS n FROM w61_empty_hdr LIMIT 1;",
        SqlDialect::Postgres,
    );
    assert_eq!(
        proj_hdr,
        vec![
            ("qty".to_string(), varta_types::FieldType::Int, false),
            ("n".to_string(), varta_types::FieldType::String, true),
        ]
    );

    // PG-dialect quoted LIMIT '1' allowed; malformed & Native LIMIT '1' rejected.
    sess.query_with_language(
        "INSERT INTO w61_meta_tbl (_id, label, qty) VALUES ('m1', 'a', 1);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO w61_meta_tbl (_id, label, qty) VALUES ('m2', 'b', 2);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let lim_ok = rows_of(
        sess.query_with_sql_dialect(
            "SELECT _id FROM w61_meta_tbl ORDER BY _id ASC LIMIT '1';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(lim_ok.len(), 1);
    for bad_sql in [
        "SELECT _id FROM w61_meta_tbl LIMIT '1.5';",
        "SELECT _id FROM w61_meta_tbl LIMIT '-1';",
        "SELECT _id FROM w61_meta_tbl LIMIT 'abc';",
    ] {
        assert_eq!(
            sess.query_with_sql_dialect(bad_sql, Params::new(), SqlDialect::Postgres)
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
    }
    assert_eq!(
        sess.query_with_sql_dialect(
            "SELECT _id FROM w61_meta_tbl LIMIT '1';",
            Params::new(),
            SqlDialect::Native,
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );
}
