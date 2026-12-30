//! Wave 64 Addendum-002 Track B: Native PostgreSQL `JSONB` vertical slice.
//!
//! Tests native pipeline execution (`varta-sql -> varta-ir -> varta-query -> varta-txn ->
//! varta-storage`) without SQL string rewriting:
//! - `CREATE TABLE ... (payload JSONB)` + `information_schema.columns` (`udt_name = 'jsonb'`)
//! - `CAST(... AS JSONB)` normalization & fail-closed rejection of malformed JSON/duplicates/NaN
//! - Native IR AST verification for `->`, `->>`, `@>`, `?`, and `CAST(... AS JSONB)`
//! - `->`, `->>` chained left-assoc extraction, object keys, positive/negative array indices,
//!   missing keys, out-of-bounds, non-container target, and SQL `NULL` propagation
//! - `@>` recursive object containment, order-independent array subset containment, scalar-in-array
//!   exception, object-in-array wrapping rule, numeric equivalence, and `NULL` propagation
//! - `?` top-level object key existence (including JSON `null` value) and array string-element
//!   existence (excluding numeric coercion), plus 3VL `NOT` and `NULL` propagation
//! - Parameterized `JSONB` inserts and queries via `Params`
//! - Native vs PostgreSQL dialect handling of bare uncast string literals on `JSONB` columns
//! - Encrypted disk persistence + `checkpoint()` + `shutdown_and_wait()` + reopen parity
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;

use uuid::Uuid;
use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage, SqlDialect};
use varta_ir::{IrStage, IrStatement};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_sql::parse_sql_to_ir;
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, Value};
use varta_vql::{BinaryOp, CastType, Expr, ValueExpr, VqlLimits};

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

async fn open_mem() -> (Engine, varta_core::Session) {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pw = SecretString::new("Wave64Jsonb#2026");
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

#[test]
fn wave64_jsonb_parses_into_native_ir_left_assoc_without_rewriting() {
    let stmt = parse_sql_to_ir(
        "SELECT payload -> 'meta' ->> 'tier' AS tier FROM docs WHERE payload @> CAST('{\"a\":1}' AS JSONB) AND payload ? 'meta';",
        &VqlLimits::default(),
    )
    .unwrap();
    let IrStatement::Query(q) = stmt else {
        panic!("expected IrStatement::Query");
    };
    let proj_expr = q
        .stages
        .iter()
        .find_map(|s| match s {
            IrStage::Project(items) => items[0].expr.as_ref(),
            _ => None,
        })
        .expect("projection expression");
    assert!(matches!(
        proj_expr,
        ValueExpr::Binary {
            op: BinaryOp::JsonGetText,
            lhs,
            rhs,
        } if matches!(
            lhs.as_ref(),
            ValueExpr::Binary {
                op: BinaryOp::JsonGet,
                lhs: inner_lhs,
                rhs: inner_rhs,
            } if matches!(inner_lhs.as_ref(), ValueExpr::Field(f) if f == "payload")
                && matches!(inner_rhs.as_ref(), ValueExpr::Literal(Value::String(k)) if k == "meta")
        ) && matches!(rhs.as_ref(), ValueExpr::Literal(Value::String(k)) if k == "tier")
    ));

    let filter = q
        .stages
        .iter()
        .find_map(|s| match s {
            IrStage::Filter(e) => Some(e),
            _ => None,
        })
        .expect("filter");
    let Expr::And(parts) = filter else {
        panic!("expected AND filter, got {filter:?}");
    };
    assert_eq!(parts.len(), 2);
    assert!(matches!(
        &parts[0],
        Expr::CompareExpr {
            lhs: ValueExpr::Binary {
                op: BinaryOp::JsonContains,
                rhs,
                ..
            },
            ..
        } if matches!(rhs.as_ref(), ValueExpr::Cast { target: CastType::Jsonb, .. })
    ));
    assert!(matches!(
        &parts[1],
        Expr::CompareExpr {
            lhs: ValueExpr::Binary {
                op: BinaryOp::JsonKeyExists,
                ..
            },
            ..
        }
    ));
}

#[tokio::test]
async fn wave64_jsonb_ddl_cast_operators_null_vs_missing_and_negatives() {
    let (_engine, sess) = open_mem().await;
    sess.query_with_language(
        "CREATE TABLE w64_docs (_id TEXT PRIMARY KEY, payload JSONB);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Verify metadata exposes JSONB as udt_name = 'jsonb'.
    let meta_rows = rows_of(
        sess.query_with_sql_dialect(
            "SELECT column_name, udt_name FROM information_schema.columns WHERE table_name = 'w64_docs' AND column_name = 'payload';",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap(),
    );
    assert_eq!(meta_rows.len(), 1);
    assert_eq!(
        meta_rows[0].get("udt_name"),
        Some(&Value::String("jsonb".to_string()))
    );

    // Insert diverse JSONB values via explicit CAST(... AS JSONB).
    sess.query_with_language(
        "INSERT INTO w64_docs (_id, payload) VALUES ('d1', CAST('{\"b\":2,\"a\":1,\"meta\":{\"tier\":\"gold\",\"level\":3},\"tags\":[\"vip\",\"beta\"],\"objs\":[{\"k\":\"v\",\"extra\":9}]}' AS JSONB));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO w64_docs (_id, payload) VALUES ('null_key', CAST('{\"a\":null,\"nums\":[1,2,3]}' AS JSONB));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO w64_docs (_id, payload) VALUES ('arr', CAST('[\"x\",\"y\",1]' AS JSONB));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO w64_docs (_id, payload) VALUES ('scalar', CAST('42' AS JSONB));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO w64_docs (_id, payload) VALUES ('sql_null', CAST(NULL AS JSONB));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO w64_docs (_id, payload) VALUES ('precision', CAST('{\"n\":9007199254740993}' AS JSONB));",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Native SQL rejects bare uncast string literals for JSONB columns; PG dialect parses strictly.
    let native_uncast_err = sess
        .query_with_sql_dialect(
            "INSERT INTO w64_docs (_id, payload) VALUES ('bad_native', '{\"x\":1}');",
            Params::new(),
            SqlDialect::Native,
        )
        .await
        .unwrap_err();
    assert_eq!(native_uncast_err.code, ErrorCode::TypeError);

    sess.query_with_sql_dialect(
        "INSERT INTO w64_docs (_id, payload) VALUES ('pg_lit', '{\"x\":10}');",
        Params::new(),
        SqlDialect::Postgres,
    )
    .await
    .unwrap();

    // Malformed JSON, duplicate keys, trailing garbage, and NaN fail closed.
    for (label, sql, dialect, expected) in [
        (
            "malformed_cast",
            "INSERT INTO w64_docs (_id, payload) VALUES ('e1', CAST('{bad' AS JSONB));",
            SqlDialect::Native,
            ErrorCode::InvalidQuery,
        ),
        (
            "duplicate_keys",
            "INSERT INTO w64_docs (_id, payload) VALUES ('e2', CAST('{\"a\":1,\"a\":2}' AS JSONB));",
            SqlDialect::Native,
            ErrorCode::InvalidQuery,
        ),
        (
            "trailing_chars",
            "INSERT INTO w64_docs (_id, payload) VALUES ('e3', CAST('{\"a\":1} trailing' AS JSONB));",
            SqlDialect::Native,
            ErrorCode::InvalidQuery,
        ),
        (
            "nan_literal",
            "INSERT INTO w64_docs (_id, payload) VALUES ('e4', CAST('{\"a\":NaN}' AS JSONB));",
            SqlDialect::Native,
            ErrorCode::InvalidQuery,
        ),
        (
            "plain_unquoted",
            "INSERT INTO w64_docs (_id, payload) VALUES ('e5', CAST('hello' AS JSONB));",
            SqlDialect::Native,
            ErrorCode::InvalidQuery,
        ),
        (
            "pg_malformed_lit",
            "INSERT INTO w64_docs (_id, payload) VALUES ('e6', '{not-json');",
            SqlDialect::Postgres,
            ErrorCode::InvalidQuery,
        ),
    ] {
        let err = sess
            .query_with_sql_dialect(sql, Params::new(), dialect)
            .await
            .unwrap_err();
        assert_eq!(err.code, expected, "case {label} got {err:?}");
    }

    // Chained -> / ->> on nested object and array (including positive, negative, OOB, non-container).
    let rows = rows_of(
        sess.query_with_language(
            "SELECT payload -> 'meta' ->> 'tier' AS tier, payload -> 'meta' -> 'level' AS lvl, payload -> 'tags' ->> 0 AS first_tag, payload -> 'tags' ->> -1 AS last_tag, payload -> 'tags' -> 9 AS oob_pos, payload -> 'tags' -> -9 AS oob_neg, payload -> 'missing' AS miss_obj, payload ->> 'missing' AS miss_txt, payload -> 0 AS non_arr_idx FROM w64_docs WHERE _id = 'd1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("tier"),
        Some(&Value::String("gold".to_string()))
    );
    assert_eq!(rows[0].get("lvl"), Some(&Value::Int(3)));
    assert_eq!(
        rows[0].get("first_tag"),
        Some(&Value::String("vip".to_string()))
    );
    assert_eq!(
        rows[0].get("last_tag"),
        Some(&Value::String("beta".to_string()))
    );
    assert_eq!(rows[0].get("oob_pos"), Some(&Value::Null));
    assert_eq!(rows[0].get("oob_neg"), Some(&Value::Null));
    assert_eq!(rows[0].get("miss_obj"), Some(&Value::Null));
    assert_eq!(rows[0].get("miss_txt"), Some(&Value::Null));
    assert_eq!(rows[0].get("non_arr_idx"), Some(&Value::Null));

    // Normalized key-order equality regardless of input JSON field order.
    let eq_rows = rows_of(
        sess.query_with_language(
            "SELECT _id FROM w64_docs WHERE payload -> 'meta' = CAST('{\"level\":3,\"tier\":\"gold\"}' AS JSONB);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(eq_rows.len(), 1);
    assert_eq!(
        eq_rows[0].get("_id"),
        Some(&Value::String("d1".to_string()))
    );

    // Null key vs missing key: ? and @> distinguish {"a": null} from {}; ->> returns SQL NULL for both.
    let null_rows = rows_of(
        sess.query_with_language(
            "SELECT payload ? 'a' AS has_a, payload ? 'b' AS has_b, payload -> 'a' AS val_a, payload ->> 'a' AS txt_a, payload -> 'b' AS val_b, payload ->> 'b' AS txt_b, payload @> CAST('{\"a\":null}' AS JSONB) AS contains_null_a, payload @> CAST('{\"b\":null}' AS JSONB) AS contains_null_b, payload -> 'nums' @> CAST('2' AS JSONB) AS arr_scalar, payload -> 'nums' @> CAST('[3,1]' AS JSONB) AS arr_subset, payload -> 'nums' ? '1' AS arr_num_key FROM w64_docs WHERE _id = 'null_key';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(null_rows.len(), 1);
    assert_eq!(null_rows[0].get("has_a"), Some(&Value::Bool(true)));
    assert_eq!(null_rows[0].get("has_b"), Some(&Value::Bool(false)));
    assert_eq!(null_rows[0].get("val_a"), Some(&Value::JsonNull));
    assert_eq!(null_rows[0].get("txt_a"), Some(&Value::Null));
    assert_eq!(null_rows[0].get("val_b"), Some(&Value::Null));
    assert_eq!(null_rows[0].get("txt_b"), Some(&Value::Null));
    assert_eq!(
        null_rows[0].get("contains_null_a"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        null_rows[0].get("contains_null_b"),
        Some(&Value::Bool(false))
    );
    assert_eq!(null_rows[0].get("arr_scalar"), Some(&Value::Bool(true)));
    assert_eq!(null_rows[0].get("arr_subset"), Some(&Value::Bool(true)));
    assert_eq!(null_rows[0].get("arr_num_key"), Some(&Value::Bool(false)));

    // @> object-in-array requires array wrapping in PostgreSQL; numeric equivalence respects precision.
    let contain_rows = rows_of(
        sess.query_with_language(
            "SELECT payload -> 'objs' @> CAST('[{\"k\":\"v\"}]' AS JSONB) AS wrapped_ok, payload -> 'objs' @> CAST('{\"k\":\"v\"}' AS JSONB) AS bare_obj_false, payload -> 'meta' @> CAST('{\"level\":3.0}' AS JSONB) AS num_eq FROM w64_docs WHERE _id = 'd1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(contain_rows[0].get("wrapped_ok"), Some(&Value::Bool(true)));
    assert_eq!(
        contain_rows[0].get("bare_obj_false"),
        Some(&Value::Bool(false))
    );
    assert_eq!(contain_rows[0].get("num_eq"), Some(&Value::Bool(true)));

    let prec_rows = rows_of(
        sess.query_with_language(
            "SELECT payload @> CAST('{\"n\":9007199254740992.0}' AS JSONB) AS imprecise_false FROM w64_docs WHERE _id = 'precision';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        prec_rows[0].get("imprecise_false"),
        Some(&Value::Bool(false))
    );

    // Array ? checks string elements only; scalar non-container returns false for ? and NULL for ->.
    let arr_scalar_rows = rows_of(
        sess.query_with_language(
            "SELECT _id, payload ? 'x' AS has_x, payload ? '1' AS has_num_str, payload -> 'k' AS get_k FROM w64_docs WHERE _id = 'arr' OR _id = 'scalar' ORDER BY _id;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(arr_scalar_rows.len(), 2);
    assert_eq!(arr_scalar_rows[0].get("has_x"), Some(&Value::Bool(true)));
    assert_eq!(
        arr_scalar_rows[0].get("has_num_str"),
        Some(&Value::Bool(false))
    );
    assert_eq!(arr_scalar_rows[0].get("get_k"), Some(&Value::Null));
    assert_eq!(arr_scalar_rows[1].get("has_x"), Some(&Value::Bool(false)));
    assert_eq!(arr_scalar_rows[1].get("get_k"), Some(&Value::Null));

    // SQL NULL propagation and 3VL NOT behavior.
    let sql_null_rows = rows_of(
        sess.query_with_language(
            "SELECT payload -> 'a' AS g, payload ->> 'a' AS gt, payload @> CAST('{\"a\":1}' AS JSONB) AS c, payload ? 'a' AS e FROM w64_docs WHERE _id = 'sql_null';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(sql_null_rows[0].get("g"), Some(&Value::Null));
    assert_eq!(sql_null_rows[0].get("gt"), Some(&Value::Null));
    assert_eq!(sql_null_rows[0].get("c"), Some(&Value::Null));
    assert_eq!(sql_null_rows[0].get("e"), Some(&Value::Null));

    let not_null_filter = rows_of(
        sess.query_with_language(
            "SELECT _id FROM w64_docs WHERE _id = 'sql_null' AND NOT (payload ? 'a');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert!(not_null_filter.is_empty());

    // Invalid RHS operand types fail closed with TypeError.
    let bad_rhs_arrow = sess
        .query_with_language(
            "SELECT payload -> true AS bad FROM w64_docs WHERE _id = 'd1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_rhs_arrow.code, ErrorCode::TypeError);

    let bad_rhs_exists = sess
        .query_with_language(
            "SELECT payload ? 123 AS bad FROM w64_docs WHERE _id = 'd1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_rhs_exists.code, ErrorCode::TypeError);

    // WHERE using @>, ?, and chained -> ->> together.
    let filtered = rows_of(
        sess.query_with_language(
            "SELECT _id FROM w64_docs WHERE payload ? 'meta' AND payload @> CAST('{\"meta\":{\"tier\":\"gold\"}}' AS JSONB) AND payload -> 'meta' ->> 'tier' = 'gold';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(filtered.len(), 1);
    assert_eq!(
        filtered[0].get("_id"),
        Some(&Value::String("d1".to_string()))
    );

    // UPDATE using native -> extraction and CAST(... AS JSONB).
    sess.query_with_language(
        "UPDATE w64_docs SET payload = payload -> 'meta' WHERE _id = 'd1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let updated = rows_of(
        sess.query_with_language(
            "SELECT payload ->> 'tier' AS tier FROM w64_docs WHERE _id = 'd1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        updated[0].get("tier"),
        Some(&Value::String("gold".to_string()))
    );
}

#[tokio::test]
async fn wave64_jsonb_params_and_encrypted_checkpoint_reopen() {
    let dir = std::env::temp_dir().join(format!("varta_w64_jsonb_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let key = EncryptionKey::generate();
    let pw = SecretString::new("Wave64Persist#2026");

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

        sess.query_with_language(
            "CREATE TABLE w64_events (_id TEXT PRIMARY KEY, body JSONB NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        let mut meta = BTreeMap::new();
        meta.insert("tier".to_string(), Value::String("platinum".to_string()));
        meta.insert("region".to_string(), Value::String("id-jk".to_string()));
        let mut body = BTreeMap::new();
        body.insert("meta".to_string(), Value::Object(meta));
        body.insert(
            "tags".to_string(),
            Value::Array(vec![
                Value::String("fx".to_string()),
                Value::String("vip".to_string()),
            ]),
        );

        let mut ins_params = Params::new();
        ins_params.insert("1".to_string(), Value::String("ev1".to_string()));
        ins_params.insert("2".to_string(), Value::Object(body));
        sess.query_with_language(
            "INSERT INTO w64_events (_id, body) VALUES ($1, $2);",
            ins_params,
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        let mut cast_params = Params::new();
        cast_params.insert("1".to_string(), Value::String("ev2".to_string()));
        cast_params.insert(
            "2".to_string(),
            Value::String("{\"meta\":{\"tier\":\"silver\"},\"empty\":null}".to_string()),
        );
        sess.query_with_language(
            "INSERT INTO w64_events (_id, body) VALUES ($1, CAST($2 AS JSONB));",
            cast_params,
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Parameterized bad JSON string via CAST($2 AS JSONB) fails closed.
        let mut bad_params = Params::new();
        bad_params.insert("1".to_string(), Value::String("ev_bad".to_string()));
        bad_params.insert("2".to_string(), Value::String("{bad".to_string()));
        let bad_err = sess
            .query_with_language(
                "INSERT INTO w64_events (_id, body) VALUES ($1, CAST($2 AS JSONB));",
                bad_params,
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(bad_err.code, ErrorCode::InvalidQuery);

        sess.checkpoint().await.unwrap();
        engine.shutdown_and_wait().await;
    }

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

    let mut q_params = Params::new();
    let mut needle = BTreeMap::new();
    needle.insert("tier".to_string(), Value::String("platinum".to_string()));
    let mut outer = BTreeMap::new();
    outer.insert("meta".to_string(), Value::Object(needle));
    q_params.insert("1".to_string(), Value::Object(outer));
    q_params.insert("2".to_string(), Value::String("tags".to_string()));
    q_params.insert("3".to_string(), Value::Int(-1));

    let rows = rows_of(
        sess.query_with_language(
            "SELECT _id, body -> 'meta' ->> 'region' AS region, body -> 'tags' ->> $3 AS last_tag FROM w64_events WHERE body @> $1 AND body ? $2;",
            q_params,
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("_id"), Some(&Value::String("ev1".to_string())));
    assert_eq!(
        rows[0].get("region"),
        Some(&Value::String("id-jk".to_string()))
    );
    assert_eq!(
        rows[0].get("last_tag"),
        Some(&Value::String("vip".to_string()))
    );

    let ev2_rows = rows_of(
        sess.query_with_language(
            "SELECT body ? 'empty' AS has_empty, body ->> 'empty' AS empty_txt FROM w64_events WHERE _id = 'ev2';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(ev2_rows.len(), 1);
    assert_eq!(ev2_rows[0].get("has_empty"), Some(&Value::Bool(true)));
    assert_eq!(ev2_rows[0].get("empty_txt"), Some(&Value::Null));

    reopened.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&dir);
}
