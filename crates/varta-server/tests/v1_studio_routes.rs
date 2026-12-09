#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use tower_service::Service;
use varta_core::{Engine, EngineConfig};
use varta_protocol::{
    AdminAuditResponse, AdminUsersResponse, CapabilitiesResponse, CatalogResponse,
    ContractsListResponse, LoginResponse, QueryLanguage,
};
use varta_query::Params;
use varta_security::{Credentials, Permission, SecretString};
use varta_server::build_router_with_backup_root;
use varta_types::Limits;

async fn call_json<T: serde::de::DeserializeOwned>(
    router: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, Option<T>, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req_body = if let Some(json) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(serde_json::to_vec(&json).unwrap())
    } else {
        Body::empty()
    };
    let req = builder.body(req_body).unwrap();
    let resp = router.clone().call(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    let parsed = if status.is_success() && !bytes.is_empty() {
        serde_json::from_slice::<T>(&bytes).ok()
    } else {
        None
    };
    (status, parsed, bytes)
}

#[tokio::test]
async fn v1_studio_routes_positive_and_negative_matrix() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "varta_v1_studio_routes_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let owner_pass = SecretString::new("OwnerPass123!".to_string());
    engine.bootstrap_owner("owner", &owner_pass).unwrap();
    let owner_session = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pass,
        })
        .await
        .unwrap();

    owner_session
        .query("create collection orders", Params::new())
        .await
        .unwrap();

    // Create a read-only user to verify RBAC enforcement on admin endpoints
    let mut reader_grants = BTreeMap::new();
    let mut read_only = BTreeSet::new();
    read_only.insert(Permission::Read);
    reader_grants.insert("orders".to_string(), read_only);
    owner_session
        .create_user(
            "reader".to_string(),
            &SecretString::new("ReaderPass123!".to_string()),
            reader_grants,
        )
        .unwrap();

    let router = build_router_with_backup_root(
        engine,
        Limits::default(),
        2 * 1024 * 1024,
        Some(tmp_dir.clone()),
    );

    // 1. Positive: GET /v1/capabilities (unauthenticated)
    let (status, caps, _) =
        call_json::<CapabilitiesResponse>(&router, Method::GET, "/v1/capabilities", None, None)
            .await;
    assert_eq!(status, StatusCode::OK);
    let caps = caps.expect("capabilities payload");
    assert!(caps.languages.contains(&QueryLanguage::VartaQl));
    assert!(caps.languages.contains(&QueryLanguage::Sql));
    assert!(caps.admin_backup_restore);
    assert!(caps.query_contracts);
    assert!(caps.guarded_mutations);
    assert!(caps.drop_collection);

    // 2. Negative: unauthenticated /v1/catalog & /v1/admin/users -> 401
    let (status, _, _) =
        call_json::<serde_json::Value>(&router, Method::GET, "/v1/catalog", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) =
        call_json::<serde_json::Value>(&router, Method::GET, "/v1/admin/users", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 3. Positive: POST /v1/auth/login as owner
    let (status, owner_login, _) = call_json::<LoginResponse>(
        &router,
        Method::POST,
        "/v1/auth/login",
        None,
        Some(serde_json::json!({
            "username": "owner",
            "password": "OwnerPass123!"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let owner_token = owner_login.expect("owner login").token;

    // 4. Positive: GET /v1/catalog returns created collection metadata
    let (status, catalog, _) = call_json::<CatalogResponse>(
        &router,
        Method::GET,
        "/v1/catalog",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let catalog = catalog.expect("catalog payload");
    assert!(catalog.collections.iter().any(|c| c.name == "orders"));

    // 5. Positive: GET /v1/admin/users lists owner + created reader user
    let (status, users, _) = call_json::<AdminUsersResponse>(
        &router,
        Method::GET,
        "/v1/admin/users",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let users = users.expect("users payload");
    assert!(users.users.iter().any(|u| u.username == "owner"));
    assert!(users.users.iter().any(|u| u.username == "reader"));

    // 6. Positive: GET /v1/admin/audit returns audit entries
    let (status, audit, _) = call_json::<AdminAuditResponse>(
        &router,
        Method::GET,
        "/v1/admin/audit?limit=50",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let audit = audit.expect("audit payload");
    assert!(audit.chain_valid);
    assert!(!audit.entries.is_empty());

    // 7. Positive: GET /v1/contracts returns list
    let (status, contracts, _) = call_json::<ContractsListResponse>(
        &router,
        Method::GET,
        "/v1/contracts",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let _contracts = contracts.expect("contracts payload");

    // 8. Positive: POST /v1/mutations/policy/{collection} enables guarded mutation policy
    let (status, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/mutations/policy/orders",
        Some(&owner_token),
        Some(serde_json::json!({ "required": true })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // 9. Negative: non-admin reader -> 403 Forbidden on /v1/admin/users & /v1/admin/audit
    let (status, reader_login, _) = call_json::<LoginResponse>(
        &router,
        Method::POST,
        "/v1/auth/login",
        None,
        Some(serde_json::json!({
            "username": "reader",
            "password": "ReaderPass123!"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reader_token = reader_login.expect("reader login").token;

    let (status, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::GET,
        "/v1/admin/users",
        Some(&reader_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::GET,
        "/v1/admin/audit",
        Some(&reader_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 10. Negative: POST /v1/admin/backup with path-traversal label -> 400 Bad Request
    let (status, _, bytes) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/backup",
        Some(&owner_token),
        Some(serde_json::json!({
            "backup_name": "../escape",
            "allow_unencrypted": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body_text = String::from_utf8_lossy(&bytes);
    assert!(
        body_text.contains("INVALID_QUERY") || body_text.contains("invalid backup_name"),
        "unexpected error body: {body_text}"
    );

    // 11. Negative: non-DDL reader cannot DROP TABLE -> 403 Forbidden
    let (status, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&reader_token),
        Some(serde_json::json!({
            "vql": "DROP TABLE orders;",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 12. Negative: DROP TABLE blocked while guarded mutation policy is active -> 403 Forbidden
    let (status, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        Some(serde_json::json!({
            "vql": "DROP TABLE orders;",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 13. Positive: Disable guarded policy then DROP TABLE removes collection from /v1/catalog
    let (status, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/mutations/policy/orders",
        Some(&owner_token),
        Some(serde_json::json!({ "required": false })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        Some(serde_json::json!({
            "vql": "DROP TABLE orders;",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, catalog_after, _) = call_json::<CatalogResponse>(
        &router,
        Method::GET,
        "/v1/catalog",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let catalog_after = catalog_after.expect("catalog after drop");
    assert!(!catalog_after.collections.iter().any(|c| c.name == "orders"));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
