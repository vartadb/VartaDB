//! Wave 64 Track J (`OD-P3-W64-ADDENDUM-003`): P1 PostgreSQL Application Compatibility
//! - Duplicate unaliased `SELECT` output column names (`W64_03`) with positional identity
//! - Typed Foreign Key violations mapped to PostgreSQL SQLSTATE `23503` (`W64_03`)
//! - Atomic multi-row `INSERT ... VALUES (...), (...)` with optional `RETURNING` & `ON CONFLICT` (`W64_04`)
//! - `CREATE UNIQUE INDEX idx ON tbl (col)` with atomic duplicate backfill rejection & `23505` (`W64_05`)
//! - `SERIAL` and `BIGSERIAL` lowered onto native durable identity sequences (`W64_09`)
//! - Honest `UnsupportedFeature` (`0A000`) audit for `SELECT ... FOR UPDATE`
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage, SqlDialect};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};
use varta_vql::{parse_statement, VqlLimits};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_w64_pgcompat_{name}_{}",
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
        durable_security_catalog: true,
        ..EngineConfig::default()
    }
}

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

async fn open_memory_owner() -> (Engine, varta_core::Session) {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pw = SecretString::new("Wave64PgCompat#26".to_string());
    engine.bootstrap_owner("owner", &pw).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();
    (engine, sess)
}

#[tokio::test]
async fn w64_03_duplicate_unaliased_select_output_columns_preserve_positional_identity() {
    let (_engine, sess) = open_memory_owner().await;

    sess.query_with_sql_dialect(
        "CREATE TABLE authors (id BIGINT PRIMARY KEY, title TEXT NOT NULL);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    sess.query_with_sql_dialect(
        "CREATE TABLE books (id BIGINT PRIMARY KEY, author_id BIGINT NOT NULL REFERENCES authors(id), title TEXT NOT NULL);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    sess.query_with_sql_dialect(
        "INSERT INTO authors (id, title) VALUES (1, 'Dr'), (2, 'Prof');",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    sess.query_with_sql_dialect(
        "INSERT INTO books (id, author_id, title) VALUES (10, 1, 'Alpha'), (20, 1, 'Beta'), (30, 2, 'Gamma');",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();

    // JOIN with duplicate unaliased output column name `title` + ORDER BY.
    let (_out, pos_opt) = sess
        .query_positional_with_sql_dialect(
            "SELECT a.title, b.title FROM authors a JOIN books b ON a.id = b.author_id ORDER BY b.id ASC;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
    let pos = pos_opt.expect("positional rows for projected SELECT");
    assert_eq!(pos.columns, vec!["title".to_string(), "title".to_string()]);
    assert_eq!(
        pos.rows,
        vec![
            vec![
                Value::String("Dr".to_string()),
                Value::String("Alpha".to_string()),
            ],
            vec![
                Value::String("Dr".to_string()),
                Value::String("Beta".to_string()),
            ],
            vec![
                Value::String("Prof".to_string()),
                Value::String("Gamma".to_string()),
            ],
        ]
    );

    // Non-positional API must also accept duplicate SQL output names without failing.
    let map_rows = rows_of(
        sess.query_with_sql_dialect(
            "SELECT a.title, b.title FROM authors a JOIN books b ON a.id = b.author_id;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(map_rows.len(), 3);

    // DISTINCT must compare positional tuples, not overwritten map values.
    let (_out_d, pos_distinct) = sess
        .query_positional_with_sql_dialect(
            "SELECT DISTINCT a.title, b.title FROM authors a JOIN books b ON a.id = b.author_id ORDER BY b.id ASC;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
    let pd = pos_distinct.expect("positional distinct rows");
    assert_eq!(pd.columns, vec!["title".to_string(), "title".to_string()]);
    assert_eq!(pd.rows.len(), 3);

    // OFFSET / LIMIT keep positional rows aligned with ordered rows.
    let (_out_l, pos_lim) = sess
        .query_positional_with_sql_dialect(
            "SELECT a.title, b.title FROM authors a JOIN books b ON a.id = b.author_id ORDER BY b.id ASC OFFSET 1 LIMIT 1;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
    let pl = pos_lim.expect("positional limit rows");
    assert_eq!(
        pl.rows,
        vec![vec![
            Value::String("Dr".to_string()),
            Value::String("Beta".to_string()),
        ]]
    );

    // 0-row JOIN still preserves duplicate output headers.
    let (_out_0, pos_empty) = sess
        .query_positional_with_sql_dialect(
            "SELECT a.title, b.title FROM authors a JOIN books b ON a.id = b.author_id WHERE b.id = 999;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
    let pe = pos_empty.expect("positional empty join rows");
    assert_eq!(pe.columns, vec!["title".to_string(), "title".to_string()]);
    assert!(pe.rows.is_empty());

    // Negative controls: CREATE TABLE duplicate column and VartaQL duplicate projection stay rejected.
    let dup_tbl = sess
        .query_with_sql_dialect(
            "CREATE TABLE bad_dup (id BIGINT PRIMARY KEY, x TEXT, x TEXT);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(dup_tbl.code, ErrorCode::InvalidQuery);

    let vql_dup = parse_statement("authors.select(x = id, x = title)", &VqlLimits::default())
        .expect_err("VartaQL must still reject duplicate projection output names");
    assert_eq!(vql_dup.code, ErrorCode::InvalidQuery);
}

#[tokio::test]
async fn w64_03_typed_foreign_key_violation_maps_to_pg_sqlstate_23503() {
    let (_engine, sess) = open_memory_owner().await;

    sess.query_with_language(
        "CREATE TABLE parents (id BIGINT PRIMARY KEY, code TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE TABLE children (id BIGINT PRIMARY KEY, parent_id BIGINT NOT NULL REFERENCES parents(id), amt BIGINT CHECK (amt > 0));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO parents (id, code) VALUES (1, 'P1');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO children (id, parent_id, amt) VALUES (10, 1, 50);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Outbound FK on INSERT -> preserves InvalidQuery for legacy tests, maps pg_sqlstate to 23503.
    let fk_ins = sess
        .query_with_sql_dialect(
            "INSERT INTO children (id, parent_id, amt) VALUES (11, 999, 10);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(fk_ins.code, ErrorCode::InvalidQuery);
    assert_eq!(fk_ins.pg_sqlstate(), "23503");

    // Outbound FK on UPDATE -> pg_sqlstate 23503.
    let fk_upd = sess
        .query_with_sql_dialect(
            "UPDATE children SET parent_id = 999 WHERE id = 10;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(fk_upd.code, ErrorCode::InvalidQuery);
    assert_eq!(fk_upd.pg_sqlstate(), "23503");

    // Inbound FK on parent DELETE -> preserves ConstraintViolation/23000, maps pg_sqlstate to 23503.
    let fk_del = sess
        .query_with_sql_dialect(
            "DELETE FROM parents WHERE id = 1;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(fk_del.code, ErrorCode::ConstraintViolation);
    assert_eq!(fk_del.sqlstate(), "23000");
    assert_eq!(fk_del.pg_sqlstate(), "23503");

    // Non-FK CHECK (compiled to catalog FieldConstraint::IntRange -> InvalidQuery)
    // must NOT map to 23503 (`foreign_key_violation`).
    let chk_err = sess
        .query_with_sql_dialect(
            "INSERT INTO children (id, parent_id, amt) VALUES (12, 1, -5);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(chk_err.code, ErrorCode::InvalidQuery);
    assert!(
        chk_err.message.contains("out of allowed range"),
        "unexpected CHECK error message: {}",
        chk_err.message
    );
    assert_ne!(chk_err.pg_sqlstate(), "23503");
    assert_eq!(chk_err.sqlstate(), "42000");
    assert_eq!(chk_err.pg_sqlstate(), "23514");

    // Negative literal type safety: unary '-' on string must fail with TypeError.
    let neg_str = sess
        .query_with_sql_dialect(
            "INSERT INTO children (id, parent_id, amt) VALUES (13, 1, -'abc');",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(neg_str.code, ErrorCode::TypeError);

    // Negative numeric literal in non-CHECK column must persist accurately.
    sess.query_with_sql_dialect(
        "CREATE TABLE signed_nums (id BIGINT PRIMARY KEY, delta BIGINT NOT NULL);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    sess.query_with_sql_dialect(
        "INSERT INTO signed_nums (id, delta) VALUES (1, -42);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    let sn = rows_of(
        sess.query_with_sql_dialect(
            "SELECT id, delta FROM signed_nums WHERE delta = -42;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(sn.len(), 1);
    assert_eq!(sn[0].get("delta"), Some(&Value::Int(-42)));
}

#[tokio::test]
async fn w64_04_atomic_multi_row_insert_returning_on_conflict_and_rollback() {
    let (_engine, sess) = open_memory_owner().await;

    sess.query_with_sql_dialect(
        "CREATE TABLE mr_parent (id BIGINT PRIMARY KEY);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    sess.query_with_sql_dialect(
        "INSERT INTO mr_parent (id) VALUES (1);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    sess.query_with_sql_dialect(
        "CREATE TABLE mr_items (id BIGINT PRIMARY KEY, parent_id BIGINT NOT NULL REFERENCES mr_parent(id), email TEXT UNIQUE, val BIGINT CHECK (val > 0));",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();

    // Positive: 3-row INSERT with RETURNING and Postgres quoted-scalar coercion.
    let ret = rows_of(
        sess.query_with_sql_dialect(
            "INSERT INTO mr_items (id, parent_id, email, val) VALUES ('1', 1, 'a@x.com', 10), (2, 1, 'b@x.com', '20'), (3, 1, 'c@x.com', 30) RETURNING id, email, val;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(ret.len(), 3);
    assert_eq!(ret[0].get("id"), Some(&Value::Int(1)));
    assert_eq!(ret[1].get("val"), Some(&Value::Int(20)));
    assert_eq!(
        ret[2].get("email"),
        Some(&Value::String("c@x.com".to_string()))
    );

    // Negative atomicity tests: row 2 violates PK, UNIQUE, CHECK, FK, or tuple length -> row 1 MUST NOT persist.
    let bad_pk = sess
        .query_with_sql_dialect(
            "INSERT INTO mr_items (id, parent_id, email, val) VALUES (10, 1, 'p1@x.com', 5), (10, 1, 'p2@x.com', 6);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_pk.code, ErrorCode::AlreadyExists);
    assert_eq!(bad_pk.pg_sqlstate(), "23505");

    let bad_uniq = sess
        .query_with_sql_dialect(
            "INSERT INTO mr_items (id, parent_id, email, val) VALUES (11, 1, 'u1@x.com', 5), (12, 1, 'u1@x.com', 6);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_uniq.code, ErrorCode::AlreadyExists);
    assert_eq!(bad_uniq.pg_sqlstate(), "23505");

    let bad_chk = sess
        .query_with_sql_dialect(
            "INSERT INTO mr_items (id, parent_id, email, val) VALUES (13, 1, 'c1@x.com', 5), (14, 1, 'c2@x.com', -1);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_chk.code, ErrorCode::InvalidQuery);
    assert!(
        bad_chk.message.contains("out of allowed range"),
        "unexpected CHECK error message: {}",
        bad_chk.message
    );
    assert_ne!(bad_chk.pg_sqlstate(), "23503");

    let bad_fk = sess
        .query_with_sql_dialect(
            "INSERT INTO mr_items (id, parent_id, email, val) VALUES (15, 1, 'f1@x.com', 5), (16, 999, 'f2@x.com', 6);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_fk.pg_sqlstate(), "23503");

    let bad_arity = sess
        .query_with_sql_dialect(
            "INSERT INTO mr_items (id, parent_id, email, val) VALUES (17, 1, 't1@x.com', 5), (18, 1, 't2@x.com');",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_arity.code, ErrorCode::InvalidQuery);

    let remaining = rows_of(
        sess.query_with_sql_dialect(
            "SELECT id FROM mr_items ORDER BY id ASC;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        remaining
            .iter()
            .filter_map(|r| r.get("id"))
            .collect::<Vec<_>>(),
        vec![&Value::Int(1), &Value::Int(2), &Value::Int(3)]
    );

    // Positive: ON CONFLICT DO NOTHING skips existing row and inserts fresh row.
    let ins_oc = sess
        .query_with_sql_dialect(
            "INSERT INTO mr_items (id, parent_id, email, val) VALUES (1, 1, 'dup@x.com', 99), (4, 1, 'd@x.com', 40) ON CONFLICT (id) DO NOTHING;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
    assert!(matches!(ins_oc, QueryOutput::Mutated { affected: 1 }));
}

#[tokio::test]
async fn w64_05_create_unique_index_backfill_enforcement_and_encrypted_reopen() {
    let dir = temp_dir("unique_idx");
    let key = EncryptionKey::from_bytes([0x64u8; 32]);
    let pw = SecretString::new("Wave64UniqIdx#26".to_string());

    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone()))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pw).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            })
            .await
            .unwrap();

        sess.query_with_sql_dialect(
            "CREATE TABLE accounts (id BIGINT PRIMARY KEY, email TEXT);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
        sess.query_with_sql_dialect(
            "INSERT INTO accounts (id, email) VALUES (1, 'a@x.com'), (2, 'a@x.com'), (3, NULL), (4, NULL);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();

        // Duplicate existing rows reject CREATE UNIQUE INDEX atomically with 23505.
        let dup_backfill = sess
            .query_with_sql_dialect(
                "CREATE UNIQUE INDEX idx_accounts_email ON accounts (email);",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err();
        assert_eq!(dup_backfill.code, ErrorCode::AlreadyExists);
        assert_eq!(dup_backfill.pg_sqlstate(), "23505");

        // Remove duplicate row; retry CREATE UNIQUE INDEX succeeds (multiple NULLs allowed).
        sess.query_with_sql_dialect(
            "DELETE FROM accounts WHERE id = 2;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
        sess.query_with_sql_dialect(
            "CREATE UNIQUE INDEX idx_accounts_email ON accounts (email);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();

        // Duplicate INSERT rejected with 23505.
        let dup_ins = sess
            .query_with_sql_dialect(
                "INSERT INTO accounts (id, email) VALUES (5, 'a@x.com');",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err();
        assert_eq!(dup_ins.code, ErrorCode::AlreadyExists);
        assert_eq!(dup_ins.pg_sqlstate(), "23505");

        // Duplicate UPDATE rejected with 23505.
        let dup_upd = sess
            .query_with_sql_dialect(
                "UPDATE accounts SET email = 'a@x.com' WHERE id = 3;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err();
        assert_eq!(dup_upd.code, ErrorCode::AlreadyExists);
        assert_eq!(dup_upd.pg_sqlstate(), "23505");

        // Force checkpoint before encrypted reopen.
        let _ = engine.checkpoint().await.unwrap();
        engine.shutdown_and_wait().await;
    }

    // Reopen encrypted DB and verify unique index remains enforced across WAL/checkpoint recovery.
    let engine2 = Engine::open(disk_cfg(dir.clone(), key)).await.unwrap();
    let sess2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();
    let dup_after_reopen = sess2
        .query_with_sql_dialect(
            "INSERT INTO accounts (id, email) VALUES (6, 'a@x.com');",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(dup_after_reopen.code, ErrorCode::AlreadyExists);
    assert_eq!(dup_after_reopen.pg_sqlstate(), "23505");
    engine2.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn w64_09_serial_and_bigserial_durable_sequence_persistence() {
    let dir = temp_dir("serial_seq");
    let key = EncryptionKey::from_bytes([0x69u8; 32]);
    let pw = SecretString::new("Wave64Serial#26".to_string());

    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone()))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pw).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            })
            .await
            .unwrap();

        sess.query_with_sql_dialect(
            "CREATE TABLE items_s (id SERIAL PRIMARY KEY, name TEXT NOT NULL);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
        sess.query_with_sql_dialect(
            "CREATE TABLE items_bs (id BIGSERIAL PRIMARY KEY, name TEXT NOT NULL);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();

        // Multi-row INSERT allocates 1, 2, 3 from native durable sequence.
        let s_rows = rows_of(
            sess.query_with_sql_dialect(
                "INSERT INTO items_s (name) VALUES ('one'), ('two'), ('three') RETURNING id, name;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            s_rows
                .iter()
                .filter_map(|r| r.get("id"))
                .collect::<Vec<_>>(),
            vec![&Value::Int(1), &Value::Int(2), &Value::Int(3)]
        );

        // Explicit value allowed (GENERATED BY DEFAULT AS IDENTITY).
        sess.query_with_sql_dialect(
            "INSERT INTO items_s (id, name) VALUES (100, 'explicit');",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();

        let bs_rows = rows_of(
            sess.query_with_sql_dialect(
                "INSERT INTO items_bs (name) VALUES ('a'), ('b') RETURNING id, name;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            bs_rows
                .iter()
                .filter_map(|r| r.get("id"))
                .collect::<Vec<_>>(),
            vec![&Value::Int(1), &Value::Int(2)]
        );

        // Negative controls.
        assert_eq!(
            sess.query_with_sql_dialect(
                "CREATE TABLE bad_no_pk (id SERIAL, name TEXT);",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            sess.query_with_sql_dialect(
                "CREATE TABLE bad_double_id (id SERIAL GENERATED ALWAYS AS IDENTITY PRIMARY KEY);",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            sess.query_with_sql_dialect(
                "CREATE TABLE bad_smallserial (id SMALLSERIAL PRIMARY KEY);",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::UnsupportedFeature
        );

        // SELECT ... FOR UPDATE remains explicitly UNSUPPORTED (0A000).
        let for_upd = sess
            .query_with_sql_dialect(
                "SELECT id, name FROM items_s FOR UPDATE;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err();
        assert_eq!(for_upd.code, ErrorCode::UnsupportedFeature);
        assert_eq!(for_upd.pg_sqlstate(), "0A000");

        let _ = engine.checkpoint().await.unwrap();
        engine.shutdown_and_wait().await;
    }

    // Encrypted reopen must resume both durable sequences cleanly without duplicate PKs.
    let engine2 = Engine::open(disk_cfg(dir.clone(), key)).await.unwrap();
    let sess2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();

    let next_s = rows_of(
        sess2
            .query_with_sql_dialect(
                "INSERT INTO items_s (name) VALUES ('four') RETURNING id;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
    );
    assert_eq!(next_s[0].get("id"), Some(&Value::Int(4)));

    let next_bs = rows_of(
        sess2
            .query_with_sql_dialect(
                "INSERT INTO items_bs (name) VALUES ('c') RETURNING id;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
    );
    assert_eq!(next_bs[0].get("id"), Some(&Value::Int(3)));

    engine2.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&dir);
}
