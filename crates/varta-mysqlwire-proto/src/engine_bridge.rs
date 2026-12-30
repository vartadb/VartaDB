//! Real-engine MySQL wire v10 bridge, `caching_sha2_password` framing, and binary parameter encoding.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use varta_core::{AdmissionPermit, MemoryReservation, WorkloadClass};
use varta_engine_adapter::{
    AdapterError, AdapterQueryResult, AdapterSession, AdapterType, CancelHandle, Credentials,
    ExperimentalEngineAdapter, Params, QueryLanguage, SecretString, Value,
};
use varta_types::{ErrorCode, VartaError};

use crate::codec::{
    decode_handshake_response_41, encode_column_def_41, encode_eof_packet, encode_err_packet,
    encode_handshake_v10, encode_lenenc_int, encode_lenenc_str, encode_ok_packet, read_packet,
    write_packet, ColumnDef41, Command, HandshakeV10, MySqlType, MySqlWireError,
    CLIENT_CONNECT_WITH_DB, CLIENT_PLUGIN_AUTH, CLIENT_PROTOCOL_41, CLIENT_SECURE_CONNECTION,
};
use crate::server::{check_dialect_boundary, MySqlServerConfig};

pub const CACHING_SHA2_PLUGIN: &str = "caching_sha2_password";
pub const CACHING_SHA2_FAST_AUTH_OK: u8 = 0x03;
pub const CACHING_SHA2_FULL_AUTH_REQUIRED: u8 = 0x04;

/// Pure-Rust FIPS 180-4 SHA-256 digest (`#![forbid(unsafe_code)]`, zero external deps).
pub fn sha256_digest(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let (chunks, _) = padded.as_chunks::<64>();
    for chunk in chunks {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let off = i * 4;
            *word =
                u32::from_be_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Computes `caching_sha2_password` scramble:
/// `XOR(SHA256(password), SHA256(SHA256(SHA256(password)) || nonce))`.
pub fn caching_sha2_password_scramble(nonce: &[u8; 20], password: &str) -> [u8; 32] {
    let stage1 = sha256_digest(password.as_bytes());
    let stage2 = sha256_digest(&stage1);
    let mut challenge_input = Vec::with_capacity(52);
    challenge_input.extend_from_slice(&stage2);
    challenge_input.extend_from_slice(nonce);
    let challenge = sha256_digest(&challenge_input);

    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = stage1[i] ^ challenge[i];
    }
    out
}

/// Encodes a MySQL `AuthSwitchRequest` packet (`0xFE` || plugin_name\0 || nonce || \0).
pub fn encode_auth_switch_request(plugin: &str, nonce: &[u8; 20]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + plugin.len() + 1 + 21);
    out.push(0xFE);
    out.extend_from_slice(plugin.as_bytes());
    out.push(0x00);
    out.extend_from_slice(nonce);
    out.push(0x00);
    out
}

/// Decodes an `AuthSwitchRequest` payload into `(plugin_name, 20-byte nonce)`.
pub fn decode_auth_switch_request(payload: &[u8]) -> Result<(String, [u8; 20]), MySqlWireError> {
    if payload.first().copied() != Some(0xFE) {
        return Err(MySqlWireError::Malformed(
            "expected AuthSwitchRequest tag 0xFE".to_string(),
        ));
    }
    let rest = &payload[1..];
    let nul = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| MySqlWireError::Malformed("missing plugin NUL".to_string()))?;
    let plugin = String::from_utf8_lossy(&rest[..nul]).to_string();
    let after = &rest[nul + 1..];
    if after.len() < 20 {
        return Err(MySqlWireError::Malformed(
            "AuthSwitchRequest nonce shorter than 20 bytes".to_string(),
        ));
    }
    let mut nonce = [0u8; 20];
    nonce.copy_from_slice(&after[..20]);
    Ok((plugin, nonce))
}

/// Encodes a MySQL `AuthMoreData` packet (`0x01` || data).
pub fn encode_auth_more_data(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + data.len());
    out.push(0x01);
    out.extend_from_slice(data);
    out
}

/// Typed binary parameter value for MySQL `COM_STMT_EXECUTE`.
#[derive(Debug, Clone, PartialEq)]
pub enum BinaryParamValue {
    Null,
    Int64(i64),
    Float64(f64),
    String(String),
    Bytes(Vec<u8>),
}

/// Encodes MySQL `COM_STMT_EXECUTE` parameter block:
/// `null_bitmap || new_params_bound_flag (1) || types[] || values[]`.
pub fn encode_binary_params(params: &[BinaryParamValue]) -> Vec<u8> {
    let mut out = Vec::new();
    let bitmap_len = params.len().div_ceil(8);
    let mut bitmap = vec![0u8; bitmap_len];
    for (idx, p) in params.iter().enumerate() {
        if matches!(p, BinaryParamValue::Null) {
            bitmap[idx / 8] |= 1u8 << (idx % 8);
        }
    }
    out.extend_from_slice(&bitmap);
    out.push(1); // new_params_bound_flag

    // Type descriptors (2 bytes each: field_type + unsigned_flag)
    for p in params {
        match p {
            BinaryParamValue::Null => out.extend_from_slice(&[0x06, 0]), // MYSQL_TYPE_NULL
            BinaryParamValue::Int64(_) => out.extend_from_slice(&[MySqlType::LongLong as u8, 0]),
            BinaryParamValue::Float64(_) => out.extend_from_slice(&[MySqlType::Double as u8, 0]),
            BinaryParamValue::String(_) | BinaryParamValue::Bytes(_) => {
                out.extend_from_slice(&[MySqlType::VarString as u8, 0])
            }
        }
    }

    // Non-null values
    for p in params {
        match p {
            BinaryParamValue::Null => {}
            BinaryParamValue::Int64(v) => out.extend_from_slice(&v.to_le_bytes()),
            BinaryParamValue::Float64(v) => out.extend_from_slice(&v.to_le_bytes()),
            BinaryParamValue::String(s) => {
                encode_lenenc_str(s, &mut out);
            }
            BinaryParamValue::Bytes(b) => {
                encode_lenenc_int(b.len() as u64, &mut out);
                out.extend_from_slice(b);
            }
        }
    }

    out
}

/// Decodes MySQL `COM_STMT_EXECUTE` binary parameter block for `param_count` parameters.
pub fn decode_binary_params(
    payload: &[u8],
    param_count: usize,
) -> Result<Vec<BinaryParamValue>, MySqlWireError> {
    let bitmap_len = param_count.div_ceil(8);
    if payload.len() < bitmap_len + 1 {
        return Err(MySqlWireError::Malformed(
            "binary params truncated before bound flag".to_string(),
        ));
    }
    let bitmap = &payload[..bitmap_len];
    let bound_flag = payload[bitmap_len];
    if bound_flag != 1 {
        return Err(MySqlWireError::Malformed(
            "new_params_bound_flag != 1 not supported".to_string(),
        ));
    }
    let mut pos = bitmap_len + 1;
    let types_len = param_count * 2;
    if payload.len() < pos + types_len {
        return Err(MySqlWireError::Malformed(
            "binary param types truncated".to_string(),
        ));
    }
    let types = &payload[pos..pos + types_len];
    pos += types_len;

    let mut out = Vec::with_capacity(param_count);
    for i in 0..param_count {
        let is_null = (bitmap[i / 8] & (1u8 << (i % 8))) != 0;
        let ty = types[i * 2];
        if is_null || ty == 0x06 {
            out.push(BinaryParamValue::Null);
            continue;
        }
        if ty == MySqlType::LongLong as u8 {
            if payload.len() < pos + 8 {
                return Err(MySqlWireError::Malformed(
                    "truncated LONGLONG param".to_string(),
                ));
            }
            let v = i64::from_le_bytes(
                payload[pos..pos + 8]
                    .try_into()
                    .map_err(|_| MySqlWireError::Malformed("bad i64".to_string()))?,
            );
            pos += 8;
            out.push(BinaryParamValue::Int64(v));
        } else if ty == MySqlType::Double as u8 {
            if payload.len() < pos + 8 {
                return Err(MySqlWireError::Malformed(
                    "truncated DOUBLE param".to_string(),
                ));
            }
            let v = f64::from_le_bytes(
                payload[pos..pos + 8]
                    .try_into()
                    .map_err(|_| MySqlWireError::Malformed("bad f64".to_string()))?,
            );
            pos += 8;
            out.push(BinaryParamValue::Float64(v));
        } else if ty == MySqlType::VarString as u8 {
            let (len, adv) = decode_lenenc_int(&payload[pos..])?;
            pos += adv;
            if payload.len() < pos + len {
                return Err(MySqlWireError::Malformed(
                    "truncated VAR_STRING param".to_string(),
                ));
            }
            let s = String::from_utf8_lossy(&payload[pos..pos + len]).to_string();
            pos += len;
            out.push(BinaryParamValue::String(s));
        } else {
            return Err(MySqlWireError::Malformed(format!(
                "unsupported binary param type 0x{ty:02X}"
            )));
        }
    }

    Ok(out)
}

fn decode_lenenc_int(buf: &[u8]) -> Result<(usize, usize), MySqlWireError> {
    let first = *buf
        .first()
        .ok_or_else(|| MySqlWireError::Malformed("empty lenenc int".to_string()))?;
    match first {
        0..=0xFA => Ok((first as usize, 1)),
        0xFC if buf.len() >= 3 => Ok((u16::from_le_bytes([buf[1], buf[2]]) as usize, 3)),
        0xFD if buf.len() >= 4 => Ok((u32::from_le_bytes([buf[1], buf[2], buf[3], 0]) as usize, 4)),
        _ => Err(MySqlWireError::Malformed("invalid lenenc int".to_string())),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn map_adapter_type_to_mysql(ty: AdapterType) -> MySqlType {
    match ty {
        AdapterType::Bool => MySqlType::Tiny,
        AdapterType::Int64 => MySqlType::LongLong,
        AdapterType::Float64 => MySqlType::Double,
        _ => MySqlType::VarString,
    }
}

fn value_to_mysql_text(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::JsonNull => Some("null".to_string()),
        Value::Bool(b) => Some(if *b { "1".to_string() } else { "0".to_string() }),
        Value::Int(i) => Some(i.to_string()),
        Value::Float(f) => Some(f.get().to_string()),
        Value::Decimal(d) => Some(d.to_string()),
        Value::Timestamp(t) => Some(t.as_nanos().to_string()),
        Value::String(s) => Some(s.clone()),
        Value::Bytes(b) => Some(format!(
            "0x{}",
            b.iter().map(|x| format!("{x:02x}")).collect::<String>()
        )),
        Value::Array(_) | Value::Object(_) => Some(format!("{val:?}")),
    }
}

#[derive(Debug, Default)]
pub struct MysqlCancelRegistry {
    next_id: AtomicU32,
    flags: StdMutex<HashMap<u32, Arc<AtomicBool>>>,
    active_handles: StdMutex<HashMap<u32, CancelHandle>>,
}

impl MysqlCancelRegistry {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU32::new(1),
            flags: StdMutex::new(HashMap::new()),
            active_handles: StdMutex::new(HashMap::new()),
        }
    }

    pub fn register(&self) -> (u32, Arc<AtomicBool>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let flag = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.flags.lock() {
            guard.insert(id, Arc::clone(&flag));
        }
        (id, flag)
    }

    pub fn set_active_handle(&self, id: u32, handle: CancelHandle) {
        if let Ok(mut guard) = self.active_handles.lock() {
            guard.insert(id, handle);
        }
    }

    pub fn clear_active_handle(&self, id: u32) {
        if let Ok(mut guard) = self.active_handles.lock() {
            guard.remove(&id);
        }
    }

    pub fn cancel(&self, id: u32) -> bool {
        let found = if let Ok(guard) = self.flags.lock() {
            if let Some(flag) = guard.get(&id) {
                flag.store(true, Ordering::SeqCst);
                true
            } else {
                false
            }
        } else {
            false
        };
        if found {
            if let Ok(guard) = self.active_handles.lock() {
                if let Some(handle) = guard.get(&id) {
                    handle.cancel();
                }
            }
        }
        found
    }

    pub fn unregister(&self, id: u32) {
        if let Ok(mut guard) = self.flags.lock() {
            guard.remove(&id);
        }
        self.clear_active_handle(id);
    }
}

#[derive(Clone)]
struct MysqlCancelCtx {
    cancels: Arc<MysqlCancelRegistry>,
    conn_id: u32,
    cancel_flag: Arc<AtomicBool>,
}

struct ActiveMysqlCancelGuard {
    cancels: Arc<MysqlCancelRegistry>,
    conn_id: u32,
}

impl Drop for ActiveMysqlCancelGuard {
    fn drop(&mut self) {
        self.cancels.clear_active_handle(self.conn_id);
    }
}

fn map_mysql_varta_err(err: &VartaError) -> (u16, &'static str) {
    match err.code {
        ErrorCode::Cancelled | ErrorCode::DeadlineExceeded => (1317, "HY000"),
        ErrorCode::ResourceLimit => (1040, "08004"),
        _ => (1105, err.sqlstate()),
    }
}

fn map_mysql_adapter_err(err: &AdapterError) -> (u16, &'static str) {
    match err.error_code() {
        ErrorCode::Cancelled | ErrorCode::DeadlineExceeded => (1317, "HY000"),
        ErrorCode::ResourceLimit => (1040, "08004"),
        _ => (1105, err.sqlstate()),
    }
}

fn estimate_mysql_memory_bytes(sql: &str) -> u64 {
    (sql.len() as u64).max(1024)
}

async fn admit_mysql_query(
    session: &AdapterSession,
    sql: &str,
) -> Result<(AdmissionPermit, MemoryReservation), VartaError> {
    let gov = session.engine().governor();
    let permit = gov.admit(WorkloadClass::Interactive).await?;
    let mem = gov.try_reserve_memory(estimate_mysql_memory_bytes(sql))?;
    Ok((permit, mem))
}

async fn handle_mysql_engine_conn(
    mut stream: TcpStream,
    config: MySqlServerConfig,
    adapter: ExperimentalEngineAdapter,
    fallback_creds: Credentials,
    cancels: Arc<MysqlCancelRegistry>,
) -> Result<(), MySqlWireError> {
    let (conn_id, cancel_flag) = cancels.register();
    let cancel_ctx = MysqlCancelCtx {
        cancels: Arc::clone(&cancels),
        conn_id,
        cancel_flag,
    };
    let nonce = *b"varta-sha2-nonce-001";
    let caps =
        CLIENT_PROTOCOL_41 | CLIENT_SECURE_CONNECTION | CLIENT_CONNECT_WITH_DB | CLIENT_PLUGIN_AUTH;
    let hs = HandshakeV10 {
        server_version: "8.0.36-varta-engine".to_string(),
        connection_id: conn_id,
        auth_plugin_data: nonce,
        capability_flags: caps,
        character_set: 45,
        status_flags: 0x0002,
        auth_plugin_name: CACHING_SHA2_PLUGIN.to_string(),
    };
    write_packet(&mut stream, 0, &encode_handshake_v10(&hs)).await?;
    stream.flush().await?;

    let (_seq, auth_pkt) = read_packet(&mut stream, config.max_packet_bytes).await?;
    let resp = decode_handshake_response_41(&auth_pkt)?;

    if resp.username.is_empty() {
        let err = encode_err_packet(1045, "28000", "Access denied: username is required");
        write_packet(&mut stream, 2, &err).await?;
        stream.flush().await?;
        cancels.unregister(conn_id);
        return Ok(());
    }

    if let Some(ref expected_pw) = config.require_password {
        let expected = caching_sha2_password_scramble(&nonce, expected_pw);
        if resp.auth_response.is_empty() || !constant_time_eq(&resp.auth_response, &expected) {
            let err = encode_err_packet(1045, "28000", "Access denied for user");
            write_packet(&mut stream, 2, &err).await?;
            stream.flush().await?;
            cancels.unregister(conn_id);
            return Ok(());
        }
        write_packet(
            &mut stream,
            2,
            &encode_auth_more_data(&[CACHING_SHA2_FAST_AUTH_OK]),
        )
        .await?;
        write_packet(&mut stream, 3, &encode_ok_packet(0, 0, 0x0002)).await?;
    } else if !resp.auth_response.is_empty() {
        write_packet(
            &mut stream,
            2,
            &encode_auth_more_data(&[CACHING_SHA2_FAST_AUTH_OK]),
        )
        .await?;
        write_packet(&mut stream, 3, &encode_ok_packet(0, 0, 0x0002)).await?;
    } else {
        write_packet(&mut stream, 2, &encode_ok_packet(0, 0, 0x0002)).await?;
    }
    stream.flush().await?;

    let creds = if resp.username == fallback_creds.username {
        fallback_creds.clone()
    } else {
        Credentials {
            username: resp.username,
            password: SecretString::new(String::new()),
        }
    };
    let db = resp.database.as_deref();
    let mut session = match adapter.open_session(creds, db, None).await {
        Ok(s) => s,
        Err(err) => {
            let (code, state) = if err.error_code() == ErrorCode::ResourceLimit {
                (1040, "08004")
            } else {
                (1045, err.sqlstate())
            };
            let pkt = encode_err_packet(code, state, &err.to_string());
            write_packet(&mut stream, 4, &pkt).await?;
            stream.flush().await?;
            cancels.unregister(conn_id);
            return Ok(());
        }
    };

    loop {
        let (seq, pkt) = match read_packet(&mut stream, config.max_packet_bytes).await {
            Ok(p) => p,
            Err(MySqlWireError::Closed) => break,
            Err(MySqlWireError::Io(ref e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(e) => return Err(e),
        };
        let mut next_seq = seq.wrapping_add(1);
        let cmd_byte = pkt.first().copied().unwrap_or(0);

        if cmd_byte == Command::Quit as u8 {
            break;
        } else if cmd_byte == 0x02 {
            // COM_INIT_DB
            write_packet(&mut stream, next_seq, &encode_ok_packet(0, 0, 0x0002)).await?;
        } else if cmd_byte == Command::Ping as u8 {
            write_packet(&mut stream, next_seq, &encode_ok_packet(0, 0, 0x0002)).await?;
        } else if cmd_byte == 0x1B {
            // COM_SET_OPTION
            write_packet(&mut stream, next_seq, &encode_eof_packet(0, 0x0002)).await?;
        } else if cmd_byte == 0x0C {
            // COM_PROCESS_KILL
            if pkt.len() >= 5 {
                let target_id = u32::from_le_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
                if cancels.cancel(target_id) {
                    write_packet(&mut stream, next_seq, &encode_ok_packet(0, 0, 0x0002)).await?;
                } else {
                    let err = encode_err_packet(1094, "HY000", "Unknown thread id");
                    write_packet(&mut stream, next_seq, &err).await?;
                }
            } else {
                let err = encode_err_packet(1094, "HY000", "Invalid COM_PROCESS_KILL payload");
                write_packet(&mut stream, next_seq, &err).await?;
            }
        } else if cmd_byte == Command::Query as u8 {
            let sql = String::from_utf8_lossy(&pkt[1..]).to_string();
            if let Err((code, state, reason)) = check_dialect_boundary(&sql) {
                let err = encode_err_packet(code, state, &reason);
                write_packet(&mut stream, next_seq, &err).await?;
            } else {
                dispatch_mysql_sql(&mut stream, &mut session, &sql, &mut next_seq, &cancel_ctx)
                    .await?;
            }
        } else {
            let err = encode_err_packet(
                1047,
                "08S01",
                &format!("unsupported command 0x{cmd_byte:02X}"),
            );
            write_packet(&mut stream, next_seq, &err).await?;
        }
        stream.flush().await?;
    }

    cancels.unregister(conn_id);
    let _ = session.logout();
    Ok(())
}

async fn dispatch_mysql_sql(
    stream: &mut TcpStream,
    session: &mut AdapterSession,
    raw_sql: &str,
    seq: &mut u8,
    cancel_ctx: &MysqlCancelCtx,
) -> Result<(), MySqlWireError> {
    let trimmed = raw_sql.trim().trim_end_matches(';').trim();
    let upper = trimmed.to_ascii_uppercase();

    if let Some(rest) = upper
        .strip_prefix("KILL QUERY ")
        .or_else(|| upper.strip_prefix("KILL "))
    {
        if let Ok(target_id) = rest.trim().parse::<u32>() {
            if cancel_ctx.cancels.cancel(target_id) {
                write_packet(stream, *seq, &encode_ok_packet(0, 0, 0x0002)).await?;
            } else {
                write_packet(
                    stream,
                    *seq,
                    &encode_err_packet(1094, "HY000", "Unknown thread id"),
                )
                .await?;
            }
            return Ok(());
        }
    }

    if upper == "BEGIN" || upper == "START TRANSACTION" {
        match session.begin(None) {
            Ok(_) => {
                write_packet(stream, *seq, &encode_ok_packet(0, 0, 0x0001)).await?;
            }
            Err(err) => {
                write_packet(
                    stream,
                    *seq,
                    &encode_err_packet(1105, err.sqlstate(), &err.to_string()),
                )
                .await?;
            }
        }
        return Ok(());
    }
    if upper == "COMMIT" {
        match session.commit().await {
            Ok(_) => {
                write_packet(stream, *seq, &encode_ok_packet(0, 0, 0x0002)).await?;
            }
            Err(err) => {
                write_packet(
                    stream,
                    *seq,
                    &encode_err_packet(1105, err.sqlstate(), &err.to_string()),
                )
                .await?;
            }
        }
        return Ok(());
    }
    if upper == "ROLLBACK" {
        match session.rollback() {
            Ok(()) => {
                write_packet(stream, *seq, &encode_ok_packet(0, 0, 0x0002)).await?;
            }
            Err(err) => {
                write_packet(
                    stream,
                    *seq,
                    &encode_err_packet(1105, err.sqlstate(), &err.to_string()),
                )
                .await?;
            }
        }
        return Ok(());
    }

    if upper.starts_with("SET ") || upper.starts_with("USE ") {
        write_packet(stream, *seq, &encode_ok_packet(0, 0, 0x0002)).await?;
        return Ok(());
    }
    if upper.starts_with("SELECT @@") || upper == "SELECT DATABASE()" || upper == "SELECT VERSION()"
    {
        return send_mysql_session_select(stream, session, trimmed, seq).await;
    }
    if upper.starts_with("SHOW VARIABLES")
        || upper.starts_with("SHOW SESSION VARIABLES")
        || upper.starts_with("SHOW GLOBAL VARIABLES")
    {
        return send_mysql_show_variables(stream, session, trimmed, seq).await;
    }
    if upper.starts_with("SHOW COLLATION")
        || upper.starts_with("SHOW CHARACTER SET")
        || upper.starts_with("SHOW WARNINGS")
        || upper.starts_with("SHOW ERRORS")
    {
        let cols: &[(&str, MySqlType)] =
            if upper.starts_with("SHOW WARNINGS") || upper.starts_with("SHOW ERRORS") {
                &[
                    ("Level", MySqlType::VarString),
                    ("Code", MySqlType::Long),
                    ("Message", MySqlType::VarString),
                ]
            } else {
                &[
                    ("Variable_name", MySqlType::VarString),
                    ("Value", MySqlType::VarString),
                ]
            };
        return send_mysql_text_rows(stream, session.current_database(), seq, cols, &[]).await;
    }

    let (_permit, _mem_res) = match admit_mysql_query(session, raw_sql).await {
        Ok(res) => res,
        Err(err) => {
            let (code, state) = map_mysql_varta_err(&err);
            write_packet(
                stream,
                *seq,
                &encode_err_packet(code, state, &err.to_string()),
            )
            .await?;
            return Ok(());
        }
    };

    let cancel_handle = CancelHandle::new();
    if cancel_ctx.cancel_flag.swap(false, Ordering::SeqCst) {
        cancel_handle.cancel();
    }
    cancel_ctx
        .cancels
        .set_active_handle(cancel_ctx.conn_id, cancel_handle.clone());
    let _cancel_guard = ActiveMysqlCancelGuard {
        cancels: Arc::clone(&cancel_ctx.cancels),
        conn_id: cancel_ctx.conn_id,
    };

    match session
        .execute_with_cancel(
            raw_sql,
            Params::new(),
            QueryLanguage::Sql,
            None,
            Some(&cancel_handle),
        )
        .await
    {
        Ok(AdapterQueryResult::Rows { columns, rows, .. }) => {
            let mut cnt = Vec::new();
            encode_lenenc_int(columns.len().max(1) as u64, &mut cnt);
            write_packet(stream, *seq, &cnt).await?;
            *seq = seq.wrapping_add(1);

            if columns.is_empty() {
                let def = ColumnDef41 {
                    schema: session.current_database().to_string(),
                    table: String::new(),
                    name: "result".to_string(),
                    column_length: 64,
                    column_type: MySqlType::VarString,
                    flags: 0,
                };
                write_packet(stream, *seq, &encode_column_def_41(&def)).await?;
                *seq = seq.wrapping_add(1);
            } else {
                for col in &columns {
                    let def = ColumnDef41 {
                        schema: session.current_database().to_string(),
                        table: String::new(),
                        name: col.name.clone(),
                        column_length: 64,
                        column_type: map_adapter_type_to_mysql(col.data_type),
                        flags: 0,
                    };
                    write_packet(stream, *seq, &encode_column_def_41(&def)).await?;
                    *seq = seq.wrapping_add(1);
                }
            }

            write_packet(stream, *seq, &encode_eof_packet(0, 0x0002)).await?;
            *seq = seq.wrapping_add(1);

            for row in rows {
                let mut row_buf = Vec::new();
                for col in &columns {
                    match row.get(&col.name).and_then(value_to_mysql_text) {
                        Some(s) => encode_lenenc_str(&s, &mut row_buf),
                        None => row_buf.push(0xFB), // MySQL NULL in text resultset
                    }
                }
                write_packet(stream, *seq, &row_buf).await?;
                *seq = seq.wrapping_add(1);
            }

            write_packet(stream, *seq, &encode_eof_packet(0, 0x0002)).await?;
        }
        Ok(AdapterQueryResult::Mutated { affected }) => {
            write_packet(stream, *seq, &encode_ok_packet(affected as u64, 0, 0x0002)).await?;
        }
        Ok(AdapterQueryResult::Explain { plan }) => {
            let mut cnt = Vec::new();
            encode_lenenc_int(1, &mut cnt);
            write_packet(stream, *seq, &cnt).await?;
            *seq = seq.wrapping_add(1);
            let def = ColumnDef41 {
                schema: session.current_database().to_string(),
                table: String::new(),
                name: "EXPLAIN".to_string(),
                column_length: 256,
                column_type: MySqlType::VarString,
                flags: 0,
            };
            write_packet(stream, *seq, &encode_column_def_41(&def)).await?;
            *seq = seq.wrapping_add(1);
            write_packet(stream, *seq, &encode_eof_packet(0, 0x0002)).await?;
            *seq = seq.wrapping_add(1);
            let mut row_buf = Vec::new();
            encode_lenenc_str(&plan, &mut row_buf);
            write_packet(stream, *seq, &row_buf).await?;
            *seq = seq.wrapping_add(1);
            write_packet(stream, *seq, &encode_eof_packet(0, 0x0002)).await?;
        }
        Err(err) => {
            let (code, state) = map_mysql_adapter_err(&err);
            write_packet(
                stream,
                *seq,
                &encode_err_packet(code, state, &err.to_string()),
            )
            .await?;
        }
    }

    Ok(())
}

async fn send_mysql_text_rows(
    stream: &mut TcpStream,
    schema: &str,
    seq: &mut u8,
    columns: &[(&str, MySqlType)],
    rows: &[Vec<Option<String>>],
) -> Result<(), MySqlWireError> {
    let mut cnt = Vec::new();
    encode_lenenc_int(columns.len().max(1) as u64, &mut cnt);
    write_packet(stream, *seq, &cnt).await?;
    *seq = seq.wrapping_add(1);

    for &(name, ty) in columns {
        let def = ColumnDef41 {
            schema: schema.to_string(),
            table: String::new(),
            name: name.to_string(),
            column_length: 128,
            column_type: ty,
            flags: 0,
        };
        write_packet(stream, *seq, &encode_column_def_41(&def)).await?;
        *seq = seq.wrapping_add(1);
    }

    write_packet(stream, *seq, &encode_eof_packet(0, 0x0002)).await?;
    *seq = seq.wrapping_add(1);

    for row in rows {
        let mut row_buf = Vec::new();
        for cell in row {
            match cell {
                Some(s) => encode_lenenc_str(s, &mut row_buf),
                None => row_buf.push(0xFB),
            }
        }
        write_packet(stream, *seq, &row_buf).await?;
        *seq = seq.wrapping_add(1);
    }

    write_packet(stream, *seq, &encode_eof_packet(0, 0x0002)).await?;
    Ok(())
}

fn resolve_mysql_sysvar(var_name: &str) -> String {
    let clean = var_name
        .trim()
        .trim_start_matches("@@")
        .trim_start_matches("GLOBAL.")
        .trim_start_matches("SESSION.")
        .trim_start_matches("global.")
        .trim_start_matches("session.")
        .to_ascii_lowercase();
    match clean.as_str() {
        "version_comment" => "VartaDB".to_string(),
        "version" => "8.0.36-varta-engine".to_string(),
        "max_allowed_packet" => "16777216".to_string(),
        "autocommit" => "1".to_string(),
        "transaction_isolation" | "tx_isolation" => "SERIALIZABLE".to_string(),
        "character_set_client"
        | "character_set_connection"
        | "character_set_results"
        | "character_set_server" => "utf8mb4".to_string(),
        "collation_connection" | "collation_server" => "utf8mb4_general_ci".to_string(),
        "sql_mode" => "STRICT_TRANS_TABLES".to_string(),
        "net_write_timeout" | "net_read_timeout" | "wait_timeout" => "28800".to_string(),
        _ => String::new(),
    }
}

async fn send_mysql_session_select(
    stream: &mut TcpStream,
    session: &AdapterSession,
    trimmed: &str,
    seq: &mut u8,
) -> Result<(), MySqlWireError> {
    let upper = trimmed.to_ascii_uppercase();
    if upper == "SELECT DATABASE()" {
        return send_mysql_text_rows(
            stream,
            session.current_database(),
            seq,
            &[("DATABASE()", MySqlType::VarString)],
            &[vec![Some(session.current_database().to_string())]],
        )
        .await;
    }
    if upper == "SELECT VERSION()" {
        return send_mysql_text_rows(
            stream,
            session.current_database(),
            seq,
            &[("VERSION()", MySqlType::VarString)],
            &[vec![Some("8.0.36-varta-engine".to_string())]],
        )
        .await;
    }
    let body = trimmed.get(6..).unwrap_or("").trim();
    let body_no_limit = match body.to_ascii_uppercase().find(" LIMIT ") {
        Some(idx) => body[..idx].trim(),
        None => body,
    };
    let mut cols = Vec::new();
    let mut vals = Vec::new();
    for part in body_no_limit.split(',') {
        let p = part.trim();
        let p_upper = p.to_ascii_uppercase();
        let (expr, col_name) = if let Some(as_idx) = p_upper.find(" AS ") {
            (p[..as_idx].trim(), p[as_idx + 4..].trim())
        } else {
            (p, p)
        };
        cols.push((col_name, MySqlType::VarString));
        vals.push(Some(resolve_mysql_sysvar(expr)));
    }
    send_mysql_text_rows(stream, session.current_database(), seq, &cols, &[vals]).await
}

async fn send_mysql_show_variables(
    stream: &mut TcpStream,
    session: &AdapterSession,
    trimmed: &str,
    seq: &mut u8,
) -> Result<(), MySqlWireError> {
    let vars = [
        ("max_allowed_packet", "16777216"),
        ("character_set_client", "utf8mb4"),
        ("character_set_connection", "utf8mb4"),
        ("character_set_results", "utf8mb4"),
        ("collation_connection", "utf8mb4_general_ci"),
        ("sql_mode", "STRICT_TRANS_TABLES"),
        ("transaction_isolation", "SERIALIZABLE"),
        ("autocommit", "ON"),
        ("version_comment", "VartaDB"),
    ];
    let upper = trimmed.to_ascii_uppercase();
    let like_filter = upper.find(" LIKE ").map(|idx| {
        trimmed[idx + 6..]
            .trim()
            .trim_matches('\'')
            .trim_matches('"')
            .trim_end_matches('%')
            .to_ascii_lowercase()
    });
    let rows: Vec<Vec<Option<String>>> = vars
        .iter()
        .filter(|(k, _)| match &like_filter {
            Some(pat) => k.starts_with(pat.as_str()),
            None => true,
        })
        .map(|(k, v)| vec![Some((*k).to_string()), Some((*v).to_string())])
        .collect();
    send_mysql_text_rows(
        stream,
        session.current_database(),
        seq,
        &[
            ("Variable_name", MySqlType::VarString),
            ("Value", MySqlType::VarString),
        ],
        &rows,
    )
    .await
}

/// Spawns a loopback MySQL v10 wire server backed by a real [`ExperimentalEngineAdapter`].
pub async fn spawn_loopback_server_with_adapter(
    config: MySqlServerConfig,
    adapter: ExperimentalEngineAdapter,
    default_creds: Credentials,
) -> Result<(SocketAddr, JoinHandle<()>), MySqlWireError> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let cancels = Arc::new(MysqlCancelRegistry::new());
    let handle = tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            let cfg = config.clone();
            let adp = adapter.clone();
            let creds = default_creds.clone();
            let c = Arc::clone(&cancels);
            tokio::spawn(async move {
                let _ = handle_mysql_engine_conn(stream, cfg, adp, creds, c).await;
            });
        }
    });
    Ok((addr, handle))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use varta_engine_adapter::EncryptionKey;

    use super::*;

    #[test]
    fn caching_sha2_password_framing_and_scramble_roundtrip() {
        let nonce = *b"12345678901234567890";
        let scramble = caching_sha2_password_scramble(&nonce, "s3cr3t-varta");
        assert_eq!(scramble.len(), 32);
        assert_ne!(scramble, [0u8; 32]);

        let sw = encode_auth_switch_request(CACHING_SHA2_PLUGIN, &nonce);
        let (plugin, decoded_nonce) = decode_auth_switch_request(&sw).expect("decode switch");
        assert_eq!(plugin, CACHING_SHA2_PLUGIN);
        assert_eq!(decoded_nonce, nonce);

        let more = encode_auth_more_data(&[CACHING_SHA2_FAST_AUTH_OK]);
        assert_eq!(more, vec![0x01, 0x03]);
    }

    #[test]
    fn binary_parameter_encoding_and_decoding_roundtrip() {
        let params = vec![
            BinaryParamValue::Int64(42),
            BinaryParamValue::Null,
            BinaryParamValue::Float64(3.5),
            BinaryParamValue::String("jakarta".to_string()),
        ];
        let encoded = encode_binary_params(&params);
        let decoded = decode_binary_params(&encoded, params.len()).expect("decode params");
        assert_eq!(decoded, params);
    }

    #[tokio::test]
    async fn mysqlwire_real_engine_caching_sha2_auth_and_crud() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x42; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("mysql-pass".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let cfg = MySqlServerConfig {
            require_password: Some("mysql-pass".to_string()),
            ..MySqlServerConfig::default()
        };
        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, handle) = spawn_loopback_server_with_adapter(cfg, adapter, creds)
            .await
            .expect("spawn");

        let mut stream = TcpStream::connect(addr).await.expect("connect");
        let (_seq, hs) = read_packet(&mut stream, 1024 * 1024).await.expect("hs");
        assert!(String::from_utf8_lossy(&hs).contains(CACHING_SHA2_PLUGIN));

        let nonce = *b"varta-sha2-nonce-001";
        let scramble = caching_sha2_password_scramble(&nonce, "mysql-pass");

        let mut resp = Vec::new();
        let caps = CLIENT_PROTOCOL_41
            | CLIENT_SECURE_CONNECTION
            | CLIENT_CONNECT_WITH_DB
            | CLIENT_PLUGIN_AUTH;
        resp.extend_from_slice(&caps.to_le_bytes());
        resp.extend_from_slice(&(16 * 1024 * 1024u32).to_le_bytes());
        resp.push(45);
        resp.extend_from_slice(&[0u8; 23]);
        resp.extend_from_slice(b"owner\0");
        resp.push(32);
        resp.extend_from_slice(&scramble);
        resp.extend_from_slice(b"default\0");
        resp.extend_from_slice(CACHING_SHA2_PLUGIN.as_bytes());
        resp.push(0);
        write_packet(&mut stream, 1, &resp)
            .await
            .expect("write auth");
        stream.flush().await.expect("flush");

        let (_, more) = read_packet(&mut stream, 1024 * 1024).await.expect("more");
        assert_eq!(more, vec![0x01, CACHING_SHA2_FAST_AUTH_OK]);
        let (_, ok) = read_packet(&mut stream, 1024 * 1024).await.expect("ok");
        assert_eq!(ok[0], 0x00);

        // CREATE TABLE + INSERT + SELECT via real varta-core
        let mut q1 = vec![0x03];
        q1.extend_from_slice(b"CREATE TABLE my_t (_id TEXT PRIMARY KEY, qty BIGINT);");
        write_packet(&mut stream, 0, &q1).await.expect("q1");
        stream.flush().await.expect("flush");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.unwrap().1[0],
            0x00
        );

        let mut q2 = vec![0x03];
        q2.extend_from_slice(b"INSERT INTO my_t (_id, qty) VALUES ('sku1', 7);");
        write_packet(&mut stream, 0, &q2).await.expect("q2");
        stream.flush().await.expect("flush");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.unwrap().1[0],
            0x00
        );

        let mut q3 = vec![0x03];
        q3.extend_from_slice(b"SELECT _id, qty FROM my_t;");
        write_packet(&mut stream, 0, &q3).await.expect("q3");
        stream.flush().await.expect("flush");
        let (_, cnt) = read_packet(&mut stream, 1024 * 1024).await.expect("cnt");
        assert_eq!(cnt, vec![2]);
        let _col1 = read_packet(&mut stream, 1024 * 1024).await.expect("col1");
        let _col2 = read_packet(&mut stream, 1024 * 1024).await.expect("col2");
        let (_, eof1) = read_packet(&mut stream, 1024 * 1024).await.expect("eof1");
        assert_eq!(eof1[0], 0xFE);
        let (_, row) = read_packet(&mut stream, 1024 * 1024).await.expect("row");
        assert!(String::from_utf8_lossy(&row).contains("sku1"));
        let (_, eof2) = read_packet(&mut stream, 1024 * 1024).await.expect("eof2");
        assert_eq!(eof2[0], 0xFE);

        // Session commands: COM_INIT_DB (0x02), COM_SET_OPTION (0x1B), SELECT @@version_comment, SHOW VARIABLES
        write_packet(&mut stream, 0, &[0x02, b'd', b'e', b'f'])
            .await
            .expect("init_db");
        stream.flush().await.expect("flush");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.unwrap().1[0],
            0x00
        );

        write_packet(&mut stream, 0, &[0x1B, 0x00, 0x00])
            .await
            .expect("set_option");
        stream.flush().await.expect("flush");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.unwrap().1[0],
            0xFE
        );

        let mut q_sys = vec![0x03];
        q_sys.extend_from_slice(b"SELECT @@version_comment LIMIT 1");
        write_packet(&mut stream, 0, &q_sys).await.expect("q_sys");
        stream.flush().await.expect("flush");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.unwrap().1,
            vec![1]
        );
        let _col = read_packet(&mut stream, 1024 * 1024).await.expect("col");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.unwrap().1[0],
            0xFE
        );
        let (_, sys_row) = read_packet(&mut stream, 1024 * 1024)
            .await
            .expect("sys_row");
        assert!(String::from_utf8_lossy(&sys_row).contains("VartaDB"));
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.unwrap().1[0],
            0xFE
        );

        let mut q_vars = vec![0x03];
        q_vars.extend_from_slice(b"SHOW VARIABLES LIKE 'max_allowed_packet'");
        write_packet(&mut stream, 0, &q_vars).await.expect("q_vars");
        stream.flush().await.expect("flush");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.unwrap().1,
            vec![2]
        );
        let _c1 = read_packet(&mut stream, 1024 * 1024).await.expect("c1");
        let _c2 = read_packet(&mut stream, 1024 * 1024).await.expect("c2");
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.unwrap().1[0],
            0xFE
        );
        let (_, var_row) = read_packet(&mut stream, 1024 * 1024)
            .await
            .expect("var_row");
        assert!(String::from_utf8_lossy(&var_row).contains("16777216"));
        assert_eq!(
            read_packet(&mut stream, 1024 * 1024).await.unwrap().1[0],
            0xFE
        );

        handle.abort();
    }

    async fn send_handshake_auth(
        addr: SocketAddr,
        username: &str,
        auth_response: &[u8],
    ) -> Vec<u8> {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        let (_seq, _hs) = read_packet(&mut stream, 1024 * 1024).await.expect("hs");

        let mut resp = Vec::new();
        let caps = CLIENT_PROTOCOL_41
            | CLIENT_SECURE_CONNECTION
            | CLIENT_CONNECT_WITH_DB
            | CLIENT_PLUGIN_AUTH;
        resp.extend_from_slice(&caps.to_le_bytes());
        resp.extend_from_slice(&(16 * 1024 * 1024u32).to_le_bytes());
        resp.push(45);
        resp.extend_from_slice(&[0u8; 23]);
        resp.extend_from_slice(username.as_bytes());
        resp.push(0);
        resp.push(auth_response.len() as u8);
        resp.extend_from_slice(auth_response);
        resp.extend_from_slice(b"default\0");
        resp.extend_from_slice(CACHING_SHA2_PLUGIN.as_bytes());
        resp.push(0);
        write_packet(&mut stream, 1, &resp)
            .await
            .expect("write auth");
        stream.flush().await.expect("flush");

        read_packet(&mut stream, 1024 * 1024)
            .await
            .expect("reply")
            .1
    }

    #[tokio::test]
    async fn mysqlwire_rejects_wrong_and_empty_password_with_err_1045() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x43; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("expected-secret".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let cfg = MySqlServerConfig {
            require_password: Some("expected-secret".to_string()),
            ..MySqlServerConfig::default()
        };
        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, handle) = spawn_loopback_server_with_adapter(cfg, adapter, creds)
            .await
            .expect("spawn");

        let nonce = *b"varta-sha2-nonce-001";
        let wrong = caching_sha2_password_scramble(&nonce, "wrong-secret");
        let wrong_reply = send_handshake_auth(addr, "owner", &wrong).await;
        assert_eq!(wrong_reply[0], 0xFF);
        assert_eq!(u16::from_le_bytes([wrong_reply[1], wrong_reply[2]]), 1045);

        let empty_reply = send_handshake_auth(addr, "owner", &[]).await;
        assert_eq!(empty_reply[0], 0xFF);
        assert_eq!(u16::from_le_bytes([empty_reply[1], empty_reply[2]]), 1045);

        let valid = caching_sha2_password_scramble(&nonce, "expected-secret");
        let valid_reply = send_handshake_auth(addr, "owner", &valid).await;
        assert_eq!(valid_reply, vec![0x01, CACHING_SHA2_FAST_AUTH_OK]);

        handle.abort();
    }

    async fn mysql_connect_and_auth(addr: SocketAddr, user: &str) -> (TcpStream, u32) {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        let (_seq, hs) = read_packet(&mut stream, 1024 * 1024).await.expect("hs");
        // HandshakeV10: 1 byte protocol (0x0A), NUL-terminated server_version, then 4-byte LE connection_id.
        let nul = hs[1..].iter().position(|&b| b == 0).expect("nul") + 1;
        let conn_id = u32::from_le_bytes([hs[nul + 1], hs[nul + 2], hs[nul + 3], hs[nul + 4]]);

        let mut resp = Vec::new();
        let caps = CLIENT_PROTOCOL_41
            | CLIENT_SECURE_CONNECTION
            | CLIENT_CONNECT_WITH_DB
            | CLIENT_PLUGIN_AUTH;
        resp.extend_from_slice(&caps.to_le_bytes());
        resp.extend_from_slice(&(16 * 1024 * 1024u32).to_le_bytes());
        resp.push(45);
        resp.extend_from_slice(&[0u8; 23]);
        resp.extend_from_slice(user.as_bytes());
        resp.push(0);
        resp.push(0);
        resp.extend_from_slice(b"default\0");
        resp.extend_from_slice(CACHING_SHA2_PLUGIN.as_bytes());
        resp.push(0);
        write_packet(&mut stream, 1, &resp)
            .await
            .expect("write auth");
        stream.flush().await.expect("flush");
        let (_seq, ok) = read_packet(&mut stream, 1024 * 1024).await.expect("ok");
        assert_eq!(ok[0], 0x00, "expected OK packet after auth");
        (stream, conn_id)
    }

    async fn mysql_send_query(stream: &mut TcpStream, sql: &str) -> Vec<u8> {
        let mut pkt = Vec::with_capacity(1 + sql.len());
        pkt.push(Command::Query as u8);
        pkt.extend_from_slice(sql.as_bytes());
        write_packet(stream, 0, &pkt).await.expect("write query");
        stream.flush().await.expect("flush");
        read_packet(stream, 1024 * 1024)
            .await
            .expect("read query reply")
            .1
    }

    async fn mysql_drain_resultset(stream: &mut TcpStream) {
        loop {
            let (_seq, pkt) = read_packet(stream, 1024 * 1024).await.expect("drain");
            if pkt[0] == 0xFE && pkt.len() < 9 {
                // First EOF ends columns; read rows until second EOF.
                loop {
                    let (_seq2, pkt2) = read_packet(stream, 1024 * 1024).await.expect("drain2");
                    if pkt2[0] == 0xFE && pkt2.len() < 9 {
                        return;
                    }
                }
            } else if pkt[0] == 0x00 || pkt[0] == 0xFF {
                return;
            }
        }
    }

    #[tokio::test]
    async fn mysqlwire_governor_overload_1040_cancel_1317_and_storm_zero_leak() {
        use varta_core::{EngineConfig, GovernorConfig};
        use varta_engine_adapter::AdapterBudgets;

        let gov_cfg = GovernorConfig {
            max_concurrent_admissions: 2,
            reserved_admin_permits: 1,
            admission_wait_timeout_ms: 30,
            memory_budget_bytes: 8 * 1024 * 1024,
            ..GovernorConfig::default()
        };
        let cfg = EngineConfig {
            governor_config: gov_cfg,
            ..EngineConfig::default()
        };
        let adapter = ExperimentalEngineAdapter::open(cfg, AdapterBudgets::default())
            .await
            .expect("open adapter");
        let pass = SecretString::new("mysql-qual-pass".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");
        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };

        let (addr, handle) = spawn_loopback_server_with_adapter(
            MySqlServerConfig::default(),
            adapter.clone(),
            creds,
        )
        .await
        .expect("spawn mysql");

        let (mut stream, conn_id) = mysql_connect_and_auth(addr, "owner").await;
        let create_reply =
            mysql_send_query(&mut stream, "CREATE TABLE my_qual (id INT PRIMARY KEY)").await;
        assert_eq!(create_reply[0], 0x00);

        // 1) Saturate the 1 general permit -> MySQL query must return ERR 1040.
        let held_permit = adapter
            .engine()
            .governor()
            .admit(WorkloadClass::Interactive)
            .await
            .expect("hold permit");
        let overload_reply = mysql_send_query(&mut stream, "SELECT id FROM my_qual").await;
        assert_eq!(overload_reply[0], 0xFF);
        assert_eq!(
            u16::from_le_bytes([overload_reply[1], overload_reply[2]]),
            1040
        );

        // Release permit -> query recovers cleanly.
        drop(held_permit);
        let ok_reply = mysql_send_query(&mut stream, "SELECT id FROM my_qual").await;
        assert_ne!(ok_reply[0], 0xFF);
        mysql_drain_resultset(&mut stream).await;

        // 2) KILL QUERY <conn_id> from a second connection -> ERR 1317 / HY000.
        let (mut killer, _) = mysql_connect_and_auth(addr, "owner").await;
        let kill_reply = mysql_send_query(&mut killer, &format!("KILL QUERY {conn_id}")).await;
        assert_eq!(kill_reply[0], 0x00);

        let cancelled_reply = mysql_send_query(&mut stream, "SELECT id FROM my_qual").await;
        assert_eq!(cancelled_reply[0], 0xFF);
        assert_eq!(
            u16::from_le_bytes([cancelled_reply[1], cancelled_reply[2]]),
            1317
        );
        assert!(String::from_utf8_lossy(&cancelled_reply).contains("HY000"));

        // 3) 50-task concurrent storm -> zero panics, zero leaked permits.
        let mut tasks = Vec::new();
        for _ in 0..50usize {
            tasks.push(tokio::spawn(async move {
                let (mut s, _) = mysql_connect_and_auth(addr, "owner").await;
                let first = mysql_send_query(&mut s, "SELECT id FROM my_qual").await;
                if first[0] == 0xFF {
                    let code = u16::from_le_bytes([first[1], first[2]]);
                    assert_eq!(code, 1040, "unexpected mysql err code: {code}");
                } else {
                    mysql_drain_resultset(&mut s).await;
                }
            }));
        }
        for t in tasks {
            t.await.expect("mysql storm task must not panic");
        }

        let gm = adapter.engine().governor().metrics();
        assert_eq!(gm.active_admissions, 0);
        assert_eq!(gm.memory_used_bytes, 0);

        handle.abort();
    }
}
