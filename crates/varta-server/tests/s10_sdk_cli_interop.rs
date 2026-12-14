#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use rcgen::generate_simple_self_signed;
use serde_json::json;
use varta_client::VartaClient;
use varta_core::{Engine, EngineConfig};
use varta_protocol::{QueryLanguage, QueryResponse};
use varta_security::SecretString;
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
async fn s10_rust_sdk_vartaql_sql_interop_params_and_error_mapping() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let owner_pass = SecretString::new("owner-s10-pass".to_string());
    engine.bootstrap_owner("owner", &owner_pass).unwrap();

    let (cert_pem, key_pem) = generate_test_tls();
    let mut handle = start_server(
        engine,
        ServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            tls_cert_pem: Some(cert_pem.clone()),
            tls_key_pem: Some(key_pem),
            tls_client_ca_pem: None,
            allow_insecure_loopback_plaintext: false,
            max_body_bytes: 1024 * 1024,
            ..ServerConfig::default()
        },
    )
    .await
    .unwrap();

    let base_url = format!("https://127.0.0.1:{}", handle.local_addr.port());
    let mut client = VartaClient::connect(&base_url, Some(&cert_pem)).unwrap();
    client.login("owner", "owner-s10-pass").await.unwrap();

    // Create table via SQL, insert via VartaQL, query via both with bound parameters.
    client
        .query_with_language(
            "CREATE TABLE items (_id TEXT PRIMARY KEY, name TEXT NOT NULL, price INT NOT NULL)",
            BTreeMap::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let txn = client.begin_transaction().await.unwrap();
    client
        .txn_query_with_language(
            &txn,
            r#"items.insert({"_id": "i1", "name": "Widget", "price": 10})"#,
            BTreeMap::new(),
            QueryLanguage::VartaQl,
        )
        .await
        .unwrap();
    client
        .txn_query_with_language(
            &txn,
            "INSERT INTO items (_id, name, price) VALUES ('i2', 'Gadget', 50)",
            BTreeMap::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let seq = client.commit_transaction(&txn).await.unwrap();
    assert!(seq >= 1);

    // Parameter binding in VartaQL ($min_price) and SQL ($1).
    let mut vql_params = BTreeMap::new();
    vql_params.insert("min_price".to_string(), json!(20));
    let vql_res = client
        .query_with_language(
            "items.where(price >= $min_price).select(_id, name)",
            vql_params,
            QueryLanguage::VartaQl,
        )
        .await
        .unwrap();

    let mut sql_params = BTreeMap::new();
    sql_params.insert("1".to_string(), json!(20));
    let sql_res = client
        .query_with_language(
            "SELECT _id, name FROM items WHERE price >= $1",
            sql_params,
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    match (&vql_res, &sql_res) {
        (
            QueryResponse::Rows {
                rows: r1,
                total_rows: t1,
            },
            QueryResponse::Rows {
                rows: r2,
                total_rows: t2,
            },
        ) => {
            assert_eq!(*t1, 1);
            assert_eq!(*t2, 1);
            assert_eq!(r1[0].get("name"), Some(&json!("Gadget")));
            assert_eq!(r2[0].get("name"), Some(&json!("Gadget")));
        }
        _ => panic!("expected rows from both VartaQL and SQL"),
    }

    // Error mapping: type error and unauthenticated client.
    let type_err = client
        .query_with_language(
            r#"items.where(price > "not_an_int")"#,
            BTreeMap::new(),
            QueryLanguage::VartaQl,
        )
        .await
        .expect_err("type error expected");
    assert_eq!(type_err.code, ErrorCode::TypeError);

    let unauth_client = VartaClient::connect(&base_url, Some(&cert_pem)).unwrap();
    let unauth_err = unauth_client
        .query("items.select(_id)", BTreeMap::new())
        .await
        .expect_err("unauthenticated expected");
    assert_eq!(unauth_err.code, ErrorCode::Unauthenticated);

    // Client timeout maps to ErrorCode::DeadlineExceeded.
    let mut short_client = VartaClient::connect_with_timeout(
        &base_url,
        Some(&cert_pem),
        Some(Duration::from_nanos(1)),
    )
    .unwrap();
    let timeout_err = short_client
        .login("owner", "owner-s10-pass")
        .await
        .expect_err("1ns timeout must trigger DeadlineExceeded");
    assert_eq!(timeout_err.code, ErrorCode::DeadlineExceeded);

    handle.shutdown();
}

#[tokio::test]
async fn vql13_vl26_028_http_version_negotiation_legacy_stage_order_and_capabilities() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let owner_pass = SecretString::new("owner-vql13-pass".to_string());
    engine.bootstrap_owner("owner", &owner_pass).unwrap();

    let (cert_pem, key_pem) = generate_test_tls();
    let mut handle = start_server(
        engine,
        ServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            tls_cert_pem: Some(cert_pem.clone()),
            tls_key_pem: Some(key_pem),
            tls_client_ca_pem: None,
            allow_insecure_loopback_plaintext: false,
            max_body_bytes: 1024 * 1024,
            ..ServerConfig::default()
        },
    )
    .await
    .unwrap();

    let base_url = format!("https://127.0.0.1:{}", handle.local_addr.port());
    let mut client = VartaClient::connect(&base_url, Some(&cert_pem)).unwrap();

    // 1. Capabilities advertise VartaQL v0.4 default, 0.2-legacy support, and SQL S1/S2 profile.
    let caps = client.capabilities().await.unwrap();
    assert_eq!(caps.default_vartaql_version, "0.4");
    assert_eq!(
        caps.supported_vartaql_versions,
        vec!["0.4".to_string(), "0.2-legacy".to_string()]
    );
    assert_eq!(caps.sql_compatibility_profile, "S1/S2");
    assert!(caps.serializable_isolation);

    client.login("owner", "owner-vql13-pass").await.unwrap();
    client
        .query("create collection orders", BTreeMap::new())
        .await
        .unwrap();
    for doc in [
        r#"orders.insert({"_id": "o1", "cid": "c1", "status": "paid", "amt": 100})"#,
        r#"orders.insert({"_id": "o2", "cid": "c1", "status": "paid", "amt": 250})"#,
        r#"orders.insert({"_id": "o3", "cid": "c2", "status": "paid", "amt": 90})"#,
        r#"orders.insert({"_id": "o4", "cid": "c3", "status": "void", "amt": 999})"#,
    ] {
        client.query(doc, BTreeMap::new()).await.unwrap();
    }

    let legacy_equiv = r#"orders.where(status == "paid").group_by(cid).agg(total = sum(amt), cnt = count()).sort(total desc).limit(2)"#;
    let canonical_v04 = r#"orders.where(status == "paid").group(cid).aggregate(total = sum(amt), cnt = count()).sort(total desc).take(2)"#;

    // 2. Default (0.4) and explicit "0.4" reject legacy stage aliases with migration diagnostic.
    let err_default = client
        .query(legacy_equiv, BTreeMap::new())
        .await
        .expect_err("default v0.4 must reject legacy aliases");
    assert_eq!(err_default.code, ErrorCode::InvalidQuery);
    assert!(err_default.message.contains("0.2-legacy"));

    let err_explicit_04 = client
        .query_with_version(
            "orders.limit(1)",
            BTreeMap::new(),
            QueryLanguage::VartaQl,
            Some("0.4"),
        )
        .await
        .expect_err("explicit 0.4 must reject .limit");
    assert_eq!(err_explicit_04.code, ErrorCode::InvalidQuery);

    // 3. Explicit "0.2-legacy" accepts semantically equivalent legacy pipeline & matches 0.4 results.
    let res_legacy = client
        .query_with_version(
            legacy_equiv,
            BTreeMap::new(),
            QueryLanguage::VartaQl,
            Some("0.2-legacy"),
        )
        .await
        .unwrap();
    let res_v04 = client
        .query_with_version(
            canonical_v04,
            BTreeMap::new(),
            QueryLanguage::VartaQl,
            Some("0.4"),
        )
        .await
        .unwrap();
    match (&res_legacy, &res_v04) {
        (
            QueryResponse::Rows {
                rows: r_leg,
                total_rows: t_leg,
            },
            QueryResponse::Rows {
                rows: r_04,
                total_rows: t_04,
            },
        ) => {
            assert_eq!(t_leg, t_04);
            assert_eq!(r_leg, r_04);
            assert_eq!(*t_04, 2);
            assert_eq!(r_04[0].get("total"), Some(&json!(350)));
        }
        _ => panic!("expected rows"),
    }

    // Managed transaction endpoint also honors negotiated language_version.
    let txn = client.begin_transaction().await.unwrap();
    let txn_legacy = client
        .txn_query_with_version(
            &txn,
            "orders.sort(_id asc).limit(1)",
            BTreeMap::new(),
            QueryLanguage::VartaQl,
            Some("0.2-legacy"),
        )
        .await
        .unwrap();
    match txn_legacy {
        QueryResponse::Rows { rows, .. } => assert_eq!(rows.len(), 1),
        _ => panic!("expected rows in managed txn"),
    }
    let txn_bad_ver = client
        .txn_query_with_version(
            &txn,
            "orders.take(1)",
            BTreeMap::new(),
            QueryLanguage::VartaQl,
            Some("9.9"),
        )
        .await
        .expect_err("unknown version in txn must return UnsupportedVersion");
    assert_eq!(txn_bad_ver.code, ErrorCode::UnsupportedVersion);
    client.rollback_transaction(&txn).await.unwrap();

    // 4. Semantically inequivalent fixed-slot legacy stage orders fail closed in 0.2-legacy.
    let bad_limit_before_sort = client
        .query_with_version(
            "orders.limit(1).sort(amt desc)",
            BTreeMap::new(),
            QueryLanguage::VartaQl,
            Some("0.2-legacy"),
        )
        .await
        .expect_err("limit before sort must be rejected in 0.2-legacy");
    assert_eq!(bad_limit_before_sort.code, ErrorCode::InvalidQuery);

    let bad_select_before_group = client
        .query_with_version(
            "orders.select(cid).group_by(cid).agg(cnt = count())",
            BTreeMap::new(),
            QueryLanguage::VartaQl,
            Some("0.2-legacy"),
        )
        .await
        .expect_err("select before group_by must be rejected in 0.2-legacy");
    assert_eq!(bad_select_before_group.code, ErrorCode::InvalidQuery);

    let bad_dropped_field_sort = client
        .query_with_version(
            "orders.select(cid).sort(amt desc)",
            BTreeMap::new(),
            QueryLanguage::VartaQl,
            Some("0.2-legacy"),
        )
        .await
        .expect_err("post-projection dropped field sort must fail closed");
    assert_eq!(bad_dropped_field_sort.code, ErrorCode::UnknownField);

    // 5. Unsupported VartaQL and SQL versions return ErrorCode::UnsupportedVersion; valid SQL S1/S2 passes.
    let unsup_vql = client
        .query_with_version(
            "orders.take(1)",
            BTreeMap::new(),
            QueryLanguage::VartaQl,
            Some("9.9"),
        )
        .await
        .expect_err("unsupported vartaql version");
    assert_eq!(unsup_vql.code, ErrorCode::UnsupportedVersion);

    let unsup_sql = client
        .query_with_version(
            "SELECT _id FROM orders LIMIT 1",
            BTreeMap::new(),
            QueryLanguage::Sql,
            Some("postgres-17"),
        )
        .await
        .expect_err("unsupported sql profile");
    assert_eq!(unsup_sql.code, ErrorCode::UnsupportedVersion);

    let ok_sql_s2 = client
        .query_with_version(
            "SELECT _id FROM orders ORDER BY _id ASC LIMIT 1",
            BTreeMap::new(),
            QueryLanguage::Sql,
            Some("S1/S2"),
        )
        .await
        .unwrap();
    match ok_sql_s2 {
        QueryResponse::Rows { rows, .. } => assert_eq!(rows[0].get("_id"), Some(&json!("o1"))),
        _ => panic!("expected rows from SQL S1/S2"),
    }

    // M15-G: HTTP Serializable isolation prevents write-skew across managed transactions.
    let tx1 = client
        .begin_transaction_with_isolation("serializable")
        .await
        .unwrap();
    let tx2 = client
        .begin_transaction_with_isolation("serializable")
        .await
        .unwrap();
    client
        .txn_query(
            &tx1,
            r#"orders.where(_id == "o1" or _id == "o2")"#,
            BTreeMap::new(),
        )
        .await
        .unwrap();
    client
        .txn_query(
            &tx2,
            r#"orders.where(_id == "o1" or _id == "o2")"#,
            BTreeMap::new(),
        )
        .await
        .unwrap();
    client
        .txn_query(
            &tx1,
            r#"orders.where(_id == "o1").update({"amt": 101})"#,
            BTreeMap::new(),
        )
        .await
        .unwrap();
    client
        .txn_query(
            &tx2,
            r#"orders.where(_id == "o2").update({"amt": 251})"#,
            BTreeMap::new(),
        )
        .await
        .unwrap();
    client.commit_transaction(&tx1).await.unwrap();
    let ssi_http_err = client.commit_transaction(&tx2).await.unwrap_err();
    assert_eq!(ssi_http_err.code, ErrorCode::Conflict);

    handle.shutdown();
}
