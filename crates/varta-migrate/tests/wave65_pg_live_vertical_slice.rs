//! Wave 65 Track G: VartaMigrate Live PostgreSQL Migration Vertical Slice
//! (synthetic PG source model + real encrypted on-disk `varta-core` engine).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use varta_engine_adapter::{
    AdapterQueryResult, Credentials, EncryptionKey, ExperimentalEngineAdapter, Params,
    SecretString, Value,
};
use varta_migrate::{
    assess_compatibility, compute_resume_sequence_start, dry_run_convert, execute_cutover,
    execute_rollback, migrate_source_to_engine_full, prepare_cutover, quote_pg_ident,
    quote_pg_literal, reconcile_migration, reconcile_source_against_engine, row_sha256,
    run_batch_migration, strip_outer_check_parens, table_sha256, topological_table_order,
    CellValue, CompatibilityStatus, CutoverState, LogicalRow, MigrateError, MigrationCheckpoint,
    MigrationPhase, PgCheckConstraint, PgColumn, PgFkAction, PgForeignKey, PgIdentitySpec, PgIndex,
    PgSequence, PgTable, PgTableMetadata, PgUniqueConstraint, SyntheticPgSource, VartaTargetSink,
};

fn make_staging_pg_source() -> SyntheticPgSource {
    let mut src = SyntheticPgSource::new();

    // Intentionally insert child tables BEFORE parent table to test topological FK ordering.
    let order_items_tbl = PgTable {
        schema: "public".to_string(),
        name: "order_items".to_string(),
        has_triggers: false,
        columns: vec![
            PgColumn {
                name: "id".to_string(),
                pg_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: true,
            },
            PgColumn {
                name: "order_id".to_string(),
                pg_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            PgColumn {
                name: "sku".to_string(),
                pg_type: "text".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            PgColumn {
                name: "qty".to_string(),
                pg_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: false,
            },
        ],
    };
    let order_items_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_order_items_order_sku".to_string(),
            columns: vec!["order_id".to_string(), "sku".to_string()],
        }],
        foreign_keys: vec![PgForeignKey {
            name: "fk_order_items_order".to_string(),
            columns: vec!["order_id".to_string()],
            referenced_table: "orders".to_string(),
            referenced_columns: vec!["id".to_string()],
            on_delete: PgFkAction::NoAction,
            on_update: PgFkAction::NoAction,
            deferrable: false,
        }],
        check_constraints: vec![PgCheckConstraint {
            name: "ck_order_items_qty_pos".to_string(),
            expression: "((qty > 0))".to_string(),
        }],
        indexes: vec![PgIndex {
            name: "idx_order_items_sku".to_string(),
            columns: vec!["sku".to_string()],
            unique: false,
            method: "btree".to_string(),
            where_clause: None,
            is_expression: false,
        }],
        identities: vec![PgIdentitySpec {
            column: "id".to_string(),
            sequence_name: "order_items_id_seq".to_string(),
            always: false,
            increment_by: 1,
            start_value: Some(1),
            min_value: Some(1),
            max_value: Some(i64::MAX),
            cycle: false,
            last_value: Some(103),
            is_called: true,
        }],
        ..PgTableMetadata::default()
    };
    let order_items_rows = vec![
        row_of([
            ("id", CellValue::Int(100)),
            ("order_id", CellValue::Int(10)),
            ("sku", CellValue::Text("SKU-A".to_string())),
            ("qty", CellValue::Int(2)),
        ]),
        row_of([
            ("id", CellValue::Int(101)),
            ("order_id", CellValue::Int(10)),
            ("sku", CellValue::Text("SKU-B".to_string())),
            ("qty", CellValue::Int(1)),
        ]),
        row_of([
            ("id", CellValue::Int(102)),
            ("order_id", CellValue::Int(11)),
            ("sku", CellValue::Text("SKU-A".to_string())),
            ("qty", CellValue::Int(1)),
        ]),
        row_of([
            ("id", CellValue::Int(103)),
            ("order_id", CellValue::Int(12)),
            ("sku", CellValue::Text("SKU-C".to_string())),
            ("qty", CellValue::Int(3)),
        ]),
    ];
    src.add_table_with_metadata(order_items_tbl, order_items_meta, order_items_rows);

    let orders_tbl = PgTable {
        schema: "public".to_string(),
        name: "orders".to_string(),
        has_triggers: false,
        columns: vec![
            PgColumn {
                name: "id".to_string(),
                pg_type: "bigserial".to_string(),
                nullable: false,
                is_primary_key: true,
            },
            PgColumn {
                name: "customer_id".to_string(),
                pg_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            PgColumn {
                name: "total_cents".to_string(),
                pg_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            PgColumn {
                name: "amount_dec".to_string(),
                pg_type: "numeric(14,2)".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            PgColumn {
                name: "metadata".to_string(),
                pg_type: "jsonb".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            PgColumn {
                name: "payload".to_string(),
                pg_type: "bytea".to_string(),
                nullable: true,
                is_primary_key: false,
            },
            PgColumn {
                name: "external_ref".to_string(),
                pg_type: "uuid".to_string(),
                nullable: false,
                is_primary_key: false,
            },
        ],
    };
    let orders_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_orders_external_ref".to_string(),
            columns: vec!["external_ref".to_string()],
        }],
        foreign_keys: vec![PgForeignKey {
            name: "fk_orders_customer".to_string(),
            columns: vec!["customer_id".to_string()],
            referenced_table: "customers".to_string(),
            referenced_columns: vec!["id".to_string()],
            on_delete: PgFkAction::Restrict,
            on_update: PgFkAction::NoAction,
            deferrable: false,
        }],
        check_constraints: vec![PgCheckConstraint {
            name: "ck_orders_total_nonneg".to_string(),
            expression: "(total_cents >= 0)".to_string(),
        }],
        indexes: vec![PgIndex {
            name: "idx_orders_customer_id".to_string(),
            columns: vec!["customer_id".to_string()],
            unique: false,
            method: "btree".to_string(),
            where_clause: None,
            is_expression: false,
        }],
        identities: vec![PgIdentitySpec {
            column: "id".to_string(),
            sequence_name: "orders_id_seq".to_string(),
            always: false,
            increment_by: 1,
            start_value: Some(1),
            min_value: Some(1),
            max_value: Some(i64::MAX),
            cycle: false,
            last_value: Some(13),
            is_called: true,
        }],
        ..PgTableMetadata::default()
    };
    let orders_rows = vec![
        row_of([
            ("id", CellValue::Int(10)),
            ("customer_id", CellValue::Int(1)),
            ("total_cents", CellValue::Int(2500)),
            ("amount_dec", CellValue::Decimal("25.00".to_string())),
            (
                "metadata",
                CellValue::Text(r#"{"channel":"web"}"#.to_string()),
            ),
            ("payload", CellValue::Bytes(vec![0xDE, 0xAD, 0xBE, 0xEF])),
            (
                "external_ref",
                CellValue::Text("11111111-1111-4111-8111-111111111111".to_string()),
            ),
        ]),
        row_of([
            ("id", CellValue::Int(11)),
            ("customer_id", CellValue::Int(2)),
            ("total_cents", CellValue::Int(1000)),
            ("amount_dec", CellValue::Decimal("10.00".to_string())),
            (
                "metadata",
                CellValue::Text(r#"{"channel":"mobile"}"#.to_string()),
            ),
            ("payload", CellValue::Bytes(vec![1, 2, 3])),
            (
                "external_ref",
                CellValue::Text("22222222-2222-4222-8222-222222222222".to_string()),
            ),
        ]),
        row_of([
            ("id", CellValue::Int(12)),
            ("customer_id", CellValue::Int(3)),
            ("total_cents", CellValue::Int(9900)),
            ("amount_dec", CellValue::Decimal("99.00".to_string())),
            (
                "metadata",
                CellValue::Text(r#"{"channel":"api"}"#.to_string()),
            ),
            ("payload", CellValue::Null),
            (
                "external_ref",
                CellValue::Text("33333333-3333-4333-8333-333333333333".to_string()),
            ),
        ]),
        row_of([
            ("id", CellValue::Int(13)),
            ("customer_id", CellValue::Int(1)),
            ("total_cents", CellValue::Int(0)),
            ("amount_dec", CellValue::Decimal("0.00".to_string())),
            (
                "metadata",
                CellValue::Text(r#"{"channel":"promo"}"#.to_string()),
            ),
            ("payload", CellValue::Bytes(vec![0xAA])),
            (
                "external_ref",
                CellValue::Text("44444444-4444-4444-8444-444444444444".to_string()),
            ),
        ]),
    ];
    src.add_table_with_metadata(orders_tbl, orders_meta, orders_rows);

    let customers_tbl = PgTable {
        schema: "public".to_string(),
        name: "customers".to_string(),
        has_triggers: false,
        columns: vec![
            PgColumn {
                name: "id".to_string(),
                pg_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: true,
            },
            PgColumn {
                name: "email".to_string(),
                pg_type: "varchar(191)".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            PgColumn {
                name: "tier_code".to_string(),
                pg_type: "text".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            PgColumn {
                name: "created_at".to_string(),
                pg_type: "timestamptz".to_string(),
                nullable: false,
                is_primary_key: false,
            },
        ],
    };
    let customers_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_customers_email".to_string(),
            columns: vec!["email".to_string()],
        }],
        indexes: vec![PgIndex {
            name: "idx_customers_tier".to_string(),
            columns: vec!["tier_code".to_string()],
            unique: false,
            method: "btree".to_string(),
            where_clause: None,
            is_expression: false,
        }],
        identities: vec![PgIdentitySpec {
            column: "id".to_string(),
            sequence_name: "customers_id_seq".to_string(),
            always: true, // GENERATED ALWAYS -> warning emitted, lowered to BY DEFAULT for bulk load
            increment_by: 1,
            start_value: Some(1),
            min_value: Some(1),
            max_value: Some(i64::MAX),
            cycle: false,
            last_value: Some(3),
            is_called: true,
        }],
        ..PgTableMetadata::default()
    };
    let customers_rows = vec![
        row_of([
            ("id", CellValue::Int(1)),
            (
                "email",
                CellValue::Text("alice@synthetic.example".to_string()),
            ),
            ("tier_code", CellValue::Text("gold".to_string())),
            (
                "created_at",
                CellValue::Timestamp("2026-01-01T00:00:00Z".to_string()),
            ),
        ]),
        row_of([
            ("id", CellValue::Int(2)),
            (
                "email",
                CellValue::Text("bob@synthetic.example".to_string()),
            ),
            ("tier_code", CellValue::Text("silver".to_string())),
            (
                "created_at",
                CellValue::Timestamp("2026-01-02T12:30:00Z".to_string()),
            ),
        ]),
        row_of([
            ("id", CellValue::Int(3)),
            (
                "email",
                CellValue::Text("carol@synthetic.example".to_string()),
            ),
            ("tier_code", CellValue::Text("gold".to_string())),
            (
                "created_at",
                CellValue::Timestamp("2026-01-03T08:15:00Z".to_string()),
            ),
        ]),
    ];
    src.add_table_with_metadata(customers_tbl, customers_meta, customers_rows);

    src.add_sequence(PgSequence {
        schema: "public".to_string(),
        name: "invoice_no_seq".to_string(),
        start_value: 1000,
        increment_by: 10,
        min_value: Some(1000),
        max_value: None,
        cycle: false,
        last_value: Some(1010),
        is_called: true,
    });

    src
}

fn row_of<const N: usize>(pairs: [(&str, CellValue); N]) -> LogicalRow {
    let mut m = BTreeMap::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    m
}

#[tokio::test]
async fn w65_full_resumable_migration_constraints_sequences_cutover_and_rollback() {
    let src = make_staging_pg_source();

    // 1. Verify topological FK order puts parent tables first.
    let order = topological_table_order(&src).unwrap();
    assert_eq!(order, vec!["customers", "orders", "order_items"]);

    // 2. Verify compatibility assessment is honest (warnings for varchar, timestamptz, GENERATED ALWAYS).
    let compat = assess_compatibility(&src).unwrap();
    assert_eq!(compat.overall, CompatibilityStatus::CompatibleWithWarnings);
    let md_compat = compat.to_markdown();
    assert!(md_compat.contains("GENERATED ALWAYS"));
    assert!(md_compat.contains("timestamptz"));

    // 3. Dry-run DDL emits constraints cleanly.
    let ddls = dry_run_convert(&src).unwrap();
    assert_eq!(ddls.len(), 3);
    assert!(ddls[0].contains("GENERATED BY DEFAULT AS IDENTITY"));
    assert!(ddls[1].contains("FOREIGN KEY (customer_id) REFERENCES customers (id)"));
    assert!(ddls[1].contains("CHECK (total_cents >= 0)"));
    assert!(ddls[2].contains("UNIQUE (order_id, sku)"));

    let tmp = tempfile::tempdir().unwrap();
    let db_dir = tmp.path().join("varta_target");
    let ckpt_path = tmp.path().join("migration.ckpt.json");
    let report_dir = tmp.path().join("reports");
    let backup_dir = tmp.path().join("pre_cutover_backup");
    let manifest_path = tmp.path().join("cutover_manifest.json");
    let key = EncryptionKey::from_bytes([0x65u8; 32]);
    let creds = Credentials {
        username: "owner".to_string(),
        password: SecretString::new("Wave65MigPass#2026!".to_string()),
    };

    // 4. First run injects fault mid-batch on orders batch 1 (after customers done & orders batch 0 committed).
    {
        let adapter = ExperimentalEngineAdapter::open_on_disk(db_dir.clone(), key.clone())
            .await
            .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter
            .open_session(creds.clone(), None, None)
            .await
            .unwrap();
        let err = migrate_source_to_engine_full(
            &src,
            &mut sess,
            &ckpt_path,
            2,
            Some(("orders", 1)),
            "synthetic_in_process_varta_core",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, MigrateError::SimulatedFault { table, batch_index: 1 } if table == "orders")
        );
        let partial_ckpt = MigrationCheckpoint::load_or_new(&ckpt_path).unwrap();
        assert!(partial_ckpt.tables["customers"].completed);
        assert_eq!(partial_ckpt.tables["orders"].next_offset, 2);
        assert_eq!(partial_ckpt.tables["orders"].batches_done, 1);
        assert_eq!(partial_ckpt.phase, MigrationPhase::DataLoading);
        assert!(partial_ckpt.tables["orders"].last_batch_sha256.is_some());
        let _ = sess.logout();
    }

    // 5. Negative check: schema drift on resume must fail closed before modifying target!
    {
        let mut drifted = make_staging_pg_source();
        drifted.add_table(
            PgTable {
                schema: "public".to_string(),
                name: "extra_drift".to_string(),
                has_triggers: false,
                columns: vec![PgColumn {
                    name: "id".to_string(),
                    pg_type: "bigint".to_string(),
                    nullable: false,
                    is_primary_key: true,
                }],
            },
            vec![],
        );
        let adapter = ExperimentalEngineAdapter::open_on_disk(db_dir.clone(), key.clone())
            .await
            .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter
            .open_session(creds.clone(), None, None)
            .await
            .unwrap();
        let err = migrate_source_to_engine_full(
            &drifted,
            &mut sess,
            &ckpt_path,
            2,
            None,
            "synthetic_in_process_varta_core",
        )
        .await
        .unwrap_err();
        assert!(matches!(err, MigrateError::CheckpointIntegrity(_)));
        let _ = sess.logout();
    }

    // 6. Reopen encrypted DB and resume cleanly with zero duplicate or lost rows!
    let full_report = {
        let adapter = ExperimentalEngineAdapter::open_on_disk(db_dir.clone(), key.clone())
            .await
            .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter
            .open_session(creds.clone(), None, None)
            .await
            .unwrap();
        let full = migrate_source_to_engine_full(
            &src,
            &mut sess,
            &ckpt_path,
            2,
            None,
            "synthetic_in_process_varta_core",
        )
        .await
        .unwrap();
        let rec = full.reconciliation.as_ref().unwrap();
        assert!(rec.passed, "expected full reconciliation PASS: {rec:?}");
        assert_eq!(rec.tables.len(), 3);
        for t in &rec.tables {
            assert!(t.matched);
            assert_eq!(t.source_rows, t.target_rows);
            assert_eq!(t.source_sha256, t.target_sha256);
            assert_eq!(t.source_sha256.len(), 64);
            assert_eq!(t.missing_rows, 0);
            assert_eq!(t.extra_rows, 0);
            assert!(t.constraint_violations.is_empty());
        }
        assert_eq!(rec.sequences.len(), 4);
        assert!(rec.sequences.iter().all(|s| s.collision_free));

        // Write JSON + Markdown reports and assert key sections exist.
        let (json_path, md_path) = full.write_to_dir(&report_dir).unwrap();
        let json_txt = std::fs::read_to_string(json_path).unwrap();
        let md_txt = std::fs::read_to_string(md_path).unwrap();
        assert!(json_txt.contains("\"passed\": true"));
        assert!(md_txt.contains("customers -> orders -> order_items"));
        assert!(md_txt.contains("invoice_no_seq"));

        // Verify constraints are genuinely enforced on varta-core target:
        // (a) UNIQUE constraint violation
        let mut p = Params::new();
        p.insert("1".into(), Value::String("bad-dup-email".into()));
        p.insert("2".into(), Value::Int(999));
        p.insert("3".into(), Value::String("alice@synthetic.example".into()));
        p.insert("4".into(), Value::String("bronze".into()));
        p.insert(
            "5".into(),
            Value::Timestamp(
                varta_types::Timestamp::parse_rfc3339("2026-02-01T00:00:00Z").unwrap(),
            ),
        );
        assert!(sess
            .execute_sql(
                "INSERT INTO customers (_id, id, email, tier_code, created_at) VALUES ($1, $2, $3, $4, $5);",
                p,
            )
            .await
            .is_err());

        // (b) CHECK constraint violation (total_cents < 0)
        let mut p = Params::new();
        p.insert("1".into(), Value::String("bad-check".into()));
        p.insert("2".into(), Value::Int(99));
        p.insert("3".into(), Value::Int(1));
        p.insert("4".into(), Value::Int(-5));
        p.insert(
            "5".into(),
            Value::Decimal(varta_types::Decimal::parse("1.00").unwrap()),
        );
        p.insert("6".into(), Value::Object(BTreeMap::new()));
        p.insert(
            "7".into(),
            Value::String("99999999-9999-4999-8999-999999999999".into()),
        );
        assert!(sess
            .execute_sql(
                "INSERT INTO orders (_id, id, customer_id, total_cents, amount_dec, metadata, external_ref) VALUES ($1, $2, $3, $4, $5, $6, $7);",
                p,
            )
            .await
            .is_err());

        // (c) FOREIGN KEY violation (nonexistent customer_id = 9999)
        let mut p = Params::new();
        p.insert("1".into(), Value::String("bad-fk".into()));
        p.insert("2".into(), Value::Int(98));
        p.insert("3".into(), Value::Int(9999));
        p.insert("4".into(), Value::Int(100));
        p.insert(
            "5".into(),
            Value::Decimal(varta_types::Decimal::parse("1.00").unwrap()),
        );
        p.insert("6".into(), Value::Object(BTreeMap::new()));
        p.insert(
            "7".into(),
            Value::String("88888888-8888-4888-8888-888888888888".into()),
        );
        assert!(sess
            .execute_sql(
                "INSERT INTO orders (_id, id, customer_id, total_cents, amount_dec, metadata, external_ref) VALUES ($1, $2, $3, $4, $5, $6, $7);",
                p,
            )
            .await
            .is_err());

        // (d) NOT NULL violation
        let mut p = Params::new();
        p.insert("1".into(), Value::String("bad-null".into()));
        p.insert("2".into(), Value::Int(100));
        p.insert("3".into(), Value::Null);
        p.insert("4".into(), Value::String("gold".into()));
        p.insert(
            "5".into(),
            Value::Timestamp(
                varta_types::Timestamp::parse_rfc3339("2026-02-01T00:00:00Z").unwrap(),
            ),
        );
        assert!(sess
            .execute_sql(
                "INSERT INTO customers (_id, id, email, tier_code, created_at) VALUES ($1, $2, $3, $4, $5);",
                p,
            )
            .await
            .is_err());

        // (e) Standalone sequence resume: nextval('invoice_no_seq') must be 1020 (1010 + 10)
        let seq_res = sess
            .execute_sql("SELECT nextval('invoice_no_seq');", Params::new())
            .await
            .unwrap();
        match seq_res {
            AdapterQueryResult::Rows { rows, .. } => {
                let first_val = rows[0].values().next().unwrap();
                assert_eq!(first_val, &Value::Int(1020));
            }
            other => panic!("unexpected sequence result: {other:?}"),
        }

        let _ = sess.logout();
        full
    };

    // 7. Synthetic staging cutover drill + post-cutover identity insert + rollback drill.
    let pre_rec = full_report.reconciliation.as_ref().unwrap();
    let prepared = prepare_cutover(
        "w65-staging-drill-001",
        "pg://staging-src.local/db",
        "vartadb://staging-target.local/db",
        &ckpt_path,
        &backup_dir,
        &manifest_path,
        pre_rec,
    )
    .unwrap();
    assert_eq!(prepared.state, CutoverState::Prepared);
    assert_eq!(prepared.active_write_endpoint, "pg://staging-src.local/db");
    assert!(backup_dir.join("checkpoint.pre_cutover.json").exists());
    assert!(backup_dir.join("reconciliation.pre_cutover.json").exists());

    let active = execute_cutover(&manifest_path).unwrap();
    assert_eq!(active.state, CutoverState::CutoverActive);
    assert_eq!(
        active.active_write_endpoint,
        "vartadb://staging-target.local/db"
    );

    // Post-cutover insert on target omitting `id` AND `_id` proves resumed identity sequence allocates 4 (no PK collision!).
    let post_rec = {
        let adapter = ExperimentalEngineAdapter::open_on_disk(db_dir.clone(), key.clone())
            .await
            .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter
            .open_session(creds.clone(), None, None)
            .await
            .unwrap();

        let mut p = Params::new();
        p.insert("1".into(), Value::String("dave@synthetic.example".into()));
        p.insert("2".into(), Value::String("platinum".into()));
        p.insert(
            "3".into(),
            Value::Timestamp(
                varta_types::Timestamp::parse_rfc3339("2026-02-02T00:00:00Z").unwrap(),
            ),
        );
        sess.execute_sql(
            "INSERT INTO customers (email, tier_code, created_at) VALUES ($1, $2, $3);",
            p,
        )
        .await
        .expect("post-cutover identity insert must not collide with migrated PKs");

        let rows_res = sess
            .execute_sql(
                "SELECT id, email FROM customers WHERE email = 'dave@synthetic.example';",
                Params::new(),
            )
            .await
            .unwrap();
        match rows_res {
            AdapterQueryResult::Rows { rows, .. } => {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].get("id"), Some(&Value::Int(4)));
            }
            other => panic!("unexpected rows result: {other:?}"),
        }

        // Also confirm orders identity insert allocates 14!
        let mut p = Params::new();
        p.insert("1".into(), Value::Int(4));
        p.insert("2".into(), Value::Int(500));
        p.insert(
            "3".into(),
            Value::Decimal(varta_types::Decimal::parse("5.00").unwrap()),
        );
        p.insert("4".into(), Value::Object(BTreeMap::new()));
        p.insert(
            "5".into(),
            Value::String("55555555-5555-4555-8555-555555555555".into()),
        );
        sess.execute_sql(
            "INSERT INTO orders (customer_id, total_cents, amount_dec, metadata, external_ref) VALUES ($1, $2, $3, $4, $5);",
            p,
        )
        .await
        .expect("post-cutover orders identity insert must allocate 14 without collision");
        let ord_res = sess
            .execute_sql(
                "SELECT id FROM orders WHERE external_ref = '55555555-5555-4555-8555-555555555555';",
                Params::new(),
            )
            .await
            .unwrap();
        match ord_res {
            AdapterQueryResult::Rows { rows, .. } => {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].get("id"), Some(&Value::Int(14)));
            }
            other => panic!("unexpected orders result: {other:?}"),
        }

        // Reconcile now shows post-cutover delta on customers (+1) and orders (+1), while source stays untouched.
        let post = reconcile_source_against_engine(&src, &mut sess)
            .await
            .unwrap();
        assert!(!post.passed);
        let cust_rec = post.tables.iter().find(|t| t.table == "customers").unwrap();
        assert_eq!(cust_rec.extra_rows, 1);
        assert_eq!(cust_rec.missing_rows, 0);
        assert_ne!(cust_rec.source_sha256, cust_rec.target_sha256);
        let _ = sess.logout();
        post
    };

    // Negative rollback check: refusing blind rollback when source checksum changed.
    let mut tampered_source_rec = post_rec.clone();
    tampered_source_rec.tables[0].source_sha256 = "0".repeat(64);
    assert!(matches!(
        execute_rollback(&manifest_path, &tampered_source_rec, "should fail"),
        Err(MigrateError::Cutover(_))
    ));

    // Real rollback drill succeeds, preserves source + pre-cutover backup, records post-cutover deltas.
    let rolled_back = execute_rollback(
        &manifest_path,
        &post_rec,
        "synthetic rollback drill verification",
    )
    .unwrap();
    assert_eq!(rolled_back.state, CutoverState::RolledBack);
    assert_eq!(
        rolled_back.active_write_endpoint,
        "pg://staging-src.local/db"
    );
    assert!(rolled_back.source_verified_untouched_on_rollback);
    assert_eq!(
        rolled_back.post_cutover_delta_tables.get("customers"),
        Some(&1)
    );
    assert_eq!(
        rolled_back.post_cutover_delta_tables.get("orders"),
        Some(&1)
    );
    assert!(backup_dir.join("checkpoint.pre_cutover.json").exists());
}

#[test]
fn w65_negative_compatibility_blockers_fail_closed() {
    // 1. Unsupported column types
    for bad in [
        "inet",
        "cidr",
        "macaddr",
        "tsvector",
        "xml",
        "box",
        "int4[]",
        "numeric(40,2)",
    ] {
        let mut src = SyntheticPgSource::new();
        src.add_table(
            PgTable {
                schema: "public".to_string(),
                name: "bad_tbl".to_string(),
                has_triggers: false,
                columns: vec![PgColumn {
                    name: "c".to_string(),
                    pg_type: bad.to_string(),
                    nullable: true,
                    is_primary_key: false,
                }],
            },
            vec![],
        );
        let rep = assess_compatibility(&src).unwrap();
        assert_eq!(rep.overall, CompatibilityStatus::Incompatible, "type={bad}");
        assert!(matches!(
            dry_run_convert(&src),
            Err(MigrateError::Incompatible(_))
        ));
    }

    // 2. Non-default FK action (ON DELETE CASCADE) & DEFERRABLE FK
    let mut src = SyntheticPgSource::new();
    src.add_table(
        PgTable {
            schema: "public".to_string(),
            name: "p".to_string(),
            has_triggers: false,
            columns: vec![PgColumn {
                name: "id".to_string(),
                pg_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: true,
            }],
        },
        vec![],
    );
    src.add_table_with_metadata(
        PgTable {
            schema: "public".to_string(),
            name: "c".to_string(),
            has_triggers: false,
            columns: vec![PgColumn {
                name: "pid".to_string(),
                pg_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: false,
            }],
        },
        PgTableMetadata {
            foreign_keys: vec![PgForeignKey {
                name: "fk_bad".to_string(),
                columns: vec!["pid".to_string()],
                referenced_table: "p".to_string(),
                referenced_columns: vec!["id".to_string()],
                on_delete: PgFkAction::Cascade,
                on_update: PgFkAction::NoAction,
                deferrable: true,
            }],
            ..PgTableMetadata::default()
        },
        vec![],
    );
    let rep = assess_compatibility(&src).unwrap();
    assert_eq!(rep.overall, CompatibilityStatus::Incompatible);
    let c_rep = rep.tables.iter().find(|t| t.table == "c").unwrap();
    assert!(c_rep
        .blockers
        .iter()
        .any(|b| b.contains("ON DELETE CASCADE")));
    assert!(c_rep.blockers.iter().any(|b| b.contains("DEFERRABLE")));

    // 3. Composite non-unique index, partial index, expression index, GIN index, generated column, bad CHECK
    let mut src = SyntheticPgSource::new();
    src.add_table_with_metadata(
        PgTable {
            schema: "public".to_string(),
            name: "idx_bad".to_string(),
            has_triggers: false,
            columns: vec![
                PgColumn {
                    name: "a".to_string(),
                    pg_type: "bigint".to_string(),
                    nullable: false,
                    is_primary_key: true,
                },
                PgColumn {
                    name: "b".to_string(),
                    pg_type: "text".to_string(),
                    nullable: true,
                    is_primary_key: false,
                },
            ],
        },
        PgTableMetadata {
            indexes: vec![
                PgIndex {
                    name: "ix_comp".to_string(),
                    columns: vec!["a".to_string(), "b".to_string()],
                    unique: false,
                    method: "btree".to_string(),
                    where_clause: None,
                    is_expression: false,
                },
                PgIndex {
                    name: "ix_part".to_string(),
                    columns: vec!["b".to_string()],
                    unique: false,
                    method: "btree".to_string(),
                    where_clause: Some("b IS NOT NULL".to_string()),
                    is_expression: false,
                },
                PgIndex {
                    name: "ix_expr".to_string(),
                    columns: vec!["b".to_string()],
                    unique: false,
                    method: "btree".to_string(),
                    where_clause: None,
                    is_expression: true,
                },
                PgIndex {
                    name: "ix_gin".to_string(),
                    columns: vec!["b".to_string()],
                    unique: false,
                    method: "gin".to_string(),
                    where_clause: None,
                    is_expression: false,
                },
            ],
            check_constraints: vec![PgCheckConstraint {
                name: "ck_sub".to_string(),
                expression: "EXISTS (SELECT 1 FROM other)".to_string(),
            }],
            generated_expressions: BTreeMap::from([("b".to_string(), "a::text".to_string())]),
            ..PgTableMetadata::default()
        },
        vec![],
    );
    let rep = assess_compatibility(&src).unwrap();
    assert_eq!(rep.overall, CompatibilityStatus::Incompatible);
    assert!(rep.tables[0].blockers.len() >= 6);

    // 4. Cyclic FK dependencies fail closed
    let mut cyc = SyntheticPgSource::new();
    cyc.add_table_with_metadata(
        PgTable {
            schema: "public".to_string(),
            name: "alpha".to_string(),
            has_triggers: false,
            columns: vec![
                PgColumn {
                    name: "id".into(),
                    pg_type: "bigint".into(),
                    nullable: false,
                    is_primary_key: true,
                },
                PgColumn {
                    name: "beta_id".into(),
                    pg_type: "bigint".into(),
                    nullable: true,
                    is_primary_key: false,
                },
            ],
        },
        PgTableMetadata {
            foreign_keys: vec![PgForeignKey {
                name: "fk_ab".into(),
                columns: vec!["beta_id".into()],
                referenced_table: "beta".into(),
                referenced_columns: vec!["id".into()],
                on_delete: PgFkAction::NoAction,
                on_update: PgFkAction::NoAction,
                deferrable: false,
            }],
            ..PgTableMetadata::default()
        },
        vec![],
    );
    cyc.add_table_with_metadata(
        PgTable {
            schema: "public".to_string(),
            name: "beta".to_string(),
            has_triggers: false,
            columns: vec![
                PgColumn {
                    name: "id".into(),
                    pg_type: "bigint".into(),
                    nullable: false,
                    is_primary_key: true,
                },
                PgColumn {
                    name: "alpha_id".into(),
                    pg_type: "bigint".into(),
                    nullable: true,
                    is_primary_key: false,
                },
            ],
        },
        PgTableMetadata {
            foreign_keys: vec![PgForeignKey {
                name: "fk_ba".into(),
                columns: vec!["alpha_id".into()],
                referenced_table: "alpha".into(),
                referenced_columns: vec!["id".into()],
                on_delete: PgFkAction::NoAction,
                on_update: PgFkAction::NoAction,
                deferrable: false,
            }],
            ..PgTableMetadata::default()
        },
        vec![],
    );
    assert!(matches!(
        topological_table_order(&cyc),
        Err(MigrateError::Incompatible(_))
    ));
}

#[test]
fn w65_sha256_multiset_duplicate_and_type_sensitivity_and_fk_reconcile() {
    let r_int = row_of([("v", CellValue::Int(1))]);
    let r_txt = row_of([("v", CellValue::Text("1".to_string()))]);
    assert_ne!(row_sha256(&r_int), row_sha256(&r_txt));

    let r_null = row_of([("v", CellValue::Null)]);
    let r_empty = row_of([("v", CellValue::Text(String::new()))]);
    assert_ne!(row_sha256(&r_null), row_sha256(&r_empty));

    // Order-independent:
    let (h1, _) = table_sha256(&[r_int.clone(), r_txt.clone()]);
    let (h2, _) = table_sha256(&[r_txt.clone(), r_int.clone()]);
    assert_eq!(h1, h2);

    // Duplicate-sensitive (unlike XOR where h ^ h == 0):
    let (h_none, _) = table_sha256(&[]);
    let (h_dup, _) = table_sha256(&[r_int.clone(), r_int.clone()]);
    assert_ne!(h_none, h_dup);

    // Corrupted checkpoint JSON fails closed:
    let tmp = tempfile::tempdir().unwrap();
    let bad_ckpt = tmp.path().join("bad.json");
    std::fs::write(&bad_ckpt, b"{not json").unwrap();
    assert!(matches!(
        MigrationCheckpoint::load_or_new(&bad_ckpt),
        Err(MigrateError::CheckpointIntegrity(_))
    ));

    // Target FK violation caught in reconcile_migration:
    let mut src = SyntheticPgSource::new();
    src.add_table(
        PgTable {
            schema: "public".into(),
            name: "parents".into(),
            has_triggers: false,
            columns: vec![PgColumn {
                name: "id".into(),
                pg_type: "bigint".into(),
                nullable: false,
                is_primary_key: true,
            }],
        },
        vec![row_of([("id", CellValue::Int(1))])],
    );
    src.add_table_with_metadata(
        PgTable {
            schema: "public".into(),
            name: "children".into(),
            has_triggers: false,
            columns: vec![
                PgColumn {
                    name: "id".into(),
                    pg_type: "bigint".into(),
                    nullable: false,
                    is_primary_key: true,
                },
                PgColumn {
                    name: "parent_id".into(),
                    pg_type: "bigint".into(),
                    nullable: false,
                    is_primary_key: false,
                },
            ],
        },
        PgTableMetadata {
            foreign_keys: vec![PgForeignKey {
                name: "fk_parent".into(),
                columns: vec!["parent_id".into()],
                referenced_table: "parents".into(),
                referenced_columns: vec!["id".into()],
                on_delete: PgFkAction::NoAction,
                on_update: PgFkAction::NoAction,
                deferrable: false,
            }],
            ..PgTableMetadata::default()
        },
        vec![row_of([
            ("id", CellValue::Int(10)),
            ("parent_id", CellValue::Int(1)),
        ])],
    );
    let mut target = VartaTargetSink::new();
    let ok_ckpt = tmp.path().join("ok.json");
    run_batch_migration(&src, &mut target, &ok_ckpt, 2, None).unwrap();
    // Tamper child FK to point to nonexistent parent 999
    target.tables.get_mut("children").unwrap()[0]
        .insert("parent_id".to_string(), CellValue::Int(999));
    let rec = reconcile_migration(&src, &target).unwrap();
    assert!(!rec.passed);
    let child_rec = rec.tables.iter().find(|t| t.table == "children").unwrap();
    assert!(child_rec
        .constraint_violations
        .iter()
        .any(|v| v.contains("FOREIGN KEY")));

    // prepare_cutover refuses failed reconciliation!
    assert!(matches!(
        prepare_cutover(
            "bad",
            "pg",
            "varta",
            &ok_ckpt,
            &tmp.path().join("bk"),
            &tmp.path().join("m.json"),
            &rec,
        ),
        Err(MigrateError::Cutover(_))
    ));
}

#[test]
fn w65_sequence_resume_math_and_quoting_helpers() {
    // Positive increment with target max > source last_value
    assert_eq!(
        compute_resume_sequence_start(
            "s",
            1,
            Some(1),
            Some(100),
            false,
            1,
            Some(5),
            true,
            Some(10)
        )
        .unwrap(),
        11
    );
    // is_called = false keeps last_value if higher than target_max + inc
    assert_eq!(
        compute_resume_sequence_start(
            "s",
            1,
            Some(1),
            Some(100),
            false,
            1,
            Some(20),
            false,
            Some(5)
        )
        .unwrap(),
        20
    );
    // Custom increment
    assert_eq!(
        compute_resume_sequence_start(
            "s",
            10,
            Some(1000),
            None,
            false,
            1000,
            Some(1010),
            true,
            None
        )
        .unwrap(),
        1020
    );
    // Exhausted non-cycling fails closed
    assert!(matches!(
        compute_resume_sequence_start("s", 1, Some(1), Some(10), false, 1, Some(10), true, None),
        Err(MigrateError::Sequence(_))
    ));
    // Cycling wraps to min_value
    assert_eq!(
        compute_resume_sequence_start("s", 1, Some(1), Some(10), true, 1, Some(10), true, None)
            .unwrap(),
        1
    );
    // Quoting helpers & parens stripper
    assert_eq!(quote_pg_ident("weird\"tbl"), "\"weird\"\"tbl\"");
    assert_eq!(quote_pg_literal("o'brien"), "'o''brien'");
    assert_eq!(strip_outer_check_parens("((qty > 0))"), "qty > 0");
    assert_eq!(
        strip_outer_check_parens("(a > 0) AND (b > 0)"),
        "(a > 0) AND (b > 0)"
    );
}
