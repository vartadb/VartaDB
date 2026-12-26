//! Wave 69 Track F (`ADR-0039`, `OD-P3-W69-001`): Durable `VDBSECC2` security catalog tests
//! covering restart parity for all 6 tenancy/policy/OIDC maps, `VDBSECC1 -> VDBSECC2` upgrade,
//! downgrade rejection, backup/restore key rotation, tamper/truncation/marker/symlink handling,
//! write-before-commit atomicity, `oidc_secret_external_only`, secret redaction, zero login-time
//! write amplification, and concurrent generation monotonicity.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;
use varta_core::{
    restore_backup, restore_pitr, DurabilityMode, Engine, EngineConfig, QueryLanguage,
    SECURITY_CATALOG_FILE, SECURITY_CATALOG_INIT_MARKER,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AeadCipher, Credentials, EncryptionKey, MaskRule, OidcClaims, OidcConfig, OidcVerifier,
    Permission, PersistedOidcState, RowFieldPolicy, SecretString, SecurityConfig, SecurityManager,
    TenantQuota, ZeroizingString, SECURITY_CATALOG_V1_MARKER_BYTES, SECURITY_CATALOG_V2_AAD,
    SECURITY_CATALOG_V2_FORMAT_VERSION, SECURITY_CATALOG_V2_MAGIC,
    SECURITY_CATALOG_V2_MARKER_BYTES,
};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, Value};

fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w69_sec_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("mkdir temp");
    dir
}

fn disk_cfg(dir: &Path, key: EncryptionKey, durable_sec: bool) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.to_path_buf(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: durable_sec,
        ..EngineConfig::default()
    }
}

fn val_as_str(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s.as_str()),
        _ => None,
    }
}

fn flatten_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected rows, got {other:?}"),
    }
}

fn encode_base64_std(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0usize;
    while i < input.len() {
        let b0 = u32::from(input[i]);
        let b1 = if i + 1 < input.len() {
            u32::from(input[i + 1])
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            u32::from(input[i + 2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn build_sample_policy() -> RowFieldPolicy {
    let mut field_masks = BTreeMap::new();
    field_masks.insert(
        "email".to_string(),
        (
            BTreeSet::from(["auditor".to_string()]),
            MaskRule::PartialEmail,
        ),
    );
    field_masks.insert(
        "ssn".to_string(),
        (BTreeSet::from(["hr".to_string()]), MaskRule::Redact),
    );
    field_masks.insert(
        "bonus".to_string(),
        (BTreeSet::from(["hr".to_string()]), MaskRule::Nullify),
    );
    RowFieldPolicy {
        owner_field: Some("owner".to_string()),
        row_exempt_roles: BTreeSet::from(["auditor".to_string()]),
        field_masks,
    }
}

#[tokio::test]
async fn w69_restart_parity_all_six_maps_cross_tenant_and_no_login_write_amp() {
    let root = make_temp_dir("parity");
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let owner_pw = SecretString::new("OwnerW69#2026!");
    let alice_pw = SecretString::new("AliceW69#2026!");
    let auditor_pw = SecretString::new("AuditorW69#26!");
    let bob_pw = SecretString::new("BobW69#2026!!");
    let oidc_secret = EncryptionKey::generate();
    let oidc_secret_b64 = encode_base64_std(oidc_secret.as_bytes());

    let verifier = OidcVerifier::new(OidcConfig {
        issuer: "https://idp.w69.test".to_string(),
        audience: "vartadb-w69".to_string(),
        hmac_secret: oidc_secret.clone(),
    });
    let gen_after_setup;
    {
        let engine = Engine::open(disk_cfg(&db_dir, key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &owner_pw).unwrap();
        assert_eq!(engine.security_catalog_version(), 2);
        let owner_sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();

        owner_sess
            .query("create collection orders_a", Params::new())
            .await
            .unwrap();
        owner_sess
            .query("create collection secrets_b", Params::new())
            .await
            .unwrap();
        owner_sess
            .query("create collection temp_a", Params::new())
            .await
            .unwrap();
        owner_sess
            .query(
                r#"orders_a.insert({"_id":"o1","owner":"alice","email":"alice@corp.test","ssn":"111-11-1111","bonus":500})"#,
                Params::new(),
            )
            .await
            .unwrap();
        owner_sess
            .query(
                r#"orders_a.insert({"_id":"o2","owner":"carol","email":"carol@corp.test","ssn":"222-22-2222","bonus":900})"#,
                Params::new(),
            )
            .await
            .unwrap();
        owner_sess
            .query(
                r#"secrets_b.insert({"_id":"b1","secret":"tenant-b-secret"})"#,
                Params::new(),
            )
            .await
            .unwrap();

        // Provision users with overlapping RBAC grants so tenant isolation is strictly tested.
        let both_read = BTreeMap::from([
            ("orders_a".to_string(), BTreeSet::from([Permission::Read])),
            ("secrets_b".to_string(), BTreeSet::from([Permission::Read])),
        ]);
        owner_sess
            .create_user("alice", &alice_pw, both_read.clone())
            .unwrap();
        owner_sess
            .create_user("auditor", &auditor_pw, both_read.clone())
            .unwrap();
        owner_sess.create_user("bob_b", &bob_pw, both_read).unwrap();

        // Populate all 6 maps.
        engine
            .assign_user_tenant_and_roles("alice", "tenant_a", BTreeSet::new())
            .unwrap();
        engine
            .assign_user_tenant_and_roles(
                "auditor",
                "tenant_a",
                BTreeSet::from(["auditor".to_string()]),
            )
            .unwrap();
        engine
            .assign_user_tenant_and_roles("bob_b", "tenant_b", BTreeSet::new())
            .unwrap();
        engine
            .set_collection_tenant("orders_a", "tenant_a")
            .unwrap();
        engine
            .set_collection_tenant("secrets_b", "tenant_b")
            .unwrap();
        engine.set_collection_tenant("temp_a", "tenant_a").unwrap();
        engine
            .set_row_field_policy("orders_a", build_sample_policy())
            .unwrap();

        let mut role_grants = HashMap::new();
        role_grants.insert(
            "fed_reader".to_string(),
            BTreeMap::from([
                ("orders_a".to_string(), BTreeSet::from([Permission::Read])),
                ("secrets_b".to_string(), BTreeSet::from([Permission::Read])),
            ]),
        );
        engine
            .configure_oidc(verifier.clone(), role_grants)
            .unwrap();

        // Dropping a tagged collection persists removal from collection_tenants.
        owner_sess
            .query("drop collection temp_a", Params::new())
            .await
            .unwrap();

        // Verify VDBSECC2 header and 24-byte XChaCha20-Poly1305 nonce length + no plaintext secret.
        let raw = fs::read(db_dir.join(SECURITY_CATALOG_FILE)).unwrap();
        assert_eq!(&raw[..8], SECURITY_CATALOG_V2_MAGIC);
        assert_eq!(
            u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]),
            SECURITY_CATALOG_V2_FORMAT_VERSION
        );
        assert!(raw.len() > 8 + 4 + 24 + 16);
        assert!(!String::from_utf8_lossy(&raw).contains(&oidc_secret_b64));
        assert!(!String::from_utf8_lossy(&raw).contains("OwnerW69"));
        assert_eq!(
            fs::read(db_dir.join(SECURITY_CATALOG_INIT_MARKER)).unwrap(),
            SECURITY_CATALOG_V2_MARKER_BYTES
        );

        gen_after_setup = engine.security_catalog_generation();
        assert!(gen_after_setup >= 8);
        engine.shutdown_and_wait().await;
    }

    // Reopen with durable_security_catalog=false: existing VDBSECC2 MUST always load.
    let loaded_raw = SecurityManager::load_encrypted_catalog_v2(
        SecurityConfig::default(),
        &db_dir.join(SECURITY_CATALOG_FILE),
        &key,
    )
    .unwrap();
    assert!(!loaded_raw
        .extended
        .tenancy
        .collection_tenants
        .contains_key("temp_a"));
    let reopened = Engine::open(disk_cfg(&db_dir, key, false)).await.unwrap();
    assert_eq!(reopened.security_catalog_version(), 2);
    assert_eq!(reopened.security_catalog_generation(), gen_after_setup);
    reopened
        .register_tenant("tenant_a", TenantQuota::default())
        .unwrap();
    reopened
        .register_tenant("tenant_b", TenantQuota::default())
        .unwrap();
    // Wave 70: `register_tenant` now persists `tenant_quotas` inside `VDBSECC2` (+2 generations).
    let gen_after_tenant_reg = reopened.security_catalog_generation();
    assert_eq!(gen_after_tenant_reg, gen_after_setup + 2);
    assert!(reopened.is_protected_collection("orders_a").unwrap());

    // 1. Alice (tenant_a, non-exempt) sees only her row with all 3 MaskRules enforced.
    let alice_sess = reopened
        .authenticate(Credentials {
            username: "alice".to_string(),
            password: alice_pw,
        })
        .await
        .unwrap();
    let alice_rows = flatten_rows(alice_sess.query("orders_a", Params::new()).await.unwrap());
    assert_eq!(alice_rows.len(), 1);
    assert_eq!(alice_rows[0].get("_id").and_then(val_as_str), Some("o1"));
    assert_eq!(
        alice_rows[0].get("email").and_then(val_as_str),
        Some("a***@corp.test")
    );
    assert_eq!(
        alice_rows[0].get("ssn").and_then(val_as_str),
        Some("[REDACTED]")
    );
    assert_eq!(alice_rows[0].get("bonus"), Some(&Value::Null));

    // Cross-tenant negative control persists after restart.
    assert_eq!(
        alice_sess
            .query("secrets_b", Params::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert_eq!(
        alice_sess
            .query_with_language(
                "SELECT * FROM secrets_b;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // Predicate oracle on masked field remains blocked after restart.
    assert_eq!(
        alice_sess
            .query(r#"orders_a.where(ssn == "111-11-1111")"#, Params::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // 2. Auditor (tenant_a, row_exempt + email exempt, NOT ssn/bonus exempt).
    let auditor_sess = reopened
        .authenticate(Credentials {
            username: "auditor".to_string(),
            password: auditor_pw,
        })
        .await
        .unwrap();
    let auditor_rows = flatten_rows(auditor_sess.query("orders_a", Params::new()).await.unwrap());
    assert_eq!(auditor_rows.len(), 2);
    let o1 = auditor_rows
        .iter()
        .find(|r| r.get("_id").and_then(val_as_str) == Some("o1"))
        .unwrap();
    assert_eq!(
        o1.get("email").and_then(val_as_str),
        Some("alice@corp.test")
    );
    assert_eq!(o1.get("ssn").and_then(val_as_str), Some("[REDACTED]"));
    assert_eq!(o1.get("bonus"), Some(&Value::Null));

    // 3. Bob (tenant_b) sees secrets_b and is denied orders_a.
    let bob_sess = reopened
        .authenticate(Credentials {
            username: "bob_b".to_string(),
            password: bob_pw,
        })
        .await
        .unwrap();
    assert_eq!(
        flatten_rows(bob_sess.query("secrets_b", Params::new()).await.unwrap()).len(),
        1
    );
    assert_eq!(
        bob_sess
            .query("orders_a", Params::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // 4. CDC masking persists after restart.
    let alice_cdc = alice_sess.cdc_poll(0, 50).unwrap();
    assert_eq!(alice_cdc.events.len(), 1);
    assert_eq!(
        alice_cdc.events[0]
            .doc
            .as_ref()
            .unwrap()
            .get("ssn")
            .and_then(val_as_str),
        Some("[REDACTED]")
    );

    // 5. Persisted OIDC verifier & role grants work immediately after restart WITHOUT bumping gen!
    let jwt = verifier
        .issue_hs256_token(&OidcClaims {
            sub: "oidc_carol".to_string(),
            iss: "https://idp.w69.test".to_string(),
            aud: "vartadb-w69".to_string(),
            exp: now_unix() + 300,
            tenant_id: "tenant_a".to_string(),
            roles: vec!["fed_reader".to_string()],
        })
        .unwrap();
    let oidc_sess = reopened.authenticate_oidc(&jwt, now_unix()).await.unwrap();
    assert_eq!(reopened.security_catalog_generation(), gen_after_tenant_reg);
    assert_eq!(
        oidc_sess
            .query("secrets_b", Params::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    let oidc_rows = flatten_rows(oidc_sess.query("orders_a", Params::new()).await.unwrap());
    assert_eq!(oidc_rows.len(), 0); // sub="oidc_carol" != owner="carol"

    // Verify persistent user tenant cannot be overridden by an OIDC JWT with colliding sub.
    let spoof_jwt = verifier
        .issue_hs256_token(&OidcClaims {
            sub: "alice".to_string(),
            iss: "https://idp.w69.test".to_string(),
            aud: "vartadb-w69".to_string(),
            exp: now_unix() + 300,
            tenant_id: "tenant_b".to_string(),
            roles: vec!["fed_reader".to_string()],
        })
        .unwrap();
    let spoof_sess = reopened
        .authenticate_oidc(&spoof_jwt, now_unix())
        .await
        .unwrap();
    assert_eq!(
        spoof_sess
            .query("secrets_b", Params::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert_eq!(reopened.security_catalog_generation(), gen_after_tenant_reg);

    reopened.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w69_legacy_v1_to_v2_upgrade_and_downgrade_rejection() {
    let root = make_temp_dir("upgrade");
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let owner_pw = SecretString::new("LegacyOwner#26!");

    // Seed a valid DB directory (manifest.vdb) and replace its catalog with legacy VDBSECC1 + v1 marker.
    {
        let seed_eng = Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .unwrap();
        seed_eng.shutdown_and_wait().await;
    }
    let legacy_sec = SecurityManager::new(SecurityConfig::default());
    legacy_sec.bootstrap_owner("owner", &owner_pw).unwrap();
    let legacy_cat_path = db_dir.join(SECURITY_CATALOG_FILE);
    legacy_sec
        .save_encrypted_catalog(&legacy_cat_path, &key, 3)
        .unwrap();
    let saved_v1_bytes = fs::read(&legacy_cat_path).unwrap();
    assert_eq!(&saved_v1_bytes[..8], b"VDBSECC1");
    fs::write(
        db_dir.join(SECURITY_CATALOG_INIT_MARKER),
        SECURITY_CATALOG_V1_MARKER_BYTES,
    )
    .unwrap();

    // Open VDBSECC1 -> succeeds with version 1 and preserves users; mutating policy upgrades to VDBSECC2.
    {
        let engine = Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .unwrap();
        assert_eq!(engine.security_catalog_version(), 1);
        assert_eq!(engine.security_catalog_generation(), 3);
        let owner_sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner_sess
            .query("create collection guarded", Params::new())
            .await
            .unwrap();
        engine
            .set_row_field_policy("guarded", build_sample_policy())
            .unwrap();
        assert_eq!(engine.security_catalog_version(), 2);
        assert_eq!(engine.security_catalog_generation(), 4);
        assert_eq!(
            fs::read(db_dir.join(SECURITY_CATALOG_INIT_MARKER)).unwrap(),
            SECURITY_CATALOG_V2_MARKER_BYTES
        );
        let upgraded_bytes = fs::read(&legacy_cat_path).unwrap();
        assert_eq!(&upgraded_bytes[..8], SECURITY_CATALOG_V2_MAGIC);
        engine.shutdown_and_wait().await;
    }

    // Reopen upgraded VDBSECC2 -> policy persists.
    {
        let reopened = Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .unwrap();
        assert_eq!(reopened.security_catalog_version(), 2);
        assert!(reopened.is_protected_collection("guarded").unwrap());
        reopened.shutdown_and_wait().await;
    }

    // Explicit downgrade attack: overwrite VDBSECC2 with saved valid VDBSECC1 while marker is v2.
    let saved_v2_bytes = fs::read(&legacy_cat_path).unwrap();
    fs::write(&legacy_cat_path, &saved_v1_bytes).unwrap();
    let downgrade_err = Engine::open(disk_cfg(&db_dir, key.clone(), false))
        .await
        .unwrap_err();
    assert_eq!(downgrade_err.code, ErrorCode::UnsupportedVersion);

    // Tampered header version bytes (2 -> 1) inside VDBSECC2 fail closed.
    let mut bad_ver = saved_v2_bytes.clone();
    bad_ver[8..12].copy_from_slice(&1u32.to_le_bytes());
    fs::write(&legacy_cat_path, &bad_ver).unwrap();
    let ver_err = Engine::open(disk_cfg(&db_dir, key.clone(), false))
        .await
        .unwrap_err();
    assert_eq!(ver_err.code, ErrorCode::UnsupportedVersion);

    // Explicit upgrade_security_catalog_v2() path on a separate VDBSECC1 directory.
    let dir2 = root.join("db_explicit");
    {
        let seed_eng2 = Engine::open(disk_cfg(&dir2, key.clone(), false))
            .await
            .unwrap();
        seed_eng2.shutdown_and_wait().await;
    }
    legacy_sec
        .save_encrypted_catalog(&dir2.join(SECURITY_CATALOG_FILE), &key, 5)
        .unwrap();
    fs::write(
        dir2.join(SECURITY_CATALOG_INIT_MARKER),
        SECURITY_CATALOG_V1_MARKER_BYTES,
    )
    .unwrap();
    let eng2 = Engine::open(disk_cfg(&dir2, key.clone(), false))
        .await
        .unwrap();
    assert_eq!(eng2.security_catalog_version(), 1);
    let new_gen = eng2.upgrade_security_catalog_v2().unwrap();
    assert_eq!(new_gen, 6);
    assert_eq!(eng2.security_catalog_version(), 2);
    assert_eq!(
        fs::read(dir2.join(SECURITY_CATALOG_INIT_MARKER)).unwrap(),
        SECURITY_CATALOG_V2_MARKER_BYTES
    );
    eng2.shutdown_and_wait().await;

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w69_backup_restore_key_rotation_pitr_and_downgrade_on_restore() {
    let root = make_temp_dir("backup_rot");
    let db_dir = root.join("db");
    let bak_dir = root.join("bak");
    let rst_full = root.join("rst_full");
    let rst_pitr = root.join("rst_pitr");
    let rst_bad = root.join("rst_bad");

    let db_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let target_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("OwnerBak#2026!");
    let alice_pw = SecretString::new("AliceBak#2026!");

    let bak_seq;
    {
        let engine = Engine::open(disk_cfg(&db_dir, db_key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner_sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner_sess
            .query("create collection tenant_b_vault", Params::new())
            .await
            .unwrap();
        owner_sess
            .query(
                r#"tenant_b_vault.insert({"_id":"v1","secret":"classified"})"#,
                Params::new(),
            )
            .await
            .unwrap();
        owner_sess
            .query("create collection tenant_a_docs", Params::new())
            .await
            .unwrap();
        owner_sess
            .query(
                r#"tenant_a_docs.insert({"_id":"d1","owner":"alice","ssn":"999-00-1111"})"#,
                Params::new(),
            )
            .await
            .unwrap();

        let grants = BTreeMap::from([
            (
                "tenant_a_docs".to_string(),
                BTreeSet::from([Permission::Read]),
            ),
            (
                "tenant_b_vault".to_string(),
                BTreeSet::from([Permission::Read]),
            ),
        ]);
        owner_sess.create_user("alice", &alice_pw, grants).unwrap();
        engine
            .assign_user_tenant_and_roles("alice", "tenant_a", BTreeSet::new())
            .unwrap();
        engine
            .set_collection_tenant("tenant_a_docs", "tenant_a")
            .unwrap();
        engine
            .set_collection_tenant("tenant_b_vault", "tenant_b")
            .unwrap();
        engine
            .set_row_field_policy("tenant_a_docs", build_sample_policy())
            .unwrap();

        bak_seq = owner_sess
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        assert!(bak_dir.join(SECURITY_CATALOG_INIT_MARKER).exists());
        assert_eq!(
            fs::read(bak_dir.join(SECURITY_CATALOG_INIT_MARKER)).unwrap(),
            SECURITY_CATALOG_V2_MARKER_BYTES
        );
        engine.shutdown_and_wait().await;
    }

    // Wrong key & unencrypted restore fail closed without creating target_dir.
    assert_eq!(
        restore_backup(
            &bak_dir,
            &rst_bad,
            Some(&wrong_key),
            Some(&target_key),
            false
        )
        .unwrap_err()
        .code,
        ErrorCode::Corruption
    );
    assert!(!rst_bad.exists());
    // Unencrypted restore of an encrypted v2 backup fails closed without creating target_dir.
    assert_eq!(
        restore_backup(&bak_dir, &rst_bad, None, Some(&target_key), true)
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );
    assert!(!rst_bad.exists());

    // Full restore with rotated target_key preserves all policies & rejects old bak_key.
    restore_backup(
        &bak_dir,
        &rst_full,
        Some(&bak_key),
        Some(&target_key),
        false,
    )
    .unwrap();
    assert_eq!(
        Engine::open(disk_cfg(&rst_full, bak_key.clone(), false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );
    let restored_full = Engine::open(disk_cfg(&rst_full, target_key.clone(), false))
        .await
        .unwrap();
    assert_eq!(restored_full.security_catalog_version(), 2);
    let alice_r = restored_full
        .authenticate(Credentials {
            username: "alice".to_string(),
            password: alice_pw.clone(),
        })
        .await
        .unwrap();
    assert_eq!(
        alice_r
            .query("tenant_b_vault", Params::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    let docs = flatten_rows(alice_r.query("tenant_a_docs", Params::new()).await.unwrap());
    assert_eq!(docs[0].get("ssn").and_then(val_as_str), Some("[REDACTED]"));
    restored_full.shutdown_and_wait().await;

    // Targeted PITR restore preserves VDBSECC2 tenant & policy restrictions.
    restore_pitr(
        &bak_dir,
        &rst_pitr,
        Some(&bak_key),
        Some(&target_key),
        Some(bak_seq),
        false,
    )
    .unwrap();
    let restored_pitr = Engine::open(disk_cfg(&rst_pitr, target_key.clone(), false))
        .await
        .unwrap();
    assert_eq!(restored_pitr.security_catalog_version(), 2);
    let alice_p = restored_pitr
        .authenticate(Credentials {
            username: "alice".to_string(),
            password: alice_pw,
        })
        .await
        .unwrap();
    assert_eq!(
        alice_p
            .query("tenant_b_vault", Params::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    restored_pitr.shutdown_and_wait().await;

    // Downgrading backup's security_catalog.vdb to VDBSECC1 while backup marker is v2 fails closed.
    let fake_v1 = SecurityManager::new(SecurityConfig::default());
    fake_v1.bootstrap_owner("owner", &owner_pw).unwrap();
    fake_v1
        .save_encrypted_catalog(&bak_dir.join(SECURITY_CATALOG_FILE), &bak_key, 1)
        .unwrap();
    let rst_down = root.join("rst_downgrade");
    assert_eq!(
        restore_backup(
            &bak_dir,
            &rst_down,
            Some(&bak_key),
            Some(&target_key),
            false
        )
        .unwrap_err()
        .code,
        ErrorCode::UnsupportedVersion
    );
    assert!(!rst_down.exists());

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w69_tamper_truncation_missing_symlink_unknown_field_and_write_atomicity() {
    let root = make_temp_dir("negatives");
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let owner_pw = SecretString::new("OwnerNeg#2026!");
    let reader_pw = SecretString::new("ReaderNeg#2026!");

    let reader_principal;
    {
        let engine = Engine::open(disk_cfg(&db_dir, key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner_sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        reader_principal = owner_sess
            .create_user(
                "reader",
                &reader_pw,
                BTreeMap::from([("orders".to_string(), BTreeSet::from([Permission::Read]))]),
            )
            .unwrap();
        engine
            .assign_user_tenant_and_roles("reader", "tenant_a", BTreeSet::new())
            .unwrap();

        // Validation failure before commit MUST NOT mutate in-memory tenant mapping or gen.
        let gen_before = engine.security_catalog_generation();
        assert_eq!(
            engine
                .assign_user_tenant_and_roles("reader", "", BTreeSet::new())
                .unwrap_err()
                .code,
            ErrorCode::Corruption
        );
        assert_eq!(engine.security_catalog_generation(), gen_before);
        // Non-admin set_row_field_policy_as MUST return opaque forbidden and leave gen unchanged.
        let deny = engine
            .set_row_field_policy_as(&reader_principal, "orders", build_sample_policy())
            .unwrap_err();
        assert_eq!(deny.code, ErrorCode::Forbidden);
        assert_eq!(deny.message, "access denied");
        assert_eq!(engine.security_catalog_generation(), gen_before);
        engine.shutdown_and_wait().await;
    }

    let cat_path = db_dir.join(SECURITY_CATALOG_FILE);
    let marker_path = db_dir.join(SECURITY_CATALOG_INIT_MARKER);
    let good_cat = fs::read(&cat_path).unwrap();

    // 1. Single-byte ciphertext tamper.
    let mut tampered = good_cat.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x5a;
    fs::write(&cat_path, &tampered).unwrap();
    assert_eq!(
        Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );

    // 2. Truncated envelopes (header-only, partial nonce, header+nonce+4 bytes).
    for len in [4usize, 12, 20, 8 + 4 + 24 + 4] {
        fs::write(&cat_path, &good_cat[..len]).unwrap();
        assert_eq!(
            Engine::open(disk_cfg(&db_dir, key.clone(), false))
                .await
                .unwrap_err()
                .code,
            ErrorCode::Corruption
        );
    }

    // 3. Missing catalog when VDBSECC2 marker exists.
    fs::remove_file(&cat_path).unwrap();
    assert_eq!(
        Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );

    // 4. Corrupt marker bytes.
    fs::write(&cat_path, &good_cat).unwrap();
    fs::write(&marker_path, b"CORRUPT_MARKER\n").unwrap();
    assert_eq!(
        Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );
    fs::write(&marker_path, SECURITY_CATALOG_V2_MARKER_BYTES).unwrap();

    // 5. Symlinks at catalog or marker path fail closed with Forbidden.
    #[cfg(unix)]
    {
        let real_cat = root.join("real_cat.vdb");
        fs::write(&real_cat, &good_cat).unwrap();
        fs::remove_file(&cat_path).unwrap();
        std::os::unix::fs::symlink(&real_cat, &cat_path).unwrap();
        assert_eq!(
            Engine::open(disk_cfg(&db_dir, key.clone(), false))
                .await
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );
        fs::remove_file(&cat_path).unwrap();
        fs::write(&cat_path, &good_cat).unwrap();

        let real_marker = root.join("real_marker");
        fs::write(&real_marker, SECURITY_CATALOG_V2_MARKER_BYTES).unwrap();
        fs::remove_file(&marker_path).unwrap();
        std::os::unix::fs::symlink(&real_marker, &marker_path).unwrap();
        assert_eq!(
            Engine::open(disk_cfg(&db_dir, key.clone(), false))
                .await
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );
        fs::remove_file(&marker_path).unwrap();
        fs::write(&marker_path, SECURITY_CATALOG_V2_MARKER_BYTES).unwrap();
    }

    // 6. Unknown JSON field sealed inside valid VDBSECC2 AEAD envelope fails closed.
    let bad_json = br#"{"format_version":2,"generation":99,"users":{},"tenancy":{"tenant_by_user":{},"roles_by_user":{},"collection_tenants":{}},"row_policies":{},"oidc":null,"extra_bad":1}"#;
    let cipher = AeadCipher::new(&key);
    let (nonce, ct) = cipher.seal(bad_json, SECURITY_CATALOG_V2_AAD).unwrap();
    let mut env = Vec::new();
    env.extend_from_slice(SECURITY_CATALOG_V2_MAGIC);
    env.extend_from_slice(&SECURITY_CATALOG_V2_FORMAT_VERSION.to_le_bytes());
    env.extend_from_slice(&nonce);
    env.extend_from_slice(&ct);
    fs::write(&cat_path, env).unwrap();
    assert_eq!(
        Engine::open(disk_cfg(&db_dir, key, false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Corruption
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w69_oidc_secret_external_only_and_redaction() {
    let root = make_temp_dir("ext_oidc");
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let owner_pw = SecretString::new("OwnerExt#2026!");
    let oidc_secret = EncryptionKey::generate();
    let oidc_secret_b64 = encode_base64_std(oidc_secret.as_bytes());
    let oidc_cfg = OidcConfig {
        issuer: "https://idp.ext.test".to_string(),
        audience: "vartadb-ext".to_string(),
        hmac_secret: oidc_secret.clone(),
    };
    let verifier = OidcVerifier::new(oidc_cfg.clone());
    let role_grants_btree = BTreeMap::from([(
        "ext_role".to_string(),
        BTreeMap::from([("notes".to_string(), BTreeSet::from([Permission::Read]))]),
    )]);
    let role_grants_hash: HashMap<_, _> = role_grants_btree
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    // Verify Debug redaction across OidcConfig, OidcVerifier, ZeroizingString, PersistedOidcState.
    let z = ZeroizingString::new(oidc_secret_b64.clone());
    let persisted = PersistedOidcState::from_verifier(&verifier, role_grants_btree, false);
    for dbg in [
        format!("{oidc_cfg:?}"),
        format!("{verifier:?}"),
        format!("{z:?}"),
        format!("{persisted:?}"),
    ] {
        assert!(!dbg.contains(&oidc_secret_b64));
    }

    let make_ext_cfg = || {
        let mut cfg = disk_cfg(&db_dir, key.clone(), true);
        cfg.oidc_secret_external_only = true;
        cfg
    };

    {
        let engine = Engine::open(make_ext_cfg()).await.unwrap();
        engine.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner_sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner_sess
            .query("create collection notes", Params::new())
            .await
            .unwrap();
        owner_sess
            .query(r#"notes.insert({"_id":"n1","v":"ok"})"#, Params::new())
            .await
            .unwrap();
        engine
            .configure_oidc(verifier.clone(), role_grants_hash)
            .unwrap();

        // Works in-process immediately.
        let jwt = verifier
            .issue_hs256_token(&OidcClaims {
                sub: "ext_user".to_string(),
                iss: "https://idp.ext.test".to_string(),
                aud: "vartadb-ext".to_string(),
                exp: now_unix() + 300,
                tenant_id: "default".to_string(),
                roles: vec!["ext_role".to_string()],
            })
            .unwrap();
        assert!(engine.authenticate_oidc(&jwt, now_unix()).await.is_ok());

        // Catalog on disk stores issuer/audience/role_grants with hmac_secret_b64 = None.
        let loaded = SecurityManager::load_encrypted_catalog_v2(
            SecurityConfig::default(),
            &db_dir.join(SECURITY_CATALOG_FILE),
            &key,
        )
        .unwrap();
        let oidc_on_disk = loaded.extended.oidc.expect("oidc metadata persisted");
        assert!(oidc_on_disk.hmac_secret_b64.is_none());
        assert_eq!(oidc_on_disk.issuer, "https://idp.ext.test");
        assert!(oidc_on_disk.role_grants.contains_key("ext_role"));
        let audit_dbg = format!("{:?}", engine.audit_chain_entries().unwrap());
        assert!(!audit_dbg.contains(&oidc_secret_b64));
        engine.shutdown_and_wait().await;
    }

    // Reopen with default config (external_only=false): MUST still fail closed on OIDC until secret supplied.
    {
        let reopened = Engine::open(disk_cfg(&db_dir, key.clone(), false))
            .await
            .unwrap();
        let jwt = verifier
            .issue_hs256_token(&OidcClaims {
                sub: "ext_user".to_string(),
                iss: "https://idp.ext.test".to_string(),
                aud: "vartadb-ext".to_string(),
                exp: now_unix() + 300,
                tenant_id: "default".to_string(),
                roles: vec!["ext_role".to_string()],
            })
            .unwrap();
        assert_eq!(
            reopened
                .authenticate_oidc(&jwt, now_unix())
                .await
                .unwrap_err()
                .code,
            ErrorCode::Unauthenticated
        );

        // Intervening user creation MUST preserve pending OIDC metadata & role grants.
        let owner_sess = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner_sess
            .create_user(
                "helper",
                &SecretString::new("HelperPass#26!"),
                BTreeMap::new(),
            )
            .unwrap();

        reopened
            .supply_oidc_hmac_secret(oidc_secret.clone())
            .unwrap();
        let sess = reopened.authenticate_oidc(&jwt, now_unix()).await.unwrap();
        assert_eq!(
            flatten_rows(sess.query("notes", Params::new()).await.unwrap()).len(),
            1
        );

        // Another user save after external secret injection MUST NOT persist the secret to disk.
        owner_sess
            .create_user(
                "helper2",
                &SecretString::new("HelperPass2#26!"),
                BTreeMap::new(),
            )
            .unwrap();
        let loaded = SecurityManager::load_encrypted_catalog_v2(
            SecurityConfig::default(),
            &db_dir.join(SECURITY_CATALOG_FILE),
            &key,
        )
        .unwrap();
        assert!(loaded.extended.oidc.unwrap().hmac_secret_b64.is_none());
        reopened.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w69_concurrent_mutations_monotonic_generation_and_no_tmp_leftovers() {
    let root = make_temp_dir("concurrent");
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let owner_pw = SecretString::new("OwnerConc#2026!");

    let engine = Engine::open(disk_cfg(&db_dir, key.clone(), true))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &owner_pw).unwrap();
    let start_gen = engine.security_catalog_generation();

    let mut handles = Vec::new();
    for i in 0..16usize {
        let eng = engine.clone();
        handles.push(tokio::spawn(async move {
            eng.set_collection_tenant(&format!("coll_{i}"), &format!("tenant_{}", i % 4))
                .unwrap();
            eng.set_row_field_policy(
                &format!("coll_{i}"),
                RowFieldPolicy {
                    owner_field: Some("owner".to_string()),
                    row_exempt_roles: BTreeSet::new(),
                    field_masks: BTreeMap::new(),
                },
            )
            .unwrap();
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    // Exactly 16 * 2 serialized writes -> no lost generation increments!
    assert_eq!(engine.security_catalog_generation(), start_gen + 32);

    // No leftover temp files after successful saves.
    for entry in fs::read_dir(&db_dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        assert!(
            !name.starts_with(".security_catalog.vdb.tmp."),
            "unexpected leftover temp file: {name}"
        );
    }
    engine.shutdown_and_wait().await;
    drop(engine);

    // Reopen confirms all 16 collection policies survived.
    let reopened = Engine::open(disk_cfg(&db_dir, key, false)).await.unwrap();
    for i in 0..16usize {
        assert!(reopened
            .is_protected_collection(&format!("coll_{i}"))
            .unwrap());
    }
    reopened.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
