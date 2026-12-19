#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use tower_service::Service;
use varta_core::{Engine, EngineConfig, GovernorConfig, WorkloadClass};
use varta_protocol::{ErrorResponse, LoginResponse, QueryLanguage};
use varta_security::{Credentials, SecretString};
use varta_server::build_router;
use varta_types::{ErrorCode, Limits};

async fn setup_engine_and_token(gov_cfg: GovernorConfig) -> (Arc<Engine>, axum::Router, String) {
    let cfg = EngineConfig {
        governor_config: gov_cfg,
        ..EngineConfig::default()
    };
    let engine = Arc::new(Engine::open(cfg).await.unwrap());
    let pass = SecretString::new("OwnerPass123!".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let router = build_router(
        Arc::clone(&engine).as_ref().clone(),
        Limits::default(),
        1024 * 1024,
    );

    let login_req = Request::builder()
        .method(Method::POST)
        .uri("/v1/auth/login")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&serde_json::json!({
                "username": "owner",
                "password": "OwnerPass123!"
            }))
            .unwrap(),
        ))
        .unwrap();
    let resp = router.clone().call(login_req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let login: LoginResponse = serde_json::from_slice(&body).unwrap();

    // Seed a collection for queries
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    sess.query_with_language(
        "CREATE TABLE qual_items (_id TEXT PRIMARY KEY, val INT);",
        Default::default(),
        varta_core::QueryLanguage::Sql,
    )
    .await
    .unwrap();

    (engine, router, login.token)
}

async fn post_query(
    router: &axum::Router,
    token: &str,
    sql_or_vql: &str,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, Option<String>, Vec<u8>) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/v1/query")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    for &(k, v) in extra_headers {
        builder = builder.header(k, v);
    }
    let req = builder
        .body(Body::from(
            serde_json::to_vec(&serde_json::json!({
                "vql": sql_or_vql,
                "params": {},
                "language": QueryLanguage::Sql
            }))
            .unwrap(),
        ))
        .unwrap();
    let resp = router.clone().call(req).await.unwrap();
    let status = resp.status();
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let bytes = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, retry_after, bytes)
}

#[tokio::test]
async fn b3_workload_class_isolation_admin_succeeds_when_general_saturated() {
    let gov_cfg = GovernorConfig {
        max_concurrent_admissions: 3,
        reserved_admin_permits: 1,
        admission_wait_timeout_ms: 40,
        ..GovernorConfig::default()
    };
    let (engine, router, token) = setup_engine_and_token(gov_cfg).await;

    // Saturate the 2 general permits (3 total - 1 reserved admin = 2 general).
    let p1 = engine
        .governor()
        .admit(WorkloadClass::Interactive)
        .await
        .unwrap();
    let p2 = engine.governor().admit(WorkloadClass::Batch).await.unwrap();

    // Interactive query must be rejected with 429 + Retry-After.
    let (status, retry_after, body) =
        post_query(&router, &token, "SELECT * FROM qual_items LIMIT 1;", &[]).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(retry_after.as_deref(), Some("1"));
    let err: ErrorResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ErrorCode::ResourceLimit);

    // Admin endpoint must still succeed via reserved admin permit.
    let admin_req = Request::builder()
        .method(Method::GET)
        .uri("/v1/admin/users")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let admin_resp = router.clone().call(admin_req).await.unwrap();
    assert_eq!(admin_resp.status(), StatusCode::OK);

    drop(p1);
    drop(p2);

    // Recovery: interactive query succeeds and metrics return to zero.
    let (status_ok, _, _) =
        post_query(&router, &token, "SELECT * FROM qual_items LIMIT 1;", &[]).await;
    assert_eq!(status_ok, StatusCode::OK);

    let metrics = engine.governor().metrics();
    assert_eq!(metrics.active_admissions, 0);
    assert_eq!(metrics.memory_used_bytes, 0);
}

#[tokio::test]
async fn b3_memory_overload_clean_recovery_and_timeout_cancellation() {
    let gov_cfg = GovernorConfig {
        max_concurrent_admissions: 4,
        reserved_admin_permits: 1,
        admission_wait_timeout_ms: 40,
        memory_budget_bytes: 1536,
        ..GovernorConfig::default()
    };
    let (engine, router, token) = setup_engine_and_token(gov_cfg).await;

    // Reserve 1400B -> utilization >= 91%, remaining < 1024B minimum query reservation.
    let mem_hold = engine.governor().try_reserve_memory(1400).unwrap();

    let (status, retry_after, body) =
        post_query(&router, &token, "SELECT * FROM qual_items LIMIT 1;", &[]).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(retry_after.as_deref(), Some("1"));
    let err: ErrorResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ErrorCode::ResourceLimit);

    // Permit must have been released cleanly even though memory reservation failed.
    assert_eq!(engine.governor().metrics().active_admissions, 0);

    // Release memory -> query recovers.
    drop(mem_hold);
    let (status_ok, _, _) =
        post_query(&router, &token, "SELECT * FROM qual_items LIMIT 1;", &[]).await;
    assert_eq!(status_ok, StatusCode::OK);

    // Timeout cancellation via X-Varta-Timeout-Ms: 0 -> 408 Request Timeout.
    let (cancel_status, _, cancel_body) = post_query(
        &router,
        &token,
        "SELECT * FROM qual_items LIMIT 1;",
        &[("x-varta-timeout-ms", "0")],
    )
    .await;
    assert_eq!(cancel_status, StatusCode::REQUEST_TIMEOUT);
    let cancel_err: ErrorResponse = serde_json::from_slice(&cancel_body).unwrap();
    assert_eq!(cancel_err.code, ErrorCode::Cancelled);
    assert_eq!(cancel_err.sqlstate.as_deref(), Some("57014"));

    let final_metrics = engine.governor().metrics();
    assert_eq!(final_metrics.active_admissions, 0);
    assert_eq!(final_metrics.memory_used_bytes, 0);
}

#[tokio::test]
async fn b4_http_concurrent_storm_bounded_permits_zero_leak() {
    let gov_cfg = GovernorConfig {
        max_concurrent_admissions: 6,
        reserved_admin_permits: 2,
        admission_wait_timeout_ms: 100,
        memory_budget_bytes: 8 * 1024 * 1024,
        ..GovernorConfig::default()
    };
    let (engine, router, token) = setup_engine_and_token(gov_cfg).await;

    let mut handles = Vec::new();
    for i in 0..60usize {
        let r = router.clone();
        let tok = token.clone();
        handles.push(tokio::spawn(async move {
            let workload = match i % 5 {
                0 => "admin",
                1 => "batch",
                _ => "interactive",
            };
            post_query(
                &r,
                &tok,
                "SELECT * FROM qual_items LIMIT 1;",
                &[("x-varta-workload", workload)],
            )
            .await
        }));
    }

    let mut ok_count = 0usize;
    let mut overload_count = 0usize;
    for h in handles {
        let (status, retry_after, _) = h.await.expect("task must not panic");
        match status {
            StatusCode::OK => ok_count += 1,
            StatusCode::TOO_MANY_REQUESTS => {
                assert_eq!(retry_after.as_deref(), Some("1"));
                overload_count += 1;
            }
            other => panic!("unexpected status in storm: {other}"),
        }
    }
    assert!(ok_count > 0, "at least some requests must succeed");
    assert_eq!(ok_count + overload_count, 60);

    let metrics = engine.governor().metrics();
    assert_eq!(metrics.active_admissions, 0);
    assert_eq!(metrics.memory_used_bytes, 0);
}
