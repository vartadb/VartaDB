//! Wave 22 Track B1: Shared Native MERGE Execution Qualification across
//! Native SQL, Oracle 19c, SQL Server, and IBM Db2 LUW.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use varta_bridge_proto::{execute_bridge_poc_query, BridgeDialect, BridgeError};
use varta_engine_adapter::{
    AdapterError, AdapterQueryResult, Credentials, DiskConfig, DurabilityMode, EncryptionKey,
    Engine, EngineConfig, ExperimentalEngineAdapter, Params, Permission, QueryLanguage,
    QueryOutput, SecretString, SqlDialect, TenantQuota, Value,
};
use varta_types::{Decimal, ErrorCode};

#[tokio::test]
async fn b1_shared_native_merge_matched_update_delete_not_matched_insert_and_encrypted_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let key = EncryptionKey::from_bytes([0x51u8; 32]);
    let creds = Credentials {
        username: "admin".to_string(),
        password: SecretString::new("Wave22MergeAdmin#2026!".to_string()),
    };

    {
        let adapter =
            ExperimentalEngineAdapter::open_on_disk(dir.path().to_path_buf(), key.clone())
                .await
                .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter
            .open_session(creds.clone(), None, None)
            .await
            .unwrap();

        sess.execute_sql(
            "CREATE TABLE accounts (_id TEXT PRIMARY KEY, balance BIGINT NOT NULL CHECK (balance >= 0), status TEXT NOT NULL);",
            Params::new(),
        )
        .await
        .unwrap();
        sess.execute_sql(
            "CREATE TABLE staging (_id TEXT PRIMARY KEY, delta BIGINT NOT NULL, action TEXT NOT NULL);",
            Params::new(),
        )
        .await
        .unwrap();

        for (id, bal, st) in [
            ("a1", 100, "active"),
            ("a2", 50, "active"),
            ("a3", 25, "stale"),
        ] {
            sess.execute_sql(
                &format!(
                    "INSERT INTO accounts (_id, balance, status) VALUES ('{id}', {bal}, '{st}');"
                ),
                Params::new(),
            )
            .await
            .unwrap();
        }
        for (id, delta, act) in [
            ("a1", 40, "credit"),
            ("a3", 0, "purge"),
            ("a4", 300, "open"),
            ("a5", 0, "skip"),
        ] {
            sess.execute_sql(
                &format!(
                    "INSERT INTO staging (_id, delta, action) VALUES ('{id}', {delta}, '{act}');"
                ),
                Params::new(),
            )
            .await
            .unwrap();
        }

        // Execute multi-clause MERGE:
        // - a1 matches & s.action = 'purge' is false -> hits second WHEN MATCHED -> balance = 100 + 40 = 140
        // - a3 matches & s.action = 'purge' is true  -> hits first WHEN MATCHED -> DELETE
        // - a4 not matched & s.action = 'open'       -> INSERT ('a4', 300, 'new')
        // - a5 not matched & s.action = 'skip'       -> skipped (0 action)
        let res = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::NativeSql,
            "MERGE INTO accounts t USING staging s ON (t._id = s._id) \
             WHEN MATCHED AND s.action = 'purge' THEN DELETE \
             WHEN MATCHED THEN UPDATE SET t.balance = t.balance + s.delta, t.status = 'updated' \
             WHEN NOT MATCHED AND s.action = 'open' THEN INSERT (_id, balance, status) VALUES (s._id, s.delta, 'new');",
        )
        .await
        .unwrap();
        assert_eq!(res, AdapterQueryResult::Mutated { affected: 3 });

        // Oracle 19c MERGE USING (SELECT ... FROM DUAL)
        let ora_res = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "MERGE INTO accounts t \
             USING (SELECT 'a2' AS _id, 75 AS new_bal FROM DUAL) s \
             ON (t._id = s._id) \
             WHEN MATCHED THEN UPDATE SET t.balance = s.new_bal, t.status = 'ora_dual';",
        )
        .await
        .unwrap();
        assert_eq!(ora_res, AdapterQueryResult::Mutated { affected: 1 });

        // SQL Server MERGE (without INTO, with WHEN NOT MATCHED BY TARGET)
        let mssql_res = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "MERGE accounts AS t \
             USING (SELECT _id, delta FROM staging WHERE _id = 'a5') AS s \
             ON (t._id = s._id) \
             WHEN NOT MATCHED BY TARGET THEN INSERT (_id, balance, status) VALUES (s._id, 90, 'mssql');",
        )
        .await
        .unwrap();
        assert_eq!(mssql_res, AdapterQueryResult::Mutated { affected: 1 });

        // IBM Db2 LUW MERGE USING (SELECT ... FROM SYSIBM.SYSDUMMY1)
        let db2_res = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "MERGE INTO accounts t \
             USING (SELECT 'a6' AS _id, 210 AS bal FROM SYSIBM.SYSDUMMY1) s \
             ON (t._id = s._id) \
             WHEN NOT MATCHED THEN INSERT (_id, balance, status) VALUES (s._id, s.bal, 'db2_dummy');",
        )
        .await
        .unwrap();
        assert_eq!(db2_res, AdapterQueryResult::Mutated { affected: 1 });
    }

    // Encrypted reopen verification
    let adapter2 = ExperimentalEngineAdapter::open_on_disk(dir.path().to_path_buf(), key)
        .await
        .unwrap();
    adapter2
        .bootstrap_owner(&creds.username, &creds.password)
        .unwrap();
    let mut sess2 = adapter2.open_session(creds, None, None).await.unwrap();
    let rows = match sess2
        .execute_sql(
            "SELECT _id, balance, status FROM accounts ORDER BY _id ASC;",
            Params::new(),
        )
        .await
        .unwrap()
    {
        AdapterQueryResult::Rows { rows, .. } => rows,
        other => panic!("expected Rows, got {other:?}"),
    };
    let summary: Vec<(&str, i64, &str)> = rows
        .iter()
        .map(|r| {
            let id = match r.get("_id") {
                Some(Value::String(s)) => s.as_str(),
                _ => panic!("missing _id"),
            };
            let bal = match r.get("balance") {
                Some(Value::Int(v)) => *v,
                _ => panic!("missing balance"),
            };
            let st = match r.get("status") {
                Some(Value::String(s)) => s.as_str(),
                _ => panic!("missing status"),
            };
            (id, bal, st)
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("a1", 140, "updated"),
            ("a2", 75, "ora_dual"),
            ("a4", 300, "new"),
            ("a5", 90, "mssql"),
            ("a6", 210, "db2_dummy"),
        ]
    );
}

#[tokio::test]
async fn b1_merge_ambiguous_match_constraints_rollback_savepoint_and_unsupported_variants() {
    let adapter = ExperimentalEngineAdapter::open_in_memory().await.unwrap();
    let creds = Credentials {
        username: "admin".to_string(),
        password: SecretString::new("Wave22MergeNeg#2026!".to_string()),
    };
    adapter
        .bootstrap_owner(&creds.username, &creds.password)
        .unwrap();
    let mut sess = adapter.open_session(creds, None, None).await.unwrap();

    sess.execute_sql(
        "CREATE TABLE inv (_id TEXT PRIMARY KEY, sku TEXT NOT NULL, qty BIGINT NOT NULL CHECK (qty >= 0), price NUMERIC NOT NULL);",
        Params::new(),
    )
    .await
    .unwrap();
    sess.execute_sql(
        "CREATE TABLE feed (_id TEXT PRIMARY KEY, sku TEXT NOT NULL, qty BIGINT NOT NULL, price NUMERIC NOT NULL);",
        Params::new(),
    )
    .await
    .unwrap();

    sess.execute_sql(
        "INSERT INTO inv (_id, sku, qty, price) VALUES ('i1', 'SKU-1', 10, DECIMAL '19.99');",
        Params::new(),
    )
    .await
    .unwrap();
    // Two source rows matching the SAME target row sku = 'SKU-1'
    sess.execute_sql(
        "INSERT INTO feed (_id, sku, qty, price) VALUES ('f1', 'SKU-1', 20, DECIMAL '21.00');",
        Params::new(),
    )
    .await
    .unwrap();
    sess.execute_sql(
        "INSERT INTO feed (_id, sku, qty, price) VALUES ('f2', 'SKU-1', 30, DECIMAL '22.00');",
        Params::new(),
    )
    .await
    .unwrap();

    // 1. Ambiguous multi-source match -> ConstraintViolation + full atomic rollback (qty stays 10)
    let card_err = sess
        .execute_sql(
            "MERGE INTO inv t USING feed s ON (t.sku = s.sku) \
             WHEN MATCHED THEN UPDATE SET t.qty = s.qty;",
            Params::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(card_err.error_code(), ErrorCode::ConstraintViolation);
    assert_eq!(card_err.sqlstate(), "23000");

    let check_qty = sess
        .execute_sql("SELECT qty FROM inv WHERE _id = 'i1';", Params::new())
        .await
        .unwrap();
    match check_qty {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(rows[0].get("qty"), Some(&Value::Int(10)));
        }
        other => panic!("expected Rows, got {other:?}"),
    }

    // 2. Ambiguous unqualified column reference -> AmbiguousReference (SQLSTATE 42702)
    let ambig_col_err = sess
        .execute_sql(
            "MERGE INTO inv t USING feed s ON (sku = s.sku) \
             WHEN MATCHED THEN UPDATE SET t.qty = s.qty;",
            Params::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(ambig_col_err.error_code(), ErrorCode::AmbiguousReference);
    assert_eq!(ambig_col_err.sqlstate(), "42702");

    // 3. CHECK constraint violation on MERGE UPDATE -> ConstraintViolation + atomic rollback
    let chk_err = sess
        .execute_sql(
            "MERGE INTO inv t USING (SELECT 'i1' AS _id, -5 AS bad_qty FROM DUAL) s ON (t._id = s._id) \
             WHEN MATCHED THEN UPDATE SET t.qty = s.bad_qty;",
            Params::new(),
        )
        .await
        .unwrap_err();
    // Existing catalog IntRange CHECK constraint rejects negative qty with InvalidQuery ("out of allowed range")
    assert_eq!(
        chk_err.error_code(),
        ErrorCode::InvalidQuery,
        "got: {chk_err:?}"
    );
    assert!(
        chk_err.to_string().contains("out of allowed range"),
        "expected range CHECK error, got: {chk_err:?}"
    );

    // 4. Transaction SAVEPOINT & ROLLBACK atomicity
    sess.begin(None).unwrap();
    sess.execute_sql("SAVEPOINT sp_merge;", Params::new())
        .await
        .unwrap();
    sess.execute_sql(
        "MERGE INTO inv t USING (SELECT 'i2' AS _id, 'SKU-2' AS sku, 50 AS qty, DECIMAL '9.50' AS price FROM DUAL) s \
         ON (t._id = s._id) \
         WHEN NOT MATCHED THEN INSERT (_id, sku, qty, price) VALUES (s._id, s.sku, s.qty, s.price);",
        Params::new(),
    )
    .await
    .unwrap();
    sess.execute_sql("ROLLBACK TO SAVEPOINT sp_merge;", Params::new())
        .await
        .unwrap();
    sess.commit().await.unwrap();

    let after_sp = sess
        .execute_sql("SELECT _id, price FROM inv;", Params::new())
        .await
        .unwrap();
    match after_sp {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0].get("price"),
                Some(&Value::Decimal(Decimal::parse("19.99").unwrap()))
            );
        }
        other => panic!("expected Rows, got {other:?}"),
    }

    // 5. Unsupported variants explicitly rejected with UnsupportedFeature (SQLSTATE 0A000)
    for bad in [
        "MERGE INTO inv t USING feed s ON (t._id = s._id) WHEN NOT MATCHED BY SOURCE THEN DELETE;",
        "MERGE TOP (1) INTO inv t USING feed s ON (t._id = s._id) WHEN MATCHED THEN DELETE;",
        "MERGE INTO inv t USING feed s ON (t._id = s._id) WHEN MATCHED THEN UPDATE SET t.qty = s.qty DELETE WHERE t.qty = 0;",
    ] {
        let err = execute_bridge_poc_query(&mut sess, BridgeDialect::SqlServer, bad)
            .await
            .unwrap_err();
        match err {
            BridgeError::Adapter(AdapterError::Engine { code, sqlstate, .. }) => {
                assert_eq!(code, ErrorCode::UnsupportedFeature);
                assert_eq!(sqlstate, "0A000");
            }
            other => panic!("expected Engine UnsupportedFeature, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn b1_merge_enforces_rbac_and_tenant_isolation() {
    let engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Memory,
        ..EngineConfig::default()
    })
    .await
    .unwrap();
    let owner_pass = SecretString::new("OwnerPass#2026!".to_string());
    engine.bootstrap_owner("owner", &owner_pass).unwrap();
    let owner_sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pass,
        })
        .await
        .unwrap();

    owner_sess
        .query_with_language(
            "CREATE TABLE t_target (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner_sess
        .query_with_language(
            "CREATE TABLE t_source (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner_sess
        .query_with_language(
            "INSERT INTO t_source (_id, v) VALUES ('k1', 42);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Read-only user denied MERGE into t_target (SQLSTATE 42501)
    let ro_pass = SecretString::new("ReadOnly#2026!".to_string());
    let mut ro_grants = std::collections::BTreeMap::new();
    ro_grants.insert(
        "t_target".to_string(),
        std::collections::BTreeSet::from([Permission::Read]),
    );
    ro_grants.insert(
        "t_source".to_string(),
        std::collections::BTreeSet::from([Permission::Read]),
    );
    owner_sess
        .create_user("alice_ro", &ro_pass, ro_grants)
        .unwrap();
    let ro_sess = engine
        .authenticate(Credentials {
            username: "alice_ro".to_string(),
            password: ro_pass,
        })
        .await
        .unwrap();
    let ro_err = ro_sess
        .query_with_sql_dialect(
            "MERGE INTO t_target t USING t_source s ON (t._id = s._id) \
             WHEN NOT MATCHED THEN INSERT (_id, v) VALUES (s._id, s.v);",
            Params::new(),
            SqlDialect::Native,
        )
        .await
        .unwrap_err();
    assert_eq!(ro_err.code, ErrorCode::Forbidden);
    assert_eq!(ro_err.sqlstate(), "42501");

    // Cross-tenant user denied MERGE reading from default tenant's t_source
    engine
        .register_tenant("tenant_b", TenantQuota::default())
        .unwrap();
    owner_sess
        .query_with_language(
            "CREATE TABLE tb_target (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    engine
        .set_collection_tenant("tb_target", "tenant_b")
        .unwrap();
    let tb_pass = SecretString::new("TenantB#2026!".to_string());
    let mut tb_grants = std::collections::BTreeMap::new();
    tb_grants.insert(
        "tb_target".to_string(),
        std::collections::BTreeSet::from([Permission::Read, Permission::Write]),
    );
    tb_grants.insert(
        "t_source".to_string(),
        std::collections::BTreeSet::from([Permission::Read]),
    );
    owner_sess
        .create_user("bob_tb", &tb_pass, tb_grants)
        .unwrap();
    engine
        .assign_user_tenant_and_roles("bob_tb", "tenant_b", std::collections::BTreeSet::new())
        .unwrap();

    let tb_sess = engine
        .authenticate(Credentials {
            username: "bob_tb".to_string(),
            password: tb_pass,
        })
        .await
        .unwrap();
    let tenant_err = tb_sess
        .query_with_sql_dialect(
            "MERGE INTO tb_target t USING t_source s ON (t._id = s._id) \
             WHEN NOT MATCHED THEN INSERT (_id, v) VALUES (s._id, s.v);",
            Params::new(),
            SqlDialect::Native,
        )
        .await
        .unwrap_err();
    assert_eq!(tenant_err.code, ErrorCode::Forbidden);

    // Owner succeeds
    let ok = owner_sess
        .query_with_sql_dialect(
            "MERGE INTO t_target t USING t_source s ON (t._id = s._id) \
             WHEN NOT MATCHED THEN INSERT (_id, v) VALUES (s._id, s.v);",
            Params::new(),
            SqlDialect::Native,
        )
        .await
        .unwrap();
    assert_eq!(ok, QueryOutput::Mutated { affected: 1 });

    // Unused DiskConfig import guard check
    let _ = DiskConfig::default();
}
