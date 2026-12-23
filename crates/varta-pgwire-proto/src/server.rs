use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

use crate::codec::{
    read_frontend_message, read_startup_packet, write_backend_message, BackendMessage, ColumnDesc,
    FrontendMessage, PgTypeOid, PgWireError, StartupPacket, TxStatus, DEFAULT_MAX_PACKET_BYTES,
};

#[derive(Debug, Clone)]
pub struct PgServerConfig {
    pub require_password: Option<String>,
    pub allow_tls_negotiation: bool,
    pub max_packet_bytes: usize,
    pub max_prepared_statements: usize,
    pub max_portals: usize,
}

impl Default for PgServerConfig {
    fn default() -> Self {
        Self {
            require_password: None,
            allow_tls_negotiation: false,
            max_packet_bytes: DEFAULT_MAX_PACKET_BYTES,
            max_prepared_statements: 64,
            max_portals: 64,
        }
    }
}

#[derive(Debug, Default)]
pub struct CancelRegistry {
    next_pid: AtomicI32,
    sessions: Mutex<HashMap<(i32, i32), Arc<AtomicBool>>>,
    active_handles: std::sync::Mutex<HashMap<(i32, i32), varta_engine_adapter::CancelHandle>>,
}

impl CancelRegistry {
    pub fn new() -> Self {
        Self {
            next_pid: AtomicI32::new(1000),
            sessions: Mutex::new(HashMap::new()),
            active_handles: std::sync::Mutex::new(HashMap::new()),
        }
    }

    pub async fn register(&self) -> (i32, i32, Arc<AtomicBool>) {
        let pid = self.next_pid.fetch_add(1, Ordering::Relaxed);
        let secret = pid.wrapping_mul(31337) ^ 0x5A5A_1234;
        let flag = Arc::new(AtomicBool::new(false));
        self.sessions
            .lock()
            .await
            .insert((pid, secret), Arc::clone(&flag));
        (pid, secret, flag)
    }

    pub fn set_active_handle(
        &self,
        pid: i32,
        secret: i32,
        handle: varta_engine_adapter::CancelHandle,
    ) {
        if let Ok(mut guard) = self.active_handles.lock() {
            guard.insert((pid, secret), handle);
        }
    }

    pub fn clear_active_handle(&self, pid: i32, secret: i32) {
        if let Ok(mut guard) = self.active_handles.lock() {
            guard.remove(&(pid, secret));
        }
    }

    pub async fn cancel(&self, pid: i32, secret: i32) -> bool {
        let found = if let Some(flag) = self.sessions.lock().await.get(&(pid, secret)) {
            flag.store(true, Ordering::SeqCst);
            true
        } else {
            false
        };
        if found {
            if let Ok(guard) = self.active_handles.lock() {
                if let Some(handle) = guard.get(&(pid, secret)) {
                    handle.cancel();
                }
            }
        }
        found
    }

    pub async fn unregister(&self, pid: i32, secret: i32) {
        self.sessions.lock().await.remove(&(pid, secret));
        self.clear_active_handle(pid, secret);
    }

    /// Signals cancellation on all active PGWire sessions and running adapter queries.
    ///
    /// Used during bounded graceful shutdown (deadline expiry or repeated shutdown signal).
    pub async fn cancel_all(&self) -> usize {
        let flags: Vec<Arc<AtomicBool>> = self.sessions.lock().await.values().cloned().collect();
        for flag in &flags {
            flag.store(true, Ordering::SeqCst);
        }
        let handles: Vec<varta_engine_adapter::CancelHandle> = self
            .active_handles
            .lock()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default();
        for handle in &handles {
            handle.cancel();
        }
        flags.len().max(handles.len())
    }
}

#[derive(Debug, Clone)]
struct PreparedStmt {
    query: String,
    param_oids: Vec<i32>,
}

#[derive(Debug, Clone)]
struct Portal {
    query: String,
    params: Vec<Option<Vec<u8>>>,
}

struct SessionState {
    tx_status: TxStatus,
    statements: HashMap<String, PreparedStmt>,
    portals: HashMap<String, Portal>,
    cancel_flag: Arc<AtomicBool>,
    config: PgServerConfig,
}

impl SessionState {
    fn new(cancel_flag: Arc<AtomicBool>, config: PgServerConfig) -> Self {
        Self {
            tx_status: TxStatus::Idle,
            statements: HashMap::new(),
            portals: HashMap::new(),
            cancel_flag,
            config,
        }
    }

    fn execute_sql(&mut self, sql: &str, params: &[Option<Vec<u8>>]) -> Vec<BackendMessage> {
        if self.cancel_flag.swap(false, Ordering::SeqCst) {
            return vec![BackendMessage::ErrorResponse {
                severity: "ERROR".to_string(),
                sqlstate: "57014".to_string(),
                message: "canceling statement due to user request".to_string(),
            }];
        }

        let trimmed = sql.trim().trim_end_matches(';').trim();
        if trimmed.is_empty() {
            return vec![BackendMessage::EmptyQueryResponse];
        }
        let upper = trimmed.to_ascii_uppercase();

        if self.tx_status == TxStatus::FailedTransaction && upper != "ROLLBACK" {
            return vec![BackendMessage::ErrorResponse {
                severity: "ERROR".to_string(),
                sqlstate: "25P02".to_string(),
                message: "current transaction is aborted, commands ignored until end of transaction block".to_string(),
            }];
        }

        if upper == "BEGIN" || upper == "START TRANSACTION" {
            self.tx_status = TxStatus::InTransaction;
            return vec![BackendMessage::CommandComplete("BEGIN".to_string())];
        }
        if upper == "COMMIT" {
            self.tx_status = TxStatus::Idle;
            return vec![BackendMessage::CommandComplete("COMMIT".to_string())];
        }
        if upper == "ROLLBACK" {
            self.tx_status = TxStatus::Idle;
            return vec![BackendMessage::CommandComplete("ROLLBACK".to_string())];
        }
        if upper.starts_with("SET ") {
            return vec![BackendMessage::CommandComplete("SET".to_string())];
        }
        if upper == "SHOW SERVER_VERSION" {
            return vec![
                BackendMessage::RowDescription(vec![ColumnDesc {
                    name: "server_version".to_string(),
                    table_oid: 0,
                    attr_num: 0,
                    type_oid: PgTypeOid::Text,
                    format_code: 0,
                }]),
                BackendMessage::DataRow(vec![Some(b"16.0-varta-proto".to_vec())]),
                BackendMessage::CommandComplete("SHOW".to_string()),
            ];
        }
        if upper == "SELECT VERSION()" {
            return vec![
                BackendMessage::RowDescription(vec![ColumnDesc {
                    name: "version".to_string(),
                    table_oid: 0,
                    attr_num: 0,
                    type_oid: PgTypeOid::Text,
                    format_code: 0,
                }]),
                BackendMessage::DataRow(vec![Some(
                    b"PostgreSQL 16.0 (VartaDB pgwire-proto)".to_vec(),
                )]),
                BackendMessage::CommandComplete("SELECT 1".to_string()),
            ];
        }
        if upper == "SELECT CURRENT_DATABASE()" {
            return vec![
                BackendMessage::RowDescription(vec![ColumnDesc {
                    name: "current_database".to_string(),
                    table_oid: 0,
                    attr_num: 0,
                    type_oid: PgTypeOid::Text,
                    format_code: 0,
                }]),
                BackendMessage::DataRow(vec![Some(b"vartadb".to_vec())]),
                BackendMessage::CommandComplete("SELECT 1".to_string()),
            ];
        }
        if upper.contains("PG_CATALOG.PG_NAMESPACE") || upper.contains("FROM PG_NAMESPACE") {
            return vec![
                BackendMessage::RowDescription(vec![
                    ColumnDesc {
                        name: "oid".to_string(),
                        table_oid: 2615,
                        attr_num: 1,
                        type_oid: PgTypeOid::Int4,
                        format_code: 0,
                    },
                    ColumnDesc {
                        name: "nspname".to_string(),
                        table_oid: 2615,
                        attr_num: 2,
                        type_oid: PgTypeOid::Text,
                        format_code: 0,
                    },
                ]),
                BackendMessage::DataRow(vec![Some(b"11".to_vec()), Some(b"pg_catalog".to_vec())]),
                BackendMessage::DataRow(vec![Some(b"2200".to_vec()), Some(b"public".to_vec())]),
                BackendMessage::DataRow(vec![
                    Some(b"13000".to_vec()),
                    Some(b"information_schema".to_vec()),
                ]),
                BackendMessage::CommandComplete("SELECT 3".to_string()),
            ];
        }
        if upper.contains("PG_CATALOG.PG_TYPE") || upper.contains("FROM PG_TYPE") {
            let types = [
                ("16", "bool"),
                ("23", "int4"),
                ("20", "int8"),
                ("701", "float8"),
                ("25", "text"),
                ("1700", "numeric"),
                ("17", "bytea"),
                ("1114", "timestamp"),
                ("1082", "date"),
            ];
            let mut msgs = vec![BackendMessage::RowDescription(vec![
                ColumnDesc {
                    name: "oid".to_string(),
                    table_oid: 1247,
                    attr_num: 1,
                    type_oid: PgTypeOid::Int4,
                    format_code: 0,
                },
                ColumnDesc {
                    name: "typname".to_string(),
                    table_oid: 1247,
                    attr_num: 2,
                    type_oid: PgTypeOid::Text,
                    format_code: 0,
                },
            ])];
            for (oid, name) in types {
                msgs.push(BackendMessage::DataRow(vec![
                    Some(oid.as_bytes().to_vec()),
                    Some(name.as_bytes().to_vec()),
                ]));
            }
            msgs.push(BackendMessage::CommandComplete(format!(
                "SELECT {}",
                types.len()
            )));
            return msgs;
        }
        if upper.contains("PG_CATALOG.PG_CLASS") || upper.contains("FROM PG_CLASS") {
            return vec![
                BackendMessage::RowDescription(vec![
                    ColumnDesc {
                        name: "oid".to_string(),
                        table_oid: 1259,
                        attr_num: 1,
                        type_oid: PgTypeOid::Int4,
                        format_code: 0,
                    },
                    ColumnDesc {
                        name: "relname".to_string(),
                        table_oid: 1259,
                        attr_num: 2,
                        type_oid: PgTypeOid::Text,
                        format_code: 0,
                    },
                    ColumnDesc {
                        name: "relkind".to_string(),
                        table_oid: 1259,
                        attr_num: 3,
                        type_oid: PgTypeOid::Text,
                        format_code: 0,
                    },
                ]),
                BackendMessage::DataRow(vec![
                    Some(b"1247".to_vec()),
                    Some(b"pg_type".to_vec()),
                    Some(b"r".to_vec()),
                ]),
                BackendMessage::DataRow(vec![
                    Some(b"1259".to_vec()),
                    Some(b"pg_class".to_vec()),
                    Some(b"r".to_vec()),
                ]),
                BackendMessage::DataRow(vec![
                    Some(b"2615".to_vec()),
                    Some(b"pg_namespace".to_vec()),
                    Some(b"r".to_vec()),
                ]),
                BackendMessage::CommandComplete("SELECT 3".to_string()),
            ];
        }
        if upper.starts_with("CREATE EXTENSION") || upper.starts_with("LOCK TABLE") {
            if self.tx_status == TxStatus::InTransaction {
                self.tx_status = TxStatus::FailedTransaction;
            }
            return vec![BackendMessage::ErrorResponse {
                severity: "ERROR".to_string(),
                sqlstate: "0A000".to_string(),
                message: format!("unsupported PostgreSQL feature: {trimmed}"),
            }];
        }
        if upper == "SELECT 1" {
            return vec![
                BackendMessage::RowDescription(vec![ColumnDesc {
                    name: "?column?".to_string(),
                    table_oid: 0,
                    attr_num: 0,
                    type_oid: PgTypeOid::Int4,
                    format_code: 0,
                }]),
                BackendMessage::DataRow(vec![Some(b"1".to_vec())]),
                BackendMessage::CommandComplete("SELECT 1".to_string()),
            ];
        }
        if upper.starts_with("SELECT $1") {
            let val = params
                .first()
                .and_then(|p| p.clone())
                .unwrap_or_else(|| b"NULL".to_vec());
            return vec![
                BackendMessage::RowDescription(vec![ColumnDesc {
                    name: "param1".to_string(),
                    table_oid: 0,
                    attr_num: 0,
                    type_oid: PgTypeOid::Text,
                    format_code: 0,
                }]),
                BackendMessage::DataRow(vec![Some(val)]),
                BackendMessage::CommandComplete("SELECT 1".to_string()),
            ];
        }
        if upper.contains("FROM MISSING_TABLE") {
            if self.tx_status == TxStatus::InTransaction {
                self.tx_status = TxStatus::FailedTransaction;
            }
            return vec![BackendMessage::ErrorResponse {
                severity: "ERROR".to_string(),
                sqlstate: "42P01".to_string(),
                message: "relation \"missing_table\" does not exist".to_string(),
            }];
        }

        if self.tx_status == TxStatus::InTransaction {
            self.tx_status = TxStatus::FailedTransaction;
        }
        vec![BackendMessage::ErrorResponse {
            severity: "ERROR".to_string(),
            sqlstate: "42601".to_string(),
            message: format!("syntax error or unsupported prototype statement: {trimmed}"),
        }]
    }
}

/// Run a single loopback PG v3 server accepting connections until the listener is dropped.
pub async fn serve_connection(
    mut stream: TcpStream,
    config: PgServerConfig,
    cancels: Arc<CancelRegistry>,
) -> Result<(), PgWireError> {
    // Handle optional SSLRequest before Startup
    let startup = match read_startup_packet(&mut stream, config.max_packet_bytes).await? {
        StartupPacket::SslRequest => {
            if config.allow_tls_negotiation {
                stream.write_all(b"S").await?;
                // Prototype: TLS handshake hook point; close cleanly if client expects TLS record
                return Ok(());
            } else {
                stream.write_all(b"N").await?;
                read_startup_packet(&mut stream, config.max_packet_bytes).await?
            }
        }
        other => other,
    };

    match startup {
        StartupPacket::CancelRequest { pid, secret } => {
            cancels.cancel(pid, secret).await;
            return Ok(());
        }
        StartupPacket::SslRequest => {
            return Err(PgWireError::Malformed("duplicate SSLRequest".to_string()));
        }
        StartupPacket::Startup { .. } => {}
    }

    if let Some(ref expected_pw) = config.require_password {
        write_backend_message(
            &mut stream,
            &BackendMessage::AuthenticationCleartextPassword,
        )
        .await?;
        stream.flush().await?;
        match read_frontend_message(&mut stream, config.max_packet_bytes).await? {
            FrontendMessage::PasswordMessage(pw) if &pw == expected_pw => {}
            _ => {
                write_backend_message(
                    &mut stream,
                    &BackendMessage::ErrorResponse {
                        severity: "FATAL".to_string(),
                        sqlstate: "28P01".to_string(),
                        message: "password authentication failed".to_string(),
                    },
                )
                .await?;
                stream.flush().await?;
                return Ok(());
            }
        }
    }

    let (pid, secret, cancel_flag) = cancels.register().await;
    write_backend_message(&mut stream, &BackendMessage::AuthenticationOk).await?;
    for (name, value) in [
        ("server_version", "16.0-varta-proto"),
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

    let mut session = SessionState::new(cancel_flag, config.clone());

    loop {
        let msg = match read_frontend_message(&mut stream, config.max_packet_bytes).await {
            Ok(m) => m,
            Err(PgWireError::Closed) => break,
            Err(e) => {
                cancels.unregister(pid, secret).await;
                return Err(e);
            }
        };

        match msg {
            FrontendMessage::Terminate => break,
            FrontendMessage::Query(sql) => {
                let responses = session.execute_sql(&sql, &[]);
                for resp in responses {
                    write_backend_message(&mut stream, &resp).await?;
                }
                write_backend_message(
                    &mut stream,
                    &BackendMessage::ReadyForQuery(session.tx_status),
                )
                .await?;
                stream.flush().await?;
            }
            FrontendMessage::Parse {
                stmt_name,
                query,
                param_oids,
            } => {
                if session.statements.len() >= session.config.max_prepared_statements
                    && !session.statements.contains_key(&stmt_name)
                {
                    write_backend_message(
                        &mut stream,
                        &BackendMessage::ErrorResponse {
                            severity: "ERROR".to_string(),
                            sqlstate: "53400".to_string(),
                            message: "max prepared statements exceeded".to_string(),
                        },
                    )
                    .await?;
                } else {
                    session
                        .statements
                        .insert(stmt_name, PreparedStmt { query, param_oids });
                    write_backend_message(&mut stream, &BackendMessage::ParseComplete).await?;
                }
            }
            FrontendMessage::Bind {
                portal_name,
                stmt_name,
                params,
                ..
            } => {
                if let Some(stmt) = session.statements.get(&stmt_name).cloned() {
                    if session.portals.len() >= session.config.max_portals
                        && !session.portals.contains_key(&portal_name)
                    {
                        write_backend_message(
                            &mut stream,
                            &BackendMessage::ErrorResponse {
                                severity: "ERROR".to_string(),
                                sqlstate: "53400".to_string(),
                                message: "max portals exceeded".to_string(),
                            },
                        )
                        .await?;
                    } else {
                        session.portals.insert(
                            portal_name,
                            Portal {
                                query: stmt.query,
                                params,
                            },
                        );
                        write_backend_message(&mut stream, &BackendMessage::BindComplete).await?;
                    }
                } else {
                    write_backend_message(
                        &mut stream,
                        &BackendMessage::ErrorResponse {
                            severity: "ERROR".to_string(),
                            sqlstate: "26000".to_string(),
                            message: format!("prepared statement \"{stmt_name}\" does not exist"),
                        },
                    )
                    .await?;
                }
            }
            FrontendMessage::Describe { kind, name } => match kind {
                b'S' => {
                    if let Some(stmt) = session.statements.get(&name) {
                        write_backend_message(
                            &mut stream,
                            &BackendMessage::ParameterDescription(stmt.param_oids.clone()),
                        )
                        .await?;
                        write_backend_message(&mut stream, &BackendMessage::NoData).await?;
                    } else {
                        write_backend_message(
                            &mut stream,
                            &BackendMessage::ErrorResponse {
                                severity: "ERROR".to_string(),
                                sqlstate: "26000".to_string(),
                                message: "prepared statement does not exist".to_string(),
                            },
                        )
                        .await?;
                    }
                }
                b'P' => {
                    write_backend_message(&mut stream, &BackendMessage::NoData).await?;
                }
                _ => {
                    write_backend_message(
                        &mut stream,
                        &BackendMessage::ErrorResponse {
                            severity: "ERROR".to_string(),
                            sqlstate: "08P01".to_string(),
                            message: "invalid Describe kind".to_string(),
                        },
                    )
                    .await?;
                }
            },
            FrontendMessage::Execute { portal_name, .. } => {
                if let Some(portal) = session.portals.get(&portal_name).cloned() {
                    let responses = session.execute_sql(&portal.query, &portal.params);
                    for resp in responses {
                        write_backend_message(&mut stream, &resp).await?;
                    }
                } else {
                    write_backend_message(
                        &mut stream,
                        &BackendMessage::ErrorResponse {
                            severity: "ERROR".to_string(),
                            sqlstate: "34000".to_string(),
                            message: format!("portal \"{portal_name}\" does not exist"),
                        },
                    )
                    .await?;
                }
            }
            FrontendMessage::Close { kind, name } => {
                if kind == b'S' {
                    session.statements.remove(&name);
                } else if kind == b'P' {
                    session.portals.remove(&name);
                }
                write_backend_message(&mut stream, &BackendMessage::CloseComplete).await?;
            }
            FrontendMessage::Sync => {
                write_backend_message(
                    &mut stream,
                    &BackendMessage::ReadyForQuery(session.tx_status),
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
    Ok(())
}

/// Bind an ephemeral loopback listener for testing.
pub async fn spawn_loopback_server(
    config: PgServerConfig,
) -> Result<
    (
        std::net::SocketAddr,
        Arc<CancelRegistry>,
        tokio::task::JoinHandle<()>,
    ),
    PgWireError,
> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let cancels = Arc::new(CancelRegistry::new());
    let cancels_clone = Arc::clone(&cancels);
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let cfg = config.clone();
            let reg = Arc::clone(&cancels_clone);
            tokio::spawn(async move {
                let _ = serve_connection(stream, cfg, reg).await;
            });
        }
    });
    Ok((addr, cancels, handle))
}
