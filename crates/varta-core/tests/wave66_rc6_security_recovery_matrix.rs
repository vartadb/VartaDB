//! Wave 66 Addendum-003 Section 3: Expanded RC6 Security Recovery Qualification Matrix.
//!
//! Complements `wave65_pitr_security_correctness.rs` (kept intact) by exercising:
//! - Full and targeted PITR blocking `bootstrap_owner` takeover while preserving rotated passwords,
//!   disabled accounts, revoked grants, and tenant isolation (including auto-enforced catalog load
//!   when reopened with `durable_security_catalog: false`),
//! - Explicit post-backup security change semantics (snapshot backup `B` faithfully restores `B`'s
//!   backup-time catalog; post-backup password rotations/disables/revocations are NOT silently
//!   claimed present and must be re-applied by operators, while `bootstrap_owner` stays blocked),
//! - Missing, malformed, corrupted, wrong-backup-key, missing-key, and wrong-DB-key failures,
//! - WAL internal gaps, missing initial segments, duplicates, torn trailing frames, missing
//!   declared WAL archives, and unreachable target sequences (plus post-checkpoint `None` archive).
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
use varta_storage::{read_backup_manifest_v2, DiskConfig};
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w66_rc6_{label}_{}", Uuid::new_v4()));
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

fn ids_of(out: QueryOutput) -> BTreeSet<String> {
    rows_of(out)
        .into_iter()
        .map(|row| match row.get("_id") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected String _id, got {other:?}"),
        })
        .collect()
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

struct FixtureCreds {
    owner_v1: SecretString,
    owner_v2: SecretString,
    tenant_a: SecretString,
    tenant_b: SecretString,
    disabled: SecretString,
    revoked: SecretString,
    disabled_token: varta_security::AuthToken,
}

async fn build_wal_backup_fixture(
    src_dir: &Path,
    bak_dir: &Path,
    src_key: &EncryptionKey,
    bak_key: &EncryptionKey,
    checkpoint_first: bool,
) -> (u64, FixtureCreds) {
    let owner_v1 = SecretString::new("W66OwnerOld#2026!");
    let owner_v2 = SecretString::new("W66OwnerNew#2026!");
    let tenant_a = SecretString::new("W66TenantA#2026!");
    let tenant_b = SecretString::new("W66TenantB#2026!");
    let disabled = SecretString::new("W66Disabled#2026!");
    let revoked = SecretString::new("W66Revoked#2026!");

    let engine = Engine::open(disk_cfg(src_dir.to_path_buf(), src_key.clone(), true))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &owner_v1).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_v1.clone(),
        })
        .await
        .unwrap();

    owner
        .create_user(
            "tenant_a_user",
            &tenant_a,
            BTreeMap::from([(
                "tenant_a_docs".to_string(),
                BTreeSet::from([Permission::Read, Permission::Write]),
            )]),
        )
        .unwrap();
    owner
        .create_user(
            "tenant_b_user",
            &tenant_b,
            BTreeMap::from([(
                "tenant_b_docs".to_string(),
                BTreeSet::from([Permission::Read, Permission::Write]),
            )]),
        )
        .unwrap();
    owner
        .create_user(
            "disabled_user",
            &disabled,
            BTreeMap::from([(
                "tenant_a_docs".to_string(),
                BTreeSet::from([Permission::Read]),
            )]),
        )
        .unwrap();
    let disabled_token = engine
        .authenticate(Credentials {
            username: "disabled_user".to_string(),
            password: disabled.clone(),
        })
        .await
        .unwrap()
        .token_clone();
    owner
        .create_user(
            "revoked_user",
            &revoked,
            BTreeMap::from([(
                "tenant_a_docs".to_string(),
                BTreeSet::from([Permission::Read, Permission::Write]),
            )]),
        )
        .unwrap();

    // WAL 1..=6
    owner
        .query_with_language(
            "CREATE TABLE tenant_a_docs (_id TEXT PRIMARY KEY, v TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE tenant_b_docs (_id TEXT PRIMARY KEY, v TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO tenant_a_docs (_id, v) VALUES ('a1', 'alpha_keep');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO tenant_b_docs (_id, v) VALUES ('b1', 'beta_keep');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO tenant_a_docs (_id, v) VALUES ('a2', 'post_target_insert');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "DELETE FROM tenant_a_docs WHERE _id = 'a1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    if checkpoint_first {
        let _ = owner.checkpoint().await.unwrap();
    }

    // Pre-backup hardening captured in backup B's catalog snapshot.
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
    owner.rotate_password("owner", &owner_v2).unwrap();
    drop(owner);

    let owner_v2_sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_v2.clone(),
        })
        .await
        .unwrap();
    let bak_seq = owner_v2_sess
        .backup(bak_dir, Some(bak_key.clone()), false)
        .await
        .unwrap();
    drop(owner_v2_sess);
    engine.shutdown_and_wait().await;

    (
        bak_seq,
        FixtureCreds {
            owner_v1,
            owner_v2,
            tenant_a,
            tenant_b,
            disabled,
            revoked,
            disabled_token,
        },
    )
}

async fn assert_restored_security_invariants(
    dir: &Path,
    db_key: &EncryptionKey,
    creds: &FixtureCreds,
    expected_a: &[&str],
    expected_b: &[&str],
) {
    // Deliberately set durable_security_catalog=false to confirm auto-enforcement from disk.
    let engine = Engine::open(disk_cfg(dir.to_path_buf(), db_key.clone(), false))
        .await
        .unwrap();

    // Unauthorized bootstrap_owner takeover MUST be rejected.
    let err = engine
        .bootstrap_owner("attacker", &SecretString::new("Attack#2026!"))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::AlreadyExists);

    // Password rotation preserved: old password rejected, rotated password accepted.
    assert!(engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: creds.owner_v1.clone(),
        })
        .await
        .is_err());
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: creds.owner_v2.clone(),
        })
        .await
        .unwrap();

    // Disabled user rejected by both password and pre-backup bearer token.
    assert!(engine
        .authenticate(Credentials {
            username: "disabled_user".to_string(),
            password: creds.disabled.clone(),
        })
        .await
        .is_err());
    assert!(engine
        .authenticate_token(creds.disabled_token.clone())
        .is_err());

    // Revoked user denied both read and write.
    let revoked = engine
        .authenticate(Credentials {
            username: "revoked_user".to_string(),
            password: creds.revoked.clone(),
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
                "INSERT INTO tenant_a_docs (_id, v) VALUES ('rv', 'no');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // Tenant A: narrowed to Read-only on tenant_a_docs; denied on tenant_b_docs.
    let ta = engine
        .authenticate(Credentials {
            username: "tenant_a_user".to_string(),
            password: creds.tenant_a.clone(),
        })
        .await
        .unwrap();
    let got_a = ids_of(
        ta.query_with_language(
            "SELECT _id FROM tenant_a_docs;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    let want_a: BTreeSet<String> = expected_a.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(got_a, want_a);
    assert_eq!(
        ta.query_with_language(
            "INSERT INTO tenant_a_docs (_id, v) VALUES ('a_denied', 'no');",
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

    // Tenant B: sees tenant_b_docs; denied on tenant_a_docs.
    let tb = engine
        .authenticate(Credentials {
            username: "tenant_b_user".to_string(),
            password: creds.tenant_b.clone(),
        })
        .await
        .unwrap();
    let got_b = ids_of(
        tb.query_with_language(
            "SELECT _id FROM tenant_b_docs;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    let want_b: BTreeSet<String> = expected_b.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(got_b, want_b);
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

    drop((owner, revoked, ta, tb));
    engine.shutdown_and_wait().await;
}

#[tokio::test]
async fn wave66_full_and_targeted_pitr_enforce_security_and_key_reencryption() {
    let root = temp_dir("full_and_pitr");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let full_dir = root.join("full_rst");
    let pitr_dir = root.join("pitr_rst");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let full_key = EncryptionKey::generate();
    let pitr_key = EncryptionKey::generate();

    let (bak_seq, creds) =
        build_wal_backup_fixture(&src_dir, &bak_dir, &src_key, &bak_key, false).await;
    // 2 DDL frames + 4 DML commits: CommitSeq advances to 4 while WAL frames span 1..=6.
    assert_eq!(bak_seq, 4);

    // Full restore (with backup_key != full_key re-encryption).
    let got_full_seq =
        restore_backup(&bak_dir, &full_dir, Some(&bak_key), Some(&full_key), false).unwrap();
    assert_eq!(got_full_seq, bak_seq);
    assert!(full_dir.join(SECURITY_CATALOG_FILE).exists());
    assert!(full_dir.join(SECURITY_CATALOG_INIT_MARKER).exists());

    // Wrong DB key (using backup key instead of target key) MUST fail closed.
    assert!(
        Engine::open(disk_cfg(full_dir.clone(), bak_key.clone(), true))
            .await
            .is_err(),
        "opening restored DB with wrong DB key must fail closed"
    );
    assert_restored_security_invariants(&full_dir, &full_key, &creds, &["a2"], &["b1"]).await;

    // Targeted PITR to seq 4 (after a1, b1; before a2 insert and a1 delete).
    let got_pitr_seq = restore_pitr(
        &bak_dir,
        &pitr_dir,
        Some(&bak_key),
        Some(&pitr_key),
        Some(4),
        false,
    )
    .unwrap();
    assert_eq!(got_pitr_seq, 4);
    assert!(pitr_dir.join(SECURITY_CATALOG_FILE).exists());
    assert!(pitr_dir.join(SECURITY_CATALOG_INIT_MARKER).exists());

    // Wrong DB key on PITR target MUST fail closed.
    assert!(
        Engine::open(disk_cfg(pitr_dir.clone(), bak_key.clone(), true))
            .await
            .is_err(),
        "opening PITR-restored DB with wrong DB key must fail closed"
    );
    assert_restored_security_invariants(&pitr_dir, &pitr_key, &creds, &["a1"], &["b1"]).await;

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave66_post_backup_security_change_semantics_restore_backup_time_catalog() {
    // Documents and verifies ADR-0036 snapshot semantics:
    // restoring backup B reproduces B's backup-time security catalog. Security changes made
    // AFTER backup B (password rotation, user disable, grant revocation) are NOT present in B
    // and MUST be re-applied by operators after restoring B.
    let root = temp_dir("post_backup_sec");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let full_dir = root.join("full_rst");
    let pitr_dir = root.join("pitr_rst");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();

    let owner_pw_b = SecretString::new("OwnerAtBackupB#2026!");
    let owner_pw_post_b = SecretString::new("OwnerPostBackup#2026!");
    let eph_pw = SecretString::new("EphemeralUser#2026!");
    let reader_pw = SecretString::new("ReaderUser#2026!");

    let engine = Engine::open(disk_cfg(src_dir.clone(), src_key.clone(), true))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &owner_pw_b).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw_b.clone(),
        })
        .await
        .unwrap();
    owner
        .create_user(
            "ephemeral_user",
            &eph_pw,
            BTreeMap::from([(
                "items".to_string(),
                BTreeSet::from([Permission::Read, Permission::Write]),
            )]),
        )
        .unwrap();
    owner
        .create_user(
            "reader_user",
            &reader_pw,
            BTreeMap::from([("items".to_string(), BTreeSet::from([Permission::Read]))]),
        )
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE items (_id TEXT PRIMARY KEY, v TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO items (_id, v) VALUES ('i1', 'before_backup');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO items (_id, v) VALUES ('i2', 'at_backup');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Backup B captures owner_pw_b, active ephemeral_user, and granted reader_user.
    // 1 DDL frame + 2 DML commits: CommitSeq=2 while WAL frames span 1..=3.
    let bak_seq = owner
        .backup(&bak_dir, Some(bak_key.clone()), false)
        .await
        .unwrap();
    assert_eq!(bak_seq, 2);

    // Post-backup mutations (MUST NOT appear in snapshot B).
    owner
        .query_with_language(
            "INSERT INTO items (_id, v) VALUES ('i3', 'after_backup');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner.disable_user("ephemeral_user").unwrap();
    owner
        .update_user_grants("reader_user", BTreeMap::new())
        .unwrap();
    owner.rotate_password("owner", &owner_pw_post_b).unwrap();
    drop(owner);
    engine.shutdown_and_wait().await;

    for (dst, target_seq, expected_ids) in [
        (&full_dir, None, vec!["i1", "i2"]),
        (&pitr_dir, Some(2), vec!["i1"]),
    ] {
        let got_seq = restore_pitr(
            &bak_dir,
            dst,
            Some(&bak_key),
            Some(&rst_key),
            target_seq,
            false,
        )
        .unwrap();
        assert_eq!(got_seq, target_seq.unwrap_or(bak_seq));

        let restored = Engine::open(disk_cfg(dst.clone(), rst_key.clone(), true))
            .await
            .unwrap();
        // Bootstrap takeover remains blocked even though post-backup changes are absent.
        assert_eq!(
            restored
                .bootstrap_owner("attacker", &SecretString::new("Takeover#2026!"))
                .unwrap_err()
                .code,
            ErrorCode::AlreadyExists
        );
        // Backup-time password succeeds; post-backup rotated password is NOT in snapshot B.
        assert!(restored
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw_post_b.clone(),
            })
            .await
            .is_err());
        let r_owner = restored
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw_b.clone(),
            })
            .await
            .unwrap();

        // Snapshot B faithfully exposes backup-time active ephemeral_user and reader_user grant.
        let r_eph = restored
            .authenticate(Credentials {
                username: "ephemeral_user".to_string(),
                password: eph_pw.clone(),
            })
            .await
            .unwrap();
        let got_ids = ids_of(
            r_eph
                .query_with_language("SELECT _id FROM items;", Params::new(), QueryLanguage::Sql)
                .await
                .unwrap(),
        );
        let want_ids: BTreeSet<String> = expected_ids.into_iter().map(str::to_string).collect();
        assert_eq!(got_ids, want_ids);

        let r_reader = restored
            .authenticate(Credentials {
                username: "reader_user".to_string(),
                password: reader_pw.clone(),
            })
            .await
            .unwrap();
        assert!(r_reader
            .query_with_language("SELECT _id FROM items;", Params::new(), QueryLanguage::Sql)
            .await
            .is_ok());
        drop((r_eph, r_reader));

        // Operator runbook re-applies post-backup security deltas after restore.
        r_owner.disable_user("ephemeral_user").unwrap();
        r_owner
            .update_user_grants("reader_user", BTreeMap::new())
            .unwrap();
        r_owner.rotate_password("owner", &owner_pw_post_b).unwrap();
        drop(r_owner);
        restored.shutdown_and_wait().await;
        drop(restored);

        // Reopen confirms re-applied deltas are durable.
        let hardened = Engine::open(disk_cfg(dst.clone(), rst_key.clone(), true))
            .await
            .unwrap();
        assert!(hardened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw_b.clone(),
            })
            .await
            .is_err());
        assert!(hardened
            .authenticate(Credentials {
                username: "ephemeral_user".to_string(),
                password: eph_pw.clone(),
            })
            .await
            .is_err());
        let h_owner = hardened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw_post_b.clone(),
            })
            .await
            .unwrap();
        let h_reader = hardened
            .authenticate(Credentials {
                username: "reader_user".to_string(),
                password: reader_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            h_reader
                .query_with_language("SELECT _id FROM items;", Params::new(), QueryLanguage::Sql)
                .await
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );
        drop((h_owner, h_reader));
        hardened.shutdown_and_wait().await;
        drop(hardened);
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave66_missing_malformed_corrupt_catalog_and_wrong_keys_fail_closed() {
    let root = temp_dir("catalog_faults");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let wrong_bak_key = EncryptionKey::generate();

    let (_seq, _creds) =
        build_wal_backup_fixture(&src_dir, &bak_dir, &src_key, &bak_key, false).await;

    // 1. Missing security_catalog.vdb while manifest declares has_security_catalog = true.
    let missing_bak = root.join("bak_missing_cat");
    clone_dir(&bak_dir, &missing_bak);
    fs::remove_file(missing_bak.join(SECURITY_CATALOG_FILE)).unwrap();
    for target in [None, Some(4)] {
        let dst = root.join(format!("dst_missing_{target:?}"));
        let err = restore_pitr(
            &missing_bak,
            &dst,
            Some(&bak_key),
            Some(&rst_key),
            target,
            false,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
        assert!(!dst.exists(), "failed restore must not leave target dir");
    }

    // 2. security_catalog.initialized marker present without security_catalog.vdb.
    let marker_only_bak = root.join("bak_marker_only");
    clone_dir(&bak_dir, &marker_only_bak);
    fs::remove_file(marker_only_bak.join(SECURITY_CATALOG_FILE)).unwrap();
    fs::write(
        marker_only_bak.join(SECURITY_CATALOG_INIT_MARKER),
        b"VDBSECC1_INITIALIZED\n",
    )
    .unwrap();
    let dst_marker = root.join("dst_marker_only");
    assert_eq!(
        restore_pitr(
            &marker_only_bak,
            &dst_marker,
            Some(&bak_key),
            Some(&rst_key),
            Some(4),
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst_marker.exists());

    // 3. Malformed security catalog (truncated garbage bytes).
    let malformed_bak = root.join("bak_malformed_cat");
    clone_dir(&bak_dir, &malformed_bak);
    fs::write(malformed_bak.join(SECURITY_CATALOG_FILE), b"NOT_A_CATALOG").unwrap();
    for target in [None, Some(4)] {
        let dst = root.join(format!("dst_malformed_{target:?}"));
        assert!(restore_pitr(
            &malformed_bak,
            &dst,
            Some(&bak_key),
            Some(&rst_key),
            target,
            false,
        )
        .is_err());
        assert!(!dst.exists());
    }

    // 4. Corrupted security catalog (bit-flip inside AEAD payload).
    let corrupt_bak = root.join("bak_corrupt_cat");
    clone_dir(&bak_dir, &corrupt_bak);
    let mut raw = fs::read(corrupt_bak.join(SECURITY_CATALOG_FILE)).unwrap();
    let last = raw.len() - 1;
    raw[last] ^= 0x5A;
    fs::write(corrupt_bak.join(SECURITY_CATALOG_FILE), raw).unwrap();
    for target in [None, Some(4)] {
        let dst = root.join(format!("dst_corrupt_{target:?}"));
        assert!(restore_pitr(
            &corrupt_bak,
            &dst,
            Some(&bak_key),
            Some(&rst_key),
            target,
            false,
        )
        .is_err());
        assert!(!dst.exists());
    }

    // 5. Wrong backup key.
    for target in [None, Some(4)] {
        let dst = root.join(format!("dst_wrong_bk_{target:?}"));
        assert!(restore_pitr(
            &bak_dir,
            &dst,
            Some(&wrong_bak_key),
            Some(&rst_key),
            target,
            false,
        )
        .is_err());
        assert!(!dst.exists());
    }

    // 6. Missing backup key (allow_unencrypted=false -> Forbidden; allow_unencrypted=true -> fails
    //    closed decrypting encrypted manifest) and missing target key (Forbidden).
    let dst_no_bk_strict = root.join("dst_no_bk_strict");
    assert_eq!(
        restore_pitr(
            &bak_dir,
            &dst_no_bk_strict,
            None,
            Some(&rst_key),
            Some(4),
            false
        )
        .unwrap_err()
        .code,
        ErrorCode::Forbidden
    );
    assert!(!dst_no_bk_strict.exists());

    let dst_no_bk = root.join("dst_no_bk");
    assert_eq!(
        restore_pitr(&bak_dir, &dst_no_bk, None, Some(&rst_key), Some(4), true)
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );
    assert!(!dst_no_bk.exists());

    let dst_no_tk = root.join("dst_no_tk");
    assert_eq!(
        restore_pitr(&bak_dir, &dst_no_tk, Some(&bak_key), None, Some(4), true)
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert!(!dst_no_tk.exists());

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave66_wal_gaps_torn_tail_missing_archive_and_unreachable_target_fail_closed() {
    let root = temp_dir("wal_faults");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let ckpt_src_dir = root.join("ckpt_src");
    let ckpt_bak_dir = root.join("ckpt_bak");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();

    let (bak_seq, _creds) =
        build_wal_backup_fixture(&src_dir, &bak_dir, &src_key, &bak_key, false).await;
    // 2 DDL frames + 4 DML commits: CommitSeq=4, WAL frames=6.
    assert_eq!(bak_seq, 4);
    let cipher = AeadCipher::new(&bak_key);
    let frames = read_wal_frames(&bak_dir.join("wal_archive.log"), &cipher);
    assert_eq!(frames.len(), 6);

    // 1. Internal gap (drop frame 4).
    let gap_bak = root.join("bak_gap");
    clone_dir(&bak_dir, &gap_bak);
    let gapped: Vec<_> = frames.iter().filter(|(s, _)| *s != 4).cloned().collect();
    write_wal_frames(&gap_bak.join("wal_archive.log"), &gapped, &cipher);
    for target in [Some(4), Some(6)] {
        let dst = root.join(format!("dst_gap_{target:?}"));
        assert_eq!(
            restore_pitr(
                &gap_bak,
                &dst,
                Some(&bak_key),
                Some(&rst_key),
                target,
                false,
            )
            .unwrap_err()
            .code,
            ErrorCode::Corruption
        );
        assert!(!dst.exists());
    }

    // 2. Missing initial WAL segment (drop frame 1).
    let no_init_bak = root.join("bak_no_init");
    clone_dir(&bak_dir, &no_init_bak);
    write_wal_frames(&no_init_bak.join("wal_archive.log"), &frames[1..], &cipher);
    let dst_no_init = root.join("dst_no_init");
    assert_eq!(
        restore_pitr(
            &no_init_bak,
            &dst_no_init,
            Some(&bak_key),
            Some(&rst_key),
            Some(4),
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst_no_init.exists());

    // 3. Duplicate WAL sequence (frame 2 duplicated).
    let dup_bak = root.join("bak_dup");
    clone_dir(&bak_dir, &dup_bak);
    let mut duped = Vec::new();
    for f in &frames {
        duped.push(f.clone());
        if f.0 == 2 {
            duped.push(f.clone());
        }
    }
    write_wal_frames(&dup_bak.join("wal_archive.log"), &duped, &cipher);
    let dst_dup = root.join("dst_dup");
    assert_eq!(
        restore_pitr(
            &dup_bak,
            &dst_dup,
            Some(&bak_key),
            Some(&rst_key),
            Some(4),
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst_dup.exists());

    // 4. Torn trailing frame (truncate last 5 bytes of wal_archive.log).
    let torn_bak = root.join("bak_torn");
    clone_dir(&bak_dir, &torn_bak);
    let mut wal_raw = fs::read(torn_bak.join("wal_archive.log")).unwrap();
    wal_raw.truncate(wal_raw.len() - 5);
    fs::write(torn_bak.join("wal_archive.log"), wal_raw).unwrap();
    let dst_torn = root.join("dst_torn");
    assert_eq!(
        restore_pitr(
            &torn_bak,
            &dst_torn,
            Some(&bak_key),
            Some(&rst_key),
            Some(4),
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!dst_torn.exists());

    // 5. Unreachable target_seq (beyond archived WAL).
    let dst_unreach = root.join("dst_unreach");
    assert_eq!(
        restore_pitr(
            &bak_dir,
            &dst_unreach,
            Some(&bak_key),
            Some(&rst_key),
            Some(bak_seq + 10),
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert!(!dst_unreach.exists());

    // 6. Missing declared wal_archive.log fails closed for BOTH full and targeted PITR.
    let miss_wal_bak = root.join("bak_miss_wal");
    clone_dir(&bak_dir, &miss_wal_bak);
    fs::remove_file(miss_wal_bak.join("wal_archive.log")).unwrap();
    for target in [None, Some(4)] {
        let dst = root.join(format!("dst_miss_wal_{target:?}"));
        assert_eq!(
            restore_pitr(
                &miss_wal_bak,
                &dst,
                Some(&bak_key),
                Some(&rst_key),
                target,
                false,
            )
            .unwrap_err()
            .code,
            ErrorCode::Corruption
        );
        assert!(!dst.exists());
    }

    // 7. Post-checkpoint backup with wal_archive_file == None:
    //    `build_wal_backup_fixture` returns logical CommitSeq (`R-12`);
    //    older physical wal_seq fails closed (NotFound); exact checkpoint_seq succeeds with security.
    let (ckpt_cs, ckpt_creds) =
        build_wal_backup_fixture(&ckpt_src_dir, &ckpt_bak_dir, &src_key, &bak_key, true).await;
    let ckpt_manifest = read_backup_manifest_v2(&ckpt_bak_dir, Some(&cipher)).unwrap();
    assert!(ckpt_manifest.wal_archive_file.is_none());
    assert_eq!(ckpt_manifest.checkpoint_commit_seq, Some(ckpt_cs));
    assert!(ckpt_manifest.checkpoint_seq > ckpt_cs);
    let dst_ckpt_old = root.join("dst_ckpt_old");
    assert_eq!(
        restore_pitr(
            &ckpt_bak_dir,
            &dst_ckpt_old,
            Some(&bak_key),
            Some(&rst_key),
            Some(ckpt_manifest.checkpoint_seq - 1),
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert!(!dst_ckpt_old.exists());

    let dst_ckpt_exact = root.join("dst_ckpt_exact");
    let got_ckpt = restore_pitr(
        &ckpt_bak_dir,
        &dst_ckpt_exact,
        Some(&bak_key),
        Some(&rst_key),
        Some(ckpt_manifest.checkpoint_seq),
        false,
    )
    .unwrap();
    assert_eq!(got_ckpt, ckpt_manifest.checkpoint_seq);
    assert_restored_security_invariants(&dst_ckpt_exact, &rst_key, &ckpt_creds, &["a2"], &["b1"])
        .await;

    let _ = fs::remove_dir_all(&root);
}
