//! Identities, RBAC permissions, cryptographic primitives integration, and audit logging.

#![forbid(unsafe_code)]

pub mod auth;
pub mod crypto;
pub mod enterprise;

pub use auth::{
    AuditEvent, AuthToken, Credentials, Permission, Principal, SecretString, SecurityConfig,
    SecurityManager,
};
pub use crypto::{AeadCipher, EncryptionKey, KEY_LEN, NONCE_LEN};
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
}
