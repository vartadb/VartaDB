#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use tower_service::Service;
use varta_core::{DurabilityMode, Engine, EngineConfig};
use varta_protocol::{
    CapabilitiesResponse, CatalogResponse, DatabaseInfoDto, DatabasesListResponse, LoginResponse,
};
use varta_query::Params;
use varta_security::{Credentials, EncryptionKey, Permission, SecretString};
use varta_server::build_router_with_backup_root;
use varta_storage::DiskConfig;
use varta_types::Limits;

async fn call_db_json<T: serde::de::DeserializeOwned>(
    router: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    db: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, Option<T>, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    if let Some(d) = db {
        builder = builder.header("x-varta-database", d);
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
async fn gap09_multi_database_lifecycle_isolation_rbac_and_disk_reopen() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "varta_gap09_multidb_{}_{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let key = EncryptionKey::from_bytes([0x55; 32]);

    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: tmp_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();

        let owner_pass = SecretString::new("OwnerDbPass1!".to_string());
        engine.bootstrap_owner("owner", &owner_pass).unwrap();
        let owner_sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pass,
            })
            .await
            .unwrap();
        let mut reader_grants = BTreeMap::new();
        let mut read_only = BTreeSet::new();
        read_only.insert(Permission::Read);
        reader_grants.insert("*".to_string(), read_only);
        owner_sess
            .create_user(
                "reader".to_string(),
                &SecretString::new("ReaderDbPass1!".to_string()),
                reader_grants,
            )
            .unwrap();

        let router =
            build_router_with_backup_root(engine.clone(), Limits::default(), 2 * 1024 * 1024, None);

        // 1. Capabilities advertise multi_database: true
        let (st, caps, _) = call_db_json::<CapabilitiesResponse>(
            &router,
            Method::GET,
            "/v1/capabilities",
            None,
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(caps.unwrap().multi_database);

        let (_, owner_login, _) = call_db_json::<LoginResponse>(
            &router,
            Method::POST,
            "/v1/auth/login",
            None,
            None,
            Some(serde_json::json!({ "username": "owner", "password": "OwnerDbPass1!" })),
        )
        .await;
        let owner_token = owner_login.unwrap().token;

        let (_, reader_login, _) = call_db_json::<LoginResponse>(
            &router,
            Method::POST,
            "/v1/auth/login",
            None,
            None,
            Some(serde_json::json!({ "username": "reader", "password": "ReaderDbPass1!" })),
        )
        .await;
        let reader_token = reader_login.unwrap().token;

        // 2. Negative RBAC & validation checks
        let (st, _, _) = call_db_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/databases",
            Some(&reader_token),
            None,
            Some(serde_json::json!({ "name": "analytics" })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, _, _) = call_db_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/databases",
            Some(&owner_token),
            None,
            Some(serde_json::json!({ "name": "../escape" })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, _, _) = call_db_json::<serde_json::Value>(
            &router,
            Method::DELETE,
            "/v1/databases/default",
            Some(&owner_token),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, _, _) = call_db_json::<serde_json::Value>(
            &router,
            Method::GET,
            "/v1/catalog",
            Some(&owner_token),
            Some("ghost_db"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // 3. Create 'analytics' database and list databases
        let (st, created, _) = call_db_json::<DatabaseInfoDto>(
            &router,
            Method::POST,
            "/v1/databases",
            Some(&owner_token),
            None,
            Some(serde_json::json!({ "name": "analytics" })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        assert_eq!(created.unwrap().name, "analytics");

        let (st, list, _) = call_db_json::<DatabasesListResponse>(
            &router,
            Method::GET,
            "/v1/databases",
            Some(&owner_token),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let names: Vec<String> = list
            .unwrap()
            .databases
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert!(names.contains(&"default".to_string()));
        assert!(names.contains(&"analytics".to_string()));

        // 4. Create table + insert inside 'analytics' and verify complete isolation from 'default'
        let (st, _, _) = call_db_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/query",
            Some(&owner_token),
            Some("analytics"),
            Some(serde_json::json!({
                "vql": "CREATE TABLE events (_id TEXT PRIMARY KEY, kind TEXT NOT NULL);",
                "language": "sql"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, _, _) = call_db_json::<serde_json::Value>(
            &router,
            Method::POST,
            "/v1/query",
            Some(&owner_token),
            Some("analytics"),
            Some(serde_json::json!({
                "vql": "INSERT INTO events (_id, kind) VALUES ('e1', 'signup');",
                "language": "sql"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // 'default' catalog must NOT see 'events'
        let (st, def_cat, _) = call_db_json::<CatalogResponse>(
            &router,
            Method::GET,
            "/v1/catalog",
            Some(&owner_token),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(!def_cat
            .unwrap()
            .collections
            .iter()
            .any(|c| c.name == "events"));

        // 'analytics' catalog MUST see 'events'
        let (st, ana_cat, _) = call_db_json::<CatalogResponse>(
            &router,
            Method::GET,
            "/v1/catalog",
            Some(&owner_token),
            Some("analytics"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(ana_cat
            .unwrap()
            .collections
            .iter()
            .any(|c| c.name == "events"));

        // Reader cannot delete 'analytics'
        let (st, _, _) = call_db_json::<serde_json::Value>(
            &router,
            Method::DELETE,
            "/v1/databases/analytics",
            Some(&reader_token),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        drop(router);
        engine.shutdown();
    }

    // 5. Disk reopen auto-discovers 'analytics' and preserves its schema & data, then delete works
    {
        let engine2 = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: tmp_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        let owner_pass = SecretString::new("OwnerDbPass1!".to_string());
        engine2.bootstrap_owner("owner", &owner_pass).unwrap();
        let router2 = build_router_with_backup_root(
            engine2.clone(),
            Limits::default(),
            2 * 1024 * 1024,
            None,
        );

        let (_, login2, _) = call_db_json::<LoginResponse>(
            &router2,
            Method::POST,
            "/v1/auth/login",
            None,
            None,
            Some(serde_json::json!({ "username": "owner", "password": "OwnerDbPass1!" })),
        )
        .await;
        let tok2 = login2.unwrap().token;

        let (st, rows_res, _) = call_db_json::<serde_json::Value>(
            &router2,
            Method::POST,
            "/v1/query",
            Some(&tok2),
            Some("analytics"),
            Some(serde_json::json!({
                "vql": "SELECT _id, kind FROM events;",
                "language": "sql"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let rows = rows_res.unwrap();
        assert_eq!(rows["total_rows"], 1);
        assert_eq!(rows["rows"][0]["kind"], "signup");

        // Delete secondary DB
        let (st, _, _) = call_db_json::<serde_json::Value>(
            &router2,
            Method::DELETE,
            "/v1/databases/analytics",
            Some(&tok2),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);

        // Deleted DB is immediately inaccessible (404)
        let (st, _, _) = call_db_json::<serde_json::Value>(
            &router2,
            Method::GET,
            "/v1/catalog",
            Some(&tok2),
            Some("analytics"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        let _ = Params::new();
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
