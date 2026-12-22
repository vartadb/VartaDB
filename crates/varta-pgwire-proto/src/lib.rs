#![forbid(unsafe_code)]
//! Track F isolated prototype: PostgreSQL wire protocol v3 compatibility MVP.

pub mod codec;
pub mod engine_bridge;
pub mod server;

pub use codec::{
    BackendMessage, ColumnDesc, FrontendMessage, PgTypeOid, PgWireError, StartupPacket, TxStatus,
};
pub use engine_bridge::spawn_loopback_server_with_adapter;
pub use server::{spawn_loopback_server, CancelRegistry, PgServerConfig};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;
    use crate::codec::{CANCEL_REQUEST_CODE, PG_PROTOCOL_V3, SSL_REQUEST_CODE};

    async fn read_backend_msg(stream: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut hdr = [0u8; 5];
        stream.read_exact(&mut hdr).await.expect("header");
        let len = i32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
        let mut body = vec![0u8; len - 4];
        stream.read_exact(&mut body).await.expect("body");
        (hdr[0], body)
    }

    async fn send_startup(stream: &mut TcpStream, user: &str, db: &str) {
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
        stream.write_all(&len.to_be_bytes()).await.expect("len");
        stream.write_all(&body).await.expect("body");
        stream.flush().await.expect("flush");
    }

    async fn send_tagged(stream: &mut TcpStream, tag: u8, payload: &[u8]) {
        let len = (payload.len() + 4) as i32;
        stream.write_all(&[tag]).await.expect("tag");
        stream.write_all(&len.to_be_bytes()).await.expect("len");
        stream.write_all(payload).await.expect("payload");
        stream.flush().await.expect("flush");
    }

    async fn connect_and_handshake(addr: std::net::SocketAddr) -> (TcpStream, i32, i32) {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        // Test SSLRequest -> 'N'
        stream
            .write_all(&8i32.to_be_bytes())
            .await
            .expect("ssl len");
        stream
            .write_all(&SSL_REQUEST_CODE.to_be_bytes())
            .await
            .expect("ssl code");
        stream.flush().await.expect("flush");
        let mut ssl_resp = [0u8; 1];
        stream.read_exact(&mut ssl_resp).await.expect("ssl resp");
        assert_eq!(ssl_resp[0], b'N');

        send_startup(&mut stream, "varta", "vartadb").await;

        let (t1, _) = read_backend_msg(&mut stream).await;
        assert_eq!(t1, b'R'); // AuthenticationOk
        let mut next = read_backend_msg(&mut stream).await;
        assert_eq!(next.0, b'S'); // ParameterStatus
        while next.0 == b'S' {
            next = read_backend_msg(&mut stream).await;
        }
        let (t3, key_body) = next;
        assert_eq!(t3, b'K'); // BackendKeyData
        let pid = i32::from_be_bytes([key_body[0], key_body[1], key_body[2], key_body[3]]);
        let secret = i32::from_be_bytes([key_body[4], key_body[5], key_body[6], key_body[7]]);
        let (t4, rfq) = read_backend_msg(&mut stream).await;
        assert_eq!(t4, b'Z');
        assert_eq!(rfq[0], b'I');
        (stream, pid, secret)
    }

    #[tokio::test]
    async fn loopback_simple_query_and_tx_status_transitions() {
        let (addr, _cancels, handle) = spawn_loopback_server(PgServerConfig::default())
            .await
            .expect("server");
        let (mut stream, _, _) = connect_and_handshake(addr).await;

        // SELECT 1
        send_tagged(&mut stream, b'Q', b"SELECT 1;\0").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        let (d_tag, d_body) = read_backend_msg(&mut stream).await;
        assert_eq!(d_tag, b'D');
        assert!(d_body.ends_with(b"1"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        let (z_tag, z_body) = read_backend_msg(&mut stream).await;
        assert_eq!(z_tag, b'Z');
        assert_eq!(z_body[0], b'I');

        // BEGIN -> 'T'
        send_tagged(&mut stream, b'Q', b"BEGIN\0").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.1[0], b'T');

        // Missing table -> ErrorResponse (42P01) + 'E'
        send_tagged(&mut stream, b'Q', b"SELECT * FROM missing_table\0").await;
        let (e_tag, e_body) = read_backend_msg(&mut stream).await;
        assert_eq!(e_tag, b'E');
        assert!(String::from_utf8_lossy(&e_body).contains("42P01"));
        assert_eq!(read_backend_msg(&mut stream).await.1[0], b'E');

        // ROLLBACK -> 'I'
        send_tagged(&mut stream, b'Q', b"ROLLBACK\0").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.1[0], b'I');

        send_tagged(&mut stream, b'X', &[]).await;
        handle.abort();
    }

    #[tokio::test]
    async fn loopback_extended_query_parse_bind_execute_sync() {
        let (addr, _cancels, handle) = spawn_loopback_server(PgServerConfig::default())
            .await
            .expect("server");
        let (mut stream, _, _) = connect_and_handshake(addr).await;

        // Parse: stmt "s1", query "SELECT $1", 1 param OID (TEXT=25)
        let mut parse_payload = Vec::new();
        parse_payload.extend_from_slice(b"s1\0SELECT $1\0");
        parse_payload.extend_from_slice(&1i16.to_be_bytes());
        parse_payload.extend_from_slice(&(PgTypeOid::Text as i32).to_be_bytes());
        send_tagged(&mut stream, b'P', &parse_payload).await;

        // Bind: portal "p1", stmt "s1", 0 fmt, 1 param ("hello"), 0 result fmt
        let mut bind_payload = Vec::new();
        bind_payload.extend_from_slice(b"p1\0s1\0");
        bind_payload.extend_from_slice(&0i16.to_be_bytes());
        bind_payload.extend_from_slice(&1i16.to_be_bytes());
        bind_payload.extend_from_slice(&5i32.to_be_bytes());
        bind_payload.extend_from_slice(b"hello");
        bind_payload.extend_from_slice(&0i16.to_be_bytes());
        send_tagged(&mut stream, b'B', &bind_payload).await;

        // Execute: portal "p1", max_rows 0
        let mut exec_payload = Vec::new();
        exec_payload.extend_from_slice(b"p1\0");
        exec_payload.extend_from_slice(&0i32.to_be_bytes());
        send_tagged(&mut stream, b'E', &exec_payload).await;
        send_tagged(&mut stream, b'S', &[]).await;

        assert_eq!(read_backend_msg(&mut stream).await.0, b'1'); // ParseComplete
        assert_eq!(read_backend_msg(&mut stream).await.0, b'2'); // BindComplete
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T'); // RowDescription
        let (d_tag, d_body) = read_backend_msg(&mut stream).await;
        assert_eq!(d_tag, b'D');
        assert!(d_body.ends_with(b"hello"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C'); // CommandComplete
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z'); // ReadyForQuery

        handle.abort();
    }

    #[tokio::test]
    async fn loopback_cancel_request_marks_session_cancelled() {
        let (addr, _cancels, handle) = spawn_loopback_server(PgServerConfig::default())
            .await
            .expect("server");
        let (mut stream, pid, secret) = connect_and_handshake(addr).await;

        // Send CancelRequest on a separate TCP connection
        let mut cancel_conn = TcpStream::connect(addr).await.expect("cancel conn");
        cancel_conn
            .write_all(&16i32.to_be_bytes())
            .await
            .expect("len");
        cancel_conn
            .write_all(&CANCEL_REQUEST_CODE.to_be_bytes())
            .await
            .expect("code");
        cancel_conn
            .write_all(&pid.to_be_bytes())
            .await
            .expect("pid");
        cancel_conn
            .write_all(&secret.to_be_bytes())
            .await
            .expect("secret");
        cancel_conn.flush().await.expect("flush");
        drop(cancel_conn);
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        send_tagged(&mut stream, b'Q', b"SELECT 1\0").await;
        let (tag, body) = read_backend_msg(&mut stream).await;
        assert_eq!(tag, b'E');
        assert!(String::from_utf8_lossy(&body).contains("57014"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        handle.abort();
    }

    #[tokio::test]
    async fn rejects_oversized_packet_and_bad_protocol_version() {
        let cfg = PgServerConfig {
            max_packet_bytes: 64,
            ..PgServerConfig::default()
        };
        let (addr, _cancels, handle) = spawn_loopback_server(cfg).await.expect("server");

        let mut stream = TcpStream::connect(addr).await.expect("connect");
        stream
            .write_all(&128i32.to_be_bytes())
            .await
            .expect("oversized");
        stream.write_all(&PG_PROTOCOL_V3.to_be_bytes()).await.ok();
        stream.flush().await.ok();
        let mut buf = [0u8; 8];
        let n = stream.read(&mut buf).await.unwrap_or(0);
        assert_eq!(n, 0);

        handle.abort();
    }

    #[tokio::test]
    async fn concurrent_tcp_clients_isolated_sessions_and_tx_states() {
        let (addr, _cancels, handle) = spawn_loopback_server(PgServerConfig::default())
            .await
            .expect("server");

        let mut tasks = Vec::new();
        for idx in 0..8 {
            tasks.push(tokio::spawn(async move {
                let (mut stream, _, _) = connect_and_handshake(addr).await;
                if idx % 2 == 0 {
                    send_tagged(&mut stream, b'Q', b"BEGIN\0").await;
                    assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
                    assert_eq!(read_backend_msg(&mut stream).await.1[0], b'T');

                    send_tagged(&mut stream, b'Q', b"COMMIT\0").await;
                    assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
                    assert_eq!(read_backend_msg(&mut stream).await.1[0], b'I');
                } else {
                    send_tagged(&mut stream, b'Q', b"SELECT 1\0").await;
                    assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
                    assert_eq!(read_backend_msg(&mut stream).await.0, b'D');
                    assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
                    assert_eq!(read_backend_msg(&mut stream).await.1[0], b'I');
                }
                send_tagged(&mut stream, b'X', &[]).await;
            }));
        }
        for t in tasks {
            t.await.expect("client task");
        }
        handle.abort();
    }

    #[tokio::test]
    async fn auth_failure_returns_sqlstate_28p01_and_closes() {
        let cfg = PgServerConfig {
            require_password: Some("secret-varta-pw".to_string()),
            ..PgServerConfig::default()
        };
        let (addr, _cancels, handle) = spawn_loopback_server(cfg).await.expect("server");
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        send_startup(&mut stream, "varta", "vartadb").await;

        let (tag, body) = read_backend_msg(&mut stream).await;
        assert_eq!(tag, b'R');
        assert_eq!(&body[..4], &3i32.to_be_bytes()); // AuthenticationCleartextPassword

        // Wrong password
        send_tagged(&mut stream, b'p', b"wrong-pw\0").await;
        let (err_tag, err_body) = read_backend_msg(&mut stream).await;
        assert_eq!(err_tag, b'E');
        assert!(String::from_utf8_lossy(&err_body).contains("28P01"));

        // Server closes connection after FATAL auth failure
        let mut eof = [0u8; 4];
        assert_eq!(stream.read(&mut eof).await.unwrap_or(0), 0);
        handle.abort();
    }

    #[tokio::test]
    async fn rejects_malformed_packets_negative_len_and_unknown_tag() {
        let (addr, _cancels, handle) = spawn_loopback_server(PgServerConfig::default())
            .await
            .expect("server");

        // 1. Negative startup length (< 4)
        let mut s1 = TcpStream::connect(addr).await.expect("connect 1");
        s1.write_all(&2i32.to_be_bytes()).await.expect("len");
        s1.flush().await.ok();
        let mut buf = [0u8; 8];
        assert_eq!(s1.read(&mut buf).await.unwrap_or(0), 0);

        // 2. Unknown frontend message tag after handshake
        let (mut s2, _, _) = connect_and_handshake(addr).await;
        send_tagged(&mut s2, b'?', b"junk").await;
        assert_eq!(s2.read(&mut buf).await.unwrap_or(0), 0);

        handle.abort();
    }

    #[tokio::test]
    async fn failed_transaction_blocks_commands_until_rollback() {
        let (addr, _cancels, handle) = spawn_loopback_server(PgServerConfig::default())
            .await
            .expect("server");
        let (mut stream, _, _) = connect_and_handshake(addr).await;

        send_tagged(&mut stream, b'Q', b"BEGIN\0").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.1[0], b'T');

        // Cause error in tx -> transitions to 'E'
        send_tagged(&mut stream, b'Q', b"SELECT * FROM missing_table\0").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'E');
        assert_eq!(read_backend_msg(&mut stream).await.1[0], b'E');

        // Subsequent SELECT 1 must fail with 25P02 while in 'E'
        send_tagged(&mut stream, b'Q', b"SELECT 1\0").await;
        let (e_tag, e_body) = read_backend_msg(&mut stream).await;
        assert_eq!(e_tag, b'E');
        assert!(String::from_utf8_lossy(&e_body).contains("25P02"));
        assert_eq!(read_backend_msg(&mut stream).await.1[0], b'E');

        // ROLLBACK restores 'I'
        send_tagged(&mut stream, b'Q', b"ROLLBACK\0").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.1[0], b'I');

        handle.abort();
    }

    #[tokio::test]
    async fn sqlstate_mapping_for_unsupported_feature_and_syntax_error() {
        let (addr, _cancels, handle) = spawn_loopback_server(PgServerConfig::default())
            .await
            .expect("server");
        let (mut stream, _, _) = connect_and_handshake(addr).await;

        send_tagged(&mut stream, b'Q', b"CREATE EXTENSION pgcrypto\0").await;
        let (e1, b1) = read_backend_msg(&mut stream).await;
        assert_eq!(e1, b'E');
        assert!(String::from_utf8_lossy(&b1).contains("0A000"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        send_tagged(&mut stream, b'Q', b"GARBAGE SYNTAX\0").await;
        let (e2, b2) = read_backend_msg(&mut stream).await;
        assert_eq!(e2, b'E');
        assert!(String::from_utf8_lossy(&b2).contains("42601"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        handle.abort();
    }

    #[tokio::test]
    async fn pg_catalog_metadata_queries_supported() {
        let (addr, _cancels, handle) = spawn_loopback_server(PgServerConfig::default())
            .await
            .expect("server");
        let (mut stream, _, _) = connect_and_handshake(addr).await;

        // pg_namespace
        send_tagged(
            &mut stream,
            b'Q',
            b"SELECT oid, nspname FROM pg_catalog.pg_namespace\0",
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        let mut rows = 0;
        loop {
            let (t, _) = read_backend_msg(&mut stream).await;
            if t == b'D' {
                rows += 1;
            } else {
                assert_eq!(t, b'C');
                break;
            }
        }
        assert_eq!(rows, 3);
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // pg_type
        send_tagged(
            &mut stream,
            b'Q',
            b"SELECT oid, typname FROM pg_catalog.pg_type\0",
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        let mut type_rows = 0;
        loop {
            let (t, _) = read_backend_msg(&mut stream).await;
            if t == b'D' {
                type_rows += 1;
            } else {
                assert_eq!(t, b'C');
                break;
            }
        }
        assert_eq!(type_rows, 9);
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // SELECT VERSION() and SHOW server_version
        send_tagged(&mut stream, b'Q', b"SELECT version()\0").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        let (_, ver_body) = read_backend_msg(&mut stream).await;
        assert!(String::from_utf8_lossy(&ver_body).contains("VartaDB"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        send_tagged(&mut stream, b'Q', b"SHOW server_version\0").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        let (_, sv_body) = read_backend_msg(&mut stream).await;
        assert!(String::from_utf8_lossy(&sv_body).contains("16.0-varta-proto"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        handle.abort();
    }
}
