use std::collections::HashMap;

use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PG_PROTOCOL_V3: i32 = 196_608;
pub const SSL_REQUEST_CODE: i32 = 80_877_103;
pub const CANCEL_REQUEST_CODE: i32 = 80_877_102;
pub const DEFAULT_MAX_PACKET_BYTES: usize = 1024 * 1024;

#[derive(Debug, Error)]
pub enum PgWireError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("packet size {size} exceeds bound {max}")]
    PacketTooLarge { size: usize, max: usize },
    #[error("invalid packet length: {0}")]
    InvalidLength(i32),
    #[error("unsupported protocol version: {0}")]
    UnsupportedProtocol(i32),
    #[error("malformed message: {0}")]
    Malformed(String),
    #[error("connection closed")]
    Closed,
    #[error("cancel registry capacity exceeded (max {max})")]
    CapacityExceeded { max: usize },
    #[error("internal error: {0}")]
    Internal(String),
}

/// PostgreSQL Type OIDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum PgTypeOid {
    Bool = 16,
    Int8 = 20,
    Int4 = 23,
    Text = 25,
    Json = 114,
    Float8 = 701,
    Timestamp = 1114,
    Timestamptz = 1184,
    Numeric = 1700,
    Uuid = 2950,
    Jsonb = 3802,
}

impl PgTypeOid {
    pub fn from_type_name(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "bool" | "boolean" => Self::Bool,
            "int8" | "bigint" => Self::Int8,
            "int4" | "int" | "integer" => Self::Int4,
            "json" => Self::Json,
            "jsonb" => Self::Jsonb,
            "float8" | "double" => Self::Float8,
            "timestamp" | "timestamp without time zone" => Self::Timestamp,
            "timestamptz" | "timestamp with time zone" => Self::Timestamptz,
            "numeric" | "decimal" => Self::Numeric,
            "uuid" => Self::Uuid,
            _ => Self::Text,
        }
    }

    pub fn type_size(self) -> i16 {
        match self {
            Self::Bool => 1,
            Self::Int4 => 4,
            Self::Int8 | Self::Float8 | Self::Timestamp | Self::Timestamptz => 8,
            Self::Uuid => 16,
            Self::Text | Self::Numeric | Self::Json | Self::Jsonb => -1,
        }
    }
}

/// Transaction status byte in ReadyForQuery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxStatus {
    Idle = b'I' as isize,
    InTransaction = b'T' as isize,
    FailedTransaction = b'E' as isize,
}

/// Initial startup packet variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupPacket {
    SslRequest,
    CancelRequest { pid: i32, secret: i32 },
    Startup { params: HashMap<String, String> },
}

/// Frontend (client -> server) messages after startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrontendMessage {
    PasswordMessage(String),
    Query(String),
    Parse {
        stmt_name: String,
        query: String,
        param_oids: Vec<i32>,
    },
    Bind {
        portal_name: String,
        stmt_name: String,
        param_formats: Vec<i16>,
        params: Vec<Option<Vec<u8>>>,
        result_formats: Vec<i16>,
    },
    Describe {
        kind: u8,
        name: String,
    },
    Execute {
        portal_name: String,
        max_rows: i32,
    },
    Close {
        kind: u8,
        name: String,
    },
    Sync,
    Flush,
    Terminate,
}

/// Column metadata for RowDescription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDesc {
    pub name: String,
    pub table_oid: i32,
    pub attr_num: i16,
    pub type_oid: PgTypeOid,
    pub format_code: i16,
}

/// Backend (server -> client) messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendMessage {
    AuthenticationOk,
    AuthenticationCleartextPassword,
    ParameterStatus {
        name: String,
        value: String,
    },
    BackendKeyData {
        pid: i32,
        secret: i32,
    },
    ReadyForQuery(TxStatus),
    RowDescription(Vec<ColumnDesc>),
    DataRow(Vec<Option<Vec<u8>>>),
    CommandComplete(String),
    ErrorResponse {
        severity: String,
        sqlstate: String,
        message: String,
    },
    ParseComplete,
    BindComplete,
    CloseComplete,
    NoData,
    EmptyQueryResponse,
    ParameterDescription(Vec<i32>),
}

pub async fn read_startup_packet<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<StartupPacket, PgWireError> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(PgWireError::Closed),
        Err(e) => return Err(PgWireError::Io(e)),
    }
    let len = i32::from_be_bytes(len_buf);
    if len < 8 {
        return Err(PgWireError::InvalidLength(len));
    }
    let len_usize = len as usize;
    if len_usize > max_bytes {
        return Err(PgWireError::PacketTooLarge {
            size: len_usize,
            max: max_bytes,
        });
    }
    let mut body = vec![0u8; len_usize - 4];
    reader.read_exact(&mut body).await?;
    let code = i32::from_be_bytes([body[0], body[1], body[2], body[3]]);
    match code {
        SSL_REQUEST_CODE => Ok(StartupPacket::SslRequest),
        CANCEL_REQUEST_CODE => {
            if body.len() < 12 {
                return Err(PgWireError::Malformed("short CancelRequest".to_string()));
            }
            let pid = i32::from_be_bytes([body[4], body[5], body[6], body[7]]);
            let secret = i32::from_be_bytes([body[8], body[9], body[10], body[11]]);
            Ok(StartupPacket::CancelRequest { pid, secret })
        }
        PG_PROTOCOL_V3 => {
            let mut params = HashMap::new();
            let mut pos = 4usize;
            while pos < body.len() {
                if body[pos] == 0 {
                    break;
                }
                let k_end = body[pos..].iter().position(|&b| b == 0).ok_or_else(|| {
                    PgWireError::Malformed("unterminated startup key".to_string())
                })?;
                let key = String::from_utf8_lossy(&body[pos..pos + k_end]).into_owned();
                pos += k_end + 1;
                if pos >= body.len() {
                    return Err(PgWireError::Malformed("missing startup value".to_string()));
                }
                let v_end = body[pos..].iter().position(|&b| b == 0).ok_or_else(|| {
                    PgWireError::Malformed("unterminated startup value".to_string())
                })?;
                let val = String::from_utf8_lossy(&body[pos..pos + v_end]).into_owned();
                pos += v_end + 1;
                params.insert(key, val);
            }
            Ok(StartupPacket::Startup { params })
        }
        other => Err(PgWireError::UnsupportedProtocol(other)),
    }
}

pub async fn read_frontend_message<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<FrontendMessage, PgWireError> {
    let mut tag_buf = [0u8; 1];
    match reader.read_exact(&mut tag_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(PgWireError::Closed),
        Err(e) => return Err(PgWireError::Io(e)),
    }
    let tag = tag_buf[0];
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = i32::from_be_bytes(len_buf);
    if len < 4 {
        return Err(PgWireError::InvalidLength(len));
    }
    let body_len = (len as usize) - 4;
    if body_len > max_bytes {
        return Err(PgWireError::PacketTooLarge {
            size: body_len,
            max: max_bytes,
        });
    }
    let mut body = vec![0u8; body_len];
    reader.read_exact(&mut body).await?;

    match tag {
        b'p' => Ok(FrontendMessage::PasswordMessage(read_cstr_at(&body, 0)?.0)),
        b'Q' => Ok(FrontendMessage::Query(read_cstr_at(&body, 0)?.0)),
        b'P' => {
            let (stmt_name, pos) = read_cstr_at(&body, 0)?;
            let (query, mut pos) = read_cstr_at(&body, pos)?;
            let count = read_i16(&body, &mut pos)? as usize;
            let mut param_oids = Vec::with_capacity(count);
            for _ in 0..count {
                param_oids.push(read_i32(&body, &mut pos)?);
            }
            Ok(FrontendMessage::Parse {
                stmt_name,
                query,
                param_oids,
            })
        }
        b'B' => {
            let (portal_name, pos) = read_cstr_at(&body, 0)?;
            let (stmt_name, mut pos) = read_cstr_at(&body, pos)?;
            let fmt_count = read_i16(&body, &mut pos)? as usize;
            let mut param_formats = Vec::with_capacity(fmt_count);
            for _ in 0..fmt_count {
                param_formats.push(read_i16(&body, &mut pos)?);
            }
            let p_count = read_i16(&body, &mut pos)? as usize;
            let mut params = Vec::with_capacity(p_count);
            for _ in 0..p_count {
                let p_len = read_i32(&body, &mut pos)?;
                if p_len < 0 {
                    params.push(None);
                } else {
                    let ulen = p_len as usize;
                    if pos + ulen > body.len() {
                        return Err(PgWireError::Malformed("truncated bind param".to_string()));
                    }
                    params.push(Some(body[pos..pos + ulen].to_vec()));
                    pos += ulen;
                }
            }
            let rf_count = read_i16(&body, &mut pos)? as usize;
            let mut result_formats = Vec::with_capacity(rf_count);
            for _ in 0..rf_count {
                result_formats.push(read_i16(&body, &mut pos)?);
            }
            Ok(FrontendMessage::Bind {
                portal_name,
                stmt_name,
                param_formats,
                params,
                result_formats,
            })
        }
        b'D' => {
            if body.is_empty() {
                return Err(PgWireError::Malformed("empty Describe".to_string()));
            }
            let kind = body[0];
            let (name, _) = read_cstr_at(&body, 1)?;
            Ok(FrontendMessage::Describe { kind, name })
        }
        b'E' => {
            let (portal_name, mut pos) = read_cstr_at(&body, 0)?;
            let max_rows = read_i32(&body, &mut pos)?;
            Ok(FrontendMessage::Execute {
                portal_name,
                max_rows,
            })
        }
        b'C' => {
            if body.is_empty() {
                return Err(PgWireError::Malformed("empty Close".to_string()));
            }
            let kind = body[0];
            let (name, _) = read_cstr_at(&body, 1)?;
            Ok(FrontendMessage::Close { kind, name })
        }
        b'S' => Ok(FrontendMessage::Sync),
        b'H' => Ok(FrontendMessage::Flush),
        b'X' => Ok(FrontendMessage::Terminate),
        other => Err(PgWireError::Malformed(format!(
            "unknown frontend tag: {}",
            other as char
        ))),
    }
}

pub async fn write_backend_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &BackendMessage,
) -> Result<(), PgWireError> {
    let mut payload = Vec::new();
    let tag: u8 = match msg {
        BackendMessage::AuthenticationOk => {
            payload.extend_from_slice(&0i32.to_be_bytes());
            b'R'
        }
        BackendMessage::AuthenticationCleartextPassword => {
            payload.extend_from_slice(&3i32.to_be_bytes());
            b'R'
        }
        BackendMessage::ParameterStatus { name, value } => {
            payload.extend_from_slice(name.as_bytes());
            payload.push(0);
            payload.extend_from_slice(value.as_bytes());
            payload.push(0);
            b'S'
        }
        BackendMessage::BackendKeyData { pid, secret } => {
            payload.extend_from_slice(&pid.to_be_bytes());
            payload.extend_from_slice(&secret.to_be_bytes());
            b'K'
        }
        BackendMessage::ReadyForQuery(status) => {
            payload.push(*status as u8);
            b'Z'
        }
        BackendMessage::RowDescription(cols) => {
            payload.extend_from_slice(&(cols.len() as i16).to_be_bytes());
            for c in cols {
                payload.extend_from_slice(c.name.as_bytes());
                payload.push(0);
                payload.extend_from_slice(&c.table_oid.to_be_bytes());
                payload.extend_from_slice(&c.attr_num.to_be_bytes());
                payload.extend_from_slice(&(c.type_oid as i32).to_be_bytes());
                payload.extend_from_slice(&c.type_oid.type_size().to_be_bytes());
                payload.extend_from_slice(&(-1i32).to_be_bytes());
                payload.extend_from_slice(&c.format_code.to_be_bytes());
            }
            b'T'
        }
        BackendMessage::DataRow(fields) => {
            payload.extend_from_slice(&(fields.len() as i16).to_be_bytes());
            for f in fields {
                match f {
                    None => payload.extend_from_slice(&(-1i32).to_be_bytes()),
                    Some(bytes) => {
                        payload.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
                        payload.extend_from_slice(bytes);
                    }
                }
            }
            b'D'
        }
        BackendMessage::CommandComplete(tag_str) => {
            payload.extend_from_slice(tag_str.as_bytes());
            payload.push(0);
            b'C'
        }
        BackendMessage::ErrorResponse {
            severity,
            sqlstate,
            message,
        } => {
            payload.push(b'S');
            payload.extend_from_slice(severity.as_bytes());
            payload.push(0);
            payload.push(b'C');
            payload.extend_from_slice(sqlstate.as_bytes());
            payload.push(0);
            payload.push(b'M');
            payload.extend_from_slice(message.as_bytes());
            payload.push(0);
            payload.push(0);
            b'E'
        }
        BackendMessage::ParseComplete => b'1',
        BackendMessage::BindComplete => b'2',
        BackendMessage::CloseComplete => b'3',
        BackendMessage::NoData => b'n',
        BackendMessage::EmptyQueryResponse => b'I',
        BackendMessage::ParameterDescription(oids) => {
            payload.extend_from_slice(&(oids.len() as i16).to_be_bytes());
            for oid in oids {
                payload.extend_from_slice(&oid.to_be_bytes());
            }
            b't'
        }
    };

    let len = (payload.len() + 4) as i32;
    writer.write_all(&[tag]).await?;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&payload).await?;
    Ok(())
}

fn read_cstr_at(buf: &[u8], start: usize) -> Result<(String, usize), PgWireError> {
    if start > buf.len() {
        return Err(PgWireError::Malformed("cstr out of bounds".to_string()));
    }
    let end = buf[start..]
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| PgWireError::Malformed("unterminated cstr".to_string()))?;
    let s = String::from_utf8_lossy(&buf[start..start + end]).into_owned();
    Ok((s, start + end + 1))
}

fn read_i16(buf: &[u8], pos: &mut usize) -> Result<i16, PgWireError> {
    if *pos + 2 > buf.len() {
        return Err(PgWireError::Malformed("truncated i16".to_string()));
    }
    let v = i16::from_be_bytes([buf[*pos], buf[*pos + 1]]);
    *pos += 2;
    Ok(v)
}

fn read_i32(buf: &[u8], pos: &mut usize) -> Result<i32, PgWireError> {
    if *pos + 4 > buf.len() {
        return Err(PgWireError::Malformed("truncated i32".to_string()));
    }
    let v = i32::from_be_bytes([buf[*pos], buf[*pos + 1], buf[*pos + 2], buf[*pos + 3]]);
    *pos += 4;
    Ok(v)
}
