//! Wave 65 Addendum-002 Section 1: Security-Preserving PITR Correctness & Fail-Closed Matrix.
//!
//! Verifies that targeted `restore_pitr(target_seq = Some(...))` and full `restore_backup`:
//! - restore and validate `security_catalog.vdb` + `security_catalog.initialized` BEFORE
//!   publishing `manifest.vdb`,
//! - block `bootstrap_owner` takeover on restored databases,
//! - preserve rotated passwords, disabled accounts, revoked grants, and RBAC collection-scoped
//!   tenant isolation (and exclude pre-backup bearer tokens),
//! - fail closed on missing/corrupt/wrong-key/undeclared security catalogs and path traversal,
//! - fail closed on missing WAL archives after checkpoints, unreachable `target_seq`, WAL
//!   sequence gaps, duplicates, torn trailing frames, and bit-flips without leaving partial dirs.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_core::{
    restore_backup, restore_pitr, DurabilityMode, Engine, EngineConfig, QueryLanguage,
    SECURITY_CATALOG_FILE, SECURITY_CATALOG_INIT_MARKER,
};
use varta_query::{Params, QueryOutput};
use varta_security::{AeadCipher, Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::format::{decode_frame, encode_frame, FrameRead, MAGIC_WAL};
use varta_storage::{
    peek_live_manifest_version, read_backup_manifest_v2, write_backup_manifest_v2, DiskConfig,
};
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w65_pitr_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&p).unwrap();
    p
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

fn read_wal_frames(path: &Path, cipher: &AeadCipher) -> Vec<(u64, Vec<u8>)> {
    let f = fs::File::open(path).unwrap();
    let mut reader = BufReader::new(f);
    let mut frames = Vec::new();
    while let FrameRead::Ok { seq, payload } =
        decode_frame(&mut reader, MAGIC_WAL, 64 * 1024 * 1024, Some(cipher)).unwrap()
    {
        frames.push((seq, payload));
    }
    frames
}

fn write_wal_frames(path: &Path, frames: &[(u64, Vec<u8>)], cipher: &AeadCipher) {
    let mut raw = Vec::new();
    for (seq, payload) in frames {
        raw.extend_from_slice(
            &encode_frame(MAGIC_WAL, *seq, payload, 64 * 1024 * 1024, Some(cipher)).unwrap(),
        );
    }
    fs::write(path, raw).unwrap();
}

async fn setup_security_and_data_backup(
    src_dir: &Path,
    bak_dir: &Path,
    src_key: &EncryptionKey,
    bak_key: &EncryptionKey,
    checkpoint_before_backup: bool,
    extra_writes_after_ckpt: usize,
) -> (
    u64,
    SecretString,
    SecretString,
    SecretString,
    SecretString,
    SecretString,
    SecretString,
    varta_security::AuthToken,
) {
    let owner_pw_v1 = SecretString::new("W65OwnerV1#2026!");
    let owner_pw_v2 = SecretString::new("W65OwnerV2#2026!");
    let tenant_a_pw = SecretString::new("W65TenantA#2026!");
    let tenant_b_pw = SecretString::new("W65TenantB#2026!");
    let disabled_pw = SecretString::new("W65Disabled#2026!");
    let revoked_pw = SecretString::new("W65Revoked#2026!");

    let engine = Engine::open(disk_cfg(src_dir.to_path_buf(), src_key.clone(), true))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &owner_pw_v1).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw_v1.clone(),
        })
        .await
        .unwrap();

    // Users before data mutations.
    owner
        .create_user(
            "tenant_a_user",
            &tenant_a_pw,
            BTreeMap::from([(
                "tenant_a_docs".to_string(),
                BTreeSet::from([Permission::Read, Permission::Write]),
            )]),
        )
        .unwrap();
    owner
        .create_user(
            "tenant_b_user",
            &tenant_b_pw,
            BTreeMap::from([(
                "tenant_b_docs".to_string(),
                BTreeSet::from([Permission::Read, Permission::Write]),
            )]),
        )
        .unwrap();
    owner
        .create_user(
            "disabled_user",
            &disabled_pw,
            BTreeMap::from([(
                "tenant_a_docs".to_string(),
                BTreeSet::from([Permission::Read]),
            )]),
        )
        .unwrap();
    let disabled_tok = engine
        .authenticate(Credentials {
            username: "disabled_user".to_string(),
            password: disabled_pw.clone(),
        })
        .await
        .unwrap()
        .token_clone();
    owner
        .create_user(
            "revoked_user",
            &revoked_pw,
            BTreeMap::from([(
                "tenant_a_docs".to_string(),
                BTreeSet::from([Permission::Read, Permission::Write]),
            )]),
        )
        .unwrap();

    // WAL 1: CREATE TABLE tenant_a_docs
    owner
        .query_with_language(
            "CREATE TABLE tenant_a_docs (_id TEXT PRIMARY KEY, v TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // WAL 2: CREATE TABLE tenant_b_docs
    owner
        .query_with_language(
            "CREATE TABLE tenant_b_docs (_id TEXT PRIMARY KEY, v TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // WAL 3: insert a1
    owner
        .query_with_language(
            "INSERT INTO tenant_a_docs (_id, v) VALUES ('a1', 'alpha_v1');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // WAL 4: insert b1 (target_seq = 4 stops right here!)
    owner
        .query_with_language(
            "INSERT INTO tenant_b_docs (_id, v) VALUES ('b1', 'tenant_b_secret');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // WAL 5: accidental insert a2 (must NOT exist at target_seq = 4)
    owner
        .query_with_language(
            "INSERT INTO tenant_a_docs (_id, v) VALUES ('a2', 'accidental_insert');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // WAL 6: accidental delete of a1 (a1 MUST still exist at target_seq = 4)
    owner
        .query_with_language(
            "DELETE FROM tenant_a_docs WHERE _id = 'a1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    if checkpoint_before_backup {
        let _ = owner.checkpoint().await.unwrap();
        for i in 0..extra_writes_after_ckpt {
            owner
                .query_with_language(
                    &format!(
                        "INSERT INTO tenant_a_docs (_id, v) VALUES ('post_{i}', 'after_ckpt');"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
    }

    // Security policy hardening after WAL mutations (before backup).
    // Revocations, disables, and password rotation MUST survive targeted PITR.
    owner
        .update_user_grants(
            "tenant_a_user",
            BTreeMap::from([(
                "tenant_a_docs".to_string(),
                BTreeSet::from([Permission::Read]),
            )]),
        )
        .unwrap();
    owner.disable_user("disabled_user").unwrap();
    owner
        .update_user_grants("revoked_user", BTreeMap::new())
        .unwrap();
    owner.rotate_password("owner", &owner_pw_v2).unwrap();
    drop(owner);

    let owner_v2 = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw_v2.clone(),
        })
        .await
        .unwrap();
    let bak_seq = owner_v2
        .backup(bak_dir, Some(bak_key.clone()), false)
        .await
        .unwrap();
    drop(owner_v2);
    engine.shutdown_and_wait().await;

    (
        bak_seq,
        owner_pw_v1,
        owner_pw_v2,
        tenant_a_pw,
        tenant_b_pw,
        disabled_pw,
        revoked_pw,
        disabled_tok,
    )
}

#[tokio::test]
async fn wave65_pitr_preserves_security_catalog_rbac_disabled_revoked_and_tenant_isolation() {
    let root = temp_dir("sec_preserve");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let rst_dir = root.join("rst");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();

    let (
        bak_seq,
        owner_pw_v1,
        owner_pw_v2,
        tenant_a_pw,
        tenant_b_pw,
        disabled_pw,
        revoked_pw,
        disabled_tok,
    ) = setup_security_and_data_backup(&src_dir, &bak_dir, &src_key, &bak_key, false, 0).await;

    let bak_manifest = read_backup_manifest_v2(&bak_dir, Some(&AeadCipher::new(&bak_key))).unwrap();
    assert!(bak_manifest.has_security_catalog);
    assert_eq!(
        bak_manifest.wal_archive_file.as_deref(),
        Some("wal_archive.log")
    );
    assert!(bak_dir.join(SECURITY_CATALOG_FILE).exists());

    // Targeted PITR to WAL seq 4 (after a1 & b1 inserts, before a2 insert & a1 delete).
    let rst_seq = restore_pitr(
        &bak_dir,
        &rst_dir,
        Some(&bak_key),
        Some(&rst_key),
        Some(4),
        false,
    )
    .unwrap();
    assert_eq!(rst_seq, 4);

    let has_sec_cat = rst_dir.join(SECURITY_CATALOG_FILE).exists();
    let has_sec_init = rst_dir.join(SECURITY_CATALOG_INIT_MARKER).exists();
    let manifest_ver = peek_live_manifest_version(&rst_dir.join("manifest.vdb")).unwrap();
    println!(
        "{{\"case\":\"pitr_target_4\",\"bak_seq\":{bak_seq},\"rst_seq\":{rst_seq},\"manifest_ver\":{manifest_ver},\"has_security_catalog_vdb\":{has_sec_cat},\"has_security_catalog_initialized\":{has_sec_init}}}"
    );

    assert!(
        has_sec_cat,
        "CRITICAL P0: security_catalog.vdb missing after restore_pitr(target_seq=Some(4))"
    );
    assert!(
        has_sec_init,
        "CRITICAL P0: security_catalog.initialized missing after restore_pitr(target_seq=Some(4))"
    );
    assert_eq!(manifest_ver, 1);

    // Wrong key MUST fail closed on reopen.
    assert_eq!(
        Engine::open(disk_cfg(rst_dir.clone(), wrong_key, false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );

    // Open restored DB with durable_security_catalog=false: existing catalog MUST still load!
    let restored = Engine::open(disk_cfg(rst_dir.clone(), rst_key.clone(), false))
        .await
        .unwrap();

    // Attacker / startup script MUST NOT be able to re-bootstrap owner!
    let takeover_res = restored.bootstrap_owner("attacker", &SecretString::new("Attacker#2026!"));
    assert!(
        matches!(&takeover_res, Err(e) if e.code == ErrorCode::AlreadyExists),
        "CRITICAL P0: bootstrap_owner hijack succeeded after restore_pitr(target_seq=Some(4)): {takeover_res:?}"
    );

    // Prior bearer tokens must remain invalid.
    assert!(restored.authenticate_token(disabled_tok).is_err());

    // Rotated old owner password MUST be rejected; new password MUST authenticate.
    assert!(restored
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw_v1,
        })
        .await
        .is_err());
    let owner = restored
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw_v2,
        })
        .await
        .unwrap();

    // Verify exact target_seq=4 recovery point.
    let a_rows = rows_of(
        owner
            .query_with_language(
                "SELECT _id, v FROM tenant_a_docs ORDER BY _id;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(a_rows.len(), 1);
    assert_eq!(a_rows[0].get("_id"), Some(&Value::String("a1".to_string())));
    assert_eq!(
        a_rows[0].get("v"),
        Some(&Value::String("alpha_v1".to_string()))
    );

    let b_rows = rows_of(
        owner
            .query_with_language(
                "SELECT _id, v FROM tenant_b_docs ORDER BY _id;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(b_rows.len(), 1);
    assert_eq!(b_rows[0].get("_id"), Some(&Value::String("b1".to_string())));

    // Disabled user stays disabled.
    assert!(restored
        .authenticate(Credentials {
            username: "disabled_user".to_string(),
            password: disabled_pw,
        })
        .await
        .is_err());

    // Revoked user cannot read or write either tenant collection.
    let revoked = restored
        .authenticate(Credentials {
            username: "revoked_user".to_string(),
            password: revoked_pw,
        })
        .await
        .unwrap();
    assert_eq!(
        revoked
            .query_with_language(
                "SELECT _id FROM tenant_a_docs;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert_eq!(
        revoked
            .query_with_language(
                "INSERT INTO tenant_a_docs (_id, v) VALUES ('bad', 'x');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // tenant_a_user retains Read on tenant_a_docs, revoked Write stays revoked,
    // and tenant_b_docs remains isolated (Forbidden).
    let ta = restored
        .authenticate(Credentials {
            username: "tenant_a_user".to_string(),
            password: tenant_a_pw,
        })
        .await
        .unwrap();
    let ta_rows = rows_of(
        ta.query_with_language(
            "SELECT _id FROM tenant_a_docs;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(ta_rows.len(), 1);
    assert_eq!(
        ta.query_with_language(
            "INSERT INTO tenant_a_docs (_id, v) VALUES ('a3', 'revoked');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::Forbidden
    );
    assert_eq!(
        ta.query_with_language(
            "SELECT _id FROM tenant_b_docs;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::Forbidden
    );

    // tenant_b_user can access tenant_b_docs and is denied tenant_a_docs.
    let tb = restored
        .authenticate(Credentials {
            username: "tenant_b_user".to_string(),
            password: tenant_b_pw,
        })
        .await
        .unwrap();
    assert_eq!(
        rows_of(
            tb.query_with_language(
                "SELECT _id FROM tenant_b_docs;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        )
        .len(),
        1
    );
    assert_eq!(
        tb.query_with_language(
            "SELECT _id FROM tenant_a_docs;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::Forbidden
    );

    drop(tb);
    drop(ta);
    drop(revoked);
    drop(owner);
    restored.shutdown_and_wait().await;
    drop(restored);

    // Removing security_catalog.vdb from restored dir MUST fail closed on reopen.
    fs::remove_file(rst_dir.join(SECURITY_CATALOG_FILE)).unwrap();
    assert_eq!(
        Engine::open(disk_cfg(rst_dir, rst_key, false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave65_pitr_missing_corrupt_wrong_key_and_undeclared_security_catalog_fail_closed() {
    let root = temp_dir("sec_fail_closed");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let other_dir = root.join("other");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();

    let _ = setup_security_and_data_backup(&src_dir, &bak_dir, &src_key, &bak_key, false, 0).await;

    // 1. Deleted security_catalog.vdb when manifest declares has_security_catalog=true
    //    must fail closed for BOTH targeted PITR AND full restore!
    let bak_missing = root.join("bak_missing_sec");
    clone_dir(&bak_dir, &bak_missing);
    fs::remove_file(bak_missing.join(SECURITY_CATALOG_FILE)).unwrap();
    let out_miss_pitr = root.join("out_miss_pitr");
    assert!(
        restore_pitr(
            &bak_missing,
            &out_miss_pitr,
            Some(&bak_key),
            Some(&rst_key),
            Some(4),
            false
        )
        .is_err(),
        "deleted security_catalog.vdb succeeded on restore_pitr(Some(4))"
    );
    assert!(!out_miss_pitr.exists());
    let out_miss_full = root.join("out_miss_full");
    assert!(
        restore_backup(
            &bak_missing,
            &out_miss_full,
            Some(&bak_key),
            Some(&rst_key),
            false
        )
        .is_err(),
        "deleted security_catalog.vdb succeeded on restore_backup(None)"
    );
    assert!(!out_miss_full.exists());

    // 2. Corrupted security_catalog.vdb fails closed BEFORE creating target_dir.
    let bak_corrupt = root.join("bak_corrupt_sec");
    clone_dir(&bak_dir, &bak_corrupt);
    let mut bytes = fs::read(bak_corrupt.join(SECURITY_CATALOG_FILE)).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xaa;
    fs::write(bak_corrupt.join(SECURITY_CATALOG_FILE), bytes).unwrap();
    let out_corrupt = root.join("out_corrupt_pitr");
    assert!(restore_pitr(
        &bak_corrupt,
        &out_corrupt,
        Some(&bak_key),
        Some(&rst_key),
        Some(4),
        false
    )
    .is_err());
    assert!(!out_corrupt.exists());

    // 3. Wrong-key security_catalog.vdb fails closed BEFORE creating target_dir.
    {
        let other = Engine::open(disk_cfg(other_dir.clone(), wrong_key.clone(), true))
            .await
            .unwrap();
        other
            .bootstrap_owner("rogue", &SecretString::new("RogueOwner#2026!"))
            .unwrap();
        other.shutdown_and_wait().await;
    }
    let bak_wrong_sec = root.join("bak_wrong_sec");
    clone_dir(&bak_dir, &bak_wrong_sec);
    fs::copy(
        other_dir.join(SECURITY_CATALOG_FILE),
        bak_wrong_sec.join(SECURITY_CATALOG_FILE),
    )
    .unwrap();
    let out_wrong_sec = root.join("out_wrong_sec");
    assert!(restore_pitr(
        &bak_wrong_sec,
        &out_wrong_sec,
        Some(&bak_key),
        Some(&rst_key),
        Some(4),
        false
    )
    .is_err());
    assert!(!out_wrong_sec.exists());

    // 4. security_catalog.initialized marker without security_catalog.vdb fails closed.
    let bak_marker_only = root.join("bak_marker_only");
    clone_dir(&bak_dir, &bak_marker_only);
    fs::remove_file(bak_marker_only.join(SECURITY_CATALOG_FILE)).unwrap();
    fs::write(
        bak_marker_only.join(SECURITY_CATALOG_INIT_MARKER),
        b"VDBSECC1_INITIALIZED\n",
    )
    .unwrap();
    let mut m_no_flag =
        read_backup_manifest_v2(&bak_marker_only, Some(&AeadCipher::new(&bak_key))).unwrap();
    m_no_flag.has_security_catalog = false;
    write_backup_manifest_v2(
        &bak_marker_only,
        &m_no_flag,
        Some(&AeadCipher::new(&bak_key)),
    )
    .unwrap();
    let out_marker = root.join("out_marker");
    assert!(restore_pitr(
        &bak_marker_only,
        &out_marker,
        Some(&bak_key),
        Some(&rst_key),
        Some(4),
        false
    )
    .is_err());
    assert!(!out_marker.exists());

    // 5. Undeclared injected security_catalog.vdb in a v2 backup (has_security_catalog=false).
    let bak_injected = root.join("bak_injected_sec");
    clone_dir(&bak_dir, &bak_injected);
    let mut m_inj =
        read_backup_manifest_v2(&bak_injected, Some(&AeadCipher::new(&bak_key))).unwrap();
    m_inj.has_security_catalog = false;
    write_backup_manifest_v2(&bak_injected, &m_inj, Some(&AeadCipher::new(&bak_key))).unwrap();
    let out_inj = root.join("out_injected");
    assert!(restore_pitr(
        &bak_injected,
        &out_inj,
        Some(&bak_key),
        Some(&rst_key),
        Some(4),
        false
    )
    .is_err());
    assert!(!out_inj.exists());

    // 6. Path traversal in manifest.wal_archive_file fails closed.
    let bak_trav = root.join("bak_traversal");
    clone_dir(&bak_dir, &bak_trav);
    let mut m_trav = read_backup_manifest_v2(&bak_trav, Some(&AeadCipher::new(&bak_key))).unwrap();
    m_trav.wal_archive_file = Some("../wal_archive.log".to_string());
    write_backup_manifest_v2(&bak_trav, &m_trav, Some(&AeadCipher::new(&bak_key))).unwrap();
    let out_trav = root.join("out_trav");
    assert!(restore_pitr(
        &bak_trav,
        &out_trav,
        Some(&bak_key),
        Some(&rst_key),
        Some(4),
        false
    )
    .is_err());
    assert!(!out_trav.exists());

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave65_pitr_wal_availability_after_checkpoint_and_gap_rejection() {
    let root = temp_dir("wal_gaps");
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let bak_cipher = AeadCipher::new(&bak_key);

    // Part A: Backup immediately after checkpoint -> wal_archive.log absent.
    let src_a = root.join("src_a");
    let bak_a = root.join("bak_a");
    let key_a = EncryptionKey::generate();
    let (bak_a_cs, _, owner_pw_v2, ..) =
        setup_security_and_data_backup(&src_a, &bak_a, &key_a, &bak_key, true, 0).await;
    let m_a = read_backup_manifest_v2(&bak_a, Some(&bak_cipher)).unwrap();
    assert!(
        m_a.wal_archive_file.is_none(),
        "expected wal_archive_file=None immediately after checkpoint"
    );
    assert_eq!(m_a.checkpoint_commit_seq, Some(bak_a_cs));
    assert!(m_a.checkpoint_seq > bak_a_cs);
    assert!(!bak_a.join("wal_archive.log").exists());

    // Pre-checkpoint target_seq=2 MUST fail closed (not silently restore checkpoint!).
    let out_a_early = root.join("out_a_early");
    assert!(
        restore_pitr(
            &bak_a,
            &out_a_early,
            Some(&bak_key),
            Some(&rst_key),
            Some(2),
            false
        )
        .is_err(),
        "restore_pitr(Some(2)) silently succeeded without WAL archive after checkpoint!"
    );
    assert!(!out_a_early.exists());

    // Future unreachable target_seq MUST fail closed.
    let out_a_future = root.join("out_a_future");
    assert!(restore_pitr(
        &bak_a,
        &out_a_future,
        Some(&bak_key),
        Some(&rst_key),
        Some(m_a.checkpoint_seq + 10),
        false
    )
    .is_err());
    assert!(!out_a_future.exists());

    // Exact checkpoint_seq (physical wal_seq) restore succeeds and preserves security_catalog.vdb.
    let out_a_exact = root.join("out_a_exact");
    let got_a = restore_pitr(
        &bak_a,
        &out_a_exact,
        Some(&bak_key),
        Some(&rst_key),
        Some(m_a.checkpoint_seq),
        false,
    )
    .unwrap();
    assert_eq!(got_a, m_a.checkpoint_seq);
    assert!(out_a_exact.join(SECURITY_CATALOG_FILE).exists());
    let eng_a = Engine::open(disk_cfg(out_a_exact, rst_key.clone(), false))
        .await
        .unwrap();
    assert_eq!(
        eng_a
            .bootstrap_owner("rogue", &SecretString::new("Rogue#2026!"))
            .unwrap_err()
            .code,
        ErrorCode::AlreadyExists
    );
    assert!(eng_a
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw_v2,
        })
        .await
        .is_ok());
    eng_a.shutdown_and_wait().await;

    // Part B: Checkpoint followed by 2 writes -> wal_archive.log starts at seq > 1.
    let src_b = root.join("src_b");
    let bak_b = root.join("bak_b");
    let key_b = EncryptionKey::generate();
    let (_, _, owner_pw_v2_b, ..) =
        setup_security_and_data_backup(&src_b, &bak_b, &key_b, &bak_key, true, 2).await;
    let tail_frames = read_wal_frames(&bak_b.join("wal_archive.log"), &bak_cipher);
    assert!(!tail_frames.is_empty());
    let first_tail_seq = tail_frames[0].0;
    assert!(
        first_tail_seq > 1,
        "expected post-checkpoint WAL tail to start > 1, got {first_tail_seq}"
    );

    // Pre-checkpoint target_seq=2 MUST fail closed (not return empty DB at seq=0!).
    let out_b_pre = root.join("out_b_pre");
    assert!(
        restore_pitr(
            &bak_b,
            &out_b_pre,
            Some(&bak_key),
            Some(&rst_key),
            Some(2),
            false
        )
        .is_err(),
        "pre-checkpoint PITR silently succeeded on post-checkpoint WAL tail!"
    );
    assert!(!out_b_pre.exists());

    // Post-checkpoint seq with authenticated checkpoint floor (`ADR-0040`) succeeds and restores
    // exact checkpointed base state + contiguous WAL delta `ckpt_seq+1..=first_tail_seq`,
    // while preserving `security_catalog.vdb`.
    let out_b_tail = root.join("out_b_tail");
    let got_b_tail = restore_pitr(
        &bak_b,
        &out_b_tail,
        Some(&bak_key),
        Some(&rst_key),
        Some(first_tail_seq),
        false,
    )
    .expect("post-checkpoint targeted PITR with authenticated floor must succeed");
    assert_eq!(got_b_tail, first_tail_seq);
    assert!(out_b_tail.join(SECURITY_CATALOG_FILE).exists());
    assert!(out_b_tail.join(SECURITY_CATALOG_INIT_MARKER).exists());
    assert_eq!(
        peek_live_manifest_version(&out_b_tail.join("manifest.vdb")).unwrap(),
        2
    );
    {
        let eng_b = Engine::open(disk_cfg(out_b_tail, rst_key.clone(), false))
            .await
            .unwrap();
        assert_eq!(
            eng_b
                .bootstrap_owner("rogue", &SecretString::new("Rogue#2026!"))
                .unwrap_err()
                .code,
            ErrorCode::AlreadyExists
        );
        let owner_b = eng_b
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw_v2_b.clone(),
            })
            .await
            .unwrap();
        let a_rows = match owner_b
            .query_with_language(
                "SELECT _id FROM tenant_a_docs ORDER BY _id;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap()
        {
            QueryOutput::Rows { chunks, .. } => chunks
                .into_iter()
                .flatten()
                .filter_map(|r| match r.get("_id") {
                    Some(Value::String(s)) => Some(s.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            other => panic!("expected Rows, got {other:?}"),
        };
        assert_eq!(a_rows, vec!["a2".to_string(), "post_0".to_string()]);
        drop(owner_b);
        eng_b.shutdown_and_wait().await;
    }

    // Legacy v2 manifest lacking `wal_archive_first_seq` must still fail closed on the tail.
    let bak_b_legacy = root.join("bak_b_legacy");
    clone_dir(&bak_b, &bak_b_legacy);
    let mut legacy_m = read_backup_manifest_v2(&bak_b_legacy, Some(&bak_cipher)).unwrap();
    legacy_m.wal_archive_first_seq = None;
    legacy_m.wal_archive_last_seq = None;
    legacy_m.checkpoint_generation = None;
    legacy_m.checkpoint_commit_seq = None;
    write_backup_manifest_v2(&bak_b_legacy, &legacy_m, Some(&bak_cipher)).unwrap();
    let out_b_leg = root.join("out_b_leg");
    assert!(
        restore_pitr(
            &bak_b_legacy,
            &out_b_leg,
            Some(&bak_key),
            Some(&rst_key),
            Some(first_tail_seq),
            false
        )
        .is_err(),
        "legacy manifest lacking floor metadata must fail closed on post-checkpoint WAL tail!"
    );
    assert!(!out_b_leg.exists());

    // Part C: Non-checkpointed backup with contiguous WAL 1..=6 -> gap / dup / short / torn / deleted.
    let src_c = root.join("src_c");
    let bak_c = root.join("bak_c");
    let key_c = EncryptionKey::generate();
    let _ = setup_security_and_data_backup(&src_c, &bak_c, &key_c, &bak_key, false, 0).await;
    let orig_frames = read_wal_frames(&bak_c.join("wal_archive.log"), &bak_cipher);
    assert_eq!(orig_frames.len(), 6);

    // C1: target_seq beyond archive fails closed (never silently stops short).
    let out_c_high = root.join("out_c_high");
    assert!(
        restore_pitr(
            &bak_c,
            &out_c_high,
            Some(&bak_key),
            Some(&rst_key),
            Some(99),
            false
        )
        .is_err(),
        "target_seq=99 silently stopped short!"
    );
    assert!(!out_c_high.exists());

    // C2: Deleted declared wal_archive.log fails closed for BOTH Some(4) and None.
    let bak_c_del = root.join("bak_c_del");
    clone_dir(&bak_c, &bak_c_del);
    fs::remove_file(bak_c_del.join("wal_archive.log")).unwrap();
    let out_c_del_pitr = root.join("out_c_del_pitr");
    assert!(restore_pitr(
        &bak_c_del,
        &out_c_del_pitr,
        Some(&bak_key),
        Some(&rst_key),
        Some(4),
        false
    )
    .is_err());
    assert!(!out_c_del_pitr.exists());
    let out_c_del_full = root.join("out_c_del_full");
    assert!(restore_backup(
        &bak_c_del,
        &out_c_del_full,
        Some(&bak_key),
        Some(&rst_key),
        false
    )
    .is_err());
    assert!(!out_c_del_full.exists());

    // C3: Internal WAL sequence gap (1, 2, 4, 5, 6 — missing 3) fails closed.
    let bak_c_gap = root.join("bak_c_gap");
    clone_dir(&bak_c, &bak_c_gap);
    let gapped: Vec<_> = orig_frames
        .iter()
        .filter(|(s, _)| *s != 3)
        .cloned()
        .collect();
    write_wal_frames(&bak_c_gap.join("wal_archive.log"), &gapped, &bak_cipher);
    let out_c_gap = root.join("out_c_gap");
    assert!(
        restore_pitr(
            &bak_c_gap,
            &out_c_gap,
            Some(&bak_key),
            Some(&rst_key),
            Some(4),
            false
        )
        .is_err(),
        "gapped WAL archive (missing seq 3) succeeded!"
    );
    assert!(!out_c_gap.exists());

    // C4: Duplicate WAL sequence (1, 2, 2, 3, ...) fails closed.
    let bak_c_dup = root.join("bak_c_dup");
    clone_dir(&bak_c, &bak_c_dup);
    let mut dup = orig_frames.clone();
    dup.insert(1, orig_frames[1].clone());
    write_wal_frames(&bak_c_dup.join("wal_archive.log"), &dup, &bak_cipher);
    let out_c_dup = root.join("out_c_dup");
    assert!(restore_pitr(
        &bak_c_dup,
        &out_c_dup,
        Some(&bak_key),
        Some(&rst_key),
        Some(4),
        false
    )
    .is_err());
    assert!(!out_c_dup.exists());

    // C5: Torn trailing bytes appended to wal_archive.log fail closed.
    let bak_c_torn = root.join("bak_c_torn");
    clone_dir(&bak_c, &bak_c_torn);
    let mut torn_bytes = fs::read(bak_c_torn.join("wal_archive.log")).unwrap();
    torn_bytes.extend_from_slice(b"VDBW\x01\x00\x99\x99");
    fs::write(bak_c_torn.join("wal_archive.log"), torn_bytes).unwrap();
    let out_c_torn = root.join("out_c_torn");
    assert!(restore_pitr(
        &bak_c_torn,
        &out_c_torn,
        Some(&bak_key),
        Some(&rst_key),
        Some(4),
        false
    )
    .is_err());
    assert!(!out_c_torn.exists());

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave65_pitr_target_zero_and_unencrypted_backup_fail_closed_with_security_catalog() {
    let root = temp_dir("zero_unenc");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let rst_zero = root.join("rst_zero");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();

    // Unencrypted backup on a database with an initialized security catalog MUST fail closed.
    let owner_pw = SecretString::new("W65UnencOwner#2026!");
    let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone(), true))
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
    assert_eq!(
        owner
            .backup(root.join("bak_unenc"), None, true)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    drop(owner);
    eng.shutdown_and_wait().await;

    let (_, _, owner_pw_v2, _, _, disabled_pw, _, _) =
        setup_security_and_data_backup(&root.join("src2"), &bak_dir, &src_key, &bak_key, false, 0)
            .await;

    // target_seq = Some(0) yields empty DB with security_catalog.vdb preserved.
    let seq0 = restore_pitr(
        &bak_dir,
        &rst_zero,
        Some(&bak_key),
        Some(&rst_key),
        Some(0),
        false,
    )
    .unwrap();
    assert_eq!(seq0, 0);
    assert!(rst_zero.join(SECURITY_CATALOG_FILE).exists());
    assert!(rst_zero.join(SECURITY_CATALOG_INIT_MARKER).exists());

    let eng0 = Engine::open(disk_cfg(rst_zero, rst_key, false))
        .await
        .unwrap();
    assert_eq!(
        eng0.bootstrap_owner("attacker", &SecretString::new("Attacker#2026!"))
            .unwrap_err()
            .code,
        ErrorCode::AlreadyExists
    );
    assert!(eng0
        .authenticate(Credentials {
            username: "disabled_user".to_string(),
            password: disabled_pw,
        })
        .await
        .is_err());
    let owner0 = eng0
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw_v2,
        })
        .await
        .unwrap();
    assert!(owner0
        .query_with_language(
            "SELECT _id FROM tenant_a_docs;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .is_err());
    drop(owner0);
    eng0.shutdown_and_wait().await;

    let _ = fs::remove_dir_all(&root);
}
