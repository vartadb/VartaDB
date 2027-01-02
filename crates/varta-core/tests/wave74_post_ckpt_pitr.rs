//! Wave 74 Track C — Post-Checkpoint Targeted PITR & Trusted WAL Floor (`W73-PITR-POST-CKPT-01`, `ADR-0040`).
//!
//! Covers:
//! 1. Explicit `target_commit_seq == 0` rejection (`ErrorCode::InvalidQuery`) on both
//!    `restore_pitr_to_commit_seq` and direct `varta_storage` helpers.
//! 2. Legacy `v1` (`FORMAT_VERSION = 1`) and legacy `v2` (`wal_archive_first_seq = None`)
//!    backups strictly enforce `expected_floor = 1` and reject floor gaps, plus malformed
//!    `BackupManifestV2` floor/EOF bounds and missing `checkpoint_commit_seq` fail closed.
//! 3. Multi-checkpoint (`generation = 3`) post-checkpoint chunked `v2` backup targeted PITR
//!    (by both `commit_seq` and `wal_seq`) across interleaved DDL, unique/secondary indexes,
//!    sequences, G4 idempotency markers, and `VDBSECC2` security + tenancy state, plus full
//!    restore, exact-floor restore, pre-floor rejection, and post-restore checkpoint (`gen = 4`).
//! 4. Post-checkpoint WAL integrity and security negative controls: missing initial post-floor
//!    segment, internal gap, duplicate frame, out-of-order/swapped frames, torn trailing byte,
//!    frame-aligned tail truncation (`wal_archive_last_seq`), non-monotonic `commit_seq`,
//!    wrong/missing keys, `security_catalog.vdb` tamper & rollback, and cross-tenant isolation.
//! 5. Real OS `SIGKILL` (signal 9) during post-checkpoint targeted restore (`#[cfg(unix)]`).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_core::{
    restore_backup, restore_backup_outcome, restore_pitr_to_commit_seq, restore_pitr_to_wal_seq,
    CheckpointOutcome, DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage,
    RestoreOutcome, SECURITY_CATALOG_FILE,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AeadCipher, Credentials, EncryptionKey, Permission, SecretString, SecurityConfig,
    SecurityManager, TenantQuota,
};
use varta_storage::format::{
    decode_frame, encode_frame, FrameRead, FORMAT_VERSION, MAGIC_CHECKPOINT, MAGIC_MANIFEST,
    MAGIC_WAL,
};
use varta_storage::{
    peek_live_manifest_version, read_backup_manifest_v2, read_chunked_live_checkpoint_stream,
    stream_pitr_wal_restore_by_commit_seq, stream_pitr_wal_restore_by_commit_seq_from_floor,
    validate_checkpoint_json_meta_streaming, write_backup_manifest_v2, BackupManifestV2,
    CheckpointState, DiskConfig, DiskJournal, Manifest, StorageOp, WalEntry,
};
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w74_post_ckpt_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                max_frame_bytes: 16 * 1024 * 1024,
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            checkpoint_wal_bytes_threshold: 16 * 1024 * 1024,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    }
}

fn clone_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap().flatten() {
        let p = entry.path();
        if p.is_file() {
            fs::copy(&p, dst.join(entry.file_name())).unwrap();
        }
    }
}

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

fn single_int(out: QueryOutput, col: &str) -> i64 {
    let rows = rows_of(out);
    assert_eq!(rows.len(), 1, "expected 1 row, got {}", rows.len());
    match rows[0].get(col) {
        Some(Value::Int(v)) => *v,
        other => panic!("expected Int for '{col}', got {other:?}"),
    }
}

fn read_wal_frames(wal_path: &Path, cipher: &AeadCipher) -> Vec<(u64, Vec<u8>)> {
    let mut r = BufReader::new(fs::File::open(wal_path).unwrap());
    let mut out = Vec::new();
    while let FrameRead::Ok { seq, payload } =
        decode_frame(&mut r, MAGIC_WAL, 64 * 1024 * 1024, Some(cipher)).unwrap()
    {
        out.push((seq, payload));
    }
    out
}

fn write_wal_frames(wal_path: &Path, cipher: &AeadCipher, frames: &[(u64, Vec<u8>)]) {
    let mut buf = Vec::new();
    for (seq, payload) in frames {
        buf.extend_from_slice(
            &encode_frame(MAGIC_WAL, *seq, payload, 64 * 1024 * 1024, Some(cipher)).unwrap(),
        );
    }
    fs::write(wal_path, buf).unwrap();
}

fn empty_checkpoint_state(seq: u64) -> CheckpointState {
    CheckpointState {
        seq,
        collections: BTreeMap::new(),
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: Vec::new(),
        idempotency_fingerprints: Vec::new(),
    }
}

fn write_legacy_v1_backup(
    dir: &Path,
    bak_key: &EncryptionKey,
    wal_frames: &[(u64, Vec<u8>)],
    ckpt_seq: u64,
) {
    fs::create_dir_all(dir).unwrap();
    let cipher = AeadCipher::new(bak_key);
    let m = Manifest {
        format_version: FORMAT_VERSION,
        encrypted: true,
        checkpoint_seq: ckpt_seq,
        checkpoint_file: Some("backup.vdb".to_string()),
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 0,
        checkpoint_chunked: false,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    let m_payload = serde_json::to_vec(&m).unwrap();
    fs::write(
        dir.join("manifest.vdb"),
        encode_frame(
            MAGIC_MANIFEST,
            ckpt_seq,
            &m_payload,
            64 * 1024 * 1024,
            Some(&cipher),
        )
        .unwrap(),
    )
    .unwrap();
    let c_payload = serde_json::to_vec(&empty_checkpoint_state(ckpt_seq)).unwrap();
    fs::write(
        dir.join("backup.vdb"),
        encode_frame(
            MAGIC_CHECKPOINT,
            ckpt_seq,
            &c_payload,
            64 * 1024 * 1024,
            Some(&cipher),
        )
        .unwrap(),
    )
    .unwrap();
    write_wal_frames(&dir.join("wal_archive.log"), &cipher, wal_frames);
}

#[derive(Debug)]
struct PostCkptFixture {
    bak_dir: PathBuf,
    src_key: EncryptionKey,
    bak_key: EncryptionKey,
    owner_pw: SecretString,
    alpha_pw: SecretString,
    beta_pw: SecretString,
    disabled_pw: SecretString,
    revoked_pw: SecretString,
    ckpt_wal_seq: u64,
    ckpt_commit_seq: u64,
    ckpt_gen: u64,
    ckpt_seq_val: i64,
    cs_mid: u64,
    ws_mid: u64,
    latest_cs: u64,
    latest_ws: u64,
    req_pre_ckpt: String,
    req_pre_seq: u64,
    req_post_keep: String,
    req_post_drop: String,
    sec_gen: u64,
    old_sec_cat_path: PathBuf,
}

async fn build_multi_ckpt_post_ckpt_fixture(root: &Path) -> PostCkptFixture {
    let src_dir = root.join("src");
    let bak_dir = root.join("bak_post_ckpt");
    let old_sec_cat_path = root.join("old_sec_cat.vdb");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();

    let owner_pw = SecretString::new("W74Owner#2026!");
    let alpha_pw = SecretString::new("W74Alpha#2026!");
    let beta_pw = SecretString::new("W74Beta#2026!");
    let disabled_pw = SecretString::new("W74Disabled#2026!");
    let revoked_pw = SecretString::new("W74Revoked#2026!");

    let req_pre_ckpt = "w74-g4-pre-ckpt".to_string();
    let req_post_keep = "w74-g4-post-keep".to_string();
    let req_post_drop = "w74-g4-post-drop".to_string();

    let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone()))
        .await
        .unwrap();
    eng.bootstrap_owner("owner", &owner_pw).unwrap();
    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw.clone(),
        })
        .await
        .unwrap();

    // Capture an older valid VDBSECC2 snapshot for rollback testing.
    fs::copy(src_dir.join(SECURITY_CATALOG_FILE), &old_sec_cat_path).unwrap();

    // Users & tenancy setup.
    eng.register_tenant(
        "tenant_alpha",
        TenantQuota {
            max_collections: 8,
            max_storage_bytes: 16 * 1024 * 1024,
            max_concurrent_queries: 8,
        },
    )
    .unwrap();
    eng.register_tenant(
        "tenant_beta",
        TenantQuota {
            max_collections: 8,
            max_storage_bytes: 16 * 1024 * 1024,
            max_concurrent_queries: 8,
        },
    )
    .unwrap();
    owner
        .create_user(
            "alpha_u",
            &alpha_pw,
            BTreeMap::from([
                (
                    "alpha_items".to_string(),
                    BTreeSet::from([Permission::Read, Permission::Write]),
                ),
                ("beta_items".to_string(), BTreeSet::from([Permission::Read])),
            ]),
        )
        .unwrap();
    owner
        .create_user(
            "beta_u",
            &beta_pw,
            BTreeMap::from([(
                "beta_items".to_string(),
                BTreeSet::from([Permission::Read, Permission::Write]),
            )]),
        )
        .unwrap();
    owner
        .create_user(
            "disabled_u",
            &disabled_pw,
            BTreeMap::from([(
                "alpha_items".to_string(),
                BTreeSet::from([Permission::Read]),
            )]),
        )
        .unwrap();
    owner
        .create_user(
            "revoked_u",
            &revoked_pw,
            BTreeMap::from([(
                "alpha_items".to_string(),
                BTreeSet::from([Permission::Read, Permission::Write]),
            )]),
        )
        .unwrap();

    // Generation 1 checkpoint (DDL + unique index + secondary index + sequence + initial rows).
    owner
        .query_with_language(
            "CREATE TABLE alpha_items (_id TEXT PRIMARY KEY, sku TEXT NOT NULL, bucket INT NOT NULL, amount INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE UNIQUE INDEX idx_alpha_sku ON alpha_items (sku);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE INDEX idx_alpha_bucket ON alpha_items (bucket);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE beta_items (_id TEXT PRIMARY KEY, secret TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE SEQUENCE seq_w74 START 10 INCREMENT 5 NO CYCLE;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    eng.set_collection_tenant("alpha_items", "tenant_alpha")
        .unwrap();
    eng.set_collection_tenant("beta_items", "tenant_beta")
        .unwrap();
    eng.assign_user_tenant_and_roles("alpha_u", "tenant_alpha", BTreeSet::new())
        .unwrap();
    eng.assign_user_tenant_and_roles("beta_u", "tenant_beta", BTreeSet::new())
        .unwrap();

    owner
        .query_with_language(
            "INSERT INTO alpha_items (_id, sku, bucket, amount) VALUES ('a1', 'SKU-1', 1, 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO beta_items (_id, secret) VALUES ('b1', 'beta-only');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ckpt1 = owner.checkpoint().await.unwrap();

    // Generation 2 checkpoint (more writes + G4 idempotency marker + WAL reclamation #2).
    let tx_pre = owner.begin_managed().unwrap();
    owner
        .query_managed_with_language(
            tx_pre,
            "INSERT INTO alpha_items (_id, sku, bucket, amount) VALUES ('a2', 'SKU-2', 1, 200);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let req_pre_seq = owner
        .commit_managed_idempotent(tx_pre, &req_pre_ckpt)
        .await
        .unwrap();
    let _ = single_int(
        owner
            .query_with_language(
                "SELECT NEXTVAL('seq_w74') AS v;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        "v",
    );
    let _ckpt2 = owner.checkpoint().await.unwrap();

    // Generation 3 checkpoint (WAL reclamation #3).
    owner
        .query_with_language(
            "INSERT INTO alpha_items (_id, sku, bucket, amount) VALUES ('a3', 'SKU-3', 2, 300);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let ckpt_seq_val = single_int(
        owner
            .query_with_language(
                "SELECT NEXTVAL('seq_w74') AS v;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        "v",
    );
    let ckpt_wal_seq = owner.checkpoint().await.unwrap();
    let ckpt_metrics = eng.metrics();
    let ckpt_commit_seq = ckpt_metrics.latest_commit_seq;
    assert_eq!(ckpt_metrics.latest_wal_seq, ckpt_wal_seq);

    let ckpt_gen = 3u64;

    // Post-checkpoint delta window (interleaved DDL + sequence + DML + G4!).
    owner
        .query_with_language(
            "CREATE TABLE post_ddl_before (_id TEXT PRIMARY KEY, tag TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO alpha_items (_id, sku, bucket, amount) VALUES ('p1', 'SKU-P1', 1, 400);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = single_int(
        owner
            .query_with_language(
                "SELECT NEXTVAL('seq_w74') AS v;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        "v",
    );
    let tx_keep = owner.begin_managed().unwrap();
    owner
        .query_managed_with_language(
            tx_keep,
            "INSERT INTO alpha_items (_id, sku, bucket, amount) VALUES ('p2', 'SKU-P2', 2, 500);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let cs_mid = owner
        .commit_managed_idempotent(tx_keep, &req_post_keep)
        .await
        .unwrap();
    let ws_mid = eng.metrics().latest_wal_seq;
    assert!(cs_mid > ckpt_commit_seq);
    assert!(ws_mid > ckpt_wal_seq + 2);

    // Post-target DDL and DML (must be excluded at cs_mid / ws_mid, included in full restore).
    owner
        .query_with_language(
            "CREATE TABLE post_ddl_after (_id TEXT PRIMARY KEY, tag TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let tx_drop = owner.begin_managed().unwrap();
    owner
        .query_managed_with_language(
            tx_drop,
            "INSERT INTO alpha_items (_id, sku, bucket, amount) VALUES ('p3', 'SKU-P3', 1, 600);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = owner
        .commit_managed_idempotent(tx_drop, &req_post_drop)
        .await
        .unwrap();

    // Security hardening after writes (captured in backup-time VDBSECC2).
    owner.disable_user("disabled_u").unwrap();
    owner
        .update_user_grants("revoked_u", BTreeMap::new())
        .unwrap();
    let sec_gen = eng.security_catalog_generation();

    let latest_metrics = eng.metrics();
    let latest_cs = latest_metrics.latest_commit_seq;
    let latest_ws = latest_metrics.latest_wal_seq;

    let bak_ret = owner
        .backup_chunked(&bak_dir, Some(bak_key.clone()), false, 4096)
        .await
        .unwrap();
    assert_eq!(bak_ret, latest_cs);

    drop(owner);
    eng.shutdown_and_wait().await;
    drop(eng);

    // Confirm live manifest reached generation 3 before backup.
    let live_dcfg = DiskConfig {
        encryption_key: Some(src_key.clone()),
        ..DiskConfig::default()
    };
    let (j, _) = DiskJournal::open(&src_dir, &live_dcfg).unwrap();
    assert_eq!(j.manifest().checkpoint_seq, ckpt_wal_seq);
    assert_eq!(j.manifest().checkpoint_generation, ckpt_gen);
    drop(j);

    PostCkptFixture {
        bak_dir,
        src_key,
        bak_key,
        owner_pw,
        alpha_pw,
        beta_pw,
        disabled_pw,
        revoked_pw,
        ckpt_wal_seq,
        ckpt_commit_seq,
        ckpt_gen,
        ckpt_seq_val,
        cs_mid,
        ws_mid,
        latest_cs,
        latest_ws,
        req_pre_ckpt,
        req_pre_seq,
        req_post_keep,
        req_post_drop,
        sec_gen,
        old_sec_cat_path,
    }
}

#[tokio::test]
async fn w74_target_commit_seq_zero_rejected() {
    let root = temp_dir("zero_cs");
    let fix = build_multi_ckpt_post_ckpt_fixture(&root).await;
    let rst_key = EncryptionKey::generate();
    let rst_dir = root.join("rst_zero");

    let err = restore_pitr_to_commit_seq(
        &fix.bak_dir,
        &rst_dir,
        Some(&fix.bak_key),
        Some(&rst_key),
        0,
        false,
    )
    .expect_err("target_commit_seq == 0 must fail closed with InvalidQuery");
    assert_eq!(err.code, ErrorCode::InvalidQuery);
    assert!(!rst_dir.exists());

    // Pre-existing empty target_dir must also fail closed and remain completely empty.
    let rst_empty = root.join("rst_zero_empty");
    fs::create_dir_all(&rst_empty).unwrap();
    let err_empty = restore_pitr_to_commit_seq(
        &fix.bak_dir,
        &rst_empty,
        Some(&fix.bak_key),
        Some(&rst_key),
        0,
        false,
    )
    .expect_err("target_commit_seq == 0 on empty dir must fail closed with InvalidQuery");
    assert_eq!(err_empty.code, ErrorCode::InvalidQuery);
    assert!(fs::read_dir(&rst_empty).unwrap().next().is_none());

    // Direct storage helpers must also reject target_commit_seq == 0.
    let wal_path = fix.bak_dir.join("wal_archive.log");
    let bak_cipher = AeadCipher::new(&fix.bak_key);
    let rst_cipher = AeadCipher::new(&rst_key);
    let out_wal = root.join("direct_wal.log");
    assert_eq!(
        stream_pitr_wal_restore_by_commit_seq(
            &wal_path,
            &out_wal,
            0,
            Some(&bak_cipher),
            Some(&rst_cipher),
            64 * 1024 * 1024,
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );
    assert_eq!(
        stream_pitr_wal_restore_by_commit_seq_from_floor(
            &wal_path,
            &out_wal,
            fix.ckpt_wal_seq + 1,
            fix.ckpt_commit_seq,
            0,
            Some(fix.latest_ws),
            Some(&bak_cipher),
            Some(&rst_cipher),
            64 * 1024 * 1024,
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );
    assert!(!out_wal.exists());

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w74_legacy_v1_and_v2_without_floor_strictly_require_seq_1() {
    let root = temp_dir("legacy_floor");
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let _cipher = AeadCipher::new(&bak_key);

    let frame1 = (
        1u64,
        serde_json::to_vec(&WalEntry {
            seq: 1,
            txn_id: 1u128.to_be_bytes(),
            commit_seq: None,
            ops: vec![StorageOp::CreateCollection {
                name: "leg".to_string(),
                schema: None,
            }],
        })
        .unwrap(),
    );
    let frame2 = (
        2u64,
        serde_json::to_vec(&WalEntry {
            seq: 2,
            txn_id: 2u128.to_be_bytes(),
            commit_seq: Some(1),
            ops: vec![StorageOp::PutRecord {
                collection: "leg".to_string(),
                doc_canonical_json: r#"{"_id":"r1","v":1}"#.to_string(),
            }],
        })
        .unwrap(),
    );

    // Valid legacy v1 backup starting at seq = 1 succeeds.
    let v1_ok = root.join("v1_ok");
    let rst_v1_ok = root.join("rst_v1_ok");
    write_legacy_v1_backup(&v1_ok, &bak_key, &[frame1.clone(), frame2.clone()], 0);
    assert_eq!(
        restore_pitr_to_commit_seq(&v1_ok, &rst_v1_ok, Some(&bak_key), Some(&rst_key), 1, false)
            .unwrap(),
        1
    );
    assert_eq!(
        peek_live_manifest_version(&rst_v1_ok.join("manifest.vdb")).unwrap(),
        1
    );

    // Legacy v1 backup starting at seq = 2 (floor gap!) MUST fail closed.
    let v1_gap = root.join("v1_gap");
    let rst_neg = root.join("rst_neg");
    write_legacy_v1_backup(&v1_gap, &bak_key, &[frame2], 1);
    assert_eq!(
        restore_pitr_to_wal_seq(&v1_gap, &rst_neg, Some(&bak_key), Some(&rst_key), 2, false)
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );
    assert!(!rst_neg.exists());

    // Malformed v2 manifests (inconsistent floor metadata / missing ckpt_commit_seq).
    let fix = build_multi_ckpt_post_ckpt_fixture(&root).await;
    let fix_bak_cipher = AeadCipher::new(&fix.bak_key);
    let orig_m = read_backup_manifest_v2(&fix.bak_dir, Some(&fix_bak_cipher)).unwrap();
    assert_eq!(orig_m.wal_archive_first_seq, Some(fix.ckpt_wal_seq + 1));
    assert_eq!(orig_m.wal_archive_last_seq, Some(fix.latest_ws));
    assert_eq!(orig_m.checkpoint_generation, Some(fix.ckpt_gen));
    assert_eq!(orig_m.checkpoint_commit_seq, Some(fix.ckpt_commit_seq));

    let bad_manifests: Vec<(&str, BackupManifestV2, ErrorCode)> = vec![
        (
            "legacy_none_floor",
            BackupManifestV2 {
                wal_archive_first_seq: None,
                ..orig_m.clone()
            },
            ErrorCode::Corruption,
        ),
        (
            "floor_mismatch",
            BackupManifestV2 {
                wal_archive_first_seq: Some(fix.ckpt_wal_seq + 2),
                ..orig_m.clone()
            },
            ErrorCode::Corruption,
        ),
        (
            "floor_zero",
            BackupManifestV2 {
                wal_archive_first_seq: Some(0),
                ..orig_m.clone()
            },
            ErrorCode::Corruption,
        ),
        (
            "bounds_without_wal",
            BackupManifestV2 {
                wal_archive_file: None,
                ..orig_m.clone()
            },
            ErrorCode::Corruption,
        ),
        (
            "last_lt_first",
            BackupManifestV2 {
                wal_archive_last_seq: Some(fix.ckpt_wal_seq),
                ..orig_m.clone()
            },
            ErrorCode::Corruption,
        ),
        (
            "missing_ckpt_commit_seq",
            BackupManifestV2 {
                checkpoint_commit_seq: None,
                ..orig_m
            },
            ErrorCode::UnsupportedVersion,
        ),
    ];

    for (label, bad_m, expected_code) in bad_manifests {
        let bad_dir = root.join(format!("bad_{label}"));
        clone_dir(&fix.bak_dir, &bad_dir);
        write_backup_manifest_v2(&bad_dir, &bad_m, Some(&fix_bak_cipher)).unwrap();
        let dst = root.join(format!("rst_{label}"));
        let err = restore_pitr_to_commit_seq(
            &bad_dir,
            &dst,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.cs_mid,
            false,
        )
        .unwrap_err();
        assert_eq!(
            err.code, expected_code,
            "case {label}: expected {expected_code:?}, got {err:?}"
        );
        assert!(!dst.exists(), "case {label} must not leave target_dir");
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w74_multi_checkpoint_post_ckpt_targeted_pitr_reconciliation() {
    let root = temp_dir("multi_ckpt");
    let fix = build_multi_ckpt_post_ckpt_fixture(&root).await;
    let rst_key = EncryptionKey::generate();

    // 1. Pre-floor targets fail closed before creating target_dir.
    let rst_pre = root.join("rst_pre");
    assert_eq!(
        restore_pitr_to_commit_seq(
            &fix.bak_dir,
            &rst_pre,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.ckpt_commit_seq - 1,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert!(!rst_pre.exists());
    assert_eq!(
        restore_pitr_to_wal_seq(
            &fix.bak_dir,
            &rst_pre,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.ckpt_wal_seq - 1,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert!(!rst_pre.exists());

    // 2. Unreachable future targets fail closed before creating target_dir.
    assert_eq!(
        restore_pitr_to_commit_seq(
            &fix.bak_dir,
            &rst_pre,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.latest_cs + 10,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &fix.bak_dir,
            &rst_pre,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.latest_ws + 10,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert!(!rst_pre.exists());

    // 3. Exact checkpoint floor restore (commit_seq == ckpt_commit_seq).
    let rst_floor = root.join("rst_floor");
    assert_eq!(
        restore_pitr_to_commit_seq(
            &fix.bak_dir,
            &rst_floor,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.ckpt_commit_seq,
            false,
        )
        .unwrap(),
        fix.ckpt_commit_seq
    );
    {
        let (j, _) = DiskJournal::open(
            &rst_floor,
            &DiskConfig {
                encryption_key: Some(rst_key.clone()),
                ..DiskConfig::default()
            },
        )
        .unwrap();
        assert_eq!(j.manifest().checkpoint_seq, fix.ckpt_wal_seq);
        assert_eq!(j.manifest().checkpoint_generation, fix.ckpt_gen);
        drop(j);

        let eng = Engine::open(disk_cfg(rst_floor, rst_key.clone()))
            .await
            .unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: fix.owner_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM alpha_items;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c",
            ),
            3
        );
        assert_eq!(
            owner.lookup_request_id(&fix.req_pre_ckpt).unwrap(),
            Some(fix.req_pre_seq)
        );
        assert_eq!(owner.lookup_request_id(&fix.req_post_keep).unwrap(), None);
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    // 4. Targeted post-checkpoint commit_seq restore AND wal_seq restore match identically.
    let rst_cs = root.join("rst_cs_mid");
    let rst_ws = root.join("rst_ws_mid");
    assert_eq!(
        restore_pitr_to_commit_seq(
            &fix.bak_dir,
            &rst_cs,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.cs_mid,
            false,
        )
        .unwrap(),
        fix.cs_mid
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &fix.bak_dir,
            &rst_ws,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.ws_mid,
            false,
        )
        .unwrap(),
        fix.ws_mid
    );

    for rst_dir in [&rst_cs, &rst_ws] {
        assert_eq!(
            peek_live_manifest_version(&rst_dir.join("manifest.vdb")).unwrap(),
            2
        );
        let (j, _) = DiskJournal::open(
            rst_dir,
            &DiskConfig {
                encryption_key: Some(rst_key.clone()),
                ..DiskConfig::default()
            },
        )
        .unwrap();
        assert_eq!(j.manifest().checkpoint_seq, fix.ckpt_wal_seq);
        assert_eq!(j.manifest().checkpoint_generation, fix.ckpt_gen);
        drop(j);

        let eng = Engine::open(disk_cfg(rst_dir.clone(), rst_key.clone()))
            .await
            .unwrap();
        assert_eq!(
            eng.bootstrap_owner("attacker", &SecretString::new("Attacker#2026!"))
                .unwrap_err()
                .code,
            ErrorCode::AlreadyExists
        );
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: fix.owner_pw.clone(),
            })
            .await
            .unwrap();

        // Exact rows: a1, a2, a3, p1, p2 (p3 excluded!).
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM alpha_items;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c",
            ),
            5
        );
        // Secondary index parity.
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM alpha_items WHERE bucket = 1;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c",
            ),
            3
        );
        // Unique index enforcement survives post-checkpoint PITR.
        assert!(owner
            .query_with_language(
                "INSERT INTO alpha_items (_id, sku, bucket, amount) VALUES ('dup', 'SKU-P1', 1, 1);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .is_err());
        // Pre-target DDL exists; post-target DDL does not.
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM post_ddl_before;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c",
            ),
            0
        );
        assert!(owner
            .query_with_language(
                "SELECT COUNT(*) AS c FROM post_ddl_after;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .is_err());
        // Sequence monotonicity strictly advances past ckpt_seq_val.
        let next_seq = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_w74') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        assert!(next_seq > fix.ckpt_seq_val);
        // G4 fingerprints: pre-ckpt and post_keep exist; post_drop excluded.
        assert!(owner
            .lookup_request_id(&fix.req_pre_ckpt)
            .unwrap()
            .is_some());
        assert_eq!(
            owner.lookup_request_id(&fix.req_post_keep).unwrap(),
            Some(fix.cs_mid)
        );
        assert_eq!(owner.lookup_request_id(&fix.req_post_drop).unwrap(), None);

        // Tenant isolation, disabled user, revoked user.
        assert!(eng
            .authenticate(Credentials {
                username: "disabled_u".to_string(),
                password: fix.disabled_pw.clone(),
            })
            .await
            .is_err());
        let alpha = eng
            .authenticate(Credentials {
                username: "alpha_u".to_string(),
                password: fix.alpha_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            alpha
                .query_with_language(
                    "SELECT * FROM beta_items;",
                    Params::new(),
                    QueryLanguage::Sql
                )
                .await
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );
        let beta = eng
            .authenticate(Credentials {
                username: "beta_u".to_string(),
                password: fix.beta_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            single_int(
                beta.query_with_language(
                    "SELECT COUNT(*) AS c FROM beta_items;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
                "c",
            ),
            1
        );
        let revoked = eng
            .authenticate(Credentials {
                username: "revoked_u".to_string(),
                password: fix.revoked_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            revoked
                .query_with_language(
                    "SELECT * FROM alpha_items;",
                    Params::new(),
                    QueryLanguage::Sql
                )
                .await
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );
        drop(revoked);
        drop(beta);
        drop(alpha);

        // Checkpoint #4 after restore preserves monotonic generation!
        let _ = owner.checkpoint().await.unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
        drop(eng);

        let (j4, _) = DiskJournal::open(
            rst_dir,
            &DiskConfig {
                encryption_key: Some(rst_key.clone()),
                ..DiskConfig::default()
            },
        )
        .unwrap();
        assert_eq!(j4.manifest().checkpoint_generation, fix.ckpt_gen + 1);
    }

    // 5. Full restore recovers all rows including p3 and post_ddl_after.
    let rst_full = root.join("rst_full");
    let full_ret = restore_backup(
        &fix.bak_dir,
        &rst_full,
        Some(&fix.bak_key),
        Some(&rst_key),
        false,
    )
    .unwrap();
    assert_eq!(full_ret, fix.latest_cs);
    {
        let eng = Engine::open(disk_cfg(rst_full, rst_key)).await.unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: fix.owner_pw,
            })
            .await
            .unwrap();
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM alpha_items;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c",
            ),
            6
        );
        assert!(owner
            .lookup_request_id(&fix.req_post_drop)
            .unwrap()
            .is_some());
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w74_post_ckpt_wal_integrity_and_security_negatives() {
    let root = temp_dir("negatives");
    let fix = build_multi_ckpt_post_ckpt_fixture(&root).await;
    let cipher = AeadCipher::new(&fix.bak_key);
    let rst_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let orig_frames = read_wal_frames(&fix.bak_dir.join("wal_archive.log"), &cipher);
    assert!(orig_frames.len() >= 5);

    // 1. Missing initial post-floor segment (drop frame 0 == ckpt_wal_seq + 1).
    let bak_miss_first = root.join("bak_miss_first");
    clone_dir(&fix.bak_dir, &bak_miss_first);
    write_wal_frames(
        &bak_miss_first.join("wal_archive.log"),
        &cipher,
        &orig_frames[1..],
    );
    let dst = root.join("rst_neg");
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_miss_first,
            &dst,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.cs_mid,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst.exists());

    // 2. Internal gap (drop middle frame).
    let bak_gap = root.join("bak_gap");
    clone_dir(&fix.bak_dir, &bak_gap);
    let mut gap_frames = orig_frames.clone();
    gap_frames.remove(2);
    write_wal_frames(&bak_gap.join("wal_archive.log"), &cipher, &gap_frames);
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_gap,
            &dst,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.cs_mid,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst.exists());

    // 3. Duplicate WAL frame sequence.
    let bak_dup = root.join("bak_dup");
    clone_dir(&fix.bak_dir, &bak_dup);
    let mut dup_frames = orig_frames.clone();
    dup_frames.insert(1, orig_frames[1].clone());
    write_wal_frames(&bak_dup.join("wal_archive.log"), &cipher, &dup_frames);
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_dup,
            &dst,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.ws_mid,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst.exists());

    // 4. Out-of-order / swapped WAL frames.
    let bak_swap = root.join("bak_swap");
    clone_dir(&fix.bak_dir, &bak_swap);
    let mut swap_frames = orig_frames.clone();
    swap_frames.swap(1, 2);
    write_wal_frames(&bak_swap.join("wal_archive.log"), &cipher, &swap_frames);
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_swap,
            &dst,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.cs_mid,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst.exists());

    // 5. Torn trailing byte in WAL archive.
    let bak_torn = root.join("bak_torn");
    clone_dir(&fix.bak_dir, &bak_torn);
    let mut wal_bytes = fs::read(bak_torn.join("wal_archive.log")).unwrap();
    wal_bytes.pop();
    fs::write(bak_torn.join("wal_archive.log"), wal_bytes).unwrap();
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_torn,
            &dst,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.cs_mid,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst.exists());

    // 6. Frame-aligned tail truncation (drop final frame -> caught by wal_archive_last_seq).
    let bak_tail_cut = root.join("bak_tail_cut");
    clone_dir(&fix.bak_dir, &bak_tail_cut);
    write_wal_frames(
        &bak_tail_cut.join("wal_archive.log"),
        &cipher,
        &orig_frames[..orig_frames.len() - 1],
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_tail_cut,
            &dst,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.cs_mid,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst.exists());

    // 7. CommitSeq <= checkpoint_commit_seq inside delta WAL fails closed.
    let bak_bad_cs = root.join("bak_bad_cs");
    clone_dir(&fix.bak_dir, &bak_bad_cs);
    let mut bad_cs_frames = orig_frames.clone();
    for (_, payload) in &mut bad_cs_frames {
        let mut e: WalEntry = serde_json::from_slice(payload).unwrap();
        if e.commit_seq.is_some() {
            e.commit_seq = Some(fix.ckpt_commit_seq);
            *payload = serde_json::to_vec(&e).unwrap();
            break;
        }
    }
    write_wal_frames(&bak_bad_cs.join("wal_archive.log"), &cipher, &bad_cs_frames);
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_bad_cs,
            &dst,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.cs_mid,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst.exists());

    // 8. Wrong backup key fails closed.
    assert!(restore_pitr_to_commit_seq(
        &fix.bak_dir,
        &dst,
        Some(&wrong_key),
        Some(&rst_key),
        fix.cs_mid,
        false,
    )
    .is_err());
    assert!(!dst.exists());

    // 9. Deleted & tampered security_catalog.vdb fail closed.
    let bak_del_sec = root.join("bak_del_sec");
    clone_dir(&fix.bak_dir, &bak_del_sec);
    fs::remove_file(bak_del_sec.join(SECURITY_CATALOG_FILE)).unwrap();
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_del_sec,
            &dst,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.cs_mid,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst.exists());

    let bak_flip_sec = root.join("bak_flip_sec");
    clone_dir(&fix.bak_dir, &bak_flip_sec);
    let mut sbytes = fs::read(bak_flip_sec.join(SECURITY_CATALOG_FILE)).unwrap();
    let mid = sbytes.len() / 2;
    sbytes[mid] ^= 0x5a;
    fs::write(bak_flip_sec.join(SECURITY_CATALOG_FILE), sbytes).unwrap();
    assert!(restore_pitr_to_commit_seq(
        &bak_flip_sec,
        &dst,
        Some(&fix.bak_key),
        Some(&rst_key),
        fix.cs_mid,
        false,
    )
    .is_err());
    assert!(!dst.exists());

    // 10. Security catalog rollback on restored post-checkpoint DB fails closed (< manifest floor).
    let rst_ok = root.join("rst_rollback_check");
    assert_eq!(
        restore_pitr_to_commit_seq(
            &fix.bak_dir,
            &rst_ok,
            Some(&fix.bak_key),
            Some(&rst_key),
            fix.cs_mid,
            false,
        )
        .unwrap(),
        fix.cs_mid
    );
    let (j, _) = DiskJournal::open(
        &rst_ok,
        &DiskConfig {
            encryption_key: Some(rst_key.clone()),
            ..DiskConfig::default()
        },
    )
    .unwrap();
    assert_eq!(j.manifest().security_catalog_generation, Some(fix.sec_gen));
    drop(j);
    let loaded_old = SecurityManager::load_encrypted_catalog_any(
        SecurityConfig::default(),
        &fix.old_sec_cat_path,
        &fix.src_key,
        1,
    )
    .unwrap();
    assert!(loaded_old.generation < fix.sec_gen);
    loaded_old
        .manager
        .save_encrypted_catalog_v2(
            &rst_ok.join(SECURITY_CATALOG_FILE),
            &rst_key,
            loaded_old.generation,
            &loaded_old.extended,
        )
        .unwrap();
    let rb_err = Engine::open(disk_cfg(rst_ok, rst_key))
        .await
        .expect_err("rolled-back security_catalog.vdb generation must fail closed");
    assert_eq!(rb_err.code, ErrorCode::Corruption);

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
mod sigkill_post_ckpt {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;
    use std::time::{Duration, Instant};
    use varta_core::SECURITY_CATALOG_INIT_MARKER;
    use varta_security::SECURITY_CATALOG_V2_MARKER_BYTES;
    use varta_storage::{ChunkedBackupWriter, BACKUP_FORMAT_CHUNKED_V2, MIN_BACKUP_CHUNK_BYTES};

    const TEST_NAME: &str =
        "sigkill_post_ckpt::w74_sigkill_mid_post_ckpt_pitr_restore_fails_closed";
    const ENV_BAK: &str = "VARTA_W74_PITR_BAK";
    const ENV_DST: &str = "VARTA_W74_PITR_DST";
    const ENV_BKEY: &str = "VARTA_W74_PITR_BKEY";
    const ENV_TKEY: &str = "VARTA_W74_PITR_TKEY";
    const ENV_CS: &str = "VARTA_W74_PITR_CS";

    const BASE_CKPT_SEQ: u64 = 100;
    const BASE_CKPT_GEN: u64 = 4;
    const BASE_COMMIT_SEQ: u64 = 80;
    const DELTA_FRAMES: u64 = 30_000;
    const LAST_WAL_SEQ: u64 = BASE_CKPT_SEQ + DELTA_FRAMES;
    const LAST_COMMIT_SEQ: u64 = BASE_COMMIT_SEQ + DELTA_FRAMES - 1;

    fn encode_key_hex(k: &EncryptionKey) -> String {
        k.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn decode_key_hex(hex: &str) -> EncryptionKey {
        assert_eq!(hex.len(), 64);
        let mut raw = [0u8; 32];
        for (i, slot) in raw.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
        }
        EncryptionKey::from_bytes(raw)
    }

    async fn build_synth_post_ckpt_backup(
        root: &Path,
        bak_dir: &Path,
        bak_key: &EncryptionKey,
        owner_pw: &SecretString,
    ) {
        fs::create_dir_all(bak_dir).unwrap();
        let bak_cipher = AeadCipher::new(bak_key);

        let seed_dir = root.join("seed_sec");
        let seed_key = EncryptionKey::generate();
        let eng = Engine::open(disk_cfg(seed_dir.clone(), seed_key.clone()))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", owner_pw).unwrap();
        eng.shutdown_and_wait().await;
        let loaded = SecurityManager::load_encrypted_catalog_any(
            SecurityConfig::default(),
            &seed_dir.join(SECURITY_CATALOG_FILE),
            &seed_key,
            1,
        )
        .unwrap();
        loaded
            .manager
            .save_encrypted_catalog_v2(
                &bak_dir.join(SECURITY_CATALOG_FILE),
                bak_key,
                loaded.generation.max(1),
                &loaded.extended,
            )
            .unwrap();
        fs::write(
            bak_dir.join(SECURITY_CATALOG_INIT_MARKER),
            SECURITY_CATALOG_V2_MARKER_BYTES,
        )
        .unwrap();

        let ckpt_json = serde_json::json!({
            "seq": BASE_CKPT_SEQ,
            "checkpoint_commit_seq": BASE_COMMIT_SEQ,
            "collections": {},
            "branches": [],
            "min_retained_seq": 0,
            "rules": [],
            "sequences": [],
            "idempotency_markers": [],
            "idempotency_fingerprints": []
        });
        let ckpt_bytes = serde_json::to_vec(&ckpt_json).unwrap();
        let mut writer =
            ChunkedBackupWriter::new(bak_dir, MIN_BACKUP_CHUNK_BYTES, Some(&bak_cipher)).unwrap();
        writer.write_all(&ckpt_bytes).unwrap();
        let summary = writer.finish().unwrap();

        let wal_file = fs::File::create(bak_dir.join("wal_archive.log")).unwrap();
        let mut wal_buf = std::io::BufWriter::new(wal_file);
        let pad = "q".repeat(128);
        for offset in 1..=DELTA_FRAMES {
            let seq = BASE_CKPT_SEQ + offset;
            let (op, commit_seq) = if offset == 1 {
                (
                    StorageOp::CreateCollection {
                        name: "ledger".to_string(),
                        schema: None,
                    },
                    None,
                )
            } else {
                (
                    StorageOp::PutRecord {
                        collection: "ledger".to_string(),
                        doc_canonical_json: format!(
                            "{{\"_id\":\"row_{seq}\",\"pad\":\"{pad}\",\"seq\":{seq}}}"
                        ),
                    },
                    Some(BASE_COMMIT_SEQ + offset - 1),
                )
            };
            let entry = WalEntry {
                seq,
                txn_id: (seq as u128).to_be_bytes(),
                commit_seq,
                ops: vec![op],
            };
            let payload = serde_json::to_vec(&entry).unwrap();
            let frame = encode_frame(
                MAGIC_WAL,
                seq,
                &payload,
                64 * 1024 * 1024,
                Some(&bak_cipher),
            )
            .unwrap();
            wal_buf.write_all(&frame).unwrap();
        }
        wal_buf.flush().unwrap();
        drop(wal_buf);

        let manifest = BackupManifestV2 {
            format_version: BACKUP_FORMAT_CHUNKED_V2,
            encrypted: true,
            checkpoint_seq: BASE_CKPT_SEQ,
            chunk_size_bytes: MIN_BACKUP_CHUNK_BYTES,
            total_payload_bytes: summary.total_payload_bytes,
            chunk_chain_sha256: summary.chunk_chain_sha256,
            chunks: summary.chunks,
            wal_archive_file: Some("wal_archive.log".to_string()),
            has_security_catalog: true,
            wal_archive_first_seq: Some(BASE_CKPT_SEQ + 1),
            wal_archive_last_seq: Some(LAST_WAL_SEQ),
            checkpoint_generation: Some(BASE_CKPT_GEN),
            checkpoint_commit_seq: Some(BASE_COMMIT_SEQ),
        };
        write_backup_manifest_v2(bak_dir, &manifest, Some(&bak_cipher)).unwrap();
    }

    #[tokio::test]
    async fn w74_sigkill_mid_post_ckpt_pitr_restore_fails_closed() {
        if let Some(bak_str) = std::env::var_os(ENV_BAK) {
            let dst = PathBuf::from(std::env::var_os(ENV_DST).unwrap());
            let bkey = decode_key_hex(&std::env::var(ENV_BKEY).unwrap());
            let tkey = decode_key_hex(&std::env::var(ENV_TKEY).unwrap());
            let target_cs: u64 = std::env::var(ENV_CS).unwrap().parse().unwrap();
            let _ = restore_pitr_to_commit_seq(
                PathBuf::from(bak_str),
                dst,
                Some(&bkey),
                Some(&tkey),
                target_cs,
                false,
            );
            return;
        }

        let root = temp_dir("sigkill");
        let bak_dir = root.join("bak_synth");
        let bak_key = EncryptionKey::generate();
        let target_key = EncryptionKey::generate();
        let owner_pw = SecretString::new("W74SigkillOwner#2026!");

        build_synth_post_ckpt_backup(&root, &bak_dir, &bak_key, &owner_pw).await;

        // Positive control (5 delta rows after checkpoint floor).
        let pos_dir = root.join("rst_pos");
        assert_eq!(
            restore_pitr_to_commit_seq(
                &bak_dir,
                &pos_dir,
                Some(&bak_key),
                Some(&target_key),
                BASE_COMMIT_SEQ + 5,
                false,
            )
            .unwrap(),
            BASE_COMMIT_SEQ + 5
        );
        {
            let (j, _) = DiskJournal::open(
                &pos_dir,
                &DiskConfig {
                    encryption_key: Some(target_key.clone()),
                    ..DiskConfig::default()
                },
            )
            .unwrap();
            assert_eq!(j.manifest().checkpoint_seq, BASE_CKPT_SEQ);
            assert_eq!(j.manifest().checkpoint_generation, BASE_CKPT_GEN);
            drop(j);
            let eng = Engine::open(disk_cfg(pos_dir, target_key.clone()))
                .await
                .unwrap();
            let owner = eng
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: owner_pw.clone(),
                })
                .await
                .unwrap();
            assert_eq!(
                single_int(
                    owner
                        .query_with_language(
                            "SELECT COUNT(*) AS cnt FROM ledger;",
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await
                        .unwrap(),
                    "cnt",
                ),
                5
            );
            drop(owner);
            eng.shutdown_and_wait().await;
        }

        // Spawn child and deliver SIGKILL (signal 9) as soon as WAL staging begins.
        let target_dir = root.join("rst_killed");
        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(ENV_BAK, &bak_dir)
            .env(ENV_DST, &target_dir)
            .env(ENV_BKEY, encode_key_hex(&bak_key))
            .env(ENV_TKEY, encode_key_hex(&target_key))
            .env(ENV_CS, LAST_COMMIT_SEQ.to_string())
            .spawn()
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(60);
        let mut saw_inflight = false;
        while Instant::now() < deadline {
            if target_dir.join("wal.tmp").exists() || target_dir.join("wal.log").exists() {
                child.kill().unwrap();
                saw_inflight = true;
                break;
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before SIGKILL could fire: {status:?}");
            }
            std::thread::yield_now();
        }
        assert!(saw_inflight, "timed out waiting for WAL restore staging");
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), Some(9));

        assert!(!target_dir.join("manifest.vdb").exists());
        assert!(target_dir.join(SECURITY_CATALOG_FILE).exists());
        assert!(target_dir.join(SECURITY_CATALOG_INIT_MARKER).exists());

        assert_eq!(
            Engine::open(disk_cfg(target_dir.clone(), target_key.clone()))
                .await
                .unwrap_err()
                .code,
            ErrorCode::Corruption
        );
        assert!(!target_dir.join("manifest.vdb").exists());
        assert_eq!(
            restore_pitr_to_commit_seq(
                &bak_dir,
                &target_dir,
                Some(&bak_key),
                Some(&target_key),
                BASE_COMMIT_SEQ + 5,
                false,
            )
            .unwrap_err()
            .code,
            ErrorCode::AlreadyExists
        );

        let retry_dir = root.join("rst_clean_retry");
        assert_eq!(
            restore_pitr_to_commit_seq(
                &bak_dir,
                &retry_dir,
                Some(&bak_key),
                Some(&target_key),
                BASE_COMMIT_SEQ + 12,
                false,
            )
            .unwrap(),
            BASE_COMMIT_SEQ + 12
        );
        let (j_retry, _) = DiskJournal::open(
            &retry_dir,
            &DiskConfig {
                encryption_key: Some(target_key.clone()),
                ..DiskConfig::default()
            },
        )
        .unwrap();
        assert_eq!(j_retry.manifest().checkpoint_seq, BASE_CKPT_SEQ);
        assert_eq!(j_retry.manifest().checkpoint_generation, BASE_CKPT_GEN);
        drop(j_retry);
        let eng = Engine::open(disk_cfg(retry_dir, target_key)).await.unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw,
            })
            .await
            .unwrap();
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS cnt FROM ledger;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "cnt",
            ),
            12
        );
        drop(owner);
        eng.shutdown_and_wait().await;

        let _ = fs::remove_dir_all(&root);
    }
}

#[tokio::test]
async fn w74_post_ckpt_reopen_preserves_commit_seq_and_rejects_corrupt_meta() {
    let root = temp_dir("reopen_ckpt_cs");
    let src_dir = root.join("src");
    let bak_empty_wal = root.join("bak_empty_wal");
    let bak_post_reopen = root.join("bak_post_reopen");
    let rst_floor = root.join("rst_floor");
    let rst_after = root.join("rst_after");
    let rst_neg = root.join("rst_neg");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let dst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W74ReopenOwner#2026!");

    // 1. Interleaved DDL + NEXTVAL + DML -> checkpoint -> reopen preserves CommitSeq != WalSeq.
    let (ckpt_wal_seq, ckpt_cs) = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone()))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE t_reopen (_id TEXT PRIMARY KEY, v INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE s_reopen START 1 INCREMENT 1 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let _ = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('s_reopen') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        owner
            .query_with_language(
                "INSERT INTO t_reopen (_id, v) VALUES ('r1', 10);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let _ = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('s_reopen') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        owner
            .query_with_language(
                "INSERT INTO t_reopen (_id, v) VALUES ('r2', 20);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let ws = owner.checkpoint().await.unwrap();
        let cs = eng.metrics().latest_commit_seq;
        assert_eq!(eng.metrics().latest_wal_seq, ws);
        assert!(ws > cs + 2, "expected DDL+seq drift ws={ws} cs={cs}");
        drop(owner);
        eng.shutdown_and_wait().await;
        (ws, cs)
    };

    // Reopen: metrics must keep latest_commit_seq == ckpt_cs (NOT ckpt_wal_seq), immediate
    // backup must have matching checkpoint_commit_seq, and the next DML commit must advance
    // CommitSeq to ckpt_cs + 1.
    let next_cs = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone()))
            .await
            .unwrap();
        let m = eng.metrics();
        assert_eq!(m.latest_commit_seq, ckpt_cs);
        assert_eq!(m.latest_wal_seq, ckpt_wal_seq);
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        let bak_ret = owner
            .backup_chunked(&bak_empty_wal, Some(bak_key.clone()), false, 4096)
            .await
            .unwrap();
        assert_eq!(bak_ret, ckpt_cs);

        owner
            .query_with_language(
                "INSERT INTO t_reopen (_id, v) VALUES ('r3', 30);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let cs_after = eng.metrics().latest_commit_seq;
        assert_eq!(cs_after, ckpt_cs + 1);
        let bak_after_ret = owner
            .backup_chunked(&bak_post_reopen, Some(bak_key.clone()), false, 4096)
            .await
            .unwrap();
        assert_eq!(bak_after_ret, cs_after);
        drop(owner);
        eng.shutdown_and_wait().await;
        cs_after
    };

    let bak_cipher = AeadCipher::new(&bak_key);
    let empty_manifest = read_backup_manifest_v2(&bak_empty_wal, Some(&bak_cipher)).unwrap();
    assert!(empty_manifest.wal_archive_file.is_none());
    assert_eq!(empty_manifest.checkpoint_seq, ckpt_wal_seq);
    assert_eq!(empty_manifest.checkpoint_commit_seq, Some(ckpt_cs));

    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_empty_wal,
            &rst_floor,
            Some(&bak_key),
            Some(&dst_key),
            ckpt_cs,
            false
        )
        .unwrap(),
        ckpt_cs
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_empty_wal,
            &rst_neg,
            Some(&bak_key),
            Some(&dst_key),
            ckpt_wal_seq,
            false
        )
        .expect_err("WAL seq must not satisfy commit_seq PITR on no-WAL backup")
        .code,
        ErrorCode::NotFound
    );
    assert!(!rst_neg.exists());
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_post_reopen,
            &rst_after,
            Some(&bak_key),
            Some(&dst_key),
            next_cs,
            false
        )
        .unwrap(),
        next_cs
    );
    let cycle_ws = {
        let eng = Engine::open(disk_cfg(rst_after.clone(), dst_key.clone()))
            .await
            .unwrap();
        assert_eq!(eng.metrics().latest_commit_seq, next_cs);
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM t_reopen;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c",
            ),
            3
        );
        // Repeated backup -> restore -> checkpoint -> reopen -> backup -> restore cycle.
        let ws = owner.checkpoint().await.unwrap();
        assert!(ws > next_cs);
        drop(owner);
        eng.shutdown_and_wait().await;
        ws
    };
    let bak_cycle2 = root.join("bak_cycle2");
    let rst_cycle2 = root.join("rst_cycle2");
    {
        let eng = Engine::open(disk_cfg(rst_after.clone(), dst_key.clone()))
            .await
            .unwrap();
        let m = eng.metrics();
        assert_eq!(m.latest_commit_seq, next_cs);
        assert_eq!(m.latest_wal_seq, cycle_ws);
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        let cycle2_outcome = owner
            .backup_chunked_outcome(&bak_cycle2, Some(bak_key.clone()), false, 4096)
            .await
            .unwrap();
        assert_eq!(cycle2_outcome.commit_seq, next_cs);
        assert_eq!(cycle2_outcome.wal_seq, cycle_ws);
        assert_eq!(cycle2_outcome.checkpoint_seq, cycle_ws);
        assert_eq!(cycle2_outcome.checkpoint_commit_seq, Some(next_cs));
        assert_eq!(cycle2_outcome.frames_copied, 0);
        drop(owner);
        eng.shutdown_and_wait().await;
    }
    let cycle2_manifest = read_backup_manifest_v2(&bak_cycle2, Some(&bak_cipher)).unwrap();
    assert!(cycle2_manifest.wal_archive_file.is_none());
    assert_eq!(cycle2_manifest.checkpoint_seq, cycle_ws);
    assert_eq!(cycle2_manifest.checkpoint_commit_seq, Some(next_cs));
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_cycle2,
            &rst_cycle2,
            Some(&bak_key),
            Some(&dst_key),
            next_cs,
            false
        )
        .unwrap(),
        next_cs
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_cycle2,
            &rst_neg,
            Some(&bak_key),
            Some(&dst_key),
            cycle_ws,
            false
        )
        .expect_err("repeated cycle WAL seq must fail NotFound for commit_seq PITR")
        .code,
        ErrorCode::NotFound
    );
    assert!(!rst_neg.exists());

    // 2. Zero-DML checkpoint with DDL+NEXTVAL: reopen preserves latest_commit_seq == 0.
    let zero_dir = root.join("zero_dml");
    let zero_key = EncryptionKey::generate();
    let zero_ws = {
        let eng = Engine::open(disk_cfg(zero_dir.clone(), zero_key.clone()))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE s_zero START 1 INCREMENT 1 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let _ = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('s_zero') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        let ws = owner.checkpoint().await.unwrap();
        assert!(ws >= 2);
        assert_eq!(eng.metrics().latest_commit_seq, 0);
        drop(owner);
        eng.shutdown_and_wait().await;
        ws
    };
    {
        let eng = Engine::open(disk_cfg(zero_dir, zero_key)).await.unwrap();
        assert_eq!(eng.metrics().latest_commit_seq, 0);
        assert_eq!(eng.metrics().latest_wal_seq, zero_ws);
        eng.shutdown_and_wait().await;
    }

    // 3. Negative live checkpoint metadata cases: fail closed with ErrorCode::Corruption.
    let neg_cases = [
        (
            "cs_gt_seq",
            2u64,
            r#"{"seq":2,"checkpoint_commit_seq":5,"collections":{},"branches":[],"min_retained_seq":0,"rules":[],"sequences":[],"idempotency_markers":[],"idempotency_fingerprints":[]}"#,
        ),
        (
            "ver_gt_cs",
            5u64,
            r#"{"seq":5,"checkpoint_commit_seq":2,"collections":{"t":{"def":{"name":"t","schema":null,"indexes":{}},"docs_canonical_json":[],"version_history":[{"id":"x","seq":4,"doc_canonical_json":"{\"_id\":\"x\"}"}]}},"branches":[],"min_retained_seq":0,"rules":[],"sequences":[],"idempotency_markers":[],"idempotency_fingerprints":[]}"#,
        ),
        (
            "dup_cs_null_then_int",
            5u64,
            r#"{"seq":5,"checkpoint_commit_seq":null,"checkpoint_commit_seq":1,"collections":{},"branches":[],"min_retained_seq":0,"rules":[],"sequences":[],"idempotency_markers":[],"idempotency_fingerprints":[]}"#,
        ),
    ];
    for (label, seq, payload) in neg_cases {
        let dir = root.join(format!("neg_{label}"));
        let key = EncryptionKey::generate();
        let cipher = AeadCipher::new(&key);
        let dcfg = DiskConfig {
            encryption_key: Some(key.clone()),
            ..DiskConfig::default()
        };
        let (mut j, _) = DiskJournal::open(&dir, &dcfg).unwrap();
        let (idx_name, _) = varta_storage::write_chunked_live_checkpoint_with(
            &dir,
            seq,
            16 * 1024 * 1024,
            Some(&cipher),
            1,
            varta_storage::DEFAULT_LIVE_CKPT_CHUNK_BYTES,
            |w| {
                w.write_all(payload.as_bytes()).unwrap();
                Ok(())
            },
        )
        .unwrap();
        j.publish_chunked_checkpoint_and_reclaim_wal(seq, 1, idx_name)
            .unwrap();
        drop(j);
        let err = Engine::open(disk_cfg(dir, key))
            .await
            .expect_err(&format!("case {label} must fail closed"));
        assert_eq!(err.code, ErrorCode::Corruption, "case {label}: {err:?}");
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
#[ignore = "Heavy 1M post-checkpoint targeted PITR qualification — run in release mode on CI/lab host"]
async fn wave76_1m_post_ckpt_targeted_pitr_and_concurrent_stress() {
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tokio::sync::Barrier;

    fn rss_kib() -> u64 {
        let pid = std::process::id().to_string();
        let Ok(out) = Command::new("ps").args(["-o", "rss=", "-p", &pid]).output() else {
            return 0;
        };
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u64>()
            .unwrap_or(0)
    }

    fn proc_mem_kib() -> (u64, u64) {
        if let Ok(status) = fs::read_to_string("/proc/self/status") {
            let mut vm_rss = 0u64;
            let mut vm_hwm = 0u64;
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    vm_rss = rest
                        .split_whitespace()
                        .next()
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0);
                } else if let Some(rest) = line.strip_prefix("VmHWM:") {
                    vm_hwm = rest
                        .split_whitespace()
                        .next()
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0);
                }
            }
            if vm_rss > 0 || vm_hwm > 0 {
                return (vm_rss, vm_hwm);
            }
        }
        (rss_kib(), 0)
    }

    fn log_mem_phase(phase: &str, peak_rss: &mut u64, peak_vm_hwm: &mut u64) {
        let (vm_rss, vm_hwm) = proc_mem_kib();
        let ps_rss = rss_kib();
        *peak_rss = (*peak_rss).max(ps_rss);
        *peak_vm_hwm = (*peak_vm_hwm).max(vm_hwm);
        println!(
            "{{\"kind\":\"wave76_1m_mem_phase\",\"phase\":\"{phase}\",\"ps_rss_kib\":{ps_rss},\"vm_rss_kib\":{vm_rss},\"vm_hwm_kib\":{vm_hwm}}}"
        );
    }

    let total_docs: i64 = 1_000_000;
    let batch_size: i64 = 1_000;
    let expected_pre_sum: i64 = 499_500_000;

    let root = temp_dir("w76_1m_post_ckpt");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak_post_reopen");
    let rst_dir = root.join("rst_pitr");
    let rst_neg = root.join("rst_neg");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::from_bytes([0xa5; 32]);

    let owner_pw = SecretString::new("W76Owner1M#2026!");
    let reader_pw = SecretString::new("W76Reader1M#2026!");
    let disabled_pw = SecretString::new("W76Disabled1M#2026!");

    let req_pre_ckpt = "w76-1m-pre-ckpt";
    let req_post_keep = "w76-1m-post-keep";
    let req_post_drop = "w76-1m-post-drop";
    let req_after_bak = "w76-1m-after-bak";
    let conc_writers: usize = 4;
    let conc_iters: usize = 16;

    let mut peak_rss = 0u64;
    let mut peak_vm_hwm = 0u64;
    log_mem_phase("start", &mut peak_rss, &mut peak_vm_hwm);
    let t_write = Instant::now();

    // 1. Write 1,000,000 docs (batched, bounded memory, default max_frame_bytes=16 MiB)
    //    with DDL, inline UNIQUE constraint, named UNIQUE INDEX, and CREATE SEQUENCE/NEXTVAL
    //    interleaved with DML so physical wal_seq != logical commit_seq.
    let (ckpt_wal_seq, ckpt_cs, req_pre_cs, pre_seq_val) = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone()))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();

        owner
            .query_with_language(
                "CREATE TABLE items (_id TEXT PRIMARY KEY, bucket INT NOT NULL, amount INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE INDEX idx_items_bucket ON items (bucket);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE uniq_items (_id TEXT PRIMARY KEY, code TEXT NOT NULL, UNIQUE (code));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE UNIQUE INDEX idx_uniq_code ON uniq_items (code);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE conc_items (_id TEXT PRIMARY KEY, worker INT NOT NULL, iter INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE seq_w76 START 1000 INCREMENT 5 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let n0 = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_w76') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        assert_eq!(n0, 1000);

        let read_grants = BTreeMap::from([
            ("items".to_string(), BTreeSet::from([Permission::Read])),
            ("uniq_items".to_string(), BTreeSet::from([Permission::Read])),
        ]);
        owner
            .create_user("reader_w76", &reader_pw, read_grants.clone())
            .unwrap();
        owner
            .create_user("disabled_w76", &disabled_pw, read_grants)
            .unwrap();
        owner.disable_user("disabled_w76").unwrap();

        owner
            .query_with_language(
                "INSERT INTO uniq_items (_id, code) VALUES ('u0', 'CODE-0');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let tx_pre = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                tx_pre,
                "INSERT INTO items (_id, bucket, amount) VALUES ('d0000000', 0, 0);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let pre_cs = owner
            .commit_managed_idempotent(tx_pre, req_pre_ckpt)
            .await
            .unwrap();

        let mut inserted: i64 = 1;
        let mut mid_seq_val = n0;
        while inserted < total_docs {
            let end = (inserted + batch_size).min(total_docs);
            let tx = owner.begin_managed().unwrap();
            for i in inserted..end {
                owner
                    .query_managed_with_language(
                        tx,
                        &format!(
                            "INSERT INTO items (_id, bucket, amount) VALUES ('d{i:07}', {}, {});",
                            i % 100,
                            i % 1000
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
            }
            owner.commit_managed(tx).await.unwrap();
            inserted = end;
            if inserted == 500_000 {
                mid_seq_val = single_int(
                    owner
                        .query_with_language(
                            "SELECT NEXTVAL('seq_w76') AS v;",
                            Params::new(),
                            QueryLanguage::Sql,
                        )
                        .await
                        .unwrap(),
                    "v",
                );
                assert_eq!(mid_seq_val, 1005);
            }
            if inserted % 250_000 == 0 || inserted == total_docs {
                log_mem_phase(
                    &format!("write_{inserted}"),
                    &mut peak_rss,
                    &mut peak_vm_hwm,
                );
            }
        }

        let c_ws = owner.checkpoint().await.unwrap();
        log_mem_phase(
            "after_checkpoint_pre_shutdown",
            &mut peak_rss,
            &mut peak_vm_hwm,
        );
        let c_m = eng.metrics();
        assert_eq!(c_m.latest_wal_seq, c_ws);
        assert!(
            c_ws > c_m.latest_commit_seq,
            "expected interleaved DDL/seq drift: wal_seq={c_ws}, commit_seq={}",
            c_m.latest_commit_seq
        );
        drop(owner);
        eng.shutdown_and_wait().await;
        log_mem_phase("after_write_shutdown", &mut peak_rss, &mut peak_vm_hwm);
        (c_ws, c_m.latest_commit_seq, pre_cs, mid_seq_val)
    };
    let write_elapsed_s = t_write.elapsed().as_secs_f64();

    assert_eq!(
        peek_live_manifest_version(&src_dir.join("manifest.vdb")).unwrap(),
        2
    );
    let ckpt_gen = {
        let m = DiskJournal::read_manifest_only(
            &src_dir,
            &DiskConfig {
                encryption_key: Some(src_key.clone()),
                ..DiskConfig::default()
            },
        )
        .unwrap();
        assert_eq!(m.checkpoint_seq, ckpt_wal_seq);
        assert!(m.checkpoint_generation >= 1);
        m.checkpoint_generation
    };
    log_mem_phase("after_src_manifest_check", &mut peak_rss, &mut peak_vm_hwm);

    // 2. Reopen checkpointed 1M DB, verify sequence-domain preservation, execute post-reopen
    //    DML + sequence + unique-indexed inserts, then run concurrent idempotent commits
    //    simultaneously with encrypted backup_chunked.
    let (
        target_cs,
        target_ws,
        req_post_keep_cs,
        seq_at_target,
        bak_elapsed_s,
        bak_ret,
        conc_req_ids,
    ) = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone()))
            .await
            .unwrap();
        log_mem_phase("after_reopen_for_backup", &mut peak_rss, &mut peak_vm_hwm);
        let m_reopen = eng.metrics();
        assert_eq!(m_reopen.latest_commit_seq, ckpt_cs);
        assert_eq!(m_reopen.latest_wal_seq, ckpt_wal_seq);
        assert!(m_reopen.latest_wal_seq > m_reopen.latest_commit_seq);

        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();

        owner
            .query_with_language(
                "INSERT INTO items (_id, bucket, amount) VALUES ('d_post_keep', 0, 42);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO uniq_items (_id, code) VALUES ('u_keep', 'CODE-KEEP');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let s_target = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_w76') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        assert_eq!(s_target, pre_seq_val + 5);

        let tx_keep = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                tx_keep,
                "INSERT INTO items (_id, bucket, amount) VALUES ('d_post_keep_idem', 1, 58);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let keep_cs = owner
            .commit_managed_idempotent(tx_keep, req_post_keep)
            .await
            .unwrap();
        let m_target = eng.metrics();
        assert_eq!(keep_cs, m_target.latest_commit_seq);
        assert!(m_target.latest_commit_seq > ckpt_cs);
        assert!(m_target.latest_wal_seq > m_target.latest_commit_seq);

        // Post-target batch that MUST be absent after targeted restore.
        owner
            .query_with_language(
                "INSERT INTO items (_id, bucket, amount) VALUES ('d_post_drop', 0, 999);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO uniq_items (_id, code) VALUES ('u_drop', 'CODE-DROP');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let s_after = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_w76') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        assert!(s_after > s_target);
        let tx_drop = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                tx_drop,
                "INSERT INTO items (_id, bucket, amount) VALUES ('d_post_drop_idem', 2, 777);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let drop_cs = owner
            .commit_managed_idempotent(tx_drop, req_post_drop)
            .await
            .unwrap();
        assert!(drop_cs > m_target.latest_commit_seq);
        log_mem_phase("after_post_reopen_dml", &mut peak_rss, &mut peak_vm_hwm);

        // Concurrent idempotent commits racing directly with backup_chunked (Defect C stress).
        let barrier = Arc::new(Barrier::new(conc_writers + 1));
        let mut handles = Vec::with_capacity(conc_writers);
        let mut expected_conc_reqs = Vec::with_capacity(conc_writers * conc_iters);
        for w in 0..conc_writers {
            let sess = owner.clone();
            let bar = Arc::clone(&barrier);
            for i in 0..conc_iters {
                expected_conc_reqs.push(format!("w76-conc-w{w}-i{i:02}"));
            }
            handles.push(tokio::spawn(async move {
                bar.wait().await;
                let mut seqs = Vec::with_capacity(conc_iters);
                for i in 0..conc_iters {
                    let tx = sess.begin_managed().unwrap();
                    sess.query_managed_with_language(
                        tx,
                        &format!(
                            "INSERT INTO conc_items (_id, worker, iter) VALUES ('c_w{w}_i{i:02}', {w}, {i});"
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    let req = format!("w76-conc-w{w}-i{i:02}");
                    let cs = sess.commit_managed_idempotent(tx, &req).await.unwrap();
                    seqs.push(cs);
                }
                seqs
            }));
        }

        let bak_sess = owner.clone();
        let bak_path = bak_dir.clone();
        let bak_k = bak_key.clone();
        let bar_bak = Arc::clone(&barrier);
        let bak_handle = tokio::spawn(async move {
            bar_bak.wait().await;
            let t0 = Instant::now();
            let ret = bak_sess
                .backup_chunked(
                    &bak_path,
                    Some(bak_k),
                    false,
                    varta_storage::DEFAULT_BACKUP_CHUNK_BYTES,
                )
                .await
                .unwrap();
            (ret, t0.elapsed().as_secs_f64())
        });

        let (ret, bk_s) = tokio::time::timeout(Duration::from_secs(180), bak_handle)
            .await
            .expect("backup_chunked deadlocked or timed out under concurrent idempotent commits")
            .unwrap();
        for h in handles {
            let seqs = tokio::time::timeout(Duration::from_secs(180), h)
                .await
                .expect("concurrent idempotent writer deadlocked or timed out")
                .unwrap();
            for cs in seqs {
                assert!(cs > m_target.latest_commit_seq);
            }
        }
        assert!(ret >= drop_cs);
        log_mem_phase(
            "after_backup_and_conc_writes",
            &mut peak_rss,
            &mut peak_vm_hwm,
        );

        // Record an extra later batch after backup_chunked finishes.
        let tx_final = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                tx_final,
                "INSERT INTO items (_id, bucket, amount) VALUES ('d_after_bak', 3, 555);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let final_cs = owner
            .commit_managed_idempotent(tx_final, req_after_bak)
            .await
            .unwrap();
        assert!(final_cs > ret);

        drop(owner);
        eng.shutdown_and_wait().await;
        log_mem_phase("after_step2_shutdown", &mut peak_rss, &mut peak_vm_hwm);
        (
            m_target.latest_commit_seq,
            m_target.latest_wal_seq,
            keep_cs,
            s_target,
            bk_s,
            ret,
            expected_conc_reqs,
        )
    };

    let bak_cipher = AeadCipher::new(&bak_key);
    let manifest = read_backup_manifest_v2(&bak_dir, Some(&bak_cipher)).unwrap();
    assert_eq!(manifest.checkpoint_seq, ckpt_wal_seq);
    assert_eq!(manifest.checkpoint_generation, Some(ckpt_gen));
    assert_eq!(manifest.checkpoint_commit_seq, Some(ckpt_cs));
    assert_eq!(manifest.wal_archive_first_seq, Some(ckpt_wal_seq + 1));
    assert!(manifest.wal_archive_last_seq.is_some());

    // Negative controls: 0, pre-checkpoint floor, wrong backup key.
    assert_eq!(
        restore_pitr_to_commit_seq(&bak_dir, &rst_neg, Some(&bak_key), Some(&rst_key), 0, false)
            .unwrap_err()
            .code,
        ErrorCode::InvalidQuery
    );
    assert!(!rst_neg.exists());
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_neg,
            Some(&bak_key),
            Some(&rst_key),
            ckpt_cs - 1,
            false
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert!(!rst_neg.exists());
    let wrong_bak_err = restore_pitr_to_commit_seq(
        &bak_dir,
        &rst_neg,
        Some(&wrong_key),
        Some(&rst_key),
        target_cs,
        false,
    )
    .expect_err("wrong backup key must fail closed");
    assert!(matches!(
        wrong_bak_err.code,
        ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
    ));

    // 3. Targeted post-checkpoint PITR restore to target_cs (strictly after ckpt_cs).
    let t_rst = Instant::now();
    let got_cs = restore_pitr_to_commit_seq(
        &bak_dir,
        &rst_dir,
        Some(&bak_key),
        Some(&rst_key),
        target_cs,
        false,
    )
    .unwrap();
    let pitr_copy_s = t_rst.elapsed().as_secs_f64();
    log_mem_phase("after_pitr_copy", &mut peak_rss, &mut peak_vm_hwm);
    assert_eq!(got_cs, target_cs);
    assert_eq!(
        peek_live_manifest_version(&rst_dir.join("manifest.vdb")).unwrap(),
        2
    );
    {
        let m_rst = DiskJournal::read_manifest_only(
            &rst_dir,
            &DiskConfig {
                encryption_key: Some(rst_key.clone()),
                ..DiskConfig::default()
            },
        )
        .unwrap();
        assert_eq!(m_rst.checkpoint_seq, ckpt_wal_seq);
        assert_eq!(m_rst.checkpoint_generation, ckpt_gen);
    }
    log_mem_phase("after_rst_manifest_check", &mut peak_rss, &mut peak_vm_hwm);
    assert!(rst_dir.join(SECURITY_CATALOG_FILE).exists());

    // Wrong key must fail reopening restored DB.
    let wrong_open_err = Engine::open(disk_cfg(rst_dir.clone(), wrong_key))
        .await
        .expect_err("wrong restore key must fail open");
    assert!(matches!(
        wrong_open_err.code,
        ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
    ));

    let t_open = Instant::now();
    let eng = Engine::open(disk_cfg(rst_dir.clone(), rst_key))
        .await
        .unwrap();
    let reopen_s = t_open.elapsed().as_secs_f64();
    log_mem_phase("after_rst_reopen", &mut peak_rss, &mut peak_vm_hwm);
    assert_eq!(eng.metrics().latest_commit_seq, target_cs);

    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw,
        })
        .await
        .unwrap();

    let agg = rows_of(
        owner
            .query_with_language(
                "SELECT COUNT(*) AS cnt, SUM(amount) AS total FROM items;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(agg[0].get("cnt"), Some(&Value::Int(total_docs + 2)));
    assert_eq!(
        agg[0].get("total"),
        Some(&Value::Int(expected_pre_sum + 42 + 58))
    );
    assert_eq!(
        single_int(
            owner
                .query_with_language(
                    "SELECT COUNT(*) AS cnt FROM items WHERE bucket = 0;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "cnt",
        ),
        10_001
    );
    assert!(rows_of(
        owner
            .query_with_language(
                "SELECT _id FROM items WHERE _id = 'd_post_drop' OR _id = 'd_post_drop_idem' OR _id = 'd_after_bak';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    )
    .is_empty());
    assert_eq!(
        single_int(
            owner
                .query_with_language(
                    "SELECT COUNT(*) AS cnt FROM conc_items;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "cnt",
        ),
        0
    );
    assert_eq!(
        single_int(
            owner
                .query_with_language(
                    "SELECT COUNT(*) AS cnt FROM uniq_items;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "cnt",
        ),
        2
    );
    assert!(rows_of(
        owner
            .query_with_language(
                "SELECT _id FROM uniq_items WHERE _id = 'u_drop';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    )
    .is_empty());

    // G4 idempotency request-ID fingerprints match target; later request IDs absent.
    assert_eq!(
        owner.lookup_request_id(req_pre_ckpt).unwrap(),
        Some(req_pre_cs)
    );
    assert_eq!(
        owner.lookup_request_id(req_post_keep).unwrap(),
        Some(req_post_keep_cs)
    );
    assert_eq!(owner.lookup_request_id(req_post_drop).unwrap(), None);
    assert_eq!(owner.lookup_request_id(req_after_bak).unwrap(), None);
    for req_id in &conc_req_ids {
        assert_eq!(
            owner.lookup_request_id(req_id).unwrap(),
            None,
            "post-target concurrent request_id {req_id} must be absent"
        );
    }

    // Sequence value matches exact target state.
    let post_restore_seq = single_int(
        owner
            .query_with_language(
                "SELECT NEXTVAL('seq_w76') AS v;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        "v",
    );
    assert_eq!(post_restore_seq, seq_at_target + 5);

    // Durable security catalog rejects disabled user and preserves reader grant.
    assert_eq!(
        eng.authenticate(Credentials {
            username: "disabled_w76".to_string(),
            password: disabled_pw,
        })
        .await
        .unwrap_err()
        .code,
        ErrorCode::Unauthenticated
    );
    let reader = eng
        .authenticate(Credentials {
            username: "reader_w76".to_string(),
            password: reader_pw,
        })
        .await
        .unwrap();
    assert_eq!(
        single_int(
            reader
                .query_with_language(
                    "SELECT COUNT(*) AS cnt FROM items WHERE bucket = 0;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "cnt",
        ),
        10_001
    );

    // First new DML insert on restored DB must receive logical CommitSeq == target_cs + 1.
    owner
        .query_with_language(
            "INSERT INTO items (_id, bucket, amount) VALUES ('d_next_after_restore', 4, 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(eng.metrics().latest_commit_seq, target_cs + 1);

    // UNIQUE constraint & named unique index still reject duplicates and allow rolled-back code.
    assert_eq!(
        owner
            .query_with_language(
                "INSERT INTO uniq_items (_id, code) VALUES ('u_dup0', 'CODE-0');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::AlreadyExists
    );
    assert_eq!(
        owner
            .query_with_language(
                "INSERT INTO uniq_items (_id, code) VALUES ('u_dup_keep', 'CODE-KEEP');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::AlreadyExists
    );
    owner
        .query_with_language(
            "INSERT INTO uniq_items (_id, code) VALUES ('u_reuse_drop', 'CODE-DROP');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    assert_eq!(eng.metrics().latest_commit_seq, target_cs + 2);

    let rto_s = t_rst.elapsed().as_secs_f64();
    log_mem_phase(
        "after_verification_queries",
        &mut peak_rss,
        &mut peak_vm_hwm,
    );
    println!(
        "{{\"kind\":\"wave76_1m_post_ckpt_targeted_pitr\",\"docs\":{total_docs},\"restored_items\":{},\"max_frame_bytes\":16777216,\"ckpt_wal_seq\":{ckpt_wal_seq},\"ckpt_commit_seq\":{ckpt_cs},\"ckpt_gen\":{ckpt_gen},\"target_commit_seq\":{target_cs},\"target_wal_seq\":{target_ws},\"backup_ret\":{bak_ret},\"next_commit_seq\":{},\"concurrent_idempotent_commits\":{},\"backup_chunks\":{},\"write_elapsed_s\":{write_elapsed_s:.2},\"backup_elapsed_s\":{bak_elapsed_s:.2},\"pitr_copy_elapsed_s\":{pitr_copy_s:.2},\"reopen_elapsed_s\":{reopen_s:.2},\"rto_s\":{rto_s:.2},\"peak_rss_kib\":{peak_rss},\"peak_vm_hwm_kib\":{peak_vm_hwm},\"unique_ok\":true,\"seq_ok\":true,\"g4_ok\":true,\"sec_ok\":true,\"passed\":true}}",
        total_docs + 2,
        target_cs + 1,
        conc_writers * conc_iters,
        manifest.chunks.len(),
    );

    drop(reader);
    drop(owner);
    eng.shutdown_and_wait().await;
    log_mem_phase("after_final_shutdown", &mut peak_rss, &mut peak_vm_hwm);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn r12_backup_restore_checkpoint_return_logical_commit_seq_when_wal_diverges() {
    let root = temp_dir("r12_repro");
    let src_dir = root.join("src");
    let bak_empty = root.join("bak_empty");
    let bak_empty_outcome_dir = root.join("bak_empty_outcome");
    let bak_nextval = root.join("bak_nextval");
    let bak_nextval_plain = root.join("bak_nextval_plain");
    let bak_delta = root.join("bak_delta");
    let rst_neg = root.join("rst_neg");
    let rst_from_empty_ret = root.join("rst_from_empty_ret");
    let rst_full_empty = root.join("rst_full_empty");
    let rst_full_delta = root.join("rst_full_delta");
    let rst_wal_empty = root.join("rst_wal_empty");
    let rst_wal_delta = root.join("rst_wal_delta");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let dst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("R12OwnerSecret#2026!");

    let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone()))
        .await
        .unwrap();
    eng.bootstrap_owner("owner", &owner_pw).unwrap();
    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw.clone(),
        })
        .await
        .unwrap();

    // Exact Wave 77 R-12 workload: 3 DDL + 8 NEXTVAL + 3 DML -> wal_seq=14, commit_seq=3.
    for ddl in [
        "CREATE TABLE items (_id TEXT PRIMARY KEY, tag TEXT, n INT);",
        "CREATE UNIQUE INDEX idx_items_tag ON items (tag);",
        "CREATE SEQUENCE seq_items START 1 INCREMENT 1 NO CYCLE;",
    ] {
        owner
            .query_with_language(ddl, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
    }
    for i in 1..=3 {
        let nv = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        owner
            .query_with_language(
                &format!("INSERT INTO items (_id, tag, n) VALUES ('i{i:02}', 't{i:02}', {nv});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }
    for _ in 0..5 {
        let _ = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
    }

    let m = eng.metrics();
    assert_eq!(m.latest_wal_seq, 14);
    assert_eq!(m.latest_commit_seq, 3);
    assert_eq!(owner.checkpoint().await.unwrap(), 14);

    // 1. Immediate no-WAL backup returns logical CommitSeq=3 (never physical wal_seq=14).
    let bak_empty_ret = owner
        .backup(&bak_empty, Some(bak_key.clone()), false)
        .await
        .unwrap();
    assert_eq!(bak_empty_ret, 3);
    let empty_outcome = owner
        .backup_chunked_outcome(&bak_empty_outcome_dir, Some(bak_key.clone()), false, 4096)
        .await
        .unwrap();
    assert_eq!(empty_outcome.commit_seq, 3);
    assert_eq!(empty_outcome.wal_seq, 14);
    assert_eq!(empty_outcome.checkpoint_commit_seq, Some(3));
    assert_eq!(empty_outcome.checkpoint_seq, 14);
    assert_eq!(empty_outcome.frames_copied, 0);

    // 2. +2 non-DML NEXTVAL frames keep commit_seq=3 (NO backward jump from 14 -> 3) while wal_seq=16.
    for _ in 0..2 {
        let _ = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
    }
    let nv_outcome = owner
        .backup_chunked_outcome(&bak_nextval, Some(bak_key.clone()), false, 4096)
        .await
        .unwrap();
    assert_eq!(nv_outcome.commit_seq, 3);
    assert_eq!(nv_outcome.wal_seq, 16);
    assert_eq!(nv_outcome.checkpoint_commit_seq, Some(3));
    assert_eq!(nv_outcome.checkpoint_seq, 14);
    assert_eq!(nv_outcome.frames_copied, 2);
    assert_eq!(
        owner
            .backup(&bak_nextval_plain, Some(bak_key.clone()), false)
            .await
            .unwrap(),
        3
    );

    // 3. +12 DML inserts -> commit_seq=15, wal_seq=28, frames_copied=14.
    for i in 4..=15 {
        owner
            .query_with_language(
                &format!("INSERT INTO items (_id, tag, n) VALUES ('i{i:02}', 't{i:02}', {i});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }
    let delta_outcome = owner
        .backup_chunked_outcome(&bak_delta, Some(bak_key.clone()), false, 4096)
        .await
        .unwrap();
    assert_eq!(delta_outcome.commit_seq, 15);
    assert_eq!(delta_outcome.wal_seq, 28);
    assert_eq!(delta_outcome.checkpoint_commit_seq, Some(3));
    assert_eq!(delta_outcome.checkpoint_seq, 14);
    assert_eq!(delta_outcome.frames_copied, 14);

    drop(owner);
    eng.shutdown_and_wait().await;

    // 4. Passing physical wal_seq=14 to commit_seq PITR on bak_empty still fails closed.
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_empty,
            &rst_neg,
            Some(&bak_key),
            Some(&dst_key),
            14,
            false
        )
        .expect_err("wal_seq=14 must not satisfy commit_seq PITR on bak_empty")
        .code,
        ErrorCode::NotFound
    );
    assert!(!rst_neg.exists());

    // 5. Restoring bak_delta using bak_empty's returned seq (3) restores exactly 3 rows (never 14).
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_delta,
            &rst_from_empty_ret,
            Some(&bak_key),
            Some(&dst_key),
            bak_empty_ret,
            false
        )
        .unwrap(),
        3
    );

    // 6. Full restore_backup returns logical CommitSeq on both backups (3 then 15).
    assert_eq!(
        restore_backup(
            &bak_empty,
            &rst_full_empty,
            Some(&bak_key),
            Some(&dst_key),
            false
        )
        .unwrap(),
        3
    );
    assert_eq!(
        restore_backup(
            &bak_delta,
            &rst_full_delta,
            Some(&bak_key),
            Some(&dst_key),
            false
        )
        .unwrap(),
        15
    );

    // 7. Explicit wal_seq PITR using BackupOutcome::wal_seq succeeds on both backups (14 and 28).
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_empty,
            &rst_wal_empty,
            Some(&bak_key),
            Some(&dst_key),
            empty_outcome.wal_seq,
            false
        )
        .unwrap(),
        14
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_delta,
            &rst_wal_delta,
            Some(&bak_key),
            Some(&dst_key),
            delta_outcome.wal_seq,
            false
        )
        .unwrap(),
        28
    );

    for (dir, expected_rows, expected_cs) in [
        (&rst_from_empty_ret, 3i64, 3u64),
        (&rst_full_empty, 3, 3),
        (&rst_wal_empty, 3, 3),
        (&rst_full_delta, 15, 15),
        (&rst_wal_delta, 15, 15),
    ] {
        let reopened = Engine::open(disk_cfg(dir.clone(), dst_key.clone()))
            .await
            .unwrap();
        assert_eq!(reopened.metrics().latest_commit_seq, expected_cs);
        let ro = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            single_int(
                ro.query_with_language(
                    "SELECT COUNT(*) AS c FROM items;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
                "c",
            ),
            expected_rows
        );
        drop(ro);
        reopened.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave78_r12_12case_matrix() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    async fn read_row_ids(
        dir: &Path,
        key: &EncryptionKey,
        pw: &SecretString,
    ) -> (BTreeSet<String>, u64, u64) {
        let eng = Engine::open(disk_cfg(dir.to_path_buf(), key.clone()))
            .await
            .unwrap();
        let m = eng.metrics();
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            })
            .await
            .unwrap();
        let ids: BTreeSet<String> = rows_of(
            sess.query_with_language(
                "SELECT _id FROM items ORDER BY _id;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        )
        .into_iter()
        .map(|r| match r.get("_id") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected String _id, got {other:?}"),
        })
        .collect();
        drop(sess);
        eng.shutdown_and_wait().await;
        (ids, m.latest_commit_seq, m.latest_wal_seq)
    }

    fn read_live_ckpt_pair(dir: &Path, key: &EncryptionKey) -> (u64, u64, Option<u64>) {
        let cipher = AeadCipher::new(key);
        let dcfg = DiskConfig {
            encryption_key: Some(key.clone()),
            ..DiskConfig::default()
        };
        let (journal, _) = DiskJournal::open(dir, &dcfg).unwrap();
        let m = journal.manifest().clone();
        let ckpt_cs = read_chunked_live_checkpoint_stream(
            dir,
            m.checkpoint_file.as_deref().unwrap(),
            m.checkpoint_seq,
            m.checkpoint_generation,
            journal.max_frame_bytes(),
            Some(&cipher),
            |r| validate_checkpoint_json_meta_streaming(r, m.checkpoint_seq),
        )
        .unwrap();
        drop(journal);
        (m.checkpoint_seq, m.checkpoint_generation, ckpt_cs)
    }

    let root = temp_dir("w78_r12_12case");
    let src_dir = root.join("src");
    let bak_empty = root.join("bak_empty");
    let bak_nv = root.join("bak_nv");
    let bak_delta = root.join("bak_delta");
    let bak_leg_v1 = root.join("bak_leg_v1");
    let bak_leg_v2_nowal = root.join("bak_leg_v2_nowal");
    let bak_leg_v2_delta = root.join("bak_leg_v2_delta");
    let bak_conc = root.join("bak_conc");
    let bak_corrupt = root.join("bak_corrupt");
    let bak_torn = root.join("bak_torn");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let dst_key = EncryptionKey::generate();
    let bak_cipher = AeadCipher::new(&bak_key);
    let owner_pw = SecretString::new("W78R12OwnerSecret#2026!");

    let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone()))
        .await
        .unwrap();
    eng.bootstrap_owner("owner", &owner_pw).unwrap();
    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw.clone(),
        })
        .await
        .unwrap();

    // Case 1: Checkpoint with wal_seq=14, commit_seq=3 (3 DDL + 3*(NEXTVAL+INSERT) + 5 NEXTVAL).
    for ddl in [
        "CREATE TABLE items (_id TEXT PRIMARY KEY, tag TEXT, n INT);",
        "CREATE UNIQUE INDEX idx_items_tag ON items (tag);",
        "CREATE SEQUENCE seq_items START 1 INCREMENT 1 NO CYCLE;",
    ] {
        owner
            .query_with_language(ddl, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
    }
    for i in 1..=3 {
        let nv = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        owner
            .query_with_language(
                &format!("INSERT INTO items (_id, tag, n) VALUES ('i{i:02}', 't{i:02}', {nv});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }
    for _ in 0..5 {
        let _ = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
    }
    assert_eq!(eng.metrics().latest_wal_seq, 14);
    assert_eq!(eng.metrics().latest_commit_seq, 3);
    let ckpt1 = owner.checkpoint_outcome().await.unwrap();
    assert_eq!(
        ckpt1,
        CheckpointOutcome {
            wal_seq: 14,
            commit_seq: Some(3),
        }
    );

    // Case 2: Empty WAL-tail backup (frames_copied == 0).
    let empty_out = owner
        .backup_chunked_outcome(&bak_empty, Some(bak_key.clone()), false, 4096)
        .await
        .unwrap();
    assert_eq!(empty_out.commit_seq, 3);
    assert!(empty_out.commit_seq_verified);
    assert_eq!(empty_out.wal_seq, 14);
    assert_eq!(empty_out.checkpoint_commit_seq, Some(3));
    assert_eq!(empty_out.checkpoint_seq, 14);
    assert_eq!(empty_out.frames_copied, 0);

    // Case 3: Two sequence-only WAL advances (frames_copied == 2).
    for _ in 0..2 {
        let _ = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
    }
    let nv_out = owner
        .backup_chunked_outcome(&bak_nv, Some(bak_key.clone()), false, 4096)
        .await
        .unwrap();
    assert_eq!(nv_out.commit_seq, 3);
    assert!(nv_out.commit_seq_verified);
    assert_eq!(nv_out.wal_seq, 16);
    assert_eq!(nv_out.checkpoint_commit_seq, Some(3));
    assert_eq!(nv_out.checkpoint_seq, 14);
    assert_eq!(nv_out.frames_copied, 2);

    // Case 4: Twelve additional DML commits (wal_seq=28, commit_seq=15, frames_copied=14).
    for i in 4..=15 {
        owner
            .query_with_language(
                &format!("INSERT INTO items (_id, tag, n) VALUES ('i{i:02}', 't{i:02}', {i});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }
    let delta_out = owner
        .backup_chunked_outcome(&bak_delta, Some(bak_key.clone()), false, 4096)
        .await
        .unwrap();
    assert_eq!(delta_out.commit_seq, 15);
    assert!(delta_out.commit_seq_verified);
    assert_eq!(delta_out.wal_seq, 28);
    assert_eq!(delta_out.checkpoint_commit_seq, Some(3));
    assert_eq!(delta_out.checkpoint_seq, 14);
    assert_eq!(delta_out.frames_copied, 14);

    // Case 5: Full backup and restore (verify both restore_backup and restore_backup_outcome).
    let rst_full_empty = root.join("rst_full_empty");
    let rst_full_nv = root.join("rst_full_nv");
    let rst_full_delta = root.join("rst_full_delta");
    let rst_full_empty_compat = root.join("rst_full_empty_compat");
    assert_eq!(
        restore_backup_outcome(
            &bak_empty,
            &rst_full_empty,
            Some(&bak_key),
            Some(&dst_key),
            false
        )
        .unwrap(),
        RestoreOutcome {
            commit_seq: Some(3),
            wal_seq: Some(14),
            commit_seq_verified: true,
        }
    );
    assert_eq!(
        restore_backup(
            &bak_empty,
            &rst_full_empty_compat,
            Some(&bak_key),
            Some(&dst_key),
            false
        )
        .unwrap(),
        3
    );
    assert_eq!(
        restore_backup_outcome(&bak_nv, &rst_full_nv, Some(&bak_key), Some(&dst_key), false)
            .unwrap(),
        RestoreOutcome {
            commit_seq: Some(3),
            wal_seq: Some(16),
            commit_seq_verified: true,
        }
    );
    assert_eq!(
        restore_backup_outcome(
            &bak_delta,
            &rst_full_delta,
            Some(&bak_key),
            Some(&dst_key),
            false
        )
        .unwrap(),
        RestoreOutcome {
            commit_seq: Some(15),
            wal_seq: Some(28),
            commit_seq_verified: true,
        }
    );

    // Case 6: Logical targeted PITR (restore_pitr_to_commit_seq).
    let rst_cs_neg = root.join("rst_cs_neg");
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_empty,
            &rst_cs_neg,
            Some(&bak_key),
            Some(&dst_key),
            14,
            false
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert!(!rst_cs_neg.exists());
    let rst_cs_3 = root.join("rst_cs_3");
    let rst_cs_10 = root.join("rst_cs_10");
    let rst_cs_14_explicit = root.join("rst_cs_14_explicit");
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_delta,
            &rst_cs_3,
            Some(&bak_key),
            Some(&dst_key),
            empty_out.commit_seq,
            false
        )
        .unwrap(),
        3
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_delta,
            &rst_cs_10,
            Some(&bak_key),
            Some(&dst_key),
            10,
            false
        )
        .unwrap(),
        10
    );
    // Explicitly requested legitimate logical target 14 succeeds (14 rows), distinct from
    // incorrect returned wal_seq=14 metadata on bak_empty!
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_delta,
            &rst_cs_14_explicit,
            Some(&bak_key),
            Some(&dst_key),
            14,
            false
        )
        .unwrap(),
        14
    );

    // Case 7: Physical WAL targeted PITR (restore_pitr_to_wal_seq).
    let rst_ws_empty_14 = root.join("rst_ws_empty_14");
    let rst_ws_nv_16 = root.join("rst_ws_nv_16");
    let rst_ws_delta_14 = root.join("rst_ws_delta_14");
    let rst_ws_delta_28 = root.join("rst_ws_delta_28");
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_empty,
            &rst_ws_empty_14,
            Some(&bak_key),
            Some(&dst_key),
            14,
            false
        )
        .unwrap(),
        14
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_nv,
            &rst_ws_nv_16,
            Some(&bak_key),
            Some(&dst_key),
            16,
            false
        )
        .unwrap(),
        16
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_delta,
            &rst_ws_delta_14,
            Some(&bak_key),
            Some(&dst_key),
            14,
            false
        )
        .unwrap(),
        14
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_delta,
            &rst_ws_delta_28,
            Some(&bak_key),
            Some(&dst_key),
            28,
            false
        )
        .unwrap(),
        28
    );

    // Case 8: Legacy backup formats (checkpoint_commit_seq: None).
    // 8a. Legacy v1 backup with no WAL archive: readable via restore_backup / restore_backup_outcome
    //     (commit_seq_verified=false) and wal_seq PITR; ambiguous commit_seq PITR fails closed.
    write_legacy_v1_backup(&bak_leg_v1, &bak_key, &[], 7);
    let _ = fs::remove_file(bak_leg_v1.join("wal_archive.log"));
    let rst_leg_v1_out = root.join("rst_leg_v1_out");
    let rst_leg_v1_compat = root.join("rst_leg_v1_compat");
    let rst_leg_v1_wal = root.join("rst_leg_v1_wal");
    let rst_leg_v1_cs_err = root.join("rst_leg_v1_cs_err");
    assert_eq!(
        restore_backup_outcome(
            &bak_leg_v1,
            &rst_leg_v1_out,
            Some(&bak_key),
            Some(&dst_key),
            false
        )
        .unwrap(),
        RestoreOutcome {
            commit_seq: None,
            wal_seq: Some(7),
            commit_seq_verified: false,
        }
    );
    assert_eq!(
        restore_backup(
            &bak_leg_v1,
            &rst_leg_v1_compat,
            Some(&bak_key),
            Some(&dst_key),
            false
        )
        .unwrap(),
        7
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_leg_v1,
            &rst_leg_v1_wal,
            Some(&bak_key),
            Some(&dst_key),
            7,
            false
        )
        .unwrap(),
        7
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_leg_v1,
            &rst_leg_v1_cs_err,
            Some(&bak_key),
            Some(&dst_key),
            7,
            false
        )
        .unwrap_err()
        .code,
        ErrorCode::UnsupportedVersion
    );
    assert!(!rst_leg_v1_cs_err.exists());

    // 8b. Legacy v2 backup with wal_archive_file == None and checkpoint_commit_seq == None.
    clone_dir(&bak_empty, &bak_leg_v2_nowal);
    let mut leg_nowal_m = read_backup_manifest_v2(&bak_leg_v2_nowal, Some(&bak_cipher)).unwrap();
    leg_nowal_m.checkpoint_commit_seq = None;
    write_backup_manifest_v2(&bak_leg_v2_nowal, &leg_nowal_m, Some(&bak_cipher)).unwrap();
    let rst_leg_v2_nowal = root.join("rst_leg_v2_nowal");
    let rst_leg_v2_nowal_wal = root.join("rst_leg_v2_nowal_wal");
    let rst_leg_v2_nowal_err = root.join("rst_leg_v2_nowal_err");
    assert_eq!(
        restore_backup_outcome(
            &bak_leg_v2_nowal,
            &rst_leg_v2_nowal,
            Some(&bak_key),
            Some(&dst_key),
            false
        )
        .unwrap(),
        RestoreOutcome {
            commit_seq: None,
            wal_seq: Some(14),
            commit_seq_verified: false,
        }
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_leg_v2_nowal,
            &rst_leg_v2_nowal_wal,
            Some(&bak_key),
            Some(&dst_key),
            14,
            false
        )
        .unwrap(),
        14
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_leg_v2_nowal,
            &rst_leg_v2_nowal_err,
            Some(&bak_key),
            Some(&dst_key),
            14,
            false
        )
        .unwrap_err()
        .code,
        ErrorCode::UnsupportedVersion
    );
    assert!(!rst_leg_v2_nowal_err.exists());

    // 8c. Legacy v2 post-checkpoint backup with only non-DML delta frames & checkpoint_commit_seq == None.
    clone_dir(&bak_nv, &bak_leg_v2_delta);
    let mut leg_delta_m = read_backup_manifest_v2(&bak_leg_v2_delta, Some(&bak_cipher)).unwrap();
    leg_delta_m.checkpoint_commit_seq = None;
    write_backup_manifest_v2(&bak_leg_v2_delta, &leg_delta_m, Some(&bak_cipher)).unwrap();
    let rst_leg_v2_delta = root.join("rst_leg_v2_delta");
    let rst_leg_v2_delta_wal = root.join("rst_leg_v2_delta_wal");
    let rst_leg_v2_delta_err = root.join("rst_leg_v2_delta_err");
    assert_eq!(
        restore_backup_outcome(
            &bak_leg_v2_delta,
            &rst_leg_v2_delta,
            Some(&bak_key),
            Some(&dst_key),
            false
        )
        .unwrap(),
        RestoreOutcome {
            commit_seq: None,
            wal_seq: Some(16),
            commit_seq_verified: false,
        }
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_leg_v2_delta,
            &rst_leg_v2_delta_wal,
            Some(&bak_key),
            Some(&dst_key),
            16,
            false
        )
        .unwrap(),
        16
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_leg_v2_delta,
            &rst_leg_v2_delta_err,
            Some(&bak_key),
            Some(&dst_key),
            3,
            false
        )
        .unwrap_err()
        .code,
        ErrorCode::UnsupportedVersion
    );
    assert!(!rst_leg_v2_delta_err.exists());

    // Case 9: Repeated checkpoint and backup cycles (>= 3 additional cycles).
    let mut expected_cs = 15u64;
    let mut expected_ws = 28u64;
    for (next_idx, cycle) in (16i64..).zip(1..=3u64) {
        let _ = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        expected_ws += 1;
        owner
            .query_with_language(
                &format!(
                    "INSERT INTO items (_id, tag, n) VALUES ('i{next_idx:02}', 't{next_idx:02}', {next_idx});"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        expected_ws += 1;
        expected_cs += 1;

        let ck = owner.checkpoint_outcome().await.unwrap();
        assert_eq!(
            ck,
            CheckpointOutcome {
                wal_seq: expected_ws,
                commit_seq: Some(expected_cs),
            }
        );
        assert!(ck.wal_seq > expected_cs);

        let cyc_empty = owner
            .backup_chunked_outcome(
                root.join(format!("bak_cycle_{cycle}_empty")),
                Some(bak_key.clone()),
                false,
                4096,
            )
            .await
            .unwrap();
        assert_eq!(cyc_empty.commit_seq, expected_cs);
        assert!(cyc_empty.commit_seq_verified);
        assert_eq!(cyc_empty.wal_seq, expected_ws);
        assert_eq!(cyc_empty.checkpoint_commit_seq, Some(expected_cs));
        assert_eq!(cyc_empty.checkpoint_seq, expected_ws);
        assert_eq!(cyc_empty.frames_copied, 0);

        let _ = single_int(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "v",
        );
        expected_ws += 1;
        let cyc_nv = owner
            .backup_chunked_outcome(
                root.join(format!("bak_cycle_{cycle}_nv")),
                Some(bak_key.clone()),
                false,
                4096,
            )
            .await
            .unwrap();
        assert_eq!(cyc_nv.commit_seq, expected_cs);
        assert!(cyc_nv.commit_seq_verified);
        assert_eq!(cyc_nv.wal_seq, expected_ws);
        assert_eq!(cyc_nv.frames_copied, 1);
    }

    // Case 10: Concurrent commits during checkpoint and backup (using Barrier).
    let start_barrier = Arc::new(tokio::sync::Barrier::new(3));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let writer_owner = owner.clone();
    let writer_barrier = Arc::clone(&start_barrier);
    let writer_stop = Arc::clone(&stop_flag);
    let writer_task = tokio::spawn(async move {
        writer_barrier.wait().await;
        let mut id = 100i64;
        while !writer_stop.load(Ordering::Relaxed) && id < 125 {
            writer_owner
                .query_with_language(
                    &format!(
                        "INSERT INTO items (_id, tag, n) VALUES ('c{id:03}', 'ct{id:03}', {id});"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            id += 1;
        }
        id - 100
    });
    let ckpt_owner = owner.clone();
    let ckpt_barrier = Arc::clone(&start_barrier);
    let ckpt_task = tokio::spawn(async move {
        ckpt_barrier.wait().await;
        ckpt_owner.checkpoint_outcome().await.unwrap()
    });
    start_barrier.wait().await;
    let conc_ckpt = ckpt_task.await.unwrap();
    stop_flag.store(true, Ordering::Relaxed);
    let conc_written = writer_task.await.unwrap();
    assert!(conc_written >= 1);
    assert!(conc_ckpt.commit_seq.unwrap() <= conc_ckpt.wal_seq);

    // Concurrent backup with Barrier.
    let bak_barrier = Arc::new(tokio::sync::Barrier::new(2));
    let bak_writer_owner = owner.clone();
    let bak_writer_barrier = Arc::clone(&bak_barrier);
    let bak_writer_task = tokio::spawn(async move {
        bak_writer_barrier.wait().await;
        for id in 200..210i64 {
            bak_writer_owner
                .query_with_language(
                    &format!(
                        "INSERT INTO items (_id, tag, n) VALUES ('b{id:03}', 'bt{id:03}', {id});"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
    });
    bak_barrier.wait().await;
    let conc_bak_out = owner
        .backup_chunked_outcome(&bak_conc, Some(bak_key.clone()), false, 4096)
        .await
        .unwrap();
    bak_writer_task.await.unwrap();
    assert!(conc_bak_out.commit_seq_verified);
    assert!(conc_bak_out.commit_seq <= conc_bak_out.wal_seq);
    assert!(eng.metrics().latest_commit_seq >= conc_bak_out.commit_seq);

    let conc_manifest = read_backup_manifest_v2(&bak_conc, Some(&bak_cipher)).unwrap();
    assert_eq!(conc_manifest.checkpoint_seq, conc_bak_out.checkpoint_seq);
    assert_eq!(
        conc_manifest.checkpoint_commit_seq,
        conc_bak_out.checkpoint_commit_seq
    );
    assert_eq!(
        conc_manifest
            .wal_archive_last_seq
            .unwrap_or(conc_manifest.checkpoint_seq),
        conc_bak_out.wal_seq
    );

    drop(owner);
    eng.shutdown_and_wait().await;
    drop(eng);

    // Verify persisted live checkpoint matches conc_ckpt (no later checkpoint ran).
    let (live_ws, live_gen, live_cs) = read_live_ckpt_pair(&src_dir, &src_key);
    assert_eq!(live_ws, conc_ckpt.wal_seq);
    assert_eq!(live_cs, conc_ckpt.commit_seq);
    assert_eq!(live_gen, 5);

    // Case 11: Wrong-key, corrupt metadata, and interrupted (truncated WAL) recovery.
    let rst_wrong = root.join("rst_wrong");
    assert!(restore_backup_outcome(
        &bak_delta,
        &rst_wrong,
        Some(&wrong_key),
        Some(&dst_key),
        false
    )
    .is_err());
    assert!(!rst_wrong.exists());
    assert!(restore_pitr_to_commit_seq(
        &bak_delta,
        &rst_wrong,
        Some(&wrong_key),
        Some(&dst_key),
        3,
        false
    )
    .is_err());
    assert!(!rst_wrong.exists());
    assert!(restore_pitr_to_wal_seq(
        &bak_delta,
        &rst_wrong,
        Some(&wrong_key),
        Some(&dst_key),
        14,
        false
    )
    .is_err());
    assert!(!rst_wrong.exists());

    clone_dir(&bak_delta, &bak_corrupt);
    let mut bad_m = read_backup_manifest_v2(&bak_corrupt, Some(&bak_cipher)).unwrap();
    bad_m.wal_archive_first_seq = Some(999);
    write_backup_manifest_v2(&bak_corrupt, &bad_m, Some(&bak_cipher)).unwrap();
    let rst_corrupt = root.join("rst_corrupt");
    assert_eq!(
        restore_backup_outcome(
            &bak_corrupt,
            &rst_corrupt,
            Some(&bak_key),
            Some(&dst_key),
            false
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!rst_corrupt.exists());

    clone_dir(&bak_delta, &bak_torn);
    let torn_wal = bak_torn.join("wal_archive.log");
    let orig_len = fs::metadata(&torn_wal).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(&torn_wal)
        .unwrap()
        .set_len(orig_len - 5)
        .unwrap();
    let rst_torn = root.join("rst_torn");
    assert_eq!(
        restore_backup_outcome(&bak_torn, &rst_torn, Some(&bak_key), Some(&dst_key), false)
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );
    assert!(!rst_torn.exists());

    // Case 12: Exact row-set and logical sequence reconciliation across restored DBs.
    let ids_1_to_n =
        |n: usize| -> BTreeSet<String> { (1..=n).map(|i| format!("i{i:02}")).collect() };
    for (dir, expected_ids, expected_cs, expected_ws) in [
        (&rst_full_empty, ids_1_to_n(3), 3u64, 14u64),
        (&rst_full_empty_compat, ids_1_to_n(3), 3, 14),
        (&rst_full_nv, ids_1_to_n(3), 3, 16),
        (&rst_full_delta, ids_1_to_n(15), 15, 28),
        (&rst_cs_3, ids_1_to_n(3), 3, 14),
        (&rst_cs_10, ids_1_to_n(10), 10, 23),
        (&rst_cs_14_explicit, ids_1_to_n(14), 14, 27),
        (&rst_ws_empty_14, ids_1_to_n(3), 3, 14),
        (&rst_ws_nv_16, ids_1_to_n(3), 3, 16),
        (&rst_ws_delta_14, ids_1_to_n(3), 3, 14),
        (&rst_ws_delta_28, ids_1_to_n(15), 15, 28),
    ] {
        let (got_ids, got_cs, got_ws) = read_row_ids(dir, &dst_key, &owner_pw).await;
        assert_eq!(
            got_ids,
            expected_ids,
            "row-set mismatch in {}",
            dir.display()
        );
        assert_eq!(
            got_cs,
            expected_cs,
            "commit_seq mismatch in {}",
            dir.display()
        );
        assert_eq!(got_ws, expected_ws, "wal_seq mismatch in {}", dir.display());
    }

    // Reconcile concurrent backup restore row count and exact logical CommitSeq.
    let rst_conc = root.join("rst_conc");
    let conc_rst =
        restore_backup_outcome(&bak_conc, &rst_conc, Some(&bak_key), Some(&dst_key), false)
            .unwrap();
    assert_eq!(conc_rst.commit_seq, Some(conc_bak_out.commit_seq));
    assert!(conc_rst.commit_seq_verified);
    let (conc_ids, conc_got_cs, conc_got_ws) = read_row_ids(&rst_conc, &dst_key, &owner_pw).await;
    assert_eq!(conc_got_cs, conc_bak_out.commit_seq);
    assert_eq!(conc_got_ws, conc_bak_out.wal_seq);
    assert_eq!(conc_ids.len() as u64, conc_bak_out.commit_seq);

    println!(
        "{{\"kind\":\"wave78_r12_12case_matrix\",\"cases\":12,\"conc_ckpt_wal\":{},\"conc_ckpt_cs\":{:?},\"conc_written\":{conc_written},\"conc_bak_cs\":{},\"conc_bak_wal\":{},\"passed\":true}}",
        conc_ckpt.wal_seq, conc_ckpt.commit_seq, conc_bak_out.commit_seq, conc_bak_out.wal_seq
    );

    let _ = fs::remove_dir_all(&root);
}
