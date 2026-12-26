//! Identities, RBAC permissions, cryptographic primitives integration, and audit logging.

#![forbid(unsafe_code)]

pub mod auth;
pub mod catalog;
pub mod crypto;
pub mod enterprise;

pub use auth::{
    AuditEvent, AuthToken, Credentials, Permission, Principal, SecretString, SecurityConfig,
    SecurityManager,
};
pub use catalog::{
    CatalogUserEntry, SecurityCatalogSnapshot, SECURITY_CATALOG_AAD,
    SECURITY_CATALOG_FORMAT_VERSION, SECURITY_CATALOG_MAGIC,
};
pub use crypto::{try_fill_os_random, AeadCipher, EncryptionKey, KEY_LEN, NONCE_LEN};
pub use enterprise::{
    decode_audit_segment_bytes, sha256_hex, AuditConfig, AuditDurabilityMode, AuditStats,
    AuditSyncPolicy, ChainedAuditEntry, ChainedAuditLog, KeyHierarchy, MaskRule, MtlsIdentityMap,
    MtlsServiceIdentity, OidcClaims, OidcConfig, OidcVerifier, RowFieldPolicy, TenantManager,
    TenantQueryGuard, TenantQuota, TenantUsage, WrappedDek,
};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::fs;

    use varta_types::ErrorCode;

    use super::*;

    #[test]
    fn aead_seal_open_and_tamper_detection() {
        let key = EncryptionKey::generate();
        let wrong_key = EncryptionKey::generate();
        let cipher = AeadCipher::new(&key);
        let wrong_cipher = AeadCipher::new(&wrong_key);

        let plaintext = b"SECRET_SENTINEL_PAYLOAD";
        let aad = b"VDBW:1:42";
        let (nonce, mut ct) = cipher.seal(plaintext, aad).expect("seal");

        assert_ne!(ct.as_slice(), plaintext);
        let opened = cipher.open(&nonce, &ct, aad).expect("open");
        assert_eq!(opened, plaintext);

        // Wrong key fails closed
        assert_eq!(
            wrong_cipher.open(&nonce, &ct, aad).unwrap_err().code,
            ErrorCode::Corruption
        );

        // Wrong AAD fails closed
        assert_eq!(
            cipher.open(&nonce, &ct, b"VDBW:1:43").unwrap_err().code,
            ErrorCode::Corruption
        );

        // Tampered ciphertext fails closed
        ct[0] ^= 0xff;
        assert_eq!(
            cipher.open(&nonce, &ct, aad).unwrap_err().code,
            ErrorCode::Corruption
        );
    }

    #[test]
    fn try_fill_os_random_returns_distinct_nonzero_bytes() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        try_fill_os_random(&mut a).expect("os random a");
        try_fill_os_random(&mut b).expect("os random b");
        assert_ne!(a, [0u8; 32]);
        assert_ne!(b, [0u8; 32]);
        assert_ne!(a, b);
    }

    #[cfg(unix)]
    #[test]
    fn key_file_permission_and_symlink_checks() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("varta_key_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("mkdir");

        let key_path = dir.join("master.key");
        let key = EncryptionKey::generate();
        fs::write(&key_path, key.as_bytes()).expect("write key");

        // World-readable 0644 must be rejected
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).expect("chmod 644");
        assert_eq!(
            EncryptionKey::load_from_file(&key_path).unwrap_err().code,
            ErrorCode::Forbidden
        );

        // Restrictive 0600 succeeds
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).expect("chmod 600");
        let loaded = EncryptionKey::load_from_file(&key_path).expect("load 600");
        assert_eq!(loaded.as_bytes(), key.as_bytes());

        // Symlink must be rejected
        let link_path = dir.join("master.link");
        std::os::unix::fs::symlink(&key_path, &link_path).expect("symlink");
        assert_eq!(
            EncryptionKey::load_from_file(&link_path).unwrap_err().code,
            ErrorCode::Forbidden
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rbac_token_expiry_revocation_and_login_throttling() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::time::Duration;

        let sec = SecurityManager::new(SecurityConfig {
            token_ttl: Duration::from_secs(5),
            max_failed_logins: 2,
            lockout_duration: Duration::from_secs(10),
        });

        let owner_pw = SecretString::new("StrongPass!123");
        let owner = sec
            .bootstrap_owner("admin", &owner_pw)
            .expect("bootstrap owner");
        // Second bootstrap forbidden
        assert_eq!(
            sec.bootstrap_owner("admin2", &owner_pw).unwrap_err().code,
            ErrorCode::AlreadyExists
        );

        let (_p, token) = sec
            .authenticate(
                &Credentials {
                    username: "admin".to_string(),
                    password: owner_pw.clone(),
                },
                "req-1",
            )
            .expect("login");

        // Debug redaction check
        assert!(!format!("{token:?}").contains(token.expose()));
        assert!(!format!("{owner_pw:?}").contains("StrongPass"));

        // Valid token works, then revoke denies it
        assert!(sec.validate_token(&token).is_ok());
        sec.revoke_token(&token, "req-2").expect("revoke");
        assert_eq!(
            sec.validate_token(&token).unwrap_err().code,
            ErrorCode::Unauthenticated
        );

        // Create read-only user on "users"
        let mut grants = BTreeMap::new();
        let mut perms = BTreeSet::new();
        perms.insert(Permission::Read);
        grants.insert("users".to_string(), perms);
        let reader_pw = SecretString::new("ReaderPass!123");
        let reader = sec
            .create_user(&owner, "reader", &reader_pw, grants, "req-3")
            .expect("create reader");
        assert!(reader.require(Permission::Read, "users").is_ok());
        assert_eq!(
            reader.require(Permission::Write, "users").unwrap_err().code,
            ErrorCode::Forbidden
        );
        assert_eq!(
            reader.require(Permission::Read, "orders").unwrap_err().code,
            ErrorCode::Forbidden
        );

        // Login throttling after max_failed_logins
        let bad = Credentials {
            username: "reader".to_string(),
            password: SecretString::new("WrongPass!"),
        };
        assert_eq!(
            sec.authenticate(&bad, "req-4").unwrap_err().code,
            ErrorCode::Unauthenticated
        );
        assert_eq!(
            sec.authenticate(&bad, "req-5").unwrap_err().code,
            ErrorCode::Unauthenticated
        );
        assert_eq!(
            sec.authenticate(&bad, "req-6").unwrap_err().code,
            ErrorCode::ResourceLimit
        );

        // Audit log contains events without passwords
        let events = sec.audit_events(&owner).expect("audit");
        assert!(!events.is_empty());
        let serialized = format!("{events:?}");
        assert!(!serialized.contains("StrongPass"));
        assert!(!serialized.contains("ReaderPass"));
    }

    #[test]
    fn encrypted_security_catalog_roundtrip_rotation_disable_and_tamper() {
        use std::collections::{BTreeMap, BTreeSet};

        let dir = std::env::temp_dir().join(format!("varta_sec_cat_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("mkdir");
        let cat_path = dir.join("security_catalog.vdb");
        let key = EncryptionKey::generate();
        let wrong_key = EncryptionKey::generate();

        let sec = SecurityManager::new(SecurityConfig::default());
        let owner_pw = SecretString::new("OwnerPass!2026");
        let owner = sec.bootstrap_owner("owner", &owner_pw).expect("owner");
        let (_p, owner_tok) = sec
            .authenticate(
                &Credentials {
                    username: "owner".to_string(),
                    password: owner_pw.clone(),
                },
                "login-1",
            )
            .expect("owner login");

        let mut grants = BTreeMap::new();
        let mut perms = BTreeSet::new();
        perms.insert(Permission::Read);
        grants.insert("devices".to_string(), perms);
        let alice_pw = SecretString::new("AliceOld!1234");
        let alice_new_pw = SecretString::new("AliceNew!5678");
        sec.create_user(&owner, "alice", &alice_pw, grants, "create-alice")
            .expect("create alice");

        // Disable alice and verify login fails closed immediately
        let (_ap, alice_tok) = sec
            .authenticate(
                &Credentials {
                    username: "alice".to_string(),
                    password: alice_pw.clone(),
                },
                "alice-login",
            )
            .expect("alice login");
        sec.disable_user(&owner, "alice", "disable-alice")
            .expect("disable");
        assert!(sec.validate_token(&alice_tok).is_err());
        assert!(sec
            .authenticate(
                &Credentials {
                    username: "alice".to_string(),
                    password: alice_pw.clone(),
                },
                "alice-denied"
            )
            .is_err());

        // Rotate owner password; old token revoked immediately
        let owner_pw2 = SecretString::new("OwnerPassV2!26");
        sec.rotate_password(&owner, "owner", &owner_pw2, "rotate-owner")
            .expect("rotate owner");
        assert!(sec.validate_token(&owner_tok).is_err());

        // Save encrypted catalog and verify plaintext passwords never appear on disk
        sec.save_encrypted_catalog(&cat_path, &key, 7)
            .expect("save catalog");
        let raw_bytes = fs::read(&cat_path).expect("read raw");
        let raw_lossy = String::from_utf8_lossy(&raw_bytes);
        assert!(!raw_lossy.contains("OwnerPass"));
        assert!(!raw_lossy.contains("AliceOld"));
        assert!(!raw_lossy.contains("argon2"));

        // Wrong key fails closed
        assert_eq!(
            SecurityManager::load_encrypted_catalog(
                SecurityConfig::default(),
                &cat_path,
                &wrong_key
            )
            .unwrap_err()
            .code,
            ErrorCode::Corruption
        );

        // Symlink fails closed
        #[cfg(unix)]
        {
            let link_path = dir.join("sec_link.vdb");
            std::os::unix::fs::symlink(&cat_path, &link_path).expect("symlink");
            assert_eq!(
                SecurityManager::load_encrypted_catalog(
                    SecurityConfig::default(),
                    &link_path,
                    &key
                )
                .unwrap_err()
                .code,
                ErrorCode::Forbidden
            );
        }

        // Reload into fresh authoritative manager; generation & disabled state preserved
        let (reloaded, gen) =
            SecurityManager::load_encrypted_catalog(SecurityConfig::default(), &cat_path, &key)
                .expect("reload");
        assert_eq!(gen, 7);
        // Second bootstrap refused after restore
        assert_eq!(
            reloaded
                .bootstrap_owner("rogue", &owner_pw2)
                .unwrap_err()
                .code,
            ErrorCode::AlreadyExists
        );
        // Old owner password rejected, new password accepted
        assert!(reloaded
            .authenticate(
                &Credentials {
                    username: "owner".to_string(),
                    password: owner_pw,
                },
                "old-owner"
            )
            .is_err());
        let (reloaded_owner, _) = reloaded
            .authenticate(
                &Credentials {
                    username: "owner".to_string(),
                    password: owner_pw2,
                },
                "new-owner",
            )
            .expect("new owner login");
        // Disabled user remains disabled across reload; re-enable + rotate works
        assert!(reloaded
            .authenticate(
                &Credentials {
                    username: "alice".to_string(),
                    password: alice_pw,
                },
                "alice-still-disabled"
            )
            .is_err());
        reloaded
            .enable_user(&reloaded_owner, "alice", "enable-alice")
            .expect("enable");
        reloaded
            .rotate_password(&reloaded_owner, "alice", &alice_new_pw, "rotate-alice")
            .expect("rotate alice");
        assert!(reloaded
            .authenticate(
                &Credentials {
                    username: "alice".to_string(),
                    password: alice_new_pw,
                },
                "alice-new-ok"
            )
            .is_ok());

        // Single-byte tamper fails closed
        let mut tampered = raw_bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        let bad_path = dir.join("tampered.vdb");
        fs::write(&bad_path, &tampered).expect("write tampered");
        assert_eq!(
            SecurityManager::load_encrypted_catalog(SecurityConfig::default(), &bad_path, &key)
                .unwrap_err()
                .code,
            ErrorCode::Corruption
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
