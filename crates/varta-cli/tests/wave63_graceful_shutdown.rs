//! Wave 63 Track A (`ADR-0030`): Deterministic graceful shutdown qualification for HTTP and
//! PGWire listeners, repeated force-cancel, bounded drain deadline, active transaction safety,
//! encrypted reopen, and exclusive storage directory lock recovery.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_engine_adapter::{AdapterBudgets, ExperimentalEngineAdapter};
use varta_pgwire_proto::engine_bridge::spawn_bound_loopback_server_with_adapter_graceful;
use varta_pgwire_proto::PgServerConfig;
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_server::{start_server, ServerConfig};
use varta_storage::DiskConfig;

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!(
        "varta_w63_shut_{label}_{}_{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&p).unwrap();
    p
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        ..EngineConfig::default()
    }
}

#[tokio::test]
async fn wave63_http_and_pgwire_graceful_drain_preserves_acked_txns_and_releases_lock() {
    let root = temp_dir("drain");
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let pw = SecretString::new("W63Shut#2026!".to_string());

    {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone()))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pw).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            })
            .await
            .unwrap();
        sess.query_with_language(
            "CREATE TABLE items (id INT PRIMARY KEY, label TEXT)",
            BTreeMap::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        // Committed transaction MUST survive shutdown; uncommitted active transaction MUST NOT leak.
        let tx_commit = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx_commit,
            "INSERT INTO items (id, label) VALUES (1, 'committed_before_shutdown')",
            BTreeMap::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.commit_managed(tx_commit).await.unwrap();

        let tx_uncommitted = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx_uncommitted,
            "INSERT INTO items (id, label) VALUES (2, 'uncommitted_must_vanish')",
            BTreeMap::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        drop(sess);

        let adapter =
            ExperimentalEngineAdapter::from_engine(engine.clone(), AdapterBudgets::default());
        let mut pg = spawn_bound_loopback_server_with_adapter_graceful(
            "127.0.0.1:0".parse().unwrap(),
            PgServerConfig {
                require_password: Some(pw.expose().to_string()),
                ..PgServerConfig::default()
            },
            adapter,
            Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            },
        )
        .await
        .unwrap();

        let mut http = start_server(
            engine,
            ServerConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                allow_insecure_loopback_plaintext: true,
                ..ServerConfig::default()
            },
        )
        .await
        .unwrap();

        let http_addr = http.local_addr;
        let pg_addr = pg.local_addr;

        // Open a keep-alive HTTP connection and verify /v1/ready -> 200.
        let mut client = TcpStream::connect(http_addr).await.unwrap();
        client
            .write_all(
                b"GET /v1/ready HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n",
            )
            .await
            .unwrap();
        let mut buf = vec![0u8; 1024];
        let n = client.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.contains("200 OK"), "unexpected ready resp: {resp}");

        // Begin graceful shutdown on both listeners simultaneously.
        http.begin_shutdown();
        pg.begin_shutdown();

        // Drain both concurrently with bounded timeout while shared engine remains open.
        let t0 = Instant::now();
        let (pg_rep, http_rep) = tokio::join!(
            pg.shutdown_and_wait(Duration::from_secs(5)),
            http.drain_listeners_and_wait(Duration::from_secs(5)),
        );
        let engines_shut = http.shutdown_engines().await;
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert!(pg_rep.drained_cleanly);
        assert!(http_rep.drained_cleanly);
        assert_eq!(engines_shut, 1);

        // Both listening sockets MUST be closed / refusing new connections immediately.
        assert!(TcpStream::connect(http_addr).await.is_err());
        assert!(TcpStream::connect(pg_addr).await.is_err());
    }

    // Immediate encrypted reopen verifies exclusive lock release, committed durability,
    // and rollback/absence of uncommitted active transaction.
    let reopened = Engine::open(disk_cfg(db_dir, key)).await.unwrap();
    let sess = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();
    let out = sess
        .query_with_language(
            "SELECT id, label FROM items",
            BTreeMap::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let rendered = format!("{out:?}");
    assert!(
        rendered.contains("committed_before_shutdown"),
        "missing acked row after reopen: {rendered}"
    );
    assert!(
        !rendered.contains("uncommitted_must_vanish"),
        "uncommitted row leaked across shutdown: {rendered}"
    );
    drop(sess);
    reopened.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave63_repeated_force_cancel_and_bounded_deadline_both_listeners() {
    let root = temp_dir("bounded");
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let pw = SecretString::new("W63Force#2026!".to_string());

    {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone()))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pw).unwrap();

        let adapter =
            ExperimentalEngineAdapter::from_engine(engine.clone(), AdapterBudgets::default());
        let mut pg = spawn_bound_loopback_server_with_adapter_graceful(
            "127.0.0.1:0".parse().unwrap(),
            PgServerConfig {
                require_password: Some(pw.expose().to_string()),
                ..PgServerConfig::default()
            },
            adapter,
            Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            },
        )
        .await
        .unwrap();
        let mut http = start_server(
            engine,
            ServerConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                allow_insecure_loopback_plaintext: true,
                ..ServerConfig::default()
            },
        )
        .await
        .unwrap();

        // Hold an idle raw TCP socket open on PGWire AND an incomplete in-flight HTTP request
        // (Content-Length: 100 with 0 body bytes) so Hyper cannot close it as merely idle.
        let _stalled_pg = TcpStream::connect(pg.local_addr).await.unwrap();
        let mut stalled_http = TcpStream::connect(http.local_addr).await.unwrap();
        stalled_http
            .write_all(
                b"POST /v1/query HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{",
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let pg_force = pg.force_cancel_trigger();
        let http_force = http.force_cancel_trigger();

        // Repeated signal cancels stalled clients well before a long 30s drain deadline.
        let t0 = Instant::now();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            http_force.trigger();
            pg_force.trigger();
            // Triggering twice must be completely idempotent.
            http_force.trigger();
            pg_force.trigger();
        });
        let (pg_rep, http_rep) = tokio::join!(
            pg.shutdown_and_wait(Duration::from_secs(30)),
            http.drain_listeners_and_wait(Duration::from_secs(30)),
        );
        http.shutdown_engines().await;

        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "repeated force-cancel failed to bound shutdown: {:?}",
            t0.elapsed()
        );
        assert!(!pg_rep.drained_cleanly);
        assert_eq!(pg_rep.forced_connections, 1);
        assert!(!http_rep.drained_cleanly);
        assert_eq!(http_rep.forced_connections, 1);
    }

    // Lock MUST be released and encrypted reopen MUST succeed cleanly.
    let reopened = Engine::open(disk_cfg(db_dir, key)).await.unwrap();
    let _ = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();
    reopened.shutdown_and_wait().await;

    // Case 2: Bounded deadline expiration without repeated signal.
    let root2 = temp_dir("deadline");
    let db_dir2 = root2.join("db");
    let key2 = EncryptionKey::generate();
    let pw2 = SecretString::new("W63Dead#2026!".to_string());
    {
        let engine = Engine::open(disk_cfg(db_dir2.clone(), key2.clone()))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pw2).unwrap();
        let adapter =
            ExperimentalEngineAdapter::from_engine(engine.clone(), AdapterBudgets::default());
        let mut pg = spawn_bound_loopback_server_with_adapter_graceful(
            "127.0.0.1:0".parse().unwrap(),
            PgServerConfig {
                require_password: Some(pw2.expose().to_string()),
                ..PgServerConfig::default()
            },
            adapter,
            Credentials {
                username: "owner".to_string(),
                password: pw2.clone(),
            },
        )
        .await
        .unwrap();
        let _stalled = TcpStream::connect(pg.local_addr).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let t0 = Instant::now();
        let rep = pg.shutdown_and_wait(Duration::from_millis(250)).await;
        let elapsed = t0.elapsed();
        assert!(!rep.drained_cleanly);
        assert_eq!(rep.forced_connections, 1);
        assert!(elapsed >= Duration::from_millis(200));
        assert!(elapsed < Duration::from_secs(3));
        engine.shutdown_and_wait().await;
    }
    let reopened2 = Engine::open(disk_cfg(db_dir2, key2)).await.unwrap();
    reopened2.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&root2);
}
