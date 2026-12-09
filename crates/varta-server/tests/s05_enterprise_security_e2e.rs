#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{SystemTime, UNIX_EPOCH};

use rcgen::generate_simple_self_signed;
use varta_client::VartaClient;
use varta_core::{Engine, EngineConfig};
use varta_protocol::{QueryLanguage, QueryResponse};
use varta_query::Params;
use varta_security::{
    Credentials, EncryptionKey, MaskRule, OidcClaims, OidcConfig, OidcVerifier, Permission,
    RowFieldPolicy, SecretString, TenantQuota,
};
use varta_server::{start_server, ServerConfig};
use varta_types::ErrorCode;

fn generate_test_tls() -> (Vec<u8>, Vec<u8>) {
    let cert = generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
        .expect("generate self-signed cert");
    (
        cert.cert.pem().into_bytes(),
        cert.key_pair.serialize_pem().into_bytes(),
    )
}

#[tokio::test]
async fn s05_e2e_oidc_tenant_isolation_masking_predicate_and_cdc() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let owner_pass = SecretString::new("owner-s05-pass".to_string());
    engine.bootstrap_owner("owner", &owner_pass).unwrap();
    let owner_session = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pass,
        })
        .await
        .unwrap();

    // Register tenants & assign collections
    engine
        .register_tenant(
            "tenant_a",
            TenantQuota {
                max_collections: 10,
                max_storage_bytes: 1024 * 1024,
                max_concurrent_queries: 4,
            },
        )
        .unwrap();
    engine
        .register_tenant("tenant_b", TenantQuota::default())
        .unwrap();

    owner_session
        .query("create collection tenant_a_orders", Params::new())
        .await
        .unwrap();
    owner_session
        .query("create collection tenant_b_data", Params::new())
        .await
        .unwrap();
    engine
        .set_collection_tenant("tenant_a_orders", "tenant_a")
        .unwrap();
    engine
        .set_collection_tenant("tenant_b_data", "tenant_b")
        .unwrap();

    // Insert alice and bob rows into tenant_a_orders + secret row into tenant_b_data
    owner_session
        .query(
            r#"tenant_a_orders.insert({"_id": "o1", "owner": "alice", "email": "alice@corp.com", "secret_note": "alpha", "amount": 100})"#,
            Params::new(),
        )
        .await
        .unwrap();
    owner_session
        .query(
            r#"tenant_a_orders.insert({"_id": "o2", "owner": "bob", "email": "bob@corp.com", "secret_note": "beta", "amount": 200})"#,
            Params::new(),
        )
        .await
        .unwrap();
    owner_session
        .query(
            r#"tenant_b_data.insert({"_id": "b1", "secret": "tenant-b-only"})"#,
            Params::new(),
        )
        .await
        .unwrap();

    // Attach RowFieldPolicy to tenant_a_orders
    let mut masks = BTreeMap::new();
    masks.insert(
        "email".to_string(),
        (
            BTreeSet::from(["admin".to_string()]),
            MaskRule::PartialEmail,
        ),
    );
    masks.insert(
        "secret_note".to_string(),
        (BTreeSet::from(["admin".to_string()]), MaskRule::Redact),
    );
    engine
        .set_row_field_policy(
            "tenant_a_orders",
            RowFieldPolicy {
                owner_field: Some("owner".to_string()),
                row_exempt_roles: BTreeSet::from(["admin".to_string()]),
                field_masks: masks,
            },
        )
        .unwrap();

    // Configure OIDC HS256 verifier
    let verifier = OidcVerifier::new(OidcConfig {
        issuer: "https://idp.vartadb.test".to_string(),
        audience: "vartadb-api".to_string(),
        hmac_secret: EncryptionKey::generate(),
    });
    let mut role_grants = HashMap::new();
    let mut analyst_perms = BTreeMap::new();
    analyst_perms.insert(
        "tenant_a_orders".to_string(),
        BTreeSet::from([Permission::Read]),
    );
    analyst_perms.insert(
        "tenant_b_data".to_string(),
        BTreeSet::from([Permission::Read]),
    );
    role_grants.insert("analyst".to_string(), analyst_perms);
    engine
        .configure_oidc(verifier.clone(), role_grants)
        .unwrap();

    // Start TLS server
    let (cert_pem, key_pem) = generate_test_tls();
    let mut server = start_server(
        engine.clone(),
        ServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            tls_cert_pem: Some(cert_pem.clone()),
            tls_key_pem: Some(key_pem),
            ..ServerConfig::default()
        },
    )
    .await
    .unwrap();
    let base_url = format!("https://{}", server.local_addr);

    let mut client = VartaClient::connect(&base_url, Some(&cert_pem)).unwrap();

    // 1. Negative: forged alg=none JWT rejected
    let alg_none_jwt = "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJzdWIiOiJhbGljZSIsImlzcyI6Imh0dHBzOi8vaWRwLnZhcnRhZGIudGVzdCIsImF1ZCI6InZhcnRhZGItYXBpIiwiZXhwIjo5OTk5OTk5OTk5LCJ0ZW5hbnRfaWQiOiJ0ZW5hbnRfYSIsInJvbGVzIjpbImFuYWx5c3QiXX0.";
    let err_none = client.login_oidc(alg_none_jwt).await.unwrap_err();
    assert_eq!(err_none.code, ErrorCode::Unauthenticated);

    // 2. Positive: valid HS256 OIDC JWT for alice (tenant_a, analyst)
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let valid_jwt = verifier
        .issue_hs256_token(&OidcClaims {
            sub: "alice".to_string(),
            iss: "https://idp.vartadb.test".to_string(),
            aud: "vartadb-api".to_string(),
            exp: now + 300,
            tenant_id: "tenant_a".to_string(),
            roles: vec!["analyst".to_string()],
        })
        .unwrap();
    let login_resp = client.login_oidc(&valid_jwt).await.unwrap();
    assert_eq!(login_resp.username, "alice");

    // 3. Cross-tenant access denied even if RBAC had read grant (VartaQL and SQL)
    let cross_vql = client
        .query("tenant_b_data", BTreeMap::new())
        .await
        .unwrap_err();
    assert_eq!(cross_vql.code, ErrorCode::Forbidden);
    let cross_sql = client
        .query_with_language(
            "SELECT * FROM tenant_b_data;",
            BTreeMap::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(cross_sql.code, ErrorCode::Forbidden);

    // 4. Row & field masking on tenant_a_orders: alice only sees o1, with masked email & secret_note
    let rows_resp = client
        .query("tenant_a_orders", BTreeMap::new())
        .await
        .unwrap();
    match rows_resp {
        QueryResponse::Rows { rows, total_rows } => {
            assert_eq!(total_rows, 1);
            assert_eq!(rows[0].get("_id").and_then(|v| v.as_str()), Some("o1"));
            assert_eq!(
                rows[0].get("email").and_then(|v| v.as_str()),
                Some("a***@corp.com")
            );
            assert_eq!(
                rows[0].get("secret_note").and_then(|v| v.as_str()),
                Some("[REDACTED]")
            );
        }
        _ => panic!("expected rows"),
    }

    // 5. Predicate/sort oracle protection on masked fields (VartaQL and SQL)
    let pred_vql = client
        .query(
            r#"tenant_a_orders.where(email == "bob@corp.com")"#,
            BTreeMap::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(pred_vql.code, ErrorCode::Forbidden);
    let sort_sql = client
        .query_with_language(
            "SELECT amount FROM tenant_a_orders ORDER BY secret_note DESC;",
            BTreeMap::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(sort_sql.code, ErrorCode::Forbidden);

    // 6. CDC enforces tenant isolation + row/field masking
    let cdc = client.cdc(0, 50).await.unwrap();
    assert_eq!(cdc.events.len(), 1);
    assert_eq!(cdc.events[0].collection, "tenant_a_orders");
    assert_eq!(cdc.events[0].id, "o1");
    let cdc_doc = cdc.events[0].doc.as_ref().unwrap();
    assert_eq!(
        cdc_doc.get("secret_note").and_then(|v| v.as_str()),
        Some("[REDACTED]")
    );

    // 7. Chained audit log integrity verified
    engine.verify_audit_chain().unwrap();
    assert!(!engine.audit_chain_entries().unwrap().is_empty());

    server.shutdown();
}
