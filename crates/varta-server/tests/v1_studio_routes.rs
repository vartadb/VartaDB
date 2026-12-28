#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use tower_service::Service;
use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig};
use varta_protocol::{
    AdminAuditResponse, AdminUsersResponse, BackupResponse, BeginTxnResponse, CapabilitiesResponse,
    CatalogResponse, CommitResponse, ContractsListResponse, LoginResponse, QueryLanguage,
    RestoreResponse,
};
use varta_query::Params;
use varta_security::{Credentials, EncryptionKey, Permission, SecretString};
use varta_server::build_router_with_backup_root;
use varta_storage::DiskConfig;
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
    assert!(
        caps.engine_commit == "unknown"
            || (caps.engine_commit.len() == 40
                && caps.engine_commit.bytes().all(|b| b.is_ascii_hexdigit())),
        "unexpected engine_commit: {}",
        caps.engine_commit
    );
    assert_eq!(caps.sessions_management, "UNSUPPORTED");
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

#[tokio::test]
async fn r12_admin_checkpoint_backup_restore_return_logical_commit_seq() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "varta_r12_server_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let data_dir = tmp_dir.join("data");
    let backup_root = tmp_dir.join("backup_root");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&backup_root).unwrap();

    let db_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let bak_key_hex: String = bak_key
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let rst_key_hex: String = rst_key
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(db_key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    let engine = Engine::open(cfg).await.unwrap();
    engine
        .bootstrap_owner("owner", &SecretString::new("OwnerPass123!".to_string()))
        .unwrap();

    let router = build_router_with_backup_root(
        engine.clone(),
        Limits::default(),
        2 * 1024 * 1024,
        Some(backup_root),
    );

    let (status, login, _) = call_json::<LoginResponse>(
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
    let token = login.expect("owner login").token;

    for sql in [
        "CREATE TABLE items (_id TEXT PRIMARY KEY, tag TEXT, n INT);",
        "CREATE UNIQUE INDEX idx_items_tag ON items (tag);",
        "CREATE SEQUENCE seq_items START 1 INCREMENT 1 NO CYCLE;",
    ] {
        let (st, _, _) = call_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/query",
            Some(&token),
            Some(serde_json::json!({ "vql": sql, "language": "sql" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    for i in 1..=3 {
        let (st, _, _) = call_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/query",
            Some(&token),
            Some(serde_json::json!({
                "vql": "SELECT NEXTVAL('seq_items') AS v;",
                "language": "sql"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let (st, _, _) = call_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/query",
            Some(&token),
            Some(serde_json::json!({
                "vql": format!("INSERT INTO items (_id, tag, n) VALUES ('i{i:02}', 't{i:02}', {i});"),
                "language": "sql"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    for _ in 0..5 {
        let (st, _, _) = call_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/query",
            Some(&token),
            Some(serde_json::json!({
                "vql": "SELECT NEXTVAL('seq_items') AS v;",
                "language": "sql"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 1. POST /v1/admin/checkpoint returns logical commit_seq=3 and wal_seq=14.
    let (st, ckpt_resp, _) = call_json::<CommitResponse>(
        &router,
        Method::POST,
        "/v1/admin/checkpoint",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ckpt_resp = ckpt_resp.expect("checkpoint response");
    assert_eq!(ckpt_resp.commit_seq, 3);
    assert_eq!(ckpt_resp.wal_seq, Some(14));

    // 2. Immediate backup (frames_copied == 0) returns commit_seq=3, wal_seq=14.
    let (st, bak_empty, _) = call_json::<BackupResponse>(
        &router,
        Method::POST,
        "/v1/admin/backup",
        Some(&token),
        Some(serde_json::json!({
            "backup_name": "bak_empty",
            "backup_key_hex": bak_key_hex,
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bak_empty = bak_empty.expect("bak_empty response");
    assert_eq!(bak_empty.commit_seq, 3);
    assert_eq!(bak_empty.wal_seq, Some(14));
    assert_eq!(bak_empty.commit_seq_verified, Some(true));

    // 3. Full restore of bak_empty returns logical commit_seq=3 (never wal_seq=14).
    let (st, rst_empty, _) = call_json::<RestoreResponse>(
        &router,
        Method::POST,
        "/v1/admin/restore",
        Some(&token),
        Some(serde_json::json!({
            "backup_name": "bak_empty",
            "target_name": "rst_empty",
            "backup_key_hex": bak_key_hex,
            "target_key_hex": rst_key_hex,
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rst_empty = rst_empty.expect("rst_empty");
    assert_eq!(rst_empty.commit_seq, 3);
    assert_eq!(rst_empty.wal_seq, Some(14));
    assert_eq!(rst_empty.commit_seq_verified, Some(true));

    // 4. 2x NEXTVAL only keeps commit_seq=3 (NO backward jump) while wal_seq=16.
    for _ in 0..2 {
        let (st, _, _) = call_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/query",
            Some(&token),
            Some(serde_json::json!({
                "vql": "SELECT NEXTVAL('seq_items') AS v;",
                "language": "sql"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, bak_nv, _) = call_json::<BackupResponse>(
        &router,
        Method::POST,
        "/v1/admin/backup",
        Some(&token),
        Some(serde_json::json!({
            "backup_name": "bak_nv",
            "backup_key_hex": bak_key_hex,
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bak_nv = bak_nv.expect("bak_nv response");
    assert_eq!(bak_nv.commit_seq, 3);
    assert_eq!(bak_nv.wal_seq, Some(16));

    // 5. +12 DML inserts -> commit_seq=15, wal_seq=28; restore returns commit_seq=15.
    for i in 4..=15 {
        let (st, _, _) = call_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/query",
            Some(&token),
            Some(serde_json::json!({
                "vql": format!("INSERT INTO items (_id, tag, n) VALUES ('i{i:02}', 't{i:02}', {i});"),
                "language": "sql"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, bak_delta, _) = call_json::<BackupResponse>(
        &router,
        Method::POST,
        "/v1/admin/backup",
        Some(&token),
        Some(serde_json::json!({
            "backup_name": "bak_delta",
            "backup_key_hex": bak_key_hex,
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bak_delta = bak_delta.expect("bak_delta response");
    assert_eq!(bak_delta.commit_seq, 15);
    assert_eq!(bak_delta.wal_seq, Some(28));

    let (st, rst_delta, _) = call_json::<RestoreResponse>(
        &router,
        Method::POST,
        "/v1/admin/restore",
        Some(&token),
        Some(serde_json::json!({
            "backup_name": "bak_delta",
            "target_name": "rst_delta",
            "backup_key_hex": bak_key_hex,
            "target_key_hex": rst_key_hex,
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rst_delta = rst_delta.expect("rst_delta");
    assert_eq!(rst_delta.commit_seq, 15);
    assert_eq!(rst_delta.wal_seq, Some(28));
    assert_eq!(rst_delta.commit_seq_verified, Some(true));

    // 6. Transaction commit response omits optional wal_seq when unset.
    let (st, txn, _) = call_json::<BeginTxnResponse>(
        &router,
        Method::POST,
        "/v1/transactions",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let txn_id = txn.expect("begin txn").transaction_id;
    let (st, commit_resp, commit_bytes) = call_json::<CommitResponse>(
        &router,
        Method::POST,
        &format!("/v1/transactions/{txn_id}/commit"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(commit_resp.expect("commit resp").wal_seq, None);
    let commit_json: serde_json::Value = serde_json::from_slice(&commit_bytes).unwrap();
    assert!(commit_json.get("wal_seq").is_none());

    engine.shutdown_and_wait().await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn r12_admin_checkpoint_concurrent_commits_match_persisted_snapshot() {
    use std::io::BufReader;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use varta_security::AeadCipher;
    use varta_storage::format::{
        decode_frame, decode_frame_with_version, FrameRead, FORMAT_VERSION, FORMAT_VERSION_V2,
        MAGIC_MANIFEST,
    };
    use varta_storage::{
        read_chunked_live_checkpoint_stream, validate_checkpoint_json_meta_streaming, Manifest,
    };

    let tmp_dir = std::env::temp_dir().join(format!(
        "varta_r12_server_conc_ckpt_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let data_dir = tmp_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let db_key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&db_key);
    let max_frame = DiskConfig::default().max_frame_bytes;

    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(db_key.clone()),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            concurrent_checkpoint: true,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    let engine = Engine::open(cfg).await.unwrap();
    engine
        .bootstrap_owner("owner", &SecretString::new("OwnerPass123!".to_string()))
        .unwrap();
    let router =
        build_router_with_backup_root(engine.clone(), Limits::default(), 2 * 1024 * 1024, None);

    let (st, login, _) = call_json::<LoginResponse>(
        &router,
        Method::POST,
        "/v1/auth/login",
        None,
        Some(serde_json::json!({ "username": "owner", "password": "OwnerPass123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login.unwrap().token;

    for sql in [
        "CREATE TABLE items (_id TEXT PRIMARY KEY, tag TEXT);",
        "CREATE SEQUENCE seq_items START 1 INCREMENT 1 NO CYCLE;",
    ] {
        let (st, _, _) = call_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/query",
            Some(&token),
            Some(serde_json::json!({ "vql": sql, "language": "sql" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    for _ in 0..4 {
        let (st, _, _) = call_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/query",
            Some(&token),
            Some(serde_json::json!({ "vql": "SELECT NEXTVAL('seq_items') AS v;", "language": "sql" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let read_persisted_live_ckpt = || -> (u64, Option<u64>) {
        let manifest_path = data_dir.join("manifest.vdb");
        let mut hdr = [0u8; 6];
        {
            use std::io::Read;
            let mut hf = std::fs::File::open(&manifest_path).unwrap();
            hf.read_exact(&mut hdr).unwrap();
        }
        let ver = u16::from_le_bytes([hdr[4], hdr[5]]);
        assert!(
            ver == FORMAT_VERSION || ver == FORMAT_VERSION_V2,
            "unexpected manifest version {ver}"
        );
        let f = std::fs::File::open(&manifest_path).unwrap();
        let mut r = BufReader::new(f);
        let frame = if ver == FORMAT_VERSION {
            decode_frame(&mut r, MAGIC_MANIFEST, max_frame, Some(&cipher))
        } else {
            decode_frame_with_version(
                &mut r,
                MAGIC_MANIFEST,
                FORMAT_VERSION_V2,
                max_frame,
                Some(&cipher),
            )
        }
        .unwrap();
        let payload = match frame {
            FrameRead::Ok { payload, .. } => Some(payload),
            _ => None,
        };
        let payload = payload.expect("expected FrameRead::Ok for manifest frame");
        let m: Manifest = serde_json::from_slice(&payload).unwrap();
        let cs = read_chunked_live_checkpoint_stream(
            &data_dir,
            m.checkpoint_file.as_deref().unwrap(),
            m.checkpoint_seq,
            m.checkpoint_generation,
            max_frame,
            Some(&cipher),
            |reader| validate_checkpoint_json_meta_streaming(reader, m.checkpoint_seq),
        )
        .unwrap();
        (m.checkpoint_seq, cs)
    };

    for round in 0..6u64 {
        let start = Arc::new(tokio::sync::Barrier::new(2));
        let stop = Arc::new(AtomicBool::new(false));
        let w_router = router.clone();
        let w_tok = token.clone();
        let w_start = Arc::clone(&start);
        let w_stop = Arc::clone(&stop);
        let writer = tokio::spawn(async move {
            w_start.wait().await;
            let mut n = 0u64;
            while !w_stop.load(Ordering::Relaxed) && n < 40 {
                let (st, _, _) = call_json::<serde_json::Value>(
                    &w_router,
                    Method::POST,
                    "/v1/query",
                    Some(&w_tok),
                    Some(serde_json::json!({
                        "vql": format!("INSERT INTO items (_id, tag) VALUES ('r{round}_{n:03}', 't{round}_{n:03}');"),
                        "language": "sql"
                    })),
                )
                .await;
                assert_eq!(st, StatusCode::OK);
                n += 1;
            }
            n
        });

        start.wait().await;
        let (st, ckpt_resp, _) = call_json::<CommitResponse>(
            &router,
            Method::POST,
            "/v1/admin/checkpoint",
            Some(&token),
            None,
        )
        .await;
        stop.store(true, Ordering::Relaxed);
        let written = writer.await.unwrap();
        assert_eq!(st, StatusCode::OK);
        assert!(written >= 1);
        let ckpt_resp = ckpt_resp.expect("checkpoint response");
        let (persisted_ws, persisted_cs) = read_persisted_live_ckpt();
        assert_eq!(ckpt_resp.wal_seq, Some(persisted_ws));
        assert_eq!(Some(ckpt_resp.commit_seq), persisted_cs);
        assert!(ckpt_resp.commit_seq <= persisted_ws);
        // Latest commit seq must never be behind the checkpoint's snapshot.
        assert!(engine.metrics().latest_commit_seq >= ckpt_resp.commit_seq);
    }

    engine.shutdown_and_wait().await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn w82_alpha3_atomic_restore_no_orphan_audit_disjoint_and_wrong_key_400() {
    use varta_security::AeadCipher;
    use varta_storage::{read_backup_manifest_v2, write_backup_manifest_v2};

    let tmp_dir = std::env::temp_dir().join(format!("varta_w82_rst_{}", uuid::Uuid::new_v4()));
    let data_dir = tmp_dir.join("data");
    let backup_root = tmp_dir.join("backups_root");
    let nested_backup = data_dir.join("nested_backups");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&backup_root).unwrap();
    std::fs::create_dir_all(&nested_backup).unwrap();

    // 1. Disjoint path validation: reject equal, nested backup inside data, and parent backup.
    assert!(varta_server::validate_backup_root_disjoint(&data_dir, &data_dir).is_err());
    assert!(varta_server::validate_backup_root_disjoint(&nested_backup, &data_dir).is_err());
    assert!(varta_server::validate_backup_root_disjoint(&tmp_dir, &data_dir).is_err());
    assert!(varta_server::validate_backup_root_disjoint(&backup_root, &data_dir).is_ok());

    let db_key = EncryptionKey::generate();
    let bk_key = EncryptionKey::generate();
    let tgt_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let to_hex =
        |k: &EncryptionKey| -> String { k.as_bytes().iter().map(|b| format!("{b:02x}")).collect() };

    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(db_key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    let engine = Engine::open(cfg).await.unwrap();
    engine
        .bootstrap_owner("owner", &SecretString::new("OwnerPass123!".to_string()))
        .unwrap();

    let router = build_router_with_backup_root(
        engine.clone(),
        Limits::default(),
        1024 * 1024,
        Some(backup_root.clone()),
    );

    let (status, login, _) = call_json::<LoginResponse>(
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
    let owner_token = login.expect("owner login").token;

    let (st, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        Some(serde_json::json!({
            "vql": "CREATE TABLE items (_id TEXT PRIMARY KEY, tag TEXT NOT NULL);",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        Some(serde_json::json!({
            "vql": "INSERT INTO items (_id, tag) VALUES ('k1', 'v1');",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call_json::<CommitResponse>(
        &router,
        Method::POST,
        "/v1/admin/checkpoint",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Take a verified encrypted backup, then clone it with checkpoint_commit_seq stripped.
    let (st, bk_resp, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/backup",
        Some(&owner_token),
        Some(serde_json::json!({
            "backup_name": "b_modern",
            "backup_key_hex": to_hex(&bk_key),
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bk_resp.unwrap()["commit_seq_verified"], true);

    let modern_dir = backup_root.join("backups").join("b_modern");
    let legacy_dir = backup_root.join("backups").join("b_legacy");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    for entry in std::fs::read_dir(&modern_dir).unwrap() {
        let e = entry.unwrap();
        std::fs::copy(e.path(), legacy_dir.join(e.file_name())).unwrap();
    }
    let bk_cipher = AeadCipher::new(&bk_key);
    let mut manifest = read_backup_manifest_v2(&legacy_dir, Some(&bk_cipher)).unwrap();
    manifest.checkpoint_commit_seq = None;
    manifest.wal_archive_first_seq = None;
    manifest.wal_archive_last_seq = None;
    write_backup_manifest_v2(&legacy_dir, &manifest, Some(&bk_cipher)).unwrap();

    // 3. Rejected legacy restore returns 501 AND leaves ZERO orphan dir AND retry is still 501.
    for _attempt in 0..2 {
        let (st, _, raw) = call_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/admin/restore",
            Some(&owner_token),
            Some(serde_json::json!({
                "backup_name": "b_legacy",
                "target_name": "r_legacy",
                "backup_key_hex": to_hex(&bk_key),
                "target_key_hex": to_hex(&tgt_key),
                "allow_unencrypted": false
            })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::NOT_IMPLEMENTED,
            "body={}",
            String::from_utf8_lossy(&raw)
        );
        assert!(!backup_root.join("restored").join("r_legacy").exists());
    }

    // 4. Wrong-key restore returns 400 Bad Request (not 500) with no leftover staging dir.
    let (st, _, raw) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/restore",
        Some(&owner_token),
        Some(serde_json::json!({
            "backup_name": "b_modern",
            "target_name": "r_wrong_key",
            "backup_key_hex": to_hex(&wrong_key),
            "target_key_hex": to_hex(&tgt_key),
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "body={}",
        String::from_utf8_lossy(&raw)
    );
    assert!(!backup_root.join("restored").join("r_wrong_key").exists());
    let leftovers: Vec<_> = std::fs::read_dir(backup_root.join("restored"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert!(leftovers.is_empty(), "leftover staging dirs: {leftovers:?}");

    // 5. Valid modern restore succeeds with 200 OK and audit log records both deny and allow.
    let (st, rst_ok, raw) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/restore",
        Some(&owner_token),
        Some(serde_json::json!({
            "backup_name": "b_modern",
            "target_name": "r_ok",
            "backup_key_hex": to_hex(&bk_key),
            "target_key_hex": to_hex(&tgt_key),
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body={}", String::from_utf8_lossy(&raw));
    assert_eq!(rst_ok.unwrap()["commit_seq_verified"], true);
    assert!(backup_root.join("restored").join("r_ok").exists());

    let (st, audit_resp, _) = call_json::<serde_json::Value>(
        &router,
        Method::GET,
        "/v1/admin/audit",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let entries = audit_resp.unwrap()["entries"].as_array().unwrap().clone();
    let restore_decisions: Vec<String> = entries
        .iter()
        .filter(|e| e["action"] == "restore_backup")
        .map(|e| {
            format!(
                "{}:{}",
                e["decision"].as_str().unwrap_or(""),
                e["outcome"].as_str().unwrap_or("")
            )
        })
        .collect();
    assert!(
        restore_decisions
            .iter()
            .any(|s| s == "deny:UNSUPPORTED_VERSION"),
        "{restore_decisions:?}"
    );
    assert!(
        restore_decisions.iter().any(|s| s == "deny:CORRUPTION"),
        "{restore_decisions:?}"
    );
    assert!(
        restore_decisions.iter().any(|s| s == "allow:ok"),
        "{restore_decisions:?}"
    );

    engine.shutdown_and_wait().await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn w82_trackk_restore_concurrency_symlink_sentinel_reopen_and_v1_fixture() {
    use std::collections::BTreeMap;
    use varta_security::AeadCipher;
    use varta_storage::format::{encode_frame, FORMAT_VERSION, MAGIC_MANIFEST};
    use varta_storage::{write_checkpoint_artifact, CheckpointState, Manifest};

    let tmp_dir = std::env::temp_dir().join(format!("varta_w82_trackk_{}", uuid::Uuid::new_v4()));
    let data_dir = tmp_dir.join("data");
    let backup_root = tmp_dir.join("backups_root");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&backup_root).unwrap();

    // 1. Symlink / canonical path overlap rejection (both direct symlink and non-existent child).
    #[cfg(unix)]
    {
        let link_to_data = tmp_dir.join("data_symlink");
        std::os::unix::fs::symlink(&data_dir, &link_to_data).unwrap();
        assert!(
            varta_server::validate_backup_root_disjoint(&link_to_data, &data_dir).is_err(),
            "symlink pointing directly to data_dir must be rejected"
        );
        assert!(
            varta_server::validate_backup_root_disjoint(
                &link_to_data.join("future_backups"),
                &data_dir
            )
            .is_err(),
            "non-existent child under symlink pointing to data_dir must be rejected"
        );
        let link_to_parent = tmp_dir.join("parent_symlink");
        std::os::unix::fs::symlink(&tmp_dir, &link_to_parent).unwrap();
        assert!(
            varta_server::validate_backup_root_disjoint(&link_to_parent, &data_dir).is_err(),
            "symlink pointing to ancestor of data_dir must be rejected"
        );
    }

    let db_key = EncryptionKey::generate();
    let bk_key = EncryptionKey::generate();
    let tgt_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let to_hex =
        |k: &EncryptionKey| -> String { k.as_bytes().iter().map(|b| format!("{b:02x}")).collect() };

    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(db_key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    let engine = Engine::open(cfg).await.unwrap();
    engine
        .bootstrap_owner("owner", &SecretString::new("OwnerPass123!".to_string()))
        .unwrap();

    let router = build_router_with_backup_root(
        engine.clone(),
        Limits::default(),
        1024 * 1024,
        Some(backup_root.clone()),
    );

    let (status, login, _) = call_json::<LoginResponse>(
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
    let owner_token = login.expect("owner login").token;

    let (st, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        Some(serde_json::json!({
            "vql": "CREATE TABLE items (_id TEXT PRIMARY KEY, tag TEXT NOT NULL);",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        Some(serde_json::json!({
            "vql": "INSERT INTO items (_id, tag) VALUES ('k1', 'v1');",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call_json::<CommitResponse>(
        &router,
        Method::POST,
        "/v1/admin/checkpoint",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Take a verified encrypted v2 backup.
    let (st, bk_resp, raw) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/backup",
        Some(&owner_token),
        Some(serde_json::json!({
            "backup_name": "b_modern",
            "backup_key_hex": to_hex(&bk_key),
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body={}", String::from_utf8_lossy(&raw));
    let bk_json = bk_resp.unwrap();
    assert_eq!(bk_json["commit_seq_verified"], true);

    // 2. Non-empty existing target dir preservation + audit deny:ALREADY_EXISTS.
    let existing_dir = backup_root.join("restored").join("existing_db");
    std::fs::create_dir_all(&existing_dir).unwrap();
    let sentinel_path = existing_dir.join("sentinel.txt");
    std::fs::write(&sentinel_path, b"do-not-clobber").unwrap();

    let (st, _, raw) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/restore",
        Some(&owner_token),
        Some(serde_json::json!({
            "backup_name": "b_modern",
            "target_name": "existing_db",
            "backup_key_hex": to_hex(&bk_key),
            "target_key_hex": to_hex(&tgt_key),
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "expected 409 for non-empty target, body={}",
        String::from_utf8_lossy(&raw)
    );
    assert_eq!(std::fs::read(&sentinel_path).unwrap(), b"do-not-clobber");

    // 3. Concurrent restore requests targeting the exact same target_name.
    let payload_race = serde_json::json!({
        "backup_name": "b_modern",
        "target_name": "r_race",
        "backup_key_hex": to_hex(&bk_key),
        "target_key_hex": to_hex(&tgt_key),
        "allow_unencrypted": false
    });
    let r1 = router.clone();
    let r2 = router.clone();
    let tok1 = owner_token.clone();
    let tok2 = owner_token.clone();
    let p1 = payload_race.clone();
    let p2 = payload_race;
    let (res1, res2) = tokio::join!(
        call_json::<serde_json::Value>(
            &r1,
            Method::POST,
            "/v1/admin/restore",
            Some(&tok1),
            Some(p1)
        ),
        call_json::<serde_json::Value>(
            &r2,
            Method::POST,
            "/v1/admin/restore",
            Some(&tok2),
            Some(p2)
        ),
    );
    let statuses = [res1.0, res2.0];
    let ok_count = statuses.iter().filter(|s| **s == StatusCode::OK).count();
    let conflict_count = statuses
        .iter()
        .filter(|s| **s == StatusCode::CONFLICT)
        .count();
    assert_eq!(
        ok_count,
        1,
        "exactly one concurrent restore must succeed, got statuses={statuses:?} b1={} b2={}",
        String::from_utf8_lossy(&res1.2),
        String::from_utf8_lossy(&res2.2)
    );
    assert_eq!(
        conflict_count, 1,
        "competing concurrent restore must fail cleanly with 409, got statuses={statuses:?} b1={} b2={}",
        String::from_utf8_lossy(&res1.2),
        String::from_utf8_lossy(&res2.2)
    );
    let ok_body = if res1.0 == StatusCode::OK {
        res1.1.unwrap()
    } else {
        res2.1.unwrap()
    };
    assert_eq!(ok_body["commit_seq_verified"], true);
    let rst_commit_seq = ok_body["commit_seq"].as_u64().unwrap();
    let rst_wal_seq = ok_body["wal_seq"].as_u64().unwrap();
    assert!(
        rst_commit_seq <= rst_wal_seq,
        "expected commit_seq ({rst_commit_seq}) <= wal_seq ({rst_wal_seq})"
    );

    // Zero .staging-* directories remain after concurrent restore.
    let staging_leftovers: Vec<String> = std::fs::read_dir(backup_root.join("restored"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(".staging-"))
        .collect();
    assert!(
        staging_leftovers.is_empty(),
        "leftover staging dirs after concurrent restore: {staging_leftovers:?}"
    );

    // 4. Real monolithic v1 (format_version=1) encrypted backup fixture.
    let v1_dir = backup_root.join("backups").join("b_v1");
    std::fs::create_dir_all(&v1_dir).unwrap();
    let bk_cipher = AeadCipher::new(&bk_key);
    let v1_state = CheckpointState {
        seq: 3,
        collections: BTreeMap::new(),
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: Vec::new(),
        idempotency_fingerprints: Vec::new(),
    };
    let v1_ckpt_name =
        write_checkpoint_artifact(&v1_dir, 64 * 1024 * 1024, Some(&bk_cipher), &v1_state).unwrap();
    let v1_manifest = Manifest {
        format_version: FORMAT_VERSION,
        encrypted: true,
        checkpoint_seq: v1_state.seq,
        checkpoint_file: Some(v1_ckpt_name),
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 0,
        checkpoint_chunked: false,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    let v1_manifest_bytes = serde_json::to_vec(&v1_manifest).unwrap();
    let v1_frame = encode_frame(
        MAGIC_MANIFEST,
        v1_state.seq,
        &v1_manifest_bytes,
        64 * 1024 * 1024,
        Some(&bk_cipher),
    )
    .unwrap();
    std::fs::write(v1_dir.join("manifest.vdb"), v1_frame).unwrap();

    // Direct varta_core::restore_backup_outcome succeeds on v1 with unverified commit_seq=None.
    let v1_direct_target = tmp_dir.join("v1_direct_restored");
    let v1_outcome = varta_core::restore_backup_outcome(
        &v1_dir,
        &v1_direct_target,
        Some(&bk_key),
        Some(&tgt_key),
        false,
    )
    .unwrap();
    assert_eq!(v1_outcome.commit_seq, None);
    assert_eq!(v1_outcome.wal_seq, Some(3));
    assert!(!v1_outcome.commit_seq_verified);

    // HTTP /v1/admin/restore rejects monolithic v1 fail-closed with 501 and leaves zero orphans.
    let (st, _, raw) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/restore",
        Some(&owner_token),
        Some(serde_json::json!({
            "backup_name": "b_v1",
            "target_name": "r_v1",
            "backup_key_hex": to_hex(&bk_key),
            "target_key_hex": to_hex(&tgt_key),
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_IMPLEMENTED,
        "monolithic v1 backup must be rejected fail-closed over HTTP, body={}",
        String::from_utf8_lossy(&raw)
    );
    assert!(!backup_root.join("restored").join("r_v1").exists());
    let staging_leftovers_v1: Vec<String> = std::fs::read_dir(backup_root.join("restored"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(".staging-"))
        .collect();
    assert!(
        staging_leftovers_v1.is_empty(),
        "leftover staging dirs after v1 rejection: {staging_leftovers_v1:?}"
    );

    // Verify audit log entries for ALREADY_EXISTS, UNSUPPORTED_VERSION, and allow:ok.
    let (st, audit_resp, _) = call_json::<serde_json::Value>(
        &router,
        Method::GET,
        "/v1/admin/audit",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let entries = audit_resp.unwrap()["entries"].as_array().unwrap().clone();
    let restore_decisions: Vec<String> = entries
        .iter()
        .filter(|e| e["action"] == "restore_backup")
        .map(|e| {
            format!(
                "{}:{}",
                e["decision"].as_str().unwrap_or(""),
                e["outcome"].as_str().unwrap_or("")
            )
        })
        .collect();
    assert!(
        restore_decisions.iter().any(|s| s == "deny:ALREADY_EXISTS"),
        "expected deny:ALREADY_EXISTS in {restore_decisions:?}"
    );
    assert!(
        restore_decisions
            .iter()
            .any(|s| s == "deny:UNSUPPORTED_VERSION"),
        "expected deny:UNSUPPORTED_VERSION in {restore_decisions:?}"
    );
    assert_eq!(
        restore_decisions
            .iter()
            .filter(|s| *s == "allow:ok")
            .count(),
        1,
        "expected exactly one allow:ok in {restore_decisions:?}"
    );

    // 5. Durable security catalog preservation & logical vs physical seq verification on reopen.
    let restored_dir = backup_root.join("restored").join("r_race");
    assert!(restored_dir.exists());

    // Wrong key reopen fails closed.
    let wrong_cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: restored_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(wrong_key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    assert!(
        Engine::open(wrong_cfg).await.is_err(),
        "reopening restored directory with wrong key must fail closed"
    );

    // Right key reopen preserves security catalog, data, and commit_seq <= wal_seq.
    let ok_cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: restored_dir,
            disk_config: DiskConfig {
                encryption_key: Some(tgt_key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    let reopened = Engine::open(ok_cfg).await.unwrap();
    let rm = reopened.metrics();
    assert!(
        rm.latest_commit_seq <= rm.latest_wal_seq,
        "reopened commit_seq ({}) must be <= wal_seq ({})",
        rm.latest_commit_seq,
        rm.latest_wal_seq
    );
    assert_eq!(rm.latest_commit_seq, rst_commit_seq);

    let r_router =
        build_router_with_backup_root(reopened.clone(), Limits::default(), 1024 * 1024, None);
    let (bad_st, _, _) = call_json::<LoginResponse>(
        &r_router,
        Method::POST,
        "/v1/auth/login",
        None,
        Some(serde_json::json!({
            "username": "owner",
            "password": "WrongPassword!"
        })),
    )
    .await;
    assert_eq!(
        bad_st,
        StatusCode::UNAUTHORIZED,
        "restored durable security catalog must reject wrong password"
    );
    let (good_st, r_login, _) = call_json::<LoginResponse>(
        &r_router,
        Method::POST,
        "/v1/auth/login",
        None,
        Some(serde_json::json!({
            "username": "owner",
            "password": "OwnerPass123!"
        })),
    )
    .await;
    assert_eq!(good_st, StatusCode::OK);
    let r_token = r_login.expect("reopened owner login").token;
    let (q_st, q_resp, _) = call_json::<serde_json::Value>(
        &r_router,
        Method::POST,
        "/v1/query",
        Some(&r_token),
        Some(serde_json::json!({
            "vql": "SELECT _id, tag FROM items WHERE _id = 'k1';",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(q_st, StatusCode::OK);
    let rows = q_resp.unwrap()["rows"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["tag"], "v1");

    reopened.shutdown_and_wait().await;
    engine.shutdown_and_wait().await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn w82_trackr_empty_target_interrupted_staging_and_security_catalog_crash_consistency() {
    let tmp_dir = std::env::temp_dir().join(format!("varta_w82_trackr_{}", uuid::Uuid::new_v4()));
    let data_dir = tmp_dir.join("data");
    let backup_root = tmp_dir.join("backups_root");
    let restored_root = backup_root.join("restored");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&backup_root).unwrap();

    let db_key = EncryptionKey::generate();
    let bk_key = EncryptionKey::generate();
    let tgt_key = EncryptionKey::generate();
    let to_hex =
        |k: &EncryptionKey| -> String { k.as_bytes().iter().map(|b| format!("{b:02x}")).collect() };

    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: data_dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(db_key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    let engine = Engine::open(cfg).await.unwrap();
    engine
        .bootstrap_owner("owner", &SecretString::new("OwnerPass123!".to_string()))
        .unwrap();

    let router = build_router_with_backup_root(
        engine.clone(),
        Limits::default(),
        1024 * 1024,
        Some(backup_root.clone()),
    );

    let (status, login, _) = call_json::<LoginResponse>(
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
    let owner_token = login.expect("owner login").token;

    let (st, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        Some(serde_json::json!({
            "vql": "CREATE TABLE items (_id TEXT PRIMARY KEY, tag TEXT NOT NULL);",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/query",
        Some(&owner_token),
        Some(serde_json::json!({
            "vql": "INSERT INTO items (_id, tag) VALUES ('k1', 'v1');",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = call_json::<CommitResponse>(
        &router,
        Method::POST,
        "/v1/admin/checkpoint",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, bk_resp, raw) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/backup",
        Some(&owner_token),
        Some(serde_json::json!({
            "backup_name": "b_trackr",
            "backup_key_hex": to_hex(&bk_key),
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body={}", String::from_utf8_lossy(&raw));
    assert_eq!(bk_resp.unwrap()["commit_seq_verified"], true);

    // 1. Pre-existing empty destination directory (and symlink to an empty dir) must fail closed
    //    with 409 Conflict under strict no-replace semantics, leaving them untouched and leaving
    //    zero `.staging-*` directories behind.
    let empty_target = restored_root.join("empty_target");
    std::fs::create_dir_all(&empty_target).unwrap();
    let (st, _, raw) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/restore",
        Some(&owner_token),
        Some(serde_json::json!({
            "backup_name": "b_trackr",
            "target_name": "empty_target",
            "backup_key_hex": to_hex(&bk_key),
            "target_key_hex": to_hex(&tgt_key),
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "pre-existing empty directory must return 409 Conflict, body={}",
        String::from_utf8_lossy(&raw)
    );
    assert!(
        std::fs::read_dir(&empty_target).unwrap().next().is_none(),
        "pre-existing empty directory must remain empty"
    );

    #[cfg(unix)]
    {
        let external_empty = tmp_dir.join("external_empty_dir");
        std::fs::create_dir_all(&external_empty).unwrap();
        let empty_symlink = restored_root.join("empty_symlink");
        std::os::unix::fs::symlink(&external_empty, &empty_symlink).unwrap();
        let (st, _, raw) = call_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/admin/restore",
            Some(&owner_token),
            Some(serde_json::json!({
                "backup_name": "b_trackr",
                "target_name": "empty_symlink",
                "backup_key_hex": to_hex(&bk_key),
                "target_key_hex": to_hex(&tgt_key),
                "allow_unencrypted": false
            })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::CONFLICT,
            "symlink to empty directory must return 409 Conflict, body={}",
            String::from_utf8_lossy(&raw)
        );
        assert!(std::fs::symlink_metadata(&empty_symlink)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(
            std::fs::read_dir(&external_empty).unwrap().next().is_none(),
            "symlink target directory must remain empty"
        );
    }

    let staging_after_reject: Vec<String> = std::fs::read_dir(&restored_root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(".staging-"))
        .collect();
    assert!(
        staging_after_reject.is_empty(),
        "unexpected staging dirs after empty/symlink rejection: {staging_after_reject:?}"
    );

    // 2. Interrupted restore before publication: leftover `.staging-interrupted` inside restored/
    //    must not appear in /v1/databases, cannot be attached via X-Varta-Database, and must not
    //    block restoring a valid target_name.
    let interrupted_staging = restored_root.join(".staging-interrupted");
    std::fs::create_dir_all(&interrupted_staging).unwrap();
    let partial_marker = interrupted_staging.join("partial.tmp");
    std::fs::write(&partial_marker, b"interrupted-before-rename").unwrap();

    let (st, dbs_resp, raw) = call_json::<serde_json::Value>(
        &router,
        Method::GET,
        "/v1/databases",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body={}", String::from_utf8_lossy(&raw));
    let db_names: Vec<String> = dbs_resp.unwrap()["databases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        db_names,
        vec!["default".to_string()],
        "leftover .staging-interrupted must not appear in /v1/databases"
    );

    let mut attach_router = router.clone();
    let attach_req = Request::builder()
        .method(Method::POST)
        .uri("/v1/query")
        .header("authorization", format!("Bearer {owner_token}"))
        .header("content-type", "application/json")
        .header("x-varta-database", ".staging-interrupted")
        .body(Body::from(
            serde_json::to_vec(&serde_json::json!({
                "vql": "SELECT _id FROM items;",
                "language": "sql"
            }))
            .unwrap(),
        ))
        .unwrap();
    let attach_resp = attach_router.call(attach_req).await.unwrap();
    assert!(
        attach_resp.status() == StatusCode::BAD_REQUEST
            || attach_resp.status() == StatusCode::NOT_FOUND,
        "attaching .staging-interrupted via X-Varta-Database must fail closed, got {}",
        attach_resp.status()
    );

    let (st, rst_ok, raw) = call_json::<serde_json::Value>(
        &router,
        Method::POST,
        "/v1/admin/restore",
        Some(&owner_token),
        Some(serde_json::json!({
            "backup_name": "b_trackr",
            "target_name": "published_ok",
            "backup_key_hex": to_hex(&bk_key),
            "target_key_hex": to_hex(&tgt_key),
            "allow_unencrypted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body={}", String::from_utf8_lossy(&raw));
    assert_eq!(rst_ok.unwrap()["commit_seq_verified"], true);
    assert_eq!(
        std::fs::read(&partial_marker).unwrap(),
        b"interrupted-before-rename",
        "unrelated .staging-interrupted dir must remain intact"
    );

    // 3. Interrupted restore after publication / encrypted security catalog consistency:
    //    intact published dir reopens cleanly with encrypted catalog auth intact, whereas
    //    removing or corrupting security_catalog.vdb fails closed on reopen.
    let published_dir = restored_root.join("published_ok");
    assert!(
        published_dir.join("security_catalog.vdb").exists(),
        "published restore must contain encrypted security_catalog.vdb"
    );

    fn copy_dir_all(src: &std::path::Path, dst: &std::path::Path) {
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap() {
            let e = entry.unwrap();
            let ty = e.file_type().unwrap();
            let target = dst.join(e.file_name());
            if ty.is_dir() {
                copy_dir_all(&e.path(), &target);
            } else {
                std::fs::copy(e.path(), target).unwrap();
            }
        }
    }
    let missing_cat_dir = tmp_dir.join("published_missing_catalog");
    let corrupt_cat_dir = tmp_dir.join("published_corrupt_catalog");
    copy_dir_all(&published_dir, &missing_cat_dir);
    copy_dir_all(&published_dir, &corrupt_cat_dir);

    // 3a. Removed security_catalog.vdb must fail closed on reopen.
    std::fs::remove_file(missing_cat_dir.join("security_catalog.vdb")).unwrap();
    let missing_cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: missing_cat_dir,
            disk_config: DiskConfig {
                encryption_key: Some(tgt_key.clone()),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    assert!(
        Engine::open(missing_cfg).await.is_err(),
        "reopening published restore with removed security_catalog.vdb must fail closed"
    );

    // 3b. Corrupted security_catalog.vdb must fail closed on reopen.
    let corrupt_cat_path = corrupt_cat_dir.join("security_catalog.vdb");
    let mut cat_bytes = std::fs::read(&corrupt_cat_path).unwrap();
    assert!(!cat_bytes.is_empty());
    let mid = cat_bytes.len() / 2;
    cat_bytes[mid] ^= 0xFF;
    std::fs::write(&corrupt_cat_path, cat_bytes).unwrap();
    let corrupt_cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: corrupt_cat_dir,
            disk_config: DiskConfig {
                encryption_key: Some(tgt_key.clone()),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    assert!(
        Engine::open(corrupt_cfg).await.is_err(),
        "reopening published restore with corrupted security_catalog.vdb must fail closed"
    );

    // 3c. Intact published dir reopens cleanly with encrypted catalog auth and data intact.
    let intact_cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: published_dir,
            disk_config: DiskConfig {
                encryption_key: Some(tgt_key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    let reopened = Engine::open(intact_cfg).await.unwrap();
    let r_router =
        build_router_with_backup_root(reopened.clone(), Limits::default(), 1024 * 1024, None);
    let (bad_st, _, _) = call_json::<LoginResponse>(
        &r_router,
        Method::POST,
        "/v1/auth/login",
        None,
        Some(serde_json::json!({
            "username": "owner",
            "password": "WrongPassword!"
        })),
    )
    .await;
    assert_eq!(bad_st, StatusCode::UNAUTHORIZED);
    let (good_st, r_login, _) = call_json::<LoginResponse>(
        &r_router,
        Method::POST,
        "/v1/auth/login",
        None,
        Some(serde_json::json!({
            "username": "owner",
            "password": "OwnerPass123!"
        })),
    )
    .await;
    assert_eq!(good_st, StatusCode::OK);
    let r_token = r_login.expect("reopened owner login").token;
    let (q_st, q_resp, _) = call_json::<serde_json::Value>(
        &r_router,
        Method::POST,
        "/v1/query",
        Some(&r_token),
        Some(serde_json::json!({
            "vql": "SELECT _id, tag FROM items WHERE _id = 'k1';",
            "language": "sql"
        })),
    )
    .await;
    assert_eq!(q_st, StatusCode::OK);
    let rows = q_resp.unwrap()["rows"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["tag"], "v1");

    // Verify audit log recorded deny:ALREADY_EXISTS for pre-existing empty target(s) and allow:ok.
    let (st, audit_resp, _) = call_json::<serde_json::Value>(
        &router,
        Method::GET,
        "/v1/admin/audit",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let entries = audit_resp.unwrap()["entries"].as_array().unwrap().clone();
    let restore_decisions: Vec<String> = entries
        .iter()
        .filter(|e| e["action"] == "restore_backup")
        .map(|e| {
            format!(
                "{}:{}",
                e["decision"].as_str().unwrap_or(""),
                e["outcome"].as_str().unwrap_or("")
            )
        })
        .collect();
    let expected_denies = if cfg!(unix) { 2 } else { 1 };
    assert_eq!(
        restore_decisions
            .iter()
            .filter(|s| *s == "deny:ALREADY_EXISTS")
            .count(),
        expected_denies,
        "expected {expected_denies} deny:ALREADY_EXISTS audit entries, got {restore_decisions:?}"
    );
    assert_eq!(
        restore_decisions
            .iter()
            .filter(|s| *s == "allow:ok")
            .count(),
        1,
        "expected 1 allow:ok audit entry, got {restore_decisions:?}"
    );

    reopened.shutdown_and_wait().await;
    engine.shutdown_and_wait().await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
