//! Wave 73 Track D (`OD-P3-W73-001` §6): Unified HTTP + PGWire `SessionRegistry` and
//! `ActiveQueryRegistry` integration tests, pairing guards, cross-tenant isolation,
//! cooperative termination, metadata redaction, `max_sessions` capacity (`53300` / `429`),
//! coordinated clean shutdown ordering, and `vartadb serve --max-sessions` CLI E2E.
//!
//! Note: `capabilities.sessions_management` MUST remain `"UNSUPPORTED"` throughout until
//! all 11 live Playwright E2E scenarios (`S01`–`S11`) pass in CI.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value as JsonValue;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use varta_core::{
    ActiveQueryRegistry, CancelToken, DurabilityMode, Engine, EngineConfig, QueryLanguage,
    QueryLifecycleState, SessionProtocol, SessionRegistration, SessionRegistry,
    SessionRegistryConfig,
};
use varta_engine_adapter::{AdapterBudgets, ExperimentalEngineAdapter};
use varta_pgwire_proto::engine_bridge::spawn_bound_loopback_server_with_adapter_graceful;
use varta_pgwire_proto::PgServerConfig;
use varta_security::{Credentials, EncryptionKey, Permission, SecretString, TenantQuota};
use varta_server::{start_server, ServerConfig};
use varta_storage::DiskConfig;
use varta_types::ErrorCode;

const PG_PROTOCOL_V3: i32 = 196_608;

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!(
        "varta_w73_trackd_{label}_{}_{nanos}",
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

fn admin_grants() -> BTreeMap<String, BTreeSet<Permission>> {
    let perms = BTreeSet::from([
        Permission::Admin,
        Permission::Read,
        Permission::Write,
        Permission::Ddl,
    ]);
    BTreeMap::from([("*".to_string(), perms)])
}

fn rw_grants() -> BTreeMap<String, BTreeSet<Permission>> {
    let perms = BTreeSet::from([Permission::Read, Permission::Write]);
    BTreeMap::from([("*".to_string(), perms)])
}

struct HttpResp {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
}

fn decode_chunked(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(rel_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = std::str::from_utf8(&raw[pos..pos + rel_end]).unwrap_or("");
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        pos += rel_end + 2;
        if size == 0 {
            break;
        }
        let end = pos.saturating_add(size).min(raw.len());
        out.extend_from_slice(&raw[pos..end]);
        pos = end;
        if raw[pos..].starts_with(b"\r\n") {
            pos += 2;
        }
    }
    out
}

async fn http_call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    extra_headers: &[(&str, &str)],
    json_body: Option<&str>,
) -> HttpResp {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    if let Some(tok) = bearer {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(body) = json_body {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
        req.push_str("\r\n");
        req.push_str(body);
    } else {
        req.push_str("\r\n");
    }
    stream.write_all(req.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let head = String::from_utf8_lossy(&raw[..sep]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("HTTP status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("HTTP status code")
        .parse()
        .unwrap();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let body_slice = &raw[sep + 4..];
    let body_bytes = if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked(body_slice)
    } else {
        body_slice.to_vec()
    };
    HttpResp {
        status,
        headers,
        body: String::from_utf8_lossy(&body_bytes).into_owned(),
    }
}

async fn http_login(addr: SocketAddr, username: &str, password: &str) -> String {
    let payload = serde_json::json!({
        "username": username,
        "password": password,
    })
    .to_string();
    let resp = http_call(addr, "POST", "/v1/auth/login", None, &[], Some(&payload)).await;
    assert_eq!(resp.status, 200, "login {username}: {}", resp.body);
    serde_json::from_str::<JsonValue>(&resp.body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn pg_read_msg(stream: &mut TcpStream) -> (u8, Vec<u8>) {
    let mut hdr = [0u8; 5];
    stream.read_exact(&mut hdr).await.unwrap();
    let len = i32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    assert!(len >= 4, "invalid PGWire frame length {len}");
    let mut body = vec![0u8; len - 4];
    stream.read_exact(&mut body).await.unwrap();
    (hdr[0], body)
}

async fn pg_send_startup(stream: &mut TcpStream, user: &str, db: &str) {
    let mut body = Vec::new();
    body.extend_from_slice(&PG_PROTOCOL_V3.to_be_bytes());
    body.extend_from_slice(b"user\0");
    body.extend_from_slice(user.as_bytes());
    body.push(0);
    body.extend_from_slice(b"database\0");
    body.extend_from_slice(db.as_bytes());
    body.push(0);
    body.push(0);
    let len = (body.len() + 4) as i32;
    stream.write_all(&len.to_be_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
    stream.flush().await.unwrap();
}

async fn pg_send_password(stream: &mut TcpStream, password: &str) {
    let mut payload = password.as_bytes().to_vec();
    payload.push(0);
    let len = (payload.len() + 4) as i32;
    stream.write_all(b"p").await.unwrap();
    stream.write_all(&len.to_be_bytes()).await.unwrap();
    stream.write_all(&payload).await.unwrap();
    stream.flush().await.unwrap();
}

async fn pg_connect_password(addr: SocketAddr, user: &str, db: &str, password: &str) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    pg_send_startup(&mut stream, user, db).await;
    let (tag, body) = pg_read_msg(&mut stream).await;
    assert_eq!(tag, b'R', "expected auth request, got {}", tag as char);
    assert_eq!(&body[..4], &3i32.to_be_bytes());
    pg_send_password(&mut stream, password).await;

    let (ok_tag, ok_body) = pg_read_msg(&mut stream).await;
    assert_eq!(
        ok_tag,
        b'R',
        "expected AuthOk, got {}: {}",
        ok_tag as char,
        String::from_utf8_lossy(&ok_body)
    );
    loop {
        let (t, _) = pg_read_msg(&mut stream).await;
        if t == b'Z' {
            break;
        }
    }
    stream
}

async fn pg_expect_error_with_password(
    addr: SocketAddr,
    user: &str,
    db: &str,
    password: &str,
) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    pg_send_startup(&mut stream, user, db).await;
    let (tag, body) = pg_read_msg(&mut stream).await;
    if tag == b'E' {
        return String::from_utf8_lossy(&body).into_owned();
    }
    assert_eq!(tag, b'R', "expected R or E, got {}", tag as char);
    assert_eq!(&body[..4], &3i32.to_be_bytes());
    pg_send_password(&mut stream, password).await;
    let (err_tag, err_body) = pg_read_msg(&mut stream).await;
    assert_eq!(
        err_tag, b'E',
        "expected ErrorResponse, got {}",
        err_tag as char
    );
    String::from_utf8_lossy(&err_body).into_owned()
}

async fn pg_simple_query(stream: &mut TcpStream, sql: &str) -> Vec<(u8, Vec<u8>)> {
    let mut payload = sql.as_bytes().to_vec();
    payload.push(0);
    let len = (payload.len() + 4) as i32;
    stream.write_all(b"Q").await.unwrap();
    stream.write_all(&len.to_be_bytes()).await.unwrap();
    stream.write_all(&payload).await.unwrap();
    stream.flush().await.unwrap();
    let mut msgs = Vec::new();
    loop {
        let msg = pg_read_msg(stream).await;
        let done = msg.0 == b'Z';
        msgs.push(msg);
        if done {
            break;
        }
    }
    msgs
}

async fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cond()
}

#[tokio::test]
async fn wave73_server_config_rejects_mismatched_or_unpaired_shared_registries() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let aq1 = Arc::new(ActiveQueryRegistry::default());
    let aq2 = Arc::new(ActiveQueryRegistry::default());
    let sr_bound_to_aq2 = Arc::new(SessionRegistry::with_active_query_registry(
        SessionRegistryConfig::default(),
        Arc::clone(&aq2),
    ));
    let sr_unbound = Arc::new(SessionRegistry::new(16));

    // Only query registry supplied.
    let err1 = start_server(
        engine.clone(),
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            allow_insecure_loopback_plaintext: true,
            shared_query_registry: Some(Arc::clone(&aq1)),
            ..ServerConfig::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err1.code, ErrorCode::InvalidQuery);

    // Only session registry supplied.
    let err2 = start_server(
        engine.clone(),
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            allow_insecure_loopback_plaintext: true,
            shared_session_registry: Some(Arc::clone(&sr_bound_to_aq2)),
            ..ServerConfig::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err2.code, ErrorCode::InvalidQuery);

    // Mismatched ActiveQueryRegistry pairing fails closed (Arc::ptr_eq guard).
    let err3 = start_server(
        engine.clone(),
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            allow_insecure_loopback_plaintext: true,
            shared_query_registry: Some(Arc::clone(&aq1)),
            shared_session_registry: Some(sr_bound_to_aq2),
            ..ServerConfig::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err3.code, ErrorCode::InvalidQuery);

    // Unbound SessionRegistry fails closed.
    let err4 = start_server(
        engine.clone(),
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            allow_insecure_loopback_plaintext: true,
            shared_query_registry: Some(aq1),
            shared_session_registry: Some(sr_unbound),
            ..ServerConfig::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err4.code, ErrorCode::InvalidQuery);

    engine.shutdown_and_wait().await;
}

#[tokio::test]
async fn wave73_unified_registry_cross_protocol_authz_terminate_redaction_and_drain_order() {
    let root = temp_dir("unified");
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W73OwnerPass#9!".to_string());
    let admin_a_pw = "W73AdminAPass#9!";
    let admin_b_pw = "W73AdminBPass#9!";
    let alice_pw = "W73AlicePass#9!";
    let bob_pw = "W73BobPass#9!";

    {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone()))
            .await
            .unwrap();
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
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner
            .create_user(
                "admin_a".to_string(),
                &SecretString::new(admin_a_pw.to_string()),
                admin_grants(),
            )
            .unwrap();
        owner
            .create_user(
                "admin_b".to_string(),
                &SecretString::new(admin_b_pw.to_string()),
                admin_grants(),
            )
            .unwrap();
        owner
            .create_user(
                "alice".to_string(),
                &SecretString::new(alice_pw.to_string()),
                rw_grants(),
            )
            .unwrap();
        owner
            .create_user(
                "bob".to_string(),
                &SecretString::new(bob_pw.to_string()),
                rw_grants(),
            )
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE items_a (_id TEXT PRIMARY KEY, name TEXT);",
                BTreeMap::new(),
                QueryLanguage::Sql,
            )
            .await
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
        engine.set_collection_tenant("items_a", "tenant_a").unwrap();
        drop(owner);

        // Single shared registry pair wired into BOTH PGWire and HTTP.
        let aq = Arc::new(ActiveQueryRegistry::default());
        let sr = Arc::new(SessionRegistry::with_active_query_registry(
            SessionRegistryConfig::default(),
            Arc::clone(&aq),
        ));
        let adapter = ExperimentalEngineAdapter::from_engine_with_registries(
            engine.clone(),
            AdapterBudgets::default(),
            Arc::clone(&aq),
            Arc::clone(&sr),
        );
        let mut pg = spawn_bound_loopback_server_with_adapter_graceful(
            "127.0.0.1:0".parse().unwrap(),
            PgServerConfig {
                require_password: Some("engine-auth-enabled".to_string()),
                ..PgServerConfig::default()
            },
            adapter.clone(),
            Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            },
        )
        .await
        .unwrap();
        pg.set_drain_session_registry_on_exit(false);

        let mut http = start_server(
            engine,
            ServerConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                allow_insecure_loopback_plaintext: true,
                shared_query_registry: Some(Arc::clone(&aq)),
                shared_session_registry: Some(Arc::clone(&sr)),
                drain_session_registry_on_exit: false,
                ..ServerConfig::default()
            },
        )
        .await
        .unwrap();
        assert!(Arc::ptr_eq(http.session_registry(), &sr));

        // 1. Capabilities MUST remain strictly UNSUPPORTED.
        let caps_resp =
            http_call(http.local_addr, "GET", "/v1/capabilities", None, &[], None).await;
        assert_eq!(caps_resp.status, 200);
        let caps_json: JsonValue = serde_json::from_str(&caps_resp.body).unwrap();
        assert_eq!(caps_json["sessions_management"], "UNSUPPORTED");

        let admin_a_tok = http_login(http.local_addr, "admin_a", admin_a_pw).await;
        let admin_b_tok = http_login(http.local_addr, "admin_b", admin_b_pw).await;
        let alice_tok = http_login(http.local_addr, "alice", alice_pw).await;
        let bob_tok = http_login(http.local_addr, "bob", bob_pw).await;

        // 2. Open real live PGWire sessions in tenant_a (alice) and tenant_b (admin_b), plus an
        //    active HTTP session with secret canary literal + ActiveQueryRegistry binding.
        let mut alice_pg = pg_connect_password(pg.local_addr, "alice", "default", alice_pw).await;
        let admin_b_pg = pg_connect_password(pg.local_addr, "admin_b", "default", admin_b_pw).await;

        let http_hook_fired = Arc::new(AtomicBool::new(false));
        let hook_flag = Arc::clone(&http_hook_fired);
        let bob_cancel = CancelToken::new();
        let (bob_qid, bob_aq_guard) = aq
            .register(
                Some("q-bob-http-live".to_string()),
                "default",
                "tenant_a",
                "bob",
                "sql",
                bob_cancel.clone(),
            )
            .unwrap();
        let (bob_http_sid, bob_http_guard) = sr
            .register(
                SessionRegistration::new(SessionProtocol::Http, "tenant_a", "default", "bob")
                    .with_auth_method("bearer")
                    .with_application_name("studio\r\nprobe")
                    .with_cancel_token(bob_cancel.clone())
                    .with_terminate_hook(Arc::new(move |_| {
                        hook_flag.store(true, Ordering::SeqCst);
                    })),
            )
            .unwrap();
        bob_http_guard
            .set_active_query(
                Some(bob_qid.clone()),
                Some("SELECT * FROM items_a WHERE name = 'CANARY_HTTP_SECRET_XYZ'"),
                Some(bob_cancel.clone()),
            )
            .unwrap();

        // Execute a real HTTP /v1/query and confirm opaque session header + cleanup.
        let q_resp = http_call(
            http.local_addr,
            "POST",
            "/v1/query",
            Some(&alice_tok),
            &[],
            Some(r#"{"language":"sql","vql":"SELECT _id FROM items_a;"}"#),
        )
        .await;
        assert_eq!(q_resp.status, 200, "http query body={}", q_resp.body);
        assert!(q_resp
            .headers
            .get("x-varta-session-id")
            .is_some_and(|v| v.starts_with("sess_")));

        // 3. Single shared SessionRegistry exposes BOTH HTTP and PGWire live sessions in tenant_a,
        //    excludes tenant_b, keeps sessions_management UNSUPPORTED, and redacts all secrets.
        let list_unauth = http_call(
            http.local_addr,
            "GET",
            "/v1/admin/sessions",
            None,
            &[],
            None,
        )
        .await;
        assert_eq!(list_unauth.status, 401);

        let list_non_admin = http_call(
            http.local_addr,
            "GET",
            "/v1/admin/sessions",
            Some(&alice_tok),
            &[],
            None,
        )
        .await;
        assert_eq!(list_non_admin.status, 403);

        let list_spoof = http_call(
            http.local_addr,
            "GET",
            "/v1/admin/sessions",
            Some(&admin_a_tok),
            &[("X-Varta-Tenant", "tenant_b")],
            None,
        )
        .await;
        assert_eq!(list_spoof.status, 403);

        let list_a = http_call(
            http.local_addr,
            "GET",
            "/v1/admin/sessions",
            Some(&admin_a_tok),
            &[],
            None,
        )
        .await;
        assert_eq!(list_a.status, 200, "list_a={}", list_a.body);
        assert!(list_a
            .body
            .contains("\"sessions_management\":\"UNSUPPORTED\""));
        assert!(!list_a.body.contains("CANARY_HTTP_SECRET_XYZ"));
        assert!(!list_a.body.contains(alice_pw));
        assert!(!list_a.body.contains(admin_a_pw));
        assert!(!list_a.body.contains(&alice_tok));
        assert!(!list_a.body.contains(&bob_tok));
        assert!(list_a.body.contains("$1"));
        assert!(!list_a.body.contains("\\r\\n"));

        let list_a_json: JsonValue = serde_json::from_str(&list_a.body).unwrap();
        let sessions = list_a_json["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 2, "tenant_a must see alice(pg) + bob(http)");
        let alice_pg_sid = sessions
            .iter()
            .find(|s| s["username"] == "alice" && s["protocol"] == "pgwire")
            .expect("PGWire alice session visible via HTTP")["session_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(sessions
            .iter()
            .any(|s| s["session_id"] == bob_http_sid.as_str() && s["protocol"] == "http"));
        assert!(!sessions.iter().any(|s| s["tenant_id"] == "tenant_b"));

        // 4. Cross-tenant 404 (byte-identical to unknown ID), non-owner 403, malformed 400.
        let unknown_id = "sess_0000000000000999_0000000000000999_0123456789abcdef";
        let term_unknown = http_call(
            http.local_addr,
            "POST",
            &format!("/v1/admin/sessions/{unknown_id}/terminate"),
            Some(&admin_a_tok),
            &[],
            None,
        )
        .await;
        let term_cross = http_call(
            http.local_addr,
            "POST",
            &format!("/v1/admin/sessions/{alice_pg_sid}/terminate"),
            Some(&admin_b_tok),
            &[],
            None,
        )
        .await;
        assert_eq!(term_unknown.status, 404);
        assert_eq!(term_cross.status, 404);
        let msg_u =
            serde_json::from_str::<JsonValue>(&term_unknown.body).unwrap()["message"].clone();
        let msg_c = serde_json::from_str::<JsonValue>(&term_cross.body).unwrap()["message"].clone();
        assert_eq!(msg_u, msg_c);

        let term_non_owner = http_call(
            http.local_addr,
            "POST",
            &format!("/v1/admin/sessions/{alice_pg_sid}/terminate"),
            Some(&bob_tok),
            &[],
            None,
        )
        .await;
        assert_eq!(term_non_owner.status, 403);

        let term_bad = http_call(
            http.local_addr,
            "POST",
            "/v1/admin/sessions/sess_0000000000000001_0000000000000001_000000000000000A/terminate",
            Some(&admin_a_tok),
            &[],
            None,
        )
        .await;
        assert_eq!(term_bad.status, 400);

        // 5. Admin terminates live PGWire session via HTTP -> FATAL 57P01 & clean removal.
        let term_pg = http_call(
            http.local_addr,
            "POST",
            &format!("/v1/admin/sessions/{alice_pg_sid}/terminate"),
            Some(&admin_a_tok),
            &[],
            None,
        )
        .await;
        assert_eq!(term_pg.status, 200, "term_pg={}", term_pg.body);
        assert_eq!(
            serde_json::from_str::<JsonValue>(&term_pg.body).unwrap()["status"],
            "terminate_requested"
        );
        let (pg_tag, pg_body) =
            tokio::time::timeout(Duration::from_secs(2), pg_read_msg(&mut alice_pg))
                .await
                .expect("PGWire must receive FATAL 57P01 promptly");
        assert_eq!(pg_tag, b'E');
        let pg_err = String::from_utf8_lossy(&pg_body);
        assert!(
            pg_err.contains("FATAL") && pg_err.contains("57P01"),
            "pg_err={pg_err}"
        );
        drop(alice_pg);

        // 6. Admin terminates active HTTP session -> cancels CancelToken, ActiveQueryRegistry & hook.
        let term_http = http_call(
            http.local_addr,
            "POST",
            &format!("/v1/admin/sessions/{}/terminate", bob_http_sid.as_str()),
            Some(&admin_a_tok),
            &[],
            None,
        )
        .await;
        assert_eq!(term_http.status, 200, "term_http={}", term_http.body);
        let term_http_json: JsonValue = serde_json::from_str(&term_http.body).unwrap();
        assert_eq!(term_http_json["status"], "terminate_requested");
        assert_eq!(term_http_json["cancelled_query_id"], bob_qid);
        assert!(bob_cancel.is_cancelled());
        assert!(http_hook_fired.load(Ordering::SeqCst));
        let aq_entries = aq.list_for_actor("tenant_a", "admin_a", true).unwrap();
        assert_eq!(
            aq_entries
                .iter()
                .find(|q| q.query_id == bob_qid)
                .unwrap()
                .state,
            QueryLifecycleState::CancelRequested
        );
        drop(bob_http_guard);
        drop(bob_aq_guard);

        // Abrupt TCP drop of admin_b PGWire session cleans up registry cleanly.
        drop(admin_b_pg);
        assert!(
            wait_until(Duration::from_secs(2), || {
                sr.is_empty() && aq.is_empty() && adapter.active_session_count() == 0
            })
            .await,
            "registry did not drain after PGWire drop: sr={} aq={} adp={}",
            sr.len(),
            aq.len(),
            adapter.active_session_count()
        );

        // 7. Coordinated shutdown ordering: HTTP clean exit MUST NOT prematurely drain_all()
        //    while an active PGWire session is still draining!
        let mut live_pg = pg_connect_password(pg.local_addr, "alice", "default", alice_pw).await;
        let http_rep = http.drain_listeners_and_wait(Duration::from_secs(5)).await;
        assert!(http_rep.drained_cleanly);
        assert!(
            !sr.is_draining(),
            "HTTP clean exit prematurely drained shared SessionRegistry!"
        );
        let pg_check = pg_simple_query(&mut live_pg, "SELECT 1").await;
        assert!(
            pg_check.iter().any(|(t, _)| *t == b'D')
                && !pg_check
                    .iter()
                    .any(|(t, b)| *t == b'E' && String::from_utf8_lossy(b).contains("57P01")),
            "PGWire session was aborted by HTTP clean exit: {pg_check:?}"
        );
        drop(live_pg);
        assert!(wait_until(Duration::from_secs(2), || sr.is_empty()).await);
        let pg_rep = pg.shutdown_and_wait(Duration::from_secs(5)).await;
        assert!(pg_rep.drained_cleanly);
        assert!(
            !sr.is_draining(),
            "PGWire clean exit should defer drain_all to coordinator"
        );
        let _ = sr.drain_all();
        assert!(sr.is_draining());
        http.shutdown_engines().await;
    }

    // Reopen encrypted DB cleanly to verify lock release and clean shutdown.
    let reopened = Engine::open(disk_cfg(db_dir, key)).await.unwrap();
    reopened.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave73_unified_max_sessions_capacity_returns_53300_and_429() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let owner_pw = SecretString::new("W73CapOwner#9!".to_string());
    engine.bootstrap_owner("owner", &owner_pw).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw.clone(),
        })
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE cap_items (_id TEXT PRIMARY KEY, val INT);",
            BTreeMap::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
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
    let adapter = ExperimentalEngineAdapter::from_engine_with_registries(
        engine.clone(),
        AdapterBudgets {
            max_sessions: 1,
            ..AdapterBudgets::default()
        },
        Arc::clone(&aq),
        Arc::clone(&sr),
    );
    let mut pg = spawn_bound_loopback_server_with_adapter_graceful(
        "127.0.0.1:0".parse().unwrap(),
        PgServerConfig {
            require_password: Some("engine-auth-enabled".to_string()),
            ..PgServerConfig::default()
        },
        adapter.clone(),
        Credentials {
            username: "owner".to_string(),
            password: owner_pw.clone(),
        },
    )
    .await
    .unwrap();
    pg.set_drain_session_registry_on_exit(false);

    let mut http = start_server(
        engine,
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            allow_insecure_loopback_plaintext: true,
            shared_query_registry: Some(Arc::clone(&aq)),
            shared_session_registry: Some(Arc::clone(&sr)),
            drain_session_registry_on_exit: false,
            ..ServerConfig::default()
        },
    )
    .await
    .unwrap();

    let owner_tok = http_login(http.local_addr, "owner", owner_pw.expose()).await;

    // 1. PGWire occupies the sole shared slot.
    let pg1 = pg_connect_password(pg.local_addr, "owner", "default", owner_pw.expose()).await;
    assert_eq!(sr.len(), 1);
    assert_eq!(adapter.active_session_count(), 1);

    // 2. Second PGWire connection rejected cleanly with SQLSTATE 53300.
    let pg2_err =
        pg_expect_error_with_password(pg.local_addr, "owner", "default", owner_pw.expose()).await;
    assert!(pg2_err.contains("53300"), "pg2_err={pg2_err}");
    assert_eq!(sr.len(), 1);

    // 3. HTTP /v1/query rejected cleanly with 429 + Retry-After: 1 + SQLSTATE 53300.
    let q_resp = http_call(
        http.local_addr,
        "POST",
        "/v1/query",
        Some(&owner_tok),
        &[],
        Some(r#"{"language":"sql","vql":"SELECT _id FROM cap_items;"}"#),
    )
    .await;
    assert_eq!(q_resp.status, 429, "body={}", q_resp.body);
    assert_eq!(
        q_resp.headers.get("retry-after").map(String::as_str),
        Some("1")
    );
    let err_json: JsonValue = serde_json::from_str(&q_resp.body).unwrap();
    assert_eq!(err_json["sqlstate"], "53300", "body={}", q_resp.body);
    assert_eq!(sr.len(), 1);
    assert!(aq.is_empty());

    // 4. Releasing PGWire frees the shared slot so HTTP /v1/query succeeds immediately.
    drop(pg1);
    assert!(wait_until(Duration::from_secs(2), || sr.is_empty()).await);
    let q_ok = http_call(
        http.local_addr,
        "POST",
        "/v1/query",
        Some(&owner_tok),
        &[],
        Some(r#"{"language":"sql","vql":"SELECT _id FROM cap_items;"}"#),
    )
    .await;
    assert_eq!(q_ok.status, 200, "body={}", q_ok.body);
    assert!(sr.is_empty());
    assert!(aq.is_empty());

    let _ = tokio::join!(
        pg.shutdown_and_wait(Duration::from_secs(2)),
        http.drain_listeners_and_wait(Duration::from_secs(2)),
    );
    let _ = sr.drain_all();
    http.shutdown_engines().await;
}

#[cfg(unix)]
#[tokio::test]
async fn wave73_cli_serve_unified_session_registry_and_max_sessions_flag() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let bin = env!("CARGO_BIN_EXE_vartadb");
    let root = temp_dir("cli");
    let data_dir = root.join("db");
    let key_file = root.join("master.key");
    let pw_file = root.join("owner.pw");
    let pw = "W73CliOwner#2026!";
    fs::write(&pw_file, pw).unwrap();
    fs::set_permissions(&pw_file, fs::Permissions::from_mode(0o600)).unwrap();

    let init = Command::new(bin)
        .args([
            "init",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            key_file.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(init.success());

    // Negative controls: invalid --max-sessions bounds fail closed at startup.
    for bad in ["0", "65537"] {
        let out = Command::new(bin)
            .args([
                "serve",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--key-file",
                key_file.to_str().unwrap(),
                "--allow-insecure-loopback-plaintext",
                "--max-sessions",
                bad,
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "--max-sessions {bad} must fail");
    }

    let http_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let pg_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let http_addr: SocketAddr = format!("127.0.0.1:{http_port}").parse().unwrap();
    let pg_addr: SocketAddr = format!("127.0.0.1:{pg_port}").parse().unwrap();

    let mut child = Command::new(bin)
        .args([
            "serve",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            key_file.to_str().unwrap(),
            "--bind",
            &http_addr.to_string(),
            "--pgwire-bind",
            &pg_addr.to_string(),
            "--allow-insecure-loopback-plaintext",
            "--durable-security-catalog",
            "--shutdown-timeout-secs",
            "5",
            "--max-sessions",
            "1",
            "--owner-user",
            "owner",
            "--owner-password-file",
            pw_file.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut ready = false;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("vartadb exited prematurely with {status}");
        }
        if let Ok(mut s) = TcpStream::connect(http_addr).await {
            let _ = s
                .write_all(
                    b"GET /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                )
                .await;
            let mut buf = String::new();
            let _ = s.read_to_string(&mut buf).await;
            if buf.contains("200 OK") {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "vartadb serve did not become ready");

    // Capabilities remain UNSUPPORTED.
    let caps = http_call(http_addr, "GET", "/v1/capabilities", None, &[], None).await;
    assert_eq!(caps.status, 200);
    assert_eq!(
        serde_json::from_str::<JsonValue>(&caps.body).unwrap()["sessions_management"],
        "UNSUPPORTED"
    );

    let owner_tok = http_login(http_addr, "owner", pw).await;
    let mk_tbl = http_call(
        http_addr,
        "POST",
        "/v1/query",
        Some(&owner_tok),
        &[],
        Some(r#"{"language":"sql","vql":"CREATE TABLE cli_t (_id TEXT PRIMARY KEY, v INT);"}"#),
    )
    .await;
    assert_eq!(mk_tbl.status, 200, "mk_tbl={}", mk_tbl.body);

    // PGWire holds the single --max-sessions 1 slot; HTTP admin sees it via the shared registry.
    let mut pg1 = pg_connect_password(pg_addr, "owner", "default", pw).await;
    let list_resp = http_call(
        http_addr,
        "GET",
        "/v1/admin/sessions",
        Some(&owner_tok),
        &[],
        None,
    )
    .await;
    assert_eq!(list_resp.status, 200, "list={}", list_resp.body);
    assert!(!list_resp.body.contains(pw));
    assert!(!list_resp.body.contains(&owner_tok));
    let list_json: JsonValue = serde_json::from_str(&list_resp.body).unwrap();
    let sessions = list_json["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "expected 1 PGWire session: {list_json}");
    assert_eq!(sessions[0]["protocol"], "pgwire");
    assert_eq!(sessions[0]["username"], "owner");
    let pg_sid = sessions[0]["session_id"].as_str().unwrap().to_string();

    // 2nd PGWire connection gets SQLSTATE 53300; HTTP /v1/query gets 429 + Retry-After: 1 + 53300.
    let pg2_err = pg_expect_error_with_password(pg_addr, "owner", "default", pw).await;
    assert!(pg2_err.contains("53300"), "pg2_err={pg2_err}");
    let q_sat = http_call(
        http_addr,
        "POST",
        "/v1/query",
        Some(&owner_tok),
        &[],
        Some(r#"{"language":"sql","vql":"SELECT _id FROM cli_t;"}"#),
    )
    .await;
    assert_eq!(q_sat.status, 429, "q_sat={}", q_sat.body);
    assert_eq!(
        q_sat.headers.get("retry-after").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        serde_json::from_str::<JsonValue>(&q_sat.body).unwrap()["sqlstate"],
        "53300"
    );

    // HTTP terminate reaches the live PGWire session and emits FATAL 57P01.
    let term_resp = http_call(
        http_addr,
        "POST",
        &format!("/v1/admin/sessions/{pg_sid}/terminate"),
        Some(&owner_tok),
        &[],
        None,
    )
    .await;
    assert_eq!(term_resp.status, 200, "term={}", term_resp.body);
    let (tag, body) = tokio::time::timeout(Duration::from_secs(2), pg_read_msg(&mut pg1))
        .await
        .expect("CLI PGWire session must receive FATAL 57P01");
    assert_eq!(tag, b'E');
    let err_text = String::from_utf8_lossy(&body);
    assert!(
        err_text.contains("FATAL") && err_text.contains("57P01"),
        "err={err_text}"
    );
    drop(pg1);

    let poll_deadline = Instant::now() + Duration::from_secs(2);
    let mut cleared = false;
    while Instant::now() < poll_deadline {
        let lr = http_call(
            http_addr,
            "GET",
            "/v1/admin/sessions",
            Some(&owner_tok),
            &[],
            None,
        )
        .await;
        if lr.status == 200
            && serde_json::from_str::<JsonValue>(&lr.body).unwrap()["sessions"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        cleared,
        "terminated PGWire session did not clear from registry"
    );

    // SIGTERM exits cleanly with code 0 and zero secret leakage.
    let kill_ok = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill_ok.success());
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "exit={} stdout={stdout} stderr={stderr}",
        out.status
    );
    assert!(stdout.contains("VartaDB shutdown complete"));
    assert!(!stdout.contains(pw) && !stderr.contains(pw));
    assert!(!stdout.contains(&owner_tok) && !stderr.contains(&owner_tok));

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn w89_cli_serve_experimental_sessions_management_http_and_pgwire_together() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let bin = env!("CARGO_BIN_EXE_vartadb");
    let root = temp_dir("w89_cli");
    let data_dir = root.join("db");
    let key_file = root.join("master.key");
    let pw_file = root.join("owner.pw");
    let pw = "W89CliOwner#2027!";
    fs::write(&pw_file, pw).unwrap();
    fs::set_permissions(&pw_file, fs::Permissions::from_mode(0o600)).unwrap();

    let init = Command::new(bin)
        .args([
            "init",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            key_file.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(init.success());

    let http_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let pg_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let http_addr: SocketAddr = format!("127.0.0.1:{http_port}").parse().unwrap();
    let pg_addr: SocketAddr = format!("127.0.0.1:{pg_port}").parse().unwrap();

    let mut child = Command::new(bin)
        .args([
            "serve",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            key_file.to_str().unwrap(),
            "--bind",
            &http_addr.to_string(),
            "--pgwire-bind",
            &pg_addr.to_string(),
            "--allow-insecure-loopback-plaintext",
            "--durable-security-catalog",
            "--shutdown-timeout-secs",
            "5",
            "--experimental-sessions-management",
            "--owner-user",
            "owner",
            "--owner-password-file",
            pw_file.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut ready = false;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("vartadb exited prematurely with {status}");
        }
        if let Ok(mut s) = TcpStream::connect(http_addr).await {
            let _ = s
                .write_all(
                    b"GET /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                )
                .await;
            let mut buf = String::new();
            let _ = s.read_to_string(&mut buf).await;
            if buf.contains("200 OK") {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "vartadb serve did not become ready");

    // 1. Opt-in flag reports sessions_management = "VERIFIED".
    let caps = http_call(http_addr, "GET", "/v1/capabilities", None, &[], None).await;
    assert_eq!(caps.status, 200);
    assert_eq!(
        serde_json::from_str::<JsonValue>(&caps.body).unwrap()["sessions_management"],
        "VERIFIED"
    );

    // 2. Live HTTP login + live PGWire session on `default` BOTH appear together.
    let owner_tok = http_login(http_addr, "owner", pw).await;
    let mut pg_default = pg_connect_password(pg_addr, "owner", "default", pw).await;
    // Also open a PGWire session on `vartadb` to lock in the Wave 88 database/tenant scoping behavior.
    let pg_vartadb = pg_connect_password(pg_addr, "owner", "vartadb", pw).await;

    let list_resp = http_call(
        http_addr,
        "GET",
        "/v1/admin/sessions",
        Some(&owner_tok),
        &[],
        None,
    )
    .await;
    assert_eq!(list_resp.status, 200, "list={}", list_resp.body);
    assert!(!list_resp.body.contains(pw));
    assert!(!list_resp.body.contains(&owner_tok));
    let list_json: JsonValue = serde_json::from_str(&list_resp.body).unwrap();
    assert_eq!(list_json["sessions_management"], "VERIFIED");
    let sessions = list_json["sessions"].as_array().unwrap();
    assert_eq!(
        sessions.len(),
        2,
        "expected both http + pgwire default sessions (and NOT vartadb): {list_json}"
    );
    let http_entry = sessions
        .iter()
        .find(|s| s["protocol"] == "http")
        .expect("HTTP login session must be visible");
    let pg_entry = sessions
        .iter()
        .find(|s| s["protocol"] == "pgwire")
        .expect("PGWire default session must be visible");
    assert_eq!(http_entry["username"], "owner");
    assert_eq!(http_entry["tenant_id"], "default");
    assert_eq!(http_entry["database"], "default");
    assert_eq!(pg_entry["username"], "owner");
    assert_eq!(pg_entry["tenant_id"], "default");
    assert_eq!(pg_entry["database"], "default");
    let http_sid = http_entry["session_id"].as_str().unwrap().to_string();
    let http_gen = http_entry["generation"].as_u64().unwrap();
    let pg_sid = pg_entry["session_id"].as_str().unwrap().to_string();

    // 3. Terminating the HTTP session with wrong generation returns 409; valid revokes token.
    let stale_gen = http_call(
        http_addr,
        "POST",
        &format!("/v1/admin/sessions/{http_sid}/terminate"),
        Some(&owner_tok),
        &[],
        Some(&serde_json::json!({"expected_generation": http_gen + 7}).to_string()),
    )
    .await;
    assert_eq!(stale_gen.status, 409, "body={}", stale_gen.body);

    let term_http = http_call(
        http_addr,
        "POST",
        &format!("/v1/admin/sessions/{http_sid}/terminate"),
        Some(&owner_tok),
        &[],
        Some(&serde_json::json!({"expected_generation": http_gen}).to_string()),
    )
    .await;
    assert_eq!(term_http.status, 200, "body={}", term_http.body);

    let after_revoke = http_call(
        http_addr,
        "GET",
        "/v1/admin/sessions",
        Some(&owner_tok),
        &[],
        None,
    )
    .await;
    assert_eq!(after_revoke.status, 401, "body={}", after_revoke.body);

    // 4. Fresh login sees PGWire default still alive; stale HTTP terminate returns 404; PGWire terminate emits 57P01.
    let owner_tok2 = http_login(http_addr, "owner", pw).await;
    let stale_term = http_call(
        http_addr,
        "POST",
        &format!("/v1/admin/sessions/{http_sid}/terminate"),
        Some(&owner_tok2),
        &[],
        None,
    )
    .await;
    assert_eq!(stale_term.status, 404, "body={}", stale_term.body);

    let term_pg = http_call(
        http_addr,
        "POST",
        &format!("/v1/admin/sessions/{pg_sid}/terminate"),
        Some(&owner_tok2),
        &[],
        None,
    )
    .await;
    assert_eq!(term_pg.status, 200, "body={}", term_pg.body);
    let (tag, body) = tokio::time::timeout(Duration::from_secs(2), pg_read_msg(&mut pg_default))
        .await
        .expect("PGWire session must receive FATAL 57P01");
    assert_eq!(tag, b'E');
    let err_text = String::from_utf8_lossy(&body);
    assert!(
        err_text.contains("FATAL") && err_text.contains("57P01"),
        "err={err_text}"
    );
    drop(pg_default);
    drop(pg_vartadb);

    // 5. SIGTERM exits cleanly.
    let kill_ok = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill_ok.success());
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = fs::remove_dir_all(&root);
}
