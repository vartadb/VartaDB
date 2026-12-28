//! Wave 66 Addendum-003 Sections 2 & 3: CLI vs Authenticated Server Backup Consistency.
//!
//! Verifies that the compiled `vartadb` binary:
//! - fails closed when `security_catalog.vdb` or `security_catalog.initialized` exists without
//!   `--durable-security-catalog`, `--owner-user`, and `--owner-password-file`,
//! - fails closed on wrong password (without leaking secrets) and on principals lacking `Backup`
//!   or `Admin` permission (no `__backup_cli` bypass),
//! - fails closed when `security_catalog.initialized` exists without `security_catalog.vdb`,
//! - succeeds with valid owner or `Permission::Backup` credentials and shuts down cleanly,
//! - produces a backup matching authenticated server backup invariants (`has_security_catalog = true`,
//!   restorable via `vartadb restore` / `restore_pitr`, rejecting `bootstrap_owner` and `__backup_cli`
//!   after restore), and
//! - preserves backward compatibility for legacy non-durable-catalog directories.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use varta_core::{
    restore_pitr, DurabilityMode, Engine, EngineConfig, SECURITY_CATALOG_FILE,
    SECURITY_CATALOG_INIT_MARKER,
};
use varta_security::{AeadCipher, Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::{read_backup_manifest_v2, DiskConfig};
use varta_types::ErrorCode;

static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!(
        "varta_w66_cli_{label}_{}_{}_{}",
        std::process::id(),
        seq,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&p).unwrap();
    p
}

fn write_secret_file(path: &Path, secret: &str) {
    fs::write(path, format!("{secret}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn write_key_file(path: &Path, key: &EncryptionKey) {
    fs::write(path, key.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, durable_sec: bool) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: durable_sec,
        ..EngineConfig::default()
    }
}

#[tokio::test]
async fn wave66_cli_backup_fails_closed_and_matches_authenticated_server_backup() {
    let bin = env!("CARGO_BIN_EXE_vartadb");
    let root = temp_dir("sec_backup");
    let data_dir = root.join("data");
    let db_key_file = root.join("db.key");
    let bak_key_file = root.join("bak.key");
    let rst_key_file = root.join("rst.key");
    let owner_pw_file = root.join("owner.pw");
    let backup_op_pw_file = root.join("backup_op.pw");
    let reader_pw_file = root.join("reader.pw");
    let wrong_pw_file = root.join("wrong.pw");

    let owner_pw_str = "CliOwnerSecret#2026!";
    let backup_op_pw_str = "CliBackupOpSecret#2026!";
    let reader_pw_str = "CliReaderSecret#2026!";
    let wrong_pw_str = "CliWrongSecret-MustNotLeak#99!";

    let db_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();

    write_key_file(&db_key_file, &db_key);
    write_key_file(&bak_key_file, &bak_key);
    write_key_file(&rst_key_file, &rst_key);
    write_secret_file(&owner_pw_file, owner_pw_str);
    write_secret_file(&backup_op_pw_file, backup_op_pw_str);
    write_secret_file(&reader_pw_file, reader_pw_str);
    write_secret_file(&wrong_pw_file, wrong_pw_str);

    // Seed database with durable security catalog and take an authenticated server/engine backup.
    let srv_bak_dir = root.join("srv_bak");
    let srv_bak_seq = {
        let engine = Engine::open(disk_cfg(data_dir.clone(), db_key.clone(), true))
            .await
            .unwrap();
        engine
            .bootstrap_owner("owner", &SecretString::new(owner_pw_str))
            .unwrap();
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: SecretString::new(owner_pw_str),
            })
            .await
            .unwrap();
        owner
            .create_user(
                "backup_op",
                &SecretString::new(backup_op_pw_str),
                BTreeMap::from([("*".to_string(), BTreeSet::from([Permission::Backup]))]),
            )
            .unwrap();
        owner
            .create_user(
                "reader_only",
                &SecretString::new(reader_pw_str),
                BTreeMap::from([("docs".to_string(), BTreeSet::from([Permission::Read]))]),
            )
            .unwrap();
        let seq = owner
            .backup(&srv_bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(owner);
        engine.shutdown_and_wait().await;
        seq
    };

    // 1. No auth flags -> MUST fail closed and NOT create dest_dir.
    let bad_no_flags = root.join("bak_no_flags");
    let out = Command::new(bin)
        .args([
            "backup",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
            "--dest-dir",
            bad_no_flags.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "backup without creds must fail");
    assert!(!bad_no_flags.exists());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("durable-security-catalog"),
        "unexpected stderr: {stderr}"
    );

    // 2. Flag without user/password-file -> MUST fail closed.
    let bad_missing_user = root.join("bak_missing_user");
    let out = Command::new(bin)
        .args([
            "backup",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
            "--dest-dir",
            bad_missing_user.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--durable-security-catalog",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!bad_missing_user.exists());

    // 3. Wrong password -> MUST fail closed and MUST NOT echo password.
    let bad_wrong_pw = root.join("bak_wrong_pw");
    let out = Command::new(bin)
        .args([
            "backup",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
            "--dest-dir",
            bad_wrong_pw.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--durable-security-catalog",
            "--owner-user",
            "owner",
            "--owner-password-file",
            wrong_pw_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!bad_wrong_pw.exists());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !combined.contains(wrong_pw_str),
        "CLI leaked password secret in output"
    );

    // 4. Authenticated user lacking Backup/Admin permission -> MUST fail closed.
    let bad_forbidden = root.join("bak_forbidden");
    let out = Command::new(bin)
        .args([
            "backup",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
            "--dest-dir",
            bad_forbidden.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--durable-security-catalog",
            "--owner-user",
            "reader_only",
            "--owner-password-file",
            reader_pw_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!bad_forbidden.exists());

    // 5. Valid owner credentials -> MUST succeed and match server backup invariants.
    let cli_bak_owner = root.join("cli_bak_owner");
    let out = Command::new(bin)
        .args([
            "backup",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
            "--dest-dir",
            cli_bak_owner.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--durable-security-catalog",
            "--owner-user",
            "owner",
            "--owner-password-file",
            owner_pw_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "owner backup failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains(owner_pw_str),
        "CLI leaked owner password in stdout"
    );

    // 6. Valid Backup-permission principal -> MUST also succeed.
    let cli_bak_op = root.join("cli_bak_op");
    let out = Command::new(bin)
        .args([
            "backup",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
            "--dest-dir",
            cli_bak_op.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--durable-security-catalog",
            "--owner-user",
            "backup_op",
            "--owner-password-file",
            backup_op_pw_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "backup_op backup failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 7. Compare CLI backup manifest against authenticated server backup manifest.
    let bak_cipher = AeadCipher::new(&bak_key);
    let srv_manifest = read_backup_manifest_v2(&srv_bak_dir, Some(&bak_cipher)).unwrap();
    let cli_manifest = read_backup_manifest_v2(&cli_bak_owner, Some(&bak_cipher)).unwrap();
    let op_manifest = read_backup_manifest_v2(&cli_bak_op, Some(&bak_cipher)).unwrap();
    assert!(srv_manifest.has_security_catalog);
    assert!(cli_manifest.has_security_catalog);
    assert!(op_manifest.has_security_catalog);
    assert_eq!(cli_manifest.format_version, srv_manifest.format_version);
    assert_eq!(cli_manifest.checkpoint_seq, srv_bak_seq);
    assert_eq!(op_manifest.checkpoint_seq, srv_bak_seq);
    assert!(cli_bak_owner.join(SECURITY_CATALOG_FILE).exists());

    // 8. Restore CLI backup via `vartadb restore` and verify security invariants.
    let rst_dir = root.join("cli_restored");
    let out = Command::new(bin)
        .args([
            "restore",
            "--backup-dir",
            cli_bak_owner.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--target-dir",
            rst_dir.to_str().unwrap(),
            "--target-key-file",
            rst_key_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(rst_dir.join(SECURITY_CATALOG_FILE).exists());
    assert!(rst_dir.join(SECURITY_CATALOG_INIT_MARKER).exists());

    let restored = Engine::open(disk_cfg(rst_dir.clone(), rst_key.clone(), false))
        .await
        .unwrap();
    assert_eq!(
        restored
            .bootstrap_owner("attacker", &SecretString::new("Takeover#2026!"))
            .unwrap_err()
            .code,
        ErrorCode::AlreadyExists
    );
    assert!(restored
        .authenticate(Credentials {
            username: "__backup_cli".to_string(),
            password: SecretString::new("local-backup-session-pass"),
        })
        .await
        .is_err());
    let r_owner = restored
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: SecretString::new(owner_pw_str),
        })
        .await
        .unwrap();
    drop(r_owner);
    restored.shutdown_and_wait().await;

    // 9. Missing security_catalog.vdb with marker present -> MUST fail closed even with creds.
    let marker_dir = root.join("marker_only_data");
    fs::create_dir_all(&marker_dir).unwrap();
    for entry in fs::read_dir(&data_dir).unwrap().flatten() {
        let p = entry.path();
        if p.is_file() && entry.file_name() != SECURITY_CATALOG_FILE {
            fs::copy(&p, marker_dir.join(entry.file_name())).unwrap();
        }
    }
    let bad_marker = root.join("bak_marker_only");
    let out = Command::new(bin)
        .args([
            "backup",
            "--data-dir",
            marker_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
            "--dest-dir",
            bad_marker.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--durable-security-catalog",
            "--owner-user",
            "owner",
            "--owner-password-file",
            owner_pw_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!bad_marker.exists());

    // 10. Confirm CLI backup also restores with exact checkpoint target_seq via restore_pitr.
    let pitr_rst = root.join("cli_pitr_exact");
    let got_seq = restore_pitr(
        &cli_bak_owner,
        &pitr_rst,
        Some(&bak_key),
        Some(&rst_key),
        Some(srv_bak_seq),
        false,
    )
    .unwrap();
    assert_eq!(got_seq, srv_bak_seq);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn wave66_cli_backup_preserves_legacy_non_catalog_dir_compat() {
    let bin = env!("CARGO_BIN_EXE_vartadb");
    let root = temp_dir("legacy_compat");
    let data_dir = root.join("legacy_data");
    let db_key_file = root.join("db.key");
    let bak_key_file = root.join("bak.key");
    let rst_key_file = root.join("rst.key");
    let bak_dir = root.join("legacy_bak");
    let rst_dir = root.join("legacy_rst");

    let status = Command::new(bin)
        .args([
            "init",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    write_key_file(&bak_key_file, &bak_key);
    write_key_file(&rst_key_file, &rst_key);

    let out = Command::new(bin)
        .args([
            "backup",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
            "--dest-dir",
            bak_dir.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "legacy backup failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!data_dir.join(SECURITY_CATALOG_FILE).exists());
    assert!(!data_dir.join(SECURITY_CATALOG_INIT_MARKER).exists());

    let rst_out = Command::new(bin)
        .args([
            "restore",
            "--backup-dir",
            bak_dir.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--target-dir",
            rst_dir.to_str().unwrap(),
            "--target-key-file",
            rst_key_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        rst_out.status.success(),
        "legacy restore failed: {}",
        String::from_utf8_lossy(&rst_out.stderr)
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave72_cli_restore_explicit_commit_seq_wal_seq_and_legacy_warning() {
    let bin = env!("CARGO_BIN_EXE_vartadb");
    let root = temp_dir("pitr_flags");
    let data_dir = root.join("data");
    let bak_dir = root.join("bak");
    let rst_cs = root.join("rst_cs");
    let rst_ws = root.join("rst_ws");
    let rst_legacy = root.join("rst_legacy");
    let db_key_file = root.join("db.key");
    let bak_key_file = root.join("bak.key");
    let rst_key_file = root.join("rst.key");
    let pw = SecretString::new("CliPitrOwner#2026!");

    let db_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    write_key_file(&db_key_file, &db_key);
    write_key_file(&bak_key_file, &bak_key);
    write_key_file(&rst_key_file, &rst_key);

    let (target_cs, target_ws) = {
        let engine = Engine::open(disk_cfg(data_dir.clone(), db_key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pw).unwrap();
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            })
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE cli_t (_id TEXT PRIMARY KEY, v INT NOT NULL);",
                Default::default(),
                varta_core::QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE cli_seq START 1 INCREMENT 1 NO CYCLE;",
                Default::default(),
                varta_core::QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "SELECT NEXTVAL('cli_seq') AS n;",
                Default::default(),
                varta_core::QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO cli_t (_id, v) VALUES ('r1', 10);",
                Default::default(),
                varta_core::QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO cli_t (_id, v) VALUES ('r2', 20);",
                Default::default(),
                varta_core::QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let m = engine.metrics();
        assert!(m.latest_wal_seq > m.latest_commit_seq + 2);
        // Post-target commit excluded from PITR target.
        owner
            .query_with_language(
                "INSERT INTO cli_t (_id, v) VALUES ('r3', 30);",
                Default::default(),
                varta_core::QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(owner);
        engine.shutdown_and_wait().await;
        (m.latest_commit_seq, m.latest_wal_seq)
    };

    // Mutual exclusion checks.
    let never_created = root.join("never_created");
    for extra in [
        vec!["--to-commit-seq", "1", "--to-wal-seq", "1"],
        vec!["--to-commit-seq", "1", "--to-seq", "1"],
        vec!["--to-wal-seq", "1", "--to-seq", "1"],
    ] {
        let mut args = vec![
            "restore",
            "--backup-dir",
            bak_dir.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--target-dir",
            never_created.to_str().unwrap(),
            "--target-key-file",
            rst_key_file.to_str().unwrap(),
        ];
        args.extend(extra);
        let out = Command::new(bin).args(args).output().unwrap();
        assert!(!out.status.success(), "conflicting PITR flags must fail");
    }

    // Explicit --to-commit-seq recovers 2 rows (excluding r3).
    let out_cs = Command::new(bin)
        .args([
            "restore",
            "--backup-dir",
            bak_dir.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--target-dir",
            rst_cs.to_str().unwrap(),
            "--target-key-file",
            rst_key_file.to_str().unwrap(),
            "--to-commit-seq",
            &target_cs.to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        out_cs.status.success(),
        "cli --to-commit-seq failed: {}",
        String::from_utf8_lossy(&out_cs.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out_cs.stdout).contains(&format!("seq={target_cs}")),
        "unexpected stdout: {}",
        String::from_utf8_lossy(&out_cs.stdout)
    );

    // Explicit --to-wal-seq recovers identically.
    let out_ws = Command::new(bin)
        .args([
            "restore",
            "--backup-dir",
            bak_dir.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--target-dir",
            rst_ws.to_str().unwrap(),
            "--target-key-file",
            rst_key_file.to_str().unwrap(),
            "--to-wal-seq",
            &target_ws.to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        out_ws.status.success(),
        "cli --to-wal-seq failed: {}",
        String::from_utf8_lossy(&out_ws.stderr)
    );

    // Legacy --to-seq prints explicit stderr warning about wal_seq / W71-PITR-SEQ-DRIFT.
    let out_leg = Command::new(bin)
        .args([
            "restore",
            "--backup-dir",
            bak_dir.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--target-dir",
            rst_legacy.to_str().unwrap(),
            "--target-key-file",
            rst_key_file.to_str().unwrap(),
            "--to-seq",
            &target_ws.to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        out_leg.status.success(),
        "cli --to-seq failed: {}",
        String::from_utf8_lossy(&out_leg.stderr)
    );
    let leg_err = String::from_utf8_lossy(&out_leg.stderr);
    assert!(
        leg_err.contains("W71-PITR-SEQ-DRIFT") && leg_err.contains("--to-commit-seq"),
        "expected legacy --to-seq warning, got: {leg_err}"
    );

    for d in [&rst_cs, &rst_ws, &rst_legacy] {
        let eng = Engine::open(disk_cfg(d.clone(), rst_key.clone(), true))
            .await
            .unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            })
            .await
            .unwrap();
        let (_out, pos) = owner
            .query_positional_with_sql_dialect(
                "SELECT _id, v FROM cli_t ORDER BY _id;",
                Default::default(),
                varta_core::SqlDialect::Postgres,
            )
            .await
            .unwrap();
        let pos = pos.expect("expected positional rows from SELECT _id, v");
        assert_eq!(pos.rows.len(), 2);
        assert_eq!(pos.rows[0][0], varta_types::Value::String("r1".to_string()));
        assert_eq!(pos.rows[1][0], varta_types::Value::String("r2".to_string()));
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn r12_cli_backup_outputs_explicit_commit_and_wal_seq() {
    let bin = env!("CARGO_BIN_EXE_vartadb");
    let root = temp_dir("r12_cli_seq");
    let data_dir = root.join("data");
    let db_key_file = root.join("db.key");
    let bak_key_file = root.join("bak.key");
    let rst_key_file = root.join("rst.key");
    let owner_pw_file = root.join("owner.pw");
    let bak_empty = root.join("bak_empty");
    let bak_delta = root.join("bak_delta");
    let rst_dir = root.join("rst_from_cs3");

    let db_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw_str = "R12CliOwnerSecret#2026!";
    let owner_pw = SecretString::new(owner_pw_str);
    write_key_file(&db_key_file, &db_key);
    write_key_file(&bak_key_file, &bak_key);
    write_key_file(&rst_key_file, &rst_key);
    write_secret_file(&owner_pw_file, owner_pw_str);

    {
        let eng = Engine::open(disk_cfg(data_dir.clone(), db_key.clone(), true))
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
        for sql in [
            "CREATE TABLE items (_id TEXT PRIMARY KEY, tag TEXT, n INT);",
            "CREATE UNIQUE INDEX idx_items_tag ON items (tag);",
            "CREATE SEQUENCE seq_items START 1 INCREMENT 1 NO CYCLE;",
        ] {
            owner
                .query_with_language(sql, Default::default(), varta_core::QueryLanguage::Sql)
                .await
                .unwrap();
        }
        for i in 1..=3 {
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Default::default(),
                    varta_core::QueryLanguage::Sql,
                )
                .await
                .unwrap();
            owner
                .query_with_language(
                    &format!("INSERT INTO items (_id, tag, n) VALUES ('i{i:02}', 't{i:02}', {i});"),
                    Default::default(),
                    varta_core::QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        for _ in 0..5 {
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Default::default(),
                    varta_core::QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        assert_eq!(eng.metrics().latest_wal_seq, 14);
        assert_eq!(eng.metrics().latest_commit_seq, 3);
        assert_eq!(owner.checkpoint().await.unwrap(), 14);
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    let out_empty = Command::new(bin)
        .args([
            "backup",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
            "--dest-dir",
            bak_empty.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--durable-security-catalog",
            "--owner-user",
            "owner",
            "--owner-password-file",
            owner_pw_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out_empty.status.success(),
        "cli backup empty failed: {}",
        String::from_utf8_lossy(&out_empty.stderr)
    );
    let stdout_empty = String::from_utf8_lossy(&out_empty.stdout);
    assert!(
        stdout_empty.contains("commit_seq=3, wal_seq=14, frames_copied=0"),
        "unexpected backup stdout: {stdout_empty}"
    );
    assert!(
        !stdout_empty.contains("(seq="),
        "ambiguous seq= label must be removed: {stdout_empty}"
    );

    {
        let eng = Engine::open(disk_cfg(data_dir.clone(), db_key.clone(), true))
            .await
            .unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        for _ in 0..2 {
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Default::default(),
                    varta_core::QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        for i in 4..=15 {
            owner
                .query_with_language(
                    &format!("INSERT INTO items (_id, tag, n) VALUES ('i{i:02}', 't{i:02}', {i});"),
                    Default::default(),
                    varta_core::QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        assert_eq!(eng.metrics().latest_wal_seq, 28);
        assert_eq!(eng.metrics().latest_commit_seq, 15);
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    let out_delta = Command::new(bin)
        .args([
            "backup",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            db_key_file.to_str().unwrap(),
            "--dest-dir",
            bak_delta.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--durable-security-catalog",
            "--owner-user",
            "owner",
            "--owner-password-file",
            owner_pw_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out_delta.status.success(),
        "cli backup delta failed: {}",
        String::from_utf8_lossy(&out_delta.stderr)
    );
    let stdout_delta = String::from_utf8_lossy(&out_delta.stdout);
    assert!(
        stdout_delta.contains("commit_seq=15, wal_seq=28, frames_copied=14"),
        "unexpected delta backup stdout: {stdout_delta}"
    );

    let out_rst = Command::new(bin)
        .args([
            "restore",
            "--backup-dir",
            bak_delta.to_str().unwrap(),
            "--backup-key-file",
            bak_key_file.to_str().unwrap(),
            "--target-dir",
            rst_dir.to_str().unwrap(),
            "--target-key-file",
            rst_key_file.to_str().unwrap(),
            "--to-commit-seq",
            "3",
        ])
        .output()
        .unwrap();
    assert!(
        out_rst.status.success(),
        "cli restore --to-commit-seq 3 failed: {}",
        String::from_utf8_lossy(&out_rst.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out_rst.stdout).contains("(commit_seq=3)"),
        "unexpected restore stdout: {}",
        String::from_utf8_lossy(&out_rst.stdout)
    );

    let reopened = Engine::open(disk_cfg(rst_dir.clone(), rst_key.clone(), true))
        .await
        .unwrap();
    let owner = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw,
        })
        .await
        .unwrap();
    let (_out, pos) = owner
        .query_positional_with_sql_dialect(
            "SELECT _id FROM items ORDER BY _id;",
            Default::default(),
            varta_core::SqlDialect::Postgres,
        )
        .await
        .unwrap();
    assert_eq!(pos.expect("positional rows").rows.len(), 3);
    drop(owner);
    reopened.shutdown_and_wait().await;

    let _ = fs::remove_dir_all(&root);
}
