use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

use crate::codec::{
    read_frontend_message, read_startup_packet, write_backend_message, BackendMessage, ColumnDesc,
    FrontendMessage, PgTypeOid, PgWireError, StartupPacket, TxStatus, DEFAULT_MAX_PACKET_BYTES,
};

/// Default upper bound on concurrent sessions tracked by [`CancelRegistry`].
/// Exceeds `AdapterBudgets::default().max_sessions` (256) while preventing unbounded growth.
pub const DEFAULT_MAX_CANCEL_ENTRIES: usize = 1024;
const MAX_KEY_ALLOC_ATTEMPTS: usize = 64;

#[inline]
fn constant_time_eq_i32(a: i32, b: i32) -> bool {
    let ab = a.to_be_bytes();
    let bb = b.to_be_bytes();
    let mut diff = 0u8;
    for i in 0..4 {
        diff |= ab[i] ^ bb[i];
    }
    std::hint::black_box(diff) == 0
}

fn generate_cancel_key_pair() -> Result<(i32, i32), PgWireError> {
    let mut buf = [0u8; 8];
    varta_engine_adapter::try_fill_os_random(&mut buf)
        .map_err(|_| PgWireError::Internal("failed to generate cancel token".to_string()))?;
    // Keep `pid` within positive `i32` range (PGWire clients treat backend PID as positive);
    // `0` is skipped by the caller's retry loop.
    let pid = (u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) & 0x7FFF_FFFF) as i32;
    let secret = i32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    Ok((pid, secret))
}

#[derive(Clone)]
pub struct PgServerConfig {
    pub require_password: Option<String>,
    pub allow_tls_negotiation: bool,
    pub max_packet_bytes: usize,
    pub max_prepared_statements: usize,
    pub max_portals: usize,
}

impl fmt::Debug for PgServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgServerConfig")
            .field(
                "require_password",
                &self.require_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field("allow_tls_negotiation", &self.allow_tls_negotiation)
            .field("max_packet_bytes", &self.max_packet_bytes)
            .field("max_prepared_statements", &self.max_prepared_statements)
            .field("max_portals", &self.max_portals)
            .finish()
    }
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

struct CancelEntry {
    generation: u64,
    secret: i32,
    flag: Arc<AtomicBool>,
    active_handle: Option<varta_engine_adapter::CancelHandle>,
}

impl fmt::Debug for CancelEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelEntry")
            .field("generation", &self.generation)
            .field("secret", &"[REDACTED]")
            .field("cancelled", &self.flag.load(Ordering::Relaxed))
            .field("has_active_handle", &self.active_handle.is_some())
            .finish()
    }
}

#[derive(Debug)]
struct CancelState {
    next_generation: u64,
    sessions: HashMap<i32, CancelEntry>,
}

/// Bounded registry mapping PGWire backend PIDs to CSPRNG-authenticated cancel handles.
///
/// Uses a single synchronous [`std::sync::Mutex`] that is never held across `.await`, enabling
/// deterministic RAII unregistration on disconnect, error, panic unwind, or task abort.
pub struct CancelRegistry {
    max_entries: usize,
    state: Mutex<CancelState>,
}

impl fmt::Debug for CancelRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let active_sessions = self.state.lock().map(|g| g.sessions.len()).unwrap_or(0);
        f.debug_struct("CancelRegistry")
            .field("max_entries", &self.max_entries)
            .field("active_sessions", &active_sessions)
            .finish()
    }
}

impl Default for CancelRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII guard that removes its `(pid, generation, secret)` entry from [`CancelRegistry`] on drop.
///
/// Matching both monotonic `generation` and constant-time `secret` prevents a stale guard drop
/// from removing a newly registered session that reused the same `pid` (or even `(pid, secret)`).
pub struct CancelGuard {
    registry: Arc<CancelRegistry>,
    pid: i32,
    generation: u64,
    secret: i32,
    cancel_flag: Arc<AtomicBool>,
    disarmed: bool,
}

impl fmt::Debug for CancelGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelGuard")
            .field("pid", &self.pid)
            .field("generation", &self.generation)
            .field("secret", &"[REDACTED]")
            .field("cancelled", &self.cancel_flag.load(Ordering::Relaxed))
            .finish()
    }
}

impl CancelGuard {
    pub fn pid(&self) -> i32 {
        self.pid
    }

    pub fn secret(&self) -> i32 {
        self.secret
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn cancel_flag(&self) -> &Arc<AtomicBool> {
        &self.cancel_flag
    }

    pub fn set_active_handle(&self, handle: varta_engine_adapter::CancelHandle) {
        self.registry
            .set_active_handle_for_gen(self.pid, self.generation, self.secret, handle);
    }

    pub fn clear_active_handle(&self) {
        self.registry
            .clear_active_handle_for_gen(self.pid, self.generation, self.secret);
    }

    pub fn unregister(mut self) {
        self.disarmed = true;
        self.registry
            .unregister_for_gen(self.pid, self.generation, self.secret);
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.registry
                .unregister_for_gen(self.pid, self.generation, self.secret);
        }
    }
}

impl CancelRegistry {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_MAX_CANCEL_ENTRIES)
    }

    pub fn with_capacity(max_entries: usize) -> Self {
        Self {
            max_entries,
            state: Mutex::new(CancelState {
                next_generation: 0,
                sessions: HashMap::new(),
            }),
        }
    }

    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn len(&self) -> usize {
        self.state.lock().map(|g| g.sessions.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn register(self: &Arc<Self>) -> Result<CancelGuard, PgWireError> {
        self.register_with_rng(generate_cancel_key_pair)
    }

    pub(crate) fn register_with_rng(
        self: &Arc<Self>,
        mut rng: impl FnMut() -> Result<(i32, i32), PgWireError>,
    ) -> Result<CancelGuard, PgWireError> {
        // Fast-path capacity check before drawing from the OS CSPRNG.
        {
            let guard = self
                .state
                .lock()
                .map_err(|_| PgWireError::Internal("cancel registry lock poisoned".to_string()))?;
            if guard.sessions.len() >= self.max_entries {
                return Err(PgWireError::CapacityExceeded {
                    max: self.max_entries,
                });
            }
        }

        for _ in 0..MAX_KEY_ALLOC_ATTEMPTS {
            let (pid, secret) = rng()?;
            if pid <= 0 || secret == 0 {
                continue;
            }
            let mut guard = self
                .state
                .lock()
                .map_err(|_| PgWireError::Internal("cancel registry lock poisoned".to_string()))?;
            if guard.sessions.len() >= self.max_entries {
                return Err(PgWireError::CapacityExceeded {
                    max: self.max_entries,
                });
            }
            if guard.sessions.contains_key(&pid) {
                continue;
            }
            guard.next_generation = guard.next_generation.wrapping_add(1).max(1);
            let generation = guard.next_generation;
            let flag = Arc::new(AtomicBool::new(false));
            guard.sessions.insert(
                pid,
                CancelEntry {
                    generation,
                    secret,
                    flag: Arc::clone(&flag),
                    active_handle: None,
                },
            );
            return Ok(CancelGuard {
                registry: Arc::clone(self),
                pid,
                generation,
                secret,
                cancel_flag: flag,
                disarmed: false,
            });
        }

        Err(PgWireError::Internal(
            "failed to allocate unique cancel key".to_string(),
        ))
    }

    pub fn set_active_handle(
        &self,
        pid: i32,
        secret: i32,
        handle: varta_engine_adapter::CancelHandle,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some(entry) = guard.sessions.get_mut(&pid) {
                if constant_time_eq_i32(entry.secret, secret) {
                    entry.active_handle = Some(handle);
                }
            }
        }
    }

    pub fn clear_active_handle(&self, pid: i32, secret: i32) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some(entry) = guard.sessions.get_mut(&pid) {
                if constant_time_eq_i32(entry.secret, secret) {
                    entry.active_handle = None;
                }
            }
        }
    }

    pub(crate) fn set_active_handle_for_gen(
        &self,
        pid: i32,
        generation: u64,
        secret: i32,
        handle: varta_engine_adapter::CancelHandle,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some(entry) = guard.sessions.get_mut(&pid) {
                let gen_ok = entry.generation == generation;
                let sec_ok = constant_time_eq_i32(entry.secret, secret);
                if std::hint::black_box(u8::from(gen_ok) & u8::from(sec_ok)) == 1 {
                    entry.active_handle = Some(handle);
                }
            }
        }
    }

    pub(crate) fn clear_active_handle_for_gen(&self, pid: i32, generation: u64, secret: i32) {
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(entry) = guard.sessions.get_mut(&pid) {
            let gen_ok = entry.generation == generation;
            let sec_ok = constant_time_eq_i32(entry.secret, secret);
            if std::hint::black_box(u8::from(gen_ok) & u8::from(sec_ok)) == 1 {
                entry.active_handle = None;
            }
        }
    }

    fn unregister_for_gen(&self, pid: i32, generation: u64, secret: i32) {
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let should_remove = match guard.sessions.get(&pid) {
            Some(entry) => {
                let gen_ok = entry.generation == generation;
                let sec_ok = constant_time_eq_i32(entry.secret, secret);
                std::hint::black_box(u8::from(gen_ok) & u8::from(sec_ok)) == 1
            }
            None => false,
        };
        if should_remove {
            guard.sessions.remove(&pid);
        }
    }

    /// Synchronously cancels a generation-fenced session entry without holding the mutex while
    /// invoking [`varta_engine_adapter::CancelHandle::cancel`]. Safe to invoke from
    /// [`varta_core::SessionTerminationHook`].
    pub(crate) fn cancel_for_gen_sync(&self, pid: i32, generation: u64, secret: i32) -> bool {
        let (flag_to_set, handle_to_cancel) = {
            let guard = match self.state.lock() {
                Ok(g) => g,
                Err(_) => return false,
            };
            let (exists, stored_gen, stored_secret, flag, handle) = match guard.sessions.get(&pid) {
                Some(entry) => (
                    true,
                    entry.generation,
                    entry.secret,
                    Some(Arc::clone(&entry.flag)),
                    entry.active_handle.clone(),
                ),
                None => (false, 0, 0, None, None),
            };
            let gen_ok = stored_gen == generation;
            let sec_ok = constant_time_eq_i32(stored_secret, secret);
            let matched =
                std::hint::black_box(u8::from(exists) & u8::from(gen_ok) & u8::from(sec_ok));
            if matched == 1 {
                (flag, handle)
            } else {
                (None, None)
            }
        };

        if let Some(flag) = flag_to_set {
            flag.store(true, Ordering::SeqCst);
            if let Some(handle) = handle_to_cancel {
                handle.cancel();
            }
            true
        } else {
            false
        }
    }

    /// Attempts to cancel the session identified by `(pid, secret)`.
    ///
    /// Performs constant-time secret comparison (including a dummy compare when `pid` is absent),
    /// releases the mutex before signalling the flag or active query handle, and never leaks
    /// secret material or existence over the wire (callers return silent EOF per PGWire v3).
    pub async fn cancel(&self, pid: i32, secret: i32) -> bool {
        let (flag_to_set, handle_to_cancel) = {
            let guard = match self.state.lock() {
                Ok(g) => g,
                Err(_) => return false,
            };
            let (exists, stored_secret, flag, handle) = match guard.sessions.get(&pid) {
                Some(entry) => (
                    true,
                    entry.secret,
                    Some(Arc::clone(&entry.flag)),
                    entry.active_handle.clone(),
                ),
                None => (false, 0, None, None),
            };
            let matched = std::hint::black_box(
                u8::from(exists) & u8::from(constant_time_eq_i32(stored_secret, secret)),
            );
            if matched == 1 {
                (flag, handle)
            } else {
                (None, None)
            }
        };

        if let Some(flag) = flag_to_set {
            flag.store(true, Ordering::SeqCst);
            if let Some(handle) = handle_to_cancel {
                handle.cancel();
            }
            true
        } else {
            false
        }
    }

    pub async fn unregister(&self, pid: i32, secret: i32) {
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let should_remove = match guard.sessions.get(&pid) {
            Some(entry) => constant_time_eq_i32(entry.secret, secret),
            None => false,
        };
        if should_remove {
            guard.sessions.remove(&pid);
        }
    }

    /// Signals cancellation on all active PGWire sessions and running adapter queries.
    ///
    /// Used during bounded graceful shutdown (deadline expiry or repeated shutdown signal).
    pub async fn cancel_all(&self) -> usize {
        let (flags, handles) = {
            let guard = match self.state.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            let flags: Vec<Arc<AtomicBool>> = guard
                .sessions
                .values()
                .map(|e| Arc::clone(&e.flag))
                .collect();
            let handles: Vec<varta_engine_adapter::CancelHandle> = guard
                .sessions
                .values()
                .filter_map(|e| e.active_handle.clone())
                .collect();
            (flags, handles)
        };
        for flag in &flags {
            flag.store(true, Ordering::SeqCst);
        }
        for handle in &handles {
            handle.cancel();
        }
        flags.len().max(handles.len())
    }

    /// Drains and cancels all remaining entries during listener shutdown.
    pub fn clear(&self) -> usize {
        let entries: Vec<CancelEntry> = {
            let mut guard = match self.state.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.sessions.drain().map(|(_, entry)| entry).collect()
        };
        let count = entries.len();
        for entry in entries {
            entry.flag.store(true, Ordering::SeqCst);
            if let Some(handle) = entry.active_handle {
                handle.cancel();
            }
        }
        count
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

    let cancel_guard = match cancels.register() {
        Ok(guard) => guard,
        Err(PgWireError::CapacityExceeded { .. }) => {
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
    let secret = cancel_guard.secret();
    let cancel_flag = Arc::clone(cancel_guard.cancel_flag());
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
            Err(e) => return Err(e),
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

    drop(cancel_guard);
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

#[cfg(test)]
mod tests {
    use super::PgServerConfig;

    #[test]
    fn r14_pg_server_config_debug_redacts_require_password() {
        let secret = "TopSecretPgWirePw#Wave78!";
        let cfg = PgServerConfig {
            require_password: Some(secret.to_string()),
            ..PgServerConfig::default()
        };
        let dbg = format!("{cfg:?}");
        assert!(
            dbg.contains("[REDACTED]"),
            "Debug output must redact require_password: {dbg}"
        );
        assert!(
            !dbg.contains(secret),
            "Debug output leaked plaintext password: {dbg}"
        );

        let default_dbg = format!("{:?}", PgServerConfig::default());
        assert!(
            default_dbg.contains("require_password: None"),
            "Default Debug output should show None: {default_dbg}"
        );
        assert!(
            !default_dbg.contains("[REDACTED]"),
            "Default Debug output should not show [REDACTED] for None: {default_dbg}"
        );
    }
}
