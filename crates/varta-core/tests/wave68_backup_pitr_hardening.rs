//! Wave 68 Q5 — Surgical backup/PITR hardening regressions:
//! 1. Legacy v1 `manifest.checkpoint_file` path-traversal rejection (plus valid v1 restore).
//! 2. Torn `manifest.vdb` (0, 3, 5, len/2 bytes) on v1/v2 encrypted/unencrypted backups & live DBs.
//! 3. Missing `manifest.vdb` with orphan WAL / checkpoint / security-catalog artifacts fails closed.
//! 4. Real OS `SIGKILL` mid-`restore_pitr` (`#[cfg(unix)]`) fails closed without silently admitting
//!    corrupted or unsecured state (no blind pre-kill sleep).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_core::{
    restore_backup, restore_pitr, DurabilityMode, Engine, EngineConfig, QueryLanguage,
    SECURITY_CATALOG_FILE, SECURITY_CATALOG_INIT_MARKER,
};
use varta_query::{Params, QueryOutput};
use varta_security::{AeadCipher, Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::format::{
    encode_frame, FORMAT_VERSION, MAGIC_CHECKPOINT, MAGIC_MANIFEST, MAGIC_WAL,
};
use varta_storage::{
    write_backup_manifest_v2, BackupManifestV2, CheckpointState, ChunkedBackupWriter, DiskConfig,
    Manifest, StorageOp, WalEntry, BACKUP_FORMAT_CHUNKED_V2, MIN_BACKUP_CHUNK_BYTES,
};
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w68_pitr_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn enc_cfg(dir: PathBuf, key: EncryptionKey, durable_sec: bool) -> EngineConfig {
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

fn plain_cfg(dir: PathBuf) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: None,
                allow_unencrypted: true,
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: false,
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

fn write_v1_backup(
    bak_dir: &Path,
    ckpt_file_field: Option<&str>,
    payload_rel_path: Option<&Path>,
    cipher: Option<&AeadCipher>,
    seq: u64,
) {
    fs::create_dir_all(bak_dir).unwrap();
    let state_frame = encode_frame(
        MAGIC_CHECKPOINT,
        seq,
        &serde_json::to_vec(&empty_checkpoint_state(seq)).unwrap(),
        16 * 1024 * 1024,
        cipher,
    )
    .unwrap();
    if let Some(rel) = payload_rel_path {
        let dest = bak_dir.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(dest, &state_frame).unwrap();
    }
    let manifest = Manifest {
        format_version: FORMAT_VERSION,
        encrypted: cipher.is_some(),
        checkpoint_seq: seq,
        checkpoint_file: ckpt_file_field.map(str::to_string),
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 0,
        checkpoint_chunked: false,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    let m_frame = encode_frame(
        MAGIC_MANIFEST,
        seq,
        &serde_json::to_vec(&manifest).unwrap(),
        16 * 1024 * 1024,
        cipher,
    )
    .unwrap();
    fs::write(bak_dir.join("manifest.vdb"), m_frame).unwrap();
}

#[tokio::test]
async fn w68_legacy_v1_checkpoint_file_path_traversal_rejected_and_valid_restores() {
    let root = temp_dir("v1_traversal");
    let bak_key = EncryptionKey::generate();
    let target_key = EncryptionKey::generate();
    let bak_cipher = AeadCipher::new(&bak_key);

    // Plant valid encrypted checkpoint payloads at ../escape.vdb and sub/file.vdb so that
    // rejection proves the validator blocked traversal rather than hitting ENOENT.
    let escape_path = root.join("escape.vdb");
    let valid_ckpt_frame = encode_frame(
        MAGIC_CHECKPOINT,
        7,
        &serde_json::to_vec(&empty_checkpoint_state(7)).unwrap(),
        16 * 1024 * 1024,
        Some(&bak_cipher),
    )
    .unwrap();
    fs::write(&escape_path, &valid_ckpt_frame).unwrap();

    let abs_escape = escape_path.to_string_lossy().into_owned();
    let bad_names: Vec<(&str, &str)> = vec![
        ("parent_escape", "../escape.vdb"),
        ("abs_path", abs_escape.as_str()),
        ("subdir_slash", "sub/file.vdb"),
        ("backslash", "sub\\file.vdb"),
        ("nul_byte", "bad\0name.vdb"),
        ("empty", ""),
        ("dotdot", ".."),
        ("dot", "."),
    ];

    for (label, bad_name) in bad_names {
        let bak_dir = root.join(format!("bak_bad_{label}"));
        write_v1_backup(
            &bak_dir,
            Some(bad_name),
            Some(Path::new("sub/file.vdb")),
            Some(&bak_cipher),
            7,
        );
        let dst_full = root.join(format!("dst_full_{label}"));
        let err = restore_backup(
            &bak_dir,
            &dst_full,
            Some(&bak_key),
            Some(&target_key),
            false,
        )
        .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::Corruption,
            "case '{label}' ({bad_name:?}) must fail with Corruption, got {err:?}"
        );
        assert!(
            !dst_full.exists(),
            "case '{label}' must not create target_dir on rejection"
        );

        let dst_pitr = root.join(format!("dst_pitr_{label}"));
        let err_pitr = restore_pitr(
            &bak_dir,
            &dst_pitr,
            Some(&bak_key),
            Some(&target_key),
            Some(7),
            false,
        )
        .unwrap_err();
        assert_eq!(err_pitr.code, ErrorCode::Corruption);
        assert!(!dst_pitr.exists());
    }

    // Also verify unencrypted v1 backup rejects traversal fail-closed.
    let plain_escape = root.join("plain_escape.vdb");
    let plain_ckpt = encode_frame(
        MAGIC_CHECKPOINT,
        7,
        &serde_json::to_vec(&empty_checkpoint_state(7)).unwrap(),
        16 * 1024 * 1024,
        None,
    )
    .unwrap();
    fs::write(&plain_escape, &plain_ckpt).unwrap();
    let bak_plain_bad = root.join("bak_plain_bad");
    write_v1_backup(&bak_plain_bad, Some("../plain_escape.vdb"), None, None, 7);
    let dst_plain_bad = root.join("dst_plain_bad");
    let err = restore_backup(&bak_plain_bad, &dst_plain_bad, None, None, true).unwrap_err();
    assert_eq!(err.code, ErrorCode::Corruption);
    assert!(!dst_plain_bad.exists());

    // Positive controls: explicit "backup.vdb" and None (default "backup.vdb") both restore.
    for (label, field) in [("explicit", Some("backup.vdb")), ("default_none", None)] {
        let bak_ok = root.join(format!("bak_ok_{label}"));
        write_v1_backup(
            &bak_ok,
            field,
            Some(Path::new("backup.vdb")),
            Some(&bak_cipher),
            7,
        );
        let dst_ok = root.join(format!("dst_ok_{label}"));
        assert_eq!(
            restore_backup(&bak_ok, &dst_ok, Some(&bak_key), Some(&target_key), false).unwrap(),
            7
        );
        let eng = Engine::open(enc_cfg(dst_ok, target_key.clone(), false))
            .await
            .unwrap();
        eng.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w68_torn_manifest_restore_and_open_fail_closed_zero_partial_promotion() {
    let root = temp_dir("torn_manifest");
    let key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let pass = SecretString::new("Wave68TornMan#2026!");

    // Build encrypted live DB (checkpointed -> v2 manifest) + encrypted v2 backup.
    let src_enc = root.join("src_enc");
    let bak_enc_v2 = root.join("bak_enc_v2");
    {
        let eng = Engine::open(enc_cfg(src_enc.clone(), key.clone(), true))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", &pass).unwrap();
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        sess.query_with_language(
            "CREATE TABLE t (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for i in 1..=5 {
            sess.query_with_language(
                &format!("INSERT INTO t (_id, v) VALUES ('r_{i}', {i});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        let _ = sess.checkpoint().await.unwrap();
        let _ = sess
            .backup_chunked(&bak_enc_v2, Some(bak_key.clone()), false, 4096)
            .await
            .unwrap();
        drop(sess);
        eng.shutdown_and_wait().await;
    }

    // Build unencrypted live DB (checkpointed -> v2 manifest) + unencrypted v2 backup.
    let src_plain = root.join("src_plain");
    let bak_plain_v2 = root.join("bak_plain_v2");
    {
        let eng = Engine::open(plain_cfg(src_plain.clone())).await.unwrap();
        eng.bootstrap_owner("owner", &pass).unwrap();
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        sess.query_with_language(
            "CREATE TABLE t (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for i in 1..=5 {
            sess.query_with_language(
                &format!("INSERT INTO t (_id, v) VALUES ('r_{i}', {i});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        let _ = sess.checkpoint().await.unwrap();
        let _ = sess
            .backup_chunked(&bak_plain_v2, None, true, 4096)
            .await
            .unwrap();
        drop(sess);
        eng.shutdown_and_wait().await;
    }

    // Also build encrypted and unencrypted v1 backups.
    let bak_enc_v1 = root.join("bak_enc_v1");
    let bak_cipher = AeadCipher::new(&bak_key);
    write_v1_backup(
        &bak_enc_v1,
        Some("backup.vdb"),
        Some(Path::new("backup.vdb")),
        Some(&bak_cipher),
        3,
    );
    let bak_plain_v1 = root.join("bak_plain_v1");
    write_v1_backup(
        &bak_plain_v1,
        Some("backup.vdb"),
        Some(Path::new("backup.vdb")),
        None,
        3,
    );

    // Torn backup manifests must fail closed on restore_backup and restore_pitr with zero dir created.
    let cases = [
        ("enc_v2", bak_enc_v2, true),
        ("plain_v2", bak_plain_v2, false),
        ("enc_v1", bak_enc_v1, true),
        ("plain_v1", bak_plain_v1, false),
    ];
    for (label, src_bak, encrypted) in cases {
        let orig_len = fs::metadata(src_bak.join("manifest.vdb")).unwrap().len();
        for cut in [0u64, 3, 5, orig_len / 2] {
            let torn_bak = root.join(format!("torn_{label}_{cut}"));
            clone_dir(&src_bak, &torn_bak);
            let f = OpenOptions::new()
                .write(true)
                .open(torn_bak.join("manifest.vdb"))
                .unwrap();
            f.set_len(cut).unwrap();
            drop(f);

            let dst_full = root.join(format!("rst_full_{label}_{cut}"));
            let err = if encrypted {
                restore_backup(&torn_bak, &dst_full, Some(&bak_key), Some(&key), false)
            } else {
                restore_backup(&torn_bak, &dst_full, None, None, true)
            }
            .unwrap_err();
            assert_eq!(
                err.code,
                ErrorCode::Corruption,
                "torn {label} cut={cut} must fail with Corruption"
            );
            assert!(
                !dst_full.exists(),
                "torn {label} cut={cut} must leave zero target dir"
            );

            let dst_pitr = root.join(format!("rst_pitr_{label}_{cut}"));
            let err_pitr = if encrypted {
                restore_pitr(
                    &torn_bak,
                    &dst_pitr,
                    Some(&bak_key),
                    Some(&key),
                    Some(2),
                    false,
                )
            } else {
                restore_pitr(&torn_bak, &dst_pitr, None, None, Some(2), true)
            }
            .unwrap_err();
            assert_eq!(err_pitr.code, ErrorCode::Corruption);
            assert!(!dst_pitr.exists());
        }
    }

    // Torn live manifests (encrypted & unencrypted) must fail closed on Engine::open without
    // resetting/overwriting manifest.vdb.
    for (label, src_dir, encrypted) in [("enc", src_enc, true), ("plain", src_plain, false)] {
        let torn_live = root.join(format!("live_torn_{label}"));
        clone_dir(&src_dir, &torn_live);
        let m_path = torn_live.join("manifest.vdb");
        let orig_len = fs::metadata(&m_path).unwrap().len();
        let f = OpenOptions::new().write(true).open(&m_path).unwrap();
        f.set_len(orig_len / 2).unwrap();
        drop(f);
        let torn_bytes = fs::read(&m_path).unwrap();

        let err = if encrypted {
            Engine::open(enc_cfg(torn_live.clone(), key.clone(), true)).await
        } else {
            Engine::open(plain_cfg(torn_live.clone())).await
        }
        .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::Corruption,
            "torn live {label} manifest must fail with Corruption"
        );
        assert_eq!(
            fs::read(&m_path).unwrap(),
            torn_bytes,
            "torn live {label} manifest must not be silently overwritten"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w68_missing_manifest_with_orphan_wal_or_security_catalog_fails_closed() {
    let root = temp_dir("missing_manifest_orphans");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave68Orphan#2026!");

    let src = root.join("src");
    {
        let eng = Engine::open(enc_cfg(src.clone(), key.clone(), true))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", &pass).unwrap();
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        sess.query_with_language(
            "CREATE TABLE s (_id TEXT PRIMARY KEY, val TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO s (_id, val) VALUES ('k1', 'secret');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        drop(sess);
        eng.shutdown_and_wait().await;
    }

    // Subcase A: wal.log + security_catalog.vdb + marker, missing manifest.vdb.
    let sub_a = root.join("sub_a");
    clone_dir(&src, &sub_a);
    fs::remove_file(sub_a.join("manifest.vdb")).unwrap();
    let err_a = Engine::open(enc_cfg(sub_a.clone(), key.clone(), true))
        .await
        .unwrap_err();
    assert_eq!(err_a.code, ErrorCode::Corruption);
    assert!(!sub_a.join("manifest.vdb").exists());

    // Subcase B: wal.log ONLY (no manifest.vdb, no security_catalog.vdb, no marker) — exact
    // post-wal.log-rename crash window prior to this fix.
    let sub_b = root.join("sub_b");
    fs::create_dir_all(&sub_b).unwrap();
    fs::copy(src.join("wal.log"), sub_b.join("wal.log")).unwrap();
    let err_b = Engine::open(enc_cfg(sub_b.clone(), key.clone(), true))
        .await
        .unwrap_err();
    assert_eq!(err_b.code, ErrorCode::Corruption);
    assert!(!sub_b.join("manifest.vdb").exists());

    // Subcase C: orphan ckpt_1_g1.vdb only.
    let sub_c = root.join("sub_c");
    fs::create_dir_all(&sub_c).unwrap();
    fs::write(sub_c.join("ckpt_1_g1.vdb"), b"partial").unwrap();
    let err_c = Engine::open(enc_cfg(sub_c.clone(), key.clone(), true))
        .await
        .unwrap_err();
    assert_eq!(err_c.code, ErrorCode::Corruption);
    assert!(!sub_c.join("manifest.vdb").exists());

    // Subcase D: orphan .security_catalog.vdb.tmp.1234 only.
    let sub_d = root.join("sub_d");
    fs::create_dir_all(&sub_d).unwrap();
    fs::write(sub_d.join(".security_catalog.vdb.tmp.1234"), b"partial").unwrap();
    let err_d = Engine::open(enc_cfg(sub_d.clone(), key, true))
        .await
        .unwrap_err();
    assert_eq!(err_d.code, ErrorCode::Corruption);
    assert!(!sub_d.join("manifest.vdb").exists());

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
mod sigkill_mid_restore {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;
    use std::time::{Duration, Instant};

    const TEST_NAME: &str = "sigkill_mid_restore::w68_sigkill_mid_pitr_restore_fails_closed";
    const ENV_BAK: &str = "VARTA_W68_PITR_BAK";
    const ENV_DST: &str = "VARTA_W68_PITR_DST";
    const ENV_BKEY: &str = "VARTA_W68_PITR_BKEY";
    const ENV_TKEY: &str = "VARTA_W68_PITR_TKEY";
    const ENV_SEQ: &str = "VARTA_W68_PITR_SEQ";
    const TOTAL_WAL_FRAMES: u64 = 30_000;

    fn encode_key_hex(k: &EncryptionKey) -> String {
        k.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn decode_key_hex(hex: &str) -> EncryptionKey {
        assert_eq!(hex.len(), 64);
        let mut raw = [0u8; 32];
        for i in 0..32 {
            raw[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
        }
        EncryptionKey::from_bytes(raw)
    }

    async fn build_synthetic_backup(
        root: &Path,
        bak_dir: &Path,
        bak_key: &EncryptionKey,
        owner_pass: &SecretString,
    ) {
        fs::create_dir_all(bak_dir).unwrap();
        let bak_cipher = AeadCipher::new(bak_key);

        // Produce an authentic AEAD-sealed security_catalog.vdb with an owner + disabled user.
        let sec_seed = root.join("sec_seed");
        {
            let eng = Engine::open(enc_cfg(sec_seed.clone(), bak_key.clone(), true))
                .await
                .unwrap();
            eng.bootstrap_owner("owner", owner_pass).unwrap();
            let sess = eng
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: owner_pass.clone(),
                })
                .await
                .unwrap();
            let mut grants = BTreeMap::new();
            let mut perms = std::collections::BTreeSet::new();
            perms.insert(Permission::Read);
            grants.insert("ledger".to_string(), perms);
            sess.create_user("revoked_u", &SecretString::new("RevokedPass#2026!"), grants)
                .unwrap();
            sess.disable_user("revoked_u").unwrap();
            drop(sess);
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

        // Write minimal chunked checkpoint state at seq=1.
        let mut writer =
            ChunkedBackupWriter::new(bak_dir, MIN_BACKUP_CHUNK_BYTES, Some(&bak_cipher)).unwrap();
        let ckpt_bytes = serde_json::to_vec(&empty_checkpoint_state(1)).unwrap();
        writer.write_all(&ckpt_bytes).unwrap();
        let summary = writer.finish().unwrap();

        // Write a synthetic encrypted WAL archive with TOTAL_WAL_FRAMES contiguous valid frames.
        let wal_file = fs::File::create(bak_dir.join("wal_archive.log")).unwrap();
        let mut wal_buf = std::io::BufWriter::new(wal_file);
        let pad = "p".repeat(128);
        for seq in 1..=TOTAL_WAL_FRAMES {
            let op = if seq == 1 {
                StorageOp::CreateCollection {
                    name: "ledger".to_string(),
                    schema: None,
                }
            } else {
                StorageOp::PutRecord {
                    collection: "ledger".to_string(),
                    doc_canonical_json: format!(
                        "{{\"_id\":\"row_{seq}\",\"pad\":\"{pad}\",\"seq\":{seq}}}"
                    ),
                }
            };
            let entry = WalEntry {
                seq,
                txn_id: (seq as u128).to_be_bytes(),
                commit_seq: None,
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

    #[tokio::test]
    async fn w68_sigkill_mid_pitr_restore_fails_closed() {
        if let Some(bak_str) = std::env::var_os(ENV_BAK) {
            let dst = PathBuf::from(std::env::var_os(ENV_DST).unwrap());
            let bkey = decode_key_hex(&std::env::var(ENV_BKEY).unwrap());
            let tkey = decode_key_hex(&std::env::var(ENV_TKEY).unwrap());
            let seq: u64 = std::env::var(ENV_SEQ).unwrap().parse().unwrap();
            let _ = restore_pitr(
                PathBuf::from(bak_str),
                dst,
                Some(&bkey),
                Some(&tkey),
                Some(seq),
                false,
            );
            return;
        }

        let root = temp_dir("sigkill_restore");
        let bak_dir = root.join("bak_v2");
        let bak_key = EncryptionKey::generate();
        let target_key = EncryptionKey::generate();
        let owner_pass = SecretString::new("Wave68Sigkill#2026!");

        build_synthetic_backup(&root, &bak_dir, &bak_key, &owner_pass).await;

        // Positive control on the same synthetic backup (small target_seq=5): security catalog
        // is preserved and owner bootstrap takeover is blocked.
        let pos_dir = root.join("restored_pos");
        assert_eq!(
            restore_pitr(
                &bak_dir,
                &pos_dir,
                Some(&bak_key),
                Some(&target_key),
                Some(5),
                false
            )
            .unwrap(),
            5
        );
        {
            let eng = Engine::open(enc_cfg(pos_dir, target_key.clone(), true))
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
                    password: SecretString::new("RevokedPass#2026!"),
                })
                .await
                .is_err());
            let owner = eng
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: owner_pass,
                })
                .await
                .unwrap();
            let QueryOutput::Rows { chunks, .. } = owner
                .query_with_language(
                    "SELECT COUNT(*) AS cnt FROM ledger;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap()
            else {
                panic!("expected rows");
            };
            assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(4)));
            drop(owner);
            eng.shutdown_and_wait().await;
        }

        // Spawn child performing full 30k-frame PITR restore and kill it via SIGKILL as soon as
        // in-flight WAL restore files appear (no arbitrary pre-kill sleep).
        let target_dir = root.join("restored_killed");
        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(ENV_BAK, &bak_dir)
            .env(ENV_DST, &target_dir)
            .env(ENV_BKEY, encode_key_hex(&bak_key))
            .env(ENV_TKEY, encode_key_hex(&target_key))
            .env(ENV_SEQ, TOTAL_WAL_FRAMES.to_string())
            .spawn()
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(30);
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

        // Verify partial restore NEVER published manifest.vdb and DID persist the security
        // catalog & init marker prior to WAL streaming.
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

        // Attempting to open the killed partial restore dir MUST fail closed with Corruption
        // and must NOT synthesize manifest.vdb.
        let open_err = Engine::open(enc_cfg(target_dir.clone(), target_key.clone(), true))
            .await
            .unwrap_err();
        assert_eq!(
            open_err.code,
            ErrorCode::Corruption,
            "opening SIGKILL-interrupted restore dir must fail closed, got {open_err:?}"
        );
        assert!(
            !target_dir.join("manifest.vdb").exists(),
            "rejected Engine::open must not mint manifest.vdb"
        );

        // Re-running restore into the dirty partial directory must refuse overwrite.
        let retry_err = restore_pitr(
            &bak_dir,
            &target_dir,
            Some(&bak_key),
            Some(&target_key),
            Some(5),
            false,
        )
        .unwrap_err();
        assert_eq!(retry_err.code, ErrorCode::AlreadyExists);

        let _ = fs::remove_dir_all(&root);
    }
}
