//! Wave 22 Track B5: Resumable PostgreSQL & MySQL-to-VartaDB Migration
//! with Fault Injection, Encrypted Reopen, and Checksum Reconciliation.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use varta_engine_adapter::{Credentials, EncryptionKey, ExperimentalEngineAdapter, SecretString};
use varta_migrate::{
    assess_compatibility, dry_run_convert, map_mysql_type_to_varta,
    migrate_source_to_engine_resumable, reconcile_source_against_engine, CellValue,
    CompatibilityStatus, LogicalRow, MigrateError, MySqlColumn, MySqlTable, PgColumn, PgTable,
    SyntheticMySqlSource, SyntheticPgSource, TypeMappingOutcome,
};

#[tokio::test]
async fn b5_resumable_postgres_migration_fault_inject_resume_and_encrypted_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db_dir = dir.path().join("db");
    let ckpt_path = dir.path().join("pg_ckpt.json");
    let key = EncryptionKey::from_bytes([0x31u8; 32]);
    let creds = Credentials {
        username: "owner".to_string(),
        password: SecretString::new("Wave22MigPg#2026!".to_string()),
    };

    let mut src = SyntheticPgSource::new();
    let tbl = PgTable {
        schema: "public".to_string(),
        name: "pg_orders".to_string(),
        has_triggers: false,
        columns: vec![
            PgColumn {
                name: "id".to_string(),
                pg_type: "int8".to_string(),
                nullable: false,
                is_primary_key: true,
            },
            PgColumn {
                name: "customer".to_string(),
                pg_type: "varchar(128)".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            PgColumn {
                name: "paid".to_string(),
                pg_type: "boolean".to_string(),
                nullable: false,
                is_primary_key: false,
            },
        ],
    };
    let rows: Vec<LogicalRow> = (1..=6)
        .map(|i| {
            let mut r = LogicalRow::new();
            r.insert("id".to_string(), CellValue::Int(i));
            r.insert("customer".to_string(), CellValue::Text(format!("cust_{i}")));
            r.insert("paid".to_string(), CellValue::Bool(i % 2 == 0));
            r
        })
        .collect();
    src.add_table(tbl, rows);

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

        // Inject fault on batch 1 (batch_size = 2 -> batch 0 commits rows 1..=2)
        let err = migrate_source_to_engine_resumable(
            &src,
            &mut sess,
            &ckpt_path,
            2,
            Some(("pg_orders", 1)),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, MigrateError::SimulatedFault { .. }));

        // Resume from checkpoint without fault -> completes remaining rows 3..=6 with zero duplicates
        let rec = migrate_source_to_engine_resumable(&src, &mut sess, &ckpt_path, 2, None)
            .await
            .unwrap();
        assert!(rec.passed);
        assert_eq!(rec.tables[0].source_rows, 6);
        assert_eq!(rec.tables[0].target_rows, 6);
        assert_eq!(rec.tables[0].source_checksum, rec.tables[0].target_checksum);
    }

    // Reopen encrypted DB and reconcile again
    let adapter2 = ExperimentalEngineAdapter::open_on_disk(db_dir, key)
        .await
        .unwrap();
    adapter2
        .bootstrap_owner(&creds.username, &creds.password)
        .unwrap();
    let mut sess2 = adapter2.open_session(creds, None, None).await.unwrap();
    let rec2 = reconcile_source_against_engine(&src, &mut sess2)
        .await
        .unwrap();
    assert!(rec2.passed);
    assert_eq!(rec2.tables[0].target_rows, 6);
}

#[tokio::test]
async fn b5_resumable_mysql_migration_and_unsupported_type_rejection() {
    for bad in [
        "geometry",
        "point",
        "enum('a','b')",
        "set('x','y')",
        "bit(64)",
    ] {
        assert!(
            matches!(
                map_mysql_type_to_varta(bad),
                TypeMappingOutcome::Unsupported { .. }
            ),
            "expected MySQL type '{bad}' to be unsupported"
        );
    }

    let mut bad_src = SyntheticMySqlSource::new();
    bad_src.add_table(
        MySqlTable {
            database: "wp".to_string(),
            name: "wp_geo".to_string(),
            has_triggers: false,
            columns: vec![MySqlColumn {
                name: "loc".to_string(),
                mysql_type: "geometry".to_string(),
                nullable: true,
                is_primary_key: false,
            }],
        },
        vec![],
    );
    assert_eq!(
        assess_compatibility(&bad_src).unwrap().overall,
        CompatibilityStatus::Incompatible
    );
    assert!(matches!(
        dry_run_convert(&bad_src),
        Err(MigrateError::Incompatible(_))
    ));

    let dir = tempfile::tempdir().unwrap();
    let db_dir = dir.path().join("db");
    let ckpt_path = dir.path().join("mysql_ckpt.json");
    let key = EncryptionKey::from_bytes([0x32u8; 32]);
    let creds = Credentials {
        username: "owner".to_string(),
        password: SecretString::new("Wave22MigMy#2026!".to_string()),
    };

    let mut src = SyntheticMySqlSource::new();
    let tbl = MySqlTable {
        database: "wp".to_string(),
        name: "wp_options".to_string(),
        has_triggers: false,
        columns: vec![
            MySqlColumn {
                name: "option_id".to_string(),
                mysql_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: true,
            },
            MySqlColumn {
                name: "option_name".to_string(),
                mysql_type: "varchar(191)".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            MySqlColumn {
                name: "option_value".to_string(),
                mysql_type: "longtext".to_string(),
                nullable: false,
                is_primary_key: false,
            },
            MySqlColumn {
                name: "autoload_flag".to_string(),
                mysql_type: "tinyint(1)".to_string(),
                nullable: false,
                is_primary_key: false,
            },
        ],
    };
    let rows: Vec<LogicalRow> = (1..=5)
        .map(|i| {
            let mut r = LogicalRow::new();
            r.insert("option_id".to_string(), CellValue::Int(i));
            r.insert(
                "option_name".to_string(),
                CellValue::Text(format!("opt_{i}")),
            );
            r.insert(
                "option_value".to_string(),
                CellValue::Text(format!("val_{i}")),
            );
            r.insert("autoload_flag".to_string(), CellValue::Bool(i % 2 == 1));
            r
        })
        .collect();
    src.add_table(tbl, rows);

    let adapter = ExperimentalEngineAdapter::open_on_disk(db_dir, key)
        .await
        .unwrap();
    adapter
        .bootstrap_owner(&creds.username, &creds.password)
        .unwrap();
    let mut sess = adapter.open_session(creds, None, None).await.unwrap();

    let err =
        migrate_source_to_engine_resumable(&src, &mut sess, &ckpt_path, 2, Some(("wp_options", 1)))
            .await
            .unwrap_err();
    assert!(matches!(err, MigrateError::SimulatedFault { .. }));

    let rec = migrate_source_to_engine_resumable(&src, &mut sess, &ckpt_path, 2, None)
        .await
        .unwrap();
    assert!(rec.passed);
    assert_eq!(rec.tables[0].source_rows, 5);
    assert_eq!(rec.tables[0].target_rows, 5);
    assert_eq!(rec.tables[0].source_checksum, rec.tables[0].target_checksum);
}
