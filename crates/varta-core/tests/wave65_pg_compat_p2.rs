//! Wave 65 Track E: PostgreSQL Compatibility Phase 2 & JSONB Hardening
//!
//! Tests native `varta-sql -> varta-ir -> varta-query -> varta-txn -> varta-catalog ->
//! varta-storage` pipelines without SQL string rewriting:
//! - `TIMESTAMPTZ` / `TIMESTAMP WITH TIME ZONE` / `TIMESTAMP WITHOUT TIME ZONE`, UTC normalization,
//!   short offsets (`+07`, `+0700`, `+07:00`), comparisons, `ORDER BY`, invalid offset rejections
//! - Typed `CHECK` violations mapped to PG SQLSTATE `23514` while preserving legacy `ErrorCode`
//!   and `sqlstate()` (`42000` for catalog field constraints, `23000` for general SQL CHECK)
//! - Native `UUID` column type, `DEFAULT gen_random_uuid()`, `CAST(... AS UUID)`, `UUID '...'`,
//!   `gen_random_uuid()`, canonical lowercase normalization, `information_schema.columns`,
//!   encrypted checkpoint reopen, and fail-closed negatives
//! - `JSONB` hardening: `?` on scalar string (`ADR-0033`), `jsonb_set()` (objects, arrays,
//!   negative/OOB indices, quoted/escaped segments, `create_if_missing`, SQL `NULL` propagation,
//!   malformed path rejection, `UPDATE`/`INSERT`), and documented `JsonNull` limitation
//! - `SELECT ... FOR UPDATE` / `NOWAIT` / `SKIP LOCKED` / `FOR SHARE` / `FOR NO KEY UPDATE` /
//!   `FOR KEY SHARE` fail-closed `UnsupportedFeature` (`0A000`) diagnostics (`ADR-0035`)
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;

use uuid::Uuid;
use varta_core::{DurabilityMode, Engine, EngineConfig, SqlDialect};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, Value};

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

async fn open_mem() -> (Engine, varta_core::Session) {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pw = SecretString::new("Wave65Pg2#2026");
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
async fn w65_timestamptz_utc_normalization_comparison_and_negatives() {
    let (_engine, sess) = open_mem().await;
    sess.query_with_sql_dialect(
        "CREATE TABLE w65_events (_id TEXT PRIMARY KEY, ts TIMESTAMPTZ NOT NULL, ts_wtz TIMESTAMP WITH TIME ZONE, ts_ntz TIMESTAMP WITHOUT TIME ZONE);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();

    // Equivalent UTC instant represented via Z, +07:00, +07, +0700, +02:30, and -05:00.
    sess.query_with_sql_dialect(
        "INSERT INTO w65_events (_id, ts, ts_wtz, ts_ntz) VALUES \
         ('e_utc', TIMESTAMPTZ '2026-12-10 03:00:00Z', CAST('2026-12-10 10:00:00+07:00' AS TIMESTAMPTZ), '2026-12-10 03:00:00'), \
         ('e_short', CAST('2026-12-10 10:00:00+07' AS TIMESTAMPTZ), CAST('2026-12-10 10:00:00+0700' AS TIMESTAMP WITH TIME ZONE), '2026-12-10 03:00:00'), \
         ('e_half', TIMESTAMPTZ '2026-12-10 05:30:00+02:30', TIMESTAMPTZ '2026-12-09 22:00:00-05:00', NULL), \
         ('e_later', TIMESTAMPTZ '2026-12-10 03:00:01Z', NULL, NULL);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();

    let eq_rows = rows_of(
        sess.query_with_sql_dialect(
            "SELECT _id FROM w65_events WHERE ts = TIMESTAMPTZ '2026-12-10 10:00:00+07:00' ORDER BY _id ASC;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    let eq_ids: Vec<&str> = eq_rows
        .iter()
        .filter_map(|r| match r.get("_id") {
            Some(Value::String(s)) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(eq_ids, vec!["e_half", "e_short", "e_utc"]);

    let gt_rows = rows_of(
        sess.query_with_sql_dialect(
            "SELECT _id FROM w65_events WHERE ts > TIMESTAMPTZ '2026-12-10 10:00:00+0700';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(gt_rows.len(), 1);
    assert_eq!(
        gt_rows[0].get("_id"),
        Some(&Value::String("e_later".to_string()))
    );

    let meta = rows_of(
        sess.query_with_sql_dialect(
            "SELECT column_name, udt_name FROM information_schema.columns WHERE table_name = 'w65_events' AND column_name = 'ts';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        meta[0].get("udt_name"),
        Some(&Value::String("timestamptz".to_string()))
    );

    // Invalid offsets and leap dates fail closed with TypeError.
    for bad_sql in [
        "INSERT INTO w65_events (_id, ts) VALUES ('b1', TIMESTAMPTZ '2026-12-10 10:00:00+24:00');",
        "INSERT INTO w65_events (_id, ts) VALUES ('b2', TIMESTAMPTZ '2026-12-10 10:00:00+07:60');",
        "INSERT INTO w65_events (_id, ts) VALUES ('b3', CAST('2025-02-29 00:00:00Z' AS TIMESTAMPTZ));",
        "INSERT INTO w65_events (_id, ts) VALUES ('b4', CAST('not-a-timestamp' AS TIMESTAMPTZ));",
    ] {
        let err = sess
            .query_with_sql_dialect(bad_sql, Params::new(), SqlDialect::Postgres)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::TypeError, "sql={bad_sql} err={err:?}");
    }
}

#[tokio::test]
async fn w65_typed_check_violation_maps_to_pg_sqlstate_23514_preserving_legacy_codes() {
    let (_engine, sess) = open_mem().await;
    sess.query_with_sql_dialect(
        "CREATE TABLE w65_ledger (id BIGINT PRIMARY KEY, code TEXT CHECK (code <> ''), amt BIGINT CHECK (amt >= 0), min_amt BIGINT NOT NULL, max_amt BIGINT NOT NULL, CHECK (min_amt <= max_amt));",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();

    // 1. FieldConstraint::IntRange -> preserves InvalidQuery (42000), pg_sqlstate 23514.
    let range_err = sess
        .query_with_sql_dialect(
            "INSERT INTO w65_ledger (id, code, amt, min_amt, max_amt) VALUES (1, 'A', -5, 1, 10);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(range_err.code, ErrorCode::InvalidQuery);
    assert_eq!(range_err.sqlstate(), "42000");
    assert_eq!(range_err.pg_sqlstate(), "23514");

    // 2. General SQL CHECK on INSERT -> preserves ConstraintViolation (23000), pg_sqlstate 23514.
    let ins_chk = sess
        .query_with_sql_dialect(
            "INSERT INTO w65_ledger (id, code, amt, min_amt, max_amt) VALUES (2, 'B', 5, 20, 10);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(ins_chk.code, ErrorCode::ConstraintViolation);
    assert_eq!(ins_chk.sqlstate(), "23000");
    assert_eq!(ins_chk.pg_sqlstate(), "23514");

    // 3. Valid insert then violating UPDATE -> preserves ConstraintViolation (23000), pg_sqlstate 23514.
    sess.query_with_sql_dialect(
        "INSERT INTO w65_ledger (id, code, amt, min_amt, max_amt) VALUES (3, 'C', 5, 1, 10);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    let upd_chk = sess
        .query_with_sql_dialect(
            "UPDATE w65_ledger SET min_amt = 50 WHERE id = 3;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(upd_chk.code, ErrorCode::ConstraintViolation);
    assert_eq!(upd_chk.sqlstate(), "23000");
    assert_eq!(upd_chk.pg_sqlstate(), "23514");

    // 4. Duplicate PK must NOT map to 23514 (remains 23505).
    let pk_err = sess
        .query_with_sql_dialect(
            "INSERT INTO w65_ledger (id, code, amt, min_amt, max_amt) VALUES (3, 'D', 5, 1, 10);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(pk_err.pg_sqlstate(), "23505");
}

#[tokio::test]
async fn w65_uuid_column_default_gen_random_uuid_and_reopen() {
    let dir = std::env::temp_dir().join(format!("varta_w65_uuid_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let key = EncryptionKey::generate();
    let pw = SecretString::new("Wave65Uuid#2026");

    let generated_ids: Vec<String>;
    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            durable_security_catalog: true,
            ..EngineConfig::default()
        })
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
            "CREATE TABLE w65_users (id UUID PRIMARY KEY DEFAULT gen_random_uuid(), ext_id UUID, name TEXT NOT NULL);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();

        // information_schema exposes udt_name = 'uuid' and column_default = 'gen_random_uuid()'.
        let meta = rows_of(
            sess.query_with_sql_dialect(
                "SELECT column_name, udt_name, column_default FROM information_schema.columns WHERE table_name = 'w65_users' AND column_name = 'id';",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            meta[0].get("udt_name"),
            Some(&Value::String("uuid".to_string()))
        );
        assert_eq!(
            meta[0].get("column_default"),
            Some(&Value::String("gen_random_uuid()".to_string()))
        );

        // Multi-row INSERT omitting id generates distinct valid UUID v4 values.
        let inserted = rows_of(
            sess.query_with_sql_dialect(
                "INSERT INTO w65_users (ext_id, name) VALUES (CAST('550E8400-E29B-41D4-A716-446655440000' AS UUID), 'Alice'), (NULL, 'Bob') RETURNING id, ext_id, name;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        assert_eq!(inserted.len(), 2);
        let id1 = match inserted[0].get("id") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected uuid string, got {other:?}"),
        };
        let id2 = match inserted[1].get("id") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected uuid string, got {other:?}"),
        };
        assert_ne!(id1, id2);
        assert_eq!(Uuid::parse_str(&id1).unwrap().hyphenated().to_string(), id1);
        assert_eq!(Uuid::parse_str(&id2).unwrap().hyphenated().to_string(), id2);
        assert_eq!(
            inserted[0].get("ext_id"),
            Some(&Value::String(
                "550e8400-e29b-41d4-a716-446655440000".to_string()
            ))
        );
        generated_ids = vec![id1, id2];

        // Explicit gen_random_uuid() call and UUID literal normalization.
        sess.query_with_sql_dialect(
            "INSERT INTO w65_users (id, ext_id, name) VALUES (gen_random_uuid(), UUID '6BA7B810-9DAD-11D1-80B4-00C04FD430C8', 'Carol');",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();

        // Negative controls.
        assert_eq!(
            sess.query_with_sql_dialect(
                "INSERT INTO w65_users (ext_id, name) VALUES ('not-a-uuid', 'Bad');",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::TypeError
        );
        assert_eq!(
            sess.query_with_sql_dialect(
                "CREATE TABLE bad_uuid_def (n BIGINT PRIMARY KEY DEFAULT gen_random_uuid());",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::TypeError
        );
        assert_eq!(
            sess.query_with_sql_dialect(
                "CREATE TABLE bad_def (id BIGINT PRIMARY KEY, n BIGINT DEFAULT 42);",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::UnsupportedFeature
        );

        sess.checkpoint().await.unwrap();
        engine.shutdown_and_wait().await;
    }

    // Encrypted reopen preserves is_uuid and default_gen_uuid metadata.
    let reopened = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    let sess = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();

    let after = rows_of(
        sess.query_with_sql_dialect(
            "INSERT INTO w65_users (name) VALUES ('Dave') RETURNING id;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    let id_dave = match after[0].get("id") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("expected uuid string, got {other:?}"),
    };
    assert!(!generated_ids.contains(&id_dave));
    assert!(Uuid::parse_str(&id_dave).is_ok());

    let bad_after = sess
        .query_with_sql_dialect(
            "INSERT INTO w65_users (ext_id, name) VALUES ('still-bad', 'Eve');",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_after.code, ErrorCode::TypeError);

    reopened.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn w65_jsonb_exists_scalar_string_jsonb_set_and_json_null_caveat() {
    let (_engine, sess) = open_mem().await;
    sess.query_with_sql_dialect(
        "CREATE TABLE w65_docs (_id TEXT PRIMARY KEY, payload JSONB);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    sess.query_with_sql_dialect(
        "INSERT INTO w65_docs (_id, payload) VALUES \
         ('str', CAST('\"foo\"' AS JSONB)), \
         ('num', CAST('42' AS JSONB)), \
         ('obj', CAST('{\"meta\":{\"tier\":\"std\"},\"tags\":[\"a\",\"b\"],\"a,b\":1}' AS JSONB)), \
         ('jnull', CAST('null' AS JSONB));",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();

    // Fix verification: PostgreSQL `?` returns true on matching scalar JSON string only.
    let q_str = rows_of(
        sess.query_with_sql_dialect(
            "SELECT payload ? 'foo' AS match_foo, payload ? 'bar' AS match_bar FROM w65_docs WHERE _id = 'str';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(q_str[0].get("match_foo"), Some(&Value::Bool(true)));
    assert_eq!(q_str[0].get("match_bar"), Some(&Value::Bool(false)));

    let q_num = rows_of(
        sess.query_with_sql_dialect(
            "SELECT payload ? '42' AS match_num FROM w65_docs WHERE _id = 'num';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(q_num[0].get("match_num"), Some(&Value::Bool(false)));

    // jsonb_set: nested replace, create_if_missing true/false, no intermediate object creation,
    // quoted comma key, empty path, array replace/negative/append/prepend.
    let set_rows = rows_of(
        sess.query_with_sql_dialect(
            "SELECT \
             jsonb_set(payload, '{meta,tier}', CAST('\"gold\"' AS JSONB)) -> 'meta' ->> 'tier' AS replaced, \
             jsonb_set(payload, '{meta,rank}', CAST('1' AS JSONB), true) -> 'meta' -> 'rank' AS created, \
             jsonb_set(payload, '{meta,rank}', CAST('1' AS JSONB), false) -> 'meta' ? 'rank' AS skipped, \
             jsonb_set(payload, '{missing_parent,leaf}', CAST('1' AS JSONB), true) ? 'missing_parent' AS no_mid, \
             jsonb_set(payload, '{\"a,b\"}', CAST('2' AS JSONB)) -> 'a,b' AS quoted_key, \
             jsonb_set(payload, '{}', CAST('99' AS JSONB)) ? 'meta' AS empty_path_noop, \
             jsonb_set(payload, '{tags,-1}', CAST('\"z\"' AS JSONB)) -> 'tags' ->> 1 AS arr_neg, \
             jsonb_set(payload, '{tags,9}', CAST('\"end\"' AS JSONB), true) -> 'tags' ->> 2 AS arr_append, \
             jsonb_set(payload, '{tags,-9}', CAST('\"head\"' AS JSONB), true) -> 'tags' ->> 0 AS arr_prepend, \
             jsonb_set(payload, '{tags,9}', CAST('\"end\"' AS JSONB), false) -> 'tags' -> 2 AS arr_no_create \
             FROM w65_docs WHERE _id = 'obj';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    let r = &set_rows[0];
    assert_eq!(r.get("replaced"), Some(&Value::String("gold".to_string())));
    assert_eq!(r.get("created"), Some(&Value::Int(1)));
    assert_eq!(r.get("skipped"), Some(&Value::Bool(false)));
    assert_eq!(r.get("no_mid"), Some(&Value::Bool(false)));
    assert_eq!(r.get("quoted_key"), Some(&Value::Int(2)));
    assert_eq!(r.get("empty_path_noop"), Some(&Value::Bool(true)));
    assert_eq!(r.get("arr_neg"), Some(&Value::String("z".to_string())));
    assert_eq!(r.get("arr_append"), Some(&Value::String("end".to_string())));
    assert_eq!(
        r.get("arr_prepend"),
        Some(&Value::String("head".to_string()))
    );
    assert_eq!(r.get("arr_no_create"), Some(&Value::Null));

    // Parameterized array path + UPDATE using jsonb_set.
    let mut upd_params = Params::new();
    upd_params.insert(
        "1".to_string(),
        Value::Array(vec![
            Value::String("meta".to_string()),
            Value::String("tier".to_string()),
        ]),
    );
    sess.query_with_sql_dialect(
        "UPDATE w65_docs SET payload = jsonb_set(payload, $1, CAST('\"platinum\"' AS JSONB)) WHERE _id = 'obj';",
        upd_params,
        SqlDialect::Postgres,
    )
    .await
    .unwrap();
    let after_upd = rows_of(
        sess.query_with_sql_dialect(
            "SELECT payload -> 'meta' ->> 'tier' AS tier FROM w65_docs WHERE _id = 'obj';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        after_upd[0].get("tier"),
        Some(&Value::String("platinum".to_string()))
    );

    // Wave 85 Track F (`Value::JsonNull`): CAST('null' AS JSONB) is distinct from SQL NULL.
    let jnull_is_null = rows_of(
        sess.query_with_sql_dialect(
            "SELECT _id FROM w65_docs WHERE _id = 'jnull' AND payload IS NULL;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(jnull_is_null.len(), 0);
    let jnull_not_null = rows_of(
        sess.query_with_sql_dialect(
            "SELECT _id FROM w65_docs WHERE _id = 'jnull' AND payload IS NOT NULL;",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(jnull_not_null.len(), 1);

    // Negative controls for jsonb_set.
    for (bad_sql, expected_code) in [
        (
            "SELECT jsonb_set(payload, '{a}') FROM w65_docs WHERE _id = 'obj';",
            ErrorCode::InvalidQuery,
        ),
        (
            "SELECT jsonb_set(payload, 'not-an-array', CAST('1' AS JSONB)) FROM w65_docs WHERE _id = 'obj';",
            ErrorCode::InvalidQuery,
        ),
        (
            "SELECT jsonb_set(payload, '{\"unclosed}', CAST('1' AS JSONB)) FROM w65_docs WHERE _id = 'obj';",
            ErrorCode::InvalidQuery,
        ),
        (
            "SELECT jsonb_set(payload, '{a,NULL}', CAST('1' AS JSONB)) FROM w65_docs WHERE _id = 'obj';",
            ErrorCode::InvalidQuery,
        ),
        (
            "SELECT jsonb_set(payload, '{a}', CAST('1' AS JSONB), 'yes') FROM w65_docs WHERE _id = 'obj';",
            ErrorCode::TypeError,
        ),
    ] {
        let err = sess
            .query_with_sql_dialect(bad_sql, Params::new(), SqlDialect::Postgres)
            .await
            .unwrap_err();
        assert_eq!(err.code, expected_code, "sql={bad_sql} err={err:?}");
    }
}

#[tokio::test]
async fn w65_select_for_update_variants_fail_closed_with_exact_clause_0a000() {
    let (_engine, sess) = open_mem().await;
    sess.query_with_sql_dialect(
        "CREATE TABLE w65_locks (id BIGINT PRIMARY KEY, val BIGINT);",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();

    for clause in [
        "FOR UPDATE",
        "FOR UPDATE NOWAIT",
        "FOR UPDATE SKIP LOCKED",
        "FOR SHARE",
        "FOR NO KEY UPDATE",
        "FOR KEY SHARE",
    ] {
        let err = sess
            .query_with_sql_dialect(
                &format!("SELECT id, val FROM w65_locks {clause};"),
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedFeature, "clause={clause}");
        assert_eq!(err.pg_sqlstate(), "0A000", "clause={clause}");
        assert!(
            err.message.contains(clause) && err.message.contains("ADR-0035"),
            "unexpected message for {clause}: {}",
            err.message
        );
    }
}
