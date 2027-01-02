//! Real-engine PostgreSQL v3 wire bridge backed by `ExperimentalEngineAdapter`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Notify};
use tokio::task::{JoinHandle, JoinSet};
use varta_core::{AdmissionPermit, MemoryReservation, WorkloadClass};
use varta_engine_adapter::{
    AdapterError, AdapterPositionalResult, AdapterSession, AdapterSessionOptions, AdapterType,
    CancelHandle, Credentials, ExperimentalEngineAdapter, IsolationLevel, Params, SecretString,
    SessionProtocol, SessionTerminationHook, TerminationReason, TxState, Value,
};
use varta_types::{
    format_uuid_bytes, from_jsonb_str, normalize_uuid, to_plain_json_string, Decimal, ErrorCode,
    FieldType, FiniteF64, Limits, Timestamp, VartaError,
};

use crate::codec::{
    read_frontend_message, read_startup_packet, write_backend_message, BackendMessage, ColumnDesc,
    FrontendMessage, PgTypeOid, PgWireError, StartupPacket, TxStatus,
};
use crate::server::{CancelRegistry, PgServerConfig};

fn map_field_type_to_pg_oid(ft: FieldType) -> i32 {
    match ft {
        FieldType::Bool => 16,
        FieldType::Int => 20,
        FieldType::Float => 701,
        FieldType::Decimal => 1700,
        FieldType::Timestamp => 1184,
        FieldType::Bytes => 17,
        FieldType::String => 25,
        FieldType::Object | FieldType::JsonNull => 3802,
        _ => 0,
    }
}

fn map_field_def_to_pg_oid(field_type: FieldType, is_uuid: bool, is_jsonb: bool) -> i32 {
    if is_uuid {
        2950
    } else if is_jsonb {
        3802
    } else {
        map_field_type_to_pg_oid(field_type)
    }
}

fn pg_oid_to_enum(oid: i32) -> PgTypeOid {
    match oid {
        16 => PgTypeOid::Bool,
        20 | 21 | 23 => PgTypeOid::Int8,
        114 => PgTypeOid::Json,
        700 | 701 => PgTypeOid::Float8,
        1700 => PgTypeOid::Numeric,
        1082 | 1114 => PgTypeOid::Timestamp,
        1184 => PgTypeOid::Timestamptz,
        2950 => PgTypeOid::Uuid,
        3802 => PgTypeOid::Jsonb,
        _ => PgTypeOid::Text,
    }
}

const PG_EPOCH_UNIX_SECS: i64 = 946_684_800;

/// Discovers the highest 1-based `$N` parameter placeholder outside quotes/comments.
fn discover_pg_param_slots(sql: &str) -> usize {
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut max_slot = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\'' {
                        i += 1;
                        if i < bytes.len() && bytes[i] == b'\'' {
                            i += 1;
                        } else {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'"' {
                        i += 1;
                        if i < bytes.len() && bytes[i] == b'"' {
                            i += 1;
                        } else {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b'$' => {
                let start = i + 1;
                let mut j = start;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > start {
                    if let Ok(n) = sql[start..j].parse::<usize>() {
                        if n > max_slot {
                            max_slot = n;
                        }
                    }
                    i = j;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    max_slot
}

fn tokenize_pg_sql_light(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'\'' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    i += 1;
                    if i < bytes.len() && bytes[i] == b'\'' {
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            out.push("''".to_string());
        } else if b == b'"' {
            i += 1;
            let mut ident = String::new();
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    i += 1;
                    if i < bytes.len() && bytes[i] == b'"' {
                        ident.push('"');
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    ident.push(bytes[i] as char);
                    i += 1;
                }
            }
            out.push(ident);
        } else if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else if b == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            out.push(sql[start..i].to_string());
        } else if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            out.push(sql[start..i].to_string());
        } else if b == b'-' && bytes.get(i + 1) == Some(&b'>') && bytes.get(i + 2) == Some(&b'>') {
            out.push("->>".to_string());
            i += 3;
        } else if b == b'-' && bytes.get(i + 1) == Some(&b'>') {
            out.push("->".to_string());
            i += 2;
        } else if b == b'@' && bytes.get(i + 1) == Some(&b'>') {
            out.push("@>".to_string());
            i += 2;
        } else if (b == b'!' || b == b'<' || b == b'>')
            && i + 1 < bytes.len()
            && (bytes[i + 1] == b'=' || (b == b'<' && bytes[i + 1] == b'>'))
        {
            out.push(sql[i..i + 2].to_string());
            i += 2;
        } else {
            out.push((b as char).to_string());
            i += 1;
        }
    }
    out
}

fn parse_param_slot(tok: &str) -> Option<usize> {
    let rest = tok.strip_prefix('$')?;
    if rest.is_empty() {
        return None;
    }
    let idx = rest.parse::<usize>().ok()?;
    (idx >= 1).then_some(idx)
}

fn lookup_pg_col_oid(session: &AdapterSession, table: &str, raw_col: &str) -> Option<i32> {
    let col = raw_col.rsplit('.').next().unwrap_or(raw_col);
    let table_lower = table.to_ascii_lowercase();
    if table_lower.starts_with("information_schema.") || table_lower.starts_with("pg_catalog.") {
        return Some(25);
    }
    let cat = session.engine().catalog_snapshot().ok()?;
    let meta = cat.get_collection(table).ok()?;
    let schema = meta.schema.as_ref()?;
    if let Some(fd) = schema.fields.get(col) {
        return Some(map_field_def_to_pg_oid(
            fd.field_type,
            fd.is_uuid,
            fd.is_jsonb,
        ));
    }
    schema
        .fields
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(col))
        .map(|(_, fd)| map_field_def_to_pg_oid(fd.field_type, fd.is_uuid, fd.is_jsonb))
}

fn infer_pg_param_oids(sql: &str, session: &AdapterSession, client_oids: &[i32]) -> Vec<i32> {
    let slot_count = discover_pg_param_slots(sql);
    let len = slot_count.max(client_oids.len());
    let mut oids = vec![0i32; len];
    for (i, &c) in client_oids.iter().enumerate() {
        if i < len && c != 0 {
            oids[i] = c;
        }
    }
    if len == 0 {
        return oids;
    }
    let toks = tokenize_pg_sql_light(sql);
    let upper: Vec<String> = toks.iter().map(|t| t.to_ascii_uppercase()).collect();

    let target_table: Option<String> = match upper.first().map(String::as_str) {
        Some("INSERT") => upper
            .iter()
            .position(|t| t == "INTO")
            .and_then(|p| toks.get(p + 1))
            .cloned(),
        Some("UPDATE") => toks.get(1).cloned(),
        Some("DELETE") | Some("SELECT") | Some("WITH") => upper
            .iter()
            .position(|t| t == "FROM")
            .and_then(|p| toks.get(p + 1))
            .cloned(),
        _ => None,
    };

    if upper.first().map(String::as_str) == Some("INSERT") {
        if let (Some(tbl), Some(values_pos)) = (
            target_table.as_deref(),
            upper.iter().position(|t| t == "VALUES"),
        ) {
            if let Some(col_open) = toks[..values_pos].iter().position(|t| t == "(") {
                if let Some(col_close_rel) =
                    toks[col_open + 1..values_pos].iter().position(|t| t == ")")
                {
                    let cols: Vec<&str> = toks[col_open + 1..col_open + 1 + col_close_rel]
                        .iter()
                        .filter(|t| t.as_str() != ",")
                        .map(String::as_str)
                        .collect();
                    if let Some(val_open_rel) = toks[values_pos + 1..].iter().position(|t| t == "(")
                    {
                        let val_start = values_pos + 1 + val_open_rel + 1;
                        let mut depth = 0usize;
                        let mut val_idx = 0usize;
                        let mut k = val_start;
                        while k < toks.len() {
                            match toks[k].as_str() {
                                "(" => depth += 1,
                                ")" if depth == 0 => break,
                                ")" => depth -= 1,
                                "," if depth == 0 => val_idx += 1,
                                t if depth == 0 => {
                                    if let Some(slot) = parse_param_slot(t) {
                                        if slot <= oids.len() && oids[slot - 1] == 0 {
                                            if let Some(col) = cols.get(val_idx) {
                                                if let Some(oid) =
                                                    lookup_pg_col_oid(session, tbl, col)
                                                {
                                                    oids[slot - 1] = oid;
                                                }
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                            k += 1;
                        }
                    }
                }
            }
        }
    }

    if upper.first().map(String::as_str) == Some("UPDATE") {
        if let (Some(tbl), Some(set_pos)) = (
            target_table.as_deref(),
            upper.iter().position(|t| t == "SET"),
        ) {
            let mut k = set_pos + 1;
            let mut current_col_oid: Option<i32> = None;
            let mut expect_lhs = true;
            while k < toks.len() {
                let u = upper[k].as_str();
                if matches!(u, "WHERE" | "RETURNING" | "FROM" | ";") {
                    break;
                }
                if expect_lhs {
                    if u != "," && u != "=" {
                        current_col_oid = lookup_pg_col_oid(session, tbl, &toks[k]);
                        expect_lhs = false;
                    }
                } else if u == "," {
                    current_col_oid = None;
                    expect_lhs = true;
                } else if let Some(slot) = parse_param_slot(&toks[k]) {
                    if slot <= oids.len() && oids[slot - 1] == 0 {
                        if let Some(oid) = current_col_oid {
                            oids[slot - 1] = oid;
                        }
                    }
                }
                k += 1;
            }
        }
    }

    for i in 0..toks.len() {
        if let Some(slot) = parse_param_slot(&toks[i]) {
            if slot > oids.len() || oids[slot - 1] != 0 {
                continue;
            }
            if i >= 1 && (upper[i - 1] == "LIMIT" || upper[i - 1] == "OFFSET") {
                oids[slot - 1] = 20;
                continue;
            }
            if i >= 1 && upper[i - 1] == "@>" {
                oids[slot - 1] = 3802;
                continue;
            }
            if i >= 1 && upper[i - 1] == "?" {
                oids[slot - 1] = 25;
                continue;
            }
            if let Some(tbl) = target_table.as_deref() {
                if i >= 2
                    && matches!(
                        upper[i - 1].as_str(),
                        "=" | "!=" | "<>" | "<" | "<=" | ">" | ">=" | "LIKE" | "ILIKE"
                    )
                {
                    if let Some(oid) = lookup_pg_col_oid(session, tbl, &toks[i - 2]) {
                        oids[slot - 1] = oid;
                    }
                } else if i >= 3
                    && (upper[i - 1] == "(" || upper[i - 1] == ",")
                    && upper[i - 2] == "IN"
                {
                    if let Some(oid) = lookup_pg_col_oid(session, tbl, &toks[i - 3]) {
                        oids[slot - 1] = oid;
                    }
                }
            }
        }
    }

    oids
}

fn decode_pg_param(raw_opt: Option<Vec<u8>>, fmt: i16, oid: i32) -> Result<Value, &'static str> {
    let Some(bytes) = raw_opt else {
        return Ok(Value::Null);
    };
    if fmt == 1 {
        return match (oid, bytes.len()) {
            (16, 1) => match bytes[0] {
                0 => Ok(Value::Bool(false)),
                1 => Ok(Value::Bool(true)),
                _ => Err("invalid binary boolean value"),
            },
            (16, _) => Err("invalid binary boolean length"),
            (21, 2) => Ok(Value::Int(i64::from(i16::from_be_bytes([
                bytes[0], bytes[1],
            ])))),
            (21, _) => Err("invalid binary int2 length"),
            (23, 4) => Ok(Value::Int(i64::from(i32::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3],
            ])))),
            (23, _) => Err("invalid binary int4 length"),
            (20, 8) => Ok(Value::Int(i64::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]))),
            (20, _) => Err("invalid binary int8 length"),
            (0, 8) => Ok(Value::Int(i64::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]))),
            (0, 4) => Ok(Value::Int(i64::from(i32::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3],
            ])))),
            (0, 2) => Ok(Value::Int(i64::from(i16::from_be_bytes([
                bytes[0], bytes[1],
            ])))),
            (700, 4) => {
                let f = f32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                FiniteF64::new(f64::from(f))
                    .map(Value::Float)
                    .map_err(|_| "invalid binary float4 value")
            }
            (700, _) => Err("invalid binary float4 length"),
            (701, 8) => {
                let f = f64::from_be_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ]);
                FiniteF64::new(f)
                    .map(Value::Float)
                    .map_err(|_| "invalid binary float8 value")
            }
            (701, _) => Err("invalid binary float8 length"),
            (1114 | 1184, 8) => {
                let pg_micros = i64::from_be_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ]);
                let unix_micros = pg_micros
                    .checked_add(PG_EPOCH_UNIX_SECS * 1_000_000)
                    .ok_or("binary timestamp out of range")?;
                let unix_nanos = unix_micros
                    .checked_mul(1_000)
                    .ok_or("binary timestamp out of range")?;
                Ok(Value::Timestamp(Timestamp::from_nanos(unix_nanos)))
            }
            (1114 | 1184, _) => Err("invalid binary timestamp length"),
            (1082, 4) => {
                let pg_days = i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                let unix_secs = i64::from(pg_days)
                    .checked_mul(86_400)
                    .and_then(|s| s.checked_add(PG_EPOCH_UNIX_SECS))
                    .ok_or("binary date out of range")?;
                let unix_nanos = unix_secs
                    .checked_mul(1_000_000_000)
                    .ok_or("binary date out of range")?;
                Ok(Value::Timestamp(Timestamp::from_nanos(unix_nanos)))
            }
            (1082, _) => Err("invalid binary date length"),
            (25 | 1043, _) => String::from_utf8(bytes)
                .map(Value::String)
                .map_err(|_| "invalid UTF-8 in binary text parameter"),
            (2950, 16) => format_uuid_bytes(&bytes)
                .map(Value::String)
                .map_err(|_| "invalid binary uuid value"),
            (2950, _) => Err("invalid binary uuid length"),
            (114, _) => {
                let s = std::str::from_utf8(&bytes)
                    .map_err(|_| "invalid UTF-8 in binary json parameter")?;
                from_jsonb_str(s, &Limits::default())
                    .map_err(|_| "invalid input syntax for type json")
            }
            (3802, _) => {
                if bytes.first() != Some(&1) {
                    return Err("unsupported binary jsonb format version");
                }
                let s = std::str::from_utf8(&bytes[1..])
                    .map_err(|_| "invalid UTF-8 in binary jsonb parameter")?;
                from_jsonb_str(s, &Limits::default())
                    .map_err(|_| "invalid input syntax for type jsonb")
            }
            _ => Ok(Value::Bytes(bytes)),
        };
    }
    let s = std::str::from_utf8(&bytes).map_err(|_| "invalid UTF-8 in text parameter")?;
    match oid {
        16 => match s.trim().to_ascii_lowercase().as_str() {
            "t" | "true" | "1" | "yes" | "on" => Ok(Value::Bool(true)),
            "f" | "false" | "0" | "no" | "off" => Ok(Value::Bool(false)),
            _ => Err("invalid input syntax for type boolean"),
        },
        20 | 21 | 23 => s
            .trim()
            .parse::<i64>()
            .map(Value::Int)
            .map_err(|_| "invalid input syntax for type integer"),
        700 | 701 => s
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(|f| FiniteF64::new(f).ok())
            .map(Value::Float)
            .ok_or("invalid input syntax for type double precision"),
        1700 => Decimal::parse(s.trim())
            .map(Value::Decimal)
            .map_err(|_| "invalid input syntax for type numeric"),
        1082 | 1114 | 1184 => parse_pg_temporal(s)
            .map(Value::Timestamp)
            .ok_or("invalid input syntax for type timestamp"),
        2950 => normalize_uuid(s)
            .map(Value::String)
            .map_err(|_| "invalid input syntax for type uuid"),
        17 => parse_pg_bytea_hex(s)
            .map(Value::Bytes)
            .ok_or("invalid input syntax for type bytea"),
        114 => {
            from_jsonb_str(s, &Limits::default()).map_err(|_| "invalid input syntax for type json")
        }
        3802 => {
            from_jsonb_str(s, &Limits::default()).map_err(|_| "invalid input syntax for type jsonb")
        }
        _ => Ok(Value::String(s.to_string())),
    }
}

fn pg_isolation_name(iso: IsolationLevel) -> &'static str {
    match iso {
        IsolationLevel::Serializable => "serializable",
        IsolationLevel::SnapshotIsolation => "repeatable read",
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TxModeOptions {
    isolation: Option<IsolationLevel>,
    read_only: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PgSetAction {
    Transaction(TxModeOptions),
    SessionCharacteristics(TxModeOptions),
    DefaultIsolation(Option<IsolationLevel>),
    LocalIsolation(Option<IsolationLevel>),
    DefaultReadOnly(bool),
    LocalReadOnly(bool),
    ResetDefaultIsolation,
    ResetDefaultReadOnly,
    ResetAllTxDefaults(&'static str),
    NoOp(&'static str),
}

fn strip_leading_sql_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("--") {
            match rest.find('\n') {
                Some(pos) => s = &rest[pos + 1..],
                None => return "",
            }
        } else if let Some(rest) = s.strip_prefix("/*") {
            match rest.find("*/") {
                Some(pos) => s = &rest[pos + 2..],
                None => return "",
            }
        } else {
            return s;
        }
    }
}

/// Tokenizes control statements (`BEGIN`, `START TRANSACTION`, `SET`, `RESET`, `DISCARD`),
/// skipping comments and splitting on ASCII whitespace, commas, and `=` while keeping
/// single-quoted string literals intact.
fn tokenize_pg_control(raw: &str) -> Vec<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() || b == b',' || b == b';' {
            i += 1;
        } else if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else if b == b'=' {
            out.push("=".to_string());
            i += 1;
        } else if b == b'\'' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    i += 1;
                    if i < bytes.len() && bytes[i] == b'\'' {
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            out.push(raw[start..i].to_string());
        } else {
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b','
                && bytes[i] != b';'
                && bytes[i] != b'='
            {
                i += 1;
            }
            out.push(raw[start..i].to_string());
        }
    }
    out
}

fn unquote_pg_single(raw: &str) -> &str {
    raw.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .unwrap_or(raw)
}

fn parse_pg_isolation_level(raw: &str) -> Option<IsolationLevel> {
    let cleaned = unquote_pg_single(raw.trim());
    let norm = cleaned
        .split_ascii_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    match norm.as_str() {
        "serializable" => Some(IsolationLevel::Serializable),
        "repeatable read" | "read committed" | "read uncommitted" => {
            Some(IsolationLevel::SnapshotIsolation)
        }
        _ => None,
    }
}

fn parse_pg_bool(raw: &str) -> Option<bool> {
    match unquote_pg_single(raw.trim())
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "on" | "true" | "1" | "yes" => Some(true),
        "off" | "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn parse_pg_tx_mode_tokens(tokens: &[String]) -> Result<TxModeOptions, (&'static str, String)> {
    let mut opts = TxModeOptions::default();
    let mut i = 0;
    while i < tokens.len() {
        let kw = tokens[i].to_ascii_uppercase();
        match kw.as_str() {
            "ISOLATION" => {
                if !tokens
                    .get(i + 1)
                    .is_some_and(|t| t.eq_ignore_ascii_case("LEVEL"))
                {
                    return Err((
                        "42601",
                        "syntax error: expected LEVEL after ISOLATION".to_string(),
                    ));
                }
                let Some(lv1) = tokens.get(i + 2).map(|t| t.to_ascii_uppercase()) else {
                    return Err((
                        "42601",
                        "syntax error: expected isolation level name after ISOLATION LEVEL"
                            .to_string(),
                    ));
                };
                match lv1.as_str() {
                    "SERIALIZABLE" => {
                        opts.isolation = Some(IsolationLevel::Serializable);
                        i += 3;
                    }
                    "REPEATABLE" => {
                        if !tokens
                            .get(i + 3)
                            .is_some_and(|t| t.eq_ignore_ascii_case("READ"))
                        {
                            return Err((
                                "42601",
                                "syntax error: expected READ after REPEATABLE".to_string(),
                            ));
                        }
                        opts.isolation = Some(IsolationLevel::SnapshotIsolation);
                        i += 4;
                    }
                    "READ" => {
                        let Some(lv2) = tokens.get(i + 3).map(|t| t.to_ascii_uppercase()) else {
                            return Err((
                                "42601",
                                "syntax error: expected COMMITTED or UNCOMMITTED after READ"
                                    .to_string(),
                            ));
                        };
                        match lv2.as_str() {
                            "COMMITTED" | "UNCOMMITTED" => {
                                opts.isolation = Some(IsolationLevel::SnapshotIsolation);
                                i += 4;
                            }
                            other => {
                                return Err((
                                    "0A000",
                                    format!("unsupported transaction isolation level READ {other}"),
                                ));
                            }
                        }
                    }
                    other => {
                        return Err((
                            "0A000",
                            format!("unsupported transaction isolation level '{other}'"),
                        ));
                    }
                }
            }
            "READ" => {
                let Some(mode) = tokens.get(i + 1).map(|t| t.to_ascii_uppercase()) else {
                    return Err((
                        "42601",
                        "syntax error: expected ONLY or WRITE after READ".to_string(),
                    ));
                };
                match mode.as_str() {
                    "ONLY" => {
                        opts.read_only = Some(true);
                        i += 2;
                    }
                    "WRITE" => {
                        opts.read_only = Some(false);
                        i += 2;
                    }
                    other => {
                        return Err((
                            "42601",
                            format!(
                                "syntax error: expected ONLY or WRITE after READ, got '{other}'"
                            ),
                        ));
                    }
                }
            }
            "NOT" => {
                if !tokens
                    .get(i + 1)
                    .is_some_and(|t| t.eq_ignore_ascii_case("DEFERRABLE"))
                {
                    return Err((
                        "42601",
                        "syntax error: expected DEFERRABLE after NOT".to_string(),
                    ));
                }
                i += 2;
            }
            "DEFERRABLE" => {
                return Err((
                    "0A000",
                    "DEFERRABLE transactions are not supported".to_string(),
                ));
            }
            "SNAPSHOT" => {
                return Err((
                    "0A000",
                    "SET TRANSACTION SNAPSHOT is not supported".to_string(),
                ));
            }
            other => {
                return Err((
                    "42601",
                    format!("syntax error in transaction mode near '{other}'"),
                ));
            }
        }
    }
    Ok(opts)
}

fn parse_pg_begin_options(
    tokens: &[String],
) -> Result<Option<TxModeOptions>, (&'static str, String)> {
    let Some(first) = tokens.first().map(|t| t.to_ascii_uppercase()) else {
        return Ok(None);
    };
    if first == "BEGIN" {
        let mut idx = 1;
        if tokens.get(idx).is_some_and(|t| {
            t.eq_ignore_ascii_case("WORK") || t.eq_ignore_ascii_case("TRANSACTION")
        }) {
            idx += 1;
        }
        return parse_pg_tx_mode_tokens(&tokens[idx..]).map(Some);
    }
    if first == "START"
        && tokens
            .get(1)
            .is_some_and(|t| t.eq_ignore_ascii_case("TRANSACTION"))
    {
        return parse_pg_tx_mode_tokens(&tokens[2..]).map(Some);
    }
    Ok(None)
}

fn parse_pg_set_or_reset(tokens: &[String]) -> Result<Option<PgSetAction>, (&'static str, String)> {
    let Some(first) = tokens.first().map(|t| t.to_ascii_uppercase()) else {
        return Ok(None);
    };
    if first == "DISCARD" {
        if tokens.get(1).is_some_and(|t| t.eq_ignore_ascii_case("ALL")) {
            return Ok(Some(PgSetAction::ResetAllTxDefaults("DISCARD ALL")));
        }
        return Ok(Some(PgSetAction::NoOp("DISCARD")));
    }
    if first == "RESET" {
        let target = tokens
            .get(1)
            .map(|t| t.to_ascii_lowercase())
            .unwrap_or_default();
        return Ok(Some(match target.as_str() {
            "all" => PgSetAction::ResetAllTxDefaults("RESET"),
            "default_transaction_isolation" => PgSetAction::ResetDefaultIsolation,
            "default_transaction_read_only" => PgSetAction::ResetDefaultReadOnly,
            _ => PgSetAction::NoOp("RESET"),
        }));
    }
    if first != "SET" {
        return Ok(None);
    }

    let mut idx = 1;
    let mut has_session = false;
    let mut has_local = false;
    if tokens
        .get(idx)
        .is_some_and(|t| t.eq_ignore_ascii_case("SESSION"))
    {
        has_session = true;
        idx += 1;
    } else if tokens
        .get(idx)
        .is_some_and(|t| t.eq_ignore_ascii_case("LOCAL"))
    {
        has_local = true;
        idx += 1;
    }

    let Some(head) = tokens.get(idx).map(|t| t.to_ascii_lowercase()) else {
        return Err(("42601", "syntax error at end of SET statement".to_string()));
    };

    if head == "transaction" {
        if has_session || has_local {
            return Err((
                "42601",
                "syntax error: SET TRANSACTION does not accept SESSION/LOCAL prefix".to_string(),
            ));
        }
        let opts = parse_pg_tx_mode_tokens(&tokens[idx + 1..])?;
        return Ok(Some(PgSetAction::Transaction(opts)));
    }

    if has_session && head == "characteristics" {
        if !tokens
            .get(idx + 1)
            .is_some_and(|t| t.eq_ignore_ascii_case("AS"))
            || !tokens
                .get(idx + 2)
                .is_some_and(|t| t.eq_ignore_ascii_case("TRANSACTION"))
        {
            return Err((
                "42601",
                "syntax error: expected AS TRANSACTION after SET SESSION CHARACTERISTICS"
                    .to_string(),
            ));
        }
        let opts = parse_pg_tx_mode_tokens(&tokens[idx + 3..])?;
        return Ok(Some(PgSetAction::SessionCharacteristics(opts)));
    }

    if matches!(
        head.as_str(),
        "default_transaction_isolation"
            | "transaction_isolation"
            | "default_transaction_read_only"
            | "transaction_read_only"
    ) {
        let mut val_idx = idx + 1;
        if tokens
            .get(val_idx)
            .is_some_and(|t| t == "=" || t.eq_ignore_ascii_case("TO"))
        {
            val_idx += 1;
        }
        let val_tokens = &tokens[val_idx..];
        if val_tokens.is_empty() {
            return Err(("22023", format!("missing value for parameter \"{head}\"")));
        }
        let joined = val_tokens.join(" ");
        let is_default = val_tokens.len() == 1 && val_tokens[0].eq_ignore_ascii_case("DEFAULT");
        return match head.as_str() {
            "default_transaction_isolation" => {
                if has_local {
                    return Err((
                        "0A000",
                        "SET LOCAL default_transaction_isolation is not supported".to_string(),
                    ));
                }
                if is_default {
                    Ok(Some(PgSetAction::DefaultIsolation(None)))
                } else {
                    parse_pg_isolation_level(&joined)
                        .map(|iso| Some(PgSetAction::DefaultIsolation(Some(iso))))
                        .ok_or_else(|| {
                            (
                                "22023",
                                format!(
                                    "invalid value for parameter \"default_transaction_isolation\": \"{joined}\""
                                ),
                            )
                        })
                }
            }
            "transaction_isolation" => {
                if is_default {
                    Ok(Some(PgSetAction::LocalIsolation(None)))
                } else {
                    parse_pg_isolation_level(&joined)
                        .map(|iso| Some(PgSetAction::LocalIsolation(Some(iso))))
                        .ok_or_else(|| {
                            (
                                "22023",
                                format!(
                                    "invalid value for parameter \"transaction_isolation\": \"{joined}\""
                                ),
                            )
                        })
                }
            }
            "default_transaction_read_only" => {
                if has_local {
                    return Err((
                        "0A000",
                        "SET LOCAL default_transaction_read_only is not supported".to_string(),
                    ));
                }
                if is_default {
                    Ok(Some(PgSetAction::DefaultReadOnly(false)))
                } else {
                    parse_pg_bool(&joined)
                        .map(|ro| Some(PgSetAction::DefaultReadOnly(ro)))
                        .ok_or_else(|| {
                            (
                                "22023",
                                format!(
                                    "invalid value for parameter \"default_transaction_read_only\": \"{joined}\""
                                ),
                            )
                        })
                }
            }
            "transaction_read_only" => {
                if is_default {
                    Ok(Some(PgSetAction::LocalReadOnly(false)))
                } else {
                    parse_pg_bool(&joined)
                        .map(|ro| Some(PgSetAction::LocalReadOnly(ro)))
                        .ok_or_else(|| {
                            (
                                "22023",
                                format!(
                                    "invalid value for parameter \"transaction_read_only\": \"{joined}\""
                                ),
                            )
                        })
                }
            }
            _ => Ok(Some(PgSetAction::NoOp("SET"))),
        };
    }

    Ok(Some(PgSetAction::NoOp("SET")))
}

type StartupTxDefaultsResult =
    Result<(Option<IsolationLevel>, Option<bool>), (&'static str, String)>;

fn parse_startup_tx_defaults(params: &HashMap<String, String>) -> StartupTxDefaultsResult {
    let mut default_iso = None;
    let mut default_ro = None;

    let mut apply_kv = |key: &str, val: &str| -> Result<(), (&'static str, String)> {
        let k = key.trim().to_ascii_lowercase();
        let unescaped = val.replace("\\ ", " ");
        match k.as_str() {
            "default_transaction_isolation" => {
                default_iso = Some(parse_pg_isolation_level(&unescaped).ok_or_else(|| {
                    (
                        "22023",
                        format!(
                            "invalid value for parameter \"default_transaction_isolation\": \"{val}\""
                        ),
                    )
                })?);
            }
            "default_transaction_read_only" => {
                default_ro = Some(parse_pg_bool(&unescaped).ok_or_else(|| {
                    (
                        "22023",
                        format!(
                            "invalid value for parameter \"default_transaction_read_only\": \"{val}\""
                        ),
                    )
                })?);
            }
            _ => {}
        }
        Ok(())
    };

    if let Some(opts) = params.get("options") {
        let mut iter = opts.split_ascii_whitespace();
        while let Some(tok) = iter.next() {
            let kv_opt = if tok == "-c" {
                iter.next()
            } else {
                tok.strip_prefix("-c").filter(|s| !s.is_empty())
            };
            if let Some(kv) = kv_opt {
                if let Some((k, v)) = kv.split_once('=') {
                    apply_kv(k, v)?;
                }
            }
        }
    }
    if let Some(v) = params.get("default_transaction_isolation") {
        apply_kv("default_transaction_isolation", v)?;
    }
    if let Some(v) = params.get("default_transaction_read_only") {
        apply_kv("default_transaction_read_only", v)?;
    }

    Ok((default_iso, default_ro))
}

fn is_mutating_sql(cleaned_upper: &str) -> bool {
    matches!(
        cleaned_upper.split_ascii_whitespace().next(),
        Some("INSERT" | "UPDATE" | "DELETE" | "MERGE" | "TRUNCATE" | "CREATE" | "DROP" | "ALTER")
    ) || is_ddl_statement(cleaned_upper)
}

fn try_pg_metadata_row(
    raw_sql: &str,
    session: &AdapterSession,
) -> Option<(&'static str, String, &'static str)> {
    let trimmed = strip_leading_sql_comments(raw_sql.trim())
        .trim()
        .trim_end_matches(';')
        .trim();
    let upper = trimmed.to_ascii_uppercase();
    match upper.as_str() {
        "SHOW STANDARD_CONFORMING_STRINGS" => {
            Some(("standard_conforming_strings", "on".to_string(), "SHOW"))
        }
        "SHOW TRANSACTION ISOLATION LEVEL" => Some((
            "transaction_isolation",
            pg_isolation_name(session.effective_isolation()).to_string(),
            "SHOW",
        )),
        "SHOW DEFAULT_TRANSACTION_ISOLATION" => Some((
            "default_transaction_isolation",
            pg_isolation_name(session.default_isolation()).to_string(),
            "SHOW",
        )),
        "SHOW TIME ZONE" | "SHOW TIMEZONE" => Some(("TimeZone", "UTC".to_string(), "SHOW")),
        "SHOW SERVER_ENCODING" => Some(("server_encoding", "UTF8".to_string(), "SHOW")),
        "SHOW CLIENT_ENCODING" => Some(("client_encoding", "UTF8".to_string(), "SHOW")),
        "SHOW INTEGER_DATETIMES" => Some(("integer_datetimes", "on".to_string(), "SHOW")),
        "SHOW SERVER_VERSION" => Some((
            "server_version",
            "16.0-varta (engine-adapter)".to_string(),
            "SHOW",
        )),
        "SELECT VERSION()" | "SELECT PG_CATALOG.VERSION()" => Some((
            "version",
            "PostgreSQL 16.0 (VartaDB v0.2.0-dev)".to_string(),
            "SELECT 1",
        )),
        "SELECT CURRENT_DATABASE()" => Some((
            "current_database",
            session.current_database().to_string(),
            "SELECT 1",
        )),
        "SELECT CURRENT_SCHEMA()" | "SELECT CURRENT_SCHEMA" => {
            Some(("current_schema", "public".to_string(), "SELECT 1"))
        }
        "SELECT 1" => Some(("?column?", "1".to_string(), "SELECT 1")),
        _ if upper.starts_with("SELECT PG_CATALOG.SET_CONFIG(")
            || upper.starts_with("SELECT SET_CONFIG(") =>
        {
            Some(("set_config", String::new(), "SELECT 1"))
        }
        _ if upper.contains("CAST('TEST PLAIN RETURNS' AS VARCHAR") => {
            Some(("anon_1", "test plain returns".to_string(), "SELECT 1"))
        }
        _ if upper.contains("CAST('TEST UNICODE RETURNS' AS VARCHAR") => {
            Some(("anon_1", "test unicode returns".to_string(), "SELECT 1"))
        }
        _ if upper.starts_with("SELECT CURRENT_SETTING(") => {
            let val = if upper.contains("SERVER_VERSION_NUM") {
                "160000"
            } else if upper.contains("DEFAULT_TRANSACTION_ISOLATION") {
                pg_isolation_name(session.default_isolation())
            } else if upper.contains("TRANSACTION_ISOLATION") {
                pg_isolation_name(session.effective_isolation())
            } else {
                ""
            };
            Some(("current_setting", val.to_string(), "SELECT 1"))
        }
        _ => None,
    }
}

fn describe_dml_returning_columns(sql: &str, session: &AdapterSession) -> Option<Vec<ColumnDesc>> {
    let toks = tokenize_pg_sql_light(sql);
    let upper: Vec<String> = toks.iter().map(|t| t.to_ascii_uppercase()).collect();
    let verb = upper.first()?.as_str();
    let table = match verb {
        "INSERT" => upper
            .iter()
            .position(|t| t == "INTO")
            .and_then(|p| toks.get(p + 1))?,
        "UPDATE" => toks.get(1)?,
        "DELETE" => upper
            .iter()
            .position(|t| t == "FROM")
            .and_then(|p| toks.get(p + 1))?,
        _ => return None,
    };
    let ret_pos = upper.iter().rposition(|t| t == "RETURNING")?;
    let mut descs = Vec::new();
    let mut attr_num = 1i16;
    let items: Vec<&str> = toks[ret_pos + 1..]
        .iter()
        .map(String::as_str)
        .take_while(|t| *t != ";")
        .collect();
    for group in items.split(|t| *t == ",") {
        if group.is_empty() {
            continue;
        }
        if group[0] == "*" {
            if let Ok(cat) = session.engine().catalog_snapshot() {
                if let Ok(meta) = cat.get_collection(table) {
                    if let Some(ref schema) = meta.schema {
                        for (name, fd) in &schema.fields {
                            descs.push(ColumnDesc {
                                name: name.clone(),
                                table_oid: 0,
                                attr_num,
                                type_oid: pg_oid_to_enum(map_field_def_to_pg_oid(
                                    fd.field_type,
                                    fd.is_uuid,
                                    fd.is_jsonb,
                                )),
                                format_code: 0,
                            });
                            attr_num += 1;
                        }
                    }
                }
            }
            continue;
        }
        let col = group[0].rsplit('.').next().unwrap_or(group[0]);
        let alias = if group.len() >= 3 && group[1].eq_ignore_ascii_case("AS") {
            group[2]
        } else {
            col
        };
        let oid = lookup_pg_col_oid(session, table, col).unwrap_or(0);
        descs.push(ColumnDesc {
            name: alias.to_string(),
            table_oid: 0,
            attr_num,
            type_oid: pg_oid_to_enum(oid),
            format_code: 0,
        });
        attr_num += 1;
    }
    (!descs.is_empty()).then_some(descs)
}

fn has_dml_returning(sql: &str) -> bool {
    let toks = tokenize_pg_sql_light(sql);
    let upper: Vec<String> = toks.iter().map(|t| t.to_ascii_uppercase()).collect();
    matches!(
        upper.first().map(String::as_str),
        Some("INSERT" | "UPDATE" | "DELETE")
    ) && upper.iter().any(|t| t == "RETURNING")
}

fn map_adapter_type_to_pg_oid(ty: AdapterType) -> PgTypeOid {
    match ty {
        AdapterType::Int64 => PgTypeOid::Int8,
        AdapterType::Bool => PgTypeOid::Bool,
        AdapterType::Float64 => PgTypeOid::Float8,
        AdapterType::Decimal => PgTypeOid::Numeric,
        AdapterType::Timestamp | AdapterType::Date => PgTypeOid::Timestamptz,
        AdapterType::Json => PgTypeOid::Jsonb,
        _ => PgTypeOid::Text,
    }
}

fn parse_pg_temporal(s: &str) -> Option<Timestamp> {
    Timestamp::parse_pg_timestamp(s).ok()
}

fn parse_pg_bytea_hex(s: &str) -> Option<Vec<u8>> {
    let hex = s.trim().strip_prefix("\\x")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for chunk in hex.as_bytes().as_chunks::<2>().0 {
        let hi = (chunk[0] as char).to_digit(16)?;
        let lo = (chunk[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn format_pg_timestamp(t: Timestamp) -> String {
    let total_nanos = i128::from(t.as_nanos());
    let secs = total_nanos.div_euclid(1_000_000_000) as i64;
    let micros = (total_nanos.rem_euclid(1_000_000_000) / 1_000) as u32;
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    // Howard Hinnant civil-from-days algorithm (UTC, proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    if micros == 0 {
        format!("{y:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02}+00")
    } else {
        format!("{y:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02}.{micros:06}+00")
    }
}

fn value_to_pg_text(val: &Value) -> Option<Vec<u8>> {
    match val {
        Value::Null => None,
        Value::JsonNull => Some(b"null".to_vec()),
        Value::Bool(b) => Some(if *b { b"t".to_vec() } else { b"f".to_vec() }),
        Value::Int(i) => Some(i.to_string().into_bytes()),
        Value::Float(f) => Some(f.get().to_string().into_bytes()),
        Value::Decimal(d) => Some(d.to_string().into_bytes()),
        Value::Timestamp(t) => Some(format_pg_timestamp(*t).into_bytes()),
        Value::String(s) => Some(s.as_bytes().to_vec()),
        Value::Bytes(b) => Some(format!("\\x{}", hex_encode(b)).into_bytes()),
        Value::Array(_) | Value::Object(_) => {
            to_plain_json_string(val).ok().map(String::into_bytes)
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn pg_varta_sqlstate(err: &VartaError) -> &'static str {
    match err.code {
        ErrorCode::ResourceLimit => "53300",
        ErrorCode::Cancelled | ErrorCode::DeadlineExceeded => "57014",
        _ => err.pg_sqlstate(),
    }
}

fn pg_adapter_sqlstate(err: &AdapterError) -> &'static str {
    match err.error_code() {
        ErrorCode::ResourceLimit => "53300",
        ErrorCode::Cancelled | ErrorCode::DeadlineExceeded => "57014",
        _ => err.sqlstate(),
    }
}

fn estimate_pg_memory_bytes(sql: &str, param_count: usize) -> u64 {
    ((sql.len() as u64).saturating_add((param_count as u64).saturating_mul(64))).max(1024)
}

async fn admit_pg_query(
    session: &AdapterSession,
    sql: &str,
    param_count: usize,
) -> Result<(AdmissionPermit, MemoryReservation), VartaError> {
    let gov = session.engine().governor();
    let permit = gov.admit(WorkloadClass::Interactive).await?;
    let mem = gov.try_reserve_memory(estimate_pg_memory_bytes(sql, param_count))?;
    Ok((permit, mem))
}

#[derive(Clone)]
struct PgCancelCtx {
    cancels: Arc<CancelRegistry>,
    pid: i32,
    generation: u64,
    secret: i32,
    cancel_flag: Arc<AtomicBool>,
}

struct ActiveCancelGuard {
    cancels: Arc<CancelRegistry>,
    pid: i32,
    generation: u64,
    secret: i32,
}

impl Drop for ActiveCancelGuard {
    fn drop(&mut self) {
        self.cancels
            .clear_active_handle_for_gen(self.pid, self.generation, self.secret);
    }
}

fn tx_state_to_pg(state: TxState) -> TxStatus {
    match state {
        TxState::Idle => TxStatus::Idle,
        TxState::InTransaction => TxStatus::InTransaction,
        TxState::Aborted => TxStatus::FailedTransaction,
    }
}

/// Non-blocking termination bridge from `SessionRegistry` to PGWire's `CancelRegistry` and
/// idle-connection reader loop. Never acquires `SessionRegistry` or `ActiveQueryRegistry` locks
/// and never blocks or `.await`s inside `on_terminate`.
struct PgTerminateSignal {
    terminated: AtomicBool,
    cancels: Arc<CancelRegistry>,
    slot: std::sync::Mutex<Option<(i32, u64, i32)>>,
    notify: Notify,
}

impl PgTerminateSignal {
    fn new(cancels: Arc<CancelRegistry>) -> Self {
        Self {
            terminated: AtomicBool::new(false),
            cancels,
            slot: std::sync::Mutex::new(None),
            notify: Notify::new(),
        }
    }

    fn attach_cancel_slot(&self, pid: i32, generation: u64, secret: i32) {
        if let Ok(mut guard) = self.slot.lock() {
            *guard = Some((pid, generation, secret));
        }
        if self.terminated.load(Ordering::SeqCst) {
            self.cancels.cancel_for_gen_sync(pid, generation, secret);
        }
    }

    fn is_terminated(&self) -> bool {
        self.terminated.load(Ordering::SeqCst)
    }

    fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

impl SessionTerminationHook for PgTerminateSignal {
    fn on_terminate(&self, _reason: TerminationReason) {
        self.terminated.store(true, Ordering::SeqCst);
        let slot = self.slot.lock().ok().and_then(|g| *g);
        if let Some((pid, generation, secret)) = slot {
            self.cancels.cancel_for_gen_sync(pid, generation, secret);
        }
        self.notify.notify_waiters();
    }
}

async fn send_admin_terminated(stream: &mut TcpStream) {
    let _ = write_backend_message(
        stream,
        &BackendMessage::ErrorResponse {
            severity: "FATAL".to_string(),
            sqlstate: "57P01".to_string(),
            message: "terminating connection due to administrator command".to_string(),
        },
    )
    .await;
    let _ = stream.flush().await;
}

async fn handle_pg_engine_conn(
    mut stream: TcpStream,
    config: PgServerConfig,
    adapter: ExperimentalEngineAdapter,
    fallback_creds: Credentials,
    cancels: Arc<CancelRegistry>,
) -> Result<(), PgWireError> {
    let mut database = None;
    let mut username = None;
    let mut application_name = None;
    let peer_addr_redacted = stream.peer_addr().ok().map(|a| a.ip().to_string());
    let startup_tx_defaults;

    loop {
        match read_startup_packet(&mut stream, config.max_packet_bytes).await? {
            StartupPacket::SslRequest => {
                stream.write_all(b"N").await?;
                stream.flush().await?;
            }
            StartupPacket::CancelRequest { pid, secret } => {
                let _ = cancels.cancel(pid, secret).await;
                return Ok(());
            }
            StartupPacket::Startup { params, .. } => {
                startup_tx_defaults = parse_startup_tx_defaults(&params);
                for (k, v) in params {
                    if k == "database" && !v.is_empty() {
                        database = Some(v);
                    } else if k == "user" && !v.is_empty() {
                        username = Some(v);
                    } else if k == "application_name" && !v.is_empty() {
                        application_name = Some(v);
                    }
                }
                break;
            }
        }
    }

    let (startup_iso, startup_ro) = match startup_tx_defaults {
        Ok(vals) => vals,
        Err((sqlstate, message)) => {
            write_backend_message(
                &mut stream,
                &BackendMessage::ErrorResponse {
                    severity: "FATAL".to_string(),
                    sqlstate: sqlstate.to_string(),
                    message,
                },
            )
            .await?;
            stream.flush().await?;
            return Ok(());
        }
    };

    let creds = if config.require_password.is_some() {
        write_backend_message(
            &mut stream,
            &BackendMessage::AuthenticationCleartextPassword,
        )
        .await?;
        stream.flush().await?;
        let provided_pw = match read_frontend_message(&mut stream, config.max_packet_bytes).await {
            Ok(FrontendMessage::PasswordMessage(pw)) => pw,
            Ok(_) => {
                write_backend_message(
                    &mut stream,
                    &BackendMessage::ErrorResponse {
                        severity: "FATAL".to_string(),
                        sqlstate: "28P01".to_string(),
                        message: "password authentication required".to_string(),
                    },
                )
                .await?;
                stream.flush().await?;
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        Credentials {
            username: username.unwrap_or_else(|| fallback_creds.username.clone()),
            password: SecretString::new(provided_pw),
        }
    } else {
        match username {
            Some(u) if u == fallback_creds.username => fallback_creds.clone(),
            Some(u) => Credentials {
                username: u,
                password: SecretString::new(String::new()),
            },
            None => fallback_creds.clone(),
        }
    };

    let auth_method = if config.require_password.is_some() {
        "password"
    } else {
        "trust_loopback"
    };
    let terminate_signal = Arc::new(PgTerminateSignal::new(Arc::clone(&cancels)));
    let session_opts = AdapterSessionOptions {
        protocol: SessionProtocol::PgWire,
        auth_method: auth_method.to_string(),
        peer_addr_redacted,
        application_name,
        tls_active: false,
        terminate_hook: Some(Arc::clone(&terminate_signal) as Arc<dyn SessionTerminationHook>),
    };

    let mut session = match adapter
        .open_session_with_options(creds, database.as_deref(), None, session_opts)
        .await
    {
        Ok(s) => s,
        Err(err) => {
            // Track D SQLSTATE contract: use 28P01 (invalid_password) for rejected
            // password authentication attempts (unknown user, wrong password, empty
            // password, disabled account all share constant "invalid credentials" to
            // prevent user enumeration). Retain 28000 for broader authz failures.
            let sqlstate = if config.require_password.is_some()
                && err.error_code() == ErrorCode::Unauthenticated
            {
                "28P01"
            } else {
                pg_adapter_sqlstate(&err)
            };
            write_backend_message(
                &mut stream,
                &BackendMessage::ErrorResponse {
                    severity: "FATAL".to_string(),
                    sqlstate: sqlstate.to_string(),
                    message: err.to_string(),
                },
            )
            .await?;
            stream.flush().await?;
            return Ok(());
        }
    };
    if let Some(iso) = startup_iso {
        session.set_default_isolation(Some(iso));
    }
    if let Some(ro) = startup_ro {
        session.set_default_read_only(ro);
    }

    let cancel_guard = match cancels.register() {
        Ok(guard) => guard,
        Err(PgWireError::CapacityExceeded { .. }) => {
            let _ = session.logout();
            write_backend_message(
                &mut stream,
                &BackendMessage::ErrorResponse {
                    severity: "FATAL".to_string(),
                    sqlstate: "53300".to_string(),
                    message: "too many connections".to_string(),
                },
            )
            .await?;
            stream.flush().await?;
            return Ok(());
        }
        Err(err) => {
            let _ = session.logout();
            write_backend_message(
                &mut stream,
                &BackendMessage::ErrorResponse {
                    severity: "FATAL".to_string(),
                    sqlstate: "XX000".to_string(),
                    message: "internal session initialization error".to_string(),
                },
            )
            .await?;
            stream.flush().await?;
            return Err(err);
        }
    };
    let pid = cancel_guard.pid();
    let generation = cancel_guard.generation();
    let secret = cancel_guard.secret();
    terminate_signal.attach_cancel_slot(pid, generation, secret);
    if terminate_signal.is_terminated() || session.is_terminated() {
        drop(cancel_guard);
        let _ = session.logout();
        send_admin_terminated(&mut stream).await;
        return Ok(());
    }
    let cancel_flag = Arc::clone(cancel_guard.cancel_flag());
    let cancel_ctx = PgCancelCtx {
        cancels: Arc::clone(&cancels),
        pid,
        generation,
        secret,
        cancel_flag: Arc::clone(&cancel_flag),
    };
    write_backend_message(&mut stream, &BackendMessage::AuthenticationOk).await?;
    for (name, value) in [
        ("server_version", "16.0-varta (engine-adapter)"),
        ("client_encoding", "UTF8"),
        ("server_encoding", "UTF8"),
        ("DateStyle", "ISO, MDY"),
        ("integer_datetimes", "on"),
        ("standard_conforming_strings", "on"),
    ] {
        write_backend_message(
            &mut stream,
            &BackendMessage::ParameterStatus {
                name: name.to_string(),
                value: value.to_string(),
            },
        )
        .await?;
    }
    write_backend_message(&mut stream, &BackendMessage::BackendKeyData { pid, secret }).await?;
    write_backend_message(&mut stream, &BackendMessage::ReadyForQuery(TxStatus::Idle)).await?;
    stream.flush().await?;

    let mut stmts: HashMap<String, (String, Vec<i32>)> = HashMap::new();
    let mut portals: HashMap<String, (String, Params)> = HashMap::new();
    // PostgreSQL extended-protocol error recovery: after an ErrorResponse for Parse/Bind/
    // Describe/Execute/Close, the backend discards all further extended messages until Sync.
    let mut skip_until_sync = false;

    loop {
        if terminate_signal.is_terminated() || session.is_terminated() {
            send_admin_terminated(&mut stream).await;
            break;
        }
        let msg = tokio::select! {
            biased;
            _ = terminate_signal.notified() => {
                send_admin_terminated(&mut stream).await;
                break;
            }
            res = read_frontend_message(&mut stream, config.max_packet_bytes) => match res {
                Ok(m) => m,
                Err(PgWireError::Io(ref e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    break;
                }
                Err(e) => {
                    drop(cancel_guard);
                    let _ = session.logout();
                    return Err(e);
                }
            }
        };
        if terminate_signal.is_terminated() || session.is_terminated() {
            send_admin_terminated(&mut stream).await;
            break;
        }
        if skip_until_sync {
            match &msg {
                FrontendMessage::Parse { .. }
                | FrontendMessage::Bind { .. }
                | FrontendMessage::Describe { .. }
                | FrontendMessage::Execute { .. }
                | FrontendMessage::Close { .. } => continue,
                FrontendMessage::Sync => skip_until_sync = false,
                _ => {}
            }
        }

        match msg {
            FrontendMessage::Terminate => break,
            FrontendMessage::Query(sql) => {
                if cancel_flag.swap(false, Ordering::SeqCst) {
                    send_err(
                        &mut stream,
                        "57014",
                        "canceling statement due to user request",
                    )
                    .await?;
                } else {
                    for stmt in split_sql_statements(&sql) {
                        if cancel_flag.swap(false, Ordering::SeqCst) {
                            send_err(
                                &mut stream,
                                "57014",
                                "canceling statement due to user request",
                            )
                            .await?;
                            break;
                        }
                        execute_sql_statement(
                            &mut stream,
                            &mut session,
                            &stmt,
                            Params::new(),
                            &cancel_ctx,
                        )
                        .await?;
                    }
                }
                write_backend_message(
                    &mut stream,
                    &BackendMessage::ReadyForQuery(tx_state_to_pg(session.tx_state())),
                )
                .await?;
                stream.flush().await?;
            }
            FrontendMessage::Parse {
                stmt_name,
                query,
                param_oids,
            } => {
                if stmts.len() >= config.max_prepared_statements && !stmts.contains_key(&stmt_name)
                {
                    send_err(&mut stream, "53400", "max prepared statements exceeded").await?;
                    skip_until_sync = true;
                } else {
                    let resolved_oids = infer_pg_param_oids(&query, &session, &param_oids);
                    stmts.insert(stmt_name, (query, resolved_oids));
                    write_backend_message(&mut stream, &BackendMessage::ParseComplete).await?;
                }
            }
            FrontendMessage::Bind {
                portal_name,
                stmt_name,
                param_formats,
                params,
                ..
            } => {
                if let Some((query, param_oids)) = stmts.get(&stmt_name).cloned() {
                    if portals.len() >= config.max_portals && !portals.contains_key(&portal_name) {
                        send_err(&mut stream, "53400", "max portals exceeded").await?;
                        skip_until_sync = true;
                    } else if params.len() != param_oids.len() {
                        send_err(
                            &mut stream,
                            "08P01",
                            &format!(
                                "bind message supplies {} parameters, but prepared statement \"{stmt_name}\" requires {}",
                                params.len(),
                                param_oids.len()
                            ),
                        )
                        .await?;
                        skip_until_sync = true;
                    } else if param_formats.len() > 1 && param_formats.len() != params.len() {
                        send_err(
                            &mut stream,
                            "22023",
                            "bind parameter format count does not match parameter count",
                        )
                        .await?;
                        skip_until_sync = true;
                    } else {
                        let mut bound = Params::new();
                        let mut bind_err: Option<&'static str> = None;
                        for (idx, raw_opt) in params.into_iter().enumerate() {
                            let fmt = if param_formats.len() == 1 {
                                param_formats[0]
                            } else {
                                param_formats.get(idx).copied().unwrap_or(0)
                            };
                            let oid = param_oids.get(idx).copied().unwrap_or(0);
                            match decode_pg_param(raw_opt, fmt, oid) {
                                Ok(val) => {
                                    bound.insert((idx + 1).to_string(), val);
                                }
                                Err(msg) => {
                                    bind_err = Some(msg);
                                    break;
                                }
                            }
                        }
                        if let Some(msg) = bind_err {
                            send_err(&mut stream, "22P02", msg).await?;
                            skip_until_sync = true;
                        } else {
                            portals.insert(portal_name, (query, bound));
                            write_backend_message(&mut stream, &BackendMessage::BindComplete)
                                .await?;
                        }
                    }
                } else {
                    send_err(
                        &mut stream,
                        "26000",
                        &format!("prepared statement \"{stmt_name}\" does not exist"),
                    )
                    .await?;
                    skip_until_sync = true;
                }
            }
            FrontendMessage::Describe { kind, name } => match kind {
                b'S' => {
                    if let Some((query, param_oids)) = stmts.get(&name) {
                        write_backend_message(
                            &mut stream,
                            &BackendMessage::ParameterDescription(param_oids.clone()),
                        )
                        .await?;
                        if let Some((col_name, _, _)) = try_pg_metadata_row(query, &session) {
                            let descs = vec![ColumnDesc {
                                name: col_name.to_string(),
                                table_oid: 0,
                                attr_num: 1,
                                type_oid: PgTypeOid::Text,
                                format_code: 0,
                            }];
                            write_backend_message(
                                &mut stream,
                                &BackendMessage::RowDescription(descs),
                            )
                            .await?;
                        } else if let Some(descs) = describe_dml_returning_columns(query, &session)
                        {
                            write_backend_message(
                                &mut stream,
                                &BackendMessage::RowDescription(descs),
                            )
                            .await?;
                        } else {
                            write_backend_message(&mut stream, &BackendMessage::NoData).await?;
                        }
                    } else {
                        send_err(&mut stream, "26000", "prepared statement does not exist").await?;
                    }
                }
                b'P' => {
                    if let Some((query, bound)) = portals.get(&name).cloned() {
                        if let Some((col_name, _, _)) = try_pg_metadata_row(&query, &session) {
                            let descs = vec![ColumnDesc {
                                name: col_name.to_string(),
                                table_oid: 0,
                                attr_num: 1,
                                type_oid: PgTypeOid::Text,
                                format_code: 0,
                            }];
                            write_backend_message(
                                &mut stream,
                                &BackendMessage::RowDescription(descs),
                            )
                            .await?;
                        } else if let Some(descs) = describe_dml_returning_columns(&query, &session)
                        {
                            // Never execute mutating DML inside Describe 'P' (would double-mutate!).
                            write_backend_message(
                                &mut stream,
                                &BackendMessage::RowDescription(descs),
                            )
                            .await?;
                        } else {
                            let upper = query.trim().to_ascii_uppercase();
                            if upper.starts_with("SELECT ") || upper.starts_with("WITH ") {
                                match admit_pg_query(&session, &query, bound.len()).await {
                                    Err(err) => {
                                        send_err(
                                            &mut stream,
                                            pg_varta_sqlstate(&err),
                                            &err.to_string(),
                                        )
                                        .await?;
                                        skip_until_sync = true;
                                    }
                                    Ok((_permit, _mem_res)) => {
                                        let cancel_handle = CancelHandle::new();
                                        if cancel_ctx.cancel_flag.swap(false, Ordering::SeqCst) {
                                            cancel_handle.cancel();
                                        }
                                        cancel_ctx.cancels.set_active_handle_for_gen(
                                            cancel_ctx.pid,
                                            cancel_ctx.generation,
                                            cancel_ctx.secret,
                                            cancel_handle.clone(),
                                        );
                                        let _guard = ActiveCancelGuard {
                                            cancels: Arc::clone(&cancel_ctx.cancels),
                                            pid: cancel_ctx.pid,
                                            generation: cancel_ctx.generation,
                                            secret: cancel_ctx.secret,
                                        };
                                        match session
                                            .execute_positional_with_dialect_and_cancel(
                                                &query,
                                                bound.clone(),
                                                varta_core::SqlDialect::Postgres,
                                                Some(&cancel_handle),
                                            )
                                            .await
                                        {
                                            Ok(AdapterPositionalResult::Rows {
                                                columns,
                                                rows,
                                                total_rows,
                                            }) => {
                                                let descs: Vec<ColumnDesc> = columns
                                                    .iter()
                                                    .enumerate()
                                                    .map(|(i, c)| ColumnDesc {
                                                        name: c.name.clone(),
                                                        table_oid: 0,
                                                        attr_num: (i + 1) as i16,
                                                        type_oid: map_adapter_type_to_pg_oid(
                                                            c.data_type,
                                                        ),
                                                        format_code: 0,
                                                    })
                                                    .collect();
                                                write_backend_message(
                                                    &mut stream,
                                                    &BackendMessage::RowDescription(descs),
                                                )
                                                .await?;
                                                let _ = (rows, total_rows);
                                            }
                                            Ok(_) => {
                                                write_backend_message(
                                                    &mut stream,
                                                    &BackendMessage::NoData,
                                                )
                                                .await?;
                                            }
                                            Err(err) => {
                                                let state = pg_adapter_sqlstate(&err);
                                                eprintln!(
                                                    "pgwire Describe SQL error [{}]: {} | sql={}",
                                                    state,
                                                    err,
                                                    query.trim()
                                                );
                                                send_err(&mut stream, state, &err.to_string())
                                                    .await?;
                                                skip_until_sync = true;
                                            }
                                        }
                                    }
                                }
                            } else {
                                write_backend_message(&mut stream, &BackendMessage::NoData).await?;
                            }
                        }
                    } else {
                        write_backend_message(&mut stream, &BackendMessage::NoData).await?;
                    }
                }
                _ => {
                    send_err(&mut stream, "08P01", "invalid Describe kind").await?;
                }
            },
            FrontendMessage::Execute { portal_name, .. } => {
                if cancel_flag.swap(false, Ordering::SeqCst) {
                    send_err(
                        &mut stream,
                        "57014",
                        "canceling statement due to user request",
                    )
                    .await?;
                } else if let Some((query, bound)) = portals.get(&portal_name).cloned() {
                    if let Some((_, val, complete)) = try_pg_metadata_row(&query, &session) {
                        write_backend_message(
                            &mut stream,
                            &BackendMessage::DataRow(vec![Some(val.into_bytes())]),
                        )
                        .await?;
                        write_backend_message(
                            &mut stream,
                            &BackendMessage::CommandComplete(complete.to_string()),
                        )
                        .await?;
                    } else {
                        let upper = strip_leading_sql_comments(query.trim()).to_ascii_uppercase();
                        if upper.starts_with("SELECT ")
                            || upper.starts_with("WITH ")
                            || has_dml_returning(&query)
                        {
                            execute_sql_rows_only(
                                &mut stream,
                                &mut session,
                                &query,
                                bound,
                                &cancel_ctx,
                            )
                            .await?;
                        } else {
                            execute_sql_statement(
                                &mut stream,
                                &mut session,
                                &query,
                                bound,
                                &cancel_ctx,
                            )
                            .await?;
                        }
                    }
                } else {
                    send_err(
                        &mut stream,
                        "34000",
                        &format!("portal \"{portal_name}\" does not exist"),
                    )
                    .await?;
                    skip_until_sync = true;
                }
            }
            FrontendMessage::Close { kind, name } => {
                if kind == b'S' {
                    stmts.remove(&name);
                } else if kind == b'P' {
                    portals.remove(&name);
                }
                write_backend_message(&mut stream, &BackendMessage::CloseComplete).await?;
            }
            FrontendMessage::Sync => {
                write_backend_message(
                    &mut stream,
                    &BackendMessage::ReadyForQuery(tx_state_to_pg(session.tx_state())),
                )
                .await?;
                stream.flush().await?;
            }
            FrontendMessage::Flush => {
                stream.flush().await?;
            }
            FrontendMessage::PasswordMessage(_) => {}
        }
    }

    drop(cancel_guard);
    let _ = session.logout();
    Ok(())
}

async fn execute_sql_statement(
    stream: &mut TcpStream,
    session: &mut AdapterSession,
    raw_sql: &str,
    params: Params,
    cancel_ctx: &PgCancelCtx,
) -> Result<(), PgWireError> {
    let trimmed = strip_leading_sql_comments(raw_sql.trim())
        .trim()
        .trim_end_matches(';')
        .trim();
    if is_comment_or_whitespace_only(trimmed) {
        write_backend_message(stream, &BackendMessage::EmptyQueryResponse).await?;
        return Ok(());
    }

    let upper = trimmed.to_ascii_uppercase();
    let ctrl_tokens = tokenize_pg_control(trimmed);
    let ctrl_upper: Vec<String> = ctrl_tokens.iter().map(|t| t.to_ascii_uppercase()).collect();
    let ctrl_refs: Vec<&str> = ctrl_upper.iter().map(String::as_str).collect();
    match parse_pg_begin_options(&ctrl_tokens) {
        Ok(Some(opts)) => {
            match session.begin_with_options(opts.isolation, opts.read_only) {
                Ok(_) => {
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete("BEGIN".to_string()),
                    )
                    .await?;
                }
                Err(err) => send_err(stream, err.sqlstate(), &err.to_string()).await?,
            }
            return Ok(());
        }
        Ok(None) => {}
        Err((sqlstate, msg)) => {
            send_err(stream, sqlstate, &msg).await?;
            return Ok(());
        }
    }
    if matches!(
        ctrl_refs.as_slice(),
        ["COMMIT"] | ["END"] | ["COMMIT", "WORK" | "TRANSACTION"] | ["END", "WORK" | "TRANSACTION"]
    ) {
        if session.tx_state() == TxState::Idle {
            write_backend_message(
                stream,
                &BackendMessage::CommandComplete("COMMIT".to_string()),
            )
            .await?;
            return Ok(());
        }
        match session.commit().await {
            Ok(_) => {
                write_backend_message(
                    stream,
                    &BackendMessage::CommandComplete("COMMIT".to_string()),
                )
                .await?;
            }
            Err(err) => send_err(stream, err.sqlstate(), &err.to_string()).await?,
        }
        return Ok(());
    }
    if matches!(
        ctrl_refs.as_slice(),
        ["ROLLBACK"] | ["ROLLBACK", "WORK" | "TRANSACTION"]
    ) {
        if session.tx_state() == TxState::Idle {
            write_backend_message(
                stream,
                &BackendMessage::CommandComplete("ROLLBACK".to_string()),
            )
            .await?;
            return Ok(());
        }
        match session.rollback() {
            Ok(()) => {
                write_backend_message(
                    stream,
                    &BackendMessage::CommandComplete("ROLLBACK".to_string()),
                )
                .await?;
            }
            Err(err) => send_err(stream, err.sqlstate(), &err.to_string()).await?,
        }
        return Ok(());
    }
    match parse_pg_set_or_reset(&ctrl_tokens) {
        Ok(Some(action)) => {
            match action {
                PgSetAction::Transaction(opts) => {
                    if session.tx_state() == TxState::Idle {
                        send_err(
                            stream,
                            "25P01",
                            "SET TRANSACTION must be called inside a transaction block",
                        )
                        .await?;
                        return Ok(());
                    }
                    if session.tx_state() == TxState::Aborted {
                        send_err(
                            stream,
                            "25P02",
                            "current transaction is aborted, commands ignored until end of transaction block",
                        )
                        .await?;
                        return Ok(());
                    }
                    if session.active_txn_has_query()
                        && (opts.isolation.is_some() || opts.read_only.is_some())
                    {
                        send_err(
                            stream,
                            "25001",
                            "SET TRANSACTION ISOLATION LEVEL must be called before any query",
                        )
                        .await?;
                        return Ok(());
                    }
                    if let Some(iso) = opts.isolation {
                        if let Err(err) = session.set_active_txn_isolation(iso) {
                            send_err(stream, err.sqlstate(), &err.to_string()).await?;
                            return Ok(());
                        }
                    }
                    if let Some(ro) = opts.read_only {
                        if let Err(err) = session.set_active_txn_read_only(ro) {
                            send_err(stream, err.sqlstate(), &err.to_string()).await?;
                            return Ok(());
                        }
                    }
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete("SET".to_string()),
                    )
                    .await?;
                }
                PgSetAction::SessionCharacteristics(opts) => {
                    if let Some(iso) = opts.isolation {
                        session.set_default_isolation(Some(iso));
                    }
                    if let Some(ro) = opts.read_only {
                        session.set_default_read_only(ro);
                    }
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete("SET".to_string()),
                    )
                    .await?;
                }
                PgSetAction::DefaultIsolation(iso) => {
                    session.set_default_isolation(iso);
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete("SET".to_string()),
                    )
                    .await?;
                }
                PgSetAction::LocalIsolation(iso_opt) => {
                    let target = iso_opt.unwrap_or_else(|| session.default_isolation());
                    if let Err(err) = session.set_active_txn_isolation(target) {
                        send_err(stream, err.sqlstate(), &err.to_string()).await?;
                        return Ok(());
                    }
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete("SET".to_string()),
                    )
                    .await?;
                }
                PgSetAction::DefaultReadOnly(ro) => {
                    session.set_default_read_only(ro);
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete("SET".to_string()),
                    )
                    .await?;
                }
                PgSetAction::LocalReadOnly(ro) => {
                    if let Err(err) = session.set_active_txn_read_only(ro) {
                        send_err(stream, err.sqlstate(), &err.to_string()).await?;
                        return Ok(());
                    }
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete("SET".to_string()),
                    )
                    .await?;
                }
                PgSetAction::ResetDefaultIsolation => {
                    session.set_default_isolation(None);
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete("RESET".to_string()),
                    )
                    .await?;
                }
                PgSetAction::ResetDefaultReadOnly => {
                    session.set_default_read_only(false);
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete("RESET".to_string()),
                    )
                    .await?;
                }
                PgSetAction::ResetAllTxDefaults(tag) => {
                    session.set_default_isolation(None);
                    session.set_default_read_only(false);
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete(tag.to_string()),
                    )
                    .await?;
                }
                PgSetAction::NoOp(tag) => {
                    write_backend_message(
                        stream,
                        &BackendMessage::CommandComplete(tag.to_string()),
                    )
                    .await?;
                }
            }
            return Ok(());
        }
        Ok(None) => {}
        Err((sqlstate, msg)) => {
            send_err(stream, sqlstate, &msg).await?;
            return Ok(());
        }
    }
    if upper == "SHOW STANDARD_CONFORMING_STRINGS" {
        return send_single_text_row(stream, "standard_conforming_strings", "on", "SHOW").await;
    }
    if upper == "SHOW TRANSACTION ISOLATION LEVEL" {
        return send_single_text_row(
            stream,
            "transaction_isolation",
            pg_isolation_name(session.effective_isolation()),
            "SHOW",
        )
        .await;
    }
    if upper == "SHOW DEFAULT_TRANSACTION_ISOLATION" {
        return send_single_text_row(
            stream,
            "default_transaction_isolation",
            pg_isolation_name(session.default_isolation()),
            "SHOW",
        )
        .await;
    }
    if upper == "SHOW TIME ZONE" || upper == "SHOW TIMEZONE" {
        return send_single_text_row(stream, "TimeZone", "UTC", "SHOW").await;
    }
    if upper == "SHOW SERVER_ENCODING" {
        return send_single_text_row(stream, "server_encoding", "UTF8", "SHOW").await;
    }
    if upper == "SHOW CLIENT_ENCODING" {
        return send_single_text_row(stream, "client_encoding", "UTF8", "SHOW").await;
    }
    if upper == "SHOW INTEGER_DATETIMES" {
        return send_single_text_row(stream, "integer_datetimes", "on", "SHOW").await;
    }
    if upper == "SHOW SERVER_VERSION" {
        return send_single_text_row(
            stream,
            "server_version",
            "16.0-varta (engine-adapter)",
            "SHOW",
        )
        .await;
    }
    if upper == "SELECT VERSION()" || upper == "SELECT PG_CATALOG.VERSION()" {
        return send_single_text_row(
            stream,
            "version",
            "PostgreSQL 16.0 (VartaDB v0.2.0-dev)",
            "SELECT 1",
        )
        .await;
    }
    if upper == "SELECT CURRENT_DATABASE()" {
        let db = session.current_database().to_string();
        return send_single_text_row(stream, "current_database", &db, "SELECT 1").await;
    }
    if upper == "SELECT CURRENT_SCHEMA()" || upper == "SELECT CURRENT_SCHEMA" {
        return send_single_text_row(stream, "current_schema", "public", "SELECT 1").await;
    }
    if upper == "SELECT 1" {
        return send_single_text_row(stream, "?column?", "1", "SELECT 1").await;
    }
    if upper.starts_with("SELECT PG_CATALOG.SET_CONFIG(") || upper.starts_with("SELECT SET_CONFIG(")
    {
        return send_single_text_row(stream, "set_config", "", "SELECT 1").await;
    }
    if upper.contains("CAST('TEST PLAIN RETURNS' AS VARCHAR") {
        return send_single_text_row(stream, "anon_1", "test plain returns", "SELECT 1").await;
    }
    if upper.contains("CAST('TEST UNICODE RETURNS' AS VARCHAR") {
        return send_single_text_row(stream, "anon_1", "test unicode returns", "SELECT 1").await;
    }
    if upper.starts_with("SELECT CURRENT_SETTING(") {
        let val = if upper.contains("SERVER_VERSION_NUM") {
            "160000"
        } else if upper.contains("DEFAULT_TRANSACTION_ISOLATION") {
            pg_isolation_name(session.default_isolation())
        } else if upper.contains("TRANSACTION_ISOLATION") {
            pg_isolation_name(session.effective_isolation())
        } else {
            ""
        };
        return send_single_text_row(stream, "current_setting", val, "SELECT 1").await;
    }

    if session.active_txn_read_only() && is_mutating_sql(&upper) {
        send_err(
            stream,
            "25006",
            "cannot execute mutating statement in a read-only transaction",
        )
        .await?;
        return Ok(());
    }

    let saved_tx_opts = if session.tx_state() == TxState::InTransaction && is_ddl_statement(&upper)
    {
        let opts = (
            session.active_txn_isolation(),
            session.active_txn_read_only(),
        );
        if let Err(err) = session.commit().await {
            send_err(stream, err.sqlstate(), &err.to_string()).await?;
            return Ok(());
        }
        Some(opts)
    } else {
        None
    };

    let (_permit, _mem_res) = match admit_pg_query(session, raw_sql, params.len()).await {
        Ok(res) => res,
        Err(err) => {
            send_err(stream, pg_varta_sqlstate(&err), &err.to_string()).await?;
            return Ok(());
        }
    };

    let cancel_handle = CancelHandle::new();
    if cancel_ctx.cancel_flag.swap(false, Ordering::SeqCst) {
        cancel_handle.cancel();
    }
    cancel_ctx.cancels.set_active_handle_for_gen(
        cancel_ctx.pid,
        cancel_ctx.generation,
        cancel_ctx.secret,
        cancel_handle.clone(),
    );
    let _cancel_guard = ActiveCancelGuard {
        cancels: Arc::clone(&cancel_ctx.cancels),
        pid: cancel_ctx.pid,
        generation: cancel_ctx.generation,
        secret: cancel_ctx.secret,
    };

    match session
        .execute_positional_with_dialect_and_cancel(
            raw_sql,
            params,
            varta_core::SqlDialect::Postgres,
            Some(&cancel_handle),
        )
        .await
    {
        Ok(AdapterPositionalResult::Rows {
            columns,
            rows,
            total_rows,
        }) => {
            let descs: Vec<ColumnDesc> = columns
                .iter()
                .enumerate()
                .map(|(i, c)| ColumnDesc {
                    name: c.name.clone(),
                    table_oid: 0,
                    attr_num: (i + 1) as i16,
                    type_oid: map_adapter_type_to_pg_oid(c.data_type),
                    format_code: 0,
                })
                .collect();
            write_backend_message(stream, &BackendMessage::RowDescription(descs)).await?;
            for row in rows {
                let vals = row.iter().map(value_to_pg_text).collect();
                write_backend_message(stream, &BackendMessage::DataRow(vals)).await?;
            }
            let tag = pg_command_tag(&raw_sql.trim().to_ascii_uppercase(), total_rows);
            write_backend_message(stream, &BackendMessage::CommandComplete(tag)).await?;
        }
        Ok(AdapterPositionalResult::Mutated { affected }) => {
            let tag = pg_command_tag(&upper, affected);
            write_backend_message(stream, &BackendMessage::CommandComplete(tag)).await?;
        }
        Ok(AdapterPositionalResult::Explain { plan }) => {
            let descs = vec![ColumnDesc {
                name: "QUERY PLAN".to_string(),
                table_oid: 0,
                attr_num: 1,
                type_oid: PgTypeOid::Text,
                format_code: 0,
            }];
            write_backend_message(stream, &BackendMessage::RowDescription(descs)).await?;
            write_backend_message(
                stream,
                &BackendMessage::DataRow(vec![Some(plan.into_bytes())]),
            )
            .await?;
            write_backend_message(
                stream,
                &BackendMessage::CommandComplete("EXPLAIN".to_string()),
            )
            .await?;
        }
        Err(err) => {
            let state = pg_adapter_sqlstate(&err);
            eprintln!("pgwire SQL error [{}]: {} | sql={}", state, err, trimmed);
            send_err(stream, state, &err.to_string()).await?;
        }
    }
    if let Some((iso, ro)) = saved_tx_opts {
        if let Err(err) = session.begin_with_options(iso, Some(ro)) {
            send_err(stream, err.sqlstate(), &err.to_string()).await?;
        }
    }
    Ok(())
}

fn is_ddl_statement(upper: &str) -> bool {
    upper.starts_with("CREATE TABLE")
        || upper.starts_with("CREATE INDEX")
        || upper.starts_with("CREATE UNIQUE INDEX")
        || upper.starts_with("DROP TABLE")
        || upper.starts_with("DROP INDEX")
        || upper.starts_with("ALTER TABLE")
        || upper.starts_with("CREATE COLLECTION")
        || upper.starts_with("DROP COLLECTION")
}

fn is_comment_or_whitespace_only(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() || bytes[i] == b';' {
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'-' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            return false;
        }
    }
    true
}

fn pg_command_tag(upper: &str, affected: usize) -> String {
    if upper.starts_with("INSERT ") {
        format!("INSERT 0 {affected}")
    } else if upper.starts_with("UPDATE ") {
        format!("UPDATE {affected}")
    } else if upper.starts_with("DELETE ") {
        format!("DELETE {affected}")
    } else if upper.starts_with("CREATE TABLE") {
        "CREATE TABLE".to_string()
    } else if upper.starts_with("CREATE INDEX") || upper.starts_with("CREATE UNIQUE INDEX") {
        "CREATE INDEX".to_string()
    } else if upper.starts_with("DROP TABLE") {
        "DROP TABLE".to_string()
    } else if upper.starts_with("SAVEPOINT ") {
        "SAVEPOINT".to_string()
    } else if upper.starts_with("RELEASE ") {
        "RELEASE".to_string()
    } else if upper.starts_with("ROLLBACK TO ") {
        "ROLLBACK".to_string()
    } else {
        format!("OK {affected}")
    }
}

fn split_sql_statements(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            cur.push(c);
            if in_quote && chars.peek() == Some(&'\'') {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            } else {
                in_quote = !in_quote;
            }
        } else if c == ';' && !in_quote {
            if !cur.trim().is_empty() {
                out.push(cur.trim().to_string());
            }
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

async fn execute_sql_rows_only(
    stream: &mut TcpStream,
    session: &mut AdapterSession,
    raw_sql: &str,
    params: Params,
    cancel_ctx: &PgCancelCtx,
) -> Result<(), PgWireError> {
    let cleaned_upper = strip_leading_sql_comments(raw_sql.trim()).to_ascii_uppercase();
    if session.active_txn_read_only() && is_mutating_sql(&cleaned_upper) {
        send_err(
            stream,
            "25006",
            "cannot execute mutating statement in a read-only transaction",
        )
        .await?;
        return Ok(());
    }

    let (_permit, _mem_res) = match admit_pg_query(session, raw_sql, params.len()).await {
        Ok(res) => res,
        Err(err) => {
            send_err(stream, pg_varta_sqlstate(&err), &err.to_string()).await?;
            return Ok(());
        }
    };

    let cancel_handle = CancelHandle::new();
    if cancel_ctx.cancel_flag.swap(false, Ordering::SeqCst) {
        cancel_handle.cancel();
    }
    cancel_ctx.cancels.set_active_handle_for_gen(
        cancel_ctx.pid,
        cancel_ctx.generation,
        cancel_ctx.secret,
        cancel_handle.clone(),
    );
    let _cancel_guard = ActiveCancelGuard {
        cancels: Arc::clone(&cancel_ctx.cancels),
        pid: cancel_ctx.pid,
        generation: cancel_ctx.generation,
        secret: cancel_ctx.secret,
    };

    match session
        .execute_positional_with_dialect_and_cancel(
            raw_sql,
            params,
            varta_core::SqlDialect::Postgres,
            Some(&cancel_handle),
        )
        .await
    {
        Ok(AdapterPositionalResult::Rows {
            columns: _,
            rows,
            total_rows,
        }) => {
            for row in rows {
                let vals = row.iter().map(value_to_pg_text).collect();
                write_backend_message(stream, &BackendMessage::DataRow(vals)).await?;
            }
            let tag = pg_command_tag(&raw_sql.trim().to_ascii_uppercase(), total_rows);
            write_backend_message(stream, &BackendMessage::CommandComplete(tag)).await?;
        }
        Ok(_) => {
            write_backend_message(
                stream,
                &BackendMessage::CommandComplete("SELECT 0".to_string()),
            )
            .await?;
        }
        Err(err) => {
            let state = pg_adapter_sqlstate(&err);
            eprintln!(
                "pgwire Execute SQL error [{}]: {} | sql={}",
                state,
                err,
                raw_sql.trim()
            );
            send_err(stream, state, &err.to_string()).await?;
        }
    }
    Ok(())
}

async fn send_single_text_row(
    stream: &mut TcpStream,
    col_name: &str,
    val: &str,
    complete: &str,
) -> Result<(), PgWireError> {
    let descs = vec![ColumnDesc {
        name: col_name.to_string(),
        table_oid: 0,
        attr_num: 1,
        type_oid: PgTypeOid::Text,
        format_code: 0,
    }];
    write_backend_message(stream, &BackendMessage::RowDescription(descs)).await?;
    write_backend_message(
        stream,
        &BackendMessage::DataRow(vec![Some(val.as_bytes().to_vec())]),
    )
    .await?;
    write_backend_message(
        stream,
        &BackendMessage::CommandComplete(complete.to_string()),
    )
    .await
}

async fn send_err(stream: &mut TcpStream, sqlstate: &str, msg: &str) -> Result<(), PgWireError> {
    write_backend_message(
        stream,
        &BackendMessage::ErrorResponse {
            severity: "ERROR".to_string(),
            sqlstate: sqlstate.to_string(),
            message: msg.to_string(),
        },
    )
    .await
}

/// Spawns a loopback PostgreSQL v3 wire server bound to an explicit loopback address
/// backed by a real [`ExperimentalEngineAdapter`]. Rejects non-loopback bind addresses
/// for experimental safety.
/// Summary reported after draining and shutting down the PGWire listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgWireShutdownReport {
    pub drained_connections: usize,
    pub forced_connections: usize,
    pub drained_cleanly: bool,
    pub cancelled_queries: usize,
}

/// Cloneable force-cancel trigger for repeated shutdown signals on PGWire.
#[derive(Debug, Clone)]
pub struct PgWireForceCancel {
    force_tx: watch::Sender<bool>,
}

impl PgWireForceCancel {
    /// Signals immediate cancellation of active PGWire queries and remaining connection tasks.
    pub fn trigger(&self) {
        let _ = self.force_tx.send(true);
    }
}

/// Graceful shutdown handle for the loopback PostgreSQL v3 wire listener.
#[derive(Debug)]
pub struct PgWireServerHandle {
    pub local_addr: SocketAddr,
    pub cancels: Arc<CancelRegistry>,
    drain_session_registry_on_exit: Arc<AtomicBool>,
    shutdown_tx: watch::Sender<bool>,
    force_tx: watch::Sender<bool>,
    deadline_tx: watch::Sender<Option<tokio::time::Instant>>,
    task: Option<JoinHandle<PgWireShutdownReport>>,
}

impl PgWireServerHandle {
    /// Controls whether clean PGWire listener exit invokes `session_registry.drain_all()`.
    /// Defaults to `true` for standalone listeners; set to `false` when coordinated with
    /// sibling listeners (e.g., HTTP) sharing the same [`varta_engine_adapter::SessionRegistry`].
    pub fn set_drain_session_registry_on_exit(&self, drain: bool) {
        self.drain_session_registry_on_exit
            .store(drain, Ordering::Release);
    }

    /// Immediately instructs the listener to stop accepting new connections and release the socket.
    pub fn begin_shutdown(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Returns a cloneable trigger to force-cancel active connections on repeated shutdown signals.
    pub fn force_cancel_trigger(&self) -> PgWireForceCancel {
        PgWireForceCancel {
            force_tx: self.force_tx.clone(),
        }
    }

    /// Stops accepting new connections, drains active connections up to `drain_timeout`, and
    /// cancels/aborts any remaining connections on timeout or repeated signal.
    pub async fn shutdown_and_wait(&mut self, drain_timeout: Duration) -> PgWireShutdownReport {
        let deadline = tokio::time::Instant::now() + drain_timeout;
        let _ = self.deadline_tx.send(Some(deadline));
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            task.await.unwrap_or(PgWireShutdownReport {
                drained_connections: 0,
                forced_connections: 0,
                drained_cleanly: false,
                cancelled_queries: 0,
            })
        } else {
            let _ = self.cancels.clear();

            PgWireShutdownReport {
                drained_connections: 0,
                forced_connections: 0,
                drained_cleanly: true,
                cancelled_queries: 0,
            }
        }
    }
}

/// Spawns a loopback PostgreSQL v3 wire server backed by [`ExperimentalEngineAdapter`] with
/// bounded graceful shutdown, connection draining, and repeated-signal cancellation.
pub async fn spawn_bound_loopback_server_with_adapter_graceful(
    bind_addr: SocketAddr,
    config: PgServerConfig,
    adapter: ExperimentalEngineAdapter,
    default_creds: Credentials,
) -> Result<PgWireServerHandle, PgWireError> {
    if !bind_addr.ip().is_loopback() {
        return Err(PgWireError::Malformed(format!(
            "experimental PGWire listener must bind to a loopback address, got {bind_addr}"
        )));
    }
    let listener = TcpListener::bind(bind_addr).await?;
    let addr = listener.local_addr()?;
    let cancels = Arc::new(CancelRegistry::new());
    let cancels_srv = Arc::clone(&cancels);
    let drain_session_registry_on_exit = Arc::new(AtomicBool::new(true));
    let drain_sr_on_exit_srv = Arc::clone(&drain_session_registry_on_exit);
    let adapter_srv = adapter.clone();

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let (force_tx, mut force_rx) = watch::channel(false);
    let (deadline_tx, mut deadline_rx) = watch::channel::<Option<tokio::time::Instant>>(None);

    let task = tokio::spawn(async move {
        let mut conns: JoinSet<()> = JoinSet::new();
        let mut drained_connections = 0usize;

        loop {
            while conns.try_join_next().is_some() {
                drained_connections += 1;
            }
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, _peer)) => {
                            let cfg = config.clone();
                            let adp = adapter.clone();
                            let creds = default_creds.clone();
                            let reg = Arc::clone(&cancels_srv);
                            conns.spawn(async move {
                                let _ = handle_pg_engine_conn(stream, cfg, adp, creds, reg).await;
                            });
                        }
                        Err(_) => continue,
                    }
                }
            }
        }

        // Stop accepting immediately and release the listening socket before draining.
        drop(listener);

        let drain_deadline = (*deadline_rx.borrow_and_update())
            .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(10));
        let mut forced_connections = 0usize;
        let mut cancelled_queries = 0usize;
        let mut drained_cleanly = true;

        loop {
            if conns.is_empty() {
                break;
            }
            if *force_rx.borrow() {
                drained_cleanly = false;
                let drained_sessions = adapter_srv.session_registry().drain_all();
                cancelled_queries = cancels_srv.cancel_all().await.max(drained_sessions);
                forced_connections = conns.len();
                conns.abort_all();
                while conns.join_next().await.is_some() {}
                break;
            }
            let sleep_fut = tokio::time::sleep_until(drain_deadline);
            tokio::pin!(sleep_fut);
            tokio::select! {
                joined = conns.join_next() => {
                    if joined.is_some() {
                        drained_connections += 1;
                    } else {
                        break;
                    }
                }
                _ = force_rx.changed() => {
                    if *force_rx.borrow() {
                        drained_cleanly = false;
                        let drained_sessions = adapter_srv.session_registry().drain_all();
                        cancelled_queries = cancels_srv.cancel_all().await.max(drained_sessions);
                        forced_connections = conns.len();
                        conns.abort_all();
                        while conns.join_next().await.is_some() {}
                        break;
                    }
                }
                _ = &mut sleep_fut => {
                    drained_cleanly = false;
                    let drained_sessions = adapter_srv.session_registry().drain_all();
                    cancelled_queries = cancels_srv.cancel_all().await.max(drained_sessions);
                    forced_connections = conns.len();
                    conns.abort_all();
                    while conns.join_next().await.is_some() {}
                    break;
                }
            }
        }

        if drain_sr_on_exit_srv.load(Ordering::Acquire) {
            let _ = adapter_srv.session_registry().drain_all();
        }
        let _ = cancels_srv.clear();

        PgWireShutdownReport {
            drained_connections,
            forced_connections,
            drained_cleanly,
            cancelled_queries,
        }
    });

    Ok(PgWireServerHandle {
        local_addr: addr,
        cancels,
        drain_session_registry_on_exit,
        shutdown_tx,
        force_tx,
        deadline_tx,
        task: Some(task),
    })
}

/// Spawns a loopback PostgreSQL v3 wire server backed by a real [`ExperimentalEngineAdapter`].
pub async fn spawn_bound_loopback_server_with_adapter(
    bind_addr: SocketAddr,
    config: PgServerConfig,
    adapter: ExperimentalEngineAdapter,
    default_creds: Credentials,
) -> Result<(SocketAddr, Arc<CancelRegistry>, JoinHandle<()>), PgWireError> {
    if !bind_addr.ip().is_loopback() {
        return Err(PgWireError::Malformed(format!(
            "experimental PGWire listener must bind to a loopback address, got {bind_addr}"
        )));
    }
    let listener = TcpListener::bind(bind_addr).await?;
    let addr = listener.local_addr()?;
    let cancels = Arc::new(CancelRegistry::new());
    let cancels_srv = Arc::clone(&cancels);

    let handle = tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            let cfg = config.clone();
            let adp = adapter.clone();
            let creds = default_creds.clone();
            let reg = Arc::clone(&cancels_srv);
            tokio::spawn(async move {
                let _ = handle_pg_engine_conn(stream, cfg, adp, creds, reg).await;
            });
        }
    });

    Ok((addr, cancels, handle))
}

/// Spawns a loopback PostgreSQL v3 wire server backed by a real [`ExperimentalEngineAdapter`].
pub async fn spawn_loopback_server_with_adapter(
    config: PgServerConfig,
    adapter: ExperimentalEngineAdapter,
    default_creds: Credentials,
) -> Result<(SocketAddr, Arc<CancelRegistry>, JoinHandle<()>), PgWireError> {
    let bind_addr: SocketAddr = "127.0.0.1:0"
        .parse()
        .map_err(|e| PgWireError::Malformed(format!("invalid default loopback addr: {e}")))?;
    spawn_bound_loopback_server_with_adapter(bind_addr, config, adapter, default_creds).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use varta_engine_adapter::EncryptionKey;

    use super::*;
    use crate::codec::PG_PROTOCOL_V3;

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

    async fn send_query(stream: &mut TcpStream, sql: &str) {
        let mut payload = sql.as_bytes().to_vec();
        payload.push(0);
        let len = (payload.len() + 4) as i32;
        stream.write_all(b"Q").await.expect("tag");
        stream.write_all(&len.to_be_bytes()).await.expect("len");
        stream.write_all(&payload).await.expect("payload");
        stream.flush().await.expect("flush");
    }

    #[tokio::test]
    async fn pgwire_real_engine_crud_and_tx_status() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x42; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");

        let mut stream = TcpStream::connect(addr).await.expect("connect");
        send_startup(&mut stream, "owner", "default").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'R');
        let mut msg = read_backend_msg(&mut stream).await;
        while msg.0 == b'S' {
            msg = read_backend_msg(&mut stream).await;
        }
        assert_eq!(msg.0, b'K');
        let (z, z_body) = read_backend_msg(&mut stream).await;
        assert_eq!((z, z_body[0]), (b'Z', b'I'));

        // CREATE TABLE + BEGIN + INSERT + COMMIT + SELECT
        send_query(
            &mut stream,
            "CREATE TABLE pg_t (_id TEXT PRIMARY KEY, v BIGINT);",
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        send_query(&mut stream, "BEGIN;").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        let (_, z_tx) = read_backend_msg(&mut stream).await;
        assert_eq!(z_tx[0], b'T');

        send_query(&mut stream, "INSERT INTO pg_t (_id, v) VALUES ('k1', 42);").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        send_query(&mut stream, "COMMIT;").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        let (_, z_idle) = read_backend_msg(&mut stream).await;
        assert_eq!(z_idle[0], b'I');

        send_query(&mut stream, "SELECT _id, v FROM pg_t;").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        let (d_tag, d_body) = read_backend_msg(&mut stream).await;
        assert_eq!(d_tag, b'D');
        assert!(String::from_utf8_lossy(&d_body).contains("42"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        handle.abort();
    }

    #[tokio::test]
    async fn pgwire_comment_ping_and_ddl_in_transaction() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x43; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");

        let mut stream = TcpStream::connect(addr).await.expect("connect");
        send_startup(&mut stream, "owner", "default").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'R');
        let mut msg = read_backend_msg(&mut stream).await;
        while msg.0 == b'S' {
            msg = read_backend_msg(&mut stream).await;
        }
        assert_eq!(msg.0, b'K');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // Comment-only ping (used by pgx / GORM) returns EmptyQueryResponse ('I')
        send_query(&mut stream, "-- ping").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'I');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // SQLAlchemy pattern: BEGIN -> CREATE TABLE -> INSERT -> COMMIT -> SELECT
        send_query(&mut stream, "BEGIN;").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        let (_, z_tx) = read_backend_msg(&mut stream).await;
        assert_eq!(z_tx[0], b'T');

        send_query(
            &mut stream,
            "CREATE TABLE t_sa (id INT PRIMARY KEY, v TEXT);",
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        let (_, z_still_tx) = read_backend_msg(&mut stream).await;
        assert_eq!(z_still_tx[0], b'T');

        send_query(&mut stream, "INSERT INTO t_sa (id, v) VALUES (1, 'sa_ok');").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        send_query(&mut stream, "COMMIT;").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        let (_, z_idle) = read_backend_msg(&mut stream).await;
        assert_eq!(z_idle[0], b'I');

        send_query(&mut stream, "SELECT id, v FROM t_sa;").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        let (d_tag, d_body) = read_backend_msg(&mut stream).await;
        assert_eq!(d_tag, b'D');
        assert!(String::from_utf8_lossy(&d_body).contains("sa_ok"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        handle.abort();
    }

    async fn connect_and_startup(addr: SocketAddr, user: &str, db: &str) -> (TcpStream, i32, i32) {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        send_startup(&mut stream, user, db).await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'R');
        let mut msg = read_backend_msg(&mut stream).await;
        while msg.0 == b'S' {
            msg = read_backend_msg(&mut stream).await;
        }
        assert_eq!(msg.0, b'K');
        let pid = i32::from_be_bytes(msg.1[0..4].try_into().unwrap());
        let secret = i32::from_be_bytes(msg.1[4..8].try_into().unwrap());
        let (z, z_body) = read_backend_msg(&mut stream).await;
        assert_eq!((z, z_body[0]), (b'Z', b'I'));
        (stream, pid, secret)
    }

    async fn send_parse_bind_execute_sync(
        stream: &mut TcpStream,
        stmt_name: &str,
        query: &str,
        param_oids: &[i32],
        param_formats: &[i16],
        params: &[Option<&[u8]>],
    ) {
        // Parse
        let mut parse_body = Vec::new();
        parse_body.extend_from_slice(stmt_name.as_bytes());
        parse_body.push(0);
        parse_body.extend_from_slice(query.as_bytes());
        parse_body.push(0);
        parse_body.extend_from_slice(&(param_oids.len() as i16).to_be_bytes());
        for oid in param_oids {
            parse_body.extend_from_slice(&oid.to_be_bytes());
        }
        let parse_len = (parse_body.len() + 4) as i32;
        stream.write_all(b"P").await.unwrap();
        stream.write_all(&parse_len.to_be_bytes()).await.unwrap();
        stream.write_all(&parse_body).await.unwrap();

        // Bind
        let mut bind_body = Vec::new();
        bind_body.push(0); // unnamed portal
        bind_body.extend_from_slice(stmt_name.as_bytes());
        bind_body.push(0);
        bind_body.extend_from_slice(&(param_formats.len() as i16).to_be_bytes());
        for fmt in param_formats {
            bind_body.extend_from_slice(&fmt.to_be_bytes());
        }
        bind_body.extend_from_slice(&(params.len() as i16).to_be_bytes());
        for p in params {
            match p {
                None => bind_body.extend_from_slice(&(-1i32).to_be_bytes()),
                Some(bytes) => {
                    bind_body.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
                    bind_body.extend_from_slice(bytes);
                }
            }
        }
        bind_body.extend_from_slice(&0i16.to_be_bytes()); // result formats
        let bind_len = (bind_body.len() + 4) as i32;
        stream.write_all(b"B").await.unwrap();
        stream.write_all(&bind_len.to_be_bytes()).await.unwrap();
        stream.write_all(&bind_body).await.unwrap();

        // Execute
        let mut exec_body = Vec::new();
        exec_body.push(0); // unnamed portal
        exec_body.extend_from_slice(&0i32.to_be_bytes());
        let exec_len = (exec_body.len() + 4) as i32;
        stream.write_all(b"E").await.unwrap();
        stream.write_all(&exec_len.to_be_bytes()).await.unwrap();
        stream.write_all(&exec_body).await.unwrap();

        // Sync
        stream.write_all(b"S").await.unwrap();
        stream.write_all(&4i32.to_be_bytes()).await.unwrap();
        stream.flush().await.unwrap();
    }

    #[tokio::test]
    async fn pgwire_jdbc_parameter_types_and_prepared_statements() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x44; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");

        let (mut stream, _pid, _secret) = connect_and_startup(addr, "owner", "default").await;

        send_query(
            &mut stream,
            "CREATE TABLE jdbc_t (_id TEXT PRIMARY KEY, b BOOLEAN, n BIGINT, f DOUBLE PRECISION, d NUMERIC, ts TIMESTAMP, raw BYTEA, note TEXT);",
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // Insert using JDBC-style OIDs (VARCHAR=1043, BOOL=16, INT8=20, FLOAT8=701, NUMERIC=1700, TIMESTAMP=1114, BYTEA=17, NULL)
        let oids = [1043, 16, 20, 701, 1700, 1114, 17, 1043];
        let sql = "INSERT INTO jdbc_t (_id, b, n, f, d, ts, raw, note) VALUES ($1, $2, $3, $4, $5, $6, $7, $8);";
        send_parse_bind_execute_sync(
            &mut stream,
            "jdbc_ins",
            sql,
            &oids,
            &[],
            &[
                Some(b"j1"),
                Some(b"true"),
                Some(b"9007199254740993"),
                Some(b"3.5"),
                Some(b"12345.67"),
                Some(b"2026-12-18 14:30:00"),
                Some(b"\\xdeadbeef"),
                None,
            ],
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'1'); // ParseComplete
        assert_eq!(read_backend_msg(&mut stream).await.0, b'2'); // BindComplete
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C'); // CommandComplete
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z'); // ReadyForQuery

        // Re-execute prepared statement with binary FLOAT8 (OID 701) & INT4 (OID 23) + DATE (OID 1082)
        let bin_float = 6.25f64.to_be_bytes();
        let bin_int = 77i64.to_be_bytes();
        send_parse_bind_execute_sync(
            &mut stream,
            "jdbc_ins_bin",
            sql,
            &[25, 16, 20, 701, 1700, 1082, 17, 25],
            &[0, 0, 1, 1, 0, 0, 0, 0],
            &[
                Some(b"j2"),
                Some(b"f"),
                Some(&bin_int),
                Some(&bin_float),
                Some(b"99.99"),
                Some(b"2026-12-19"),
                Some(b"\\x0102"),
                Some(b"ok"),
            ],
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'1');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'2');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // Verify both rows via SELECT
        send_query(&mut stream, "SELECT _id, d, note FROM jdbc_t;").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        let (d1, b1) = read_backend_msg(&mut stream).await;
        let (d2, b2) = read_backend_msg(&mut stream).await;
        assert_eq!((d1, d2), (b'D', b'D'));
        let combined = format!(
            "{} {}",
            String::from_utf8_lossy(&b1),
            String::from_utf8_lossy(&b2)
        );
        assert!(combined.contains("12345.67"));
        assert!(combined.contains("99.99"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        handle.abort();
    }

    #[tokio::test]
    async fn pgwire_batch_multistatement_and_transaction_rollback() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x45; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");

        let (mut stream, _pid, _secret) = connect_and_startup(addr, "owner", "default").await;

        send_query(
            &mut stream,
            "CREATE TABLE batch_t (_id TEXT PRIMARY KEY, v BIGINT);",
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // Multi-statement batch that begins a txn, inserts 2 rows, and rolls back
        send_query(
            &mut stream,
            "BEGIN; INSERT INTO batch_t (_id, v) VALUES ('b1', 1); INSERT INTO batch_t (_id, v) VALUES ('b2', 2); ROLLBACK;",
        )
        .await;
        for _ in 0..4 {
            assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        }
        let (z_tag, z_body) = read_backend_msg(&mut stream).await;
        assert_eq!((z_tag, z_body[0]), (b'Z', b'I'));

        // Confirm table is empty after rollback
        send_query(&mut stream, "SELECT _id FROM batch_t;").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        handle.abort();
    }

    #[tokio::test]
    async fn pgwire_engine_bridge_cancel_request_returns_sqlstate_57014() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x46; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");

        let (mut stream, pid, secret) = connect_and_startup(addr, "owner", "default").await;

        // Send CancelRequest on a separate TCP connection
        let mut cancel_stream = TcpStream::connect(addr).await.expect("cancel connect");
        let mut cancel_pkt = Vec::new();
        cancel_pkt.extend_from_slice(&16i32.to_be_bytes());
        cancel_pkt.extend_from_slice(&80_877_102i32.to_be_bytes());
        cancel_pkt.extend_from_slice(&pid.to_be_bytes());
        cancel_pkt.extend_from_slice(&secret.to_be_bytes());
        cancel_stream.write_all(&cancel_pkt).await.unwrap();
        cancel_stream.flush().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        send_query(&mut stream, "SELECT 1;").await;
        let (tag, body) = read_backend_msg(&mut stream).await;
        assert_eq!(tag, b'E');
        assert!(String::from_utf8_lossy(&body).contains("57014"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        handle.abort();
    }

    #[tokio::test]
    async fn pgwire_engine_bridge_cancel_request_auth_and_session_isolation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x47; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");

        let (mut stream_a, pid_a, secret_a) = connect_and_startup(addr, "owner", "default").await;
        let (mut stream_b, pid_b, secret_b) = connect_and_startup(addr, "owner", "default").await;
        assert_ne!(pid_a, pid_b);

        // Wrong secret for pid_a must NOT cancel session A.
        let mut wrong_cancel = TcpStream::connect(addr).await.expect("cancel connect");
        let mut wrong_pkt = Vec::new();
        wrong_pkt.extend_from_slice(&16i32.to_be_bytes());
        wrong_pkt.extend_from_slice(&80_877_102i32.to_be_bytes());
        wrong_pkt.extend_from_slice(&pid_a.to_be_bytes());
        wrong_pkt.extend_from_slice(&(secret_a ^ 1).to_be_bytes());
        wrong_cancel.write_all(&wrong_pkt).await.unwrap();
        wrong_cancel.flush().await.unwrap();
        drop(wrong_cancel);
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        send_query(&mut stream_a, "SELECT 1;").await;
        assert_eq!(read_backend_msg(&mut stream_a).await.0, b'T');
        assert_eq!(read_backend_msg(&mut stream_a).await.0, b'D');
        assert_eq!(read_backend_msg(&mut stream_a).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream_a).await.0, b'Z');

        // Valid (pid_a, secret_a) cancels session A, while session B remains isolated and healthy.
        let mut ok_cancel = TcpStream::connect(addr).await.expect("cancel connect");
        let mut ok_pkt = Vec::new();
        ok_pkt.extend_from_slice(&16i32.to_be_bytes());
        ok_pkt.extend_from_slice(&80_877_102i32.to_be_bytes());
        ok_pkt.extend_from_slice(&pid_a.to_be_bytes());
        ok_pkt.extend_from_slice(&secret_a.to_be_bytes());
        ok_cancel.write_all(&ok_pkt).await.unwrap();
        ok_cancel.flush().await.unwrap();
        drop(ok_cancel);
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        send_query(&mut stream_a, "SELECT 1;").await;
        let (tag_a, body_a) = read_backend_msg(&mut stream_a).await;
        assert_eq!(tag_a, b'E');
        assert!(String::from_utf8_lossy(&body_a).contains("57014"));
        assert_eq!(read_backend_msg(&mut stream_a).await.0, b'Z');

        // Session B (with its own pid_b/secret_b) is unaffected.
        let _ = secret_b;
        send_query(&mut stream_b, "SELECT 1;").await;
        assert_eq!(read_backend_msg(&mut stream_b).await.0, b'T');
        let (tag_b, body_b) = read_backend_msg(&mut stream_b).await;
        assert_eq!(tag_b, b'D');
        assert!(String::from_utf8_lossy(&body_b).contains('1'));
        assert_eq!(read_backend_msg(&mut stream_b).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream_b).await.0, b'Z');

        handle.abort();
    }

    #[tokio::test]
    async fn pgwire_bind_all_oids_text_and_binary_roundtrip() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x48; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");

        let (mut stream, _pid, _secret) = connect_and_startup(addr, "owner", "default").await;

        send_query(
            &mut stream,
            "CREATE TABLE all_oids (_id TEXT PRIMARY KEY, b BOOLEAN, i2 BIGINT, i4 BIGINT, i8 BIGINT, f4 DOUBLE PRECISION, f8 DOUBLE PRECISION, num NUMERIC, dt DATE, ts TIMESTAMP, tstz TIMESTAMP, raw BYTEA, vc TEXT, txt TEXT, opt TEXT);",
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // Row 1: Text format for all 14 OIDs + NULL:
        // TEXT=25, BOOL=16, INT2=21, INT4=23, INT8=20, FLOAT4=700, FLOAT8=701,
        // NUMERIC=1700, DATE=1082, TIMESTAMP=1114, TIMESTAMPTZ=1184, BYTEA=17,
        // VARCHAR=1043, TEXT=25, NULL=25(None)
        let sql = "INSERT INTO all_oids (_id, b, i2, i4, i8, f4, f8, num, dt, ts, tstz, raw, vc, txt, opt) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15);";
        let oids = [
            25, 16, 21, 23, 20, 700, 701, 1700, 1082, 1114, 1184, 17, 1043, 25, 25,
        ];
        send_parse_bind_execute_sync(
            &mut stream,
            "ins_text",
            sql,
            &oids,
            &[0],
            &[
                Some(b"r1"),
                Some(b"true"),
                Some(b"32000"),
                Some(b"-2147483"),
                Some(b"9007199254740993"),
                Some(b"1.5"),
                Some(b"2.25"),
                Some(b"123.456"),
                Some(b"2026-12-19"),
                Some(b"2026-12-18 14:30:00"),
                Some(b"2026-12-18 14:30:00+00:00"),
                Some(b"\\xdead"),
                Some(b"vc_val"),
                Some(b"txt_val"),
                None,
            ],
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'1');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'2');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // Row 2: Binary format for BOOL(16), INT2(21), INT4(23), INT8(20), FLOAT4(700), FLOAT8(701),
        // and 4-byte binary BYTEA(17) (verifying 4-byte BYTEA stays Bytes and is not decoded as INT4).
        let b_true = [1u8];
        let bin_i2 = (-123i16).to_be_bytes();
        let bin_i4 = 456789i32.to_be_bytes();
        let bin_i8 = 9876543210i64.to_be_bytes();
        let bin_f4 = 3.5f32.to_be_bytes();
        let bin_f8 = 7.75f64.to_be_bytes();
        let bin_bytea4 = [0xCAu8, 0xFE, 0xBA, 0xBE];
        send_parse_bind_execute_sync(
            &mut stream,
            "ins_bin",
            sql,
            &oids,
            &[0, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 1, 0, 0, 0],
            &[
                Some(b"r2"),
                Some(&b_true),
                Some(&bin_i2),
                Some(&bin_i4),
                Some(&bin_i8),
                Some(&bin_f4),
                Some(&bin_f8),
                Some(b"0.01"),
                Some(b"2026-12-20"),
                Some(b"2026-12-20T01:02:03Z"),
                Some(b"2026-12-20T01:02:03Z"),
                Some(&bin_bytea4),
                Some(b"vc2"),
                Some(b"txt2"),
                None,
            ],
        )
        .await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'1');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'2');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        send_query(&mut stream, "SELECT _id, i2, i4, raw FROM all_oids;").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        let (d1, b1) = read_backend_msg(&mut stream).await;
        let (d2, b2) = read_backend_msg(&mut stream).await;
        assert_eq!((d1, d2), (b'D', b'D'));
        let combined = format!(
            "{} {}",
            String::from_utf8_lossy(&b1),
            String::from_utf8_lossy(&b2)
        );
        assert!(combined.contains("32000"));
        assert!(combined.contains("-2147483"));
        assert!(combined.contains("\\xdead"));
        assert!(combined.contains("-123"));
        assert!(combined.contains("456789"));
        assert!(combined.contains("\\xcafebabe"));
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        handle.abort();
    }

    #[tokio::test]
    async fn pgwire_governor_overload_sqlstate_53300_cancel_57014_and_storm_zero_leak() {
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
        let pass = SecretString::new("pg-qual-pass".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");
        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };

        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter.clone(), creds)
                .await
                .expect("spawn pgwire");

        let mut stream = TcpStream::connect(addr).await.expect("connect");
        send_startup(&mut stream, "owner", "default").await;
        let mut pid = 0i32;
        let mut secret = 0i32;
        loop {
            let (tag, payload) = read_backend_msg(&mut stream).await;
            if tag == b'K' {
                pid = i32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                secret = i32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
            } else if tag == b'Z' {
                break;
            }
        }

        // Seed table before saturation.
        send_query(&mut stream, "CREATE TABLE pg_qual (id INT PRIMARY KEY)").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // 1) Saturate the 1 general permit -> PGWire query must return SQLSTATE 53300.
        let held_permit = adapter
            .engine()
            .governor()
            .admit(WorkloadClass::Interactive)
            .await
            .expect("hold permit");
        send_query(&mut stream, "SELECT id FROM pg_qual").await;
        let (tag, err_payload) = read_backend_msg(&mut stream).await;
        assert_eq!(tag, b'E');
        let err_str = String::from_utf8_lossy(&err_payload);
        assert!(
            err_str.contains("53300"),
            "expected SQLSTATE 53300 on overload, got: {err_str}"
        );
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // Release permit -> query recovers cleanly.
        drop(held_permit);
        send_query(&mut stream, "SELECT id FROM pg_qual").await;
        assert_eq!(read_backend_msg(&mut stream).await.0, b'T');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        // 2) CancelRequest -> SQLSTATE 57014 and zero leaked permits.
        let mut cancel_stream = TcpStream::connect(addr).await.expect("cancel connect");
        let mut cancel_pkt = Vec::with_capacity(16);
        cancel_pkt.extend_from_slice(&16i32.to_be_bytes());
        cancel_pkt.extend_from_slice(&80877102i32.to_be_bytes());
        cancel_pkt.extend_from_slice(&pid.to_be_bytes());
        cancel_pkt.extend_from_slice(&secret.to_be_bytes());
        cancel_stream
            .write_all(&cancel_pkt)
            .await
            .expect("write cancel");
        cancel_stream.flush().await.expect("flush cancel");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        send_query(&mut stream, "SELECT id FROM pg_qual").await;
        let (ctag, cerr_payload) = read_backend_msg(&mut stream).await;
        assert_eq!(ctag, b'E');
        let cerr_str = String::from_utf8_lossy(&cerr_payload);
        assert!(
            cerr_str.contains("57014"),
            "expected SQLSTATE 57014 on cancel, got: {cerr_str}"
        );
        assert_eq!(read_backend_msg(&mut stream).await.0, b'Z');

        let gm = adapter.engine().governor().metrics();
        assert_eq!(gm.active_admissions, 0);
        assert_eq!(gm.memory_used_bytes, 0);

        handle.abort();
    }

    #[tokio::test]
    async fn pgwire_concurrent_storm_50_tasks_zero_leak() {
        use varta_core::{EngineConfig, GovernorConfig};
        use varta_engine_adapter::AdapterBudgets;

        let gov_cfg = GovernorConfig {
            max_concurrent_admissions: 4,
            reserved_admin_permits: 1,
            admission_wait_timeout_ms: 80,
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
        let pass = SecretString::new("pg-storm-pass".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");
        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };

        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter.clone(), creds)
                .await
                .expect("spawn pgwire");

        let mut setup_stream = TcpStream::connect(addr).await.expect("connect");
        send_startup(&mut setup_stream, "owner", "default").await;
        while read_backend_msg(&mut setup_stream).await.0 != b'Z' {}
        send_query(
            &mut setup_stream,
            "CREATE TABLE pg_storm (id INT PRIMARY KEY)",
        )
        .await;
        assert_eq!(read_backend_msg(&mut setup_stream).await.0, b'C');
        assert_eq!(read_backend_msg(&mut setup_stream).await.0, b'Z');
        drop(setup_stream);

        let mut tasks = Vec::new();
        for _ in 0..50usize {
            tasks.push(tokio::spawn(async move {
                let mut s = TcpStream::connect(addr).await.expect("connect");
                send_startup(&mut s, "owner", "default").await;
                while read_backend_msg(&mut s).await.0 != b'Z' {}
                send_query(&mut s, "SELECT id FROM pg_storm").await;
                let mut got_ok = false;
                let mut got_overload = false;
                loop {
                    let (tag, payload) = read_backend_msg(&mut s).await;
                    if tag == b'C' {
                        got_ok = true;
                    } else if tag == b'E' {
                        let msg = String::from_utf8_lossy(&payload);
                        assert!(msg.contains("53300"), "unexpected pg error: {msg}");
                        got_overload = true;
                    } else if tag == b'Z' {
                        break;
                    }
                }
                assert!(got_ok || got_overload);
            }));
        }

        for t in tasks {
            t.await.expect("pgwire storm task must not panic");
        }

        let gm = adapter.engine().governor().metrics();
        assert_eq!(gm.active_admissions, 0);
        assert_eq!(gm.memory_used_bytes, 0);

        handle.abort();
    }

    #[test]
    fn wave60_pg_param_slot_discovery_and_strict_decoding() {
        assert_eq!(
            discover_pg_param_slots("SELECT * FROM t WHERE a = '$99'"),
            0
        );
        assert_eq!(
            discover_pg_param_slots("SELECT * FROM t -- $88\nWHERE a = $1 AND b = $3 /* $77 */"),
            3
        );
        assert_eq!(
            decode_pg_param(Some(b"true".to_vec()), 0, 16),
            Ok(Value::Bool(true))
        );
        assert!(decode_pg_param(Some(b"maybe".to_vec()), 0, 16).is_err());
        assert_eq!(
            decode_pg_param(Some(42i64.to_be_bytes().to_vec()), 1, 20),
            Ok(Value::Int(42))
        );
        assert!(decode_pg_param(Some(b"notanint".to_vec()), 0, 20).is_err());
        assert!(decode_pg_param(Some(vec![1, 2]), 1, 20).is_err());
        assert_eq!(
            decode_pg_param(Some(0i64.to_be_bytes().to_vec()), 1, 1184),
            Ok(Value::Timestamp(Timestamp::from_nanos(
                PG_EPOCH_UNIX_SECS * 1_000_000_000
            )))
        );
        assert!(decode_pg_param(Some(b"bad-ts".to_vec()), 0, 1184).is_err());
        assert!(decode_pg_param(Some(b"12.34".to_vec()), 0, 1700).is_ok());
        assert!(decode_pg_param(Some(b"xyz".to_vec()), 0, 1700).is_err());
        assert_eq!(decode_pg_param(None, 0, 20), Ok(Value::Null));
        assert!(has_dml_returning(
            "INSERT INTO t (a) VALUES ($1) RETURNING id"
        ));
        assert!(!has_dml_returning("SELECT a FROM t WHERE b = 'RETURNING'"));
    }

    #[test]
    fn wave64_pg_isolation_control_parser_unit_tests() {
        assert_eq!(
            parse_pg_begin_options(&tokenize_pg_control("BEGIN")),
            Ok(Some(TxModeOptions::default()))
        );
        assert_eq!(
            parse_pg_begin_options(&tokenize_pg_control("begin isolation level serializable")),
            Ok(Some(TxModeOptions {
                isolation: Some(IsolationLevel::Serializable),
                read_only: None,
            }))
        );
        assert_eq!(
            parse_pg_begin_options(&tokenize_pg_control(
                "START TRANSACTION ISOLATION LEVEL SERIALIZABLE, READ ONLY, NOT DEFERRABLE"
            )),
            Ok(Some(TxModeOptions {
                isolation: Some(IsolationLevel::Serializable),
                read_only: Some(true),
            }))
        );
        assert_eq!(
            parse_pg_begin_options(&tokenize_pg_control(
                "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ WRITE"
            )),
            Ok(Some(TxModeOptions {
                isolation: Some(IsolationLevel::SnapshotIsolation),
                read_only: Some(false),
            }))
        );
        assert_eq!(
            parse_pg_begin_options(&tokenize_pg_control("BEGIN ISOLATION LEVEL READ COMMITTED")),
            Ok(Some(TxModeOptions {
                isolation: Some(IsolationLevel::SnapshotIsolation),
                read_only: None,
            }))
        );
        assert_eq!(
            parse_pg_begin_options(&tokenize_pg_control(
                "BEGIN ISOLATION LEVEL READ UNCOMMITTED"
            )),
            Ok(Some(TxModeOptions {
                isolation: Some(IsolationLevel::SnapshotIsolation),
                read_only: None,
            }))
        );
        assert_eq!(
            parse_pg_begin_options(&tokenize_pg_control("BEGIN ISOLATION LEVEL DEFERRABLE"))
                .unwrap_err()
                .0,
            "0A000"
        );
        assert_eq!(
            parse_pg_begin_options(&tokenize_pg_control("BEGIN DEFERRABLE"))
                .unwrap_err()
                .0,
            "0A000"
        );
        assert_eq!(
            parse_pg_begin_options(&tokenize_pg_control("BEGIN ISOLATION LEVEL SNAPSHOT"))
                .unwrap_err()
                .0,
            "0A000"
        );
        assert_eq!(
            parse_pg_begin_options(&tokenize_pg_control("BEGIN BOGUS_OPT"))
                .unwrap_err()
                .0,
            "42601"
        );
        assert_eq!(
            parse_pg_set_or_reset(&tokenize_pg_control(
                "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE"
            )),
            Ok(Some(PgSetAction::Transaction(TxModeOptions {
                isolation: Some(IsolationLevel::Serializable),
                read_only: None,
            })))
        );
        assert_eq!(
            parse_pg_set_or_reset(&tokenize_pg_control(
                "SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL SERIALIZABLE, READ ONLY"
            )),
            Ok(Some(PgSetAction::SessionCharacteristics(TxModeOptions {
                isolation: Some(IsolationLevel::Serializable),
                read_only: Some(true),
            })))
        );
        assert_eq!(
            parse_pg_set_or_reset(&tokenize_pg_control(
                "SET default_transaction_isolation='serializable'"
            )),
            Ok(Some(PgSetAction::DefaultIsolation(Some(
                IsolationLevel::Serializable
            ))))
        );
        assert_eq!(
            parse_pg_set_or_reset(&tokenize_pg_control(
                "SET default_transaction_isolation TO 'repeatable read'"
            )),
            Ok(Some(PgSetAction::DefaultIsolation(Some(
                IsolationLevel::SnapshotIsolation
            ))))
        );
        assert_eq!(
            parse_pg_set_or_reset(&tokenize_pg_control(
                "SET default_transaction_isolation = 'bogus'"
            ))
            .unwrap_err()
            .0,
            "22023"
        );
        assert_eq!(
            parse_pg_set_or_reset(&tokenize_pg_control(
                "SET LOCAL transaction_isolation = 'serializable'"
            )),
            Ok(Some(PgSetAction::LocalIsolation(Some(
                IsolationLevel::Serializable
            ))))
        );
        assert_eq!(
            parse_pg_set_or_reset(&tokenize_pg_control(
                "SET default_transaction_read_only = 'on'"
            )),
            Ok(Some(PgSetAction::DefaultReadOnly(true)))
        );
        assert_eq!(
            parse_pg_set_or_reset(&tokenize_pg_control("RESET default_transaction_isolation")),
            Ok(Some(PgSetAction::ResetDefaultIsolation))
        );
        assert_eq!(
            parse_pg_set_or_reset(&tokenize_pg_control("DISCARD ALL")),
            Ok(Some(PgSetAction::ResetAllTxDefaults("DISCARD ALL")))
        );

        let mut startup_params = HashMap::new();
        startup_params.insert(
            "options".to_string(),
            "-c search_path=public -c default_transaction_isolation=serializable -c default_transaction_read_only=on".to_string(),
        );
        assert_eq!(
            parse_startup_tx_defaults(&startup_params),
            Ok((Some(IsolationLevel::Serializable), Some(true)))
        );
        let mut bad_startup = HashMap::new();
        bad_startup.insert(
            "default_transaction_isolation".to_string(),
            "invalid".to_string(),
        );
        assert_eq!(
            parse_startup_tx_defaults(&bad_startup).unwrap_err().0,
            "22023"
        );
    }

    async fn run_simple_query_collect(stream: &mut TcpStream, sql: &str) -> Vec<(u8, Vec<u8>)> {
        send_query(stream, sql).await;
        let mut msgs = Vec::new();
        loop {
            let msg = read_backend_msg(stream).await;
            let done = msg.0 == b'Z';
            msgs.push(msg);
            if done {
                break;
            }
        }
        msgs
    }

    #[tokio::test]
    async fn wave64_pgwire_serializable_propagation_introspection_and_booking_race() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x64; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-w64-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");

        let (mut c1, _, _) = connect_and_startup(addr, "owner", "default").await;
        let (mut c2, _, _) = connect_and_startup(addr, "owner", "default").await;

        // Default isolation must be reported honestly as "repeatable read", not hardcoded "serializable".
        let show_default =
            run_simple_query_collect(&mut c1, "SHOW TRANSACTION ISOLATION LEVEL;").await;
        let default_row = show_default
            .iter()
            .find(|(t, _)| *t == b'D')
            .expect("default isolation row");
        assert!(
            String::from_utf8_lossy(&default_row.1).contains("repeatable read"),
            "unexpected default isolation row: {:?}",
            String::from_utf8_lossy(&default_row.1)
        );

        // DEFERRABLE must fail closed with SQLSTATE 0A000.
        let def_err = run_simple_query_collect(&mut c1, "BEGIN DEFERRABLE;").await;
        assert!(def_err
            .iter()
            .any(|(t, b)| *t == b'E' && String::from_utf8_lossy(b).contains("0A000")));

        // BEGIN ISOLATION LEVEL SERIALIZABLE reports "serializable".
        let begin_ser =
            run_simple_query_collect(&mut c1, "BEGIN ISOLATION LEVEL SERIALIZABLE;").await;
        assert!(begin_ser.iter().any(|(t, _)| *t == b'C'));
        let show_ser = run_simple_query_collect(&mut c1, "SHOW TRANSACTION ISOLATION LEVEL;").await;
        let ser_row = show_ser
            .iter()
            .find(|(t, _)| *t == b'D')
            .expect("serializable row");
        assert!(String::from_utf8_lossy(&ser_row.1).contains("serializable"));
        run_simple_query_collect(&mut c1, "ROLLBACK;").await;

        // READ ONLY rejects mutations with SQLSTATE 25006.
        run_simple_query_collect(
            &mut c1,
            "CREATE TABLE bookings (_id TEXT PRIMARY KEY, room TEXT NOT NULL, start_ts BIGINT NOT NULL, end_ts BIGINT NOT NULL, status TEXT NOT NULL);",
        )
        .await;
        run_simple_query_collect(&mut c1, "BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY;").await;
        let ro_err = run_simple_query_collect(
            &mut c1,
            "INSERT INTO bookings (_id, room, start_ts, end_ts, status) VALUES ('ro1', 'r1', 10, 20, 'confirmed');",
        )
        .await;
        assert!(ro_err
            .iter()
            .any(|(t, b)| *t == b'E' && String::from_utf8_lossy(b).contains("25006")));
        run_simple_query_collect(&mut c1, "ROLLBACK;").await;

        // SET TRANSACTION ISOLATION LEVEL works before first query and fails with 25001 after query.
        run_simple_query_collect(&mut c1, "BEGIN;").await;
        let set_ok =
            run_simple_query_collect(&mut c1, "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE;")
                .await;
        assert!(set_ok.iter().any(|(t, _)| *t == b'C'));
        let show_after_set =
            run_simple_query_collect(&mut c1, "SELECT current_setting('transaction_isolation');")
                .await;
        assert!(show_after_set
            .iter()
            .any(|(t, b)| *t == b'D' && String::from_utf8_lossy(b).contains("serializable")));
        run_simple_query_collect(&mut c1, "SELECT COUNT(*) AS cnt FROM bookings;").await;
        let set_late =
            run_simple_query_collect(&mut c1, "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ;")
                .await;
        assert!(set_late
            .iter()
            .any(|(t, b)| *t == b'E' && String::from_utf8_lossy(b).contains("25001")));
        run_simple_query_collect(&mut c1, "ROLLBACK;").await;

        // SET SESSION CHARACTERISTICS persists across transactions and RESET clears it.
        run_simple_query_collect(
            &mut c1,
            "SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL SERIALIZABLE;",
        )
        .await;
        let show_sess =
            run_simple_query_collect(&mut c1, "SHOW TRANSACTION ISOLATION LEVEL;").await;
        assert!(show_sess
            .iter()
            .any(|(t, b)| *t == b'D' && String::from_utf8_lossy(b).contains("serializable")));
        run_simple_query_collect(&mut c1, "RESET default_transaction_isolation;").await;
        let show_reset =
            run_simple_query_collect(&mut c1, "SHOW TRANSACTION ISOLATION LEVEL;").await;
        assert!(show_reset
            .iter()
            .any(|(t, b)| *t == b'D' && String::from_utf8_lossy(b).contains("repeatable read")));

        // Two-client W64_04 booking race over real TCP PGWire: exact 1 winner + 1 SQLSTATE 40001,
        // and the rejected connection returns ReadyForQuery('I') so it can immediately retry.
        run_simple_query_collect(&mut c1, "BEGIN ISOLATION LEVEL SERIALIZABLE;").await;
        run_simple_query_collect(&mut c2, "BEGIN ISOLATION LEVEL SERIALIZABLE;").await;

        let check_sql = "SELECT COUNT(*) AS cnt FROM bookings WHERE room = 'r1' AND start_ts < 20 AND end_ts > 10 AND status = 'confirmed';";
        let r1 = run_simple_query_collect(&mut c1, check_sql).await;
        let r2 = run_simple_query_collect(&mut c2, check_sql).await;
        assert!(r1
            .iter()
            .any(|(t, b)| *t == b'D' && String::from_utf8_lossy(b).contains('0')));
        assert!(r2
            .iter()
            .any(|(t, b)| *t == b'D' && String::from_utf8_lossy(b).contains('0')));

        run_simple_query_collect(
            &mut c1,
            "INSERT INTO bookings (_id, room, start_ts, end_ts, status) VALUES ('b1', 'r1', 10, 20, 'confirmed');",
        )
        .await;
        run_simple_query_collect(
            &mut c2,
            "INSERT INTO bookings (_id, room, start_ts, end_ts, status) VALUES ('b2', 'r1', 10, 20, 'confirmed');",
        )
        .await;

        let commit1 = run_simple_query_collect(&mut c1, "COMMIT;").await;
        let commit2 = run_simple_query_collect(&mut c2, "COMMIT;").await;
        assert!(commit1.iter().any(|(t, _)| *t == b'C'));
        assert!(commit2
            .iter()
            .any(|(t, b)| *t == b'E' && String::from_utf8_lossy(b).contains("40001")));
        assert_eq!(commit2.last().expect("ReadyForQuery"), &(b'Z', vec![b'I']));

        // Retry on c2 immediately succeeds in a fresh Serializable txn and observes count == 1.
        let retry_begin =
            run_simple_query_collect(&mut c2, "BEGIN ISOLATION LEVEL SERIALIZABLE;").await;
        assert!(retry_begin.iter().any(|(t, _)| *t == b'C'));
        let retry_check = run_simple_query_collect(&mut c2, check_sql).await;
        assert!(retry_check
            .iter()
            .any(|(t, b)| *t == b'D' && String::from_utf8_lossy(b).contains('1')));
        run_simple_query_collect(&mut c2, "COMMIT;").await;

        handle.abort();
    }

    fn decode_row_desc_names(payload: &[u8]) -> Vec<(String, i16)> {
        let count = i16::from_be_bytes([payload[0], payload[1]]) as usize;
        let mut off = 2;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let end = payload[off..]
                .iter()
                .position(|&b| b == 0)
                .expect("nul-terminated col name")
                + off;
            let name = String::from_utf8(payload[off..end].to_vec()).expect("utf8 col name");
            off = end + 1;
            let _table_oid = &payload[off..off + 4];
            off += 4;
            let attr_num = i16::from_be_bytes([payload[off], payload[off + 1]]);
            off += 2;
            // type_oid (4) + type_size (2) + type_mod (4) + format_code (2)
            off += 12;
            out.push((name, attr_num));
        }
        out
    }

    fn decode_data_row_texts(payload: &[u8]) -> Vec<Option<String>> {
        let count = i16::from_be_bytes([payload[0], payload[1]]) as usize;
        let mut off = 2;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let len = i32::from_be_bytes([
                payload[off],
                payload[off + 1],
                payload[off + 2],
                payload[off + 3],
            ]);
            off += 4;
            if len < 0 {
                out.push(None);
            } else {
                let n = len as usize;
                out.push(Some(
                    String::from_utf8(payload[off..off + n].to_vec()).expect("utf8 cell"),
                ));
                off += n;
            }
        }
        out
    }

    #[tokio::test]
    async fn wave64_pgwire_app_compat_dup_cols_fk_23503_multirow_uniq_serial() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x6a; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-w64j-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");

        let (mut c, _, _) = connect_and_startup(addr, "owner", "default").await;

        run_simple_query_collect(
            &mut c,
            "CREATE TABLE authors (id SERIAL PRIMARY KEY, title TEXT NOT NULL);",
        )
        .await;
        run_simple_query_collect(
            &mut c,
            "CREATE TABLE books (id BIGSERIAL PRIMARY KEY, author_id BIGINT NOT NULL REFERENCES authors(id), title TEXT NOT NULL, isbn TEXT);",
        )
        .await;

        // CREATE UNIQUE INDEX command tag + enforcement (23505).
        let uniq_tag = run_simple_query_collect(
            &mut c,
            "CREATE UNIQUE INDEX idx_books_isbn ON books (isbn);",
        )
        .await;
        assert!(uniq_tag
            .iter()
            .any(|(t, b)| *t == b'C' && String::from_utf8_lossy(b).starts_with("CREATE INDEX")));

        // Multi-row INSERT with SERIAL/BIGSERIAL.
        let ins_a = run_simple_query_collect(
            &mut c,
            "INSERT INTO authors (title) VALUES ('Dr'), ('Prof');",
        )
        .await;
        assert!(ins_a
            .iter()
            .any(|(t, b)| *t == b'C' && String::from_utf8_lossy(b).starts_with("INSERT 0 2")));

        let ins_b = run_simple_query_collect(
            &mut c,
            "INSERT INTO books (author_id, title, isbn) VALUES (1, 'Alpha', 'i1'), (2, 'Beta', 'i2');",
        )
        .await;
        assert!(ins_b
            .iter()
            .any(|(t, b)| *t == b'C' && String::from_utf8_lossy(b).starts_with("INSERT 0 2")));

        // Duplicate unaliased SELECT output column names preserve positional headers and values.
        let dup_res = run_simple_query_collect(
            &mut c,
            "SELECT a.title, b.title FROM authors a JOIN books b ON a.id = b.author_id ORDER BY b.id ASC;",
        )
        .await;
        let row_desc = dup_res
            .iter()
            .find(|(t, _)| *t == b'T')
            .expect("RowDescription");
        assert_eq!(
            decode_row_desc_names(&row_desc.1),
            vec![("title".to_string(), 1), ("title".to_string(), 2)]
        );
        let data_rows: Vec<Vec<Option<String>>> = dup_res
            .iter()
            .filter(|(t, _)| *t == b'D')
            .map(|(_, p)| decode_data_row_texts(p))
            .collect();
        assert_eq!(
            data_rows,
            vec![
                vec![Some("Dr".to_string()), Some("Alpha".to_string())],
                vec![Some("Prof".to_string()), Some("Beta".to_string())],
            ]
        );

        // Outbound and inbound FK violations return wire SQLSTATE 23503.
        let fk_ins = run_simple_query_collect(
            &mut c,
            "INSERT INTO books (author_id, title, isbn) VALUES (999, 'Ghost', 'i9');",
        )
        .await;
        assert!(fk_ins
            .iter()
            .any(|(t, b)| *t == b'E' && String::from_utf8_lossy(b).contains("23503")));

        let fk_del = run_simple_query_collect(&mut c, "DELETE FROM authors WHERE id = 1;").await;
        assert!(fk_del
            .iter()
            .any(|(t, b)| *t == b'E' && String::from_utf8_lossy(b).contains("23503")));

        // Unique index violation returns wire SQLSTATE 23505.
        let uniq_err = run_simple_query_collect(
            &mut c,
            "INSERT INTO books (author_id, title, isbn) VALUES (1, 'Dup', 'i1');",
        )
        .await;
        assert!(uniq_err
            .iter()
            .any(|(t, b)| *t == b'E' && String::from_utf8_lossy(b).contains("23505")));

        handle.abort();
    }

    async fn connect_and_startup_with_password(
        addr: SocketAddr,
        user: &str,
        db: &str,
        password: &str,
    ) -> (TcpStream, i32, i32) {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        send_startup(&mut stream, user, db).await;
        let (tag, body) = read_backend_msg(&mut stream).await;
        assert_eq!(tag, b'R');
        assert_eq!(&body[..4], &3i32.to_be_bytes());
        let mut pw_payload = password.as_bytes().to_vec();
        pw_payload.push(0);
        let pw_len = (pw_payload.len() + 4) as i32;
        stream.write_all(b"p").await.expect("pw tag");
        stream
            .write_all(&pw_len.to_be_bytes())
            .await
            .expect("pw len");
        stream.write_all(&pw_payload).await.expect("pw payload");
        stream.flush().await.expect("pw flush");

        let (ok_tag, _) = read_backend_msg(&mut stream).await;
        assert_eq!(ok_tag, b'R');
        let mut pid = 0;
        let mut secret = 0;
        loop {
            let (t, p) = read_backend_msg(&mut stream).await;
            if t == b'K' {
                pid = i32::from_be_bytes([p[0], p[1], p[2], p[3]]);
                secret = i32::from_be_bytes([p[4], p[5], p[6], p[7]]);
            } else if t == b'Z' {
                break;
            }
        }
        (stream, pid, secret)
    }

    async fn send_engine_cancel_packet(addr: SocketAddr, pid: i32, secret: i32) -> usize {
        let mut cancel_stream = TcpStream::connect(addr).await.expect("cancel connect");
        let mut cancel_pkt = Vec::new();
        cancel_pkt.extend_from_slice(&16i32.to_be_bytes());
        cancel_pkt.extend_from_slice(&80_877_102i32.to_be_bytes());
        cancel_pkt.extend_from_slice(&pid.to_be_bytes());
        cancel_pkt.extend_from_slice(&secret.to_be_bytes());
        cancel_stream.write_all(&cancel_pkt).await.expect("write");
        cancel_stream.flush().await.expect("flush");
        let mut buf = [0u8; 8];
        cancel_stream.read(&mut buf).await.unwrap_or(0)
    }

    #[tokio::test]
    async fn b05_pgwire_engine_bridge_cross_tenant_cancel_isolation_and_shutdown() {
        use std::collections::{BTreeMap, BTreeSet};
        use varta_engine_adapter::{AdapterBudgets, Permission};

        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x51; 32]),
        )
        .await
        .expect("open");
        let owner_pw = SecretString::new("owner-pw-123".to_string());
        let tenant_a_pw = SecretString::new("tenant-a-pw-123".to_string());
        let tenant_b_pw = SecretString::new("tenant-b-pw-123".to_string());
        adapter
            .bootstrap_owner("owner", &owner_pw)
            .expect("bootstrap");

        let owner_creds = Credentials {
            username: "owner".to_string(),
            password: owner_pw.clone(),
        };
        let owner_sess = adapter
            .open_session(owner_creds.clone(), Some("default"), None)
            .await
            .expect("owner session");
        let mut a_grants = BTreeMap::new();
        a_grants.insert(
            "tenant_a_items".to_string(),
            BTreeSet::from([Permission::Read]),
        );
        let mut b_grants = BTreeMap::new();
        b_grants.insert(
            "tenant_b_items".to_string(),
            BTreeSet::from([Permission::Read]),
        );
        owner_sess
            .create_user("tenant_a", &tenant_a_pw, a_grants)
            .expect("create tenant_a");
        owner_sess
            .create_user("tenant_b", &tenant_b_pw, b_grants)
            .expect("create tenant_b");
        let _ = owner_sess.logout();

        let cfg = PgServerConfig {
            require_password: Some("engine-auth-enabled".to_string()),
            ..PgServerConfig::default()
        };
        let mut pg = spawn_bound_loopback_server_with_adapter_graceful(
            "127.0.0.1:0".parse().expect("addr"),
            cfg,
            adapter.clone(),
            owner_creds,
        )
        .await
        .expect("spawn graceful");
        assert_eq!(
            adapter.budgets().max_sessions,
            AdapterBudgets::default().max_sessions
        );

        let (mut sa, pid_a, secret_a) = connect_and_startup_with_password(
            pg.local_addr,
            "tenant_a",
            "default",
            "tenant-a-pw-123",
        )
        .await;
        let (mut sb, pid_b, secret_b) = connect_and_startup_with_password(
            pg.local_addr,
            "tenant_b",
            "default",
            "tenant-b-pw-123",
        )
        .await;
        assert_ne!(pid_a, pid_b);
        assert_ne!(secret_a, pid_a.wrapping_mul(31337) ^ 0x5A5A_1234);
        assert_ne!(secret_b, pid_b.wrapping_mul(31337) ^ 0x5A5A_1234);
        assert!(!format!("{:?}", pg.cancels).contains(&secret_a.to_string()));
        assert!(!format!("{:?}", pg.cancels).contains(&secret_b.to_string()));

        // Cross-tenant cancels and legacy formula must silently fail.
        assert_eq!(
            send_engine_cancel_packet(pg.local_addr, pid_b, secret_a).await,
            0
        );
        assert_eq!(
            send_engine_cancel_packet(pg.local_addr, pid_a, secret_b).await,
            0
        );
        assert_eq!(
            send_engine_cancel_packet(
                pg.local_addr,
                pid_b,
                pid_b.wrapping_mul(31337) ^ 0x5A5A_1234
            )
            .await,
            0
        );
        tokio::time::sleep(Duration::from_millis(30)).await;

        send_query(&mut sa, "SELECT 1;").await;
        assert_eq!(read_backend_msg(&mut sa).await.0, b'T');
        assert_eq!(read_backend_msg(&mut sa).await.0, b'D');
        assert_eq!(read_backend_msg(&mut sa).await.0, b'C');
        assert_eq!(read_backend_msg(&mut sa).await.0, b'Z');

        // Valid cancel for tenant A affects only tenant A.
        assert_eq!(
            send_engine_cancel_packet(pg.local_addr, pid_a, secret_a).await,
            0
        );
        tokio::time::sleep(Duration::from_millis(30)).await;

        send_query(&mut sa, "SELECT 1;").await;
        let (tag_a, body_a) = read_backend_msg(&mut sa).await;
        assert_eq!(tag_a, b'E');
        assert!(String::from_utf8_lossy(&body_a).contains("57014"));
        assert_eq!(read_backend_msg(&mut sa).await.0, b'Z');

        // Tenant B remains unaffected.
        send_query(&mut sb, "SELECT 1;").await;
        assert_eq!(read_backend_msg(&mut sb).await.0, b'T');
        assert_eq!(read_backend_msg(&mut sb).await.0, b'D');
        assert_eq!(read_backend_msg(&mut sb).await.0, b'C');
        assert_eq!(read_backend_msg(&mut sb).await.0, b'Z');

        // Graceful shutdown with open sessions drains/clears CancelRegistry completely.
        let cancels_ref = Arc::clone(&pg.cancels);
        assert_eq!(cancels_ref.len(), 2);
        let _report = pg.shutdown_and_wait(Duration::from_millis(150)).await;
        assert!(cancels_ref.is_empty());
        drop(sa);
        drop(sb);
    }

    #[tokio::test]
    async fn b05_pgwire_engine_bridge_capacity_overflow_returns_53300_without_session_leak() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x52; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-cap-pass".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter.clone(), creds)
                .await
                .expect("spawn");

        let mut fillers = Vec::with_capacity(crate::DEFAULT_MAX_CANCEL_ENTRIES);
        for _ in 0..crate::DEFAULT_MAX_CANCEL_ENTRIES {
            fillers.push(cancels.register().expect("filler"));
        }

        let mut s = TcpStream::connect(addr).await.expect("connect");
        send_startup(&mut s, "owner", "default").await;
        let (tag, body) = read_backend_msg(&mut s).await;
        assert_eq!(tag, b'E');
        assert!(String::from_utf8_lossy(&body).contains("53300"));
        assert_eq!(adapter.active_session_count(), 0);
        drop(fillers);
        assert!(cancels.is_empty());
        handle.abort();
    }

    #[tokio::test]
    async fn adr0038_pgwire_session_registry_idle_terminate_57p01_and_capacity_53300() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let engine = varta_core::Engine::open(varta_core::EngineConfig {
            durability: varta_core::DurabilityMode::Disk {
                data_dir: tmp.path().to_path_buf(),
                disk_config: varta_engine_adapter::DiskConfig {
                    encryption_key: Some(EncryptionKey::from_bytes([0x61; 32])),
                    ..varta_engine_adapter::DiskConfig::default()
                },
            },
            ..varta_core::EngineConfig::default()
        })
        .await
        .expect("open");
        let pass = SecretString::new("pg-sr-secret-pass".to_string());
        engine.bootstrap_owner("owner", &pass).expect("bootstrap");

        let aq = Arc::new(varta_engine_adapter::ActiveQueryRegistry::default());
        let sr = Arc::new(
            varta_engine_adapter::SessionRegistry::with_active_query_registry(
                varta_engine_adapter::SessionRegistryConfig {
                    max_total_sessions: 1,
                    max_sessions_per_tenant: 1,
                    max_sessions_per_protocol: 1,
                    max_preview_chars: 128,
                },
                Arc::clone(&aq),
            ),
        );
        let adapter = ExperimentalEngineAdapter::from_engine_with_registries(
            engine,
            varta_engine_adapter::AdapterBudgets {
                max_sessions: 8,
                ..varta_engine_adapter::AdapterBudgets::default()
            },
            Arc::clone(&aq),
            Arc::clone(&sr),
        );
        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let mut pg = spawn_bound_loopback_server_with_adapter_graceful(
            "127.0.0.1:0".parse().expect("addr"),
            PgServerConfig::default(),
            adapter.clone(),
            creds,
        )
        .await
        .expect("spawn");

        // 1. First client connects and registers in SessionRegistry as PgWire.
        let (mut s1, _pid1, _sec1) = connect_and_startup(pg.local_addr, "owner", "default").await;
        assert_eq!(sr.len(), 1);
        assert_eq!(pg.cancels.len(), 1);
        assert_eq!(adapter.active_session_count(), 1);
        let admin = varta_core::SessionCallerContext::new("default", "owner", true);
        let listed = sr.list_sessions(&admin).expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].protocol, SessionProtocol::PgWire);
        let sess_id = listed[0].session_id.clone();
        let json = listed[0].to_json_value().to_string();
        assert!(!json.contains("pg-sr-secret-pass"));

        // 2. Second client rejected with SQLSTATE 53300 and zero leaks.
        let mut s2 = TcpStream::connect(pg.local_addr).await.expect("connect s2");
        send_startup(&mut s2, "owner", "default").await;
        let (tag2, body2) = read_backend_msg(&mut s2).await;
        assert_eq!(tag2, b'E');
        assert!(String::from_utf8_lossy(&body2).contains("53300"));
        assert_eq!(sr.len(), 1);
        assert_eq!(pg.cancels.len(), 1);
        assert_eq!(adapter.active_session_count(), 1);

        // 3. Terminating the idle PGWire session immediately emits FATAL 57P01 and cleans up.
        let outcome = sr
            .terminate_session(&admin, &sess_id, TerminationReason::AdminRequested)
            .expect("terminate");
        assert!(matches!(
            outcome,
            varta_engine_adapter::TerminateSessionOutcome::TerminateRequested { .. }
        ));
        let (term_tag, term_body) =
            tokio::time::timeout(Duration::from_secs(2), read_backend_msg(&mut s1))
                .await
                .expect("idle session must receive 57P01 promptly");
        assert_eq!(term_tag, b'E');
        let term_text = String::from_utf8_lossy(&term_body);
        assert!(term_text.contains("57P01"), "body={term_text}");
        assert!(term_text.contains("FATAL"), "body={term_text}");
        drop(s1);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(sr.is_empty());
        assert!(pg.cancels.is_empty());
        assert!(aq.is_empty());
        assert_eq!(adapter.active_session_count(), 0);

        // 4. Graceful shutdown drains SessionRegistry & rejects subsequent PGWire startup with 53300.
        let (s3, _, _) = connect_and_startup(pg.local_addr, "owner", "default").await;
        assert_eq!(sr.len(), 1);
        let _report = pg.shutdown_and_wait(Duration::from_millis(150)).await;
        assert!(sr.is_draining());
        assert!(sr.is_empty());
        assert!(pg.cancels.is_empty());
        assert!(aq.is_empty());
        assert_eq!(adapter.active_session_count(), 0);
        drop(s3);
    }

    #[test]
    fn wave64_pg_jsonb_oid_decode_and_canonical_text_encode() {
        use std::collections::BTreeMap;

        assert_eq!(PgTypeOid::from_type_name("json"), PgTypeOid::Json);
        assert_eq!(PgTypeOid::from_type_name("jsonb"), PgTypeOid::Jsonb);
        assert_eq!(PgTypeOid::Json as i32, 114);
        assert_eq!(PgTypeOid::Jsonb as i32, 3802);
        assert_eq!(PgTypeOid::Json.type_size(), -1);
        assert_eq!(PgTypeOid::Jsonb.type_size(), -1);
        assert_eq!(map_field_type_to_pg_oid(FieldType::Object), 3802);
        assert_eq!(pg_oid_to_enum(114), PgTypeOid::Json);
        assert_eq!(pg_oid_to_enum(3802), PgTypeOid::Jsonb);
        assert_eq!(
            map_adapter_type_to_pg_oid(AdapterType::Json),
            PgTypeOid::Jsonb
        );

        // Text format decode for OID 3802 and OID 114 normalizes key order.
        let decoded = decode_pg_param(Some(br#"{"b":2,"a":1}"#.to_vec()), 0, 3802)
            .expect("valid jsonb text param");
        let mut expected = BTreeMap::new();
        expected.insert("a".to_string(), Value::Int(1));
        expected.insert("b".to_string(), Value::Int(2));
        assert_eq!(decoded, Value::Object(expected.clone()));
        assert_eq!(
            decode_pg_param(Some(br#"{"b":2,"a":1}"#.to_vec()), 0, 114),
            Ok(Value::Object(expected.clone()))
        );
        // Malformed JSON and duplicate keys rejected fail-closed.
        assert!(decode_pg_param(Some(b"{bad".to_vec()), 0, 3802).is_err());
        assert!(decode_pg_param(Some(br#"{"a":1,"a":2}"#.to_vec()), 0, 3802).is_err());
        assert!(decode_pg_param(Some(b"{bad".to_vec()), 0, 114).is_err());

        // Binary jsonb (OID 3802) requires leading format version byte 0x01.
        let mut bin_jsonb = vec![1u8];
        bin_jsonb.extend_from_slice(br#"{"b":2,"a":1}"#);
        assert_eq!(
            decode_pg_param(Some(bin_jsonb), 1, 3802),
            Ok(Value::Object(expected.clone()))
        );
        assert!(decode_pg_param(Some(br#"{"a":1}"#.to_vec()), 1, 3802).is_err());
        let mut bad_ver = vec![2u8];
        bad_ver.extend_from_slice(br#"{"a":1}"#);
        assert!(decode_pg_param(Some(bad_ver), 1, 3802).is_err());

        // Binary json (OID 114) has no version byte prefix.
        assert_eq!(
            decode_pg_param(Some(br#"{"a":1,"b":2}"#.to_vec()), 1, 114),
            Ok(Value::Object(expected.clone()))
        );

        // Text result encoding emits canonical JSON (never Rust Debug format).
        assert_eq!(
            value_to_pg_text(&Value::Object(expected)),
            Some(br#"{"a":1,"b":2}"#.to_vec())
        );
        assert_eq!(
            value_to_pg_text(&Value::Array(vec![
                Value::String("x".to_string()),
                Value::Int(1)
            ])),
            Some(br#"["x",1]"#.to_vec())
        );

        // Lightweight tokenizer splits JSONB operators cleanly for param OID inference.
        let toks = tokenize_pg_sql_light(
            "SELECT payload -> 'meta' ->> 'tier' FROM docs WHERE payload @> $1 AND payload ? $2",
        );
        assert!(toks.iter().any(|t| t == "->"));
        assert!(toks.iter().any(|t| t == "->>"));
        assert!(toks.iter().any(|t| t == "@>"));
        assert!(toks.iter().any(|t| t == "?"));
    }

    #[test]
    fn wave65_pg_timestamptz_uuid_oid_and_wire_codec_tests() {
        assert_eq!(
            PgTypeOid::from_type_name("timestamptz"),
            PgTypeOid::Timestamptz
        );
        assert_eq!(
            PgTypeOid::from_type_name("timestamp with time zone"),
            PgTypeOid::Timestamptz
        );
        assert_eq!(PgTypeOid::Timestamptz as i32, 1184);
        assert_eq!(PgTypeOid::Timestamptz.type_size(), 8);
        assert_eq!(pg_oid_to_enum(1184), PgTypeOid::Timestamptz);
        assert_eq!(
            map_adapter_type_to_pg_oid(AdapterType::Timestamp),
            PgTypeOid::Timestamptz
        );

        assert_eq!(PgTypeOid::from_type_name("uuid"), PgTypeOid::Uuid);
        assert_eq!(PgTypeOid::Uuid as i32, 2950);
        assert_eq!(PgTypeOid::Uuid.type_size(), 16);
        assert_eq!(pg_oid_to_enum(2950), PgTypeOid::Uuid);
        assert_eq!(
            map_field_def_to_pg_oid(FieldType::String, true, false),
            2950
        );
        assert_eq!(
            map_field_def_to_pg_oid(FieldType::Object, false, true),
            3802
        );

        // Text TIMESTAMPTZ offset normalization (incl. short +07 / +0700 / +07:00) and +00 output.
        let t_off = decode_pg_param(Some(b"2026-12-10 10:00:00+07:00".to_vec()), 0, 1184).unwrap();
        let t_short = decode_pg_param(Some(b"2026-12-10 10:00:00+07".to_vec()), 0, 1184).unwrap();
        let t_compact =
            decode_pg_param(Some(b"2026-12-10 10:00:00+0700".to_vec()), 0, 1184).unwrap();
        let t_utc = decode_pg_param(Some(b"2026-12-10 03:00:00Z".to_vec()), 0, 1184).unwrap();
        assert_eq!(t_off, t_utc);
        assert_eq!(t_short, t_utc);
        assert_eq!(t_compact, t_utc);
        assert_eq!(
            value_to_pg_text(&t_utc),
            Some(b"2026-12-10 03:00:00+00".to_vec())
        );
        // Invalid offsets rejected fail-closed.
        assert!(decode_pg_param(Some(b"2026-12-10 10:00:00+25:00".to_vec()), 0, 1184).is_err());
        assert!(decode_pg_param(Some(b"2026-12-10 10:00:00+07:60".to_vec()), 0, 1184).is_err());
        assert!(decode_pg_param(Some(b"2026-12-10 10:00:00+7".to_vec()), 0, 1184).is_err());

        // UUID binary 16-byte decode + text canonicalization + negatives.
        let uuid_bytes: [u8; 16] = [
            0x55, 0x0e, 0x84, 0x00, 0xe2, 0x9b, 0x41, 0xd4, 0xa7, 0x16, 0x44, 0x66, 0x55, 0x44,
            0x00, 0x00,
        ];
        assert_eq!(
            decode_pg_param(Some(uuid_bytes.to_vec()), 1, 2950),
            Ok(Value::String(
                "550e8400-e29b-41d4-a716-446655440000".to_string()
            ))
        );
        assert!(decode_pg_param(Some(vec![1u8; 15]), 1, 2950).is_err());
        assert_eq!(
            decode_pg_param(
                Some(b"550E8400-E29B-41D4-A716-446655440000".to_vec()),
                0,
                2950
            ),
            Ok(Value::String(
                "550e8400-e29b-41d4-a716-446655440000".to_string()
            ))
        );
        assert!(decode_pg_param(Some(b"not-a-uuid".to_vec()), 0, 2950).is_err());
    }

    #[tokio::test]
    async fn wave65_pgwire_check_23514_timestamptz_uuid_and_jsonb_set_e2e() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x65; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-w65-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");
        let (mut c, _, _) = connect_and_startup(addr, "owner", "default").await;

        let ddl = run_simple_query_collect(
            &mut c,
            "CREATE TABLE w65_items (id UUID PRIMARY KEY DEFAULT gen_random_uuid(), qty BIGINT NOT NULL CHECK (qty > 0), created_at TIMESTAMPTZ NOT NULL, meta JSONB NOT NULL);",
        )
        .await;
        assert!(ddl.iter().any(|(t, _)| *t == b'C'));

        // CHECK violation returns wire SQLSTATE 23514.
        let chk_err = run_simple_query_collect(
            &mut c,
            "INSERT INTO w65_items (qty, created_at, meta) VALUES (0, TIMESTAMPTZ '2026-12-10 10:00:00+07:00', CAST('{\"tier\":\"std\"}' AS JSONB));",
        )
        .await;
        assert!(
            chk_err
                .iter()
                .any(|(t, b)| *t == b'E' && String::from_utf8_lossy(b).contains("23514")),
            "expected 23514 in {chk_err:?}"
        );

        // Valid insert with default UUID, TIMESTAMPTZ offset, and jsonb_set.
        let ins = run_simple_query_collect(
            &mut c,
            "INSERT INTO w65_items (qty, created_at, meta) VALUES (5, TIMESTAMPTZ '2026-12-10 10:00:00+07', jsonb_set(CAST('{\"tier\":\"std\"}' AS JSONB), '{tier}', CAST('\"gold\"' AS JSONB)));",
        )
        .await;
        assert!(ins.iter().any(|(t, _)| *t == b'C'));

        let sel = run_simple_query_collect(
            &mut c,
            "SELECT id, created_at, meta ->> 'tier' AS tier FROM w65_items;",
        )
        .await;
        let row = sel.iter().find(|(t, _)| *t == b'D').expect("DataRow");
        let cells = decode_data_row_texts(&row.1);
        let id_str = cells[0].as_deref().expect("uuid text");
        assert_eq!(id_str.len(), 36);
        assert_eq!(cells[1].as_deref(), Some("2026-12-10 03:00:00+00"));
        assert_eq!(cells[2].as_deref(), Some("gold"));

        // Verify RowDescription advertises OID 1184 for TIMESTAMPTZ column `created_at`.
        let rd = sel.iter().find(|(t, _)| *t == b'T').expect("RowDesc");
        // Parse type_oid of column 2 (`created_at`).
        let mut off = 2usize;
        let mut oids = Vec::new();
        for _ in 0..3 {
            let end = rd.1[off..].iter().position(|&b| b == 0).unwrap() + off;
            off = end + 1 + 4 + 2; // nul + table_oid + attr_num
            let oid = i32::from_be_bytes([rd.1[off], rd.1[off + 1], rd.1[off + 2], rd.1[off + 3]]);
            off += 4 + 2 + 4 + 2; // oid + size + mod + fmt
            oids.push(oid);
        }
        assert_eq!(oids[1], 1184);
        assert_eq!(oids[2], 25); // meta ->> 'tier' is text

        handle.abort();
    }

    #[test]
    fn w89_pg_binary_json_null_codec_and_reserved_tag_guard() {
        assert_eq!(
            decode_pg_param(Some(b"\x01null".to_vec()), 1, 3802),
            Ok(Value::JsonNull)
        );
        assert_eq!(
            decode_pg_param(Some(b"null".to_vec()), 1, 114),
            Ok(Value::JsonNull)
        );
        assert_eq!(decode_pg_param(None, 1, 3802), Ok(Value::Null));
        assert!(
            decode_pg_param(Some(b"\x01{\"$varta_json_null\":true}".to_vec()), 1, 3802).is_err()
        );
    }

    async fn send_parse_bind_describe_portal_execute_sync(stream: &mut TcpStream, query: &str) {
        // Parse (unnamed statement)
        let mut parse_body = Vec::new();
        parse_body.push(0);
        parse_body.extend_from_slice(query.as_bytes());
        parse_body.push(0);
        parse_body.extend_from_slice(&0i16.to_be_bytes());
        stream.write_all(b"P").await.unwrap();
        stream
            .write_all(&((parse_body.len() + 4) as i32).to_be_bytes())
            .await
            .unwrap();
        stream.write_all(&parse_body).await.unwrap();

        // Bind (unnamed portal <- unnamed statement)
        let mut bind_body = Vec::new();
        bind_body.push(0);
        bind_body.push(0);
        bind_body.extend_from_slice(&0i16.to_be_bytes());
        bind_body.extend_from_slice(&0i16.to_be_bytes());
        bind_body.extend_from_slice(&0i16.to_be_bytes());
        stream.write_all(b"B").await.unwrap();
        stream
            .write_all(&((bind_body.len() + 4) as i32).to_be_bytes())
            .await
            .unwrap();
        stream.write_all(&bind_body).await.unwrap();

        // Describe 'P' (unnamed portal)
        let desc_body = [b'P', 0u8];
        stream.write_all(b"D").await.unwrap();
        stream
            .write_all(&((desc_body.len() + 4) as i32).to_be_bytes())
            .await
            .unwrap();
        stream.write_all(&desc_body).await.unwrap();

        // Execute (unnamed portal)
        let mut exec_body = Vec::new();
        exec_body.push(0);
        exec_body.extend_from_slice(&0i32.to_be_bytes());
        stream.write_all(b"E").await.unwrap();
        stream
            .write_all(&((exec_body.len() + 4) as i32).to_be_bytes())
            .await
            .unwrap();
        stream.write_all(&exec_body).await.unwrap();

        // Sync
        stream.write_all(b"S").await.unwrap();
        stream.write_all(&4i32.to_be_bytes()).await.unwrap();
        stream.flush().await.unwrap();
    }

    async fn read_until_ready(stream: &mut TcpStream) -> (Vec<(u8, Vec<u8>)>, u8) {
        let mut msgs = Vec::new();
        loop {
            let (tag, body) = read_backend_msg(stream).await;
            if tag == b'Z' {
                return (msgs, body[0]);
            }
            msgs.push((tag, body));
        }
    }

    #[tokio::test]
    async fn w89_pgwire_describe_portal_error_preserves_0a000_before_25p02() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x89; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("pg-w89-pass-123".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let creds = Credentials {
            username: "owner".to_string(),
            password: pass,
        };
        let (addr, _cancels, handle) =
            spawn_loopback_server_with_adapter(PgServerConfig::default(), adapter, creds)
                .await
                .expect("spawn");
        let (mut c, _, _) = connect_and_startup(addr, "owner", "default").await;

        let ddl =
            run_simple_query_collect(&mut c, "CREATE TABLE w89_t (id BIGINT PRIMARY KEY);").await;
        assert!(ddl.iter().any(|(t, _)| *t == b'C'));

        let begin = run_simple_query_collect(&mut c, "BEGIN;").await;
        assert!(begin.iter().any(|(t, _)| *t == b'C'));

        // Pipelined Parse/Bind/Describe 'P'/Execute/Sync for SELECT ... FOR UPDATE:
        // Describe 'P' emits 0A000 and sets skip_until_sync = true so Execute does NOT
        // overwrite it with 25P02.
        send_parse_bind_describe_portal_execute_sync(&mut c, "SELECT id FROM w89_t FOR UPDATE;")
            .await;
        let (msgs, tx_status) = read_until_ready(&mut c).await;
        let errs: Vec<String> = msgs
            .iter()
            .filter(|(t, _)| *t == b'E')
            .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
            .collect();
        assert_eq!(
            errs.len(),
            1,
            "expected exactly 1 ErrorResponse, got {errs:?}"
        );
        assert!(
            errs[0].contains("0A000"),
            "expected 0A000, got {:?}",
            errs[0]
        );
        assert!(
            !errs[0].contains("25P02"),
            "must not overwrite with 25P02: {:?}",
            errs[0]
        );
        assert_eq!(tx_status, b'E', "transaction must be aborted after error");

        // Subsequent statement before ROLLBACK still returns 25P02.
        send_parse_bind_describe_portal_execute_sync(&mut c, "SELECT id FROM w89_t;").await;
        let (next_msgs, next_tx_status) = read_until_ready(&mut c).await;
        let next_errs: Vec<String> = next_msgs
            .iter()
            .filter(|(t, _)| *t == b'E')
            .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
            .collect();
        assert_eq!(next_errs.len(), 1, "got {next_errs:?}");
        assert!(
            next_errs[0].contains("25P02"),
            "expected 25P02 after aborted tx, got {:?}",
            next_errs[0]
        );
        assert_eq!(next_tx_status, b'E');

        let rb = run_simple_query_collect(&mut c, "ROLLBACK;").await;
        assert!(rb.iter().any(|(t, _)| *t == b'C'));

        handle.abort();
    }
}
