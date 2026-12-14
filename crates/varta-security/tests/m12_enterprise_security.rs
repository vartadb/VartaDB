//! M12 integration tests: envelope encryption & online KEK rotation, multi-tenancy
//! & quotas, mTLS/OIDC verification, row/field masking, and hash-chained audit logs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use varta_security::{
    ChainedAuditLog, EncryptionKey, KeyHierarchy, MaskRule, MtlsIdentityMap, MtlsServiceIdentity,
    OidcClaims, OidcConfig, OidcVerifier, Permission, RowFieldPolicy, TenantManager, TenantQuota,
};
use varta_types::{ErrorCode, Value};

#[test]
fn envelope_encryption_and_online_kek_rotation() {
    let kek_v1 = EncryptionKey::generate();
    let mut hierarchy = KeyHierarchy::new(kek_v1);
    assert_eq!(hierarchy.active_version(), 1);

    let dek_a = EncryptionKey::generate();
    let dek_b = EncryptionKey::generate();
    let mut wrapped = vec![
        hierarchy.wrap_dek("seg_0001", &dek_a).unwrap(),
        hierarchy.wrap_dek("wal_0001", &dek_b).unwrap(),
    ];

    assert_eq!(
        hierarchy.unwrap_dek(&wrapped[0]).unwrap().as_bytes(),
        dek_a.as_bytes()
    );

    // Online rotate to v2 and retire v1.
    let kek_v2 = EncryptionKey::generate();
    let new_ver = hierarchy.rotate_kek(kek_v2, &mut wrapped, true).unwrap();
    assert_eq!(new_ver, 2);
    assert_eq!(wrapped[0].kek_version, 2);
    assert_eq!(
        hierarchy.unwrap_dek(&wrapped[0]).unwrap().as_bytes(),
        dek_a.as_bytes()
    );
    assert_eq!(
        hierarchy.unwrap_dek(&wrapped[1]).unwrap().as_bytes(),
        dek_b.as_bytes()
    );

    // Retired v1 envelope is rejected if an old unrotated envelope is presented.
    let mut stale = wrapped[0].clone();
    stale.kek_version = 1;
    assert_eq!(
        hierarchy.unwrap_dek(&stale).unwrap_err().code,
        ErrorCode::Unauthenticated
    );
}

#[test]
fn tenant_isolation_and_per_tenant_quotas() {
    let mgr = TenantManager::new();
    mgr.register_tenant(
        "tenant_a",
        TenantQuota {
            max_collections: 2,
            max_storage_bytes: 1024,
            max_concurrent_queries: 1,
        },
    )
    .unwrap();
    mgr.register_tenant("tenant_b", TenantQuota::default())
        .unwrap();

    // Cross-tenant access denied for non-admin, allowed for global admin.
    assert!(TenantManager::authorize_tenant_access("tenant_a", "tenant_a", false).is_ok());
    assert_eq!(
        TenantManager::authorize_tenant_access("tenant_a", "tenant_b", false)
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert!(TenantManager::authorize_tenant_access("tenant_a", "tenant_b", true).is_ok());

    // Collection quota enforcement.
    mgr.reserve_collection("tenant_a").unwrap();
    mgr.reserve_collection("tenant_a").unwrap();
    assert_eq!(
        mgr.reserve_collection("tenant_a").unwrap_err().code,
        ErrorCode::ResourceLimit
    );

    // Storage quota enforcement.
    mgr.reserve_storage("tenant_a", 600).unwrap();
    assert_eq!(
        mgr.reserve_storage("tenant_a", 500).unwrap_err().code,
        ErrorCode::ResourceLimit
    );

    // Concurrent query slot enforcement + RAII release.
    let slot = mgr.acquire_query_slot("tenant_a").unwrap();
    assert_eq!(
        mgr.acquire_query_slot("tenant_a").unwrap_err().code,
        ErrorCode::ResourceLimit
    );
    drop(slot);
    assert!(mgr.acquire_query_slot("tenant_a").is_ok());
}

#[test]
fn mtls_identity_map_and_oidc_jwt_verification() {
    let mut mtls = MtlsIdentityMap::new();
    let mut grants = BTreeMap::new();
    let mut perms = BTreeSet::new();
    perms.insert(Permission::Read);
    grants.insert("metrics".to_string(), perms);
    mtls.register(
        "svc-billing.internal",
        MtlsServiceIdentity {
            username: "svc-billing".to_string(),
            tenant_id: "tenant_a".to_string(),
            grants,
        },
    );
    assert_eq!(
        mtls.resolve("svc-billing.internal").unwrap().username,
        "svc-billing"
    );
    assert_eq!(
        mtls.resolve("unknown.internal").unwrap_err().code,
        ErrorCode::Unauthenticated
    );

    let verifier = OidcVerifier::new(OidcConfig {
        issuer: "https://auth.example.com".to_string(),
        audience: "vartadb".to_string(),
        hmac_secret: EncryptionKey::generate(),
    });
    let claims = OidcClaims {
        sub: "user-42".to_string(),
        iss: "https://auth.example.com".to_string(),
        aud: "vartadb".to_string(),
        exp: 2_000_000_000,
        tenant_id: "tenant_a".to_string(),
        roles: vec!["analyst".to_string()],
    };
    let jwt = verifier.issue_hs256_token(&claims).unwrap();
    let verified = verifier.verify_token(&jwt, 1_700_000_000).unwrap();
    assert_eq!(verified.sub, "user-42");

    // Expired token rejected.
    assert_eq!(
        verifier.verify_token(&jwt, 2_000_000_001).unwrap_err().code,
        ErrorCode::Unauthenticated
    );
    // Tampered token rejected.
    let tampered = format!("{jwt}x");
    assert_eq!(
        verifier
            .verify_token(&tampered, 1_700_000_000)
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );
}

#[test]
fn row_field_masking_and_tamper_evident_chained_audit() {
    let mut row_exempt = BTreeSet::new();
    row_exempt.insert("admin".to_string());
    let mut email_exempt = BTreeSet::new();
    email_exempt.insert("admin".to_string());

    let mut field_masks = BTreeMap::new();
    field_masks.insert("email".to_string(), (email_exempt, MaskRule::PartialEmail));
    field_masks.insert("ssn".to_string(), (BTreeSet::new(), MaskRule::Redact));

    let policy = RowFieldPolicy {
        owner_field: Some("owner".to_string()),
        row_exempt_roles: row_exempt,
        field_masks,
    };

    let mut alice_row = BTreeMap::new();
    alice_row.insert("owner".to_string(), Value::String("alice".to_string()));
    alice_row.insert(
        "email".to_string(),
        Value::String("alice@example.com".to_string()),
    );
    alice_row.insert("ssn".to_string(), Value::String("123-45-6789".to_string()));

    let member_roles = BTreeSet::new();
    // Bob cannot see Alice's row.
    let mut bob_view = alice_row.clone();
    assert!(!policy.apply_to_row(&mut bob_view, "bob", &member_roles));

    // Alice sees her row, but email is partially masked and ssn is redacted.
    let mut alice_view = alice_row.clone();
    assert!(policy.apply_to_row(&mut alice_view, "alice", &member_roles));
    assert_eq!(
        alice_view.get("email"),
        Some(&Value::String("a***@example.com".to_string()))
    );
    assert_eq!(
        alice_view.get("ssn"),
        Some(&Value::String("[REDACTED]".to_string()))
    );

    // Chained audit log verifies cleanly, then detects tampering.
    let audit = ChainedAuditLog::new();
    audit
        .append(
            "alice",
            "tenant_a",
            "query",
            Some("users".to_string()),
            "allow",
            "r1",
            "ok",
        )
        .unwrap();
    audit
        .append(
            "bob",
            "tenant_a",
            "query",
            Some("users".to_string()),
            "deny",
            "r2",
            "forbidden",
        )
        .unwrap();
    assert!(audit.verify_chain().is_ok());

    audit.tamper_for_test(0, "tampered");
    assert_eq!(
        audit.verify_chain().unwrap_err().code,
        ErrorCode::Corruption
    );

    // Bounded ring retention preserves cryptographic chain linkage across evictions.
    let bounded = ChainedAuditLog::with_max_entries(4);
    for i in 1..=10u64 {
        bounded
            .append(
                "alice",
                "tenant_a",
                "query",
                Some("users".to_string()),
                "allow",
                format!("r{i}"),
                "ok",
            )
            .unwrap();
    }
    let retained = bounded.entries().unwrap();
    assert_eq!(retained.len(), 4);
    assert_eq!(retained[0].seq, 7);
    assert_eq!(retained[3].seq, 10);
    assert!(bounded.verify_chain().is_ok());
    bounded.tamper_for_test(1, "tampered");
    assert_eq!(
        bounded.verify_chain().unwrap_err().code,
        ErrorCode::Corruption
    );
}
