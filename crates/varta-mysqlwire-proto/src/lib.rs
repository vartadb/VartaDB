#![forbid(unsafe_code)]
//! Track G isolated prototype: MySQL wire protocol v10 compatibility prototype.

pub mod codec;
pub mod engine_bridge;
pub mod server;

pub use codec::{
    ColumnDef41, Command, HandshakeResponse41, HandshakeV10, MySqlType, MySqlWireError,
    CLIENT_CONNECT_WITH_DB, CLIENT_PROTOCOL_41, CLIENT_SECURE_CONNECTION,
};
pub use engine_bridge::{
    caching_sha2_password_scramble, decode_auth_switch_request, decode_binary_params,
    encode_auth_more_data, encode_auth_switch_request, encode_binary_params,
    spawn_loopback_server_with_adapter, BinaryParamValue, CACHING_SHA2_FAST_AUTH_OK,
    CACHING_SHA2_FULL_AUTH_REQUIRED, CACHING_SHA2_PLUGIN,
};
#[allow(deprecated)]
pub use server::{
    check_dialect_boundary, mysql_native_password_scramble, spawn_loopback_server,
    MySqlServerConfig,
};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, deprecated)]
mod tests {
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpStream;

    use super::*;
    use crate::codec::{read_packet, write_packet};

    async fn connect_and_auth(addr: std::net::SocketAddr) -> TcpStream {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        let (seq, hs) = read_packet(&mut stream, 1024 * 1024).await.expect("hs");
        assert_eq!(seq, 0);
        assert_eq!(hs[0], 10); // protocol v10
        assert!(String::from_utf8_lossy(&hs).contains("varta-proto"));

        // Build HandshakeResponse41
        let mut resp = Vec::new();
        let caps = CLIENT_PROTOCOL_41 | CLIENT_CONNECT_WITH_DB;
        resp.extend_from_slice(&caps.to_le_bytes());
        resp.extend_from_slice(&(16 * 1024 * 1024u32).to_le_bytes());
        resp.push(45);
        resp.extend_from_slice(&[0u8; 23]);
        resp.extend_from_slice(b"varta\0");
        resp.push(0); // empty auth
        resp.extend_from_slice(b"vartadb\0");
        write_packet(&mut stream, 1, &resp)
            .await
            .expect("write auth");
        stream.flush().await.expect("flush");

        let (_seq2, ok) = read_packet(&mut stream, 1024 * 1024).await.expect("ok");
        assert_eq!(ok[0], 0x00); // OK_Packet
        stream
    }

    #[tokio::test]
    async fn loopback_ping_query_and_quit() {
        let (addr, handle) = spawn_loopback_server(MySqlServerConfig::default())
            .await
            .expect("server");
        let mut stream = connect_and_auth(addr).await;

        // COM_PING
        write_packet(&mut stream, 0, &[0x0E]).await.expect("ping");
        stream.flush().await.expect("flush");
        let (_, ping_ok) = read_packet(&mut stream, 1024 * 1024).await.expect("ok");
        assert_eq!(ping_ok[0], 0x00);

        // COM_QUERY SELECT 1
        let mut q = vec![0x03];
        q.extend_from_slice(b"SELECT 1");
        write_packet(&mut stream, 0, &q).await.expect("query");
        stream.flush().await.expect("flush");

        let (_, col_cnt) = read_packet(&mut stream, 1024 * 1024).await.expect("cnt");
        assert_eq!(col_cnt, vec![1]);
        let (_, col_def) = read_packet(&mut stream, 1024 * 1024).await.expect("col");
        assert!(String::from_utf8_lossy(&col_def).contains("val"));
        let (_, eof1) = read_packet(&mut stream, 1024 * 1024).await.expect("eof1");
        assert_eq!(eof1[0], 0xFE);
        let (_, row) = read_packet(&mut stream, 1024 * 1024).await.expect("row");
        assert_eq!(row, vec![1, b'1']);
        let (_, eof2) = read_packet(&mut stream, 1024 * 1024).await.expect("eof2");
        assert_eq!(eof2[0], 0xFE);

        // COM_QUIT
        write_packet(&mut stream, 0, &[0x01]).await.expect("quit");
        stream.flush().await.expect("flush");
        handle.abort();
    }

    #[tokio::test]
    async fn loopback_dialect_boundary_returns_err_packet() {
        let (addr, handle) = spawn_loopback_server(MySqlServerConfig::default())
            .await
            .expect("server");
        let mut stream = connect_and_auth(addr).await;

        let mut q = vec![0x03];
        q.extend_from_slice(b"CREATE TABLE t (id INT AUTO_INCREMENT) ENGINE=InnoDB");
        write_packet(&mut stream, 0, &q).await.expect("query");
        stream.flush().await.expect("flush");

        let (_, err_pkt) = read_packet(&mut stream, 1024 * 1024).await.expect("err");
        assert_eq!(err_pkt[0], 0xFF);
        assert!(String::from_utf8_lossy(&err_pkt).contains("42000"));
        handle.abort();
    }

    #[test]
    fn type_mapping_covers_varta_types() {
        assert_eq!(MySqlType::from_varta_type("INT32"), MySqlType::Long);
        assert_eq!(MySqlType::from_varta_type("INT64"), MySqlType::LongLong);
        assert_eq!(MySqlType::from_varta_type("BOOL"), MySqlType::Tiny);
        assert_eq!(MySqlType::from_varta_type("FLOAT64"), MySqlType::Double);
        assert_eq!(MySqlType::from_varta_type("TEXT"), MySqlType::VarString);
    }

    #[tokio::test]
    async fn rejects_oversized_packet() {
        let cfg = MySqlServerConfig {
            max_packet_bytes: 32,
            ..MySqlServerConfig::default()
        };
        let (addr, handle) = spawn_loopback_server(cfg).await.expect("server");
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        let (_seq, _hs) = read_packet(&mut stream, 1024).await.expect("hs");

        let oversized = vec![b'A'; 64];
        write_packet(&mut stream, 1, &oversized)
            .await
            .expect("write");
        stream.flush().await.expect("flush");
        let res = read_packet(&mut stream, 1024).await;
        assert!(matches!(
            res,
            Err(MySqlWireError::Closed | MySqlWireError::Io(_))
        ));
        handle.abort();
    }

    #[tokio::test]
    async fn prepared_statement_prepare_execute_and_close() {
        let (addr, handle) = spawn_loopback_server(MySqlServerConfig::default())
            .await
            .expect("server");
        let mut stream = connect_and_auth(addr).await;

        // COM_STMT_PREPARE: "SELECT ?"
        let mut prep = vec![0x16];
        prep.extend_from_slice(b"SELECT ?");
        write_packet(&mut stream, 0, &prep).await.expect("prep");
        stream.flush().await.expect("flush");

        let (_, prep_ok) = read_packet(&mut stream, 1024 * 1024)
            .await
            .expect("prep_ok");
        assert_eq!(prep_ok[0], 0x00);
        let stmt_id = u32::from_le_bytes([prep_ok[1], prep_ok[2], prep_ok[3], prep_ok[4]]);
        let num_cols = u16::from_le_bytes([prep_ok[5], prep_ok[6]]);
        let num_params = u16::from_le_bytes([prep_ok[7], prep_ok[8]]);
        assert_eq!(num_cols, 1);
        assert_eq!(num_params, 1);

        // Read 1 param ColumnDef + EOF, then 1 result ColumnDef + EOF
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("pdef");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.expect("peof").1[0],
            0xFE
        );
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("cdef");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.expect("ceof").1[0],
            0xFE
        );

        // COM_STMT_EXECUTE with string param "varta42"
        let mut exec = vec![0x17];
        exec.extend_from_slice(&stmt_id.to_le_bytes());
        exec.push(0x00); // flags
        exec.extend_from_slice(&1u32.to_le_bytes()); // iteration_count
        exec.push(0x00); // null bitmap (not null)
        exec.push(0x01); // new_params_bound_flag
        exec.push(MySqlType::VarString as u8);
        exec.push(0x00); // unsigned flag
        exec.push(7); // lenenc string len
        exec.extend_from_slice(b"varta42");
        write_packet(&mut stream, 0, &exec).await.expect("exec");
        stream.flush().await.expect("flush");

        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.expect("cnt").1,
            vec![1]
        );
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("col");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.expect("eof1").1[0],
            0xFE
        );
        let (_, row) = read_packet(&mut stream, 1024 * 1024).await.expect("row");
        assert!(String::from_utf8_lossy(&row).contains("varta42"));
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.expect("eof2").1[0],
            0xFE
        );

        // COM_STMT_CLOSE (no response packet)
        let mut close = vec![0x19];
        close.extend_from_slice(&stmt_id.to_le_bytes());
        write_packet(&mut stream, 0, &close).await.expect("close");
        stream.flush().await.expect("flush");

        // Re-executing closed stmt_id must return ERR 1243 (HY000)
        write_packet(&mut stream, 0, &exec).await.expect("re-exec");
        stream.flush().await.expect("flush");
        let (_, err_pkt) = read_packet(&mut stream, 1024 * 1024).await.expect("err");
        assert_eq!(err_pkt[0], 0xFF);
        assert!(String::from_utf8_lossy(&err_pkt).contains("HY000"));

        handle.abort();
    }

    #[tokio::test]
    async fn secure_auth_challenge_accepts_valid_scramble_and_rejects_empty_or_downgrade() {
        let cfg = MySqlServerConfig {
            require_password: Some("wp-secret-99".to_string()),
            ..MySqlServerConfig::default()
        };
        let (addr, handle) = spawn_loopback_server(cfg).await.expect("server");

        // Helper to extract 20-byte nonce from HandshakeV10
        fn extract_nonce(hs: &[u8]) -> [u8; 20] {
            let ver_end = hs[1..].iter().position(|&b| b == 0).unwrap() + 1;
            let p1_start = ver_end + 1 + 4; // after nul + conn_id
            let mut nonce = [0u8; 20];
            nonce[..8].copy_from_slice(&hs[p1_start..p1_start + 8]);
            let p2_start = p1_start + 8 + 1 + 2 + 1 + 2 + 2 + 1 + 10;
            nonce[8..20].copy_from_slice(&hs[p2_start..p2_start + 12]);
            nonce
        }

        // 1. Reject empty auth when password is required
        let mut s1 = TcpStream::connect(addr).await.expect("c1");
        let (_, hs1) = read_packet(&mut s1, 1024 * 1024).await.expect("hs1");
        let _ = extract_nonce(&hs1);
        let mut r1 = Vec::new();
        let caps_secure = CLIENT_PROTOCOL_41 | CLIENT_SECURE_CONNECTION | CLIENT_CONNECT_WITH_DB;
        r1.extend_from_slice(&caps_secure.to_le_bytes());
        r1.extend_from_slice(&(16 * 1024 * 1024u32).to_le_bytes());
        r1.push(45);
        r1.extend_from_slice(&[0u8; 23]);
        r1.extend_from_slice(b"wpuser\0");
        r1.push(0); // empty auth!
        r1.extend_from_slice(b"wpdb\0");
        write_packet(&mut s1, 1, &r1).await.expect("w1");
        s1.flush().await.expect("f1");
        let (_, err1) = read_packet(&mut s1, 1024 * 1024).await.expect("err1");
        assert_eq!(err1[0], 0xFF);
        assert!(String::from_utf8_lossy(&err1).contains("28000"));

        // 2. Reject downgrade (missing CLIENT_SECURE_CONNECTION) even with non-empty auth
        let mut s2 = TcpStream::connect(addr).await.expect("c2");
        let (_, hs2) = read_packet(&mut s2, 1024 * 1024).await.expect("hs2");
        let nonce2 = extract_nonce(&hs2);
        let scramble2 = mysql_native_password_scramble(&nonce2, "wp-secret-99");
        let mut r2 = Vec::new();
        let caps_downgrade = CLIENT_PROTOCOL_41 | CLIENT_CONNECT_WITH_DB; // no CLIENT_SECURE_CONNECTION
        r2.extend_from_slice(&caps_downgrade.to_le_bytes());
        r2.extend_from_slice(&(16 * 1024 * 1024u32).to_le_bytes());
        r2.push(45);
        r2.extend_from_slice(&[0u8; 23]);
        r2.extend_from_slice(b"wpuser\0");
        r2.push(20);
        r2.extend_from_slice(&scramble2);
        r2.extend_from_slice(b"wpdb\0");
        write_packet(&mut s2, 1, &r2).await.expect("w2");
        s2.flush().await.expect("f2");
        let (_, err2) = read_packet(&mut s2, 1024 * 1024).await.expect("err2");
        assert_eq!(err2[0], 0xFF);
        assert!(String::from_utf8_lossy(&err2).contains("28000"));

        // 3. Accept valid mysql_native_password scramble
        let mut s3 = TcpStream::connect(addr).await.expect("c3");
        let (_, hs3) = read_packet(&mut s3, 1024 * 1024).await.expect("hs3");
        let nonce3 = extract_nonce(&hs3);
        let scramble3 = mysql_native_password_scramble(&nonce3, "wp-secret-99");
        let mut r3 = Vec::new();
        r3.extend_from_slice(&caps_secure.to_le_bytes());
        r3.extend_from_slice(&(16 * 1024 * 1024u32).to_le_bytes());
        r3.push(45);
        r3.extend_from_slice(&[0u8; 23]);
        r3.extend_from_slice(b"wpuser\0");
        r3.push(20);
        r3.extend_from_slice(&scramble3);
        r3.extend_from_slice(b"wpdb\0");
        write_packet(&mut s3, 1, &r3).await.expect("w3");
        s3.flush().await.expect("f3");
        let (_, ok3) = read_packet(&mut s3, 1024 * 1024).await.expect("ok3");
        assert_eq!(ok3[0], 0x00);

        handle.abort();
    }

    #[tokio::test]
    async fn session_state_autocommit_tx_and_database_tracking() {
        let (addr, handle) = spawn_loopback_server(MySqlServerConfig::default())
            .await
            .expect("server");
        let mut stream = connect_and_auth(addr).await;

        // BEGIN sets SERVER_STATUS_IN_TRANS (bit 0)
        let mut q = vec![0x03];
        q.extend_from_slice(b"BEGIN");
        write_packet(&mut stream, 0, &q).await.expect("begin");
        stream.flush().await.expect("flush");
        let (_, ok_begin) = read_packet(&mut stream, 1024 * 1024)
            .await
            .expect("ok_begin");
        assert_eq!(ok_begin[0], 0x00);
        let status = u16::from_le_bytes([ok_begin[3], ok_begin[4]]);
        assert_ne!(status & 0x0001, 0);

        // COMMIT clears SERVER_STATUS_IN_TRANS
        let mut qc = vec![0x03];
        qc.extend_from_slice(b"COMMIT");
        write_packet(&mut stream, 0, &qc).await.expect("commit");
        stream.flush().await.expect("flush");
        let (_, ok_commit) = read_packet(&mut stream, 1024 * 1024)
            .await
            .expect("ok_commit");
        let status_after = u16::from_le_bytes([ok_commit[3], ok_commit[4]]);
        assert_eq!(status_after & 0x0001, 0);

        // SET autocommit = 0 -> SELECT @@autocommit returns "0"
        let mut qs = vec![0x03];
        qs.extend_from_slice(b"SET autocommit = 0");
        write_packet(&mut stream, 0, &qs).await.expect("set");
        stream.flush().await.expect("flush");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.expect("ok").1[0],
            0x00
        );

        let mut qa = vec![0x03];
        qa.extend_from_slice(b"SELECT @@autocommit");
        write_packet(&mut stream, 0, &qa).await.expect("sel");
        stream.flush().await.expect("flush");
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("cnt");
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("col");
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("eof1");
        let (_, row) = read_packet(&mut stream, 1024 * 1024).await.expect("row");
        assert_eq!(row, vec![1, b'0']);
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("eof2");

        // USE woocommerce -> SELECT DATABASE() returns "woocommerce"
        let mut qu = vec![0x03];
        qu.extend_from_slice(b"USE woocommerce");
        write_packet(&mut stream, 0, &qu).await.expect("use");
        stream.flush().await.expect("flush");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.expect("ok").1[0],
            0x00
        );

        let mut qd = vec![0x03];
        qd.extend_from_slice(b"SELECT DATABASE()");
        write_packet(&mut stream, 0, &qd).await.expect("db");
        stream.flush().await.expect("flush");
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("cnt");
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("col");
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("eof1");
        let (_, db_row) = read_packet(&mut stream, 1024 * 1024).await.expect("row");
        assert!(String::from_utf8_lossy(&db_row).contains("woocommerce"));
        let _ = read_packet(&mut stream, 1024 * 1024).await.expect("eof2");

        handle.abort();
    }
}
