//! Real-engine PostgreSQL v3 wire bridge backed by `ExperimentalEngineAdapter`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use varta_core::{AdmissionPermit, MemoryReservation, WorkloadClass};
use varta_engine_adapter::{
    AdapterError, AdapterQueryResult, AdapterSession, AdapterType, CancelHandle, Credentials,
    ExperimentalEngineAdapter, Params, QueryLanguage, SecretString, TxState, Value,
};
use varta_types::{Decimal, ErrorCode, FiniteF64, Timestamp, VartaError};

use crate::codec::{
    read_frontend_message, read_startup_packet, write_backend_message, BackendMessage, ColumnDesc,
    FrontendMessage, PgTypeOid, PgWireError, StartupPacket, TxStatus,
};
use crate::server::{CancelRegistry, PgServerConfig};

fn map_adapter_type_to_pg_oid(ty: AdapterType) -> PgTypeOid {
    match ty {
        AdapterType::Int64 => PgTypeOid::Int8,
        AdapterType::Bool => PgTypeOid::Bool,
        _ => PgTypeOid::Text,
    }
}

fn parse_pg_temporal(s: &str) -> Option<Timestamp> {
    let trimmed = s.trim();
    let normalized = if trimmed.len() == 10 {
        format!("{trimmed}T00:00:00Z")
    } else if trimmed.len() >= 19 && trimmed.as_bytes().get(10) == Some(&b' ') {
        let rest = &trimmed[11..];
        if rest.ends_with('Z') || rest.contains('+') || rest.contains('-') {
            format!("{}T{rest}", &trimmed[..10])
        } else {
            format!("{}T{rest}Z", &trimmed[..10])
        }
    } else {
        trimmed.to_string()
    };
    Timestamp::parse_rfc3339(&normalized).ok()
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

fn value_to_pg_text(val: &Value) -> Option<Vec<u8>> {
    match val {
        Value::Null => None,
        Value::Bool(b) => Some(if *b { b"t".to_vec() } else { b"f".to_vec() }),
        Value::Int(i) => Some(i.to_string().into_bytes()),
        Value::Float(f) => Some(f.get().to_string().into_bytes()),
        Value::Decimal(d) => Some(d.to_string().into_bytes()),
        Value::Timestamp(t) => Some(t.as_nanos().to_string().into_bytes()),
        Value::String(s) => Some(s.as_bytes().to_vec()),
        Value::Bytes(b) => Some(format!("\\x{}", hex_encode(b)).into_bytes()),
        Value::Array(_) | Value::Object(_) => Some(format!("{val:?}").into_bytes()),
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
        _ => err.sqlstate(),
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
    secret: i32,
    cancel_flag: Arc<AtomicBool>,
}

struct ActiveCancelGuard {
    cancels: Arc<CancelRegistry>,
    pid: i32,
    secret: i32,
}

impl Drop for ActiveCancelGuard {
    fn drop(&mut self) {
        self.cancels.clear_active_handle(self.pid, self.secret);
    }
}

fn tx_state_to_pg(state: TxState) -> TxStatus {
    match state {
        TxState::Idle => TxStatus::Idle,
        TxState::InTransaction => TxStatus::InTransaction,
        TxState::Aborted => TxStatus::FailedTransaction,
    }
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
                for (k, v) in params {
                    if k == "database" && !v.is_empty() {
                        database = Some(v);
                    } else if k == "user" && !v.is_empty() {
                        username = Some(v);
                    }
                }
                break;
            }
        }
    }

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

    let mut session = match adapter.open_session(creds, database.as_deref(), None).await {
        Ok(s) => s,
        Err(err) => {
            write_backend_message(
                &mut stream,
                &BackendMessage::ErrorResponse {
                    severity: "FATAL".to_string(),
                    sqlstate: pg_adapter_sqlstate(&err).to_string(),
                    message: err.to_string(),
                },
            )
            .await?;
            stream.flush().await?;
            return Ok(());
        }
    };

    let (pid, secret, cancel_flag) = cancels.register().await;
    let cancel_ctx = PgCancelCtx {
        cancels: Arc::clone(&cancels),
        pid,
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

    loop {
        let msg = match read_frontend_message(&mut stream, config.max_packet_bytes).await {
            Ok(m) => m,
            Err(PgWireError::Io(ref e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(e) => {
                cancels.unregister(pid, secret).await;
                return Err(e);
            }
        };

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
                } else {
                    stmts.insert(stmt_name, (query, param_oids));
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
                    } else {
                        let mut bound = Params::new();
                        for (idx, raw_opt) in params.into_iter().enumerate() {
                            let fmt = if param_formats.len() == 1 {
                                param_formats[0]
                            } else {
                                param_formats.get(idx).copied().unwrap_or(0)
                            };
                            let oid = param_oids.get(idx).copied().unwrap_or(25);
                            let val = match raw_opt {
                                None => Value::Null,
                                Some(bytes) if fmt == 1 => match (oid, bytes.len()) {
                                    (16, 1) => Value::Bool(bytes[0] != 0),
                                    (700, 4) => {
                                        let f = f32::from_be_bytes([
                                            bytes[0], bytes[1], bytes[2], bytes[3],
                                        ]);
                                        FiniteF64::new(f64::from(f))
                                            .map(Value::Float)
                                            .unwrap_or(Value::Null)
                                    }
                                    (701, 8) => {
                                        let f = f64::from_be_bytes([
                                            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4],
                                            bytes[5], bytes[6], bytes[7],
                                        ]);
                                        FiniteF64::new(f).map(Value::Float).unwrap_or(Value::Null)
                                    }
                                    (17, _) => Value::Bytes(bytes),
                                    (20 | 0, 8) => Value::Int(i64::from_be_bytes([
                                        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5],
                                        bytes[6], bytes[7],
                                    ])),
                                    (23 | 0, 4) => Value::Int(i64::from(i32::from_be_bytes([
                                        bytes[0], bytes[1], bytes[2], bytes[3],
                                    ]))),
                                    (21 | 0, 2) => Value::Int(i64::from(i16::from_be_bytes([
                                        bytes[0], bytes[1],
                                    ]))),
                                    _ => Value::Bytes(bytes),
                                },
                                Some(bytes) => {
                                    let s = String::from_utf8_lossy(&bytes).to_string();
                                    match oid {
                                        16 => {
                                            Value::Bool(s == "t" || s.eq_ignore_ascii_case("true"))
                                        }
                                        20 | 21 | 23 => s
                                            .parse::<i64>()
                                            .map(Value::Int)
                                            .unwrap_or(Value::String(s)),
                                        700 | 701 => s
                                            .parse::<f64>()
                                            .ok()
                                            .and_then(|f| FiniteF64::new(f).ok())
                                            .map(Value::Float)
                                            .unwrap_or(Value::String(s)),
                                        1700 => Decimal::parse(s.trim())
                                            .map(Value::Decimal)
                                            .unwrap_or(Value::String(s)),
                                        1082 | 1114 | 1184 => parse_pg_temporal(&s)
                                            .map(Value::Timestamp)
                                            .unwrap_or(Value::String(s)),
                                        17 => parse_pg_bytea_hex(&s)
                                            .map(Value::Bytes)
                                            .unwrap_or_else(|| Value::Bytes(bytes)),
                                        _ => Value::String(s),
                                    }
                                }
                            };
                            bound.insert((idx + 1).to_string(), val);
                        }
                        portals.insert(portal_name, (query, bound));
                        write_backend_message(&mut stream, &BackendMessage::BindComplete).await?;
                    }
                } else {
                    send_err(
                        &mut stream,
                        "26000",
                        &format!("prepared statement \"{stmt_name}\" does not exist"),
                    )
                    .await?;
                }
            }
            FrontendMessage::Describe { kind, name } => match kind {
                b'S' => {
                    if let Some((_, param_oids)) = stmts.get(&name) {
                        write_backend_message(
                            &mut stream,
                            &BackendMessage::ParameterDescription(param_oids.clone()),
                        )
                        .await?;
                        write_backend_message(&mut stream, &BackendMessage::NoData).await?;
                    } else {
                        send_err(&mut stream, "26000", "prepared statement does not exist").await?;
                    }
                }
                b'P' => {
                    if let Some((query, bound)) = portals.get(&name).cloned() {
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
                                }
                                Ok((_permit, _mem_res)) => {
                                    let cancel_handle = CancelHandle::new();
                                    if cancel_ctx.cancel_flag.swap(false, Ordering::SeqCst) {
                                        cancel_handle.cancel();
                                    }
                                    cancel_ctx.cancels.set_active_handle(
                                        cancel_ctx.pid,
                                        cancel_ctx.secret,
                                        cancel_handle.clone(),
                                    );
                                    let _guard = ActiveCancelGuard {
                                        cancels: Arc::clone(&cancel_ctx.cancels),
                                        pid: cancel_ctx.pid,
                                        secret: cancel_ctx.secret,
                                    };
                                    match session
                                        .execute_with_cancel(
                                            &query,
                                            bound.clone(),
                                            QueryLanguage::Sql,
                                            None,
                                            Some(&cancel_handle),
                                        )
                                        .await
                                    {
                                        Ok(AdapterQueryResult::Rows {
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
                                            send_err(
                                                &mut stream,
                                                pg_adapter_sqlstate(&err),
                                                &err.to_string(),
                                            )
                                            .await?;
                                        }
                                    }
                                }
                            }
                        } else {
                            write_backend_message(&mut stream, &BackendMessage::NoData).await?;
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
                    let upper = query.trim().to_ascii_uppercase();
                    if upper.starts_with("SELECT ") || upper.starts_with("WITH ") {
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
                } else {
                    send_err(
                        &mut stream,
                        "34000",
                        &format!("portal \"{portal_name}\" does not exist"),
                    )
                    .await?;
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

    cancels.unregister(pid, secret).await;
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
    let trimmed = raw_sql.trim().trim_end_matches(';').trim();
    if is_comment_or_whitespace_only(trimmed) {
        write_backend_message(stream, &BackendMessage::EmptyQueryResponse).await?;
        return Ok(());
    }

    let upper = trimmed.to_ascii_uppercase();
    if upper == "BEGIN"
        || upper == "START TRANSACTION"
        || upper.starts_with("BEGIN ")
        || upper.starts_with("START TRANSACTION ")
    {
        match session.begin(None) {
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
    if upper == "COMMIT" || upper == "END" {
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
    if upper == "ROLLBACK" {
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
    if upper.starts_with("SET ") || upper.starts_with("RESET ") || upper.starts_with("DISCARD ") {
        write_backend_message(stream, &BackendMessage::CommandComplete("SET".to_string())).await?;
        return Ok(());
    }
    if upper == "SHOW STANDARD_CONFORMING_STRINGS" {
        return send_single_text_row(stream, "standard_conforming_strings", "on", "SHOW").await;
    }
    if upper == "SHOW TRANSACTION ISOLATION LEVEL" {
        return send_single_text_row(stream, "transaction_isolation", "serializable", "SHOW").await;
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
        } else if upper.contains("TRANSACTION_ISOLATION") {
            "serializable"
        } else {
            ""
        };
        return send_single_text_row(stream, "current_setting", val, "SELECT 1").await;
    }

    let reopen_tx_after_ddl =
        if session.tx_state() == TxState::InTransaction && is_ddl_statement(&upper) {
            if let Err(err) = session.commit().await {
                send_err(stream, err.sqlstate(), &err.to_string()).await?;
                return Ok(());
            }
            true
        } else {
            false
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
    cancel_ctx
        .cancels
        .set_active_handle(cancel_ctx.pid, cancel_ctx.secret, cancel_handle.clone());
    let _cancel_guard = ActiveCancelGuard {
        cancels: Arc::clone(&cancel_ctx.cancels),
        pid: cancel_ctx.pid,
        secret: cancel_ctx.secret,
    };

    match session
        .execute_with_cancel(
            raw_sql,
            params,
            QueryLanguage::Sql,
            None,
            Some(&cancel_handle),
        )
        .await
    {
        Ok(AdapterQueryResult::Rows {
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
                let vals = columns
                    .iter()
                    .map(|c| row.get(&c.name).and_then(value_to_pg_text))
                    .collect();
                write_backend_message(stream, &BackendMessage::DataRow(vals)).await?;
            }
            write_backend_message(
                stream,
                &BackendMessage::CommandComplete(format!("SELECT {total_rows}")),
            )
            .await?;
        }
        Ok(AdapterQueryResult::Mutated { affected }) => {
            let tag = pg_command_tag(&upper, affected);
            write_backend_message(stream, &BackendMessage::CommandComplete(tag)).await?;
        }
        Ok(AdapterQueryResult::Explain { plan }) => {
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
    if reopen_tx_after_ddl {
        if let Err(err) = session.begin(None) {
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
    } else if upper.starts_with("CREATE INDEX") {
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
    cancel_ctx
        .cancels
        .set_active_handle(cancel_ctx.pid, cancel_ctx.secret, cancel_handle.clone());
    let _cancel_guard = ActiveCancelGuard {
        cancels: Arc::clone(&cancel_ctx.cancels),
        pid: cancel_ctx.pid,
        secret: cancel_ctx.secret,
    };

    match session
        .execute_with_cancel(
            raw_sql,
            params,
            QueryLanguage::Sql,
            None,
            Some(&cancel_handle),
        )
        .await
    {
        Ok(AdapterQueryResult::Rows {
            columns,
            rows,
            total_rows,
        }) => {
            for row in rows {
                let vals = columns
                    .iter()
                    .map(|c| row.get(&c.name).and_then(value_to_pg_text))
                    .collect();
                write_backend_message(stream, &BackendMessage::DataRow(vals)).await?;
            }
            write_backend_message(
                stream,
                &BackendMessage::CommandComplete(format!("SELECT {total_rows}")),
            )
            .await?;
        }
        Ok(_) => {
            write_backend_message(
                stream,
                &BackendMessage::CommandComplete("SELECT 0".to_string()),
            )
            .await?;
        }
        Err(err) => {
            send_err(stream, pg_adapter_sqlstate(&err), &err.to_string()).await?;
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
}
