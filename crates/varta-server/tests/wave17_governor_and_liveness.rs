#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use tower_service::Service;
use varta_core::{
    Engine, EngineConfig, GovernorConfig, LivenessConfig, LivenessState, WorkloadClass,
};
use varta_protocol::{
    BeginTxnResponse, CommitResponse, ErrorResponse, LoginResponse, QueryLanguage, QueryResponse,
};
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

    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    sess.query_with_language(
        "CREATE TABLE w17_items (_id TEXT PRIMARY KEY, val INT);",
        Default::default(),
        varta_core::QueryLanguage::Sql,
    )
    .await
    .unwrap();

    (engine, router, login.token)
}

async fn get_liveness(router: &axum::Router) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/health/liveness")
        .body(Body::empty())
        .unwrap();
    let resp = router.clone().call(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    (status, json)
}

async fn post_query_at(
    router: &axum::Router,
    uri: &str,
    token: &str,
    sql: &str,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, Option<String>, Vec<u8>) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    for &(k, v) in extra_headers {
        builder = builder.header(k, v);
    }
    let req = builder
        .body(Body::from(
            serde_json::to_vec(&serde_json::json!({
                "vql": sql,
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
async fn liveness_endpoint_transitions_idle_busy_and_stalled() {
    let (engine, router, token) = setup_engine_and_token(GovernorConfig::default()).await;

    // 1. HealthyIdle when no transactions or gate waiters are active.
    let (status, idle_json) = get_liveness(&router).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(idle_json["liveness"]["state"], "HealthyIdle");
    assert_eq!(idle_json["liveness"]["active_txns"], 0);
    assert_eq!(idle_json["liveness"]["pending_gate_waiters"], 0);
    assert_eq!(idle_json["liveness"]["checkpoint_in_flight"], false);
    assert!(
        idle_json["liveness"]["last_commit_epoch_ms"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(
        idle_json["liveness"]["last_maintenance_heartbeat_ms"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(idle_json["liveness"]["gate_wait_max_us"].is_u64());
    assert!(idle_json["liveness"]["gate_hold_max_us"].is_u64());
    assert!(idle_json["liveness"]["last_gate_hold_us"].is_u64());
    assert!(idle_json["liveness"]["maintenance_errors"].is_u64());
    assert_eq!(idle_json["governor"]["active_admissions"], 0);
    assert_eq!(idle_json["governor"]["memory_used_bytes"], 0);
    assert!(
        idle_json["governor"]["memory_budget_bytes"]
            .as_u64()
            .unwrap()
            > 0
    );

    // 2. Begin a managed transaction -> active snapshot -> BusyProgressing.
    let begin_req = Request::builder()
        .method(Method::POST)
        .uri("/v1/transactions")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let begin_resp = router.clone().call(begin_req).await.unwrap();
    assert_eq!(begin_resp.status(), StatusCode::OK);
    let begin_bytes = to_bytes(begin_resp.into_body(), 1024 * 1024).await.unwrap();
    let begin_dto: BeginTxnResponse = serde_json::from_slice(&begin_bytes).unwrap();

    let (busy_status, busy_json) = get_liveness(&router).await;
    assert_eq!(busy_status, StatusCode::OK);
    assert_eq!(busy_json["liveness"]["state"], "BusyProgressing");
    assert!(busy_json["liveness"]["active_txns"].as_u64().unwrap() >= 1);

    // 3. Unit check on Engine::liveness_snapshot with tiny stall_threshold_ms: 0 -> ProgressStalled.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let stalled_snap = engine.liveness_snapshot(LivenessConfig {
        stall_threshold_ms: 0,
        ..LivenessConfig::default()
    });
    assert_eq!(stalled_snap.state, LivenessState::ProgressStalled);
    assert!(stalled_snap.active_txns >= 1);

    // 4. Rollback transaction -> returns to HealthyIdle.
    let rb_req = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "/v1/transactions/{}/rollback",
            begin_dto.transaction_id
        ))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let rb_resp = router.clone().call(rb_req).await.unwrap();
    assert_eq!(rb_resp.status(), StatusCode::NO_CONTENT);

    let (recovered_status, recovered_json) = get_liveness(&router).await;
    assert_eq!(recovered_status, StatusCode::OK);
    assert_eq!(recovered_json["liveness"]["state"], "HealthyIdle");
    assert_eq!(recovered_json["liveness"]["active_txns"], 0);
}

#[tokio::test]
async fn governor_memory_budget_isolation_recovery_and_zero_leak() {
    let gov_cfg = GovernorConfig {
        max_concurrent_admissions: 4,
        reserved_admin_permits: 1,
        admission_wait_timeout_ms: 40,
        memory_budget_bytes: 1536,
        ..GovernorConfig::default()
    };
    let (engine, router, token) = setup_engine_and_token(gov_cfg).await;

    // Hold 1400B so remaining < 1024B minimum query reservation.
    let mem_hold = engine.governor().try_reserve_memory(1400).unwrap();

    let (status, retry_after, body) = post_query_at(
        &router,
        "/v1/query",
        &token,
        "SELECT * FROM w17_items LIMIT 1;",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(retry_after.as_deref(), Some("1"));
    let err: ErrorResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ErrorCode::ResourceLimit);

    // Liveness endpoint reflects the held memory and zero leaked admission permits.
    let (live_status, live_json) = get_liveness(&router).await;
    assert_eq!(live_status, StatusCode::OK);
    assert_eq!(live_json["governor"]["active_admissions"], 0);
    assert_eq!(live_json["governor"]["memory_used_bytes"], 1400);
    assert_eq!(live_json["governor"]["memory_budget_bytes"], 1536);

    // Release memory -> query recovers.
    drop(mem_hold);
    let (ok_status, _, _) = post_query_at(
        &router,
        "/v1/query",
        &token,
        "SELECT * FROM w17_items LIMIT 1;",
        &[],
    )
    .await;
    assert_eq!(ok_status, StatusCode::OK);

    // Query error (missing table) must not leak permits or memory.
    let (bad_status, _, _) = post_query_at(
        &router,
        "/v1/query",
        &token,
        "SELECT * FROM nonexistent_w17_table;",
        &[],
    )
    .await;
    assert!(
        bad_status.is_client_error(),
        "expected 4xx, got {bad_status}"
    );

    // Cancelled query must not leak permits or memory.
    let (cancel_status, _, cancel_body) = post_query_at(
        &router,
        "/v1/query",
        &token,
        "SELECT * FROM w17_items LIMIT 1;",
        &[("x-varta-timeout-ms", "0")],
    )
    .await;
    assert_eq!(cancel_status, StatusCode::REQUEST_TIMEOUT);
    let cancel_err: ErrorResponse = serde_json::from_slice(&cancel_body).unwrap();
    assert_eq!(cancel_err.code, ErrorCode::Cancelled);
    assert_eq!(cancel_err.sqlstate.as_deref(), Some("57014"));

    let metrics = engine.governor().metrics();
    assert_eq!(metrics.active_admissions, 0);
    assert_eq!(metrics.memory_used_bytes, 0);
}

#[tokio::test]
async fn txn_query_cancellation_returns_408_57014_without_false_commit_ack() {
    let (engine, router, token) = setup_engine_and_token(GovernorConfig::default()).await;

    // Begin managed transaction.
    let begin_req = Request::builder()
        .method(Method::POST)
        .uri("/v1/transactions")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let begin_resp = router.clone().call(begin_req).await.unwrap();
    assert_eq!(begin_resp.status(), StatusCode::OK);
    let begin_bytes = to_bytes(begin_resp.into_body(), 1024 * 1024).await.unwrap();
    let begin_dto: BeginTxnResponse = serde_json::from_slice(&begin_bytes).unwrap();
    let txn_id = begin_dto.transaction_id;

    // Attempt write inside transaction with X-Varta-Timeout-Ms: 0 -> 408 + SQLSTATE 57014.
    let (status, _, body) = post_query_at(
        &router,
        &format!("/v1/transactions/{txn_id}/query"),
        &token,
        "INSERT INTO w17_items (_id, val) VALUES ('cancelled_row', 42);",
        &[("x-varta-timeout-ms", "0")],
    )
    .await;
    assert_eq!(status, StatusCode::REQUEST_TIMEOUT);
    let err: ErrorResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ErrorCode::Cancelled);
    assert_eq!(err.sqlstate.as_deref(), Some("57014"));

    // Commit the empty transaction (no cancelled write should have been buffered/committed).
    let commit_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/transactions/{txn_id}/commit"))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let commit_resp = router.clone().call(commit_req).await.unwrap();
    assert_eq!(commit_resp.status(), StatusCode::OK);
    let commit_bytes = to_bytes(commit_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let _commit_dto: CommitResponse = serde_json::from_slice(&commit_bytes).unwrap();

    // Verify the cancelled write is NOT present in the database.
    let (verify_status, _, verify_body) = post_query_at(
        &router,
        "/v1/query",
        &token,
        "SELECT * FROM w17_items WHERE _id = 'cancelled_row';",
        &[],
    )
    .await;
    assert_eq!(verify_status, StatusCode::OK);
    let qr: QueryResponse = serde_json::from_slice(&verify_body).unwrap();
    match qr {
        QueryResponse::Rows { rows, total_rows } => {
            assert_eq!(rows.len(), 0);
            assert_eq!(total_rows, 0);
        }
        other => panic!("expected QueryResponse::Rows, got {other:?}"),
    }

    let metrics = engine.governor().metrics();
    assert_eq!(metrics.active_admissions, 0);
    assert_eq!(metrics.memory_used_bytes, 0);
}

#[tokio::test]
async fn admin_reserved_capacity_succeeds_while_general_permits_saturated() {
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

    // General interactive query must be rejected with 429 + Retry-After: 1.
    let (status, retry_after, body) = post_query_at(
        &router,
        "/v1/query",
        &token,
        "SELECT * FROM w17_items LIMIT 1;",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(retry_after.as_deref(), Some("1"));
    let err: ErrorResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ErrorCode::ResourceLimit);

    // Admin workload query and admin route succeed using reserved admin permit.
    let (admin_q_status, _, _) = post_query_at(
        &router,
        "/v1/query",
        &token,
        "SELECT * FROM w17_items LIMIT 1;",
        &[("x-varta-workload", "admin")],
    )
    .await;
    assert_eq!(admin_q_status, StatusCode::OK);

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

    // Recovery: general query succeeds and metrics return to zero.
    let (ok_status, _, _) = post_query_at(
        &router,
        "/v1/query",
        &token,
        "SELECT * FROM w17_items LIMIT 1;",
        &[],
    )
    .await;
    assert_eq!(ok_status, StatusCode::OK);

    let metrics = engine.governor().metrics();
    assert_eq!(metrics.active_admissions, 0);
    assert_eq!(metrics.memory_used_bytes, 0);
}
