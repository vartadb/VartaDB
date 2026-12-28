use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const DEFAULT_MAX_PACKET_BYTES: usize = 1024 * 1024;
pub const CLIENT_PROTOCOL_41: u32 = 0x0000_0200;
pub const CLIENT_SECURE_CONNECTION: u32 = 0x0000_8000;
pub const CLIENT_PLUGIN_AUTH: u32 = 0x0008_0000;
pub const CLIENT_CONNECT_WITH_DB: u32 = 0x0000_0008;

#[derive(Debug, Error)]
pub enum MySqlWireError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("packet size {size} exceeds bound {max}")]
    PacketTooLarge { size: usize, max: usize },
    #[error("malformed packet: {0}")]
    Malformed(String),
    #[error("connection closed")]
    Closed,
}

/// MySQL column field types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MySqlType {
    Tiny = 0x01,
    Long = 0x03,
    Double = 0x05,
    LongLong = 0x08,
    Timestamp = 0x07,
    VarString = 0xFD,
}

impl MySqlType {
    pub fn from_varta_type(name: &str) -> Self {
        match name.to_ascii_uppercase().as_str() {
            "BOOL" | "BOOLEAN" | "TINYINT" => Self::Tiny,
            "INT" | "INT32" | "INTEGER" => Self::Long,
            "INT64" | "BIGINT" => Self::LongLong,
            "FLOAT64" | "DOUBLE" => Self::Double,
            "TIMESTAMP" => Self::Timestamp,
            _ => Self::VarString,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeV10 {
    pub server_version: String,
    pub connection_id: u32,
    pub auth_plugin_data: [u8; 20],
    pub capability_flags: u32,
    pub character_set: u8,
    pub status_flags: u16,
    pub auth_plugin_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeResponse41 {
    pub capability_flags: u32,
    pub max_packet_size: u32,
    pub character_set: u8,
    pub username: String,
    pub auth_response: Vec<u8>,
    pub database: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDef41 {
    pub schema: String,
    pub table: String,
    pub name: String,
    pub column_length: u32,
    pub column_type: MySqlType,
    pub flags: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Command {
    Quit = 0x01,
    Query = 0x03,
    Ping = 0x0E,
}

pub fn encode_lenenc_int(val: u64, out: &mut Vec<u8>) {
    if val < 251 {
        out.push(val as u8);
    } else if val < 65_536 {
        out.push(0xFC);
        out.extend_from_slice(&(val as u16).to_le_bytes());
    } else if val < 16_777_216 {
        out.push(0xFD);
        let bytes = (val as u32).to_le_bytes();
        out.extend_from_slice(&bytes[0..3]);
    } else {
        out.push(0xFE);
        out.extend_from_slice(&val.to_le_bytes());
    }
}

pub fn encode_lenenc_str(s: &str, out: &mut Vec<u8>) {
    encode_lenenc_int(s.len() as u64, out);
    out.extend_from_slice(s.as_bytes());
}

pub async fn read_packet<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<(u8, Vec<u8>), MySqlWireError> {
    let mut hdr = [0u8; 4];
    match reader.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(MySqlWireError::Closed);
        }
        Err(e) => return Err(MySqlWireError::Io(e)),
    }
    let len = (hdr[0] as usize) | ((hdr[1] as usize) << 8) | ((hdr[2] as usize) << 16);
    let seq = hdr[3];
    if len > max_bytes {
        return Err(MySqlWireError::PacketTooLarge {
            size: len,
            max: max_bytes,
        });
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    Ok((seq, body))
}

pub async fn write_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    seq: u8,
    payload: &[u8],
) -> Result<(), MySqlWireError> {
    let len = payload.len();
    let hdr = [
        (len & 0xFF) as u8,
        ((len >> 8) & 0xFF) as u8,
        ((len >> 16) & 0xFF) as u8,
        seq,
    ];
    writer.write_all(&hdr).await?;
    writer.write_all(payload).await?;
    Ok(())
}

pub fn encode_handshake_v10(h: &HandshakeV10) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.push(10); // protocol_version
    out.extend_from_slice(h.server_version.as_bytes());
    out.push(0);
    out.extend_from_slice(&h.connection_id.to_le_bytes());
    out.extend_from_slice(&h.auth_plugin_data[0..8]);
    out.push(0); // filler
    out.extend_from_slice(&(h.capability_flags as u16).to_le_bytes());
    out.push(h.character_set);
    out.extend_from_slice(&h.status_flags.to_le_bytes());
    out.extend_from_slice(&((h.capability_flags >> 16) as u16).to_le_bytes());
    out.push(21); // auth_plugin_data_len (20 + trailing 0)
    out.extend_from_slice(&[0u8; 10]); // reserved
    out.extend_from_slice(&h.auth_plugin_data[8..20]);
    out.push(0);
    out.extend_from_slice(h.auth_plugin_name.as_bytes());
    out.push(0);
    out
}

pub fn decode_handshake_response_41(buf: &[u8]) -> Result<HandshakeResponse41, MySqlWireError> {
    if buf.len() < 32 {
        return Err(MySqlWireError::Malformed(
            "HandshakeResponse41 too short".to_string(),
        ));
    }
    let capability_flags = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let max_packet_size = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let character_set = buf[8];
    let mut pos = 32usize;
    let user_end = buf[pos..]
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| MySqlWireError::Malformed("unterminated username".to_string()))?;
    let username = String::from_utf8_lossy(&buf[pos..pos + user_end]).into_owned();
    pos += user_end + 1;

    let auth_response = if pos < buf.len() {
        let auth_len = buf[pos] as usize;
        pos += 1;
        if pos + auth_len > buf.len() {
            return Err(MySqlWireError::Malformed(
                "truncated auth_response".to_string(),
            ));
        }
        let data = buf[pos..pos + auth_len].to_vec();
        pos += auth_len;
        data
    } else {
        Vec::new()
    };

    let database = if (capability_flags & CLIENT_CONNECT_WITH_DB) != 0 && pos < buf.len() {
        let db_end = buf[pos..]
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(buf.len() - pos);
        Some(String::from_utf8_lossy(&buf[pos..pos + db_end]).into_owned())
    } else {
        None
    };

    Ok(HandshakeResponse41 {
        capability_flags,
        max_packet_size,
        character_set,
        username,
        auth_response,
        database,
    })
}

pub fn encode_ok_packet(affected_rows: u64, last_insert_id: u64, status_flags: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(0x00);
    encode_lenenc_int(affected_rows, &mut out);
    encode_lenenc_int(last_insert_id, &mut out);
    out.extend_from_slice(&status_flags.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // warnings
    out
}

pub fn encode_err_packet(error_code: u16, sql_state: &str, message: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(0xFF);
    out.extend_from_slice(&error_code.to_le_bytes());
    out.push(b'#');
    let state_bytes = sql_state.as_bytes();
    for i in 0..5 {
        out.push(*state_bytes.get(i).unwrap_or(&b'0'));
    }
    out.extend_from_slice(message.as_bytes());
    out
}

pub fn encode_eof_packet(warnings: u16, status_flags: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    out.push(0xFE);
    out.extend_from_slice(&warnings.to_le_bytes());
    out.extend_from_slice(&status_flags.to_le_bytes());
    out
}

pub fn encode_column_def_41(col: &ColumnDef41) -> Vec<u8> {
    let mut out = Vec::new();
    encode_lenenc_str("def", &mut out);
    encode_lenenc_str(&col.schema, &mut out);
    encode_lenenc_str(&col.table, &mut out);
    encode_lenenc_str(&col.table, &mut out);
    encode_lenenc_str(&col.name, &mut out);
    encode_lenenc_str(&col.name, &mut out);
    out.push(0x0C); // length of fixed-length fields
    out.extend_from_slice(&45u16.to_le_bytes()); // utf8mb4
    out.extend_from_slice(&col.column_length.to_le_bytes());
    out.push(col.column_type as u8);
    out.extend_from_slice(&col.flags.to_le_bytes());
    out.push(0); // decimals
    out.extend_from_slice(&[0u8; 2]); // filler
    out
}

pub fn encode_text_row(fields: &[Option<&str>]) -> Vec<u8> {
    let mut out = Vec::new();
    for f in fields {
        match f {
            None => out.push(0xFB),
            Some(s) => encode_lenenc_str(s, &mut out),
        }
    }
    out
}
