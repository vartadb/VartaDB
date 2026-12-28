//! Wave 73 Track B — P0 Deferred PITR Residual Security Matrix (`PITR-RES-01..05`).
//!
//! Covers:
//! 1. `PITR-RES-01` (`#[cfg(unix)]`): Real OS `SIGKILL` mid-`restore_pitr_to_commit_seq`
//!    (distinct keys, authentic `VDBSECC2` catalog, no blind pre-kill sleep) verifies no
//!    manifest is published, `Engine::open` fails closed, dirty retry returns
//!    `AlreadyExists`, and clean retry to a fresh directory succeeds to exact
//!    `target_commit_seq`.
//! 2. `PITR-RES-02`: `DROP SEQUENCE` (and drop+recreate with distinct definition/increment)
//!    rollback boundaries across `restore_pitr_to_commit_seq`, plus explicit fail-closed
//!    negative control confirming `ALTER SEQUENCE` remains `ErrorCode::UnsupportedFeature`
//!    on RC9 (`aff7a7009700fb1d0a4b786bb38faeb970795417`) without mutating sequence or WAL.
//! 3. `PITR-RES-03`: Genuine legacy v1 backup (`FORMAT_VERSION = 1` manifest + single
//!    `backup.vdb` frame) with `wal_archive.log` — legacy `commit_seq: None` DML WAL
//!    rejects `restore_pitr_to_commit_seq` (`UnsupportedVersion`) while
//!    `restore_pitr_to_wal_seq` succeeds and promotes cleanly to v2 on checkpoint;
//!    new-format `commit_seq: Some(cs)` WAL alongside v1 backup restores cleanly via
//!    `restore_pitr_to_commit_seq`; truncated trailing byte fails closed (`Corruption`).
//! 4. `PITR-RES-04`: Restored-DB `security_catalog.vdb` rollback (older valid AEAD
//!    `VDBSECC2` generation < manifest floor -> `Corruption`) and `VDBSECC1` downgrade
//!    (marker deleted + valid `VDBSECC1` -> `UnsupportedVersion`) on BOTH v1 WAL-only
//!    PITR-restored DB (pre- and post-checkpoint) and v2 full-restored DB.
//! 5. `PITR-RES-05`: Named two-tenant isolation (`tenant_alpha` vs `tenant_beta`) after
//!    targeted `restore_pitr_to_commit_seq` across `cs_mid` and `cs_latest`, including
//!    cross-tenant `Forbidden` even with overlapping RBAC grants, disabled user
//!    rejection, and revoked grant rejection.
//! 6. Additional negative controls: wrong/missing `backup_key` and `target_key`, plus
//!    `WalEntry::commit_seq == Some(0)`, duplicate `commit_seq`, and strictly decreasing
//!    `commit_seq` rejections leaving zero partial `target_dir`.
//!
//! Note: Non-Unix abrupt termination (`TerminateProcess` / `taskkill /F`) and Windows
//! NTFS power-loss directory-metadata durability (`W71-WIN-01` / `W71-WIN-04`) remain
//! `NOT_CERTIFIED` and tracked separately.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_core::{
    restore_backup, restore_pitr_to_commit_seq, restore_pitr_to_wal_seq, DurabilityMode, Engine,
    EngineConfig, LifecycleConfig, QueryLanguage, SECURITY_CATALOG_FILE,
    SECURITY_CATALOG_INIT_MARKER,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AeadCipher, Credentials, EncryptionKey, Permission, SecretString, SecurityConfig,
    SecurityManager, TenantQuota, SECURITY_CATALOG_V2_FORMAT_VERSION,
    SECURITY_CATALOG_V2_MARKER_BYTES,
};
use varta_storage::format::{
    decode_frame, encode_frame, FrameRead, FORMAT_VERSION, MAGIC_CHECKPOINT, MAGIC_MANIFEST,
    MAGIC_WAL,
};
use varta_storage::{
    peek_live_manifest_version, read_backup_manifest_v2, CheckpointState, DiskConfig, DiskJournal,
    Manifest, WalEntry,
};
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w73_pitr_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, auto_maintenance: bool) -> EngineConfig {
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
            auto_maintenance,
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
        other => panic!("expected Int for '{col}', got {other:?} in {:?}", rows[0]),
    }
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

fn rewrite_wal_frames(
    src_wal: &Path,
    dst_wal: &Path,
    src_cipher: &AeadCipher,
    dst_cipher: &AeadCipher,
    mut transform: impl FnMut(&mut WalEntry),
) {
    let mut reader = BufReader::new(fs::File::open(src_wal).unwrap());
    let mut out = Vec::new();
    while let FrameRead::Ok { seq, payload } =
        decode_frame(&mut reader, MAGIC_WAL, 64 * 1024 * 1024, Some(src_cipher)).unwrap()
    {
        let mut entry: WalEntry = serde_json::from_slice(&payload).unwrap();
        transform(&mut entry);
        let new_payload = serde_json::to_vec(&entry).unwrap();
        out.extend_from_slice(
            &encode_frame(
                MAGIC_WAL,
                seq,
                &new_payload,
                64 * 1024 * 1024,
                Some(dst_cipher),
            )
            .unwrap(),
        );
    }
    fs::write(dst_wal, out).unwrap();
}

fn reencrypt_v2_catalog(
    src_cat: &Path,
    src_key: &EncryptionKey,
    dst_cat: &Path,
    dst_key: &EncryptionKey,
) {
    let loaded = SecurityManager::load_encrypted_catalog_any(
        SecurityConfig::default(),
        src_cat,
        src_key,
        SECURITY_CATALOG_V2_FORMAT_VERSION,
    )
    .unwrap();
    loaded
        .manager
        .save_encrypted_catalog_v2(dst_cat, dst_key, loaded.generation, &loaded.extended)
        .unwrap();
}

/// `PITR-RES-01` (`#[cfg(unix)]`): Real OS `SIGKILL` mid-`restore_pitr_to_commit_seq`.
#[cfg(unix)]
mod sigkill_mid_restore {
    use super::*;
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;
    use std::time::{Duration, Instant};
    use varta_storage::{
        write_backup_manifest_v2, BackupManifestV2, ChunkedBackupWriter, StorageOp,
        BACKUP_FORMAT_CHUNKED_V2, MIN_BACKUP_CHUNK_BYTES,
    };

    const TEST_NAME: &str =
        "sigkill_mid_restore::w73_pitr_res_01_sigkill_mid_pitr_commit_seq_restore_fails_closed";
    const ENV_BAK: &str = "VARTA_W73_PITR_BAK";
    const ENV_DST: &str = "VARTA_W73_PITR_DST";
    const ENV_BKEY: &str = "VARTA_W73_PITR_BKEY";
    const ENV_TKEY: &str = "VARTA_W73_PITR_TKEY";
    const ENV_COMMIT_SEQ: &str = "VARTA_W73_PITR_COMMIT_SEQ";
    const TOTAL_WAL_FRAMES: u64 = 30_000;
    const TOTAL_COMMIT_SEQS: u64 = TOTAL_WAL_FRAMES - 1;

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

    async fn build_synthetic_commit_seq_backup(
        root: &Path,
        bak_dir: &Path,
        bak_key: &EncryptionKey,
        owner_pass: &SecretString,
    ) {
        fs::create_dir_all(bak_dir).unwrap();
        let bak_cipher = AeadCipher::new(bak_key);

        // Produce an authentic AEAD-sealed VDBSECC2 security catalog with owner + disabled user.
        let sec_seed = root.join("sec_seed");
        {
            let eng = Engine::open(disk_cfg(sec_seed.clone(), bak_key.clone(), false))
                .await
                .unwrap();
            eng.bootstrap_owner("owner", owner_pass).unwrap();
            let owner = eng
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: owner_pass.clone(),
                })
                .await
                .unwrap();
            owner
                .create_user(
                    "revoked_u",
                    &SecretString::new("RevokedW73Pass#2026!"),
                    BTreeMap::from([("ledger".to_string(), BTreeSet::from([Permission::Read]))]),
                )
                .unwrap();
            owner.disable_user("revoked_u").unwrap();
            drop(owner);
            eng.shutdown_and_wait().await;
        }
        fs::copy(
            sec_seed.join(SECURITY_CATALOG_FILE),
            bak_dir.join(SECURITY_CATALOG_FILE),
        )
        .unwrap();
        fs::copy(
            sec_seed.join(SECURITY_CATALOG_INIT_MARKER),
            bak_dir.join(SECURITY_CATALOG_INIT_MARKER),
        )
        .unwrap();

        let mut writer =
            ChunkedBackupWriter::new(bak_dir, MIN_BACKUP_CHUNK_BYTES, Some(&bak_cipher)).unwrap();
        let ckpt_bytes = serde_json::to_vec(&empty_checkpoint_state(1)).unwrap();
        writer.write_all(&ckpt_bytes).unwrap();
        let summary = writer.finish().unwrap();

        // Frame 1 is DDL (`commit_seq: None`); frames 2..=TOTAL_WAL_FRAMES are DML with
        // strictly monotonic `commit_seq: Some(seq - 1)`.
        let wal_file = fs::File::create(bak_dir.join("wal_archive.log")).unwrap();
        let mut wal_buf = std::io::BufWriter::new(wal_file);
        let pad = "p".repeat(128);
        for seq in 1..=TOTAL_WAL_FRAMES {
            let (op, commit_seq) = if seq == 1 {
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
                    Some(seq - 1),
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
            checkpoint_seq: 1,
            chunk_size_bytes: MIN_BACKUP_CHUNK_BYTES,
            total_payload_bytes: summary.total_payload_bytes,
            chunk_chain_sha256: summary.chunk_chain_sha256,
            chunks: summary.chunks,
            wal_archive_file: Some("wal_archive.log".to_string()),
            has_security_catalog: true,
            wal_archive_first_seq: None,
            wal_archive_last_seq: None,
            checkpoint_generation: None,
            checkpoint_commit_seq: None,
        };
        write_backup_manifest_v2(bak_dir, &manifest, Some(&bak_cipher)).unwrap();
    }

    async fn verify_restored_ledger_and_security(
        dir: PathBuf,
        target_key: &EncryptionKey,
        owner_pass: &SecretString,
        expected_rows: i64,
    ) {
        let eng = Engine::open(disk_cfg(dir, target_key.clone(), false))
            .await
            .unwrap();
        assert!(
            eng.bootstrap_owner("attacker", &SecretString::new("Attacker#2026!"))
                .is_err(),
            "bootstrap_owner takeover must be blocked on restored DB"
        );
        assert!(eng
            .authenticate(Credentials {
                username: "revoked_u".to_string(),
                password: SecretString::new("RevokedW73Pass#2026!"),
            })
            .await
            .is_err());
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pass.clone(),
            })
            .await
            .unwrap();
        let cnt = single_int(
            owner
                .query_with_language(
                    "SELECT COUNT(*) AS cnt FROM ledger;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            "cnt",
        );
        assert_eq!(cnt, expected_rows);
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    #[tokio::test]
    async fn w73_pitr_res_01_sigkill_mid_pitr_commit_seq_restore_fails_closed() {
        if let Some(bak_str) = std::env::var_os(ENV_BAK) {
            let dst = PathBuf::from(std::env::var_os(ENV_DST).unwrap());
            let bkey = decode_key_hex(&std::env::var(ENV_BKEY).unwrap());
            let tkey = decode_key_hex(&std::env::var(ENV_TKEY).unwrap());
            let target_cs: u64 = std::env::var(ENV_COMMIT_SEQ).unwrap().parse().unwrap();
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

        let root = temp_dir("res01_sigkill");
        let bak_dir = root.join("bak_v2");
        let bak_key = EncryptionKey::generate();
        let target_key = EncryptionKey::generate();
        let owner_pass = SecretString::new("W73SigkillOwner#2026!");

        build_synthetic_commit_seq_backup(&root, &bak_dir, &bak_key, &owner_pass).await;

        // Positive control on the same synthetic backup (target_commit_seq = 4).
        let pos_dir = root.join("restored_pos");
        assert_eq!(
            restore_pitr_to_commit_seq(
                &bak_dir,
                &pos_dir,
                Some(&bak_key),
                Some(&target_key),
                4,
                false,
            )
            .unwrap(),
            4
        );
        verify_restored_ledger_and_security(pos_dir, &target_key, &owner_pass, 4).await;

        // Spawn child executing `restore_pitr_to_commit_seq` across 29,999 commit_seqs and kill
        // it with OS SIGKILL as soon as in-flight WAL restore files appear (no blind sleep).
        let target_dir = root.join("restored_killed");
        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(ENV_BAK, &bak_dir)
            .env(ENV_DST, &target_dir)
            .env(ENV_BKEY, encode_key_hex(&bak_key))
            .env(ENV_TKEY, encode_key_hex(&target_key))
            .env(ENV_COMMIT_SEQ, TOTAL_COMMIT_SEQS.to_string())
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
                panic!(
                    "child exited before SIGKILL could fire (status={status:?}, manifest_exists={})",
                    target_dir.join("manifest.vdb").exists()
                );
            }
            std::thread::yield_now();
        }
        assert!(
            saw_inflight,
            "timed out waiting for in-flight restore artifacts in {}",
            target_dir.display()
        );
        let status = child.wait().unwrap();
        assert_eq!(
            status.signal(),
            Some(9),
            "expected child terminated by SIGKILL (signal 9), got {status:?}"
        );

        // No torn/published manifest.vdb; security catalog & marker MUST already be persisted.
        assert!(
            !target_dir.join("manifest.vdb").exists(),
            "SIGKILL mid-restore must not have published manifest.vdb"
        );
        assert!(
            target_dir.join(SECURITY_CATALOG_FILE).exists(),
            "security_catalog.vdb must be persisted before WAL restore starts"
        );
        assert!(
            target_dir.join(SECURITY_CATALOG_INIT_MARKER).exists(),
            "security_catalog.initialized must be persisted before WAL restore starts"
        );
        assert!(
            target_dir.join("wal.tmp").exists() || target_dir.join("wal.log").exists(),
            "expected in-flight WAL restore artifact"
        );

        // Opening the killed partial restore dir MUST fail closed and never mint manifest.vdb.
        let open_err = Engine::open(disk_cfg(target_dir.clone(), target_key.clone(), false))
            .await
            .unwrap_err();
        assert_eq!(open_err.code, ErrorCode::Corruption);
        assert!(!target_dir.join("manifest.vdb").exists());

        // Retrying into the dirty partial directory must refuse overwrite.
        let dirty_retry_err = restore_pitr_to_commit_seq(
            &bak_dir,
            &target_dir,
            Some(&bak_key),
            Some(&target_key),
            123,
            false,
        )
        .unwrap_err();
        assert_eq!(dirty_retry_err.code, ErrorCode::AlreadyExists);

        // Clean retry into a fresh directory MUST succeed to exact `target_commit_seq`.
        let retry_dir = root.join("restored_clean_retry");
        assert_eq!(
            restore_pitr_to_commit_seq(
                &bak_dir,
                &retry_dir,
                Some(&bak_key),
                Some(&target_key),
                123,
                false,
            )
            .unwrap(),
            123
        );
        verify_restored_ledger_and_security(retry_dir, &target_key, &owner_pass, 123).await;

        let _ = fs::remove_dir_all(&root);
    }
}

/// `PITR-RES-02`: Sequence `DROP SEQUENCE` (+ drop/recreate) rollback across
/// `restore_pitr_to_commit_seq`, plus explicit fail-closed `ALTER SEQUENCE` check.
///
/// NOTE: On RC9 (`aff7a7009700fb1d0a4b786bb38faeb970795417`), `ALTER SEQUENCE` DDL is
/// intentionally unimplemented (`ErrorCode::UnsupportedFeature`, see
/// `wave29_native_sequence.rs`). Once `ALTER SEQUENCE` lands, extend this test with
/// pre-/post-ALTER increment and restart rollback assertions.
#[tokio::test]
async fn w73_pitr_res_02_drop_sequence_rollback_and_alter_sequence_fail_closed() {
    let root = temp_dir("res02_seq_ddl");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let rst_pre_drop = root.join("rst_pre_drop");
    let rst_after_drop = root.join("rst_after_drop");
    let rst_after_recreate = root.join("rst_after_recreate");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W73SeqDdlOwner#2026!");

    let (cs_pre_drop, cs_after_drop, cs_after_recreate) = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone(), false))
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
                "CREATE SEQUENCE s_life START 10 INCREMENT 5 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE marker (_id TEXT PRIMARY KEY, v INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO marker (_id, v) VALUES ('m1', 1);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT NEXTVAL('s_life') AS n;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "n"
            ),
            10
        );
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT NEXTVAL('s_life') AS n;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "n"
            ),
            15
        );
        owner
            .query_with_language(
                "INSERT INTO marker (_id, v) VALUES ('m2', 2);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let pre_drop = eng.metrics().latest_commit_seq;
        let ws_before_alter = eng.metrics().latest_wal_seq;

        // Fail-closed negative control: ALTER SEQUENCE is unsupported on RC9 and must NOT
        // mutate sequence state, commit_seq, or wal_seq.
        for bad_sql in [
            "ALTER SEQUENCE s_life INCREMENT BY 100;",
            "ALTER SEQUENCE s_life RESTART WITH 999;",
        ] {
            let err = owner
                .query_with_language(bad_sql, Params::new(), QueryLanguage::Sql)
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::UnsupportedFeature);
        }
        assert_eq!(eng.metrics().latest_commit_seq, pre_drop);
        assert_eq!(eng.metrics().latest_wal_seq, ws_before_alter);

        // Post-pre_drop advance (must roll back on cs_pre_drop restore; confirms ALTER was no-op).
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT NEXTVAL('s_life') AS n;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "n"
            ),
            20
        );

        // Drop sequence and mark `cs_after_drop`.
        owner
            .query_with_language("DROP SEQUENCE s_life;", Params::new(), QueryLanguage::Sql)
            .await
            .unwrap();
        let drop_err = owner
            .query_with_language(
                "SELECT NEXTVAL('s_life') AS n;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(drop_err.code, ErrorCode::NotFound);
        owner
            .query_with_language(
                "INSERT INTO marker (_id, v) VALUES ('m3', 3);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let after_drop = eng.metrics().latest_commit_seq;

        // Recreate with distinct START/INCREMENT and mark `cs_after_recreate`.
        owner
            .query_with_language(
                "CREATE SEQUENCE s_life START 1000 INCREMENT 100 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT NEXTVAL('s_life') AS n;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "n"
            ),
            1000
        );
        owner
            .query_with_language(
                "INSERT INTO marker (_id, v) VALUES ('m4', 4);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let after_recreate = eng.metrics().latest_commit_seq;

        // Post-recreate advance (must roll back on cs_after_recreate restore).
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT NEXTVAL('s_life') AS n;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "n"
            ),
            1100
        );

        owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
        (pre_drop, after_drop, after_recreate)
    };

    // Boundary 1: pre-DROP restores live sequence with original INCREMENT 5 and next value 20.
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_pre_drop,
            Some(&bak_key),
            Some(&rst_key),
            cs_pre_drop,
            false,
        )
        .unwrap(),
        cs_pre_drop
    );
    {
        let eng = Engine::open(disk_cfg(rst_pre_drop, rst_key.clone(), false))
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
                        "SELECT COUNT(*) AS c FROM marker;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c"
            ),
            2
        );
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT NEXTVAL('s_life') AS n;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "n"
            ),
            20
        );
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT NEXTVAL('s_life') AS n;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "n"
            ),
            25
        );
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    // Boundary 2: post-DROP sees sequence absent (`NotFound`).
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_after_drop,
            Some(&bak_key),
            Some(&rst_key),
            cs_after_drop,
            false,
        )
        .unwrap(),
        cs_after_drop
    );
    {
        let eng = Engine::open(disk_cfg(rst_after_drop, rst_key.clone(), false))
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
                        "SELECT COUNT(*) AS c FROM marker;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c"
            ),
            3
        );
        let err = owner
            .query_with_language(
                "SELECT NEXTVAL('s_life') AS n;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    // Boundary 3: post-recreate restores START 1000 / INCREMENT 100 at next value 1100.
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_after_recreate,
            Some(&bak_key),
            Some(&rst_key),
            cs_after_recreate,
            false,
        )
        .unwrap(),
        cs_after_recreate
    );
    {
        let eng = Engine::open(disk_cfg(rst_after_recreate, rst_key, false))
            .await
            .unwrap();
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
                        "SELECT COUNT(*) AS c FROM marker;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c"
            ),
            4
        );
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT NEXTVAL('s_life') AS n;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "n"
            ),
            1100
        );
        assert_eq!(
            single_int(
                owner
                    .query_with_language(
                        "SELECT NEXTVAL('s_life') AS n;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "n"
            ),
            1200
        );
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

/// `PITR-RES-03`: Genuine legacy v1 backup (`FORMAT_VERSION = 1` manifest + single
/// `backup.vdb` frame) with `wal_archive.log`.
#[tokio::test]
async fn w73_pitr_res_03_legacy_v1_backup_with_wal_archive_compat() {
    let root = temp_dir("res03_v1_wal");
    let src_dir = root.join("src");
    let bak_v1_new = root.join("bak_v1_new");
    let bak_v1_legacy = root.join("bak_v1_legacy");
    let bak_v1_torn = root.join("bak_v1_torn");
    let rst_wal = root.join("rst_wal");
    let rst_cs = root.join("rst_cs");
    let rst_neg = root.join("rst_neg");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W73V1Owner#2026!");
    let disabled_pw = SecretString::new("W73V1Disabled#2026!");

    let (cs_2, ws_2, ws_3, sec_gen) = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone(), false))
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
            .create_user(
                "disabled_u",
                &disabled_pw,
                BTreeMap::from([("orders".to_string(), BTreeSet::from([Permission::Read]))]),
            )
            .unwrap();
        owner.disable_user("disabled_u").unwrap();

        owner
            .query_with_language(
                "CREATE TABLE orders (_id TEXT PRIMARY KEY, amt INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO orders (_id, amt) VALUES ('o1', 100);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE ord_seq START 50 INCREMENT 10 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "SELECT NEXTVAL('ord_seq') AS n;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO orders (_id, amt) VALUES ('o2', 200);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let m2 = eng.metrics();
        assert!(m2.latest_wal_seq > m2.latest_commit_seq);

        owner
            .query_with_language(
                "INSERT INTO orders (_id, amt) VALUES ('o3', 300);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let m3 = eng.metrics();
        let sec_gen = eng.security_catalog_generation();
        drop(owner);
        eng.shutdown_and_wait().await;
        (
            m2.latest_commit_seq,
            m2.latest_wal_seq,
            m3.latest_wal_seq,
            sec_gen,
        )
    };

    // Build genuine v1 backup (`FORMAT_VERSION = 1` manifest + single `backup.vdb` frame)
    // paired with `wal_archive.log` and `VDBSECC2` catalog re-encrypted under `bak_key`.
    let src_cipher = AeadCipher::new(&src_key);
    let bak_cipher = AeadCipher::new(&bak_key);
    fs::create_dir_all(&bak_v1_new).unwrap();
    let v1_manifest = Manifest {
        format_version: FORMAT_VERSION,
        encrypted: true,
        checkpoint_seq: ws_3,
        checkpoint_file: Some("backup.vdb".to_string()),
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 0,
        checkpoint_chunked: false,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    let m_frame = encode_frame(
        MAGIC_MANIFEST,
        ws_3,
        &serde_json::to_vec(&v1_manifest).unwrap(),
        64 * 1024 * 1024,
        Some(&bak_cipher),
    )
    .unwrap();
    fs::write(bak_v1_new.join("manifest.vdb"), m_frame).unwrap();
    let ckpt_frame = encode_frame(
        MAGIC_CHECKPOINT,
        ws_3,
        &serde_json::to_vec(&empty_checkpoint_state(ws_3)).unwrap(),
        64 * 1024 * 1024,
        Some(&bak_cipher),
    )
    .unwrap();
    fs::write(bak_v1_new.join("backup.vdb"), ckpt_frame).unwrap();
    reencrypt_v2_catalog(
        &src_dir.join(SECURITY_CATALOG_FILE),
        &src_key,
        &bak_v1_new.join(SECURITY_CATALOG_FILE),
        &bak_key,
    );
    fs::write(
        bak_v1_new.join(SECURITY_CATALOG_INIT_MARKER),
        SECURITY_CATALOG_V2_MARKER_BYTES,
    )
    .unwrap();
    rewrite_wal_frames(
        &src_dir.join("wal.log"),
        &bak_v1_new.join("wal_archive.log"),
        &src_cipher,
        &bak_cipher,
        |_| {},
    );

    // Clone into genuine v1 backup whose `wal_archive.log` strips `commit_seq` (legacy DML).
    clone_dir(&bak_v1_new, &bak_v1_legacy);
    rewrite_wal_frames(
        &src_dir.join("wal.log"),
        &bak_v1_legacy.join("wal_archive.log"),
        &src_cipher,
        &bak_cipher,
        |entry| {
            entry.commit_seq = None;
        },
    );

    // Sub-case (a): legacy DML WAL -> commit_seq fails closed UnsupportedVersion; wal_seq succeeds.
    let err_cs = restore_pitr_to_commit_seq(
        &bak_v1_legacy,
        &rst_neg,
        Some(&bak_key),
        Some(&rst_key),
        cs_2,
        false,
    )
    .unwrap_err();
    assert_eq!(err_cs.code, ErrorCode::UnsupportedVersion);
    assert!(!rst_neg.exists());

    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_v1_legacy,
            &rst_wal,
            Some(&bak_key),
            Some(&rst_key),
            ws_2,
            false,
        )
        .unwrap(),
        ws_2
    );
    assert_eq!(
        peek_live_manifest_version(&rst_wal.join("manifest.vdb")).unwrap(),
        1
    );
    {
        let dcfg = DiskConfig {
            encryption_key: Some(rst_key.clone()),
            ..DiskConfig::default()
        };
        let (j, _) = DiskJournal::open(&rst_wal, &dcfg).unwrap();
        assert_eq!(j.manifest().checkpoint_seq, 0);
        assert_eq!(j.manifest().security_catalog_version, Some(2));
        assert_eq!(j.manifest().security_catalog_generation, Some(sec_gen));
    }
    // Sub-case (c): reopen, verify data + security catalog, checkpoint promotes v1 -> v2 with floor.
    {
        let eng = Engine::open(disk_cfg(rst_wal.clone(), rst_key.clone(), false))
            .await
            .unwrap();
        assert!(eng
            .bootstrap_owner("attacker", &SecretString::new("Attacker#2026!"))
            .is_err());
        assert!(eng
            .authenticate(Credentials {
                username: "disabled_u".to_string(),
                password: disabled_pw.clone(),
            })
            .await
            .is_err());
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
                        "SELECT COUNT(*) AS c FROM orders;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c"
            ),
            2
        );
        owner.checkpoint().await.unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
    }
    assert_eq!(
        peek_live_manifest_version(&rst_wal.join("manifest.vdb")).unwrap(),
        2
    );
    {
        let dcfg = DiskConfig {
            encryption_key: Some(rst_key.clone()),
            ..DiskConfig::default()
        };
        let (j, _) = DiskJournal::open(&rst_wal, &dcfg).unwrap();
        assert_eq!(j.manifest().security_catalog_version, Some(2));
        assert_eq!(j.manifest().security_catalog_generation, Some(sec_gen));
    }

    // Sub-case (b): v1 backup + new-format `commit_seq: Some(cs)` WAL -> commit_seq succeeds.
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_v1_new,
            &rst_cs,
            Some(&bak_key),
            Some(&rst_key),
            cs_2,
            false,
        )
        .unwrap(),
        cs_2
    );
    {
        let eng = Engine::open(disk_cfg(rst_cs, rst_key.clone(), false))
            .await
            .unwrap();
        assert!(eng
            .bootstrap_owner("attacker", &SecretString::new("Attacker#2026!"))
            .is_err());
        assert!(eng
            .authenticate(Credentials {
                username: "disabled_u".to_string(),
                password: disabled_pw,
            })
            .await
            .is_err());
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
                        "SELECT COUNT(*) AS c FROM orders;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c"
            ),
            2
        );
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    // Sub-case (d): truncate trailing byte of legacy `wal_archive.log` -> wal_seq fails
    // Corruption; commit_seq fails closed UnsupportedVersion before EOF (since legacy DML
    // lacks `commit_seq`). Neither leaves `rst_neg`.
    clone_dir(&bak_v1_legacy, &bak_v1_torn);
    let torn_wal = bak_v1_torn.join("wal_archive.log");
    let orig_len = fs::metadata(&torn_wal).unwrap().len();
    let f = fs::OpenOptions::new().write(true).open(&torn_wal).unwrap();
    f.set_len(orig_len - 1).unwrap();
    drop(f);

    let err_torn_wal = restore_pitr_to_wal_seq(
        &bak_v1_torn,
        &rst_neg,
        Some(&bak_key),
        Some(&rst_key),
        ws_2,
        false,
    )
    .unwrap_err();
    assert_eq!(err_torn_wal.code, ErrorCode::Corruption);
    assert!(!rst_neg.exists());

    let err_torn_legacy_cs = restore_pitr_to_commit_seq(
        &bak_v1_torn,
        &rst_neg,
        Some(&bak_key),
        Some(&rst_key),
        cs_2,
        false,
    )
    .unwrap_err();
    assert_eq!(err_torn_legacy_cs.code, ErrorCode::UnsupportedVersion);
    assert!(!rst_neg.exists());

    // Sub-case (e): truncate trailing byte of new-format `wal_archive.log` -> commit_seq
    // fails closed Corruption with zero target dir.
    let bak_v1_new_torn = root.join("bak_v1_new_torn");
    clone_dir(&bak_v1_new, &bak_v1_new_torn);
    let torn_new_wal = bak_v1_new_torn.join("wal_archive.log");
    let orig_new_len = fs::metadata(&torn_new_wal).unwrap().len();
    let f_new = fs::OpenOptions::new()
        .write(true)
        .open(&torn_new_wal)
        .unwrap();
    f_new.set_len(orig_new_len - 1).unwrap();
    drop(f_new);

    let err_torn_cs = restore_pitr_to_commit_seq(
        &bak_v1_new_torn,
        &rst_neg,
        Some(&bak_key),
        Some(&rst_key),
        cs_2,
        false,
    )
    .unwrap_err();
    assert_eq!(err_torn_cs.code, ErrorCode::Corruption);
    assert!(!rst_neg.exists());

    let _ = fs::remove_dir_all(&root);
}

/// `PITR-RES-04`: Restored-DB `security_catalog.vdb` rollback and `VDBSECC1` downgrade
/// on BOTH v1 WAL-only PITR-restored DB (pre- and post-checkpoint) and v2 full-restored DB.
#[tokio::test]
async fn w73_pitr_res_04_restored_db_catalog_rollback_and_v1_downgrade() {
    let root = temp_dir("res04_sec_rb");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let older_cat_src = root.join("older_cat_src.vdb");
    let older_cat_rst = root.join("older_cat_rst.vdb");
    let rst_v1 = root.join("rst_v1_pitr");
    let rst_v2 = root.join("rst_v2_full");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W73SecRbOwner#2026!");
    let alice_pw = SecretString::new("W73SecRbAlice#2026!");
    let bob_pw = SecretString::new("W73SecRbBob#2026!");

    let (cs_latest, older_gen, newer_gen) = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone(), false))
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
            .create_user(
                "alice",
                &alice_pw,
                BTreeMap::from([("items".to_string(), BTreeSet::from([Permission::Read]))]),
            )
            .unwrap();
        fs::copy(src_dir.join(SECURITY_CATALOG_FILE), &older_cat_src).unwrap();
        let older_gen = eng.security_catalog_generation();

        // Advance security catalog beyond `older_gen` (create bob + disable alice).
        owner.create_user("bob", &bob_pw, BTreeMap::new()).unwrap();
        owner.disable_user("alice").unwrap();
        let newer_gen = eng.security_catalog_generation();
        assert!(newer_gen > older_gen);

        owner
            .query_with_language(
                "CREATE TABLE items (_id TEXT PRIMARY KEY, val INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO items (_id, val) VALUES ('i1', 42);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let cs = eng.metrics().latest_commit_seq;
        owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
        (cs, older_gen, newer_gen)
    };

    let bak_manifest = read_backup_manifest_v2(&bak_dir, Some(&AeadCipher::new(&bak_key))).unwrap();
    assert!(bak_manifest.wal_archive_file.is_some());
    assert!(bak_manifest.has_security_catalog);

    // Re-seal the authentic older VDBSECC2 snapshot under `rst_key` (preserving `older_gen`).
    reencrypt_v2_catalog(&older_cat_src, &src_key, &older_cat_rst, &rst_key);

    async fn assert_floor_tamper_suite(
        label: &str,
        base_dir: &Path,
        root: &Path,
        rst_key: &EncryptionKey,
        older_cat_rst: &Path,
        newer_gen: u64,
    ) {
        // 1. Delete both security_catalog.vdb and marker -> Corruption.
        let del_dir = root.join(format!("{label}_del"));
        clone_dir(base_dir, &del_dir);
        fs::remove_file(del_dir.join(SECURITY_CATALOG_FILE)).unwrap();
        fs::remove_file(del_dir.join(SECURITY_CATALOG_INIT_MARKER)).unwrap();
        assert_eq!(
            Engine::open(disk_cfg(del_dir, rst_key.clone(), false))
                .await
                .unwrap_err()
                .code,
            ErrorCode::Corruption,
            "{label}: deleting catalog+marker must fail closed"
        );

        // 2. Roll back valid AEAD-sealed VDBSECC2 catalog to older generation -> Corruption.
        let rb_dir = root.join(format!("{label}_rollback"));
        clone_dir(base_dir, &rb_dir);
        fs::copy(older_cat_rst, rb_dir.join(SECURITY_CATALOG_FILE)).unwrap();
        assert_eq!(
            Engine::open(disk_cfg(rb_dir, rst_key.clone(), false))
                .await
                .unwrap_err()
                .code,
            ErrorCode::Corruption,
            "{label}: rolling back valid VDBSECC2 catalog must fail closed"
        );

        // 3. Delete marker and plant valid VDBSECC1 catalog at higher gen -> UnsupportedVersion.
        let v1_dir = root.join(format!("{label}_v1_downgrade"));
        clone_dir(base_dir, &v1_dir);
        fs::remove_file(v1_dir.join(SECURITY_CATALOG_INIT_MARKER)).unwrap();
        let sec_v1 = SecurityManager::new(SecurityConfig::default());
        sec_v1
            .save_encrypted_catalog(&v1_dir.join(SECURITY_CATALOG_FILE), rst_key, newer_gen + 10)
            .unwrap();
        assert_eq!(
            Engine::open(disk_cfg(v1_dir, rst_key.clone(), false))
                .await
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedVersion,
            "{label}: VDBSECC1 downgrade without marker must fail closed"
        );
    }

    // (A) v1 WAL-only PITR-restored DB (`restore_pitr_to_commit_seq`).
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_v1,
            Some(&bak_key),
            Some(&rst_key),
            cs_latest,
            false,
        )
        .unwrap(),
        cs_latest
    );
    assert_eq!(
        peek_live_manifest_version(&rst_v1.join("manifest.vdb")).unwrap(),
        1
    );
    {
        let dcfg = DiskConfig {
            encryption_key: Some(rst_key.clone()),
            ..DiskConfig::default()
        };
        let (j, _) = DiskJournal::open(&rst_v1, &dcfg).unwrap();
        assert_eq!(j.manifest().security_catalog_version, Some(2));
        assert_eq!(j.manifest().security_catalog_generation, Some(newer_gen));
    }
    assert_floor_tamper_suite(
        "v1_pitr_pre_ckpt",
        &rst_v1,
        &root,
        &rst_key,
        &older_cat_rst,
        newer_gen,
    )
    .await;

    // Promote v1 WAL-only restored DB to v2 via checkpoint and re-verify floor tamper rejections.
    {
        let eng = Engine::open(disk_cfg(rst_v1.clone(), rst_key.clone(), false))
            .await
            .unwrap();
        assert!(eng.security_catalog_generation() >= newer_gen);
        assert!(eng.security_catalog_generation() > older_gen);
        assert!(eng
            .authenticate(Credentials {
                username: "alice".to_string(),
                password: alice_pw.clone(),
            })
            .await
            .is_err());
        let bob = eng
            .authenticate(Credentials {
                username: "bob".to_string(),
                password: bob_pw.clone(),
            })
            .await
            .unwrap();
        drop(bob);
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner.checkpoint().await.unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
    }
    assert_eq!(
        peek_live_manifest_version(&rst_v1.join("manifest.vdb")).unwrap(),
        2
    );
    assert_floor_tamper_suite(
        "v1_pitr_post_ckpt",
        &rst_v1,
        &root,
        &rst_key,
        &older_cat_rst,
        newer_gen,
    )
    .await;

    // (B) v2 full-restored DB (`restore_backup`).
    let _ = restore_backup(&bak_dir, &rst_v2, Some(&bak_key), Some(&rst_key), false).unwrap();
    assert_eq!(
        peek_live_manifest_version(&rst_v2.join("manifest.vdb")).unwrap(),
        2
    );
    {
        let dcfg = DiskConfig {
            encryption_key: Some(rst_key.clone()),
            ..DiskConfig::default()
        };
        let (j, _) = DiskJournal::open(&rst_v2, &dcfg).unwrap();
        assert_eq!(j.manifest().security_catalog_version, Some(2));
        assert_eq!(j.manifest().security_catalog_generation, Some(newer_gen));
    }
    assert_floor_tamper_suite(
        "v2_full",
        &rst_v2,
        &root,
        &rst_key,
        &older_cat_rst,
        newer_gen,
    )
    .await;

    // Clean v2 full-restored DB opens normally and preserves disabled/active users & owner fence.
    {
        let eng = Engine::open(disk_cfg(rst_v2, rst_key, false))
            .await
            .unwrap();
        assert!(eng
            .bootstrap_owner("attacker", &SecretString::new("Attacker#2026!"))
            .is_err());
        assert!(eng
            .authenticate(Credentials {
                username: "alice".to_string(),
                password: alice_pw,
            })
            .await
            .is_err());
        let bob = eng
            .authenticate(Credentials {
                username: "bob".to_string(),
                password: bob_pw,
            })
            .await
            .unwrap();
        drop(bob);
        eng.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

/// `PITR-RES-05`: Named two-tenant isolation (`tenant_alpha` vs `tenant_beta`) after
/// targeted `restore_pitr_to_commit_seq`, including overlapping RBAC grants, disabled
/// user rejection, and revoked grant rejection.
#[tokio::test]
async fn w73_pitr_res_05_named_two_tenant_isolation_after_pitr() {
    let root = temp_dir("res05_tenants");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let rst_mid = root.join("rst_mid");
    let rst_latest = root.join("rst_latest");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W73TenantOwner#2026!");
    let alpha_pw = SecretString::new("W73TenantAlpha#2026!");
    let beta_pw = SecretString::new("W73TenantBeta#2026!");
    let disabled_pw = SecretString::new("W73TenantDisabled#2026!");
    let revoked_pw = SecretString::new("W73TenantRevoked#2026!");

    let (cs_mid, cs_latest) = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone(), false))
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

        let quota = TenantQuota {
            max_collections: 8,
            max_storage_bytes: 65_536,
            max_concurrent_queries: 8,
        };
        eng.register_tenant("tenant_alpha", quota).unwrap();
        eng.register_tenant("tenant_beta", quota).unwrap();

        owner
            .query_with_language(
                "CREATE TABLE alpha_docs (_id TEXT PRIMARY KEY, body TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE beta_docs (_id TEXT PRIMARY KEY, body TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        eng.set_collection_tenant("alpha_docs", "tenant_alpha")
            .unwrap();
        eng.set_collection_tenant("beta_docs", "tenant_beta")
            .unwrap();

        // Grant BOTH collections at RBAC layer to prove tenant binding itself blocks cross-tenant access.
        let both_read = BTreeMap::from([
            ("alpha_docs".to_string(), BTreeSet::from([Permission::Read])),
            ("beta_docs".to_string(), BTreeSet::from([Permission::Read])),
        ]);
        owner
            .create_user("alpha_user", &alpha_pw, both_read.clone())
            .unwrap();
        owner.create_user("beta_user", &beta_pw, both_read).unwrap();
        owner
            .create_user(
                "disabled_alpha",
                &disabled_pw,
                BTreeMap::from([("alpha_docs".to_string(), BTreeSet::from([Permission::Read]))]),
            )
            .unwrap();
        owner
            .create_user(
                "revoked_alpha",
                &revoked_pw,
                BTreeMap::from([("alpha_docs".to_string(), BTreeSet::from([Permission::Read]))]),
            )
            .unwrap();

        eng.assign_user_tenant_and_roles("alpha_user", "tenant_alpha", BTreeSet::new())
            .unwrap();
        eng.assign_user_tenant_and_roles("beta_user", "tenant_beta", BTreeSet::new())
            .unwrap();
        eng.assign_user_tenant_and_roles("disabled_alpha", "tenant_alpha", BTreeSet::new())
            .unwrap();
        eng.assign_user_tenant_and_roles("revoked_alpha", "tenant_alpha", BTreeSet::new())
            .unwrap();

        owner.disable_user("disabled_alpha").unwrap();
        owner
            .update_user_grants("revoked_alpha", BTreeMap::new())
            .unwrap();

        owner
            .query_with_language(
                "INSERT INTO alpha_docs (_id, body) VALUES ('a1', 'alpha_mid');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO beta_docs (_id, body) VALUES ('b1', 'beta_mid');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let mid = eng.metrics().latest_commit_seq;

        owner
            .query_with_language(
                "INSERT INTO alpha_docs (_id, body) VALUES ('a2', 'alpha_latest');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO beta_docs (_id, body) VALUES ('b2', 'beta_latest');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let latest = eng.metrics().latest_commit_seq;

        owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
        (mid, latest)
    };

    for (dst, target_cs, expected_rows) in [(rst_mid, cs_mid, 1i64), (rst_latest, cs_latest, 2i64)]
    {
        assert_eq!(
            restore_pitr_to_commit_seq(
                &bak_dir,
                &dst,
                Some(&bak_key),
                Some(&rst_key),
                target_cs,
                false,
            )
            .unwrap(),
            target_cs
        );
        let eng = Engine::open(disk_cfg(dst, rst_key.clone(), false))
            .await
            .unwrap();
        assert!(eng
            .bootstrap_owner("attacker", &SecretString::new("Attacker#2026!"))
            .is_err());
        assert_eq!(
            eng.assigned_tenant("alpha_user").unwrap().as_deref(),
            Some("tenant_alpha")
        );
        assert_eq!(
            eng.assigned_tenant("beta_user").unwrap().as_deref(),
            Some("tenant_beta")
        );

        let alpha = eng
            .authenticate(Credentials {
                username: "alpha_user".to_string(),
                password: alpha_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            single_int(
                alpha
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM alpha_docs;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                "c"
            ),
            expected_rows
        );
        assert_eq!(
            alpha
                .query_with_language(
                    "SELECT * FROM beta_docs;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );
        drop(alpha);

        let beta = eng
            .authenticate(Credentials {
                username: "beta_user".to_string(),
                password: beta_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            single_int(
                beta.query_with_language(
                    "SELECT COUNT(*) AS c FROM beta_docs;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
                "c"
            ),
            expected_rows
        );
        assert_eq!(
            beta.query_with_language(
                "SELECT * FROM alpha_docs;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err()
            .code,
            ErrorCode::Forbidden
        );
        drop(beta);

        assert!(eng
            .authenticate(Credentials {
                username: "disabled_alpha".to_string(),
                password: disabled_pw.clone(),
            })
            .await
            .is_err());

        let revoked = eng
            .authenticate(Credentials {
                username: "revoked_alpha".to_string(),
                password: revoked_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            revoked
                .query_with_language(
                    "SELECT * FROM alpha_docs;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );
        drop(revoked);

        eng.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

/// Additional negative controls: wrong/missing encryption keys and `WalEntry::commit_seq`
/// zero / duplicate / strictly decreasing rejections leaving zero partial `target_dir`.
#[tokio::test]
async fn w73_pitr_wrong_key_and_commit_seq_monotonicity_rejections() {
    let root = temp_dir("neg_key_mono");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let rst_neg = root.join("rst_neg");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W73NegOwner#2026!");

    let cs_latest = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone(), false))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw,
            })
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE t (_id TEXT PRIMARY KEY, v INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO t (_id, v) VALUES ('r1', 1);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO t (_id, v) VALUES ('r2', 2);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let cs = eng.metrics().latest_commit_seq;
        owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
        cs
    };
    assert!(cs_latest >= 2);

    // Wrong backup key -> Corruption, zero partial target_dir.
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_neg,
            Some(&wrong_key),
            Some(&rst_key),
            cs_latest,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!rst_neg.exists());

    // Missing backup key or missing target key -> Forbidden, zero partial target_dir.
    assert_eq!(
        restore_pitr_to_commit_seq(&bak_dir, &rst_neg, None, Some(&rst_key), cs_latest, false)
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert!(!rst_neg.exists());
    assert_eq!(
        restore_pitr_to_commit_seq(&bak_dir, &rst_neg, Some(&bak_key), None, cs_latest, false)
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert!(!rst_neg.exists());

    let bak_cipher = AeadCipher::new(&bak_key);
    let src_wal = bak_dir.join("wal_archive.log");

    // `WalEntry::commit_seq == Some(0)` -> Corruption, zero partial target_dir.
    let bak_zero = root.join("bak_cs_zero");
    clone_dir(&bak_dir, &bak_zero);
    rewrite_wal_frames(
        &src_wal,
        &bak_zero.join("wal_archive.log"),
        &bak_cipher,
        &bak_cipher,
        |entry| {
            if entry.commit_seq == Some(1) {
                entry.commit_seq = Some(0);
            }
        },
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_zero,
            &rst_neg,
            Some(&bak_key),
            Some(&rst_key),
            cs_latest,
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!rst_neg.exists());

    // Duplicate `commit_seq` (`1, 1`) -> Corruption, zero partial target_dir.
    let bak_dup = root.join("bak_cs_dup");
    clone_dir(&bak_dir, &bak_dup);
    rewrite_wal_frames(
        &src_wal,
        &bak_dup.join("wal_archive.log"),
        &bak_cipher,
        &bak_cipher,
        |entry| {
            if entry.commit_seq == Some(2) {
                entry.commit_seq = Some(1);
            }
        },
    );
    assert_eq!(
        restore_pitr_to_commit_seq(&bak_dup, &rst_neg, Some(&bak_key), Some(&rst_key), 1, false,)
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );
    assert!(!rst_neg.exists());

    // Strictly decreasing `commit_seq` (`2, 1`) -> Corruption, zero partial target_dir.
    let bak_dec = root.join("bak_cs_dec");
    clone_dir(&bak_dir, &bak_dec);
    rewrite_wal_frames(
        &src_wal,
        &bak_dec.join("wal_archive.log"),
        &bak_cipher,
        &bak_cipher,
        |entry| match entry.commit_seq {
            Some(1) => entry.commit_seq = Some(2),
            Some(2) => entry.commit_seq = Some(1),
            _ => {}
        },
    );
    assert_eq!(
        restore_pitr_to_commit_seq(&bak_dec, &rst_neg, Some(&bak_key), Some(&rst_key), 2, false,)
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );
    assert!(!rst_neg.exists());

    let _ = fs::remove_dir_all(&root);
}
