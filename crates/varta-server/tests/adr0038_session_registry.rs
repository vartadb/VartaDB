#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use rcgen::generate_simple_self_signed;
use tower_service::Service;
use varta_core::{
    ActiveQueryRegistry, CancelToken, Engine, EngineConfig, QueryLifecycleState, SessionProtocol,
    SessionRegistration, SessionRegistry, SessionRegistryConfig,
};
use varta_protocol::{CapabilitiesResponse, LoginResponse};
use varta_security::{Credentials, Permission, SecretString, TenantQuota};
use varta_server::{
    build_router_with_registries, build_router_with_registries_and_sessions_mode, start_server,
    ServerConfig,
};
use varta_types::Limits;

async fn call_http(
    router: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
    content_type: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
    }
    if let Some(ct) = content_type {
        builder = builder.header("content-type", ct);
    }
    let req_body = body.map(Body::from).unwrap_or_else(Body::empty);
    let resp = router
        .clone()
        .call(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

async fn login_user(router: &axum::Router, username: &str, password: &str) -> String {
    let payload = serde_json::to_vec(&serde_json::json!({
        "username": username,
        "password": password,
    }))
    .unwrap();
    let (status, _, text) = call_http(
        router,
        Method::POST,
        "/v1/auth/login",
        None,
        &[],
        Some(payload),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "login {username}: {text}");
    serde_json::from_str::<LoginResponse>(&text).unwrap().token
}

fn admin_grants() -> BTreeMap<String, BTreeSet<Permission>> {
    let mut perms = BTreeSet::new();
    perms.insert(Permission::Admin);
    perms.insert(Permission::Read);
    perms.insert(Permission::Write);
    perms.insert(Permission::Ddl);
    let mut grants = BTreeMap::new();
    grants.insert("*".to_string(), perms);
    grants
}

fn rw_grants() -> BTreeMap<String, BTreeSet<Permission>> {
    let mut perms = BTreeSet::new();
    perms.insert(Permission::Read);
    perms.insert(Permission::Write);
    let mut grants = BTreeMap::new();
    grants.insert("*".to_string(), perms);
    grants
}

async fn setup_multi_tenant_engine() -> Engine {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let owner_pw = SecretString::new("OwnerPass123!".to_string());
    engine.bootstrap_owner("owner", &owner_pw).unwrap();
    engine
        .register_tenant("tenant_a", TenantQuota::default())
        .unwrap();
    engine
        .register_tenant("tenant_b", TenantQuota::default())
        .unwrap();

    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw,
        })
        .await
        .unwrap();

    owner
        .create_user(
            "admin_a".to_string(),
            &SecretString::new("AdminAPass99!".to_string()),
            admin_grants(),
        )
        .unwrap();
    owner
        .create_user(
            "admin_b".to_string(),
            &SecretString::new("AdminBPass99!".to_string()),
            admin_grants(),
        )
        .unwrap();
    owner
        .create_user(
            "alice".to_string(),
            &SecretString::new("AlicePass99!".to_string()),
            rw_grants(),
        )
        .unwrap();
    owner
        .create_user(
            "bob".to_string(),
            &SecretString::new("BobPass99!".to_string()),
            rw_grants(),
        )
        .unwrap();

    engine
        .assign_user_tenant_and_roles("admin_a", "tenant_a", BTreeSet::new())
        .unwrap();
    engine
        .assign_user_tenant_and_roles("alice", "tenant_a", BTreeSet::new())
        .unwrap();
    engine
        .assign_user_tenant_and_roles("bob", "tenant_a", BTreeSet::new())
        .unwrap();
    engine
        .assign_user_tenant_and_roles("admin_b", "tenant_b", BTreeSet::new())
        .unwrap();

    engine
}

#[tokio::test]
async fn adr0038_capabilities_stays_unsupported_and_http_authz_matrix() {
    let engine = setup_multi_tenant_engine().await;
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: SecretString::new("OwnerPass123!".to_string()),
        })
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE items_a (_id TEXT PRIMARY KEY, name TEXT);",
            varta_query::Params::new(),
            varta_core::QueryLanguage::Sql,
        )
        .await
        .unwrap();
    engine.set_collection_tenant("items_a", "tenant_a").unwrap();
    drop(owner);
    let aq = Arc::new(ActiveQueryRegistry::default());
    let sr = Arc::new(SessionRegistry::with_active_query_registry(
        SessionRegistryConfig::default(),
        Arc::clone(&aq),
    ));
    let router = build_router_with_registries(
        engine.clone(),
        Limits::default(),
        2 * 1024 * 1024,
        None,
        Arc::clone(&aq),
        Arc::clone(&sr),
    );

    // 1. Capabilities MUST honestly advertise sessions_management = "UNSUPPORTED".
    let (cap_status, _, cap_text) = call_http(
        &router,
        Method::GET,
        "/v1/capabilities",
        None,
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(cap_status, StatusCode::OK);
    let caps: CapabilitiesResponse = serde_json::from_str(&cap_text).unwrap();
    assert_eq!(caps.sessions_management, "UNSUPPORTED");

    let admin_a_tok = login_user(&router, "admin_a", "AdminAPass99!").await;
    let admin_b_tok = login_user(&router, "admin_b", "AdminBPass99!").await;
    let alice_tok = login_user(&router, "alice", "AlicePass99!").await;
    let bob_tok = login_user(&router, "bob", "BobPass99!").await;

    // 2. Register active sessions across tenant_a and tenant_b with secret-bearing query preview.
    let hook_fired = Arc::new(AtomicBool::new(false));
    let hook_flag = Arc::clone(&hook_fired);
    let alice_cancel = CancelToken::new();
    let (alice_qid, _alice_aq_guard) = aq
        .register(
            Some("q-alice-live".to_string()),
            "default",
            "tenant_a",
            "alice",
            "sql",
            alice_cancel.clone(),
        )
        .unwrap();
    let (alice_sid, alice_sg) = sr
        .register(
            SessionRegistration::new(SessionProtocol::PgWire, "tenant_a", "default", "alice")
                .with_auth_method("password")
                .with_application_name("studio-test\r\napp")
                .with_cancel_token(alice_cancel.clone())
                .with_terminate_hook(Arc::new(move |_| {
                    hook_flag.store(true, Ordering::SeqCst);
                })),
        )
        .unwrap();
    alice_sg
        .set_active_query(
            Some(alice_qid.clone()),
            Some("SELECT * FROM secrets WHERE token = 'SUPER_SECRET_TOKEN_999'"),
            Some(alice_cancel.clone()),
        )
        .unwrap();

    let (bob_sid, _bob_sg) = sr
        .register(SessionRegistration::new(
            SessionProtocol::Http,
            "tenant_a",
            "analytics",
            "bob",
        ))
        .unwrap();
    let (tb_sid, _tb_sg) = sr
        .register(SessionRegistration::new(
            SessionProtocol::PgWire,
            "tenant_b",
            "default",
            "admin_b",
        ))
        .unwrap();

    // 3. Listing authz & tenant isolation & redaction.
    let (st, _, _) = call_http(
        &router,
        Method::GET,
        "/v1/admin/sessions",
        None,
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _, _) = call_http(
        &router,
        Method::GET,
        "/v1/admin/sessions",
        Some(&alice_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Cross-tenant header spoofing by tenant_a admin -> 403.
    let (st, _, _) = call_http(
        &router,
        Method::GET,
        "/v1/admin/sessions",
        Some(&admin_a_tok),
        &[("x-varta-tenant", "tenant_b")],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Admin A sees ONLY tenant_a sessions (never tenant_b) and zero secrets/raw SQL literals.
    let (st, _, body) = call_http(
        &router,
        Method::GET,
        "/v1/admin/sessions",
        Some(&admin_a_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "list body={body}");
    assert!(body.contains(alice_sid.as_str()));
    assert!(body.contains(bob_sid.as_str()));
    assert!(!body.contains(tb_sid.as_str()));
    assert!(body.contains("\"sessions_management\":\"UNSUPPORTED\""));
    assert!(body.contains("\"experimental\":true"));
    assert!(!body.contains("SUPER_SECRET_TOKEN_999"));
    assert!(!body.contains("AlicePass99!"));
    assert!(!body.contains("AdminAPass99!"));
    assert!(!body.contains(&alice_tok));
    assert!(
        body.contains("$1"),
        "redacted preview placeholder missing: {body}"
    );
    assert!(!body.contains("\\r\\n"), "control chars leaked: {body}");

    // Database filter scopes within tenant_a.
    let (st, _, body_db) = call_http(
        &router,
        Method::GET,
        "/v1/admin/sessions?database=analytics",
        Some(&admin_a_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(body_db.contains(bob_sid.as_str()));
    assert!(!body_db.contains(alice_sid.as_str()));

    // 4. Termination negative matrix: unauth, malformed ID, invalid JSON, unknown ID, cross-tenant, non-owner.
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{}/terminate", alice_sid.as_str()),
        None,
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    for bad_id in [
        "not-a-session-id",
        "sess_0000000000000001_0000000000000001_0000000000000000",
        "sess_0000000000000001_0000000000000001_000000000000000A",
    ] {
        let (st, _, _) = call_http(
            &router,
            Method::POST,
            &format!("/v1/admin/sessions/{bad_id}/terminate"),
            Some(&admin_a_tok),
            &[],
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "bad_id={bad_id}");
    }

    let (st, _, _) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{}/terminate", alice_sid.as_str()),
        Some(&admin_a_tok),
        &[],
        Some(b"{bad json".to_vec()),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Unknown valid-format session ID vs cross-tenant admin vs cross-tenant user -> identical 404.
    let unknown_id = "sess_0000000000000999_0000000000000999_0123456789abcdef";
    let (st_u, _, body_u) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{unknown_id}/terminate"),
        Some(&admin_a_tok),
        &[],
        None,
        None,
    )
    .await;
    let (st_x_admin, _, body_x_admin) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{}/terminate", alice_sid.as_str()),
        Some(&admin_b_tok),
        &[],
        None,
        None,
    )
    .await;
    let (st_x_user, _, body_x_user) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{}/terminate", tb_sid.as_str()),
        Some(&alice_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st_u, StatusCode::NOT_FOUND);
    assert_eq!(st_x_admin, StatusCode::NOT_FOUND);
    assert_eq!(st_x_user, StatusCode::NOT_FOUND);
    let msg_u = serde_json::from_str::<serde_json::Value>(&body_u).unwrap()["message"].clone();
    let msg_xa =
        serde_json::from_str::<serde_json::Value>(&body_x_admin).unwrap()["message"].clone();
    let msg_xu =
        serde_json::from_str::<serde_json::Value>(&body_x_user).unwrap()["message"].clone();
    assert_eq!(msg_u, msg_xa);
    assert_eq!(msg_u, msg_xu);
    assert!(!alice_sg.is_terminated());

    // Same-tenant non-owner (bob) targeting alice -> 403 Forbidden.
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{}/terminate", alice_sid.as_str()),
        Some(&bob_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(!alice_sg.is_terminated());

    // Stale expected_generation -> 409 Conflict.
    let stale_body = serde_json::to_vec(&serde_json::json!({
        "expected_generation": alice_sg.generation() + 42
    }))
    .unwrap();
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{}/terminate", alice_sid.as_str()),
        Some(&admin_a_tok),
        &[],
        Some(stale_body),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(!alice_sg.is_terminated());

    // 5. Same-tenant admin terminates alice -> cancels ActiveQueryRegistry, CancelToken & hook.
    let gen_body = serde_json::to_vec(&serde_json::json!({
        "expected_generation": alice_sg.generation()
    }))
    .unwrap();
    let (st, _, term_text) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{}/terminate", alice_sid.as_str()),
        Some(&admin_a_tok),
        &[],
        Some(gen_body),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "term_text={term_text}");
    let term_json: serde_json::Value = serde_json::from_str(&term_text).unwrap();
    assert_eq!(term_json["status"], "terminate_requested");
    assert_eq!(term_json["cancelled_query_id"], "q-alice-live");
    assert!(alice_sg.is_terminated());
    assert!(alice_cancel.is_cancelled());
    assert!(hook_fired.load(Ordering::SeqCst));
    let aq_list = aq.list_for_actor("tenant_a", "admin_a", true).unwrap();
    let alice_aq = aq_list
        .iter()
        .find(|q| q.query_id == "q-alice-live")
        .unwrap();
    assert_eq!(alice_aq.state, QueryLifecycleState::CancelRequested);

    // Repeat terminate is idempotent.
    let (st, _, repeat_text) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{}/terminate", alice_sid.as_str()),
        Some(&admin_a_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&repeat_text).unwrap()["status"],
        "already_terminating"
    );

    // 6. Same-tenant owner (bob) can terminate his own session.
    let (st, _, self_term_text) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{}/terminate", bob_sid.as_str()),
        Some(&bob_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "self_term={self_term_text}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&self_term_text).unwrap()["status"],
        "terminate_requested"
    );

    // 7. Audit chain contains session actions without leaking secrets or raw SQL literals.
    let audit = engine.audit_chain_entries().unwrap();
    let audit_debug = format!("{audit:?}");
    assert!(audit_debug.contains("list_sessions"));
    assert!(audit_debug.contains("terminate_session"));
    assert!(!audit_debug.contains("SUPER_SECRET_TOKEN_999"));
    assert!(!audit_debug.contains(&alice_tok));
    assert!(!audit_debug.contains("AlicePass99!"));
    assert!(format!("{sr:?}").contains("SessionRegistry"));
    assert!(!format!("{alice_sg:?}").contains("SUPER_SECRET_TOKEN_999"));
    assert!(engine.verify_audit_chain().is_ok());
}

#[tokio::test]
#[allow(clippy::panic)]
async fn adr0038_http_capacity_53300_error_and_panic_cleanup() {
    let engine = setup_multi_tenant_engine().await;
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: SecretString::new("OwnerPass123!".to_string()),
        })
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE items_a (_id TEXT PRIMARY KEY, name TEXT);",
            varta_query::Params::new(),
            varta_core::QueryLanguage::Sql,
        )
        .await
        .unwrap();
    engine.set_collection_tenant("items_a", "tenant_a").unwrap();
    drop(owner);
    let aq = Arc::new(ActiveQueryRegistry::default());
    let sr = Arc::new(SessionRegistry::with_active_query_registry(
        SessionRegistryConfig {
            max_total_sessions: 1,
            max_sessions_per_tenant: 1,
            max_sessions_per_protocol: 1,
            max_preview_chars: 128,
        },
        Arc::clone(&aq),
    ));
    let router = build_router_with_registries(
        engine,
        Limits::default(),
        2 * 1024 * 1024,
        None,
        Arc::clone(&aq),
        Arc::clone(&sr),
    );
    let alice_tok = login_user(&router, "alice", "AlicePass99!").await;

    // Fill the single slot.
    let (_filler_id, filler_guard) = sr
        .register(SessionRegistration::new(
            SessionProtocol::Http,
            "tenant_a",
            "default",
            "alice",
        ))
        .unwrap();

    // /v1/query must reject with HTTP 429, Retry-After: 1, SQLSTATE 53300, and zero leaks.
    let q_body = serde_json::to_vec(&serde_json::json!({
        "language": "sql",
        "vql": "SELECT _id FROM items_a;"
    }))
    .unwrap();
    let (st, hdrs, text) = call_http(
        &router,
        Method::POST,
        "/v1/query",
        Some(&alice_tok),
        &[],
        Some(q_body.clone()),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "body={text}");
    assert_eq!(
        hdrs.get("retry-after").and_then(|v| v.to_str().ok()),
        Some("1")
    );
    let err_json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(err_json["sqlstate"], "53300", "body={text}");
    assert_eq!(sr.len(), 1);
    assert!(aq.is_empty());

    // Simulate panic unwind dropping the guard -> slot freed deterministically.
    let panic_res = catch_unwind(AssertUnwindSafe(move || {
        let _moved = filler_guard;
        panic!("simulated handler panic");
    }));
    assert!(panic_res.is_err());
    assert!(sr.is_empty());

    // Invalid query error path cleans up both registries deterministically.
    let bad_q = serde_json::to_vec(&serde_json::json!({
        "language": "sql",
        "vql": "SELECT FROM WHERE;"
    }))
    .unwrap();
    let (st, _, bad_body) = call_http(
        &router,
        Method::POST,
        "/v1/query",
        Some(&alice_tok),
        &[],
        Some(bad_q),
        Some("application/json"),
    )
    .await;
    assert!(
        st == StatusCode::BAD_REQUEST || st == StatusCode::NOT_IMPLEMENTED,
        "expected 400 or 501, got {st}: {bad_body}"
    );
    assert!(sr.is_empty());
    assert!(aq.is_empty());

    // Valid query succeeds, returns opaque session header, and cleans up on completion.
    let (st, ok_hdrs, _) = call_http(
        &router,
        Method::POST,
        "/v1/query",
        Some(&alice_tok),
        &[],
        Some(q_body),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sid_hdr = ok_hdrs
        .get("x-varta-session-id")
        .and_then(|v| v.to_str().ok())
        .unwrap();
    assert!(sid_hdr.starts_with("sess_"));
    assert!(ok_hdrs.get("x-varta-query-id").is_some());
    assert!(sr.is_empty());
    assert!(aq.is_empty());

    // After drain_all(), new HTTP queries fail closed with 503 Service Unavailable.
    sr.drain_all();
    assert!(sr.is_draining());
    let q_after_drain = serde_json::to_vec(&serde_json::json!({
        "language": "sql",
        "vql": "SELECT _id FROM items_a;"
    }))
    .unwrap();
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        "/v1/query",
        Some(&alice_tok),
        &[],
        Some(q_after_drain),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert!(sr.is_empty());
    assert!(aq.is_empty());
}

#[tokio::test]
async fn adr0038_server_graceful_shutdown_drains_session_registry() {
    let engine = setup_multi_tenant_engine().await;
    let cert = generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
        .unwrap();
    let mut handle = start_server(
        engine,
        ServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            tls_cert_pem: Some(cert.cert.pem().into_bytes()),
            tls_key_pem: Some(cert.key_pair.serialize_pem().into_bytes()),
            ..ServerConfig::default()
        },
    )
    .await
    .unwrap();

    let sr = Arc::clone(handle.session_registry());
    let tok = CancelToken::new();
    let (_sid, sg) = sr
        .register(
            SessionRegistration::new(SessionProtocol::Http, "default", "default", "owner")
                .with_cancel_token(tok.clone()),
        )
        .unwrap();

    let force = handle.force_cancel_trigger();
    assert_eq!(force.trigger(), 1);
    assert!(sr.is_draining());
    assert!(sg.is_terminated());
    assert!(tok.is_cancelled());

    let report = handle.shutdown_and_wait(Duration::from_millis(200)).await;
    assert!(sr.is_draining());
    let _ = report;
    drop(sg);
    assert!(sr.is_empty());
}

#[tokio::test]
async fn w89_experimental_sessions_management_http_login_lifecycle_and_default_guard() {
    let engine = setup_multi_tenant_engine().await;
    let owner_creds = Credentials {
        username: "owner".to_string(),
        password: SecretString::new("OwnerPass123!".to_string()),
    };
    let owner = engine.authenticate(owner_creds).await.unwrap();
    let mut ro_grants = BTreeMap::new();
    ro_grants.insert("*".to_string(), [Permission::Read].into_iter().collect());
    owner
        .create_user(
            "reader_a",
            &SecretString::new("ReaderAPass99!".to_string()),
            ro_grants,
        )
        .unwrap();
    engine
        .assign_user_tenant_and_roles("reader_a", "tenant_a", BTreeSet::new())
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE items_a (_id TEXT PRIMARY KEY, name TEXT);",
            varta_query::Params::new(),
            varta_core::QueryLanguage::Sql,
        )
        .await
        .unwrap();
    engine.set_collection_tenant("items_a", "tenant_a").unwrap();
    drop(owner);

    // 1. Default mode keeps sessions_management UNSUPPORTED and does NOT register idle logins.
    let aq_def = Arc::new(ActiveQueryRegistry::default());
    let sr_def = Arc::new(SessionRegistry::with_active_query_registry(
        SessionRegistryConfig::default(),
        Arc::clone(&aq_def),
    ));
    let default_router = build_router_with_registries(
        engine.clone(),
        Limits::default(),
        2 * 1024 * 1024,
        None,
        Arc::clone(&aq_def),
        Arc::clone(&sr_def),
    );
    let (_, _, cap_def_text) = call_http(
        &default_router,
        Method::GET,
        "/v1/capabilities",
        None,
        &[],
        None,
        None,
    )
    .await;
    let cap_def: CapabilitiesResponse = serde_json::from_str(&cap_def_text).unwrap();
    assert_eq!(cap_def.sessions_management, "UNSUPPORTED");
    let def_tok = login_user(&default_router, "admin_a", "AdminAPass99!").await;
    let (st, _, body) = call_http(
        &default_router,
        Method::GET,
        "/v1/admin/sessions",
        Some(&def_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let def_json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(def_json["sessions_management"], "UNSUPPORTED");
    assert_eq!(def_json["sessions"].as_array().unwrap().len(), 0);

    // 2. Explicit opt-in mode advertises VERIFIED and tracks HTTP login sessions end-to-end.
    let aq = Arc::new(ActiveQueryRegistry::default());
    let sr = Arc::new(SessionRegistry::with_active_query_registry(
        SessionRegistryConfig::default(),
        Arc::clone(&aq),
    ));
    let router = build_router_with_registries_and_sessions_mode(
        engine.clone(),
        Limits::default(),
        2 * 1024 * 1024,
        None,
        Arc::clone(&aq),
        Arc::clone(&sr),
        true,
    );
    let (cap_st, _, cap_text) = call_http(
        &router,
        Method::GET,
        "/v1/capabilities",
        None,
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(cap_st, StatusCode::OK);
    let caps: CapabilitiesResponse = serde_json::from_str(&cap_text).unwrap();
    assert_eq!(caps.sessions_management, "VERIFIED");
    assert!(!caps.engine_commit.is_empty());

    // Cross-tenant header spoofing on login fails closed (403) and does not register a session.
    let spoof_login_body = serde_json::json!({
        "username": "admin_a",
        "password": "AdminAPass99!",
    })
    .to_string();
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        "/v1/auth/login",
        None,
        &[("x-varta-tenant", "tenant_b")],
        Some(spoof_login_body.into_bytes()),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(sr.is_empty());

    // Valid logins in tenant_a and tenant_b register persistent Http sessions.
    let admin_a_tok = login_user(&router, "admin_a", "AdminAPass99!").await;
    let alice_tok = login_user(&router, "alice", "AlicePass99!").await;
    let reader_a_tok = login_user(&router, "reader_a", "ReaderAPass99!").await;
    let admin_b_tok = login_user(&router, "admin_b", "AdminBPass99!").await;
    assert_eq!(sr.len(), 4);

    // Non-admin listing fails closed (403).
    let (st, _, _) = call_http(
        &router,
        Method::GET,
        "/v1/admin/sessions",
        Some(&alice_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Admin A sees ONLY the 3 tenant_a HTTP sessions and zero secrets.
    let (st, _, list_body) = call_http(
        &router,
        Method::GET,
        "/v1/admin/sessions",
        Some(&admin_a_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!list_body.contains("AlicePass99!"));
    assert!(!list_body.contains("AdminAPass99!"));
    assert!(!list_body.contains(&alice_tok));
    assert!(!list_body.contains(&admin_a_tok));
    let list_json: serde_json::Value = serde_json::from_str(&list_body).unwrap();
    assert_eq!(list_json["sessions_management"], "VERIFIED");
    let sessions = list_json["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 3, "list={list_json}");
    let alice_entry = sessions
        .iter()
        .find(|s| s["username"] == "alice")
        .expect("alice http login session present");
    assert_eq!(alice_entry["protocol"], "http");
    assert_eq!(alice_entry["tenant_id"], "tenant_a");
    assert_eq!(alice_entry["database"], "default");
    assert_eq!(alice_entry["state"], "idle");
    let alice_sid = alice_entry["session_id"].as_str().unwrap().to_string();
    let alice_gen = alice_entry["generation"].as_u64().unwrap();

    // Non-admin non-owner cannot terminate alice's session (403).
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{alice_sid}/terminate"),
        Some(&reader_a_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Cross-tenant admin cannot terminate alice's session (non-disclosing 404).
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{alice_sid}/terminate"),
        Some(&admin_b_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Wrong expected_generation returns 409 and keeps session & token alive.
    let wrong_gen_body = serde_json::json!({ "expected_generation": alice_gen + 99 }).to_string();
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{alice_sid}/terminate"),
        Some(&admin_a_tok),
        &[],
        Some(wrong_gen_body.into_bytes()),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        "/v1/query",
        Some(&alice_tok),
        &[],
        Some(br#"{"language":"sql","vql":"SELECT _id FROM items_a;"}"#.to_vec()),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Correct generation-fenced terminate revokes token AND removes session immediately.
    let ok_gen_body = serde_json::json!({ "expected_generation": alice_gen }).to_string();
    let (st, _, term_body) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{alice_sid}/terminate"),
        Some(&admin_a_tok),
        &[],
        Some(ok_gen_body.into_bytes()),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "term={term_body}");
    let term_json: serde_json::Value = serde_json::from_str(&term_body).unwrap();
    assert_eq!(term_json["sessions_management"], "VERIFIED");

    // Stale re-terminate returns 404.
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        &format!("/v1/admin/sessions/{alice_sid}/terminate"),
        Some(&admin_a_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Terminated bearer token is immediately rejected with 401.
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        "/v1/query",
        Some(&alice_tok),
        &[],
        Some(br#"{"language":"sql","vql":"SELECT _id FROM items_a;"}"#.to_vec()),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Logout removes reader_a's HTTP session immediately.
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        "/v1/auth/logout",
        Some(&reader_a_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _, after_logout_body) = call_http(
        &router,
        Method::GET,
        "/v1/admin/sessions",
        Some(&admin_a_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let after_logout: serde_json::Value = serde_json::from_str(&after_logout_body).unwrap();
    let remaining = after_logout["sessions"].as_array().unwrap();
    assert_eq!(remaining.len(), 1, "only admin_a remains: {after_logout}");
    assert_eq!(remaining[0]["username"], "admin_a");

    // Disabling a user prunes their HTTP session from SessionRegistry on next inspection.
    let bob_tok = login_user(&router, "bob", "BobPass99!").await;
    assert!(!bob_tok.is_empty());
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        "/v1/admin/users/bob/disable",
        Some(&admin_a_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _, after_disable_body) = call_http(
        &router,
        Method::GET,
        "/v1/admin/sessions",
        Some(&admin_a_tok),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let after_disable: serde_json::Value = serde_json::from_str(&after_disable_body).unwrap();
    assert_eq!(
        after_disable["sessions"].as_array().unwrap().len(),
        1,
        "disabled user session must be pruned: {after_disable}"
    );

    // Graceful shutdown drain revokes HTTP login sessions and rejects new logins.
    let _ = sr.drain_all();
    assert!(sr.is_draining());
    let (st, _, _) = call_http(
        &router,
        Method::POST,
        "/v1/auth/login",
        None,
        &[],
        Some(
            serde_json::json!({"username":"admin_a","password":"AdminAPass99!"})
                .to_string()
                .into_bytes(),
        ),
        Some("application/json"),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert!(sr.is_empty());
}
