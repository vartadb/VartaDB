use std::collections::HashMap;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

use crate::codec::{
    decode_handshake_response_41, encode_column_def_41, encode_eof_packet, encode_err_packet,
    encode_handshake_v10, encode_lenenc_int, encode_ok_packet, encode_text_row, read_packet,
    write_packet, ColumnDef41, HandshakeV10, MySqlType, MySqlWireError, CLIENT_CONNECT_WITH_DB,
    CLIENT_PLUGIN_AUTH, CLIENT_PROTOCOL_41, CLIENT_SECURE_CONNECTION, DEFAULT_MAX_PACKET_BYTES,
};

#[derive(Clone)]
pub struct MySqlServerConfig {
    pub max_packet_bytes: usize,
    pub server_version: String,
    pub require_password: Option<String>,
}

impl std::fmt::Debug for MySqlServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MySqlServerConfig")
            .field("max_packet_bytes", &self.max_packet_bytes)
            .field("server_version", &self.server_version)
            .field(
                "require_password",
                &self.require_password.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl Default for MySqlServerConfig {
    fn default() -> Self {
        Self {
            max_packet_bytes: DEFAULT_MAX_PACKET_BYTES,
            server_version: "8.0.36-varta-proto".to_string(),
            require_password: None,
        }
    }
}

/// Pure safe Rust SHA-1 (FIPS 180-4) for `mysql_native_password` challenge/response verification.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, h) in [h0, h1, h2, h3, h4].iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&h.to_be_bytes());
    }
    out
}

/// LEGACY COMPATIBILITY EXPERIMENT ONLY: Compute `mysql_native_password` scramble:
/// `SHA1(password) XOR SHA1(nonce || SHA1(SHA1(password)))`.
/// Prefer `caching_sha2_password` in `engine_bridge` for new integrations.
#[deprecated(note = "legacy compatibility experiment only; prefer caching_sha2_password")]
pub fn mysql_native_password_scramble(nonce: &[u8; 20], password: &str) -> [u8; 20] {
    let stage1 = sha1_digest(password.as_bytes());
    let stage2 = sha1_digest(&stage1);
    let mut challenge_input = Vec::with_capacity(40);
    challenge_input.extend_from_slice(nonce);
    challenge_input.extend_from_slice(&stage2);
    let challenge = sha1_digest(&challenge_input);
    let mut out = [0u8; 20];
    for i in 0..20 {
        out[i] = stage1[i] ^ challenge[i];
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Clone)]
struct PreparedStmt {
    sql: String,
    param_count: u16,
    col_count: u16,
}

#[derive(Debug)]
struct SessionState {
    autocommit: bool,
    in_tx: bool,
    database: Option<String>,
    prepared_stmts: HashMap<u32, PreparedStmt>,
    next_stmt_id: u32,
}

impl SessionState {
    fn new(database: Option<String>) -> Self {
        Self {
            autocommit: true,
            in_tx: false,
            database,
            prepared_stmts: HashMap::new(),
            next_stmt_id: 1,
        }
    }

    fn status_flags(&self) -> u16 {
        let mut flags = 0u16;
        if self.in_tx {
            flags |= 0x0001; // SERVER_STATUS_IN_TRANS
        }
        if self.autocommit {
            flags |= 0x0002; // SERVER_STATUS_AUTOCOMMIT
        }
        flags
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
    let mut nonce = *b"varta-proto-nonce-00";
    nonce[16..20].copy_from_slice(&conn_id.to_be_bytes());

    let handshake = HandshakeV10 {
        server_version: config.server_version.clone(),
        connection_id: conn_id,
        auth_plugin_data: nonce,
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
    let resp = decode_handshake_response_41(&auth_pkt)?;

    if let Some(ref expected_pw) = config.require_password {
        let has_secure_caps = (resp.capability_flags & CLIENT_PROTOCOL_41) != 0
            && (resp.capability_flags & CLIENT_SECURE_CONNECTION) != 0;
        #[allow(deprecated)]
        let expected_scramble = mysql_native_password_scramble(&nonce, expected_pw);
        if !has_secure_caps
            || resp.auth_response.is_empty()
            || !constant_time_eq(&resp.auth_response, &expected_scramble)
        {
            let err = encode_err_packet(
                1045,
                "28000",
                &format!(
                    "Access denied for user '{}' (invalid or insecure auth)",
                    resp.username
                ),
            );
            write_packet(&mut stream, seq.wrapping_add(1), &err).await?;
            stream.flush().await?;
            return Ok(());
        }
    }

    let mut session = SessionState::new(resp.database);
    write_packet(
        &mut stream,
        seq.wrapping_add(1),
        &encode_ok_packet(0, 0, session.status_flags()),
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
            0x02 => {
                // COM_INIT_DB (USE <db>)
                let db = String::from_utf8_lossy(&pkt[1..]).trim().to_string();
                session.database = Some(db);
                write_packet(
                    &mut stream,
                    next_seq,
                    &encode_ok_packet(0, 0, session.status_flags()),
                )
                .await?;
                stream.flush().await?;
            }
            0x0E => {
                // COM_PING
                write_packet(
                    &mut stream,
                    next_seq,
                    &encode_ok_packet(0, 0, session.status_flags()),
                )
                .await?;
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
                if upper == "BEGIN" || upper == "START TRANSACTION" {
                    session.in_tx = true;
                    write_packet(
                        &mut stream,
                        next_seq,
                        &encode_ok_packet(0, 0, session.status_flags()),
                    )
                    .await?;
                    stream.flush().await?;
                } else if upper == "COMMIT" || upper == "ROLLBACK" {
                    session.in_tx = false;
                    write_packet(
                        &mut stream,
                        next_seq,
                        &encode_ok_packet(0, 0, session.status_flags()),
                    )
                    .await?;
                    stream.flush().await?;
                } else if upper.starts_with("SET AUTOCOMMIT") {
                    if upper.ends_with("0") || upper.ends_with("OFF") {
                        session.autocommit = false;
                    } else if upper.ends_with("1") || upper.ends_with("ON") {
                        session.autocommit = true;
                    }
                    write_packet(
                        &mut stream,
                        next_seq,
                        &encode_ok_packet(0, 0, session.status_flags()),
                    )
                    .await?;
                    stream.flush().await?;
                } else if upper.starts_with("USE ") {
                    let db = sql[4..].trim_end_matches(';').trim().to_string();
                    session.database = Some(db);
                    write_packet(
                        &mut stream,
                        next_seq,
                        &encode_ok_packet(0, 0, session.status_flags()),
                    )
                    .await?;
                    stream.flush().await?;
                } else if upper == "SELECT @@AUTOCOMMIT" {
                    let val = if session.autocommit { "1" } else { "0" };
                    send_single_col_result(
                        &mut stream,
                        next_seq,
                        "@@autocommit",
                        MySqlType::Long,
                        Some(val),
                        session.status_flags(),
                    )
                    .await?;
                } else if upper == "SELECT DATABASE()" {
                    send_single_col_result(
                        &mut stream,
                        next_seq,
                        "DATABASE()",
                        MySqlType::VarString,
                        session.database.as_deref(),
                        session.status_flags(),
                    )
                    .await?;
                } else if upper == "SELECT 1" || upper == "SELECT 1 AS VAL" {
                    send_single_col_result(
                        &mut stream,
                        next_seq,
                        "val",
                        MySqlType::Long,
                        Some("1"),
                        session.status_flags(),
                    )
                    .await?;
                } else if upper.starts_with("SET ") {
                    write_packet(
                        &mut stream,
                        next_seq,
                        &encode_ok_packet(0, 0, session.status_flags()),
                    )
                    .await?;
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
            0x16 => {
                // COM_STMT_PREPARE
                let sql = String::from_utf8_lossy(&pkt[1..]).trim().to_string();
                if let Err((code, state, msg)) = check_dialect_boundary(&sql) {
                    write_packet(&mut stream, next_seq, &encode_err_packet(code, state, &msg))
                        .await?;
                    stream.flush().await?;
                    continue;
                }
                let param_count = sql.bytes().filter(|&b| b == b'?').count() as u16;
                let upper = sql.to_ascii_uppercase();
                let col_count: u16 = if upper.starts_with("SELECT") { 1 } else { 0 };
                let stmt_id = session.next_stmt_id;
                session.next_stmt_id = session.next_stmt_id.wrapping_add(1);
                session.prepared_stmts.insert(
                    stmt_id,
                    PreparedStmt {
                        sql,
                        param_count,
                        col_count,
                    },
                );

                // COM_STMT_PREPARE_OK
                let mut ok = Vec::with_capacity(12);
                ok.push(0x00);
                ok.extend_from_slice(&stmt_id.to_le_bytes());
                ok.extend_from_slice(&col_count.to_le_bytes());
                ok.extend_from_slice(&param_count.to_le_bytes());
                ok.push(0x00); // reserved
                ok.extend_from_slice(&0u16.to_le_bytes()); // warning_count
                write_packet(&mut stream, next_seq, &ok).await?;
                next_seq = next_seq.wrapping_add(1);

                let flags = session.status_flags();
                if param_count > 0 {
                    for i in 0..param_count {
                        let pcol = ColumnDef41 {
                            schema: String::new(),
                            table: String::new(),
                            name: format!("?{i}"),
                            column_length: 255,
                            column_type: MySqlType::VarString,
                            flags: 0,
                        };
                        write_packet(&mut stream, next_seq, &encode_column_def_41(&pcol)).await?;
                        next_seq = next_seq.wrapping_add(1);
                    }
                    write_packet(&mut stream, next_seq, &encode_eof_packet(0, flags)).await?;
                    next_seq = next_seq.wrapping_add(1);
                }
                if col_count > 0 {
                    let rcol = ColumnDef41 {
                        schema: String::new(),
                        table: String::new(),
                        name: "val".to_string(),
                        column_length: 255,
                        column_type: MySqlType::VarString,
                        flags: 0,
                    };
                    write_packet(&mut stream, next_seq, &encode_column_def_41(&rcol)).await?;
                    next_seq = next_seq.wrapping_add(1);
                    write_packet(&mut stream, next_seq, &encode_eof_packet(0, flags)).await?;
                }
                stream.flush().await?;
            }
            0x17 => {
                // COM_STMT_EXECUTE
                if pkt.len() < 10 {
                    return Err(MySqlWireError::Malformed(
                        "COM_STMT_EXECUTE truncated".to_string(),
                    ));
                }
                let stmt_id = u32::from_le_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
                let Some(stmt) = session.prepared_stmts.get(&stmt_id).cloned() else {
                    let err = encode_err_packet(
                        1243,
                        "HY000",
                        &format!("Unknown prepared statement handler ({stmt_id}) given to COM_STMT_EXECUTE"),
                    );
                    write_packet(&mut stream, next_seq, &err).await?;
                    stream.flush().await?;
                    continue;
                };

                let mut first_param: Option<String> = None;
                if stmt.param_count > 0 {
                    let null_bitmap_len = (stmt.param_count as usize).div_ceil(8);
                    let mut pos = 10; // 1 cmd + 4 stmt_id + 1 flags + 4 iter_count
                    if pkt.len() < pos + null_bitmap_len + 1 {
                        return Err(MySqlWireError::Malformed(
                            "COM_STMT_EXECUTE missing null bitmap".to_string(),
                        ));
                    }
                    let is_null_0 = (pkt[pos] & 1) != 0;
                    pos += null_bitmap_len;
                    let new_params_bound = pkt[pos];
                    pos += 1;
                    let mut first_type = MySqlType::VarString as u8;
                    if new_params_bound == 1 {
                        let types_len = (stmt.param_count as usize) * 2;
                        if pkt.len() < pos + types_len {
                            return Err(MySqlWireError::Malformed(
                                "COM_STMT_EXECUTE truncated param types".to_string(),
                            ));
                        }
                        first_type = pkt[pos];
                        pos += types_len;
                    }
                    if !is_null_0 {
                        if first_type == MySqlType::Long as u8 && pkt.len() >= pos + 4 {
                            let v = i32::from_le_bytes([
                                pkt[pos],
                                pkt[pos + 1],
                                pkt[pos + 2],
                                pkt[pos + 3],
                            ]);
                            first_param = Some(v.to_string());
                        } else if first_type == MySqlType::LongLong as u8 && pkt.len() >= pos + 8 {
                            let v = i64::from_le_bytes([
                                pkt[pos],
                                pkt[pos + 1],
                                pkt[pos + 2],
                                pkt[pos + 3],
                                pkt[pos + 4],
                                pkt[pos + 5],
                                pkt[pos + 6],
                                pkt[pos + 7],
                            ]);
                            first_param = Some(v.to_string());
                        } else if pos < pkt.len() {
                            let slen = pkt[pos] as usize;
                            pos += 1;
                            if pkt.len() >= pos + slen {
                                first_param = Some(
                                    String::from_utf8_lossy(&pkt[pos..pos + slen]).to_string(),
                                );
                            }
                        }
                    }
                }

                if stmt.col_count == 0 {
                    write_packet(
                        &mut stream,
                        next_seq,
                        &encode_ok_packet(1, 0, session.status_flags()),
                    )
                    .await?;
                    stream.flush().await?;
                } else {
                    let val = first_param.unwrap_or_else(|| {
                        if stmt.sql.to_ascii_uppercase().contains("SELECT 1") {
                            "1".to_string()
                        } else {
                            "NULL".to_string()
                        }
                    });
                    send_single_col_result(
                        &mut stream,
                        next_seq,
                        "val",
                        MySqlType::VarString,
                        Some(&val),
                        session.status_flags(),
                    )
                    .await?;
                }
            }
            0x19 => {
                // COM_STMT_CLOSE (no response packet in MySQL protocol)
                if pkt.len() >= 5 {
                    let stmt_id = u32::from_le_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
                    session.prepared_stmts.remove(&stmt_id);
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

async fn send_single_col_result(
    stream: &mut TcpStream,
    mut next_seq: u8,
    col_name: &str,
    col_type: MySqlType,
    value: Option<&str>,
    status_flags: u16,
) -> Result<(), MySqlWireError> {
    let mut col_count = Vec::new();
    encode_lenenc_int(1, &mut col_count);
    write_packet(stream, next_seq, &col_count).await?;
    next_seq = next_seq.wrapping_add(1);

    let col = ColumnDef41 {
        schema: String::new(),
        table: String::new(),
        name: col_name.to_string(),
        column_length: 64,
        column_type: col_type,
        flags: 0,
    };
    write_packet(stream, next_seq, &encode_column_def_41(&col)).await?;
    next_seq = next_seq.wrapping_add(1);

    write_packet(stream, next_seq, &encode_eof_packet(0, status_flags)).await?;
    next_seq = next_seq.wrapping_add(1);

    write_packet(stream, next_seq, &encode_text_row(&[value])).await?;
    next_seq = next_seq.wrapping_add(1);

    write_packet(stream, next_seq, &encode_eof_packet(0, status_flags)).await?;
    stream.flush().await?;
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

#[cfg(test)]
mod tests {
    use super::MySqlServerConfig;

    #[test]
    fn alpha3_mysql_server_config_debug_redacts_require_password() {
        let cfg = MySqlServerConfig {
            require_password: Some("SuperSecretMySqlPw!".to_string()),
            ..MySqlServerConfig::default()
        };
        let rendered = format!("{cfg:?}");
        assert!(rendered.contains("[REDACTED]"));
        assert!(!rendered.contains("SuperSecretMySqlPw!"));
    }
}
