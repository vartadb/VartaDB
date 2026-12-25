//! Wave 65 Track F integration tests for Phase 5 Studio Engine APIs.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use tower_service::Service;
use varta_core::{DurabilityMode, Engine, EngineConfig};
use varta_protocol::{
    CapabilitiesResponse, LoginResponse, QueryStatsResponse, SequencesListResponse, WalGcResponse,
};
use varta_security::{EncryptionKey, SecretString};
use varta_server::build_router;
use varta_storage::DiskConfig;
use varta_types::Limits;

async fn call_api<T: serde::de::DeserializeOwned>(
    router: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    db: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, Option<T>, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    if let Some(db_name) = db {
        builder = builder.header("x-varta-database", db_name);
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
    let raw = String::from_utf8_lossy(&bytes).to_string();
    let parsed = if status.is_success() && !bytes.is_empty() {
        serde_json::from_slice::<T>(&bytes).ok()
    } else {
        None
    };
    (status, parsed, raw)
}

#[tokio::test]
async fn wave65_phase5_engine_apis_positive_negative_isolation_and_redaction() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "varta_w65_studio_p5_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: tmp_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(EncryptionKey::generate()),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    })
    .await
    .unwrap();

    let owner_pass = SecretString::new("OwnerPass123!".to_string());
    engine.bootstrap_owner("owner", &owner_pass).unwrap();
    let router = build_router(engine.clone(), Limits::default(), 2 * 1024 * 1024);

    // 1. Capabilities: compile-time commit SHA + exact VERIFIED vs UNSUPPORTED map
    let (st, caps_opt, raw_caps) = call_api::<CapabilitiesResponse>(
        &router,
        Method::GET,
        "/v1/capabilities",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{raw_caps}");
    let caps = caps_opt.unwrap();
    assert!(
        caps.engine_commit == "unknown"
            || (caps.engine_commit.len() == 40
                && caps.engine_commit.bytes().all(|b| b.is_ascii_hexdigit())),
        "invalid engine_commit: {}",
        caps.engine_commit
    );
    assert_ne!(
        caps.engine_commit,
        "ef3922fe0300e5f244da1686148d5955ed967c30"
    );
    assert!(caps.active_queries);
    assert!(caps.liveness_telemetry);
    assert!(caps.sequence_management);
    assert!(caps.query_execution_stats);
    assert!(caps.wal_gc_monitoring);
    assert!(!caps.sessions_management);
    assert!(!caps.host_resource_metrics);
    assert_eq!(
        caps.capabilities
            .get("sequence_management")
            .map(String::as_str),
        Some("VERIFIED")
    );
    assert_eq!(
        caps.capabilities
            .get("query_execution_stats")
            .map(String::as_str),
        Some("VERIFIED")
    );
    assert_eq!(
        caps.capabilities
            .get("wal_gc_monitoring")
            .map(String::as_str),
        Some("VERIFIED")
    );
    assert_eq!(
        caps.capabilities
            .get("sessions_management")
            .map(String::as_str),
        Some("UNSUPPORTED")
    );
    assert_eq!(
        caps.capabilities.get("sequence_reset").map(String::as_str),
        Some("UNSUPPORTED")
    );
    assert_eq!(
        caps.capabilities
            .get("host_resource_metrics")
            .map(String::as_str),
        Some("UNSUPPORTED")
    );

    // 2. Unauthenticated negative controls -> 401
    for (method, uri) in [
        (Method::GET, "/v1/sequences"),
        (Method::POST, "/v1/sequences/foo/reset"),
        (Method::GET, "/v1/stats/queries"),
        (Method::GET, "/v1/admin/wal-gc"),
        (Method::POST, "/v1/admin/gc"),
        (Method::GET, "/v1/admin/sessions"),
        (Method::POST, "/v1/admin/sessions/s1/terminate"),
        (Method::GET, "/v1/telemetry/host"),
    ] {
        let (code, _, _) =
            call_api::<serde_json::Value>(&router, method, uri, None, None, None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED, "expected 401 on {uri}");
    }

    // Login owner
    let (st, login_opt, _) = call_api::<LoginResponse>(
        &router,
        Method::POST,
        "/v1/auth/login",
        None,
        None,
        Some(serde_json::json!({"username":"owner","password":"OwnerPass123!"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let owner_token = login_opt.unwrap().token;

    // Create secondary database tenant_b
    let (st, _, raw) = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/databases",
        Some(&owner_token),
        None,
        Some(serde_json::json!({"name": "tenant_b"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{raw}");

    // Create restricted users:
    // - reader_orders: Read on "orders" only (no global Read, not Admin)
    // - no_grants: zero permissions
    let (st, _, _) = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/users",
        Some(&owner_token),
        None,
        Some(serde_json::json!({
            "username": "reader_orders",
            "password": "ReaderPass123!",
            "grants": { "orders": ["read"] }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _, _) = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/users",
        Some(&owner_token),
        None,
        Some(serde_json::json!({
            "username": "no_grants",
            "password": "NoGrantsPass123!",
            "grants": {}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (_, reader_login, _) = call_api::<LoginResponse>(
        &router,
        Method::POST,
        "/v1/auth/login",
        None,
        None,
        Some(serde_json::json!({"username":"reader_orders","password":"ReaderPass123!"})),
    )
    .await;
    let reader_token = reader_login.unwrap().token;

    let (_, nogrant_login, _) = call_api::<LoginResponse>(
        &router,
        Method::POST,
        "/v1/auth/login",
        None,
        None,
        Some(serde_json::json!({"username":"no_grants","password":"NoGrantsPass123!"})),
    )
    .await;
    let nogrant_token = nogrant_login.unwrap().token;

    // 3. Non-admin RBAC negative controls -> 403
    for (method, uri) in [
        (Method::GET, "/v1/stats/queries"),
        (Method::GET, "/v1/admin/wal-gc"),
        (Method::POST, "/v1/admin/gc"),
        (Method::GET, "/v1/admin/sessions"),
        (Method::POST, "/v1/admin/sessions/s1/terminate"),
        (Method::GET, "/v1/telemetry/host"),
    ] {
        let (code, _, _) =
            call_api::<serde_json::Value>(&router, method, uri, Some(&reader_token), None, None)
                .await;
        assert_eq!(
            code,
            StatusCode::FORBIDDEN,
            "expected 403 for non-admin on {uri}"
        );
    }

    let (st, _, _) = call_api::<serde_json::Value>(
        &router,
        Method::GET,
        "/v1/sequences",
        Some(&nogrant_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 4. Sequences: create standalone sequence + identity-backed table, inspect + paginate + isolate
    let (st, _, raw) = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        None,
        Some(serde_json::json!({
            "vql": "CREATE SEQUENCE invoice_num_seq START 100 INCREMENT 5;",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{raw}");

    let (st, _, raw) = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        None,
        Some(serde_json::json!({
            "vql": "SELECT nextval('invoice_num_seq');",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{raw}");

    let (st, _, raw) = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        None,
        Some(serde_json::json!({
            "vql": "CREATE TABLE items (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, title TEXT);",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{raw}");

    let (st, _, raw) = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        None,
        Some(serde_json::json!({
            "vql": "INSERT INTO items (title) VALUES ('widget');",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{raw}");

    // Page 1 (limit=1)
    let (st, page1_opt, raw1) = call_api::<SequencesListResponse>(
        &router,
        Method::GET,
        "/v1/sequences?limit=1",
        Some(&owner_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{raw1}");
    let page1 = page1_opt.unwrap();
    assert_eq!(page1.sequences.len(), 1);
    let cursor = page1.next_cursor.clone().expect("expected next_cursor");

    // Page 2
    let (st, page2_opt, raw2) = call_api::<SequencesListResponse>(
        &router,
        Method::GET,
        &format!("/v1/sequences?limit=10&cursor={cursor}"),
        Some(&owner_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{raw2}");
    let page2 = page2_opt.unwrap();
    assert!(!page2.sequences.is_empty());

    let mut all_seqs = page1.sequences;
    all_seqs.extend(page2.sequences);
    let inv = all_seqs
        .iter()
        .find(|s| s.name == "invoice_num_seq")
        .expect("invoice_num_seq");
    assert_eq!(inv.start, 100);
    assert_eq!(inv.increment, 5);
    assert_eq!(inv.last_persisted_value, Some(100));
    assert!(inv.is_called);
    assert!(!inv.is_identity);

    let items_seq = all_seqs
        .iter()
        .find(|s| s.owner_table.as_deref() == Some("items"))
        .expect("items identity sequence");
    assert!(items_seq.is_identity);
    assert_eq!(items_seq.owner_column.as_deref(), Some("id"));
    assert_eq!(items_seq.last_persisted_value, Some(1));

    // reader_orders only has Read on 'orders', so must NOT see items or owner's standalone seq
    let (st, r_seqs, _) = call_api::<SequencesListResponse>(
        &router,
        Method::GET,
        "/v1/sequences",
        Some(&reader_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(r_seqs.unwrap().sequences.is_empty());

    // Cross-database isolation: tenant_b must see zero default sequences
    let (st, b_seqs, _) = call_api::<SequencesListResponse>(
        &router,
        Method::GET,
        "/v1/sequences?database=tenant_b",
        Some(&owner_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(b_seqs.unwrap().sequences.is_empty());

    // Invalid cursor -> 400; conflicting header & query db -> 400; reset -> 501
    let (st, _, _) = call_api::<serde_json::Value>(
        &router,
        Method::GET,
        "/v1/sequences?cursor=not_a_number",
        Some(&owner_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _, _) = call_api::<serde_json::Value>(
        &router,
        Method::GET,
        "/v1/sequences?database=tenant_b",
        Some(&owner_token),
        Some("default"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _, raw_reset) = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/sequences/invoice_num_seq/reset",
        Some(&owner_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_IMPLEMENTED, "{raw_reset}");
    assert!(raw_reset.contains("UNSUPPORTED_FEATURE"));

    // 5. Query stats: record PII-laden literals, bound params, comments, errors; verify redaction & isolation
    let _ = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        None,
        Some(serde_json::json!({
            "vql": "SELECT title FROM items /* top_secret_comment */ WHERE title = 'pii-alice@example.com' AND id = 987654321;",
            "params": { "secret_param": "SSN_999-99-9999" },
            "language": "sql"
        })),
    )
    .await;
    let _ = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        None,
        Some(serde_json::json!({
            "vql": "SELECT * FROM nonexistent_table_w65 WHERE k = 'bearer_tok_secret_xyz';",
            "language": "sql"
        })),
    )
    .await;

    let (st, stats_opt, stats_raw) = call_api::<QueryStatsResponse>(
        &router,
        Method::GET,
        "/v1/stats/queries?limit=50&sort=calls",
        Some(&owner_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{stats_raw}");
    for leaked in [
        "top_secret_comment",
        "pii-alice@example.com",
        "987654321",
        "SSN_999-99-9999",
        "bearer_tok_secret_xyz",
    ] {
        assert!(
            !stats_raw.contains(leaked),
            "stats leaked secret '{leaked}': {stats_raw}"
        );
    }
    let stats = stats_opt.unwrap();
    assert!(!stats.entries.is_empty());
    assert!(stats.entries.iter().any(|e| e.errors >= 1));

    // Cross-DB isolation for stats
    let (st, b_stats, _) = call_api::<QueryStatsResponse>(
        &router,
        Method::GET,
        "/v1/stats/queries?database=tenant_b",
        Some(&owner_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(b_stats.unwrap().entries.is_empty());

    // Invalid sort -> 400
    let (st, _, _) = call_api::<serde_json::Value>(
        &router,
        Method::GET,
        "/v1/stats/queries?sort=bogus",
        Some(&owner_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 6. WAL/GC read-only metadata: encrypted disk mode, checkpoint updates metadata, no host paths leaked
    let (st, ckpt_resp, raw_ckpt) = call_api::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/checkpoint",
        Some(&owner_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{raw_ckpt}");
    let ckpt_seq = ckpt_resp.unwrap()["commit_seq"].as_u64().unwrap();

    let (st, wal_opt, wal_raw) = call_api::<WalGcResponse>(
        &router,
        Method::GET,
        "/v1/admin/wal-gc",
        Some(&owner_token),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{wal_raw}");
    let tmp_str = tmp_dir.to_string_lossy();
    assert!(
        !wal_raw.contains(tmp_str.as_ref()),
        "leaked host data dir path: {wal_raw}"
    );
    assert!(
        !wal_raw.contains("wal.log"),
        "leaked raw wal filename: {wal_raw}"
    );
    let wal = wal_opt.unwrap();
    assert_eq!(wal.durability_mode, "disk_encrypted");
    assert!(wal.encryption_enabled);
    assert!(wal.checkpoint_format_version >= 1);
    assert_eq!(wal.last_checkpoint_seq, ckpt_seq);
    assert!(wal.checkpoints_completed >= 1);
    assert!(wal.last_checkpoint_duration_ms.is_some());

    // Explicit unsupported endpoints fail closed with 501 UNSUPPORTED_FEATURE for admin
    for (method, uri) in [
        (Method::POST, "/v1/admin/gc"),
        (Method::GET, "/v1/admin/sessions"),
        (Method::POST, "/v1/admin/sessions/s1/terminate"),
        (Method::GET, "/v1/telemetry/host"),
    ] {
        let (code, _, raw) =
            call_api::<serde_json::Value>(&router, method, uri, Some(&owner_token), None, None)
                .await;
        assert_eq!(
            code,
            StatusCode::NOT_IMPLEMENTED,
            "expected 501 on {uri}: {raw}"
        );
        assert!(
            raw.contains("UNSUPPORTED_FEATURE"),
            "missing code on {uri}: {raw}"
        );
    }

    engine.shutdown_and_wait().await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
