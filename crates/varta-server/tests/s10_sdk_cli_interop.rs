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
