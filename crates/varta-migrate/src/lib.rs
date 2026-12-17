#![forbid(unsafe_code)]
//! Track I isolated prototype: VartaMigrate PostgreSQL-first migration & reconciliation MVP.

pub mod pipeline;
pub mod schema;

pub use pipeline::{
    logical_rows_checksum, reconcile_migration, run_batch_migration, MigrationCheckpoint,
    ReconciliationReport, SyntheticPgSource, TableReconciliation, VartaTargetSink,
};
pub use schema::{
    assess_compatibility, dry_run_convert, map_pg_type_to_varta, CellValue, CompatibilityReport,
    CompatibilityStatus, LogicalRow, MigrateError, PgColumn, PgTable, SourceCatalogReader,
    TypeMappingOutcome,
};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn build_fixture_pg() -> SyntheticPgSource {
        let mut src = SyntheticPgSource::new();
        let users_tbl = PgTable {
            schema: "public".to_string(),
            name: "users".to_string(),
            has_triggers: false,
            columns: vec![
                PgColumn {
                    name: "id".to_string(),
                    pg_type: "int8".to_string(),
                    nullable: false,
                    is_primary_key: true,
                },
                PgColumn {
                    name: "email".to_string(),
                    pg_type: "varchar(255)".to_string(),
                    nullable: false,
                    is_primary_key: false,
                },
                PgColumn {
                    name: "created_at".to_string(),
                    pg_type: "timestamptz".to_string(),
                    nullable: true,
                    is_primary_key: false,
                },
            ],
        };
        let rows = (1..=5)
            .map(|i| {
                let mut r = LogicalRow::new();
                r.insert("id".to_string(), CellValue::Int(i));
                r.insert(
                    "email".to_string(),
                    CellValue::Text(format!("u{i}@varta.db")),
                );
                r.insert(
                    "created_at".to_string(),
                    CellValue::Text("2026-01-01T00:00:00Z".to_string()),
                );
                r
            })
            .collect();
        src.add_table(users_tbl, rows);
        src
    }

    #[test]
    fn compatibility_assessment_and_dry_run_ddl() {
        let src = build_fixture_pg();
        let report = assess_compatibility(&src).expect("assess");
        assert_eq!(report.overall, CompatibilityStatus::CompatibleWithWarnings);
        assert_eq!(report.tables[0].warnings.len(), 2);

        let ddls = dry_run_convert(&src).expect("ddl");
        assert!(ddls[0].contains("CREATE TABLE users"));
        assert!(ddls[0].contains("id INT64 NOT NULL"));
        assert!(ddls[0].contains("PRIMARY KEY (id)"));
    }

    #[test]
    fn incompatible_pg_type_blocks_migration() {
        let mut src = build_fixture_pg();
        src.add_table(
            PgTable {
                schema: "public".to_string(),
                name: "geo".to_string(),
                has_triggers: false,
                columns: vec![PgColumn {
                    name: "area".to_string(),
                    pg_type: "circle".to_string(),
                    nullable: true,
                    is_primary_key: false,
                }],
            },
            vec![],
        );
        let report = assess_compatibility(&src).expect("assess");
        assert_eq!(report.overall, CompatibilityStatus::Incompatible);
        assert!(matches!(
            dry_run_convert(&src),
            Err(MigrateError::Incompatible(_))
        ));
    }

    #[test]
    fn resumable_batch_migration_and_reconciliation_pass() {
        let src = build_fixture_pg();
        let mut target = VartaTargetSink::new();
        let dir = std::env::temp_dir().join(format!("varta_migrate_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let ckpt_path = dir.join("ckpt.json");

        // Inject fault on batch 1 (after batch 0 of size 2 succeeds)
        let err = run_batch_migration(&src, &mut target, &ckpt_path, 2, Some(("users", 1)))
            .expect_err("simulated fault");
        assert!(matches!(err, MigrateError::SimulatedFault { .. }));
        assert_eq!(target.tables["users"].len(), 2);

        // Resume from checkpoint without fault
        let ckpt = run_batch_migration(&src, &mut target, &ckpt_path, 2, None).expect("resume");
        assert!(ckpt.tables["users"].completed);
        assert_eq!(target.tables["users"].len(), 5);

        let rec = reconcile_migration(&src, &target).expect("reconcile");
        assert!(rec.passed);
        assert_eq!(rec.tables[0].source_rows, 5);
        assert_eq!(rec.tables[0].target_rows, 5);
        assert!(rec.tables[0].constraint_violations.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconciliation_catches_tampered_row_and_duplicate_pk() {
        let src = build_fixture_pg();
        let mut target = VartaTargetSink::new();
        let dir = std::env::temp_dir().join(format!("varta_migrate_neg_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let ckpt_path = dir.join("ckpt.json");

        run_batch_migration(&src, &mut target, &ckpt_path, 10, None).expect("migrate");
        // Tamper: duplicate primary key on row 1
        if let Some(rows) = target.tables.get_mut("users") {
            rows[1].insert("id".to_string(), CellValue::Int(1));
        }

        let rec = reconcile_migration(&src, &target).expect("reconcile");
        assert!(!rec.passed);
        assert!(!rec.tables[0].matched);
        assert!(!rec.tables[0].constraint_violations.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
