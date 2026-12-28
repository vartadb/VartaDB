#![no_main]
#![forbid(unsafe_code)]

//! Wave 71 Track D — `FUZZ-MANPITR-01`
//! Covers:
//!   8. Legacy manifest path validation (`journal.rs` v1 `checkpoint_file` + v1/v2 `wal_file`
//!      single-component & symlink guards via `DiskJournal::open`)
//!   9. Backup/PITR security state recovery (missing/corrupt/undeclared catalog/marker,
//!      downgrade rejection, re-keying, orphan artifacts)

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use varta_core::{restore_pitr, SECURITY_CATALOG_FILE, SECURITY_CATALOG_INIT_MARKER};
use varta_security::{
    read_security_catalog_marker, AeadCipher, EncryptionKey, PersistedFieldMask, PersistedMaskRule,
    PersistedRowFieldPolicy, PersistedTenancyState, PersistedTenantQuota, SecretString,
    SecurityCatalogExtendedState, SecurityConfig, SecurityManager,
    SECURITY_CATALOG_V1_MARKER_BYTES, SECURITY_CATALOG_V2_MARKER_BYTES,
};
use varta_storage::format::{
    encode_frame, encode_frame_with_version, FORMAT_VERSION, FORMAT_VERSION_V2, MAGIC_CHECKPOINT,
    MAGIC_MANIFEST,
};
use varta_storage::{
    live_ckpt_index_name, write_backup_manifest_v2, BackupManifestV2, CheckpointState,
    ChunkedBackupWriter, DiskConfig, DiskJournal, Manifest, BACKUP_FORMAT_CHUNKED_V2,
    MIN_BACKUP_CHUNK_BYTES,
};
use varta_types::ErrorCode;

const MAX_INPUT_BYTES: usize = 65_536;
const SYNTHETIC_KEY_A: [u8; 32] = [0x61u8; 32];
const SYNTHETIC_KEY_B: [u8; 32] = [0x62u8; 32];

static NEXT_ID: AtomicU64 = AtomicU64::new(0);
static BASE_SEC_BYTES: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Option<Self> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("vfz_manpitr_{tag}_{}_{id}", std::process::id()));
        if fs::create_dir(&path).is_err() {
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).ok()?;
        }
        Some(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn baseline_catalog_bytes() -> &'static (Vec<u8>, Vec<u8>) {
    BASE_SEC_BYTES.get_or_init(|| {
        let root = TempDir::new("init").expect("init tempdir");
        let key_a = EncryptionKey::from_bytes(SYNTHETIC_KEY_A);
        let mgr = SecurityManager::new(SecurityConfig::default());
        let pw = SecretString::new("synthetic-test-only-12345");
        let _ = mgr
            .bootstrap_owner("fuzz_owner", &pw)
            .expect("bootstrap owner");
        let ext = SecurityCatalogExtendedState {
            tenancy: PersistedTenancyState {
                tenant_by_user: BTreeMap::from([("fuzz_owner".to_string(), "t1".to_string())]),
                roles_by_user: BTreeMap::new(),
                collection_tenants: BTreeMap::new(),
            },
            row_policies: BTreeMap::from([(
                "items".to_string(),
                PersistedRowFieldPolicy {
                    owner_field: Some("owner".to_string()),
                    row_exempt_roles: BTreeSet::from(["admin".to_string()]),
                    field_masks: BTreeMap::from([(
                        "note".to_string(),
                        PersistedFieldMask {
                            exempt_roles: BTreeSet::new(),
                            rule: PersistedMaskRule::Nullify,
                        },
                    )]),
                },
            )]),
            oidc: None,
            tenant_quotas: BTreeMap::from([(
                "t1".to_string(),
                PersistedTenantQuota {
                    max_collections: 8,
                    max_storage_bytes: 65_536,
                    max_concurrent_queries: 4,
                },
            )]),
        };
        let v1_path = root.path().join("v1.vdb");
        let v2_path = root.path().join("v2.vdb");
        mgr.save_encrypted_catalog(&v1_path, &key_a, 1)
            .expect("save v1");
        mgr.save_encrypted_catalog_v2(&v2_path, &key_a, 2, &ext)
            .expect("save v2");
        (
            fs::read(&v1_path).expect("read v1"),
            fs::read(&v2_path).expect("read v2"),
        )
    })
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

fn has_invalid_single_component(name: &str) -> bool {
    if name.is_empty() || name.contains('\0') || name.contains('/') || name.contains('\\') {
        return true;
    }
    let mut comps = Path::new(name).components();
    !matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

fn take_name(data: &[u8], fallback: &str) -> String {
    if data.is_empty() {
        return fallback.to_string();
    }
    String::from_utf8_lossy(&data[..data.len().min(128)]).into_owned()
}

fn fuzz_manifest_path_guards(payload: &[u8], key_a: &EncryptionKey) {
    let Some(root) = TempDir::new("jpath") else {
        return;
    };
    // Nest db two levels deep so even a hypothetical single `../` cannot escape TempDir.
    let sentinel_dir = root.path().join("nested");
    let db_dir = sentinel_dir.join("db");
    if fs::create_dir_all(&db_dir).is_err() {
        return;
    }
    let sentinel_file = sentinel_dir.join("escape_sentinel.vdb");
    let _ = fs::write(&sentinel_file, b"SENTINEL_UNTOUCHED");

    let flags = payload.first().copied().unwrap_or(0);
    let is_v2 = (flags & 1) != 0;
    let encrypted = (flags & 2) != 0;
    let use_ckpt_symlink = (flags & 4) != 0;
    let use_wal_symlink = (flags & 8) != 0;
    let force_bad_v2_gen = (flags & 16) != 0;
    let split_idx = payload.get(1).copied().unwrap_or(0) as usize;
    let body = payload.get(2..).unwrap_or(&[]);
    let cut = split_idx.min(body.len());

    let ckpt_name = if use_ckpt_symlink {
        "sym_ckpt.vdb".to_string()
    } else if (flags & 32) != 0 {
        take_name(&body[..cut], "ckpt_1.vdb")
    } else if is_v2 {
        live_ckpt_index_name(1, 1)
    } else {
        take_name(&body[..cut], "ckpt_1.vdb")
    };

    let wal_name = if use_wal_symlink {
        "sym_wal.log".to_string()
    } else {
        take_name(&body[cut..], "wal.log")
    };

    #[cfg(unix)]
    {
        if use_ckpt_symlink {
            let _ = std::os::unix::fs::symlink(&sentinel_file, db_dir.join("sym_ckpt.vdb"));
        }
        if use_wal_symlink {
            let _ = std::os::unix::fs::symlink(&sentinel_file, db_dir.join("sym_wal.log"));
        }
    }

    let manifest = if is_v2 {
        Manifest {
            format_version: FORMAT_VERSION_V2,
            encrypted,
            checkpoint_seq: 1,
            checkpoint_file: Some(ckpt_name.clone()),
            wal_file: wal_name.clone(),
            checkpoint_generation: if force_bad_v2_gen { 0 } else { 1 },
            checkpoint_chunked: !force_bad_v2_gen,
            security_catalog_version: None,
            security_catalog_generation: None,
        }
    } else {
        Manifest {
            format_version: FORMAT_VERSION,
            encrypted,
            checkpoint_seq: 1,
            checkpoint_file: if (flags & 64) != 0 {
                None
            } else {
                Some(ckpt_name.clone())
            },
            wal_file: wal_name.clone(),
            checkpoint_generation: if force_bad_v2_gen { 1 } else { 0 },
            checkpoint_chunked: force_bad_v2_gen,
            security_catalog_version: None,
            security_catalog_generation: None,
        }
    };

    let cipher = AeadCipher::new(key_a);
    let cipher_opt = if encrypted { Some(&cipher) } else { None };
    let Ok(m_payload) = serde_json::to_vec(&manifest) else {
        return;
    };
    let ver = if is_v2 {
        FORMAT_VERSION_V2
    } else {
        FORMAT_VERSION
    };
    let Ok(m_frame) = encode_frame_with_version(
        MAGIC_MANIFEST,
        ver,
        manifest.checkpoint_seq,
        &m_payload,
        DiskConfig::default().max_frame_bytes,
        cipher_opt,
    ) else {
        return;
    };
    if fs::write(db_dir.join("manifest.vdb"), &m_frame).is_err() {
        return;
    }

    let cfg = DiskConfig {
        encryption_key: if encrypted {
            Some(key_a.clone())
        } else {
            None
        },
        allow_unencrypted: !encrypted,
        ..DiskConfig::default()
    };

    let res = DiskJournal::open(&db_dir, &cfg);

    let bad_wal = has_invalid_single_component(&wal_name);
    let bad_ckpt = manifest
        .checkpoint_file
        .as_deref()
        .is_some_and(has_invalid_single_component);
    let bad_v2_idx = is_v2
        && manifest.checkpoint_file.as_deref() != Some(live_ckpt_index_name(1, 1).as_str());
    #[cfg(unix)]
    let symlink_hit = use_wal_symlink || (use_ckpt_symlink && manifest.checkpoint_file.is_some());
    #[cfg(not(unix))]
    let symlink_hit = false;

    if bad_wal || bad_ckpt || bad_v2_idx || force_bad_v2_gen || symlink_hit {
        assert!(
            res.is_err(),
            "DiskJournal::open accepted invalid manifest (v2={is_v2}, ckpt={ckpt_name:?}, wal={wal_name:?}, bad_gen={force_bad_v2_gen}, sym_c={use_ckpt_symlink}, sym_w={use_wal_symlink})"
        );
    }
    drop(res);

    // Ensure sentinel outside db_dir was never modified.
    let sentinel_after = fs::read(&sentinel_file).unwrap_or_default();
    assert_eq!(
        sentinel_after.as_slice(),
        b"SENTINEL_UNTOUCHED",
        "DiskJournal::open modified sentinel file outside data_dir!"
    );
    // Ensure no unexpected files escaped into nested/.
    if let Ok(entries) = fs::read_dir(&sentinel_dir) {
        for entry in entries.flatten() {
            let n = entry.file_name().to_string_lossy().into_owned();
            assert!(
                n == "db" || n == "escape_sentinel.vdb",
                "unexpected file '{n}' created outside data_dir!"
            );
        }
    }
}

fn fuzz_orphan_security_artifacts(payload: &[u8], key_a: &EncryptionKey) {
    let Some(root) = TempDir::new("orphan") else {
        return;
    };
    let sel = payload.first().copied().unwrap_or(0) % 5;
    let body = payload.get(1..).unwrap_or(&[]);
    let orphan_name = match sel {
        0 => SECURITY_CATALOG_FILE,
        1 => SECURITY_CATALOG_INIT_MARKER,
        2 => "security_catalog.init.tmp",
        3 => ".security_catalog.vdb.tmp.42.1",
        _ => "manifest.tmp",
    };
    let _ = fs::write(root.path().join(orphan_name), body);

    let cfg = DiskConfig {
        encryption_key: Some(key_a.clone()),
        allow_unencrypted: false,
        ..DiskConfig::default()
    };
    let err = DiskJournal::open(root.path(), &cfg)
        .expect_err("DiskJournal::open failed open with orphan security artifact");
    assert_eq!(err.code, ErrorCode::Corruption);
}

fn fuzz_pitr_security_recovery(payload: &[u8], key_a: &EncryptionKey, key_b: &EncryptionKey) {
    let Some(root) = TempDir::new("pitr") else {
        return;
    };
    let backup_dir = root.path().join("bak");
    if fs::create_dir(&backup_dir).is_err() {
        return;
    }
    let sentinel = root.path().join("outside_cat.vdb");
    let (v1_bytes, v2_bytes) = baseline_catalog_bytes();
    let _ = fs::write(&sentinel, v2_bytes);

    let b0 = payload.first().copied().unwrap_or(0);
    let b1 = payload.get(1).copied().unwrap_or(0);
    let b2 = payload.get(2).copied().unwrap_or(0);
    let body = payload.get(3..).unwrap_or(&[]);

    let is_v2 = (b0 & 1) != 0;
    let manifest_declares_cat = (b0 & 2) != 0;
    let cat_state = (b0 >> 2) % 8;
    let marker_state = b1 % 7;
    let key_mode = b2 % 4;
    let use_target_seq = (b2 & 0x10) != 0;

    let backup_encrypted = key_mode != 3;
    let bk_cipher = AeadCipher::new(key_a);
    let bak_cipher_opt = if backup_encrypted {
        Some(&bk_cipher)
    } else {
        None
    };

    let state = empty_checkpoint_state(1);
    let Ok(state_bytes) = serde_json::to_vec(&state) else {
        return;
    };
    let max_frame = DiskConfig::default().max_frame_bytes;

    if is_v2 {
        let Ok(mut writer) =
            ChunkedBackupWriter::new(&backup_dir, MIN_BACKUP_CHUNK_BYTES, bak_cipher_opt)
        else {
            return;
        };
        if writer.write_all(&state_bytes).is_err() {
            return;
        }
        let Ok(summary) = writer.finish() else {
            return;
        };
        let manifest = BackupManifestV2 {
            format_version: BACKUP_FORMAT_CHUNKED_V2,
            encrypted: backup_encrypted,
            checkpoint_seq: state.seq,
            chunk_size_bytes: MIN_BACKUP_CHUNK_BYTES,
            total_payload_bytes: summary.total_payload_bytes,
            chunk_chain_sha256: summary.chunk_chain_sha256,
            chunks: summary.chunks,
            wal_archive_file: None,
            has_security_catalog: manifest_declares_cat,
            wal_archive_first_seq: None,
            wal_archive_last_seq: None,
            checkpoint_generation: None,
            checkpoint_commit_seq: None,
        };
        if write_backup_manifest_v2(&backup_dir, &manifest, bak_cipher_opt).is_err() {
            return;
        }
    } else {
        let Ok(ckpt_frame) =
            encode_frame(MAGIC_CHECKPOINT, state.seq, &state_bytes, max_frame, bak_cipher_opt)
        else {
            return;
        };
        if fs::write(backup_dir.join("backup.vdb"), &ckpt_frame).is_err() {
            return;
        }
        let m = Manifest {
            format_version: FORMAT_VERSION,
            encrypted: backup_encrypted,
            checkpoint_seq: state.seq,
            checkpoint_file: Some("backup.vdb".to_string()),
            wal_file: "wal.log".to_string(),
            checkpoint_generation: 0,
            checkpoint_chunked: false,
            security_catalog_version: None,
            security_catalog_generation: None,
        };
        let Ok(mp) = serde_json::to_vec(&m) else {
            return;
        };
        let Ok(mf) = encode_frame(MAGIC_MANIFEST, state.seq, &mp, max_frame, bak_cipher_opt) else {
            return;
        };
        if fs::write(backup_dir.join("manifest.vdb"), &mf).is_err() {
            return;
        }
    }

    // Populate security_catalog.vdb according to cat_state.
    let cat_path = backup_dir.join(SECURITY_CATALOG_FILE);
    let mut cat_present = true;
    let mut cat_is_valid_v1 = false;
    let mut cat_is_valid_v2 = false;
    let mut cat_must_fail = false;
    match cat_state {
        0 => cat_present = false,
        1 => {
            let _ = fs::write(&cat_path, v1_bytes);
            cat_is_valid_v1 = true;
        }
        2 => {
            let _ = fs::write(&cat_path, v2_bytes);
            cat_is_valid_v2 = true;
        }
        3 => {
            // Raw fuzz bytes.
            let _ = fs::write(&cat_path, body);
            cat_must_fail = true;
        }
        4 => {
            // Truncated v2 catalog.
            let cut = body.first().copied().unwrap_or(16) as usize % v2_bytes.len().max(1);
            let _ = fs::write(&cat_path, &v2_bytes[..cut]);
            cat_must_fail = true;
        }
        5 => {
            // Bit-flipped v2 catalog.
            let mut flipped = v2_bytes.clone();
            let idx = (body.first().copied().unwrap_or(15) as usize) % flipped.len();
            flipped[idx] ^= 0x01;
            let _ = fs::write(&cat_path, &flipped);
            cat_must_fail = true;
        }
        6 => {
            // Directory instead of regular file.
            let _ = fs::create_dir(&cat_path);
            cat_must_fail = true;
        }
        _ => {
            // Symlink inside temp root.
            #[cfg(unix)]
            {
                let _ = std::os::unix::fs::symlink(&sentinel, &cat_path);
                cat_must_fail = true;
            }
            #[cfg(not(unix))]
            {
                cat_present = false;
            }
        }
    }

    // Populate security_catalog.initialized according to marker_state.
    let mrk_path = backup_dir.join(SECURITY_CATALOG_INIT_MARKER);
    let mut mrk_present = true;
    let mut mrk_is_v2 = false;
    let mut mrk_must_fail = false;
    match marker_state {
        0 => mrk_present = false,
        1 => {
            let _ = fs::write(&mrk_path, SECURITY_CATALOG_V1_MARKER_BYTES);
        }
        2 => {
            let _ = fs::write(&mrk_path, SECURITY_CATALOG_V2_MARKER_BYTES);
            mrk_is_v2 = true;
        }
        3 => {
            let _ = fs::write(&mrk_path, body);
            let t = body.trim_ascii();
            if body.len() > 1024
                || (t != SECURITY_CATALOG_V1_MARKER_BYTES.trim_ascii()
                    && t != SECURITY_CATALOG_V2_MARKER_BYTES.trim_ascii())
            {
                mrk_must_fail = true;
            } else if t == SECURITY_CATALOG_V2_MARKER_BYTES.trim_ascii() {
                mrk_is_v2 = true;
            }
        }
        4 => {
            let mut oversized = vec![b' '; 1025];
            oversized[..SECURITY_CATALOG_V2_MARKER_BYTES.len()]
                .copy_from_slice(SECURITY_CATALOG_V2_MARKER_BYTES);
            let _ = fs::write(&mrk_path, oversized);
            mrk_must_fail = true;
        }
        5 => {
            let _ = fs::create_dir(&mrk_path);
            mrk_must_fail = true;
        }
        _ => {
            #[cfg(unix)]
            {
                let real_m = root.path().join("real_marker");
                let _ = fs::write(&real_m, SECURITY_CATALOG_V2_MARKER_BYTES);
                let _ = std::os::unix::fs::symlink(&real_m, &mrk_path);
                mrk_must_fail = true;
            }
            #[cfg(not(unix))]
            {
                mrk_present = false;
            }
        }
    }

    let (bk, tk, allow_unenc) = match key_mode {
        0 => (Some(key_a), Some(key_a), false),
        1 => (Some(key_a), Some(key_b), false), // re-key on restore
        2 => (Some(key_b), Some(key_b), false), // wrong backup key
        _ => (None, None, true),                // unencrypted restore attempt
    };
    let target_seq = if use_target_seq {
        Some(if (b2 & 0x20) != 0 { 1 } else { 99 })
    } else {
        None
    };

    let target_dir = root.path().join("dst");
    let res = restore_pitr(&backup_dir, &target_dir, bk, tk, target_seq, allow_unenc);

    let must_fail = (is_v2 && manifest_declares_cat && !cat_present)
        || (mrk_present && !cat_present)
        || (is_v2 && !manifest_declares_cat && cat_present)
        || (cat_present && (cat_must_fail || bk.is_none() || tk.is_none()))
        || (cat_present && mrk_must_fail)
        || (cat_present && mrk_is_v2 && cat_is_valid_v1)
        || (key_mode == 2) // wrong backup key for encrypted backup
        || (target_seq.is_some_and(|s| s != state.seq));

    if must_fail {
        assert!(
            res.is_err(),
            "restore_pitr failed open (v2={is_v2}, decl={manifest_declares_cat}, cat={cat_state}, mrk={marker_state}, km={key_mode}, tseq={target_seq:?})"
        );
    }

    match res {
        Err(_) => {
            assert!(
                !target_dir.join("manifest.vdb").exists(),
                "failed restore_pitr leaked manifest.vdb"
            );
        }
        Ok(restored_seq) => {
            assert_eq!(restored_seq, state.seq);
            if cat_present {
                let dst_cat = target_dir.join(SECURITY_CATALOG_FILE);
                let dst_mrk = target_dir.join(SECURITY_CATALOG_INIT_MARKER);
                assert!(dst_cat.exists(), "restored db missing security_catalog.vdb");
                assert!(
                    dst_mrk.exists(),
                    "restored db missing security_catalog.initialized"
                );
                let expected_ver = if cat_is_valid_v2 { 2 } else { 1 };
                let dst_mrk_ver =
                    read_security_catalog_marker(&dst_mrk).expect("read restored marker");
                assert_eq!(dst_mrk_ver, expected_ver);
                let tk_val = tk.expect("target key present");
                let loaded = SecurityManager::load_encrypted_catalog_any(
                    SecurityConfig::default(),
                    &dst_cat,
                    tk_val,
                    dst_mrk_ver,
                )
                .expect("load restored catalog with target key");
                assert_eq!(loaded.format_version, expected_ver);
                if cat_is_valid_v1 {
                    assert_eq!(loaded.generation, 1);
                } else if cat_is_valid_v2 {
                    assert_eq!(loaded.generation, 2);
                }
                if key_mode == 1 {
                    // Re-keyed restore: old backup key MUST NOT decrypt restored catalog.
                    assert!(
                        SecurityManager::load_encrypted_catalog_any(
                            SecurityConfig::default(),
                            &dst_cat,
                            key_a,
                            1
                        )
                        .is_err(),
                        "re-keyed restore remained decryptable with old key"
                    );
                }
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > MAX_INPUT_BYTES {
        return;
    }
    let key_a = EncryptionKey::from_bytes(SYNTHETIC_KEY_A);
    let key_b = EncryptionKey::from_bytes(SYNTHETIC_KEY_B);
    let mode = data[0] % 3;
    let payload = &data[1..];
    match mode {
        0 => fuzz_manifest_path_guards(payload, &key_a),
        1 => fuzz_orphan_security_artifacts(payload, &key_a),
        _ => fuzz_pitr_security_recovery(payload, &key_a, &key_b),
    }
});
