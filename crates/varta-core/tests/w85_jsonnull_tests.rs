//! Wave 85 Track F: `Value::JsonNull` vs SQL `NULL`, reserved-key collision protection,
//! plain-JSON rendering, legacy canonical decoding, and encrypted backup/reopen roundtrip.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use uuid::Uuid;
use varta_core::{DurabilityMode, Engine, EngineConfig, SqlDialect};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{
    from_canonical_json_str, from_jsonb_str, to_canonical_json_string, to_plain_json_string,
    Limits, Value, TAG_JSON_NULL,
};

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

#[test]
fn json_null_codecs_legacy_and_reserved_key_collision_controls() {
    let lim = Limits::default();

    // Legacy canonical JSON bare `null` still decodes to SQL `Value::Null`.
    assert_eq!(from_canonical_json_str("null", &lim).unwrap(), Value::Null);
    assert_eq!(
        from_canonical_json_str(r#"{"a":null}"#, &lim).unwrap(),
        Value::Object(BTreeMap::from([("a".to_string(), Value::Null)]))
    );

    // Canonical sentinel roundtrips `Value::JsonNull` cleanly without colliding with SQL `NULL`.
    let enc = to_canonical_json_string(&Value::JsonNull).unwrap();
    assert_eq!(enc, format!(r#"{{"{TAG_JSON_NULL}":true}}"#));
    assert_eq!(
        from_canonical_json_str(&enc, &lim).unwrap(),
        Value::JsonNull
    );

    // External JSONB input decodes bare `null` recursively to `Value::JsonNull`.
    assert_eq!(from_jsonb_str("null", &lim).unwrap(), Value::JsonNull);
    let nested = from_jsonb_str(r#"{"a":null,"arr":[1,null,true]}"#, &lim).unwrap();
    assert_eq!(
        to_plain_json_string(&nested).unwrap(),
        r#"{"a":null,"arr":[1,null,true]}"#
    );
    assert!(!to_plain_json_string(&nested)
        .unwrap()
        .contains(TAG_JSON_NULL));

    // Multi-key user object containing `$varta_json_null` is preserved as an ordinary object.
    let multi = from_jsonb_str(r#"{"$varta_json_null":true,"extra":1}"#, &lim).unwrap();
    assert!(matches!(multi, Value::Object(ref m) if m.len() == 2));
    assert_eq!(
        from_canonical_json_str(&to_canonical_json_string(&multi).unwrap(), &lim).unwrap(),
        multi
    );

    // Single-key collision in external JSONB input MUST fail closed.
    for bad_ext in [
        r#"{"$varta_json_null":true}"#,
        r#"{"$varta_json_null":false}"#,
        r#"{"$varta_json_null":"yes"}"#,
    ] {
        assert!(
            from_jsonb_str(bad_ext, &lim).is_err(),
            "expected fail-closed on external collision: {bad_ext}"
        );
    }

    // Malformed canonical tag values MUST fail closed.
    for bad_canon in [
        r#"{"$varta_json_null":false}"#,
        r#"{"$varta_json_null":"true"}"#,
        r#"{"$varta_json_null":1}"#,
    ] {
        assert!(
            from_canonical_json_str(bad_canon, &lim).is_err(),
            "expected fail-closed on malformed tag: {bad_canon}"
        );
    }
}

#[tokio::test]
async fn json_null_sql_semantics_not_null_jsonb_set_and_encrypted_reopen() {
    let root = std::env::temp_dir().join(format!("varta_w85_jnull_{}", Uuid::new_v4()));
    let key = EncryptionKey::generate();

    {
        let eng = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: root.clone(),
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
        let pw = SecretString::new("Wave85JsonNull#2026");
        eng.bootstrap_owner("owner", &pw).unwrap();
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw,
            })
            .await
            .unwrap();

        sess.query_with_sql_dialect(
            "CREATE TABLE jn (_id TEXT PRIMARY KEY, doc JSONB NOT NULL);",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();

        // JSON null satisfies NOT NULL; SQL NULL is rejected.
        sess.query_with_sql_dialect(
            "INSERT INTO jn (_id, doc) VALUES ('top', CAST('null' AS JSONB));",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();
        assert!(sess
            .query_with_sql_dialect(
                "INSERT INTO jn (_id, doc) VALUES ('bad', CAST(NULL AS JSONB));",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .is_err());
        sess.query_with_sql_dialect(
            "INSERT INTO jn (_id, doc) VALUES ('obj', CAST('{\"a\":1,\"n\":null}' AS JSONB));",
            Params::new(),
            SqlDialect::Postgres,
        )
        .await
        .unwrap();

        // jsonb_set with JSON null inserts `"a": null` instead of returning SQL NULL.
        let r_set = rows_of(
            sess.query_with_sql_dialect(
                "SELECT jsonb_set(doc, '{a}', CAST('null' AS JSONB)) AS out FROM jn WHERE _id = 'obj';",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        let out_val = r_set[0].get("out").unwrap();
        assert_eq!(
            to_plain_json_string(out_val).unwrap(),
            r#"{"a":null,"n":null}"#
        );

        // jsonb_set with SQL NULL still propagates SQL NULL.
        let r_sql_null = rows_of(
            sess.query_with_sql_dialect(
                "SELECT jsonb_set(doc, '{a}', NULL) AS out FROM jn WHERE _id = 'obj';",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        assert_eq!(r_sql_null[0].get("out"), Some(&Value::Null));

        // Reserved single-key collision rejected via SQL CAST.
        assert!(sess
            .query_with_sql_dialect(
                "SELECT CAST('{\"$varta_json_null\":true}' AS JSONB);",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .is_err());

        // Missing key vs explicit JSON null (via WHERE predicates supported by SQL parser).
        let n_is_null = rows_of(
            sess.query_with_sql_dialect(
                "SELECT _id FROM jn WHERE _id = 'obj' AND (doc -> 'n') IS NULL;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        let m_is_null = rows_of(
            sess.query_with_sql_dialect(
                "SELECT _id FROM jn WHERE _id = 'obj' AND (doc -> 'missing') IS NULL;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        let cmp = rows_of(
            sess.query_with_sql_dialect(
                "SELECT doc ->> 'n' AS n_txt, doc ? 'n' AS has_n, doc @> CAST('{\"n\":null}' AS JSONB) AS contains_n FROM jn WHERE _id = 'obj';",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        assert_eq!(n_is_null.len(), 0);
        assert_eq!(m_is_null.len(), 1);
        assert_eq!(cmp[0].get("n_txt"), Some(&Value::Null));
        assert_eq!(cmp[0].get("has_n"), Some(&Value::Bool(true)));
        assert_eq!(cmp[0].get("contains_n"), Some(&Value::Bool(true)));

        // Top-level JSON null equality.
        let top_is_null = rows_of(
            sess.query_with_sql_dialect(
                "SELECT _id FROM jn WHERE _id = 'top' AND doc IS NULL;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        let top_eq_jnull = rows_of(
            sess.query_with_sql_dialect(
                "SELECT _id FROM jn WHERE _id = 'top' AND doc = CAST('null' AS JSONB);",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
        );
        assert_eq!(top_is_null.len(), 0);
        assert_eq!(top_eq_jnull.len(), 1);

        drop(sess);
        eng.shutdown_and_wait().await;
    }

    // Encrypted reopen preserves distinction between `Value::JsonNull` and SQL `Value::Null`.
    let eng2 = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: root.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    let pw = SecretString::new("Wave85JsonNull#2026");
    let sess2 = eng2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();
    let after = rows_of(
        sess2
            .query_with_sql_dialect(
                "SELECT _id, doc FROM jn WHERE _id = 'top' AND doc IS NOT NULL;",
                Params::new(),
                SqlDialect::Postgres,
            )
            .await
            .unwrap(),
    );
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].get("doc"), Some(&Value::JsonNull));
    drop(sess2);
    eng2.shutdown_and_wait().await;

    let _ = std::fs::remove_dir_all(&root);
}
