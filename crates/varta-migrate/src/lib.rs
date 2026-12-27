#![forbid(unsafe_code)]
//! Track I/G VartaMigrate: PostgreSQL-first schema discovery, compatibility assessment,
//! constraint/index/sequence mapping, resumable batch import, SHA-256 reconciliation,
//! and cutover/rollback tooling.

pub mod engine_bridge;
pub mod pipeline;
pub mod profiles;
pub mod report;
pub mod schema;
pub mod shadow;

pub use engine_bridge::{
    build_varta_create_table_sql_with_metadata, execute_rollback_with_pitr,
    migrate_source_to_engine, migrate_source_to_engine_full, migrate_source_to_engine_resumable,
    prepare_cutover_with_vdbk_backup, reconcile_source_against_engine, PitrCutoverConfig,
    PitrRollbackConfig, PitrRollbackResult,
};

pub use pipeline::{
    atomic_write_json_fsync, canonical_row_encoding, compute_resume_sequence_start,
    diff_row_digests, logical_rows_checksum, reconcile_migration, row_sha256, run_batch_migration,
    table_sha256, validate_target_constraints, MigrationCheckpoint, MigrationPhase,
    ReconciliationReport, SequenceProgress, SequenceReconciliation, SyntheticMySqlSource,
    SyntheticPgSource, TableProgress, TableReconciliation, VartaTargetSink,
};

pub use profiles::{
    assess_profile_compatibility, build_beebly_synthetic_source, build_pi3_synthetic_source,
    build_profile_synthetic_source, capture_source_table_digests,
    compute_separate_profile_fingerprints, profile_data_digest_sha256,
    verify_no_source_snapshot_drift, AppProfile, ProfileAssessment, ProfileFingerprintPair,
    TableSourceDigestSnapshot, BEEBLY_PROFILE_TABLES, BEEBLY_STANDALONE_SEQUENCES,
    PI3_PROFILE_TABLES,
};

pub use report::{
    execute_cutover, execute_rollback, prepare_cutover, CutoverManifest, CutoverState,
    FullMigrationReport, PitrRestoreSource, PostCutoverTxnDisposition, TableDigestSnapshot,
    PRODUCTION_MIGRATION_STATUS, SESSIONS_MANAGEMENT_STATUS,
};

pub use shadow::{
    compare_shadow_results, default_beebly_shadow_queries, default_pi3_shadow_queries,
    evaluate_shadow_suite, run_shadow_suite_against_engine, ShadowComparisonResult,
    ShadowHarnessReport, ShadowQueryDiff, ShadowQueryPair, SHADOW_ZERO_MISMATCH_THRESHOLD_PCT,
};

pub use schema::{
    assess_compatibility, dry_run_convert, format_create_sequence_sql, map_mysql_type_to_varta,
    map_pg_type_to_varta, map_source_type_to_varta, quote_pg_ident, quote_pg_literal,
    schema_fingerprint_sha256, strip_outer_check_parens, topological_table_order,
    validate_safe_ident, CellValue, CompatibilityReport, CompatibilityStatus, LogicalRow,
    MigrateError, MigrationDdlPlan, MySqlColumn, MySqlTable, PgCheckConstraint, PgColumn,
    PgFkAction, PgForeignKey, PgIdentitySpec, PgIndex, PgSequence, PgTable, PgTableMetadata,
    PgUniqueConstraint, PlannedSequenceDdl, PlannedTableDdl, SourceCatalogReader, SourceDialect,
    TableCompatibility, TypeMappingOutcome,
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
        let dir = tempfile::tempdir().expect("tempdir");
        let ckpt_path = dir.path().join("ckpt.json");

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
        assert_eq!(rec.tables[0].source_sha256, rec.tables[0].target_sha256);
        assert!(rec.tables[0].constraint_violations.is_empty());
    }

    #[test]
    fn reconciliation_catches_tampered_row_and_duplicate_pk() {
        let src = build_fixture_pg();
        let mut target = VartaTargetSink::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let ckpt_path = dir.path().join("ckpt.json");

        run_batch_migration(&src, &mut target, &ckpt_path, 10, None).expect("migrate");
        // Tamper: duplicate primary key on row 1
        if let Some(rows) = target.tables.get_mut("users") {
            rows[1].insert("id".to_string(), CellValue::Int(1));
        }

        let rec = reconcile_migration(&src, &target).expect("reconcile");
        assert!(!rec.passed);
        assert!(!rec.tables[0].matched);
        assert_ne!(rec.tables[0].source_sha256, rec.tables[0].target_sha256);
        assert!(!rec.tables[0].constraint_violations.is_empty());
    }

    #[test]
    fn duplicate_batch_idempotency_prevents_double_insert() {
        let src = build_fixture_pg();
        let tbl = src.describe_table("users").expect("describe");
        let batch0 = src.fetch_batch("users", 0, 3).expect("b0");
        let batch1 = src.fetch_batch("users", 3, 3).expect("b1");

        let mut target = VartaTargetSink::new();
        assert!(target
            .append_batch_idempotent("users", 0, batch0.clone(), Some(&tbl))
            .expect("first b0"));
        // Replay batch 0 at offset 0 -> idempotent no-op
        assert!(!target
            .append_batch_idempotent("users", 0, batch0, Some(&tbl))
            .expect("dup b0"));
        assert!(target
            .append_batch_idempotent("users", 3, batch1, Some(&tbl))
            .expect("first b1"));

        assert_eq!(target.tables["users"].len(), 5);
        let rec = reconcile_migration(&src, &target).expect("reconcile");
        assert!(rec.passed);
    }

    #[test]
    fn constraint_failure_rolls_back_entire_batch() {
        let src = build_fixture_pg();
        let tbl = src.describe_table("users").expect("describe");
        let mut target = VartaTargetSink::new();

        // Seed 1 valid row
        let valid = src.fetch_batch("users", 0, 1).expect("b0");
        target
            .append_batch_idempotent("users", 0, valid, Some(&tbl))
            .expect("seed");
        assert_eq!(target.tables["users"].len(), 1);

        // Batch with 1 valid row + 1 NOT NULL violation on email -> entire batch rolled back
        let mut bad_row = LogicalRow::new();
        bad_row.insert("id".to_string(), CellValue::Int(99));
        bad_row.insert("email".to_string(), CellValue::Null);
        let good_row = src.fetch_batch("users", 1, 1).expect("b1").pop().unwrap();
        let err = target
            .append_batch_idempotent("users", 1, vec![good_row, bad_row], Some(&tbl))
            .expect_err("not null violation");
        assert!(matches!(err, MigrateError::Target(_)));
        assert_eq!(target.tables["users"].len(), 1);

        // Batch with duplicate PRIMARY KEY against existing row 1 -> rolled back
        let mut dup_pk = LogicalRow::new();
        dup_pk.insert("id".to_string(), CellValue::Int(1));
        dup_pk.insert(
            "email".to_string(),
            CellValue::Text("dup@varta.db".to_string()),
        );
        let err_pk = target
            .append_batch_idempotent("users", 1, vec![dup_pk], Some(&tbl))
            .expect_err("pk violation");
        assert!(matches!(err_pk, MigrateError::Target(_)));
        assert_eq!(target.tables["users"].len(), 1);
    }

    #[test]
    fn unsupported_pg_types_rejected_and_reconciliation_report_generated() {
        for bad_ty in ["circle", "xml", "int4[]", "tsvector"] {
            assert!(matches!(
                map_pg_type_to_varta(bad_ty),
                TypeMappingOutcome::Unsupported { .. }
            ));
        }

        let src = build_fixture_pg();
        let mut target = VartaTargetSink::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let ckpt_path = dir.path().join("ckpt.json");

        run_batch_migration(&src, &mut target, &ckpt_path, 2, None).expect("migrate");
        let rec = reconcile_migration(&src, &target).expect("reconcile");
        assert!(rec.passed);
        assert_eq!(rec.tables.len(), 1);
        assert_eq!(rec.tables[0].source_checksum, rec.tables[0].target_checksum);
        assert_eq!(rec.tables[0].source_sha256, rec.tables[0].target_sha256);
        let json = serde_json::to_string_pretty(&rec).expect("serialize report");
        assert!(json.contains("\"passed\": true"));
    }
}
