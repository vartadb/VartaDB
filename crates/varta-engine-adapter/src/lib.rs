#![forbid(unsafe_code)]
//! Track C experimental engine adapter.
//!
//! Bridges Wave 1-3 experimental prototypes (`varta-opt-proto`, `varta-pgwire-proto`,
//! `varta-mysqlwire-proto`, `varta-migrate`, `vartalab`) to the real `varta-core`
//! engine without creating a second transaction manager or bypassing native RBAC,
//! tenant isolation, MVCC, or SSI.

#[cfg(feature = "experimental_sql")]
#[deprecated(
    note = "Wave 7 P0 quarantined: leaks cte_tmp_* collections and has broken SAVEPOINT write-set rollback; use native varta-sql/varta-ir/varta-txn"
)]
pub mod experimental_sql;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::watch;
use uuid::Uuid;

pub use varta_core::{
    resolve_language_version, restore_backup_outcome, restore_pitr_to_commit_seq,
    restore_pitr_to_wal_seq, ActiveQueryGuard, ActiveQueryRegistry, BackupOutcome,
    CheckpointOutcome, DurabilityMode, Engine, EngineConfig, EngineMetrics, PositionalRows,
    QueryLanguage, RestoreOutcome, Session, SessionGuard, SessionId, SessionMetadata,
    SessionProtocol, SessionRegistration, SessionRegistry, SessionRegistryConfig, SessionState,
    SessionTerminationHook, SqlDialect, TerminateSessionOutcome, TerminationReason,
    DEFAULT_VARTAQL_VERSION, LEGACY_VARTAQL_VERSION, SQL_COMPATIBILITY_PROFILE,
};
pub use varta_query::{Params, QueryOutput};
pub use varta_security::{
    try_fill_os_random, AuthToken, ChainedAuditEntry, Credentials, EncryptionKey, Permission,
    Principal, SecretString, TenantQuota,
};
pub use varta_storage::DiskConfig;
pub use varta_txn::{CommitSeq, IsolationLevel, TxnId};
pub use varta_types::{ErrorCode, Value, VartaError};

/// Errors returned by [`ExperimentalEngineAdapter`], preserving `varta-types` [`ErrorCode`]
/// and ISO/IEC 9075 5-character SQLSTATE diagnostics.
#[derive(Debug, Error)]
pub enum AdapterError {
    #[error("[{sqlstate}] {message}")]
    Engine {
        code: ErrorCode,
        sqlstate: &'static str,
        message: String,
    },
    #[error("[57014] query cancelled")]
    Cancelled,
    #[error("[57014] query budget exceeded: {0}")]
    BudgetExceeded(String),
    #[error(
        "[25P02] current transaction is aborted, commands ignored until end of transaction block"
    )]
    TransactionAborted,
    #[error("[25001] transaction already active in session")]
    TransactionAlreadyActive,
    #[error("[25P01] no active transaction in session")]
    NoActiveTransaction,
    #[error("[26000] unknown prepared statement '{0}'")]
    UnknownPreparedStatement(String),
    #[error("[53300] session limit exceeded (max {0})")]
    SessionLimitExceeded(usize),
}

impl AdapterError {
    /// Returns the 5-character SQLSTATE code for wire protocols.
    pub fn sqlstate(&self) -> &'static str {
        match self {
            Self::Engine { sqlstate, .. } => sqlstate,
            Self::Cancelled | Self::BudgetExceeded(_) => "57014",
            Self::TransactionAborted => "25P02",
            Self::TransactionAlreadyActive => "25001",
            Self::NoActiveTransaction => "25P01",
            Self::UnknownPreparedStatement(_) => "26000",
            Self::SessionLimitExceeded(_) => "53300",
        }
    }

    /// Returns the underlying [`ErrorCode`] when originated from `varta-core`.
    pub fn error_code(&self) -> ErrorCode {
        match self {
            Self::Engine { code, .. } => *code,
            Self::Cancelled => ErrorCode::Cancelled,
            Self::BudgetExceeded(_) | Self::SessionLimitExceeded(_) => ErrorCode::ResourceLimit,
            Self::TransactionAborted
            | Self::TransactionAlreadyActive
            | Self::NoActiveTransaction => ErrorCode::InvalidQuery,
            Self::UnknownPreparedStatement(_) => ErrorCode::NotFound,
        }
    }
}

impl From<VartaError> for AdapterError {
    fn from(err: VartaError) -> Self {
        Self::Engine {
            code: err.code,
            sqlstate: err.pg_sqlstate(),
            message: err.message,
        }
    }
}

/// Resource budgets enforced per adapter / session.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct AdapterBudgets {
    pub max_rows: usize,
    pub query_timeout: Duration,
    pub max_prepared_stmts: usize,
    pub max_sessions: usize,
}

impl Default for AdapterBudgets {
    fn default() -> Self {
        Self {
            max_rows: 100_000,
            query_timeout: Duration::from_secs(30),
            max_prepared_stmts: 128,
            max_sessions: 256,
        }
    }
}

/// Logical adapter data types mapped from [`varta_types::Value`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdapterType {
    Null,
    Bool,
    Int64,
    Float64,
    Decimal,
    Timestamp,
    Date,
    Text,
    Bytes,
    Json,
}

impl AdapterType {
    /// Infers an [`AdapterType`] from a runtime [`Value`].
    pub fn from_value(v: &Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::JsonNull => Self::Json,
            Value::Bool(_) => Self::Bool,
            Value::Int(_) => Self::Int64,
            Value::Float(_) => Self::Float64,
            Value::Decimal(_) => Self::Decimal,
            Value::Timestamp(_) => Self::Timestamp,
            Value::String(_) => Self::Text,
            Value::Bytes(_) => Self::Bytes,
            Value::Array(_) | Value::Object(_) => Self::Json,
        }
    }
}

/// Column metadata derived from executed result rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnMeta {
    pub name: String,
    pub data_type: AdapterType,
    pub nullable: bool,
}

/// Normalized query execution result returned by [`AdapterSession`].
#[derive(Debug, Clone, PartialEq)]
pub enum AdapterQueryResult {
    Rows {
        columns: Vec<ColumnMeta>,
        rows: Vec<BTreeMap<String, Value>>,
        total_rows: usize,
    },
    Mutated {
        affected: usize,
    },
    Explain {
        plan: String,
    },
}

/// Normalized positional query result preserving duplicate column names and exact order (`W64_03`).
#[derive(Debug, Clone, PartialEq)]
pub enum AdapterPositionalResult {
    Rows {
        columns: Vec<ColumnMeta>,
        rows: Vec<Vec<Value>>,
        total_rows: usize,
    },
    Mutated {
        affected: usize,
    },
    Explain {
        plan: String,
    },
}

/// Explicit transaction state for wire protocols (`I`, `T`, `E`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TxState {
    Idle,
    InTransaction,
    Aborted,
}

/// Negotiated capabilities advertised by [`ExperimentalEngineAdapter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterCapabilities {
    pub sql_profile: String,
    pub vartaql_default: String,
    pub vartaql_legacy: String,
    pub supports_prepared_statements: bool,
    pub supports_serializable_ssi: bool,
    pub supports_multi_tenant: bool,
}

impl Default for AdapterCapabilities {
    fn default() -> Self {
        Self {
            sql_profile: SQL_COMPATIBILITY_PROFILE.to_string(),
            vartaql_default: DEFAULT_VARTAQL_VERSION.to_string(),
            vartaql_legacy: LEGACY_VARTAQL_VERSION.to_string(),
            supports_prepared_statements: true,
            supports_serializable_ssi: true,
            supports_multi_tenant: true,
        }
    }
}

/// Audit context attached to adapter sessions and operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditContext {
    pub request_id: String,
    pub username: String,
    pub tenant_id: Option<String>,
    pub database: String,
}

/// Cooperative cancellation handle for in-flight adapter queries.
#[derive(Debug, Clone)]
pub struct CancelHandle {
    tx: watch::Sender<bool>,
    cancelled: Arc<AtomicBool>,
    token: varta_core::CancelToken,
}

impl CancelHandle {
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self {
            tx,
            cancelled: Arc::new(AtomicBool::new(false)),
            token: varta_core::CancelToken::new(),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.token.cancel();
        let _ = self.tx.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Returns the underlying [`varta_core::CancelToken`] propagated into query execution.
    pub fn token(&self) -> &varta_core::CancelToken {
        &self.token
    }

    fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }
}

impl Default for CancelHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// Prepared statement metadata stored per session.
#[derive(Debug, Clone)]
pub struct PreparedStatement {
    pub name: String,
    pub text: String,
    pub language: QueryLanguage,
    pub language_version: Option<String>,
}

/// Metadata and cooperative termination options for opening an [`AdapterSession`].
#[derive(Clone)]
pub struct AdapterSessionOptions {
    pub protocol: SessionProtocol,
    pub auth_method: String,
    pub peer_addr_redacted: Option<String>,
    pub application_name: Option<String>,
    pub tls_active: bool,
    pub terminate_hook: Option<Arc<dyn SessionTerminationHook>>,
}

impl std::fmt::Debug for AdapterSessionOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdapterSessionOptions")
            .field("protocol", &self.protocol)
            .field("auth_method", &self.auth_method)
            .field("peer_addr_redacted", &self.peer_addr_redacted)
            .field("application_name", &self.application_name)
            .field("tls_active", &self.tls_active)
            .field("has_terminate_hook", &self.terminate_hook.is_some())
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}

impl Default for AdapterSessionOptions {
    fn default() -> Self {
        Self {
            protocol: SessionProtocol::Bridge,
            auth_method: "password".to_string(),
            peer_addr_redacted: None,
            application_name: None,
            tls_active: false,
            terminate_hook: None,
        }
    }
}

/// Experimental engine adapter wrapping [`varta_core::Engine`].
///
/// Enforces native authentication, tenant/database selection, session budgets,
/// unified [`SessionRegistry`] lifecycle tracking (`ADR-0038`), shared
/// [`ActiveQueryRegistry`] binding, and delegates all query and transaction execution
/// to `varta-core`.
#[derive(Debug, Clone)]
pub struct ExperimentalEngineAdapter {
    primary_engine: Engine,
    databases: Arc<Mutex<BTreeMap<String, Engine>>>,
    budgets: AdapterBudgets,
    active_sessions: Arc<AtomicUsize>,
    active_queries: Arc<ActiveQueryRegistry>,
    session_registry: Arc<SessionRegistry>,
}

impl ExperimentalEngineAdapter {
    /// Wraps an already-opened [`Engine`] instance without reopening or re-locking its data directory.
    pub fn from_engine(engine: Engine, budgets: AdapterBudgets) -> Self {
        let active_queries = Arc::new(ActiveQueryRegistry::default());
        let cap = budgets.max_sessions.max(1);
        let session_registry = Arc::new(SessionRegistry::with_active_query_registry(
            SessionRegistryConfig {
                max_total_sessions: cap,
                max_sessions_per_tenant: cap,
                max_sessions_per_protocol: cap,
                ..SessionRegistryConfig::default()
            },
            Arc::clone(&active_queries),
        ));
        Self::from_engine_with_registries(engine, budgets, active_queries, session_registry)
    }

    /// Wraps an already-opened [`Engine`] sharing caller-supplied [`ActiveQueryRegistry`] and
    /// [`SessionRegistry`] instances across multiple protocol listeners (e.g., HTTP + PGWire).
    pub fn from_engine_with_registries(
        engine: Engine,
        budgets: AdapterBudgets,
        active_queries: Arc<ActiveQueryRegistry>,
        session_registry: Arc<SessionRegistry>,
    ) -> Self {
        let mut dbs = BTreeMap::new();
        dbs.insert("default".to_string(), engine.clone());
        Self {
            primary_engine: engine,
            databases: Arc::new(Mutex::new(dbs)),
            budgets,
            active_sessions: Arc::new(AtomicUsize::new(0)),
            active_queries,
            session_registry,
        }
    }

    /// Opens an [`Engine`] with the provided [`EngineConfig`] and [`AdapterBudgets`].
    pub async fn open(config: EngineConfig, budgets: AdapterBudgets) -> Result<Self, AdapterError> {
        let engine = Engine::open(config).await?;
        Ok(Self::from_engine(engine, budgets))
    }

    /// Opens an in-memory engine with default configuration (for isolated tests).
    pub async fn open_in_memory() -> Result<Self, AdapterError> {
        Self::open(EngineConfig::default(), AdapterBudgets::default()).await
    }

    /// Opens a disk-backed encrypted engine at `data_dir`.
    pub async fn open_on_disk(
        data_dir: PathBuf,
        encryption_key: EncryptionKey,
    ) -> Result<Self, AdapterError> {
        let cfg = EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir,
                disk_config: DiskConfig {
                    encryption_key: Some(encryption_key),
                    ..DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        };
        Self::open(cfg, AdapterBudgets::default()).await
    }

    /// Returns the underlying primary [`Engine`] reference.
    pub fn engine(&self) -> &Engine {
        &self.primary_engine
    }

    /// Returns the shared [`ActiveQueryRegistry`] bound to this adapter.
    pub fn active_queries(&self) -> &Arc<ActiveQueryRegistry> {
        &self.active_queries
    }

    /// Returns the shared [`SessionRegistry`] bound to this adapter (`ADR-0038`).
    pub fn session_registry(&self) -> &Arc<SessionRegistry> {
        &self.session_registry
    }

    /// Returns the configured [`AdapterBudgets`].
    pub fn budgets(&self) -> AdapterBudgets {
        self.budgets
    }

    /// Returns negotiated engine capabilities.
    pub fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities::default()
    }

    /// Validates a requested `(QueryLanguage, Option<&str>)` pair via `varta-core`.
    pub fn negotiate_language(
        &self,
        language: QueryLanguage,
        version: Option<&str>,
    ) -> Result<(), AdapterError> {
        resolve_language_version(language, version)?;
        Ok(())
    }

    /// One-time owner bootstrap on the primary engine.
    pub fn bootstrap_owner(
        &self,
        username: impl Into<String>,
        password: &SecretString,
    ) -> Result<Principal, AdapterError> {
        Ok(self.primary_engine.bootstrap_owner(username, password)?)
    }

    /// Registers a tenant quota on the primary engine.
    pub fn register_tenant(&self, tenant_id: &str, quota: TenantQuota) -> Result<(), AdapterError> {
        Ok(self.primary_engine.register_tenant(tenant_id, quota)?)
    }

    /// Assigns a user's tenant ID and roles on the primary engine.
    pub fn assign_user_tenant_and_roles(
        &self,
        username: &str,
        tenant_id: &str,
        roles: BTreeSet<String>,
    ) -> Result<(), AdapterError> {
        Ok(self
            .primary_engine
            .assign_user_tenant_and_roles(username, tenant_id, roles)?)
    }

    /// Authenticates credentials and opens an [`AdapterSession`] bound to `database`
    /// (`"default"` or a secondary database opened via `open_secondary_async`).
    pub async fn open_session(
        &self,
        creds: Credentials,
        database: Option<&str>,
        tenant_id: Option<String>,
    ) -> Result<AdapterSession, AdapterError> {
        self.open_session_with_options(creds, database, tenant_id, AdapterSessionOptions::default())
            .await
    }

    /// Authenticates credentials and opens an [`AdapterSession`] with explicit protocol metadata
    /// and cooperative termination hook registered in [`SessionRegistry`].
    pub async fn open_session_with_options(
        &self,
        creds: Credentials,
        database: Option<&str>,
        tenant_id: Option<String>,
        options: AdapterSessionOptions,
    ) -> Result<AdapterSession, AdapterError> {
        let cur = self.active_sessions.fetch_add(1, Ordering::SeqCst);
        if cur >= self.budgets.max_sessions {
            self.active_sessions.fetch_sub(1, Ordering::SeqCst);
            return Err(AdapterError::SessionLimitExceeded(
                self.budgets.max_sessions,
            ));
        }

        let db_name = database.unwrap_or("default").to_string();
        let engine = self.get_or_open_database(&db_name).await;
        let engine = match engine {
            Ok(e) => e,
            Err(err) => {
                self.active_sessions.fetch_sub(1, Ordering::SeqCst);
                return Err(err);
            }
        };

        let session = match engine.authenticate(creds).await {
            Ok(s) => s,
            Err(err) => {
                self.active_sessions.fetch_sub(1, Ordering::SeqCst);
                return Err(err.into());
            }
        };

        self.register_adapter_session(engine, session, db_name, tenant_id, options)
    }

    /// Authenticates an existing bearer [`AuthToken`] into an [`AdapterSession`].
    pub async fn open_session_with_token(
        &self,
        token: AuthToken,
        database: Option<&str>,
        tenant_id: Option<String>,
    ) -> Result<AdapterSession, AdapterError> {
        let opts = AdapterSessionOptions {
            auth_method: "bearer".to_string(),
            ..AdapterSessionOptions::default()
        };
        self.open_session_with_token_and_options(token, database, tenant_id, opts)
            .await
    }

    /// Authenticates an existing bearer [`AuthToken`] with explicit session registry metadata.
    pub async fn open_session_with_token_and_options(
        &self,
        token: AuthToken,
        database: Option<&str>,
        tenant_id: Option<String>,
        options: AdapterSessionOptions,
    ) -> Result<AdapterSession, AdapterError> {
        let cur = self.active_sessions.fetch_add(1, Ordering::SeqCst);
        if cur >= self.budgets.max_sessions {
            self.active_sessions.fetch_sub(1, Ordering::SeqCst);
            return Err(AdapterError::SessionLimitExceeded(
                self.budgets.max_sessions,
            ));
        }

        let db_name = database.unwrap_or("default").to_string();
        let engine = match self.get_or_open_database(&db_name).await {
            Ok(e) => e,
            Err(err) => {
                self.active_sessions.fetch_sub(1, Ordering::SeqCst);
                return Err(err);
            }
        };

        let session = match engine.authenticate_token(token) {
            Ok(s) => s,
            Err(err) => {
                self.active_sessions.fetch_sub(1, Ordering::SeqCst);
                return Err(err.into());
            }
        };

        self.register_adapter_session(engine, session, db_name, tenant_id, options)
    }

    fn register_adapter_session(
        &self,
        engine: Engine,
        session: Session,
        db_name: String,
        tenant_id: Option<String>,
        options: AdapterSessionOptions,
    ) -> Result<AdapterSession, AdapterError> {
        let effective_tenant = match tenant_id {
            Some(t) => t,
            None => engine
                .assigned_tenant(&session.principal().username)
                .ok()
                .flatten()
                .unwrap_or_else(|| db_name.clone()),
        };

        let mut reg = SessionRegistration::new(
            options.protocol,
            effective_tenant.clone(),
            db_name.clone(),
            session.principal().username.clone(),
        )
        .with_auth_method(options.auth_method)
        .with_tls_active(options.tls_active);
        if let Some(peer) = options.peer_addr_redacted {
            reg = reg.with_peer_addr_redacted(peer);
        }
        if let Some(app) = options.application_name {
            reg = reg.with_application_name(app);
        }
        if let Some(hook) = options.terminate_hook {
            reg = reg.with_terminate_hook(hook);
        }

        let (session_id, session_guard) = match self.session_registry.register(reg) {
            Ok(pair) => pair,
            Err(err) => {
                let _ = session.logout();
                self.active_sessions.fetch_sub(1, Ordering::SeqCst);
                return Err(err.into());
            }
        };

        Ok(AdapterSession {
            session_id: session_id.as_str().to_string(),
            typed_session_id: session_id,
            engine,
            session,
            database: db_name,
            tenant_id: Some(effective_tenant),
            budgets: self.budgets,
            active_txn: None,
            active_txn_isolation: None,
            active_txn_read_only: false,
            active_txn_has_query: false,
            default_isolation: None,
            default_read_only: false,
            tx_state: TxState::Idle,
            prepared: BTreeMap::new(),
            active_sessions: Arc::clone(&self.active_sessions),
            active_queries: Arc::clone(&self.active_queries),
            session_guard: Some(session_guard),
            closed: false,
        })
    }

    async fn get_or_open_database(&self, db_name: &str) -> Result<Engine, AdapterError> {
        if let Some(existing) = self
            .databases
            .lock()
            .map_err(|_| AdapterError::Engine {
                code: ErrorCode::Internal,
                sqlstate: "XX000",
                message: "database registry lock poisoned".to_string(),
            })?
            .get(db_name)
            .cloned()
        {
            return Ok(existing);
        }

        Engine::validate_database_name(db_name)?;
        let sec = self
            .primary_engine
            .open_secondary_async(db_name.to_string())
            .await?;
        let mut shut_down_late = false;
        let engine = {
            let mut guard = self.databases.lock().map_err(|_| AdapterError::Engine {
                code: ErrorCode::Internal,
                sqlstate: "XX000",
                message: "database registry lock poisoned".to_string(),
            })?;
            if self.primary_engine.metrics().shutting_down {
                shut_down_late = true;
                sec.clone()
            } else {
                guard
                    .entry(db_name.to_string())
                    .or_insert_with(|| sec)
                    .clone()
            }
        };
        if shut_down_late {
            engine.shutdown_and_wait().await;
            return Err(VartaError::storage_error("engine is shutting down").into());
        }
        Ok(engine)
    }

    /// Deterministically shuts down the primary engine and all opened secondary databases
    /// via `Engine::shutdown_and_wait().await`, draining the database registry without
    /// holding its mutex across `.await` so no detached blocking worker retains an
    /// `Arc<EngineInner>` holding a storage directory lock after `drop(self)`. Idempotent.
    pub async fn shutdown_and_wait(&self) {
        let _ = self.session_registry.drain_all();
        self.primary_engine.shutdown_and_wait().await;
        let dbs: Vec<Engine> = self
            .databases
            .lock()
            .map(|mut guard| {
                std::mem::take(&mut *guard)
                    .into_iter()
                    .filter_map(|(name, db)| (name != "default").then_some(db))
                    .collect()
            })
            .unwrap_or_default();
        for db in dbs {
            db.shutdown_and_wait().await;
        }
    }

    /// Returns the number of currently active adapter sessions.
    pub fn active_session_count(&self) -> usize {
        self.active_sessions.load(Ordering::SeqCst)
    }

    /// Returns audit chain entries from the primary engine.
    pub fn audit_chain_entries(&self) -> Result<Vec<ChainedAuditEntry>, AdapterError> {
        Ok(self.primary_engine.audit_chain_entries()?)
    }

    /// Verifies the cryptographic audit chain on the primary engine.
    pub fn verify_audit_chain(&self) -> Result<(), AdapterError> {
        Ok(self.primary_engine.verify_audit_chain()?)
    }
}

/// Authenticated adapter session backed by a real [`varta_core::Session`].
#[derive(Debug)]
pub struct AdapterSession {
    session_id: String,
    typed_session_id: SessionId,
    engine: Engine,
    session: Session,
    database: String,
    tenant_id: Option<String>,
    budgets: AdapterBudgets,
    active_txn: Option<TxnId>,
    active_txn_isolation: Option<IsolationLevel>,
    active_txn_read_only: bool,
    active_txn_has_query: bool,
    default_isolation: Option<IsolationLevel>,
    default_read_only: bool,
    tx_state: TxState,
    prepared: BTreeMap<String, PreparedStatement>,
    active_sessions: Arc<AtomicUsize>,
    active_queries: Arc<ActiveQueryRegistry>,
    session_guard: Option<SessionGuard>,
    closed: bool,
}

struct ActiveQueryBinding<'a> {
    session_guard: Option<&'a SessionGuard>,
    _active_query_guard: ActiveQueryGuard,
}

impl Drop for ActiveQueryBinding<'_> {
    fn drop(&mut self) {
        if let Some(sg) = self.session_guard {
            let _ = sg.set_active_query(None, None, None);
        }
    }
}

impl Drop for AdapterSession {
    fn drop(&mut self) {
        let _ = self.session_guard.take();
        if !self.closed {
            self.active_sessions.fetch_sub(1, Ordering::SeqCst);
            self.closed = true;
        }
    }
}

impl AdapterSession {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Returns the opaque generation-fenced [`SessionId`] registered in [`SessionRegistry`].
    pub fn typed_session_id(&self) -> &SessionId {
        &self.typed_session_id
    }

    /// Returns `true` if cooperative session termination has been requested.
    pub fn is_terminated(&self) -> bool {
        self.session_guard
            .as_ref()
            .is_some_and(SessionGuard::is_terminated)
    }

    /// Returns the recorded [`TerminationReason`] when session termination was requested.
    pub fn termination_reason(&self) -> Option<TerminationReason> {
        self.session_guard
            .as_ref()
            .and_then(SessionGuard::terminate_reason)
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_active_query<'a>(
        active_queries: &ActiveQueryRegistry,
        session_guard: Option<&'a SessionGuard>,
        database: &str,
        tenant_id: &str,
        username: &str,
        language: QueryLanguage,
        raw_query: &str,
        cancel_token: &varta_core::CancelToken,
    ) -> Result<ActiveQueryBinding<'a>, AdapterError> {
        if session_guard.is_some_and(SessionGuard::is_terminated) {
            return Err(AdapterError::Cancelled);
        }
        let lang_label = match language {
            QueryLanguage::VartaQl => "vartaql",
            QueryLanguage::Sql => "sql",
        };
        let (query_id, aq_guard) = active_queries.register(
            None,
            database,
            tenant_id,
            username,
            lang_label,
            cancel_token.clone(),
        )?;
        if let Some(sg) = session_guard {
            sg.set_active_query(Some(query_id), Some(raw_query), Some(cancel_token.clone()))?;
        }
        Ok(ActiveQueryBinding {
            session_guard,
            _active_query_guard: aq_guard,
        })
    }

    pub fn principal(&self) -> &Principal {
        self.session.principal()
    }

    pub fn current_database(&self) -> &str {
        &self.database
    }

    pub fn current_tenant(&self) -> Option<&str> {
        self.tenant_id.as_deref()
    }

    pub fn tx_state(&self) -> TxState {
        self.tx_state
    }

    pub fn audit_context(&self) -> AuditContext {
        AuditContext {
            request_id: Uuid::new_v4().to_string(),
            username: self.session.principal().username.clone(),
            tenant_id: self.tenant_id.clone(),
            database: self.database.clone(),
        }
    }

    /// Creates a user via the underlying authenticated `varta-core` session.
    pub fn create_user(
        &self,
        username: impl Into<String>,
        password: &SecretString,
        grants: BTreeMap<String, BTreeSet<Permission>>,
    ) -> Result<Principal, AdapterError> {
        Ok(self.session.create_user(username, password, grants)?)
    }

    /// Returns the isolation level of the currently active transaction, if any.
    pub fn active_txn_isolation(&self) -> Option<IsolationLevel> {
        self.active_txn_isolation
    }

    /// Returns whether the currently active transaction is read-only.
    pub fn active_txn_read_only(&self) -> bool {
        self.active_txn_read_only
    }

    /// Returns whether at least one data query has executed inside the active transaction.
    pub fn active_txn_has_query(&self) -> bool {
        self.active_txn_has_query
    }

    /// Returns the effective session default isolation level.
    pub fn default_isolation(&self) -> IsolationLevel {
        self.default_isolation
            .unwrap_or_else(|| self.engine.default_isolation())
    }

    /// Returns the effective isolation level (active transaction if open, else session default).
    pub fn effective_isolation(&self) -> IsolationLevel {
        self.active_txn_isolation
            .unwrap_or_else(|| self.default_isolation())
    }

    /// Sets (or resets when `None`) the session default isolation level.
    pub fn set_default_isolation(&mut self, isolation: Option<IsolationLevel>) {
        self.default_isolation = isolation;
    }

    /// Returns whether new transactions in this session default to read-only.
    pub fn default_read_only(&self) -> bool {
        self.default_read_only
    }

    /// Sets whether new transactions in this session default to read-only.
    pub fn set_default_read_only(&mut self, read_only: bool) {
        self.default_read_only = read_only;
    }

    /// Updates the read-only flag on the currently active transaction.
    pub fn set_active_txn_read_only(&mut self, read_only: bool) -> Result<(), AdapterError> {
        match self.tx_state {
            TxState::Idle => Err(AdapterError::NoActiveTransaction),
            TxState::Aborted => Err(AdapterError::TransactionAborted),
            TxState::InTransaction => {
                if self.active_txn.is_none() {
                    return Err(AdapterError::NoActiveTransaction);
                }
                if self.active_txn_has_query && self.active_txn_read_only != read_only {
                    return Err(AdapterError::Engine {
                        code: ErrorCode::InvalidQuery,
                        sqlstate: "25001",
                        message: "SET TRANSACTION READ ONLY/WRITE must be called before any query"
                            .to_string(),
                    });
                }
                self.active_txn_read_only = read_only;
                Ok(())
            }
        }
    }

    /// Sets the isolation level of the active transaction before its first query.
    pub fn set_active_txn_isolation(
        &mut self,
        isolation: IsolationLevel,
    ) -> Result<(), AdapterError> {
        match self.tx_state {
            TxState::Idle => Err(AdapterError::NoActiveTransaction),
            TxState::Aborted => Err(AdapterError::TransactionAborted),
            TxState::InTransaction => {
                if self.active_txn.is_none() {
                    return Err(AdapterError::NoActiveTransaction);
                }
                if self.active_txn_has_query {
                    return Err(AdapterError::Engine {
                        code: ErrorCode::InvalidQuery,
                        sqlstate: "25001",
                        message: "SET TRANSACTION ISOLATION LEVEL must be called before any query"
                            .to_string(),
                    });
                }
                if self.active_txn_isolation == Some(isolation) {
                    return Ok(());
                }
                if let Some(old_id) = self.active_txn.take() {
                    let _ = self.session.rollback_managed(old_id);
                }
                match self.session.begin_managed_with_isolation(isolation) {
                    Ok(new_id) => {
                        self.active_txn = Some(new_id);
                        self.active_txn_isolation = Some(isolation);
                        Ok(())
                    }
                    Err(err) => {
                        self.active_txn_isolation = None;
                        self.active_txn_read_only = false;
                        self.active_txn_has_query = false;
                        self.tx_state = TxState::Idle;
                        Err(err.into())
                    }
                }
            }
        }
    }

    /// Begins an explicit transaction managed by `varta-core`.
    pub fn begin(&mut self, isolation: Option<IsolationLevel>) -> Result<TxnId, AdapterError> {
        self.begin_with_options(isolation, None)
    }

    /// Begins an explicit transaction with explicit optional isolation and read-only overrides.
    pub fn begin_with_options(
        &mut self,
        isolation: Option<IsolationLevel>,
        read_only: Option<bool>,
    ) -> Result<TxnId, AdapterError> {
        if self.active_txn.is_some() || self.tx_state != TxState::Idle {
            return Err(AdapterError::TransactionAlreadyActive);
        }
        let eff_iso = isolation.unwrap_or_else(|| self.default_isolation());
        let eff_ro = read_only.unwrap_or(self.default_read_only);
        let txn_id = self.session.begin_managed_with_isolation(eff_iso)?;
        self.active_txn = Some(txn_id);
        self.active_txn_isolation = Some(eff_iso);
        self.active_txn_read_only = eff_ro;
        self.active_txn_has_query = false;
        self.tx_state = TxState::InTransaction;
        if let Some(ref sg) = self.session_guard {
            let _ = sg.set_in_transaction(true);
        }
        Ok(txn_id)
    }

    /// Commits the active transaction (or rolls back if in `Aborted` state).
    pub async fn commit(&mut self) -> Result<u64, AdapterError> {
        match self.tx_state {
            TxState::Idle => Err(AdapterError::NoActiveTransaction),
            TxState::Aborted => {
                if let Some(txn_id) = self.active_txn.take() {
                    let _ = self.session.rollback_managed(txn_id);
                }
                self.active_txn_isolation = None;
                self.active_txn_read_only = false;
                self.active_txn_has_query = false;
                self.tx_state = TxState::Idle;
                if let Some(ref sg) = self.session_guard {
                    let _ = sg.set_in_transaction(false);
                }
                Ok(0)
            }
            TxState::InTransaction => {
                let txn_id = self
                    .active_txn
                    .take()
                    .ok_or(AdapterError::NoActiveTransaction)?;
                self.active_txn_isolation = None;
                self.active_txn_read_only = false;
                self.active_txn_has_query = false;
                // `commit_managed` always removes and finishes the managed transaction on both
                // `Ok` and `Err` (e.g. SQLSTATE 40001), so the session must return to `Idle`.
                let res = self.session.commit_managed(txn_id).await;
                self.tx_state = TxState::Idle;
                if let Some(ref sg) = self.session_guard {
                    let _ = sg.set_in_transaction(false);
                }
                let seq = res?;
                Ok(seq)
            }
        }
    }

    /// Rolls back the active transaction.
    pub fn rollback(&mut self) -> Result<(), AdapterError> {
        let txn_id = self
            .active_txn
            .take()
            .ok_or(AdapterError::NoActiveTransaction)?;
        self.active_txn_isolation = None;
        self.active_txn_read_only = false;
        self.active_txn_has_query = false;
        let res = self.session.rollback_managed(txn_id);
        self.tx_state = TxState::Idle;
        if let Some(ref sg) = self.session_guard {
            let _ = sg.set_in_transaction(false);
        }
        Ok(res?)
    }

    /// Registers a prepared statement within the session's budget.
    pub fn prepare(
        &mut self,
        name: impl Into<String>,
        text: impl Into<String>,
        language: QueryLanguage,
        language_version: Option<String>,
    ) -> Result<(), AdapterError> {
        resolve_language_version(language, language_version.as_deref())?;
        let name = name.into();
        if !self.prepared.contains_key(&name)
            && self.prepared.len() >= self.budgets.max_prepared_stmts
        {
            return Err(AdapterError::BudgetExceeded(format!(
                "max_prepared_stmts ({}) exceeded",
                self.budgets.max_prepared_stmts
            )));
        }
        self.prepared.insert(
            name.clone(),
            PreparedStatement {
                name,
                text: text.into(),
                language,
                language_version,
            },
        );
        Ok(())
    }

    pub fn deallocate_prepared(&mut self, name: &str) -> bool {
        self.prepared.remove(name).is_some()
    }

    /// Executes a previously prepared statement with bound parameters.
    pub async fn execute_prepared(
        &mut self,
        name: &str,
        params: Params,
        cancel: Option<&CancelHandle>,
    ) -> Result<AdapterQueryResult, AdapterError> {
        let stmt = self
            .prepared
            .get(name)
            .cloned()
            .ok_or_else(|| AdapterError::UnknownPreparedStatement(name.to_string()))?;
        self.execute_with_cancel(
            &stmt.text,
            params,
            stmt.language,
            stmt.language_version.as_deref(),
            cancel,
        )
        .await
    }

    /// Executes a SQL statement with default budget and no external cancel handle.
    pub async fn execute_sql(
        &mut self,
        sql: &str,
        params: Params,
    ) -> Result<AdapterQueryResult, AdapterError> {
        self.execute_with_cancel(sql, params, QueryLanguage::Sql, None, None)
            .await
    }

    /// Executes a SQL statement under an explicit [`SqlDialect`].
    pub async fn execute_sql_with_dialect(
        &mut self,
        sql: &str,
        params: Params,
        sql_dialect: SqlDialect,
    ) -> Result<AdapterQueryResult, AdapterError> {
        if self.tx_state == TxState::Aborted {
            return Err(AdapterError::TransactionAborted);
        }
        if self.active_txn.is_some() {
            self.active_txn_has_query = true;
        }
        let cancel_token = varta_core::CancelToken::new();
        let tenant = self.tenant_id.as_deref().unwrap_or(&self.database);
        let raw_result = {
            let _query_binding = Self::bind_active_query(
                &self.active_queries,
                self.session_guard.as_ref(),
                &self.database,
                tenant,
                &self.session.principal().username,
                QueryLanguage::Sql,
                sql,
                &cancel_token,
            )?;
            let fut = async {
                match self.active_txn {
                    Some(txn_id) => {
                        self.session
                            .query_managed_with_sql_dialect_cancel(
                                txn_id,
                                sql,
                                params,
                                sql_dialect,
                                Some(&cancel_token),
                            )
                            .await
                    }
                    None => {
                        self.session
                            .query_with_sql_dialect_cancel(
                                sql,
                                params,
                                sql_dialect,
                                Some(&cancel_token),
                            )
                            .await
                    }
                }
            };
            tokio::select! {
                biased;
                _ = tokio::time::sleep(self.budgets.query_timeout) => {
                    cancel_token.cancel();
                    return Err(AdapterError::BudgetExceeded(format!(
                        "query timeout {:?} exceeded",
                        self.budgets.query_timeout
                    )));
                }
                res = fut => res,
            }
        };
        match raw_result {
            Ok(out) => self.normalize_output(out),
            Err(err) => {
                if self.active_txn.is_some() {
                    self.tx_state = TxState::Aborted;
                }
                Err(err.into())
            }
        }
    }

    /// Executes a SQL statement in autocommit mode outside any active managed transaction.
    ///
    /// Used for non-transactional operations (such as durable sequence allocation) that
    /// must persist even if an enclosing transaction subsequently rolls back.
    pub async fn execute_sql_non_transactional(
        &mut self,
        sql: &str,
        params: Params,
    ) -> Result<AdapterQueryResult, AdapterError> {
        if self.tx_state == TxState::Aborted {
            return Err(AdapterError::TransactionAborted);
        }
        let cancel_token = varta_core::CancelToken::new();
        let tenant = self.tenant_id.as_deref().unwrap_or(&self.database);
        let raw_result = {
            let _query_binding = Self::bind_active_query(
                &self.active_queries,
                self.session_guard.as_ref(),
                &self.database,
                tenant,
                &self.session.principal().username,
                QueryLanguage::Sql,
                sql,
                &cancel_token,
            )?;
            let fut = self.session.query_with_language_version_cancel(
                sql,
                params,
                QueryLanguage::Sql,
                None,
                Some(&cancel_token),
            );
            tokio::select! {
                biased;
                _ = tokio::time::sleep(self.budgets.query_timeout) => {
                    cancel_token.cancel();
                    return Err(AdapterError::BudgetExceeded(format!(
                        "query timeout {:?} exceeded",
                        self.budgets.query_timeout
                    )));
                }
                res = fut => res,
            }
        };
        self.normalize_output(raw_result?)
    }

    /// Executes a VartaQL statement with default budget and no external cancel handle.
    pub async fn execute_vql(
        &mut self,
        vql: &str,
        params: Params,
    ) -> Result<AdapterQueryResult, AdapterError> {
        self.execute_with_cancel(vql, params, QueryLanguage::VartaQl, None, None)
            .await
    }

    /// Executes a statement with explicit language, version, parameters, and cancellation.
    pub async fn execute_with_cancel(
        &mut self,
        input: &str,
        params: Params,
        language: QueryLanguage,
        language_version: Option<&str>,
        cancel: Option<&CancelHandle>,
    ) -> Result<AdapterQueryResult, AdapterError> {
        self.execute_with_dialect_and_cancel(
            input,
            params,
            language,
            language_version,
            SqlDialect::Native,
            cancel,
        )
        .await
    }

    /// Executes a statement with explicit [`SqlDialect`], parameters, and cooperative cancellation.
    pub async fn execute_with_dialect_and_cancel(
        &mut self,
        input: &str,
        params: Params,
        language: QueryLanguage,
        language_version: Option<&str>,
        sql_dialect: SqlDialect,
        cancel: Option<&CancelHandle>,
    ) -> Result<AdapterQueryResult, AdapterError> {
        if self.tx_state == TxState::Aborted {
            return Err(AdapterError::TransactionAborted);
        }
        if let Some(c) = cancel {
            if c.is_cancelled() {
                return Err(AdapterError::Cancelled);
            }
        }
        if self.active_txn.is_some() {
            self.active_txn_has_query = true;
        }

        let cancel_token = cancel.map(|c| c.token().clone()).unwrap_or_default();
        let tenant = self.tenant_id.as_deref().unwrap_or(&self.database);
        let raw_result = {
            let _query_binding = Self::bind_active_query(
                &self.active_queries,
                self.session_guard.as_ref(),
                &self.database,
                tenant,
                &self.session.principal().username,
                language,
                input,
                &cancel_token,
            )?;
            let fut = async {
                if language == QueryLanguage::Sql && sql_dialect != SqlDialect::Native {
                    match self.active_txn {
                        Some(txn_id) => {
                            self.session
                                .query_managed_with_sql_dialect_cancel(
                                    txn_id,
                                    input,
                                    params,
                                    sql_dialect,
                                    Some(&cancel_token),
                                )
                                .await
                        }
                        None => {
                            self.session
                                .query_with_sql_dialect_cancel(
                                    input,
                                    params,
                                    sql_dialect,
                                    Some(&cancel_token),
                                )
                                .await
                        }
                    }
                } else {
                    match self.active_txn {
                        Some(txn_id) => {
                            self.session
                                .query_managed_with_language_version_cancel(
                                    txn_id,
                                    input,
                                    params,
                                    language,
                                    language_version,
                                    Some(&cancel_token),
                                )
                                .await
                        }
                        None => {
                            self.session
                                .query_with_language_version_cancel(
                                    input,
                                    params,
                                    language,
                                    language_version,
                                    Some(&cancel_token),
                                )
                                .await
                        }
                    }
                }
            };

            match cancel {
                Some(c) => {
                    let mut rx = c.subscribe();
                    tokio::select! {
                        biased;
                        _ = rx.changed() => {
                            cancel_token.cancel();
                            return Err(AdapterError::Cancelled);
                        }
                        _ = tokio::time::sleep(self.budgets.query_timeout) => {
                            cancel_token.cancel();
                            return Err(AdapterError::BudgetExceeded(format!(
                                "query timeout {:?} exceeded",
                                self.budgets.query_timeout
                            )));
                        }
                        res = fut => res,
                    }
                }
                None => {
                    tokio::select! {
                        biased;
                        _ = tokio::time::sleep(self.budgets.query_timeout) => {
                            cancel_token.cancel();
                            return Err(AdapterError::BudgetExceeded(format!(
                                "query timeout {:?} exceeded",
                                self.budgets.query_timeout
                            )));
                        }
                        res = fut => res,
                    }
                }
            }
        };

        let preferred_cols = if language == QueryLanguage::Sql {
            varta_core::sql_select_column_order(input, sql_dialect)
        } else {
            Vec::new()
        };
        match raw_result {
            Ok(out) => {
                let fallback_schema = if language == QueryLanguage::Sql
                    && matches!(&out, QueryOutput::Rows { total_rows: 0, .. })
                {
                    self.session
                        .sql_select_column_schema(input, sql_dialect)
                        .into_iter()
                        .map(|(name, ft, nullable)| ColumnMeta {
                            name,
                            data_type: adapter_type_from_field_type(ft),
                            nullable,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                self.normalize_output_with_order(out, &preferred_cols, &fallback_schema)
            }
            Err(err) => {
                if self.active_txn.is_some() {
                    self.tx_state = TxState::Aborted;
                }
                Err(err.into())
            }
        }
    }

    /// Executes a SQL statement with explicit [`SqlDialect`], parameters, and cancellation,
    /// returning positional rows that preserve duplicate `SELECT` output column names (`W64_03`).
    pub async fn execute_positional_with_dialect_and_cancel(
        &mut self,
        input: &str,
        params: Params,
        sql_dialect: SqlDialect,
        cancel: Option<&CancelHandle>,
    ) -> Result<AdapterPositionalResult, AdapterError> {
        if self.tx_state == TxState::Aborted {
            return Err(AdapterError::TransactionAborted);
        }
        if let Some(c) = cancel {
            if c.is_cancelled() {
                return Err(AdapterError::Cancelled);
            }
        }
        if self.active_txn.is_some() {
            self.active_txn_has_query = true;
        }

        let cancel_token = cancel.map(|c| c.token().clone()).unwrap_or_default();
        let tenant = self.tenant_id.as_deref().unwrap_or(&self.database);
        let raw_result = {
            let _query_binding = Self::bind_active_query(
                &self.active_queries,
                self.session_guard.as_ref(),
                &self.database,
                tenant,
                &self.session.principal().username,
                QueryLanguage::Sql,
                input,
                &cancel_token,
            )?;
            let fut = async {
                match self.active_txn {
                    Some(txn_id) => {
                        self.session
                            .query_managed_positional_with_sql_dialect_cancel(
                                txn_id,
                                input,
                                params,
                                sql_dialect,
                                Some(&cancel_token),
                            )
                            .await
                    }
                    None => {
                        self.session
                            .query_positional_with_sql_dialect_cancel(
                                input,
                                params,
                                sql_dialect,
                                Some(&cancel_token),
                            )
                            .await
                    }
                }
            };

            match cancel {
                Some(c) => {
                    let mut rx = c.subscribe();
                    tokio::select! {
                        biased;
                        _ = rx.changed() => {
                            cancel_token.cancel();
                            return Err(AdapterError::Cancelled);
                        }
                        _ = tokio::time::sleep(self.budgets.query_timeout) => {
                            cancel_token.cancel();
                            return Err(AdapterError::BudgetExceeded(format!(
                                "query timeout {:?} exceeded",
                                self.budgets.query_timeout
                            )));
                        }
                        res = fut => res,
                    }
                }
                None => {
                    tokio::select! {
                        biased;
                        _ = tokio::time::sleep(self.budgets.query_timeout) => {
                            cancel_token.cancel();
                            return Err(AdapterError::BudgetExceeded(format!(
                                "query timeout {:?} exceeded",
                                self.budgets.query_timeout
                            )));
                        }
                        res = fut => res,
                    }
                }
            }
        };

        let preferred_cols = varta_core::sql_select_column_order(input, sql_dialect);
        match raw_result {
            Ok((out, pos_opt)) => {
                let fallback_schema = if matches!(&out, QueryOutput::Rows { total_rows: 0, .. }) {
                    self.session
                        .sql_select_column_schema(input, sql_dialect)
                        .into_iter()
                        .map(|(name, ft, nullable)| ColumnMeta {
                            name,
                            data_type: adapter_type_from_field_type(ft),
                            nullable,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                if let (QueryOutput::Rows { total_rows, .. }, Some(pos)) = (&out, pos_opt) {
                    if *total_rows > self.budgets.max_rows {
                        return Err(AdapterError::BudgetExceeded(format!(
                            "result row count {total_rows} exceeds max_rows {}",
                            self.budgets.max_rows
                        )));
                    }
                    let columns = if pos.rows.is_empty() && !fallback_schema.is_empty() {
                        fallback_schema
                    } else {
                        infer_positional_columns(&pos.columns, &pos.rows)
                    };
                    return Ok(AdapterPositionalResult::Rows {
                        columns,
                        rows: pos.rows,
                        total_rows: *total_rows,
                    });
                }
                match self.normalize_output_with_order(out, &preferred_cols, &fallback_schema)? {
                    AdapterQueryResult::Rows {
                        columns,
                        rows,
                        total_rows,
                    } => {
                        let pos_rows = rows
                            .into_iter()
                            .map(|row| {
                                columns
                                    .iter()
                                    .map(|c| row.get(&c.name).cloned().unwrap_or(Value::Null))
                                    .collect()
                            })
                            .collect();
                        Ok(AdapterPositionalResult::Rows {
                            columns,
                            rows: pos_rows,
                            total_rows,
                        })
                    }
                    AdapterQueryResult::Mutated { affected } => {
                        Ok(AdapterPositionalResult::Mutated { affected })
                    }
                    AdapterQueryResult::Explain { plan } => {
                        Ok(AdapterPositionalResult::Explain { plan })
                    }
                }
            }
            Err(err) => {
                if self.active_txn.is_some() {
                    self.tx_state = TxState::Aborted;
                }
                Err(err.into())
            }
        }
    }

    fn normalize_output(&self, out: QueryOutput) -> Result<AdapterQueryResult, AdapterError> {
        self.normalize_output_with_order(out, &[], &[])
    }

    fn normalize_output_with_order(
        &self,
        out: QueryOutput,
        preferred_order: &[String],
        fallback_schema: &[ColumnMeta],
    ) -> Result<AdapterQueryResult, AdapterError> {
        match out {
            QueryOutput::Rows { chunks, total_rows } => {
                if total_rows > self.budgets.max_rows {
                    return Err(AdapterError::BudgetExceeded(format!(
                        "result row count {total_rows} exceeds max_rows {}",
                        self.budgets.max_rows
                    )));
                }
                let mut rows = Vec::with_capacity(total_rows);
                for chunk in chunks {
                    rows.extend(chunk);
                }
                let columns = if rows.is_empty() && !fallback_schema.is_empty() {
                    fallback_schema.to_vec()
                } else {
                    infer_columns_with_order(&rows, preferred_order)
                };
                Ok(AdapterQueryResult::Rows {
                    columns,
                    rows,
                    total_rows,
                })
            }
            QueryOutput::Mutated { affected } => Ok(AdapterQueryResult::Mutated { affected }),
            QueryOutput::Explain { plan } => Ok(AdapterQueryResult::Explain { plan }),
        }
    }

    /// Logs out the underlying `varta-core` session and releases its slot.
    pub fn logout(mut self) -> Result<(), AdapterError> {
        if let Some(txn_id) = self.active_txn.take() {
            let _ = self.session.rollback_managed(txn_id);
        }
        self.active_txn_isolation = None;
        self.active_txn_read_only = false;
        self.active_txn_has_query = false;
        self.tx_state = TxState::Idle;
        if let Some(sg) = self.session_guard.take() {
            sg.close(TerminationReason::SelfRequested);
        }
        if !self.closed {
            self.active_sessions.fetch_sub(1, Ordering::SeqCst);
            self.closed = true;
        }
        Ok(self.session.logout()?)
    }

    /// Creates a consistent, encrypted chunked backup snapshot (`VDBK` v2, `ADR-0029`)
    /// using this session's authenticated principal (`Permission::Backup` required).
    pub async fn backup(
        &self,
        dest_dir: impl AsRef<std::path::Path>,
        backup_key: Option<EncryptionKey>,
        allow_unencrypted: bool,
    ) -> Result<CommitSeq, AdapterError> {
        Ok(self
            .session
            .backup(dest_dir, backup_key, allow_unencrypted)
            .await?)
    }

    /// Creates a consistent, encrypted chunked backup snapshot (`VDBK` v2, `ADR-0029`)
    /// returning typed [`BackupOutcome`] with separate logical `commit_seq`, physical `wal_seq`,
    /// `frames_copied`, and `commit_seq_verified` (`Permission::Backup` required).
    pub async fn backup_outcome(
        &self,
        dest_dir: impl AsRef<std::path::Path>,
        backup_key: Option<EncryptionKey>,
        allow_unencrypted: bool,
    ) -> Result<BackupOutcome, AdapterError> {
        Ok(self
            .session
            .backup_outcome(dest_dir, backup_key, allow_unencrypted)
            .await?)
    }

    /// Forces an engine checkpoint using this session's authenticated principal
    /// (`Permission::Backup` required).
    pub async fn checkpoint(&self) -> Result<u64, AdapterError> {
        Ok(self.session.checkpoint().await?)
    }

    /// Forces an engine checkpoint returning typed [`CheckpointOutcome`] with atomically captured
    /// physical `wal_seq` and logical `commit_seq` (`Permission::Backup` required).
    pub async fn checkpoint_outcome(&self) -> Result<CheckpointOutcome, AdapterError> {
        Ok(self.session.checkpoint_outcome().await?)
    }

    /// Returns a point-in-time metrics snapshot for this session's engine.
    pub fn metrics(&self) -> EngineMetrics {
        self.engine.metrics()
    }

    /// Returns a reference to the underlying [`Engine`] for diagnostics.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }
}

fn adapter_type_from_field_type(ft: varta_types::FieldType) -> AdapterType {
    match ft {
        varta_types::FieldType::String => AdapterType::Text,
        varta_types::FieldType::Int => AdapterType::Int64,
        varta_types::FieldType::Float => AdapterType::Float64,
        varta_types::FieldType::Bool => AdapterType::Bool,
        varta_types::FieldType::Decimal => AdapterType::Decimal,
        varta_types::FieldType::Timestamp => AdapterType::Timestamp,
        varta_types::FieldType::Bytes => AdapterType::Bytes,
        varta_types::FieldType::Array
        | varta_types::FieldType::Object
        | varta_types::FieldType::JsonNull => AdapterType::Json,
        varta_types::FieldType::Null => AdapterType::Null,
    }
}

fn infer_columns_with_order(
    rows: &[BTreeMap<String, Value>],
    preferred_order: &[String],
) -> Vec<ColumnMeta> {
    let mut col_types: BTreeMap<String, (AdapterType, bool)> = BTreeMap::new();
    for row in rows {
        for (k, v) in row {
            let ty = AdapterType::from_value(v);
            let is_null = matches!(v, Value::Null);
            col_types
                .entry(k.clone())
                .and_modify(|(existing, nullable)| {
                    if *existing == AdapterType::Null && ty != AdapterType::Null {
                        *existing = ty;
                    }
                    if is_null {
                        *nullable = true;
                    }
                })
                .or_insert((ty, is_null));
        }
    }
    let mut out = Vec::with_capacity(col_types.len().max(preferred_order.len()));
    for name in preferred_order {
        if let Some((data_type, nullable)) = col_types.remove(name) {
            out.push(ColumnMeta {
                name: name.clone(),
                data_type,
                nullable,
            });
        } else if !rows.is_empty() {
            out.push(ColumnMeta {
                name: name.clone(),
                data_type: AdapterType::Null,
                nullable: true,
            });
        }
    }
    for (name, (data_type, nullable)) in col_types {
        out.push(ColumnMeta {
            name,
            data_type,
            nullable,
        });
    }
    out
}

fn infer_positional_columns(col_names: &[String], rows: &[Vec<Value>]) -> Vec<ColumnMeta> {
    let mut out = Vec::with_capacity(col_names.len());
    for (idx, name) in col_names.iter().enumerate() {
        let mut data_type = AdapterType::Null;
        let mut nullable = rows.is_empty();
        for row in rows {
            if let Some(v) = row.get(idx) {
                let ty = AdapterType::from_value(v);
                if data_type == AdapterType::Null && ty != AdapterType::Null {
                    data_type = ty;
                }
                if matches!(v, Value::Null) {
                    nullable = true;
                }
            } else {
                nullable = true;
            }
        }
        out.push(ColumnMeta {
            name: name.clone(),
            data_type,
            nullable,
        });
    }
    out
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    async fn setup_disk_adapter(
        dir: &std::path::Path,
    ) -> (ExperimentalEngineAdapter, AdapterSession) {
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            dir.to_path_buf(),
            EncryptionKey::from_bytes([0x42; 32]),
        )
        .await
        .expect("open disk adapter");
        let pass = SecretString::new("owner-wave3-pass".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");
        let sess = adapter
            .open_session(
                Credentials {
                    username: "owner".to_string(),
                    password: pass,
                },
                None,
                Some("tenant-a".to_string()),
            )
            .await
            .expect("session");
        (adapter, sess)
    }

    #[tokio::test]
    async fn contract_sql_vql_prepared_and_tx_lifecycle_on_disk() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (adapter, mut sess) = setup_disk_adapter(tmp.path()).await;

        assert_eq!(sess.current_database(), "default");
        assert_eq!(sess.current_tenant(), Some("tenant-a"));
        assert_eq!(sess.tx_state(), TxState::Idle);
        assert_eq!(adapter.active_session_count(), 1);

        // DDL + prepared statement + parameter binding
        sess.execute_sql(
            "CREATE TABLE accounts (_id TEXT PRIMARY KEY, owner_name TEXT NOT NULL, balance BIGINT);",
            Params::new(),
        )
        .await
        .expect("create table");

        sess.prepare(
            "ins_acct",
            "INSERT INTO accounts (_id, owner_name, balance) VALUES ($1, $2, $3);",
            QueryLanguage::Sql,
            None,
        )
        .expect("prepare");

        // Transaction commit
        sess.begin(Some(IsolationLevel::Serializable))
            .expect("begin");
        assert_eq!(sess.tx_state(), TxState::InTransaction);

        let mut p1 = Params::new();
        p1.insert("1".to_string(), Value::String("a1".to_string()));
        p1.insert("2".to_string(), Value::String("Budi".to_string()));
        p1.insert("3".to_string(), Value::Int(1000));
        sess.execute_prepared("ins_acct", p1, None)
            .await
            .expect("exec prepared");
        let seq = sess.commit().await.expect("commit");
        assert!(seq > 0);
        assert_eq!(sess.tx_state(), TxState::Idle);

        // Transaction rollback
        sess.begin(None).expect("begin rb");
        let mut p2 = Params::new();
        p2.insert("1".to_string(), Value::String("a2".to_string()));
        p2.insert("2".to_string(), Value::String("Citra".to_string()));
        p2.insert("3".to_string(), Value::Int(500));
        sess.execute_prepared("ins_acct", p2, None)
            .await
            .expect("exec rb");
        sess.rollback().expect("rollback");
        assert_eq!(sess.tx_state(), TxState::Idle);

        // Verify via VartaQL that only a1 exists
        let res = sess
            .execute_vql("accounts.select(_id, owner_name, balance)", Params::new())
            .await
            .expect("vql select");
        match res {
            AdapterQueryResult::Rows {
                columns,
                rows,
                total_rows,
            } => {
                assert_eq!(total_rows, 1);
                assert_eq!(rows[0].get("_id"), Some(&Value::String("a1".to_string())));
                assert!(columns
                    .iter()
                    .any(|c| c.name == "balance" && c.data_type == AdapterType::Int64));
            }
            _ => panic!("expected rows"),
        }

        // Audit chain is valid
        adapter.verify_audit_chain().expect("audit chain valid");
        sess.logout().expect("logout");
        assert_eq!(adapter.active_session_count(), 0);
    }

    #[tokio::test]
    async fn negative_auth_sqlstate_cancellation_and_budgets() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let budgets = AdapterBudgets {
            max_rows: 2,
            query_timeout: Duration::from_secs(5),
            max_prepared_stmts: 1,
            max_sessions: 2,
        };
        let adapter = ExperimentalEngineAdapter::open(
            EngineConfig {
                durability: DurabilityMode::Disk {
                    data_dir: tmp.path().to_path_buf(),
                    disk_config: DiskConfig {
                        encryption_key: Some(EncryptionKey::from_bytes([0x42; 32])),
                        ..DiskConfig::default()
                    },
                },
                ..EngineConfig::default()
            },
            budgets,
        )
        .await
        .expect("open");
        let pass = SecretString::new("owner-pass".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        // Bad password -> Unauthenticated (28000/28P01)
        let bad_auth = adapter
            .open_session(
                Credentials {
                    username: "owner".to_string(),
                    password: SecretString::new("wrong".to_string()),
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(bad_auth.error_code(), ErrorCode::Unauthenticated);

        let mut sess = adapter
            .open_session(
                Credentials {
                    username: "owner".to_string(),
                    password: pass,
                },
                None,
                None,
            )
            .await
            .expect("session");

        // Unsupported language version fails closed
        let ver_err = adapter
            .negotiate_language(QueryLanguage::VartaQl, Some("99.0"))
            .unwrap_err();
        assert_eq!(ver_err.error_code(), ErrorCode::UnsupportedVersion);

        // Prepared statement budget
        sess.prepare("s1", "SELECT 1;", QueryLanguage::Sql, None)
            .expect("p1");
        let prep_err = sess
            .prepare("s2", "SELECT 1;", QueryLanguage::Sql, None)
            .unwrap_err();
        assert_eq!(prep_err.sqlstate(), "57014");

        // Pre-cancelled query
        let cancel = CancelHandle::new();
        assert!(cancel.token().check().is_ok());
        cancel.cancel();
        assert!(cancel.token().check().is_err());
        let cancel_err = sess
            .execute_with_cancel(
                "SELECT 1;",
                Params::new(),
                QueryLanguage::Sql,
                None,
                Some(&cancel),
            )
            .await
            .unwrap_err();
        assert_eq!(cancel_err.error_code(), ErrorCode::Cancelled);
        assert_eq!(cancel_err.sqlstate(), "57014");

        // Aborted tx rejects further commands until commit/rollback
        sess.execute_sql("CREATE TABLE items (_id TEXT PRIMARY KEY);", Params::new())
            .await
            .expect("create");
        sess.begin(None).expect("begin");
        let tx_err = sess
            .execute_sql("SELECT missing_col FROM items;", Params::new())
            .await
            .unwrap_err();
        assert_eq!(tx_err.error_code(), ErrorCode::UnknownField);
        assert_eq!(sess.tx_state(), TxState::Aborted);

        let aborted_err = sess
            .execute_sql("SELECT 1;", Params::new())
            .await
            .unwrap_err();
        assert_eq!(aborted_err.sqlstate(), "25P02");
        sess.commit().await.expect("commit clears aborted tx");
        assert_eq!(sess.tx_state(), TxState::Idle);

        // Row budget exceeded
        for i in 0..3 {
            sess.execute_sql(
                &format!("INSERT INTO items (_id) VALUES ('i{i}');"),
                Params::new(),
            )
            .await
            .expect("ins");
        }
        let row_budget_err = sess
            .execute_sql("SELECT _id FROM items;", Params::new())
            .await
            .unwrap_err();
        assert_eq!(row_budget_err.sqlstate(), "57014");
    }

    #[tokio::test]
    async fn shutdown_and_wait_drains_aborted_blocking_query_and_secondary_locks() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let key = EncryptionKey::from_bytes([0x66; 32]);
        let pass = SecretString::new("owner-shutdown-pass".to_string());
        let creds = Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        };

        let adapter =
            ExperimentalEngineAdapter::open_on_disk(tmp.path().to_path_buf(), key.clone())
                .await
                .expect("open primary");
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");

        let mut primary_sess = adapter
            .open_session(creds.clone(), None, None)
            .await
            .expect("primary session");
        let mut sec_sess = adapter
            .open_session(creds.clone(), Some("sec_db"), None)
            .await
            .expect("secondary session");

        primary_sess
            .execute_sql(
                "CREATE TABLE seq_t (_id TEXT PRIMARY KEY, val BIGINT);",
                Params::new(),
            )
            .await
            .expect("create primary table");
        sec_sess
            .execute_sql(
                "CREATE TABLE sec_t (_id TEXT PRIMARY KEY, val BIGINT);",
                Params::new(),
            )
            .await
            .expect("create secondary table");
        drop(sec_sess);

        // Abort an in-flight blocking write on the primary session, then immediately
        // call shutdown_and_wait() + drop(adapter) + reopen with zero sleep.
        let handle = tokio::spawn(async move {
            for i in 0..50 {
                let _ = primary_sess
                    .execute_sql(
                        &format!("INSERT INTO seq_t (_id, val) VALUES ('k{i}', {i});"),
                        Params::new(),
                    )
                    .await;
            }
        });
        tokio::task::yield_now().await;
        handle.abort();
        let _ = handle.await;

        adapter.shutdown_and_wait().await;
        // Post-shutdown session opening must fail closed, and double shutdown is idempotent.
        let err = adapter
            .open_session(creds.clone(), None, None)
            .await
            .unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::StorageError);
        adapter.shutdown_and_wait().await;
        drop(adapter);

        // Immediate reopen of both primary and secondary DB dirs must succeed with zero sleep.
        let reopened =
            ExperimentalEngineAdapter::open_on_disk(tmp.path().to_path_buf(), key.clone())
                .await
                .expect("immediate primary reopen must succeed");
        reopened
            .bootstrap_owner("owner", &pass)
            .expect("re-bootstrap");
        let _sec_reopen = reopened
            .open_session(creds, Some("sec_db"), None)
            .await
            .expect("immediate secondary reopen must succeed");
        drop(_sec_reopen);
        reopened.shutdown_and_wait().await;
        drop(reopened);
    }

    #[tokio::test]
    async fn session_registry_adapter_lifecycle_capacity_redaction_and_drain() {
        let engine = Engine::open(EngineConfig::default()).await.expect("open");
        let owner_pw = SecretString::new("OwnerPass123!".to_string());
        engine.bootstrap_owner("owner", &owner_pw).expect("owner");
        engine
            .register_tenant("tenant_a", TenantQuota::default())
            .expect("ta");
        engine
            .register_tenant("tenant_b", TenantQuota::default())
            .expect("tb");
        let mut grants = BTreeMap::new();
        let mut rw = BTreeSet::new();
        rw.insert(Permission::Read);
        rw.insert(Permission::Write);
        rw.insert(Permission::Ddl);
        grants.insert("*".to_string(), rw);
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .expect("auth owner");
        owner
            .create_user(
                "alice".to_string(),
                &SecretString::new("AliceSecret99!".to_string()),
                grants.clone(),
            )
            .expect("alice");
        owner
            .create_user(
                "bob".to_string(),
                &SecretString::new("BobSecret99!".to_string()),
                grants,
            )
            .expect("bob");
        engine
            .assign_user_tenant_and_roles("alice", "tenant_a", BTreeSet::new())
            .expect("assign alice");
        engine
            .assign_user_tenant_and_roles("bob", "tenant_b", BTreeSet::new())
            .expect("assign bob");
        drop(owner);

        let aq = Arc::new(ActiveQueryRegistry::default());
        let sr = Arc::new(SessionRegistry::with_active_query_registry(
            SessionRegistryConfig {
                max_total_sessions: 2,
                max_sessions_per_tenant: 2,
                max_sessions_per_protocol: 2,
                max_preview_chars: 128,
            },
            Arc::clone(&aq),
        ));
        let adapter = ExperimentalEngineAdapter::from_engine_with_registries(
            engine,
            AdapterBudgets {
                max_sessions: 8,
                ..AdapterBudgets::default()
            },
            Arc::clone(&aq),
            Arc::clone(&sr),
        );

        let hook_fired = Arc::new(AtomicBool::new(false));
        let hook_fired_clone = Arc::clone(&hook_fired);
        let mut alice_sess = adapter
            .open_session_with_options(
                Credentials {
                    username: "alice".to_string(),
                    password: SecretString::new("AliceSecret99!".to_string()),
                },
                None,
                None,
                AdapterSessionOptions {
                    protocol: SessionProtocol::PgWire,
                    auth_method: "password".to_string(),
                    peer_addr_redacted: Some("127.0.0.1".to_string()),
                    application_name: Some("adapter-test\napp".to_string()),
                    tls_active: false,
                    terminate_hook: Some(Arc::new(move |_reason| {
                        hook_fired_clone.store(true, Ordering::SeqCst);
                    })),
                },
            )
            .await
            .expect("alice session");
        assert!(alice_sess.session_id().starts_with("sess_"));
        assert_eq!(alice_sess.current_tenant(), Some("tenant_a"));

        let bob_sess = adapter
            .open_session(
                Credentials {
                    username: "bob".to_string(),
                    password: SecretString::new("BobSecret99!".to_string()),
                },
                None,
                None,
            )
            .await
            .expect("bob session");
        assert_eq!(bob_sess.current_tenant(), Some("tenant_b"));
        assert_eq!(sr.len(), 2);
        assert_eq!(adapter.active_session_count(), 2);

        // Exceeding SessionRegistry cap fails closed with SQLSTATE 53300 and leaks nothing.
        let cap_err = adapter
            .open_session(
                Credentials {
                    username: "owner".to_string(),
                    password: owner_pw.clone(),
                },
                None,
                None,
            )
            .await
            .expect_err("capacity exceeded");
        assert_eq!(cap_err.error_code(), ErrorCode::ResourceLimit);
        assert_eq!(cap_err.sqlstate(), "53300");
        assert_eq!(sr.len(), 2);
        assert_eq!(adapter.active_session_count(), 2);

        // Admin in tenant_a sees only tenant_a; zero secrets in debug/json.
        let admin_a = varta_core::SessionCallerContext::new("tenant_a", "admin_a", true);
        let listed = sr.list_sessions(&admin_a).expect("list tenant_a");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].username, "alice");
        assert_eq!(listed[0].protocol, SessionProtocol::PgWire);
        assert_eq!(
            listed[0].application_name.as_deref(),
            Some("adapter-testapp")
        );
        let json = listed[0].to_json_value().to_string();
        assert!(!json.contains("AliceSecret99!"));

        // Cross-tenant admin cannot terminate alice's session (non-disclosing NotFound).
        let admin_b = varta_core::SessionCallerContext::new("tenant_b", "admin_b", true);
        let xerr = sr
            .terminate_session(
                &admin_b,
                alice_sess.typed_session_id(),
                TerminationReason::AdminRequested,
            )
            .expect_err("cross-tenant must fail");
        assert_eq!(xerr.code, ErrorCode::NotFound);
        assert!(!alice_sess.is_terminated());

        // Same-tenant admin terminates alice -> hook fires, subsequent query fails Cancelled.
        let outcome = sr
            .terminate_session(
                &admin_a,
                alice_sess.typed_session_id(),
                TerminationReason::AdminRequested,
            )
            .expect("terminate alice");
        assert!(matches!(
            outcome,
            TerminateSessionOutcome::TerminateRequested { .. }
        ));
        assert!(hook_fired.load(Ordering::SeqCst));
        assert!(alice_sess.is_terminated());
        assert_eq!(
            alice_sess.termination_reason(),
            Some(TerminationReason::AdminRequested)
        );
        let qerr = alice_sess
            .execute_sql("SELECT 1;", Params::new())
            .await
            .expect_err("terminated session must reject query");
        assert_eq!(qerr.error_code(), ErrorCode::Cancelled);

        // Dropping sessions cleans up SessionRegistry, ActiveQueryRegistry, and counter.
        drop(alice_sess);
        assert_eq!(sr.len(), 1);
        assert_eq!(adapter.active_session_count(), 1);
        assert!(aq.is_empty());

        // drain_all marks draining, terminates remaining session, and rejects new admissions.
        let drained = sr.drain_all();
        assert_eq!(drained, 1);
        assert!(bob_sess.is_terminated());
        assert_eq!(
            bob_sess.termination_reason(),
            Some(TerminationReason::ServerShutdown)
        );
        let drain_err = adapter
            .open_session(
                Credentials {
                    username: "owner".to_string(),
                    password: owner_pw,
                },
                None,
                None,
            )
            .await
            .expect_err("draining must reject");
        assert_eq!(drain_err.error_code(), ErrorCode::ResourceLimit);
        assert_eq!(drain_err.sqlstate(), "53300");

        drop(bob_sess);
        assert!(sr.is_empty());
        assert_eq!(adapter.active_session_count(), 0);
        assert!(aq.is_empty());
    }
}
