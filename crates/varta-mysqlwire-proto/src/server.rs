use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

use crate::codec::{
    decode_handshake_response_41, encode_column_def_41, encode_eof_packet, encode_err_packet,
    encode_handshake_v10, encode_lenenc_int, encode_ok_packet, encode_text_row, read_packet,
    write_packet, ColumnDef41, HandshakeV10, MySqlType, MySqlWireError, CLIENT_CONNECT_WITH_DB,
    CLIENT_PLUGIN_AUTH, CLIENT_PROTOCOL_41, CLIENT_SECURE_CONNECTION, DEFAULT_MAX_PACKET_BYTES,
};

#[derive(Debug, Clone)]
pub struct MySqlServerConfig {
    pub max_packet_bytes: usize,
    pub server_version: String,
}

impl Default for MySqlServerConfig {
    fn default() -> Self {
        Self {
            max_packet_bytes: DEFAULT_MAX_PACKET_BYTES,
            server_version: "8.0.36-varta-proto".to_string(),
        }
    }
}

/// Check dialect boundaries: reject MySQL-specific syntax outside VartaDB's supported subset.
pub fn check_dialect_boundary(sql: &str) -> Result<(), (u16, &'static str, String)> {
    let upper = sql.to_ascii_uppercase();
    let forbidden = [
        (
            "ENGINE=",
            "storage engine clause (ENGINE=) is not supported in VartaDB",
        ),
        (
            "AUTO_INCREMENT",
            "AUTO_INCREMENT is outside VartaDB SQL dialect; use GENERATED ALWAYS AS IDENTITY",
        ),
        (
            "LOCK TABLES",
            "LOCK TABLES is not supported in VartaDB MVCC/SSI",
        ),
        ("SHOW ENGINE", "SHOW ENGINE INNODB STATUS is MySQL-specific"),
    ];
    for (needle, reason) in forbidden {
        if upper.contains(needle) {
            return Err((1235, "42000", reason.to_string()));
        }
    }
    Ok(())
}

pub async fn serve_connection(
    mut stream: TcpStream,
    config: MySqlServerConfig,
    conn_id: u32,
) -> Result<(), MySqlWireError> {
    let handshake = HandshakeV10 {
        server_version: config.server_version.clone(),
        connection_id: conn_id,
        auth_plugin_data: *b"12345678901234567890",
        capability_flags: CLIENT_PROTOCOL_41
            | CLIENT_SECURE_CONNECTION
            | CLIENT_PLUGIN_AUTH
            | CLIENT_CONNECT_WITH_DB,
        character_set: 45,
        status_flags: 0x0002,
        auth_plugin_name: "mysql_native_password".to_string(),
    };
    write_packet(&mut stream, 0, &encode_handshake_v10(&handshake)).await?;
    stream.flush().await?;

    let (seq, auth_pkt) = read_packet(&mut stream, config.max_packet_bytes).await?;
    let _resp = decode_handshake_response_41(&auth_pkt)?;
    write_packet(
        &mut stream,
        seq.wrapping_add(1),
        &encode_ok_packet(0, 0, 0x0002),
    )
    .await?;
    stream.flush().await?;

    loop {
        let (cmd_seq, pkt) = match read_packet(&mut stream, config.max_packet_bytes).await {
            Ok(p) => p,
            Err(MySqlWireError::Closed) => break,
            Err(e) => return Err(e),
        };
        if pkt.is_empty() {
            return Err(MySqlWireError::Malformed(
                "empty command packet".to_string(),
            ));
        }
        let mut next_seq = cmd_seq.wrapping_add(1);
        match pkt[0] {
            0x01 => {
                // COM_QUIT
                break;
            }
            0x0E => {
                // COM_PING
                write_packet(&mut stream, next_seq, &encode_ok_packet(0, 0, 0x0002)).await?;
                stream.flush().await?;
            }
            0x03 => {
                // COM_QUERY
                let sql = String::from_utf8_lossy(&pkt[1..]).trim().to_string();
                if let Err((code, state, msg)) = check_dialect_boundary(&sql) {
                    write_packet(&mut stream, next_seq, &encode_err_packet(code, state, &msg))
                        .await?;
                    stream.flush().await?;
                    continue;
                }
                let upper = sql.trim_end_matches(';').trim().to_ascii_uppercase();
                if upper == "SELECT 1" || upper == "SELECT 1 AS VAL" {
                    let mut col_count = Vec::new();
                    encode_lenenc_int(1, &mut col_count);
                    write_packet(&mut stream, next_seq, &col_count).await?;
                    next_seq = next_seq.wrapping_add(1);

                    let col = ColumnDef41 {
                        schema: String::new(),
                        table: String::new(),
                        name: "val".to_string(),
                        column_length: 11,
                        column_type: MySqlType::Long,
                        flags: 0,
                    };
                    write_packet(&mut stream, next_seq, &encode_column_def_41(&col)).await?;
                    next_seq = next_seq.wrapping_add(1);

                    write_packet(&mut stream, next_seq, &encode_eof_packet(0, 0x0002)).await?;
                    next_seq = next_seq.wrapping_add(1);

                    write_packet(&mut stream, next_seq, &encode_text_row(&[Some("1")])).await?;
                    next_seq = next_seq.wrapping_add(1);

                    write_packet(&mut stream, next_seq, &encode_eof_packet(0, 0x0002)).await?;
                    stream.flush().await?;
                } else if upper.starts_with("SET ") {
                    write_packet(&mut stream, next_seq, &encode_ok_packet(0, 0, 0x0002)).await?;
                    stream.flush().await?;
                } else {
                    let err = encode_err_packet(
                        1064,
                        "42000",
                        &format!("unsupported prototype query: {sql}"),
                    );
                    write_packet(&mut stream, next_seq, &err).await?;
                    stream.flush().await?;
                }
            }
            other => {
                let err = encode_err_packet(
                    1047,
                    "08S01",
                    &format!("unsupported command byte: 0x{other:02X}"),
                );
                write_packet(&mut stream, next_seq, &err).await?;
                stream.flush().await?;
            }
        }
    }
    Ok(())
}

pub async fn spawn_loopback_server(
    config: MySqlServerConfig,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), MySqlWireError> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let mut conn_id = 1u32;
        while let Ok((stream, _)) = listener.accept().await {
            let cfg = config.clone();
            let id = conn_id;
            conn_id = conn_id.wrapping_add(1);
            tokio::spawn(async move {
                let _ = serve_connection(stream, cfg, id).await;
            });
        }
    });
    Ok((addr, handle))
}
