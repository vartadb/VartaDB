#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use rcgen::generate_simple_self_signed;
use varta_client::VartaClient;
use varta_core::{Engine, EngineConfig};
use varta_protocol::QueryResponse;
use varta_security::{Permission, SecretString};
use varta_server::{start_server, ServerConfig};
use varta_types::ErrorCode;

fn generate_test_tls() -> (Vec<u8>, Vec<u8>) {
    let cert = generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
        .expect("generate self-signed cert");
    let cert_pem = cert.cert.pem().into_bytes();
    let key_pem = cert.key_pair.serialize_pem().into_bytes();
    (cert_pem, key_pem)
}

#[tokio::test]
async fn sec01_rejects_plaintext_remote_and_untrusted_tls_client() {
    let engine = Engine::open(EngineConfig::default()).await.expect("open");

    // Non-loopback plaintext rejected
    let remote_cfg = ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        allow_insecure_loopback_plaintext: true,
        ..ServerConfig::default()
    };
    assert_eq!(
        start_server(engine.clone(), remote_cfg)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // Loopback plaintext without explicit opt-in rejected
    let default_cfg = ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        ..ServerConfig::default()
    };
    assert_eq!(
        start_server(engine.clone(), default_cfg)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // Start TLS 1.3 server
    let (cert_pem, key_pem) = generate_test_tls();
    let mut handle = start_server(
        engine,
        ServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            tls_cert_pem: Some(cert_pem.clone()),
            tls_key_pem: Some(key_pem),
            ..ServerConfig::default()
        },
    )
    .await
    .expect("start TLS server");

    let url = format!("https://127.0.0.1:{}", handle.local_addr.port());

    // Client WITHOUT custom CA rejects self-signed cert
    let untrusted = VartaClient::connect(&url, None).expect("client");
    assert!(untrusted.health().await.is_err());

    // Client WITH trusted CA succeeds
    let trusted = VartaClient::connect(&url, Some(&cert_pem)).expect("trusted client");
    assert_eq!(trusted.health().await.expect("health").status, "ok");
    assert_eq!(trusted.ready().await.expect("ready").status, "ready");

    handle.shutdown();
}

#[tokio::test]
async fn sec03_sec04_tls_e2e_rbac_cross_principal_txn_and_logout() {
    let engine = Engine::open(EngineConfig::default()).await.expect("open");
    let owner_pw = SecretString::new("OwnerPass!123");
    let owner = engine
        .bootstrap_owner("owner", &owner_pw)
        .expect("bootstrap");

    // Create a read-only user for `users` collection
    let mut grants = BTreeMap::new();
    let mut read_only = BTreeSet::new();
    read_only.insert(Permission::Read);
    grants.insert("users".to_string(), read_only);
    let reader_pw = SecretString::new("ReaderPass!123");
    engine
        .security()
        .create_user(&owner, "reader", &reader_pw, grants, "setup")
        .expect("create reader");

    let (cert_pem, key_pem) = generate_test_tls();
    let mut handle = start_server(
        engine,
        ServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            tls_cert_pem: Some(cert_pem.clone()),
            tls_key_pem: Some(key_pem),
            ..ServerConfig::default()
        },
    )
    .await
    .expect("start TLS server");
    let url = format!("https://127.0.0.1:{}", handle.local_addr.port());

    // Owner logs in, creates collection, inserts record in explicit txn
    let mut owner_client = VartaClient::connect(&url, Some(&cert_pem)).expect("client");
    owner_client
        .login("owner", "OwnerPass!123")
        .await
        .expect("owner login");

    owner_client
        .query("create collection users", BTreeMap::new())
        .await
        .expect("create collection");

    let tx_id = owner_client.begin_transaction().await.expect("begin");
    owner_client
        .txn_query(
            &tx_id,
            r#"users.insert({ "_id": "u1", "name": "Ayu", "age": 28 })"#,
            BTreeMap::new(),
        )
        .await
        .expect("insert in txn");

    // Reader logs in
    let mut reader_client = VartaClient::connect(&url, Some(&cert_pem)).expect("reader client");
    reader_client
        .login("reader", "ReaderPass!123")
        .await
        .expect("reader login");

    // Cross-principal transaction hijack attempt MUST fail with Forbidden
    assert_eq!(
        reader_client
            .commit_transaction(&tx_id)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // Owner commits
    let seq = owner_client
        .commit_transaction(&tx_id)
        .await
        .expect("owner commit");
    assert_eq!(seq, 1);

    // Reader can read `users`
    let resp = reader_client
        .query("users.where(age >= 20)", BTreeMap::new())
        .await
        .expect("reader query");
    assert!(matches!(resp, QueryResponse::Rows { total_rows: 1, .. }));

    // Reader CANNOT write to `users`
    assert_eq!(
        reader_client
            .query(
                r#"users.insert({ "_id": "u2", "name": "Bad" })"#,
                BTreeMap::new()
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // Logout revokes token immediately
    reader_client.logout().await.expect("logout");
    assert_eq!(
        reader_client
            .query("users.where(age >= 20)", BTreeMap::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );

    handle.shutdown();
}
