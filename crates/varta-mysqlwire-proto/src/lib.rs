#![forbid(unsafe_code)]
//! Track G isolated prototype: MySQL wire protocol v10 compatibility prototype.

pub mod codec;
pub mod server;

pub use codec::{
    ColumnDef41, Command, HandshakeResponse41, HandshakeV10, MySqlType, MySqlWireError,
    CLIENT_CONNECT_WITH_DB, CLIENT_PROTOCOL_41,
};
pub use server::{check_dialect_boundary, spawn_loopback_server, MySqlServerConfig};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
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
        assert!(matches!(res, Err(MySqlWireError::Closed)));
        handle.abort();
    }
}
