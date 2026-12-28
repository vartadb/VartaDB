//! Wave 72 Track K: Separate Complete Synthetic `PI3` & `beeb.ly` Application Profiles,
//! Per-App Schema Fingerprints, Generalized Resume/Drift Checks, Shadow-Query Harness,
//! and Real `VDBK v2` + `restore_pitr_to_commit_seq` Cutover/Rollback Integration.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use varta_engine_adapter::{
    restore_pitr_to_commit_seq, AdapterQueryResult, Credentials, EncryptionKey,
    ExperimentalEngineAdapter, Params, SecretString,
};
use varta_migrate::{
    assess_profile_compatibility, build_beebly_synthetic_source, build_pi3_synthetic_source,
    build_profile_synthetic_source, capture_source_table_digests, compare_shadow_results,
    compute_separate_profile_fingerprints, default_beebly_shadow_queries,
    default_pi3_shadow_queries, evaluate_shadow_suite, execute_cutover, execute_rollback_with_pitr,
    migrate_source_to_engine_full, prepare_cutover_with_vdbk_backup,
    reconcile_source_against_engine, run_shadow_suite_against_engine, topological_table_order,
    verify_no_source_snapshot_drift, AppProfile, CellValue, CompatibilityStatus, CutoverManifest,
    CutoverState, LogicalRow, MigrateError, PitrCutoverConfig, PitrRestoreSource,
    PitrRollbackConfig, PostCutoverTxnDisposition, SourceCatalogReader, BEEBLY_PROFILE_TABLES,
    BEEBLY_STANDALONE_SEQUENCES, PI3_PROFILE_TABLES, PRODUCTION_MIGRATION_STATUS,
    SESSIONS_MANAGEMENT_STATUS, SHADOW_ZERO_MISMATCH_THRESHOLD_PCT,
};

fn make_row<const N: usize>(pairs: [(&str, CellValue); N]) -> LogicalRow {
    let mut m = BTreeMap::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    m
}

fn owner_creds() -> Credentials {
    Credentials {
        username: "owner".to_string(),
        password: SecretString::new("Wave72TrackK#2026!".to_string()),
    }
}

async fn open_encrypted(
    dir: &std::path::Path,
    encryption_key: EncryptionKey,
    bootstrap: bool,
) -> (
    ExperimentalEngineAdapter,
    varta_engine_adapter::AdapterSession,
) {
    let cfg = varta_engine_adapter::EngineConfig {
        durability: varta_engine_adapter::DurabilityMode::Disk {
            data_dir: dir.to_path_buf(),
            disk_config: varta_engine_adapter::DiskConfig {
                encryption_key: Some(encryption_key),
                ..varta_engine_adapter::DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        ..varta_engine_adapter::EngineConfig::default()
    };
    let adapter =
        ExperimentalEngineAdapter::open(cfg, varta_engine_adapter::AdapterBudgets::default())
            .await
            .unwrap();
    let creds = owner_creds();
    if bootstrap {
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
    }
    let sess = adapter.open_session(creds, None, None).await.unwrap();
    (adapter, sess)
}

#[test]
fn separate_profiles_assessment_and_distinct_schema_fingerprints() {
    assert_eq!(AppProfile::parse("pi3").unwrap(), AppProfile::Pi3);
    assert_eq!(AppProfile::parse("beebly").unwrap(), AppProfile::Beebly);
    assert_eq!(AppProfile::parse("beeb.ly").unwrap(), AppProfile::Beebly);
    assert_eq!(AppProfile::parse("combined").unwrap(), AppProfile::Combined);
    assert!(AppProfile::parse("unknown_app").is_err());

    let pi3 = assess_profile_compatibility(AppProfile::Pi3).unwrap();
    assert_eq!(
        pi3.compatibility.overall,
        CompatibilityStatus::CompatibleWithWarnings
    );
    assert_eq!(pi3.table_order.len(), PI3_PROFILE_TABLES.len());
    for tbl in PI3_PROFILE_TABLES {
        assert!(pi3.table_order.contains(&(*tbl).to_string()));
    }
    let pos_sites = pi3
        .table_order
        .iter()
        .position(|t| t == "syn_sites")
        .unwrap();
    let pos_displays = pi3
        .table_order
        .iter()
        .position(|t| t == "syn_displays")
        .unwrap();
    let pos_schedules = pi3
        .table_order
        .iter()
        .position(|t| t == "syn_schedules")
        .unwrap();
    let pos_rooms = pi3
        .table_order
        .iter()
        .position(|t| t == "pi3_rooms")
        .unwrap();
    let pos_bookings = pi3
        .table_order
        .iter()
        .position(|t| t == "pi3_bookings")
        .unwrap();
    assert!(pos_sites < pos_displays);
    assert!(pos_sites < pos_schedules);
    assert!(pos_displays < pos_schedules);
    assert!(pos_rooms < pos_bookings);
    assert!(pi3.standalone_sequences.is_empty());
    assert_eq!(
        pi3.governance_flags
            .get("production_migration_authorization")
            .map(String::as_str),
        Some(PRODUCTION_MIGRATION_STATUS)
    );
    assert_eq!(
        pi3.governance_flags
            .get("sessions_management")
            .map(String::as_str),
        Some(SESSIONS_MANAGEMENT_STATUS)
    );

    let beebly = assess_profile_compatibility(AppProfile::Beebly).unwrap();
    assert_eq!(
        beebly.compatibility.overall,
        CompatibilityStatus::CompatibleWithWarnings
    );
    assert_eq!(beebly.table_order.len(), BEEBLY_PROFILE_TABLES.len());
    for tbl in BEEBLY_PROFILE_TABLES {
        assert!(beebly.table_order.contains(&(*tbl).to_string()));
    }
    let pos_ws = beebly
        .table_order
        .iter()
        .position(|t| t == "syn_workspaces")
        .unwrap();
    let pos_mem = beebly
        .table_order
        .iter()
        .position(|t| t == "syn_memberships")
        .unwrap();
    let pos_links = beebly
        .table_order
        .iter()
        .position(|t| t == "beebly_links")
        .unwrap();
    let pos_clicks = beebly
        .table_order
        .iter()
        .position(|t| t == "beebly_clicks")
        .unwrap();
    assert!(pos_ws < pos_mem);
    assert!(pos_links < pos_clicks);
    assert_eq!(
        beebly.standalone_sequences,
        BEEBLY_STANDALONE_SEQUENCES
            .iter()
            .map(|s| (*s).to_string())
            .collect::<Vec<_>>()
    );

    let fps_a = compute_separate_profile_fingerprints().unwrap();
    let fps_b = compute_separate_profile_fingerprints().unwrap();
    assert_eq!(fps_a, fps_b);
    assert_eq!(fps_a.pi3_schema_fingerprint_sha256.len(), 64);
    assert_eq!(fps_a.beebly_schema_fingerprint_sha256.len(), 64);
    assert_eq!(fps_a.combined_schema_fingerprint_sha256.len(), 64);
    assert_ne!(
        fps_a.pi3_schema_fingerprint_sha256,
        fps_a.beebly_schema_fingerprint_sha256
    );
    assert_ne!(
        fps_a.pi3_schema_fingerprint_sha256,
        fps_a.combined_schema_fingerprint_sha256
    );
    assert_ne!(
        fps_a.beebly_schema_fingerprint_sha256,
        fps_a.combined_schema_fingerprint_sha256
    );
    assert_eq!(fps_a.production_migration_authorization, "NOT_AUTHORIZED");
    assert_eq!(fps_a.sessions_management_status, "UNSUPPORTED");

    let combined = build_profile_synthetic_source(AppProfile::Combined, 40).unwrap();
    assert_eq!(topological_table_order(&combined).unwrap().len(), 9);
    assert!(build_pi3_synthetic_source(4).is_err());
    assert!(build_beebly_synthetic_source(4).is_err());
}

#[test]
fn snapshot_drift_check_generalized_across_both_profiles() {
    let pi3_orig = build_pi3_synthetic_source(30).unwrap();
    let pi3_saved = capture_source_table_digests(&pi3_orig).unwrap();
    verify_no_source_snapshot_drift(&pi3_saved, &pi3_orig).unwrap();

    // Mutate pi3_bookings row 1 (not beebly_clicks) with identical row count -> must fail closed!
    let mut pi3_drifted = build_pi3_synthetic_source(30).unwrap();
    let bookings_tbl = pi3_drifted.describe_table("pi3_bookings").unwrap();
    let bookings_meta = pi3_drifted.table_metadata("pi3_bookings").unwrap();
    let mut rows = pi3_drifted.fetch_batch("pi3_bookings", 0, 100).unwrap();
    rows[0].insert("attendees".to_string(), CellValue::Int(19));
    pi3_drifted.add_table_with_metadata(bookings_tbl, bookings_meta, rows);
    let err = verify_no_source_snapshot_drift(&pi3_saved, &pi3_drifted).unwrap_err();
    assert!(matches!(err, MigrateError::CheckpointIntegrity(msg) if msg.contains("pi3_bookings")));

    // Mutate syn_memberships row 1 (not beebly_clicks) -> must fail closed!
    let bb_orig = build_beebly_synthetic_source(30).unwrap();
    let bb_saved = capture_source_table_digests(&bb_orig).unwrap();
    verify_no_source_snapshot_drift(&bb_saved, &bb_orig).unwrap();

    let mut bb_drifted = build_beebly_synthetic_source(30).unwrap();
    let mem_tbl = bb_drifted.describe_table("syn_memberships").unwrap();
    let mem_meta = bb_drifted.table_metadata("syn_memberships").unwrap();
    let mut mrows = bb_drifted.fetch_batch("syn_memberships", 0, 100).unwrap();
    mrows[0].insert(
        "role_name".to_string(),
        CellValue::Text("owner".to_string()),
    );
    bb_drifted.add_table_with_metadata(mem_tbl, mem_meta, mrows);
    let err_bb = verify_no_source_snapshot_drift(&bb_saved, &bb_drifted).unwrap_err();
    assert!(
        matches!(err_bb, MigrateError::CheckpointIntegrity(msg) if msg.contains("syn_memberships"))
    );
}

#[test]
fn shadow_query_harness_enforces_zero_mismatch_and_null_vs_empty() {
    let pi3_pairs = default_pi3_shadow_queries();
    let beebly_pairs = default_beebly_shadow_queries();
    assert!(!pi3_pairs.is_empty());
    assert!(!beebly_pairs.is_empty());

    let pair = &pi3_pairs[2]; // pi3_display_heartbeat_null_vs_empty
    let src_rows = vec![
        make_row([
            ("id", CellValue::Int(1)),
            ("last_heartbeat_label", CellValue::Null),
        ]),
        make_row([
            ("id", CellValue::Int(2)),
            ("last_heartbeat_label", CellValue::Text(String::new())),
        ]),
    ];
    let ok = compare_shadow_results(pair, &src_rows, &src_rows, Some(2), Some(3));
    assert!(ok.matched);
    assert_eq!(ok.mismatch_count, 0);
    assert_eq!(ok.mismatch_rate_pct, 0.0);

    // Conflating NULL with "" MUST fail with explicit diff.
    let mut bad_tgt = src_rows.clone();
    bad_tgt[0].insert(
        "last_heartbeat_label".to_string(),
        CellValue::Text(String::new()),
    );
    let bad = compare_shadow_results(pair, &src_rows, &bad_tgt, Some(2), Some(3));
    assert!(!bad.matched);
    assert_eq!(bad.mismatch_count, 1);
    assert_eq!(bad.diffs[0].kind, "row_value_mismatch");
    assert!(bad.diffs[0].detail.contains("last_heartbeat_label"));

    // Suite evaluation rejects empty suite and rejects even a single mismatched query under 0.000% gate.
    assert!(evaluate_shadow_suite(
        AppProfile::Pi3,
        &[],
        &BTreeMap::new(),
        &BTreeMap::new(),
        SHADOW_ZERO_MISMATCH_THRESHOLD_PCT
    )
    .is_err());

    let mut src_map = BTreeMap::new();
    let mut tgt_map = BTreeMap::new();
    src_map.insert(pair.query_id.clone(), src_rows);
    tgt_map.insert(pair.query_id.clone(), bad_tgt);
    let report = evaluate_shadow_suite(
        AppProfile::Pi3,
        std::slice::from_ref(pair),
        &src_map,
        &tgt_map,
        SHADOW_ZERO_MISMATCH_THRESHOLD_PCT,
    )
    .unwrap();
    assert!(!report.passed);
    assert_eq!(report.mismatched_queries, 1);
    assert_eq!(report.total_row_mismatches, 1);
}

#[tokio::test]
async fn pi3_full_profile_intra_table_resume_shadow_and_vdbk_pitr_rollback() {
    let tmp = tempfile::tempdir().unwrap();
    let db_dir = tmp.path().join("pi3_target");
    let ckpt_path = tmp.path().join("pi3.ckpt.json");
    let pre_bak_dir = tmp.path().join("pi3_pre_bak");
    let forensic_dir = tmp.path().join("pi3_forensic_vdbk");
    let pitr_restore_dir = tmp.path().join("pi3_pitr_restored");
    let pitr_neg_dir = tmp.path().join("pi3_pitr_neg");
    let manifest_path = tmp.path().join("pi3_cutover_manifest.json");
    let db_key = EncryptionKey::from_bytes([0x71u8; 32]);
    let bak_key = EncryptionKey::from_bytes([0x72u8; 32]);
    let wrong_key = EncryptionKey::from_bytes([0xEEu8; 32]);
    let restore_key = EncryptionKey::from_bytes([0x73u8; 32]);

    let src = build_pi3_synthetic_source(30).unwrap();

    // 1. Intra-table fault injection specifically on pi3_bookings (not beebly_clicks!) + resume.
    let pre_recon = {
        let (adapter, mut sess) = open_encrypted(&db_dir, db_key.clone(), true).await;
        let err = migrate_source_to_engine_full(
            &src,
            &mut sess,
            &ckpt_path,
            3,
            Some(("pi3_bookings", 1)),
            "trackk_pi3_full_profile",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, MigrateError::SimulatedFault { table, batch_index: 1 } if table == "pi3_bookings")
        );

        let full = migrate_source_to_engine_full(
            &src,
            &mut sess,
            &ckpt_path,
            3,
            None,
            "trackk_pi3_full_profile",
        )
        .await
        .unwrap();
        let rec = full.reconciliation.unwrap();
        assert!(rec.passed, "PI3 full reconciliation must pass: {rec:?}");
        assert_eq!(rec.tables.len(), 5);
        assert_eq!(rec.sequences.len(), 5);

        // 2. Live shadow-read check against migrated PI3 engine (0.000% mismatch).
        let pairs = default_pi3_shadow_queries();
        let mut src_outputs = BTreeMap::new();
        for p in &pairs {
            let tbl = match p.query_id.as_str() {
                "pi3_room_availability_cursor" => "pi3_rooms",
                "pi3_schedule_listings_by_site" => "syn_schedules",
                "pi3_display_heartbeat_null_vs_empty" => "syn_displays",
                "pi3_confirmed_bookings_utc" => "pi3_bookings",
                other => panic!("unexpected query_id: {other}"),
            };
            let mut rows = src.fetch_batch(tbl, 0, 50).unwrap();
            let keep_cols: Vec<&str> = match tbl {
                "pi3_rooms" => vec!["id", "room_code", "capacity", "is_active", "notes"],
                "syn_schedules" => {
                    vec!["id", "site_id", "display_id", "slot_code", "duration_secs"]
                }
                "syn_displays" => vec![
                    "id",
                    "site_id",
                    "display_code",
                    "is_online",
                    "last_heartbeat_label",
                ],
                "pi3_bookings" => vec![
                    "id",
                    "room_id",
                    "booking_ref",
                    "attendees",
                    "is_confirmed",
                    "screen_label",
                    "starts_at",
                ],
                _ => unreachable!(),
            };
            for r in &mut rows {
                r.retain(|k, _| keep_cols.contains(&k.as_str()));
            }
            src_outputs.insert(p.query_id.clone(), rows);
        }
        let shadow_report = run_shadow_suite_against_engine(
            AppProfile::Pi3,
            &pairs,
            &src_outputs,
            &mut sess,
            SHADOW_ZERO_MISMATCH_THRESHOLD_PCT,
        )
        .await
        .unwrap();
        assert!(
            shadow_report.passed,
            "shadow suite failed: {shadow_report:?}"
        );
        assert_eq!(shadow_report.mismatch_rate_pct, 0.0);

        // 3. Real encrypted VDBK v2 pre-cutover backup & manifest.
        let prepared = prepare_cutover_with_vdbk_backup(
            &sess,
            PitrCutoverConfig {
                cutover_id: "w72-trackk-pi3-vdbk-001",
                source_endpoint: "pg://synthetic-pi3.local/db",
                target_endpoint: "vartadb://synthetic-pi3.local/db",
                checkpoint_path: &ckpt_path,
                pre_cutover_backup_dir: &pre_bak_dir,
                manifest_path: &manifest_path,
                backup_key: &bak_key,
            },
            &rec,
        )
        .await
        .unwrap();
        assert!(prepared.vdbk_v2_backup_verified);
        let pre_seq = prepared.pre_cutover_seq.unwrap();
        assert_eq!(prepared.rollback_target_commit_seq, Some(pre_seq));
        assert_eq!(
            prepared.production_migration_authorization,
            "NOT_AUTHORIZED"
        );
        assert_eq!(prepared.sessions_management_status, "UNSUPPORTED");

        let active = execute_cutover(&manifest_path).unwrap();
        assert_eq!(active.state, CutoverState::CutoverActive);

        // Post-cutover write on pi3_rooms advances CommitSeq > pre_cutover_seq.
        let mut p = Params::new();
        p.insert(
            "1".to_string(),
            varta_engine_adapter::Value::String("ROOM-POST-CUT".to_string()),
        );
        p.insert(
            "2".to_string(),
            varta_engine_adapter::Value::String("Post Cutover".to_string()),
        );
        p.insert("3".to_string(), varta_engine_adapter::Value::Int(2));
        p.insert("4".to_string(), varta_engine_adapter::Value::Int(10));
        p.insert("5".to_string(), varta_engine_adapter::Value::Bool(true));
        p.insert(
            "6".to_string(),
            varta_engine_adapter::Value::Timestamp(
                varta_types::Timestamp::parse_rfc3339("2026-07-01T00:00:00Z").unwrap(),
            ),
        );
        sess.execute_sql(
            "INSERT INTO pi3_rooms (room_code, display_name, floor_num, capacity, is_active, created_at) VALUES ($1, $2, $3, $4, $5, $6);",
            p,
        )
        .await
        .unwrap();
        assert!(sess.metrics().latest_commit_seq > pre_seq);

        let post_recon = reconcile_source_against_engine(&src, &mut sess)
            .await
            .unwrap();
        assert!(!post_recon.passed);

        // Negative control A: wrong backup key fails closed.
        let wrong_err = execute_rollback_with_pitr(
            &sess,
            PitrRollbackConfig {
                manifest_path: &manifest_path,
                target_db_dir: &db_dir,
                forensic_backup_dir: None,
                pitr_restore_dir: &pitr_neg_dir,
                pitr_restore_source: PitrRestoreSource::PreCutoverVdbkBackup,
                backup_key: &wrong_key,
                restore_key: &restore_key,
                reason: "wrong key negative check",
            },
            &post_recon,
        )
        .await
        .unwrap_err();
        assert!(matches!(wrong_err, MigrateError::Cutover(_)));
        assert!(!pitr_neg_dir.exists());

        // Negative control B: future commit_seq against VDBK v2 backup fails closed.
        let pre_vdbk_dir = pre_bak_dir.join("vdbk_v2");
        assert!(restore_pitr_to_commit_seq(
            &pre_vdbk_dir,
            &pitr_neg_dir,
            Some(&bak_key),
            Some(&restore_key),
            pre_seq + 999,
            false,
        )
        .is_err());
        assert!(!pitr_neg_dir.exists());

        // Negative control C: tampered source SHA-256 fails closed before rollback.
        let mut tampered_src = post_recon.clone();
        tampered_src.tables[0].source_sha256 = "0".repeat(64);
        assert!(execute_rollback_with_pitr(
            &sess,
            PitrRollbackConfig {
                manifest_path: &manifest_path,
                target_db_dir: &db_dir,
                forensic_backup_dir: None,
                pitr_restore_dir: &pitr_neg_dir,
                pitr_restore_source: PitrRestoreSource::PreCutoverVdbkBackup,
                backup_key: &bak_key,
                restore_key: &restore_key,
                reason: "tampered source negative check",
            },
            &tampered_src,
        )
        .await
        .is_err());

        // Positive forensic backup + restore_pitr_to_commit_seq back to exact pre_cutover_seq!
        let rollback = execute_rollback_with_pitr(
            &sess,
            PitrRollbackConfig {
                manifest_path: &manifest_path,
                target_db_dir: &db_dir,
                forensic_backup_dir: Some(&forensic_dir),
                pitr_restore_dir: &pitr_restore_dir,
                pitr_restore_source: PitrRestoreSource::ForensicVdbkBackup,
                backup_key: &bak_key,
                restore_key: &restore_key,
                reason: "wave72 trackk pitr rollback drill",
            },
            &post_recon,
        )
        .await
        .unwrap();
        assert_eq!(rollback.restored_commit_seq, pre_seq);
        assert_eq!(rollback.manifest.state, CutoverState::RolledBack);
        assert!(rollback.manifest.pitr_restore_verified);
        assert_eq!(rollback.manifest.pitr_restored_commit_seq, Some(pre_seq));
        assert_eq!(rollback.manifest.rollback_target_commit_seq, Some(pre_seq));
        assert!(matches!(
            rollback.manifest.post_cutover_txns_preserved_or_isolated,
            Some(PostCutoverTxnDisposition::IsolatedToForensicVdbkBackup { .. })
        ));

        let saved_manifest: CutoverManifest =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(saved_manifest.pre_cutover_seq, Some(pre_seq));
        assert!(saved_manifest.post_cutover_commit_seq.unwrap() > pre_seq);

        let _ = sess.logout();
        adapter.engine().shutdown_and_wait().await;
        rec
    };

    // Reopen PITR-restored encrypted DB (security catalog preserved, so no bootstrap_owner) and verify
    // exact pre-cutover state and absence of post-cutover row!
    let (rst_adapter, mut rst_sess) = open_encrypted(&pitr_restore_dir, restore_key, false).await;
    let rst_recon = reconcile_source_against_engine(&src, &mut rst_sess)
        .await
        .unwrap();
    assert!(
        rst_recon.passed,
        "PITR-restored DB must match pre-cutover source exactly"
    );
    assert_eq!(rst_recon.tables.len(), pre_recon.tables.len());
    let post_row_check = rst_sess
        .execute_sql(
            "SELECT id FROM pi3_rooms WHERE room_code = 'ROOM-POST-CUT';",
            Params::new(),
        )
        .await
        .unwrap();
    match post_row_check {
        AdapterQueryResult::Rows { rows, .. } => assert!(rows.is_empty()),
        other => panic!("unexpected result: {other:?}"),
    }
    let _ = rst_sess.logout();
    rst_adapter.engine().shutdown_and_wait().await;
}

#[tokio::test]
async fn beebly_full_profile_migrates_with_composite_fk_and_audit_seq() {
    let tmp = tempfile::tempdir().unwrap();
    let db_dir = tmp.path().join("beebly_target");
    let ckpt_path = tmp.path().join("beebly.ckpt.json");
    let key = EncryptionKey::from_bytes([0x81u8; 32]);
    let src = build_beebly_synthetic_source(32).unwrap();

    let (adapter, mut sess) = open_encrypted(&db_dir, key, true).await;
    let err = migrate_source_to_engine_full(
        &src,
        &mut sess,
        &ckpt_path,
        4,
        Some(("beebly_clicks", 1)),
        "trackk_beebly_full_profile",
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, MigrateError::SimulatedFault { table, batch_index: 1 } if table == "beebly_clicks")
    );

    let full = migrate_source_to_engine_full(
        &src,
        &mut sess,
        &ckpt_path,
        4,
        None,
        "trackk_beebly_full_profile",
    )
    .await
    .unwrap();
    let rec = full.reconciliation.unwrap();
    assert!(rec.passed, "beeb.ly full reconciliation must pass: {rec:?}");
    assert_eq!(rec.tables.len(), 4);
    assert_eq!(rec.sequences.len(), 5);

    // Verify standalone beebly_audit_seq resumes cleanly to 5010.
    let seq_res = sess
        .execute_sql("SELECT nextval('beebly_audit_seq');", Params::new())
        .await
        .unwrap();
    match seq_res {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(
                rows[0].values().next(),
                Some(&varta_engine_adapter::Value::Int(5010))
            );
        }
        other => panic!("unexpected sequence result: {other:?}"),
    }

    let _ = sess.logout();
    adapter.engine().shutdown_and_wait().await;
}

#[test]
fn go_gorm_replay_contract_fixture_covers_both_full_profiles() {
    let raw = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join("go_gorm_replay_contract.json"),
    )
    .unwrap();
    let doc: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        doc["data_classification"],
        "100_PERCENT_SYNTHETIC_ANONYMIZED"
    );
    assert_eq!(doc["proprietary_repo_access"], false);
    assert_eq!(doc["production_migration_authorization"], "NOT_AUTHORIZED");
    assert_eq!(doc["sessions_management"], "UNSUPPORTED");
    assert_eq!(doc["shadow_mismatch_threshold_pct"], 0.0);
    assert_eq!(
        doc["backup_and_pitr_gate"]["pitr_api"],
        "restore_pitr_to_commit_seq"
    );
    let pi3_tables: Vec<&str> = doc["profiles"]["pi3"]["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(pi3_tables, PI3_PROFILE_TABLES);
    let bb_tables: Vec<&str> = doc["profiles"]["beebly"]["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(bb_tables, BEEBLY_PROFILE_TABLES);
    let bb_seqs: Vec<&str> = doc["profiles"]["beebly"]["standalone_sequences"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(bb_seqs, BEEBLY_STANDALONE_SEQUENCES);
}

#[tokio::test]
async fn wave79_a5_r12_zero_delta_ckpt_then_sequence_and_dml_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let db_dir = dir.path().join("db");
    let ckpt_path = dir.path().join("migrate.ckpt.json");
    let pre_bak_dir = dir.path().join("pre_bak");
    let forensic_dir = dir.path().join("forensic_vdbk");
    let pitr_restore_dir = dir.path().join("pitr_restored");
    let manifest_path = dir.path().join("cutover.manifest.json");
    let enc_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let restore_key = EncryptionKey::generate();

    let src = build_pi3_synthetic_source(12).unwrap();

    let (adapter, mut sess) = open_encrypted(&db_dir, enc_key.clone(), true).await;
    let full = migrate_source_to_engine_full(
        &src,
        &mut sess,
        &ckpt_path,
        2,
        None,
        "wave79_a5_r12_zero_delta",
    )
    .await
    .unwrap();
    let rec = full.reconciliation.unwrap();
    assert!(rec.passed, "initial PI3 reconciliation failed: {rec:?}");

    // Widen physical wal_seq > logical commit_seq using DDL + sequence-only NEXTVAL calls.
    sess.execute_sql(
        "CREATE SEQUENCE w79_drift_seq START 100 INCREMENT 1 NO CYCLE;",
        Params::new(),
    )
    .await
    .unwrap();
    for _ in 0..6 {
        sess.execute_sql("SELECT NEXTVAL('w79_drift_seq') AS v;", Params::new())
            .await
            .unwrap();
    }

    // Force immediate checkpoint right before cutover so pre-cutover backup has frames_copied == 0!
    let ckpt_out = sess.checkpoint_outcome().await.unwrap();
    let expected_pre_cs = sess.metrics().latest_commit_seq;
    assert_eq!(ckpt_out.commit_seq, Some(expected_pre_cs));
    assert!(
        ckpt_out.wal_seq > expected_pre_cs,
        "expected physical wal_seq ({}) > logical commit_seq ({expected_pre_cs})",
        ckpt_out.wal_seq
    );

    let prepared = prepare_cutover_with_vdbk_backup(
        &sess,
        PitrCutoverConfig {
            cutover_id: "w79-a5-r12-zero-delta-001",
            source_endpoint: "pg://synthetic-pi3.local/db",
            target_endpoint: "vartadb://synthetic-pi3.local/db",
            checkpoint_path: &ckpt_path,
            pre_cutover_backup_dir: &pre_bak_dir,
            manifest_path: &manifest_path,
            backup_key: &bak_key,
        },
        &rec,
    )
    .await
    .unwrap();

    assert_eq!(prepared.pre_cutover_seq, Some(expected_pre_cs));
    assert_eq!(prepared.rollback_target_commit_seq, Some(expected_pre_cs));
    assert_eq!(prepared.pre_cutover_wal_seq, Some(ckpt_out.wal_seq));
    assert_eq!(prepared.pre_cutover_commit_seq_verified, Some(true));
    assert_eq!(prepared.pre_cutover_frames_copied, Some(0));

    let active = execute_cutover(&manifest_path).unwrap();
    assert_eq!(active.state, CutoverState::CutoverActive);

    // Advance sequence-only frames first, then insert 2 post-cutover rows so forensic backup is delta (frames_copied > 0).
    for _ in 0..2 {
        sess.execute_sql("SELECT NEXTVAL('w79_drift_seq') AS v;", Params::new())
            .await
            .unwrap();
    }
    for code in ["ROOM-POST-1", "ROOM-POST-2"] {
        let mut p = Params::new();
        p.insert(
            "1".to_string(),
            varta_engine_adapter::Value::String(code.to_string()),
        );
        p.insert(
            "2".to_string(),
            varta_engine_adapter::Value::String(format!("Post {code}")),
        );
        p.insert("3".to_string(), varta_engine_adapter::Value::Int(2));
        p.insert("4".to_string(), varta_engine_adapter::Value::Int(10));
        p.insert("5".to_string(), varta_engine_adapter::Value::Bool(true));
        p.insert(
            "6".to_string(),
            varta_engine_adapter::Value::Timestamp(
                varta_types::Timestamp::parse_rfc3339("2026-07-02T00:00:00Z").unwrap(),
            ),
        );
        sess.execute_sql(
            "INSERT INTO pi3_rooms (room_code, display_name, floor_num, capacity, is_active, created_at) VALUES ($1, $2, $3, $4, $5, $6);",
            p,
        )
        .await
        .unwrap();
    }

    let post_recon = reconcile_source_against_engine(&src, &mut sess)
        .await
        .unwrap();
    assert!(!post_recon.passed);

    let rollback = execute_rollback_with_pitr(
        &sess,
        PitrRollbackConfig {
            manifest_path: &manifest_path,
            target_db_dir: &db_dir,
            forensic_backup_dir: Some(&forensic_dir),
            pitr_restore_dir: &pitr_restore_dir,
            pitr_restore_source: PitrRestoreSource::ForensicVdbkBackup,
            backup_key: &bak_key,
            restore_key: &restore_key,
            reason: "wave79 a5 r12 zero-delta -> delta forensic rollback",
        },
        &post_recon,
    )
    .await
    .unwrap();

    assert_eq!(rollback.restored_commit_seq, expected_pre_cs);
    assert_eq!(rollback.manifest.forensic_commit_seq_verified, Some(true));
    assert!(
        rollback.manifest.forensic_frames_copied.unwrap_or(0) >= 4,
        "expected >=4 delta WAL frames (2 NEXTVAL + 2 INSERT), got {:?}",
        rollback.manifest.forensic_frames_copied
    );
    assert!(
        rollback.manifest.forensic_wal_seq.unwrap_or(0)
            > rollback.manifest.pre_cutover_wal_seq.unwrap_or(0)
    );

    let _ = sess.logout();
    adapter.engine().shutdown_and_wait().await;

    // Verify exact restored row set (not merely sequence equality).
    let (rst_adapter, mut rst_sess) = open_encrypted(&pitr_restore_dir, restore_key, false).await;
    let rst_recon = reconcile_source_against_engine(&src, &mut rst_sess)
        .await
        .unwrap();
    assert!(
        rst_recon.passed,
        "restored DB failed exact source reconciliation: {rst_recon:?}"
    );
    let _ = rst_sess.logout();
    rst_adapter.engine().shutdown_and_wait().await;
}
