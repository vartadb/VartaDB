//! TLS-first HTTP JSON API server for VartaDB (/v1).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use hyper::body::Incoming;
use hyper::Request;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as HyperBuilder;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::TlsAcceptor;
use tracing::{error, warn};
use uuid::Uuid;
use varta_core::{
    parse_vql_contract_def, parse_vql_guarded_mutation, redact_query_preview, AdmissionPermit,
    CancelToken, CdcOp, ContractAccess, Engine, LivenessConfig, LivenessState, MemoryReservation,
    PressureLevel, RegisteredContractInfo, SessionCallerContext, SessionGuard, SessionId,
    SessionProtocol, SessionRegistration, SessionRegistry, SessionRegistryConfig, SessionState,
    SessionTerminationHook, TerminateSessionOutcome, TerminationReason, WorkloadClass,
    DEFAULT_MAX_PREVIEW_CHARS,
};
use varta_protocol::{
    decode_params, encode_row, AdminAuditResponse, AdminUserDto, AdminUsersResponse, AuditEntryDto,
    BackupRequest, BackupResponse, BeginTxnRequest, BeginTxnResponse, CapabilitiesResponse,
    CatalogCollectionDto, CatalogFieldDto, CatalogIndexDto, CatalogResponse, CdcEventDto,
    CdcResponse, CommitRequest, CommitResponse, ContractExecuteResponse, ContractInfoDto,
    ContractsListResponse, CreateDatabaseRequest, CreateUserRequest, DatabaseInfoDto,
    DatabasesListResponse, ErrorResponse, ExecuteContractRequest, ExecuteGuardedMutationRequest,
    ExecuteGuardedResponse, IdempotencyLookupResponse, LoginRequest, LoginResponse,
    OidcLoginRequest, PreviewDiffItemDto, PreviewGuardedMutationRequest, PreviewGuardedResponse,
    QueryLanguage, QueryRequest, QueryResponse, RegisterContractRequest,
    RegisterGuardedMutationRequest, RestoreRequest, RestoreResponse, SetCollectionGuardRequest,
    StatusResponse,
};
use varta_query::QueryOutput;
use varta_security::{AuthToken, Credentials, EncryptionKey, Permission, SecretString};
use varta_txn::TxnId;
use varta_types::{ErrorCode, Limits, Result, VartaError};

/// Configuration for the VartaDB `/v1` HTTP/TLS server.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub tls_cert_pem: Option<Vec<u8>>,
    pub tls_key_pem: Option<Vec<u8>>,
    /// Optional client CA PEM enabling strict mTLS client certificate verification (`M12-03`).
    pub tls_client_ca_pem: Option<Vec<u8>>,
    /// Explicit development-only opt-in for plaintext on loopback (`127.0.0.1` / `::1`).
    pub allow_insecure_loopback_plaintext: bool,
    pub max_body_bytes: usize,
    pub limits: Limits,
    /// Optional server-side root directory for isolated `/v1/admin/backup` & `/v1/admin/restore`.
    pub backup_root_dir: Option<PathBuf>,
    /// Optional shared [`varta_core::ActiveQueryRegistry`] for unified cross-protocol tracking.
    /// Must be paired with `shared_session_registry` bound to this exact instance.
    pub shared_query_registry: Option<Arc<varta_core::ActiveQueryRegistry>>,
    /// Optional shared [`SessionRegistry`] for unified cross-protocol session management.
    /// Must be paired with `shared_query_registry` bound to this exact instance.
    pub shared_session_registry: Option<Arc<SessionRegistry>>,
    /// Whether clean HTTP listener exit invokes `session_registry.drain_all()`.
    /// Defaults to `true` for standalone servers; set to `false` when coordinated with
    /// sibling listeners (e.g., PGWire) sharing the same [`SessionRegistry`]. Force-cancel
    /// and drain-deadline expiration still drain the registry immediately.
    pub drain_session_registry_on_exit: bool,
    /// Explicit opt-in enabling `sessions_management = "VERIFIED"` capability reporting and
    /// persistent HTTP login session tracking in [`SessionRegistry`]. Defaults to `false`
    /// (`"UNSUPPORTED"`) until live Studio Phase 6 E2E passes. Never bypasses any auth, RBAC,
    /// tenant scoping, CSRF, or session lifecycle check.
    pub experimental_sessions_management: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7443),
            tls_cert_pem: None,
            tls_key_pem: None,
            tls_client_ca_pem: None,
            allow_insecure_loopback_plaintext: false,
            max_body_bytes: 2 * 1024 * 1024, // 2 MiB
            limits: Limits::default(),
            backup_root_dir: None,
            shared_query_registry: None,
            shared_session_registry: None,
            drain_session_registry_on_exit: true,
            experimental_sessions_management: false,
        }
    }
}

struct InFlightHttpQuery {
    query_id: String,
    preview_redacted: String,
    cancel_token: CancelToken,
}

struct HttpLoginSession {
    session_id: SessionId,
    guard: Arc<SessionGuard>,
    in_flight: Vec<InFlightHttpQuery>,
}

/// Non-blocking termination bridge from `SessionRegistry` to HTTP Bearer token revocation
/// and any in-flight query cancellation tokens. Holds only a non-secret `token_handle` and a
/// `Weak` reference to the HTTP login table (zero secrets, zero reference cycles).
struct HttpLoginTerminateHook {
    token_handle: u64,
    engine: Engine,
    http_sessions: Weak<Mutex<HashMap<u64, HttpLoginSession>>>,
}

impl SessionTerminationHook for HttpLoginTerminateHook {
    fn on_terminate(&self, _reason: TerminationReason) {
        let req_id = Uuid::new_v4().to_string();
        let _ = self
            .engine
            .revoke_token_by_handle(self.token_handle, &req_id);
        let removed = self.http_sessions.upgrade().and_then(|map| {
            map.lock()
                .ok()
                .and_then(|mut g| g.remove(&self.token_handle))
        });
        if let Some(entry) = removed {
            for q in entry.in_flight {
                q.cancel_token.cancel();
            }
            // Drop `entry.guard` outside both locks; when idle this unregisters immediately.
            drop(entry.guard);
        }
    }
}

#[derive(Clone)]
struct AppState {
    engine: Engine,
    databases: Arc<RwLock<BTreeMap<String, Engine>>>,
    limits: Limits,
    backup_root_dir: Option<PathBuf>,
    active_queries: Arc<varta_core::ActiveQueryRegistry>,
    session_registry: Arc<SessionRegistry>,
    http_sessions: Arc<Mutex<HashMap<u64, HttpLoginSession>>>,
    experimental_sessions_management: bool,
    draining: Arc<AtomicBool>,
}

impl AppState {
    fn sessions_management_status(&self) -> &'static str {
        if self.experimental_sessions_management {
            "VERIFIED"
        } else {
            "UNSUPPORTED"
        }
    }

    fn resolve_database(
        &self,
        headers: &HeaderMap,
    ) -> std::result::Result<(String, Engine), ApiError> {
        let Some(raw) = headers
            .get("x-vartadb-database")
            .or_else(|| headers.get("x-varta-database"))
        else {
            return Ok(("default".to_string(), self.engine.clone()));
        };
        let db_name = raw
            .to_str()
            .map_err(|_| api_err(VartaError::invalid_query("invalid X-Varta-Database header")))?
            .trim();
        if db_name.is_empty() || db_name == "default" {
            return Ok(("default".to_string(), self.engine.clone()));
        }
        Engine::validate_database_name(db_name).map_err(api_err)?;
        let guard = self
            .databases
            .read()
            .map_err(|_| api_err(VartaError::internal("databases registry lock poisoned")))?;
        let db = guard.get(db_name).cloned().ok_or_else(|| {
            api_err(VartaError::not_found(format!(
                "database '{db_name}' not found"
            )))
        })?;
        Ok((db_name.to_string(), db))
    }
}

fn init_app_state(engine: Engine, limits: Limits, backup_root_dir: Option<PathBuf>) -> AppState {
    let mut map = BTreeMap::new();
    map.insert("default".to_string(), engine.clone());
    if let Some(root) = engine.data_dir() {
        let dbs_dir = root.join("databases");
        if let Ok(entries) = std::fs::read_dir(&dbs_dir) {
            for entry in entries.flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    if let Some(name) = entry.file_name().to_str() {
                        if name != "default" && Engine::validate_database_name(name).is_ok() {
                            match engine.open_secondary(name) {
                                Ok(sec) => {
                                    map.insert(name.to_string(), sec);
                                }
                                Err(err) => {
                                    warn!(database = %name, error = %err, "failed reopening secondary database directory");
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let active_queries = Arc::new(varta_core::ActiveQueryRegistry::default());
    let session_registry = Arc::new(SessionRegistry::with_active_query_registry(
        SessionRegistryConfig::default(),
        Arc::clone(&active_queries),
    ));
    AppState {
        engine,
        databases: Arc::new(RwLock::new(map)),
        limits,
        backup_root_dir,
        active_queries,
        session_registry,
        http_sessions: Arc::new(Mutex::new(HashMap::new())),
        experimental_sessions_management: false,
        draining: Arc::new(AtomicBool::new(false)),
    }
}

/// Builds the [`axum::Router`] for `/v1` endpoints.
pub fn build_router(engine: Engine, limits: Limits, max_body_bytes: usize) -> Router {
    build_router_with_backup_root(engine, limits, max_body_bytes, None)
}

/// Builds the [`axum::Router`] with an explicit optional backup root directory (`GAP-06`).
pub fn build_router_with_backup_root(
    engine: Engine,
    limits: Limits,
    max_body_bytes: usize,
    backup_root_dir: Option<PathBuf>,
) -> Router {
    let state = init_app_state(engine, limits, backup_root_dir);
    build_router_from_state(state, max_body_bytes)
}

/// Builds the [`axum::Router`] sharing caller-supplied [`varta_core::ActiveQueryRegistry`] and
/// [`SessionRegistry`] instances (e.g., for unified cross-protocol session management or bounded
/// capacity testing).
pub fn build_router_with_registries(
    engine: Engine,
    limits: Limits,
    max_body_bytes: usize,
    backup_root_dir: Option<PathBuf>,
    active_queries: Arc<varta_core::ActiveQueryRegistry>,
    session_registry: Arc<SessionRegistry>,
) -> Router {
    build_router_with_registries_and_sessions_mode(
        engine,
        limits,
        max_body_bytes,
        backup_root_dir,
        active_queries,
        session_registry,
        false,
    )
}

/// Same as [`build_router_with_registries`] with explicit opt-in for persistent HTTP login
/// session tracking and `sessions_management = "VERIFIED"` reporting.
pub fn build_router_with_registries_and_sessions_mode(
    engine: Engine,
    limits: Limits,
    max_body_bytes: usize,
    backup_root_dir: Option<PathBuf>,
    active_queries: Arc<varta_core::ActiveQueryRegistry>,
    session_registry: Arc<SessionRegistry>,
    experimental_sessions_management: bool,
) -> Router {
    let mut state = init_app_state(engine, limits, backup_root_dir);
    state.active_queries = active_queries;
    state.session_registry = session_registry;
    state.experimental_sessions_management = experimental_sessions_management;
    build_router_from_state(state, max_body_bytes)
}

fn build_router_from_state(state: AppState, max_body_bytes: usize) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/health/liveness", get(health_liveness))
        .route("/v1/ready", get(ready))
        .route("/v1/capabilities", get(capabilities_endpoint))
        .route("/v1/databases", get(databases_list).post(databases_create))
        .route("/v1/databases/{name}", delete(databases_delete))
        .route("/v1/catalog", get(catalog_endpoint))
        .route("/v1/metrics", get(prometheus_metrics))
        .route("/v1/auth/login", post(login))
        .route("/v1/auth/oidc", post(oidc_login))
        .route("/v1/auth/logout", post(logout))
        .route("/v1/query", post(query))
        .route("/v1/queries", get(list_active_queries))
        .route("/v1/query/{id}/cancel", post(cancel_query))
        .route("/v1/transactions", post(begin_txn))
        .route("/v1/transactions/{id}/query", post(txn_query))
        .route("/v1/transactions/{id}/commit", post(txn_commit))
        .route("/v1/transactions/{id}/rollback", post(txn_rollback))
        .route("/v1/idempotency/{request_id}", get(idempotency_lookup))
        .route("/v1/cdc", get(cdc_stream))
        .route(
            "/v1/admin/users",
            get(admin_list_users).post(admin_create_user),
        )
        .route(
            "/v1/admin/users/{username}/disable",
            post(admin_disable_user),
        )
        .route("/v1/admin/users/{username}/enable", post(admin_enable_user))
        .route(
            "/v1/admin/users/{username}/password",
            post(admin_rotate_user_password),
        )
        .route(
            "/v1/admin/users/{username}/grants",
            axum::routing::put(admin_update_user_grants),
        )
        .route("/v1/admin/audit", get(admin_audit))
        .route("/v1/admin/sessions", get(admin_list_sessions))
        .route(
            "/v1/admin/sessions/{id}/terminate",
            post(admin_terminate_session),
        )
        .route("/v1/admin/backup", post(admin_backup))
        .route("/v1/admin/restore", post(admin_restore))
        .route("/v1/admin/checkpoint", post(admin_checkpoint))
        .route(
            "/v1/contracts",
            get(contracts_list).post(contracts_register),
        )
        .route(
            "/v1/contracts/{name}/{version}/execute",
            post(contracts_execute),
        )
        .route("/v1/mutations/register", post(mutations_register))
        .route(
            "/v1/mutations/policy/{collection}",
            post(mutations_set_policy),
        )
        .route(
            "/v1/mutations/{name}/{version}/preview",
            post(mutations_preview),
        )
        .route(
            "/v1/mutations/previews/{preview_id}/approve",
            post(mutations_approve),
        )
        .route(
            "/v1/mutations/previews/{preview_id}/execute",
            post(mutations_execute),
        )
        .layer(DefaultBodyLimit::max(max_body_bytes))
        .with_state(state)
}

/// Summary reported after draining HTTP connections and shutting down engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerShutdownReport {
    pub drained_connections: usize,
    pub forced_connections: usize,
    pub drained_cleanly: bool,
    pub cancelled_queries: usize,
    pub engines_shutdown: usize,
}

/// Cloneable force-cancel trigger for repeated shutdown signals on the HTTP server.
#[derive(Debug, Clone)]
pub struct ServerForceCancel {
    force_tx: watch::Sender<bool>,
    active_queries: Arc<varta_core::ActiveQueryRegistry>,
    session_registry: Arc<SessionRegistry>,
}

impl ServerForceCancel {
    /// Cooperatively cancels active HTTP sessions/queries and signals transport tasks to abort.
    pub fn trigger(&self) -> usize {
        let drained = self.session_registry.drain_all();
        let cancelled = self.active_queries.cancel_all().max(drained);
        let _ = self.force_tx.send(true);
        cancelled
    }
}

/// Running server handle with bound address and bounded graceful shutdown controls.
#[derive(Debug)]
pub struct ServerHandle {
    pub local_addr: SocketAddr,
    draining: Arc<AtomicBool>,
    active_queries: Arc<varta_core::ActiveQueryRegistry>,
    session_registry: Arc<SessionRegistry>,
    shutdown_tx: watch::Sender<bool>,
    force_tx: watch::Sender<bool>,
    deadline_tx: watch::Sender<Option<tokio::time::Instant>>,
    accept_task: Option<JoinHandle<ServerShutdownReport>>,
    shutdown_registry: Arc<RwLock<BTreeMap<String, Engine>>>,
    primary_engine: Engine,
    engines_shut_down: bool,
}

impl ServerHandle {
    /// Immediately marks the server draining, stops accepting new connections, and initiates
    /// graceful close of idle keep-alive connections.
    pub fn begin_shutdown(&mut self) {
        self.draining.store(true, Ordering::Release);
        let _ = self.shutdown_tx.send(true);
    }

    /// Legacy non-blocking trigger: stops accepting new connections and begins draining.
    /// Call [`Self::shutdown_and_wait`] when a bounded, deterministic lock release is required.
    pub fn shutdown(&mut self) {
        self.begin_shutdown();
    }

    /// Returns a cloneable trigger to force-cancel active queries on repeated shutdown signals.
    pub fn force_cancel_trigger(&self) -> ServerForceCancel {
        ServerForceCancel {
            force_tx: self.force_tx.clone(),
            active_queries: Arc::clone(&self.active_queries),
            session_registry: Arc::clone(&self.session_registry),
        }
    }

    /// Returns a handle to the server's unified [`SessionRegistry`].
    pub fn session_registry(&self) -> &Arc<SessionRegistry> {
        &self.session_registry
    }

    /// Stops accepting new HTTP connections and drains in-flight connections up to
    /// `drain_timeout`, keeping the shared [`Engine`] alive (e.g., while PGWire drains in parallel).
    pub async fn drain_listeners_and_wait(
        &mut self,
        drain_timeout: Duration,
    ) -> ServerShutdownReport {
        self.draining.store(true, Ordering::Release);
        let deadline = tokio::time::Instant::now() + drain_timeout;
        let _ = self.deadline_tx.send(Some(deadline));
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.accept_task.take() {
            task.await.unwrap_or(ServerShutdownReport {
                drained_connections: 0,
                forced_connections: 0,
                drained_cleanly: false,
                cancelled_queries: 0,
                engines_shutdown: 0,
            })
        } else {
            ServerShutdownReport {
                drained_connections: 0,
                forced_connections: 0,
                drained_cleanly: true,
                cancelled_queries: 0,
                engines_shutdown: 0,
            }
        }
    }

    /// Deterministically shuts down all secondary databases and the primary engine via
    /// `shutdown_and_wait().await`, releasing storage directory locks. Idempotent.
    pub async fn shutdown_engines(&mut self) -> usize {
        if self.engines_shut_down {
            return 0;
        }
        self.engines_shut_down = true;
        let dbs: Vec<Engine> = self
            .shutdown_registry
            .read()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default();
        let count = dbs.len();
        for db in dbs {
            db.shutdown_and_wait().await;
        }
        self.primary_engine.shutdown_and_wait().await;
        count
    }

    /// Drains HTTP connections up to `drain_timeout` and then shuts down all engines.
    pub async fn shutdown_and_wait(&mut self, drain_timeout: Duration) -> ServerShutdownReport {
        let mut report = self.drain_listeners_and_wait(drain_timeout).await;
        report.engines_shutdown = self.shutdown_engines().await;
        report
    }
}

/// Starts the VartaDB server (enforcing TLS 1.3 by default, rejecting plaintext remote binds).
pub async fn start_server(engine: Engine, config: ServerConfig) -> Result<ServerHandle> {
    let tls_acceptor = match (&config.tls_cert_pem, &config.tls_key_pem) {
        (Some(cert_pem), Some(key_pem)) => Some(build_tls_acceptor(
            cert_pem,
            key_pem,
            config.tls_client_ca_pem.as_deref(),
        )?),
        (None, None) => {
            if !config.bind_addr.ip().is_loopback() {
                return Err(VartaError::forbidden(
                    "plaintext binding on non-loopback address is forbidden (SEC-01)",
                ));
            }
            if !config.allow_insecure_loopback_plaintext {
                return Err(VartaError::forbidden(
                    "TLS is required by default; configure TLS or opt-in to loopback plaintext",
                ));
            }
            warn!(
                addr = %config.bind_addr,
                "starting VartaDB in development-only loopback plaintext mode"
            );
            None
        }
        _ => {
            return Err(VartaError::invalid_query(
                "both tls_cert_pem and tls_key_pem must be provided together",
            ));
        }
    };

    if let (Some(backup_root), Some(data_dir)) =
        (config.backup_root_dir.as_deref(), engine.data_dir())
    {
        validate_backup_root_disjoint(backup_root, data_dir)?;
    }

    let shared_registries = match (
        config.shared_query_registry.clone(),
        config.shared_session_registry.clone(),
    ) {
        (None, None) => None,
        (Some(aq), Some(sr)) => {
            if !sr.shares_active_query_registry(&aq) {
                return Err(VartaError::invalid_query(
                    "shared_session_registry must be bound to the exact shared_query_registry instance",
                ));
            }
            Some((aq, sr))
        }
        _ => {
            return Err(VartaError::invalid_query(
                "shared_query_registry and shared_session_registry must be provided together",
            ));
        }
    };

    let listener = TcpListener::bind(config.bind_addr).await.map_err(|e| {
        VartaError::storage_error(format!("failed to bind {}: {e}", config.bind_addr))
    })?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| VartaError::storage_error(format!("failed to read local_addr: {e}")))?;

    let mut state = init_app_state(
        engine.clone(),
        config.limits,
        config.backup_root_dir.clone(),
    );
    state.experimental_sessions_management = config.experimental_sessions_management;
    if let Some((aq, sr)) = shared_registries {
        state.active_queries = aq;
        state.session_registry = sr;
    }
    let drain_sr_on_exit = config.drain_session_registry_on_exit;
    let shutdown_registry = Arc::clone(&state.databases);
    let draining = Arc::clone(&state.draining);
    let active_queries = Arc::clone(&state.active_queries);
    let active_queries_srv = Arc::clone(&active_queries);
    let session_registry = Arc::clone(&state.session_registry);
    let session_registry_srv = Arc::clone(&session_registry);
    let primary_engine_handle = engine.clone();
    let app = build_router_from_state(state, config.max_body_bytes);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let (force_tx, mut force_rx) = watch::channel(false);
    let (deadline_tx, mut deadline_rx) = watch::channel::<Option<tokio::time::Instant>>(None);

    let accept_task = tokio::spawn(async move {
        let mut conns: JoinSet<bool> = JoinSet::new();
        let mut drained_connections = 0usize;
        let mut forced_connections = 0usize;
        let mut drained_cleanly = true;

        loop {
            while let Some(res) = conns.try_join_next() {
                if res.unwrap_or(false) {
                    drained_connections += 1;
                } else {
                    forced_connections += 1;
                    drained_cleanly = false;
                }
            }
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    let (stream, _peer) = match accept_res {
                        Ok(s) => s,
                        Err(_) => continue,
                    };
                    let app_clone = app.clone();
                    let acceptor = tls_acceptor.clone();
                    let mut conn_shutdown_rx = shutdown_rx.clone();
                    let mut conn_force_rx = force_rx.clone();
                    conns.spawn(async move {
                        let service = hyper::service::service_fn(move |req: Request<Incoming>| {
                            let mut app = app_clone.clone();
                            async move {
                                tower_call(&mut app, req).await
                            }
                        });
                        match acceptor {
                            Some(tls) => {
                                let tls_stream = tokio::select! {
                                    res = tls.accept(stream) => match res {
                                        Ok(s) => s,
                                        Err(_) => return true,
                                    },
                                    _ = conn_force_rx.changed() => return false,
                                };
                                let builder = HyperBuilder::new(TokioExecutor::new());
                                let conn = builder.serve_connection(TokioIo::new(tls_stream), service);
                                tokio::pin!(conn);
                                tokio::select! {
                                    _ = &mut conn => true,
                                    _ = conn_shutdown_rx.changed() => {
                                        conn.as_mut().graceful_shutdown();
                                        tokio::select! {
                                            _ = &mut conn => true,
                                            _ = conn_force_rx.changed() => false,
                                        }
                                    }
                                    _ = conn_force_rx.changed() => false,
                                }
                            }
                            None => {
                                let builder = HyperBuilder::new(TokioExecutor::new());
                                let conn = builder.serve_connection(TokioIo::new(stream), service);
                                tokio::pin!(conn);
                                tokio::select! {
                                    _ = &mut conn => true,
                                    _ = conn_shutdown_rx.changed() => {
                                        conn.as_mut().graceful_shutdown();
                                        tokio::select! {
                                            _ = &mut conn => true,
                                            _ = conn_force_rx.changed() => false,
                                        }
                                    }
                                    _ = conn_force_rx.changed() => false,
                                }
                            }
                        }
                    });
                }
            }
        }

        // Stop accepting new HTTP connections immediately and release listening socket.
        drop(listener);

        let drain_deadline = (*deadline_rx.borrow_and_update())
            .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(10));
        let mut cancelled_queries = 0usize;

        loop {
            if conns.is_empty() {
                break;
            }
            if *force_rx.borrow() {
                drained_cleanly = false;
                let drained = session_registry_srv.drain_all();
                cancelled_queries = active_queries_srv.cancel_all().max(drained);
                forced_connections += conns.len();
                conns.abort_all();
                while conns.join_next().await.is_some() {}
                break;
            }
            let sleep_fut = tokio::time::sleep_until(drain_deadline);
            tokio::pin!(sleep_fut);
            tokio::select! {
                joined = conns.join_next() => {
                    match joined {
                        Some(Ok(true)) => drained_connections += 1,
                        Some(_) => {
                            forced_connections += 1;
                            drained_cleanly = false;
                        }
                        None => break,
                    }
                }
                _ = force_rx.changed() => {
                    if *force_rx.borrow() {
                        drained_cleanly = false;
                        let drained = session_registry_srv.drain_all();
                        cancelled_queries = active_queries_srv.cancel_all().max(drained);
                        forced_connections += conns.len();
                        conns.abort_all();
                        while conns.join_next().await.is_some() {}
                        break;
                    }
                }
                _ = &mut sleep_fut => {
                    drained_cleanly = false;
                    let drained = session_registry_srv.drain_all();
                    cancelled_queries = active_queries_srv.cancel_all().max(drained);
                    forced_connections += conns.len();
                    conns.abort_all();
                    while conns.join_next().await.is_some() {}
                    break;
                }
            }
        }

        if drain_sr_on_exit {
            let _ = session_registry_srv.drain_all();
        }

        ServerShutdownReport {
            drained_connections,
            forced_connections,
            drained_cleanly,
            cancelled_queries,
            engines_shutdown: 0,
        }
    });

    Ok(ServerHandle {
        local_addr,
        draining,
        active_queries,
        session_registry,
        shutdown_tx,
        force_tx,
        deadline_tx,
        accept_task: Some(accept_task),
        shutdown_registry,
        primary_engine: primary_engine_handle,
        engines_shut_down: false,
    })
}

async fn tower_call(
    app: &mut Router,
    req: Request<Incoming>,
) -> std::result::Result<Response, std::convert::Infallible> {
    use axum::body::Body;
    use std::future::poll_fn;
    use tower_service::Service;

    let req = req.map(Body::new);
    let ready = poll_fn(|cx| <Router as Service<Request<Body>>>::poll_ready(app, cx)).await;
    match ready {
        Ok(()) => <Router as Service<Request<Body>>>::call(app, req).await,
        Err(_) => Ok(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
    }
}

fn build_tls_acceptor(
    cert_pem: &[u8],
    key_pem: &[u8],
    client_ca_pem: Option<&[u8]>,
) -> Result<TlsAcceptor> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| VartaError::invalid_query(format!("invalid TLS certificate PEM: {e}")))?;
    if certs.is_empty() {
        return Err(VartaError::invalid_query(
            "no TLS certificates found in PEM",
        ));
    }

    let key = PrivateKeyDer::from_pem_slice(key_pem)
        .map_err(|e| VartaError::invalid_query(format!("invalid TLS private key PEM: {e}")))?;

    // Prefer TLS 1.3; allow TLS 1.2 (AEAD-only in rustls) for clients like macOS LibreSSL Python.
    let builder = rustls::ServerConfig::builder_with_protocol_versions(&[
        &rustls::version::TLS13,
        &rustls::version::TLS12,
    ]);
    let tls_cfg = match client_ca_pem {
        Some(ca_pem) => {
            let mut roots = rustls::RootCertStore::empty();
            let ca_certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(ca_pem)
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| {
                    VartaError::invalid_query(format!("invalid mTLS client CA PEM: {e}"))
                })?;
            for c in ca_certs {
                roots.add(c).map_err(|e| {
                    VartaError::invalid_query(format!("failed adding mTLS client CA: {e}"))
                })?;
            }
            let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(roots))
                .build()
                .map_err(|e| {
                    VartaError::invalid_query(format!("mTLS client verifier failed: {e}"))
                })?;
            builder
                .with_client_cert_verifier(verifier)
                .with_single_cert(certs, key)
                .map_err(|e| VartaError::invalid_query(format!("mTLS configuration failed: {e}")))?
        }
        None => builder
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|e| VartaError::invalid_query(format!("TLS configuration failed: {e}")))?,
    };

    Ok(TlsAcceptor::from(Arc::new(tls_cfg)))
}

struct ApiError {
    err: VartaError,
    request_id: String,
    status_override: Option<StatusCode>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status_override.unwrap_or(match self.err.code {
            ErrorCode::InvalidQuery
            | ErrorCode::TypeError
            | ErrorCode::UnknownField
            | ErrorCode::AmbiguousReference
            | ErrorCode::ConstraintViolation
            | ErrorCode::AssertionFailed
            | ErrorCode::ContractViolation
            | ErrorCode::NumericOverflow
            | ErrorCode::InvalidCursor => StatusCode::BAD_REQUEST,
            ErrorCode::Unauthenticated => StatusCode::UNAUTHORIZED,
            ErrorCode::Forbidden => StatusCode::FORBIDDEN,
            ErrorCode::NotFound => StatusCode::NOT_FOUND,
            ErrorCode::AlreadyExists | ErrorCode::Conflict | ErrorCode::SnapshotExpired => {
                StatusCode::CONFLICT
            }
            ErrorCode::DeadlineExceeded | ErrorCode::Cancelled => StatusCode::REQUEST_TIMEOUT,
            ErrorCode::ResourceLimit => StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::UnsupportedVersion | ErrorCode::UnsupportedFeature => {
                StatusCode::NOT_IMPLEMENTED
            }
            ErrorCode::StorageError
            | ErrorCode::Corruption
            | ErrorCode::UnknownCommit
            | ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        });

        let sqlstate = self.err.pg_sqlstate().to_string();
        let message = match self.err.code {
            ErrorCode::Internal | ErrorCode::StorageError | ErrorCode::Corruption => {
                error!(
                    request_id = %self.request_id,
                    code = ?self.err.code,
                    detail = %self.err.message,
                    "internal server error"
                );
                "internal error (see server logs with request_id)".to_string()
            }
            _ => self.err.message,
        };

        let body = Json(ErrorResponse {
            code: self.err.code,
            sqlstate: Some(sqlstate),
            message,
            request_id: self.request_id,
        });
        if status == StatusCode::TOO_MANY_REQUESTS {
            (status, [(axum::http::header::RETRY_AFTER, "1")], body).into_response()
        } else {
            (status, body).into_response()
        }
    }
}

fn api_draining() -> ApiError {
    ApiError {
        err: VartaError::new(ErrorCode::Cancelled, "server is shutting down"),
        request_id: Uuid::new_v4().to_string(),
        status_override: Some(StatusCode::SERVICE_UNAVAILABLE),
    }
}

fn api_err(err: VartaError) -> ApiError {
    ApiError {
        err,
        request_id: Uuid::new_v4().to_string(),
        status_override: None,
    }
}

struct CancelOnDrop {
    token: CancelToken,
    armed: bool,
}

impl CancelOnDrop {
    fn new(token: CancelToken) -> Self {
        Self { token, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.token.cancel();
        }
    }
}

fn resolve_workload_class(
    headers: &HeaderMap,
    session: &varta_core::Session,
    default: WorkloadClass,
) -> WorkloadClass {
    let Some(raw) = headers
        .get("x-varta-workload")
        .and_then(|v| v.to_str().ok())
    else {
        return default;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "admin" => {
            if session.principal().require(Permission::Admin, "*").is_ok() {
                WorkloadClass::Admin
            } else {
                default
            }
        }
        "batch" => WorkloadClass::Batch,
        "maintenance" => WorkloadClass::Maintenance,
        "interactive" => WorkloadClass::Interactive,
        _ => default,
    }
}

fn parse_timeout_ms(
    headers: &HeaderMap,
) -> std::result::Result<Option<std::time::Duration>, ApiError> {
    let Some(raw) = headers
        .get("x-varta-timeout-ms")
        .and_then(|v| v.to_str().ok())
    else {
        return Ok(None);
    };
    let ms = raw.trim().parse::<u64>().map_err(|_| {
        api_err(VartaError::invalid_query(
            "invalid X-Varta-Timeout-Ms header",
        ))
    })?;
    Ok(Some(std::time::Duration::from_millis(ms)))
}

fn estimate_query_memory_bytes(sql: &str, param_count: usize) -> u64 {
    ((sql.len() as u64).saturating_add((param_count as u64).saturating_mul(64))).max(1024)
}

async fn admit_and_reserve(
    engine: &Engine,
    class: WorkloadClass,
    mem_bytes: u64,
) -> std::result::Result<(AdmissionPermit, MemoryReservation), ApiError> {
    let permit = engine.governor().admit(class).await.map_err(api_err)?;
    let mem = engine
        .governor()
        .try_reserve_memory(mem_bytes)
        .map_err(api_err)?;
    Ok((permit, mem))
}

fn extract_bearer(headers: &HeaderMap) -> std::result::Result<AuthToken, ApiError> {
    let val = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| api_err(VartaError::unauthenticated("missing Authorization header")))?;
    let token = val
        .strip_prefix("Bearer ")
        .ok_or_else(|| api_err(VartaError::unauthenticated("expected Bearer token")))?;
    Ok(AuthToken::from_raw(token))
}

async fn health() -> Json<StatusResponse> {
    Json(StatusResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

fn liveness_state_str(state: LivenessState) -> &'static str {
    match state {
        LivenessState::HealthyIdle => "HealthyIdle",
        LivenessState::BusyProgressing => "BusyProgressing",
        LivenessState::MaintenancePause => "MaintenancePause",
        LivenessState::ProgressStalled => "ProgressStalled",
        LivenessState::MaintenanceStalled => "MaintenanceStalled",
    }
}

fn pressure_level_str(level: PressureLevel) -> &'static str {
    match level {
        PressureLevel::Normal => "Normal",
        PressureLevel::Elevated => "Elevated",
        PressureLevel::High => "High",
        PressureLevel::Critical => "Critical",
    }
}

#[derive(Debug, serde::Serialize)]
struct LivenessTelemetryDto {
    state: &'static str,
    now_epoch_ms: u64,
    last_commit_epoch_ms: u64,
    last_checkpoint_epoch_ms: u64,
    last_maintenance_heartbeat_ms: u64,
    active_txns: u64,
    pending_gate_waiters: u64,
    checkpoint_in_flight: bool,
    gate_wait_max_us: u64,
    gate_hold_max_us: u64,
    last_gate_hold_us: u64,
    maintenance_errors: u64,
}

#[derive(Debug, serde::Serialize)]
struct GovernorTelemetryDto {
    active_admissions: usize,
    total_admissions: u64,
    rejected_admissions: u64,
    memory_used_bytes: u64,
    memory_budget_bytes: u64,
    memory_peak_bytes: u64,
    memory_rejections: u64,
    pressure_level: &'static str,
    pressure_level_code: u8,
}

#[derive(Debug, serde::Serialize)]
struct HealthLivenessResponse {
    liveness: LivenessTelemetryDto,
    governor: GovernorTelemetryDto,
}

async fn health_liveness(State(state): State<AppState>) -> Json<HealthLivenessResponse> {
    let snap = state.engine.liveness_snapshot(LivenessConfig::default());
    let gm = state.engine.governor().metrics();
    Json(HealthLivenessResponse {
        liveness: LivenessTelemetryDto {
            state: liveness_state_str(snap.state),
            now_epoch_ms: snap.now_epoch_ms,
            last_commit_epoch_ms: snap.last_commit_epoch_ms,
            last_checkpoint_epoch_ms: snap.last_checkpoint_epoch_ms,
            last_maintenance_heartbeat_ms: snap.last_maintenance_heartbeat_ms,
            active_txns: snap.active_txns,
            pending_gate_waiters: snap.pending_gate_waiters,
            checkpoint_in_flight: snap.checkpoint_in_flight,
            gate_wait_max_us: snap.gate_wait_max_us,
            gate_hold_max_us: snap.gate_hold_max_us,
            last_gate_hold_us: snap.last_gate_hold_us,
            maintenance_errors: snap.maintenance_errors,
        },
        governor: GovernorTelemetryDto {
            active_admissions: gm.active_admissions,
            total_admissions: gm.total_admissions,
            rejected_admissions: gm.rejected_admissions,
            memory_used_bytes: gm.memory_used_bytes,
            memory_budget_bytes: gm.memory_budget_bytes,
            memory_peak_bytes: gm.memory_peak_bytes,
            memory_rejections: gm.memory_rejections,
            pressure_level: pressure_level_str(gm.pressure_level),
            pressure_level_code: gm.pressure_level as u8,
        },
    })
}

async fn capabilities_endpoint(State(state): State<AppState>) -> Json<CapabilitiesResponse> {
    Json(CapabilitiesResponse {
        api_version: "/v1".to_string(),
        engine_version: env!("CARGO_PKG_VERSION").to_string(),
        engine_commit: env!("VARTA_ENGINE_COMMIT").to_string(),
        languages: vec![QueryLanguage::VartaQl, QueryLanguage::Sql],
        catalog_discovery: true,
        metrics: true,
        cdc_stream: true,
        max_result_rows: 100_000,
        admin_users_list: true,
        admin_audit_read: true,
        admin_backup_restore: state.backup_root_dir.is_some(),
        query_contracts: true,
        guarded_mutations: true,
        drop_collection: true,
        multi_database: true,
        default_vartaql_version: varta_core::DEFAULT_VARTAQL_VERSION.to_string(),
        supported_vartaql_versions: vec![
            varta_core::DEFAULT_VARTAQL_VERSION.to_string(),
            varta_core::LEGACY_VARTAQL_VERSION.to_string(),
        ],
        sql_compatibility_profile: varta_core::SQL_COMPATIBILITY_PROFILE.to_string(),
        serializable_isolation: true,
        query_cancel: true,
        // Kept honestly UNSUPPORTED by default until live Studio Phase 6 E2E passes (ADR-0038).
        // Reports "VERIFIED" only when explicitly opted in via --experimental-sessions-management.
        sessions_management: state.sessions_management_status().to_string(),
    })
}

fn build_database_info(name: &str, db: &Engine) -> DatabaseInfoDto {
    let collection_count = db
        .catalog_snapshot()
        .map(|c| c.list_collections().len())
        .unwrap_or(0);
    let m = db.metrics();
    DatabaseInfoDto {
        name: name.to_string(),
        is_default: name == "default",
        collection_count,
        commit_seq: m.latest_commit_seq,
        ready: db.is_ready(),
    }
}

async fn databases_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<Json<DatabasesListResponse>, ApiError> {
    let token = extract_bearer(&headers)?;
    let _session = state.engine.authenticate_token(token).map_err(api_err)?;
    let snapshot: Vec<(String, Engine)> = {
        let guard = state
            .databases
            .read()
            .map_err(|_| api_err(VartaError::internal("databases registry lock poisoned")))?;
        guard.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    let databases = snapshot
        .into_iter()
        .map(|(name, db)| build_database_info(&name, &db))
        .collect();
    Ok(Json(DatabasesListResponse { databases }))
}

async fn databases_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateDatabaseRequest>,
) -> std::result::Result<(StatusCode, Json<DatabaseInfoDto>), ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let principal = session.principal();
    principal.require(Permission::Admin, "*").map_err(api_err)?;

    let db_name = req.name.trim().to_string();
    Engine::validate_database_name(&db_name).map_err(api_err)?;
    if db_name == "default" {
        return Err(api_err(VartaError::already_exists(
            "database 'default' already exists",
        )));
    }
    {
        let guard = state
            .databases
            .read()
            .map_err(|_| api_err(VartaError::internal("databases registry lock poisoned")))?;
        if guard.contains_key(&db_name) {
            return Err(api_err(VartaError::already_exists(format!(
                "database '{db_name}' already exists"
            ))));
        }
    }

    let sec = state
        .engine
        .open_secondary_async(db_name.clone())
        .await
        .map_err(api_err)?;
    {
        let mut guard = state
            .databases
            .write()
            .map_err(|_| api_err(VartaError::internal("databases registry lock poisoned")))?;
        if guard.contains_key(&db_name) {
            drop(guard);
            sec.shutdown();
            return Err(api_err(VartaError::already_exists(format!(
                "database '{db_name}' already exists"
            ))));
        }
        guard.insert(db_name.clone(), sec.clone());
    }
    state.engine.record_admin_audit(
        &principal.username,
        "create_database",
        Some(&db_name),
        "allow",
        &Uuid::new_v4().to_string(),
        "ok",
    );
    Ok((
        StatusCode::CREATED,
        Json(build_database_info(&db_name, &sec)),
    ))
}

async fn databases_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> std::result::Result<StatusCode, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let principal = session.principal();
    principal.require(Permission::Admin, "*").map_err(api_err)?;

    let db_name = name.trim().to_string();
    Engine::validate_database_name(&db_name).map_err(api_err)?;
    if db_name == "default" {
        return Err(api_err(VartaError::forbidden(
            "cannot delete primary 'default' database",
        )));
    }

    let removed = {
        let mut guard = state
            .databases
            .write()
            .map_err(|_| api_err(VartaError::internal("databases registry lock poisoned")))?;
        let Some(existing) = guard.get(&db_name) else {
            return Err(api_err(VartaError::not_found(format!(
                "database '{db_name}' not found"
            ))));
        };
        if existing.metrics().active_snapshots > 0 {
            return Err(api_err(VartaError::conflict(format!(
                "database '{db_name}' has active snapshots; retry when idle"
            ))));
        }
        guard.remove(&db_name)
    };

    if let Some(db) = removed {
        db.shutdown_and_wait().await;
    }
    if let Some(root) = state.engine.data_dir().cloned() {
        let db_dir = root.join("databases").join(&db_name);
        tokio::task::spawn_blocking(move || {
            if db_dir.exists() {
                std::fs::remove_dir_all(&db_dir).map_err(|e| {
                    VartaError::storage_error(format!(
                        "failed deleting database directory '{}': {e}",
                        db_dir.display()
                    ))
                })
            } else {
                Ok(())
            }
        })
        .await
        .map_err(|e| {
            api_err(VartaError::internal(format!(
                "delete_db task panicked: {e}"
            )))
        })?
        .map_err(api_err)?;
    }

    state.engine.record_admin_audit(
        &principal.username,
        "drop_database",
        Some(&db_name),
        "allow",
        &Uuid::new_v4().to_string(),
        "ok",
    );
    Ok(StatusCode::NO_CONTENT)
}

async fn catalog_endpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<Json<CatalogResponse>, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let principal = session.principal();
    let cat = db_engine.catalog_snapshot().map_err(api_err)?;

    let mut collections = Vec::new();
    for coll_name in cat.list_collections() {
        let coll = cat.get_collection(coll_name).map_err(api_err)?;
        let can_read = principal.has_permission(Permission::Admin, "*")
            || principal.has_permission(Permission::Read, &coll.name);
        if !can_read {
            continue;
        }
        let (strict, schema_version, fields) = match &coll.schema {
            Some(s) => (
                s.strict,
                Some(s.version),
                s.fields
                    .iter()
                    .map(|(fname, fdef)| CatalogFieldDto {
                        name: fname.clone(),
                        field_type: format!("{:?}", fdef.field_type),
                        required: fdef.required,
                        nullable: fdef.nullable,
                    })
                    .collect(),
            ),
            None => (false, None, Vec::new()),
        };
        let indexes = coll
            .indexes
            .iter()
            .map(|(iname, idef)| CatalogIndexDto {
                name: iname.clone(),
                fields: idef
                    .index_fields()
                    .into_iter()
                    .map(ToString::to_string)
                    .collect(),
                unique: idef.unique,
                online_ready: idef.online_ready,
            })
            .collect();
        collections.push(CatalogCollectionDto {
            name: coll.name.clone(),
            strict,
            schema_version,
            fields,
            indexes,
        });
    }

    Ok(Json(CatalogResponse {
        catalog_version: cat.version(),
        collections,
    }))
}

async fn prometheus_metrics(State(state): State<AppState>) -> Response {
    let m = state.engine.metrics();
    let gm = state.engine.governor().metrics();
    let ready_val = u8::from(state.engine.is_ready());
    let body = format!(
        "# HELP vartadb_active_snapshots Current active MVCC reader snapshots\n\
         # TYPE vartadb_active_snapshots gauge\n\
         vartadb_active_snapshots {}\n\
         # HELP vartadb_latest_commit_seq Latest committed sequence number\n\
         # TYPE vartadb_latest_commit_seq gauge\n\
         vartadb_latest_commit_seq {}\n\
         # HELP vartadb_latest_wal_seq Latest physical WAL frame sequence number\n\
         # TYPE vartadb_latest_wal_seq gauge\n\
         vartadb_latest_wal_seq {}\n\
         # HELP vartadb_write_disabled Whether engine is write-disabled (1=disabled)\n\
         # TYPE vartadb_write_disabled gauge\n\
         vartadb_write_disabled {}\n\
         # HELP vartadb_shutting_down Whether engine is shutting down (1=shutting_down)\n\
         # TYPE vartadb_shutting_down gauge\n\
         vartadb_shutting_down {}\n\
         # HELP vartadb_ready Engine readiness (1=ready)\n\
         # TYPE vartadb_ready gauge\n\
         vartadb_ready {}\n\
         # HELP vartadb_governor_active_admissions Current active governor admissions\n\
         # TYPE vartadb_governor_active_admissions gauge\n\
         vartadb_governor_active_admissions {}\n\
         # HELP vartadb_governor_total_admissions Total governor admissions\n\
         # TYPE vartadb_governor_total_admissions counter\n\
         vartadb_governor_total_admissions {}\n\
         # HELP vartadb_governor_rejected_admissions Total rejected governor admissions\n\
         # TYPE vartadb_governor_rejected_admissions counter\n\
         vartadb_governor_rejected_admissions {}\n\
         # HELP vartadb_governor_memory_used_bytes Current reserved governor memory bytes\n\
         # TYPE vartadb_governor_memory_used_bytes gauge\n\
         vartadb_governor_memory_used_bytes {}\n\
         # HELP vartadb_governor_memory_budget_bytes Configured governor memory budget bytes\n\
         # TYPE vartadb_governor_memory_budget_bytes gauge\n\
         vartadb_governor_memory_budget_bytes {}\n\
         # HELP vartadb_governor_memory_rejections Total rejected governor memory allocations\n\
         # TYPE vartadb_governor_memory_rejections counter\n\
         vartadb_governor_memory_rejections {}\n\
         # HELP vartadb_governor_pressure_level Current resource pressure level (0=Normal..3=Critical)\n\
         # TYPE vartadb_governor_pressure_level gauge\n\
         vartadb_governor_pressure_level {}\n",
        m.active_snapshots,
        m.latest_commit_seq,
        m.latest_wal_seq,
        u8::from(m.write_disabled),
        u8::from(m.shutting_down),
        ready_val,
        gm.active_admissions,
        gm.total_admissions,
        gm.rejected_admissions,
        gm.memory_used_bytes,
        gm.memory_budget_bytes,
        gm.memory_rejections,
        gm.pressure_level as u8,
    );
    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

async fn ready(State(state): State<AppState>) -> Response {
    if state.draining.load(Ordering::Acquire) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(StatusResponse {
                status: "draining".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            }),
        )
            .into_response();
    }
    if state.engine.is_ready() {
        (
            StatusCode::OK,
            Json(StatusResponse {
                status: "ready".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            }),
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(StatusResponse {
                status: "not_ready".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            }),
        )
            .into_response()
    }
}

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> std::result::Result<(HeaderMap, Json<LoginResponse>), ApiError> {
    if state.draining.load(Ordering::Acquire) || state.session_registry.is_draining() {
        return Err(api_draining());
    }
    let (db_name, db_engine) = if state.experimental_sessions_management {
        prune_expired_http_sessions(&state);
        state.resolve_database(&headers)?
    } else {
        ("default".to_string(), state.engine.clone())
    };
    let session = db_engine
        .authenticate(Credentials {
            username: req.username,
            password: SecretString::new(req.password),
        })
        .await
        .map_err(api_err)?;
    let mut resp_headers = HeaderMap::new();
    if state.experimental_sessions_management {
        let session_id = register_http_login_session(
            &state, &headers, &db_name, &db_engine, &session, "password",
        )?;
        if let Ok(val) = axum::http::HeaderValue::from_str(session_id.as_str()) {
            resp_headers.insert("x-varta-session-id", val);
        }
    }
    Ok((
        resp_headers,
        Json(LoginResponse {
            token: session.token().expose().to_string(),
            username: session.principal().username.clone(),
        }),
    ))
}

async fn oidc_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<OidcLoginRequest>,
) -> std::result::Result<(HeaderMap, Json<LoginResponse>), ApiError> {
    if state.draining.load(Ordering::Acquire) || state.session_registry.is_draining() {
        return Err(api_draining());
    }
    let (db_name, db_engine) = if state.experimental_sessions_management {
        prune_expired_http_sessions(&state);
        state.resolve_database(&headers)?
    } else {
        ("default".to_string(), state.engine.clone())
    };
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let session = db_engine
        .authenticate_oidc(&req.token, now_unix)
        .await
        .map_err(api_err)?;
    let mut resp_headers = HeaderMap::new();
    if state.experimental_sessions_management {
        let session_id =
            register_http_login_session(&state, &headers, &db_name, &db_engine, &session, "oidc")?;
        if let Ok(val) = axum::http::HeaderValue::from_str(session_id.as_str()) {
            resp_headers.insert("x-varta-session-id", val);
        }
    }
    Ok((
        resp_headers,
        Json(LoginResponse {
            token: session.token().expose().to_string(),
            username: session.principal().username.clone(),
        }),
    ))
}

async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<StatusCode, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let handle = session.token_handle().ok();
    session.logout().map_err(api_err)?;
    if let Some(token_handle) = handle {
        remove_http_login_session(&state, token_handle);
    }
    Ok(StatusCode::NO_CONTENT)
}

fn prune_expired_http_sessions(state: &AppState) {
    let stale: Vec<HttpLoginSession> = {
        let Ok(mut map) = state.http_sessions.lock() else {
            return;
        };
        let expired_keys: Vec<u64> = map
            .keys()
            .copied()
            .filter(|&h| !state.engine.is_token_handle_active(h))
            .collect();
        expired_keys
            .into_iter()
            .filter_map(|k| map.remove(&k))
            .collect()
    };
    for entry in stale {
        for q in entry.in_flight {
            q.cancel_token.cancel();
        }
        drop(entry.guard);
    }
}

fn remove_http_login_session(state: &AppState, token_handle: u64) {
    let removed = state
        .http_sessions
        .lock()
        .ok()
        .and_then(|mut map| map.remove(&token_handle));
    if let Some(entry) = removed {
        for q in entry.in_flight {
            q.cancel_token.cancel();
        }
        drop(entry.guard);
    }
}

fn register_http_login_session(
    state: &AppState,
    headers: &HeaderMap,
    db_name: &str,
    db_engine: &Engine,
    session: &varta_core::Session,
    auth_method: &str,
) -> std::result::Result<SessionId, ApiError> {
    if state.draining.load(Ordering::Acquire) || state.session_registry.is_draining() {
        let _ = session.logout();
        return Err(api_draining());
    }
    let caller =
        match resolve_session_caller_context(headers, db_name, db_engine, session.principal()) {
            Ok(c) => c,
            Err(err) => {
                let _ = session.logout();
                return Err(err);
            }
        };
    let token_handle = match session.token_handle() {
        Ok(h) => h,
        Err(err) => {
            let _ = session.logout();
            return Err(api_err(err));
        }
    };
    let hook = Arc::new(HttpLoginTerminateHook {
        token_handle,
        engine: state.engine.clone(),
        http_sessions: Arc::downgrade(&state.http_sessions),
    });
    let mut reg = SessionRegistration::new(
        SessionProtocol::Http,
        caller.tenant_id.clone(),
        db_name.to_string(),
        caller.username.clone(),
    )
    .with_auth_method(auth_method)
    .with_initial_state(SessionState::Idle)
    .with_terminate_hook(hook);
    if let Some(ua) = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
    {
        reg = reg.with_application_name(ua);
    }
    let (session_id, guard) = match state.session_registry.register(reg) {
        Ok(pair) => pair,
        Err(err) => {
            let _ = session.logout();
            return Err(if state.session_registry.is_draining() {
                api_draining()
            } else {
                api_err(err)
            });
        }
    };
    let guard = Arc::new(guard);
    let mut map = match state.http_sessions.lock() {
        Ok(g) => g,
        Err(_) => {
            drop(guard);
            let _ = session.logout();
            return Err(api_err(VartaError::internal(
                "http_sessions registry lock poisoned",
            )));
        }
    };
    map.insert(
        token_handle,
        HttpLoginSession {
            session_id: session_id.clone(),
            guard: Arc::clone(&guard),
            in_flight: Vec::new(),
        },
    );
    drop(map);
    // Guard against a concurrent drain_all() firing the hook before map.insert completed.
    if guard.is_terminated() {
        remove_http_login_session(state, token_handle);
        let _ = session.logout();
        return Err(api_draining());
    }
    Ok(session_id)
}

fn map_proto_lang(lang: varta_protocol::QueryLanguage) -> varta_core::QueryLanguage {
    match lang {
        varta_protocol::QueryLanguage::VartaQl => varta_core::QueryLanguage::VartaQl,
        varta_protocol::QueryLanguage::Sql => varta_core::QueryLanguage::Sql,
    }
}

async fn query(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<QueryRequest>,
) -> std::result::Result<(HeaderMap, Json<QueryResponse>), ApiError> {
    if state.draining.load(Ordering::Acquire) || state.session_registry.is_draining() {
        return Err(api_draining());
    }
    let (db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let params = decode_params(&req.params, &state.limits).map_err(api_err)?;
    let timeout_opt = parse_timeout_ms(&headers)?;
    let workload = resolve_workload_class(&headers, &session, WorkloadClass::Interactive);
    let mem_bytes = estimate_query_memory_bytes(&req.vql, params.len());
    let (_permit, _mem_res) = admit_and_reserve(&db_engine, workload, mem_bytes).await?;

    let cancel_token = CancelToken::new();
    let requested_qid = headers
        .get("x-varta-query-id")
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let caller =
        resolve_session_caller_context(&headers, &db_name, &db_engine, session.principal())?;
    let (session_id, session_guard, shared_token_handle) = acquire_http_query_session(
        &state,
        &headers,
        &caller,
        &db_name,
        &session,
        SessionState::Idle,
        cancel_token.clone(),
    )?;
    let (query_id, _reg_guard) = state
        .active_queries
        .register(
            requested_qid,
            db_name,
            caller.tenant_id,
            session.principal().username.clone(),
            match req.language {
                QueryLanguage::VartaQl => "vartaql",
                QueryLanguage::Sql => "sql",
            },
            cancel_token.clone(),
        )
        .map_err(api_err)?;
    let _clear_active = attach_http_active_query(
        &state,
        &session_guard,
        shared_token_handle,
        &query_id,
        &req.vql,
        cancel_token.clone(),
    )?;
    if timeout_opt == Some(std::time::Duration::ZERO) {
        cancel_token.cancel();
        return Err(api_err(VartaError::cancelled("query timeout (0ms)")));
    }
    let mut cancel_guard = CancelOnDrop::new(cancel_token.clone());
    let fut = session.query_with_language_version_cancel(
        &req.vql,
        params,
        map_proto_lang(req.language),
        req.language_version.as_deref(),
        Some(&cancel_token),
    );
    let out = match timeout_opt {
        Some(dur) => match tokio::time::timeout(dur, fut).await {
            Ok(res) => res.map_err(api_err)?,
            Err(_) => {
                cancel_token.cancel();
                return Err(api_err(VartaError::cancelled("request timeout exceeded")));
            }
        },
        None => fut.await.map_err(api_err)?,
    };
    cancel_guard.disarm();
    let mut resp_headers = HeaderMap::new();
    if let Ok(val) = axum::http::HeaderValue::from_str(&query_id) {
        resp_headers.insert("x-varta-query-id", val);
    }
    if let Ok(val) = axum::http::HeaderValue::from_str(session_id.as_str()) {
        resp_headers.insert("x-varta-session-id", val);
    }
    Ok((resp_headers, Json(encode_query_output(out))))
}

struct ClearActiveQueryOnDrop<'a> {
    state: &'a AppState,
    guard: &'a Arc<SessionGuard>,
    shared_token_handle: Option<u64>,
    query_id: String,
}

impl Drop for ClearActiveQueryOnDrop<'_> {
    fn drop(&mut self) {
        let next = if let Some(handle) = self.shared_token_handle {
            self.state.http_sessions.lock().ok().and_then(|mut map| {
                let entry = map.get_mut(&handle)?;
                entry.in_flight.retain(|q| q.query_id != self.query_id);
                entry.in_flight.last().map(|q| {
                    (
                        q.query_id.clone(),
                        q.preview_redacted.clone(),
                        q.cancel_token.clone(),
                    )
                })
            })
        } else {
            None
        };
        match next {
            Some((qid, preview, token)) => {
                let _ = self
                    .guard
                    .set_active_query(Some(qid), Some(&preview), Some(token));
            }
            None => {
                let _ = self.guard.set_active_query(None, None, None);
            }
        }
    }
}

fn acquire_http_query_session(
    state: &AppState,
    headers: &HeaderMap,
    caller: &SessionCallerContext,
    db_name: &str,
    session: &varta_core::Session,
    initial_state: SessionState,
    cancel_token: CancelToken,
) -> std::result::Result<(SessionId, Arc<SessionGuard>, Option<u64>), ApiError> {
    if state.experimental_sessions_management {
        prune_expired_http_sessions(state);
        if let Ok(handle) = session.token_handle() {
            let existing = state.http_sessions.lock().ok().and_then(|map| {
                map.get(&handle)
                    .map(|e| (e.session_id.clone(), Arc::clone(&e.guard)))
            });
            if let Some((sid, guard)) = existing {
                if guard.is_terminated() {
                    return Err(api_err(VartaError::unauthenticated(
                        "invalid or revoked token",
                    )));
                }
                return Ok((sid, guard, Some(handle)));
            }
        }
    }
    let (sid, guard) = register_http_session(
        state,
        headers,
        caller,
        db_name,
        "bearer",
        initial_state,
        cancel_token,
    )?;
    Ok((sid, Arc::new(guard), None))
}

fn attach_http_active_query<'a>(
    state: &'a AppState,
    guard: &'a Arc<SessionGuard>,
    shared_token_handle: Option<u64>,
    query_id: &str,
    raw_vql: &str,
    cancel_token: CancelToken,
) -> std::result::Result<ClearActiveQueryOnDrop<'a>, ApiError> {
    if let Some(handle) = shared_token_handle {
        let preview_redacted = redact_query_preview(raw_vql, DEFAULT_MAX_PREVIEW_CHARS);
        let mut map = state
            .http_sessions
            .lock()
            .map_err(|_| api_err(VartaError::internal("http_sessions registry lock poisoned")))?;
        let Some(entry) = map.get_mut(&handle) else {
            return Err(api_err(VartaError::unauthenticated(
                "invalid or revoked token",
            )));
        };
        entry.in_flight.push(InFlightHttpQuery {
            query_id: query_id.to_string(),
            preview_redacted,
            cancel_token: cancel_token.clone(),
        });
        drop(map);
    }
    let on_drop = ClearActiveQueryOnDrop {
        state,
        guard,
        shared_token_handle,
        query_id: query_id.to_string(),
    };
    guard
        .set_active_query(
            Some(query_id.to_string()),
            Some(raw_vql),
            Some(cancel_token),
        )
        .map_err(api_err)?;
    Ok(on_drop)
}

fn register_http_session(
    state: &AppState,
    headers: &HeaderMap,
    caller: &SessionCallerContext,
    db_name: &str,
    auth_method: &str,
    initial_state: SessionState,
    cancel_token: CancelToken,
) -> std::result::Result<(SessionId, SessionGuard), ApiError> {
    if state.draining.load(Ordering::Acquire) || state.session_registry.is_draining() {
        return Err(api_draining());
    }
    let mut reg = SessionRegistration::new(
        SessionProtocol::Http,
        caller.tenant_id.clone(),
        db_name.to_string(),
        caller.username.clone(),
    )
    .with_auth_method(auth_method)
    .with_initial_state(initial_state)
    .with_cancel_token(cancel_token);
    if let Some(ua) = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
    {
        reg = reg.with_application_name(ua);
    }
    state.session_registry.register(reg).map_err(|err| {
        if state.session_registry.is_draining() {
            api_draining()
        } else {
            api_err(err)
        }
    })
}

async fn list_active_queries(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let (db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let caller =
        resolve_session_caller_context(&headers, &db_name, &db_engine, session.principal())?;
    let list = state
        .active_queries
        .list_for_actor(&caller.tenant_id, &caller.username, caller.is_admin)
        .map_err(api_err)?;
    let items: Vec<serde_json::Value> = list
        .into_iter()
        .map(|q| {
            serde_json::json!({
                "query_id": q.query_id,
                "database": q.database,
                "tenant_id": q.tenant_id,
                "username": q.username,
                "language": q.language,
                "state": format!("{:?}", q.state),
                "started_at_unix_ms": q.started_at_unix_ms,
                "elapsed_ms": q.elapsed_ms,
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "queries": items })))
}

async fn cancel_query(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(query_id): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let (db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let caller =
        resolve_session_caller_context(&headers, &db_name, &db_engine, session.principal())?;
    let outcome = state
        .active_queries
        .cancel_query(
            &query_id,
            &caller.tenant_id,
            &caller.username,
            caller.is_admin,
        )
        .map_err(api_err)?;
    Ok(Json(serde_json::json!({
        "query_id": query_id,
        "status": format!("{outcome:?}"),
    })))
}

/// Resolves the authoritative tenant and admin context for session & active-query APIs.
/// Assigned users are pinned strictly to `Engine::assigned_tenant`; mismatched
/// `X-Varta-Tenant` headers always fail closed with `403 Forbidden` (no spoofing even by admins).
fn resolve_session_caller_context(
    headers: &HeaderMap,
    db_name: &str,
    db_engine: &Engine,
    principal: &varta_security::Principal,
) -> std::result::Result<SessionCallerContext, ApiError> {
    let assigned = db_engine
        .assigned_tenant(&principal.username)
        .map_err(api_err)?;
    let authoritative_tenant = assigned.unwrap_or_else(|| db_name.to_string());
    let requested = headers
        .get("x-varta-tenant")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(t) = requested {
        if t != authoritative_tenant {
            return Err(api_err(VartaError::forbidden(
                "X-Varta-Tenant does not match authorized tenant scope",
            )));
        }
    }
    let is_admin = principal.has_permission(Permission::Admin, "*");
    Ok(SessionCallerContext::new(
        authoritative_tenant,
        principal.username.clone(),
        is_admin,
    ))
}

async fn begin_txn(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<BeginTxnRequest>>,
) -> std::result::Result<Json<BeginTxnResponse>, ApiError> {
    if state.draining.load(Ordering::Acquire) || state.session_registry.is_draining() {
        return Err(api_draining());
    }
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let isolation = match body
        .and_then(|Json(r)| r.isolation_level)
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("snapshot_isolation" | "snapshot") => {
            varta_core::IsolationLevel::SnapshotIsolation
        }
        Some("serializable" | "ssi") => varta_core::IsolationLevel::Serializable,
        Some(other) => {
            return Err(api_err(varta_types::VartaError::invalid_query(format!(
                "unsupported isolation_level '{other}'"
            ))));
        }
    };
    let id = session
        .begin_managed_with_isolation(isolation)
        .map_err(api_err)?;
    let id_json = serde_json::to_value(id)
        .ok()
        .and_then(|v| v.as_str().map(ToString::to_string))
        .unwrap_or_default();
    Ok(Json(BeginTxnResponse {
        transaction_id: id_json,
    }))
}

async fn txn_query(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<QueryRequest>,
) -> std::result::Result<Json<QueryResponse>, ApiError> {
    if state.draining.load(Ordering::Acquire) || state.session_registry.is_draining() {
        return Err(api_draining());
    }
    let (db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let txn_id: TxnId = serde_json::from_value(serde_json::Value::String(id))
        .map_err(|_| api_err(VartaError::invalid_query("invalid transaction_id")))?;
    let params = decode_params(&req.params, &state.limits).map_err(api_err)?;
    let timeout_opt = parse_timeout_ms(&headers)?;
    let workload = resolve_workload_class(&headers, &session, WorkloadClass::Interactive);
    let mem_bytes = estimate_query_memory_bytes(&req.vql, params.len());
    let (_permit, _mem_res) = admit_and_reserve(&db_engine, workload, mem_bytes).await?;

    let cancel_token = CancelToken::new();
    let caller =
        resolve_session_caller_context(&headers, &db_name, &db_engine, session.principal())?;
    let (_session_id, session_guard, shared_token_handle) = acquire_http_query_session(
        &state,
        &headers,
        &caller,
        &db_name,
        &session,
        SessionState::InTransaction,
        cancel_token.clone(),
    )?;
    let (query_id, _reg_guard) = state
        .active_queries
        .register(
            None,
            db_name,
            caller.tenant_id,
            session.principal().username.clone(),
            match req.language {
                QueryLanguage::VartaQl => "vartaql",
                QueryLanguage::Sql => "sql",
            },
            cancel_token.clone(),
        )
        .map_err(api_err)?;
    let _clear_active = attach_http_active_query(
        &state,
        &session_guard,
        shared_token_handle,
        &query_id,
        &req.vql,
        cancel_token.clone(),
    )?;
    if timeout_opt == Some(std::time::Duration::ZERO) {
        cancel_token.cancel();
        return Err(api_err(VartaError::cancelled("query timeout (0ms)")));
    }
    let mut cancel_guard = CancelOnDrop::new(cancel_token.clone());
    let fut = session.query_managed_with_language_version_cancel(
        txn_id,
        &req.vql,
        params,
        map_proto_lang(req.language),
        req.language_version.as_deref(),
        Some(&cancel_token),
    );
    let out = match timeout_opt {
        Some(dur) => match tokio::time::timeout(dur, fut).await {
            Ok(res) => res.map_err(api_err)?,
            Err(_) => {
                cancel_token.cancel();
                return Err(api_err(VartaError::cancelled("request timeout exceeded")));
            }
        },
        None => fut.await.map_err(api_err)?,
    };
    cancel_guard.disarm();
    Ok(Json(encode_query_output(out)))
}

async fn txn_commit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<CommitRequest>>,
) -> std::result::Result<Json<CommitResponse>, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let txn_id: TxnId = serde_json::from_value(serde_json::Value::String(id))
        .map_err(|_| api_err(VartaError::invalid_query("invalid transaction_id")))?;
    let seq = match body.and_then(|Json(b)| b.request_id) {
        Some(req_id) => session
            .commit_managed_idempotent(txn_id, &req_id)
            .await
            .map_err(api_err)?,
        None => session.commit_managed(txn_id).await.map_err(api_err)?,
    };
    Ok(Json(CommitResponse {
        commit_seq: seq,
        wal_seq: None,
    }))
}

#[derive(Debug, serde::Deserialize)]
struct CdcParams {
    #[serde(default)]
    after_seq: u64,
    #[serde(default = "default_cdc_limit")]
    limit: usize,
}

fn default_cdc_limit() -> usize {
    100
}

async fn idempotency_lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
) -> std::result::Result<Json<IdempotencyLookupResponse>, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let commit_seq = session.lookup_request_id(&request_id).map_err(api_err)?;
    Ok(Json(IdempotencyLookupResponse {
        request_id,
        commit_seq,
    }))
}

async fn cdc_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<CdcParams>,
) -> std::result::Result<Json<CdcResponse>, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let events = session
        .cdc_since(params.after_seq, params.limit.min(1000))
        .map_err(api_err)?;
    let dtos = events
        .into_iter()
        .map(|ev| CdcEventDto {
            seq: ev.seq,
            collection: ev.collection,
            id: ev.id,
            op: match ev.op {
                CdcOp::Put => "put".to_string(),
                CdcOp::Delete => "delete".to_string(),
            },
            doc: ev.doc.map(|m| encode_row(&m)),
        })
        .collect();
    let latest_seq = db_engine.metrics().latest_commit_seq;
    Ok(Json(CdcResponse {
        events: dtos,
        latest_seq,
    }))
}

async fn txn_rollback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> std::result::Result<StatusCode, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let txn_id: TxnId = serde_json::from_value(serde_json::Value::String(id))
        .map_err(|_| api_err(VartaError::invalid_query("invalid transaction_id")))?;
    session.rollback_managed(txn_id).map_err(api_err)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateUserRequest>,
) -> std::result::Result<StatusCode, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let (_permit, _mem_res) = admit_and_reserve(&state.engine, WorkloadClass::Admin, 1024).await?;
    let mut grants: BTreeMap<String, BTreeSet<Permission>> = BTreeMap::new();
    for (coll, perms) in req.grants {
        let mut set = BTreeSet::new();
        for p in perms {
            let perm = match p.as_str() {
                "read" => Permission::Read,
                "write" => Permission::Write,
                "ddl" => Permission::Ddl,
                "backup" => Permission::Backup,
                "admin" => Permission::Admin,
                other => {
                    return Err(api_err(VartaError::invalid_query(format!(
                        "unknown permission '{other}'"
                    ))));
                }
            };
            set.insert(perm);
        }
        grants.insert(coll, set);
    }
    session
        .create_user(req.username, &SecretString::new(req.password), grants)
        .map_err(api_err)?;
    Ok(StatusCode::CREATED)
}

#[derive(Debug, serde::Deserialize)]
struct RotatePasswordRequest {
    password: String,
}

#[derive(Debug, serde::Deserialize)]
struct UpdateGrantsRequest {
    grants: BTreeMap<String, Vec<String>>,
}

fn parse_grant_map(
    raw: BTreeMap<String, Vec<String>>,
) -> std::result::Result<BTreeMap<String, BTreeSet<Permission>>, ApiError> {
    let mut grants: BTreeMap<String, BTreeSet<Permission>> = BTreeMap::new();
    for (coll, perms) in raw {
        let mut set = BTreeSet::new();
        for p in perms {
            let perm = match p.as_str() {
                "read" => Permission::Read,
                "write" => Permission::Write,
                "ddl" => Permission::Ddl,
                "backup" => Permission::Backup,
                "admin" => Permission::Admin,
                other => {
                    return Err(api_err(VartaError::invalid_query(format!(
                        "unknown permission '{other}'"
                    ))));
                }
            };
            set.insert(perm);
        }
        grants.insert(coll, set);
    }
    Ok(grants)
}

async fn admin_disable_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> std::result::Result<StatusCode, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let (_permit, _mem_res) = admit_and_reserve(&state.engine, WorkloadClass::Admin, 1024).await?;
    session.disable_user(&username).map_err(api_err)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_enable_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> std::result::Result<StatusCode, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let (_permit, _mem_res) = admit_and_reserve(&state.engine, WorkloadClass::Admin, 1024).await?;
    session.enable_user(&username).map_err(api_err)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_rotate_user_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(req): Json<RotatePasswordRequest>,
) -> std::result::Result<StatusCode, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let (_permit, _mem_res) = admit_and_reserve(&state.engine, WorkloadClass::Admin, 1024).await?;
    session
        .rotate_password(&username, &SecretString::new(req.password))
        .map_err(api_err)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_update_user_grants(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(req): Json<UpdateGrantsRequest>,
) -> std::result::Result<StatusCode, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let (_permit, _mem_res) = admit_and_reserve(&state.engine, WorkloadClass::Admin, 1024).await?;
    let grants = parse_grant_map(req.grants)?;
    session
        .update_user_grants(&username, grants)
        .map_err(api_err)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_checkpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<Json<CommitResponse>, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let (_permit, _mem_res) = admit_and_reserve(&db_engine, WorkloadClass::Admin, 1024).await?;
    let outcome = session.checkpoint_outcome().await.map_err(api_err)?;
    let Some(commit_seq) = outcome.commit_seq else {
        return Err(api_err(VartaError::internal(
            "checkpoint did not return a verified logical commit sequence",
        )));
    };
    Ok(Json(CommitResponse {
        commit_seq,
        wal_seq: Some(outcome.wal_seq),
    }))
}

async fn admin_list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<Json<AdminUsersResponse>, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let (_permit, _mem_res) = admit_and_reserve(&state.engine, WorkloadClass::Admin, 1024).await?;
    let principals = session.list_users().map_err(api_err)?;
    let users = principals
        .into_iter()
        .map(|p| AdminUserDto {
            username: p.username,
            grants: p
                .grants
                .into_iter()
                .map(|(k, ps)| {
                    (
                        k,
                        ps.into_iter()
                            .map(|perm| match perm {
                                Permission::Read => "read".to_string(),
                                Permission::Write => "write".to_string(),
                                Permission::Ddl => "ddl".to_string(),
                                Permission::Backup => "backup".to_string(),
                                Permission::Admin => "admin".to_string(),
                            })
                            .collect(),
                    )
                })
                .collect(),
        })
        .collect();
    Ok(Json(AdminUsersResponse { users }))
}

#[derive(Debug, serde::Deserialize)]
struct AuditQuery {
    limit: Option<usize>,
}

async fn admin_audit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> std::result::Result<Json<AdminAuditResponse>, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let (_permit, _mem_res) = admit_and_reserve(&state.engine, WorkloadClass::Admin, 1024).await?;
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let (entries, chain_valid) = session.audit_chain_snapshot(limit).map_err(api_err)?;
    let dto_entries = entries
        .into_iter()
        .map(|e| AuditEntryDto {
            seq: e.seq,
            actor: e.actor,
            tenant_id: e.tenant_id,
            action: e.action,
            target: e.target,
            decision: e.decision,
            request_id: e.request_id,
            outcome: e.outcome,
        })
        .collect();
    Ok(Json(AdminAuditResponse {
        chain_valid,
        entries: dto_entries,
    }))
}

#[derive(Debug, serde::Deserialize)]
struct AdminSessionsQuery {
    database: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct TerminateSessionBody {
    expected_generation: Option<u64>,
}

/// Internal/experimental engine-side admin session enumeration endpoint (`ADR-0038`).
/// Strictly scoped to `caller.tenant_id`; `/v1/capabilities.sessions_management` remains
/// `"UNSUPPORTED"` until live Studio Phase 6 E2E passes.
async fn admin_list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminSessionsQuery>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    if state.experimental_sessions_management {
        prune_expired_http_sessions(&state);
    }
    let (db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let mut caller =
        resolve_session_caller_context(&headers, &db_name, &db_engine, session.principal())?;
    if let Some(ref db_filter) = query.database {
        let trimmed = db_filter.trim();
        if trimmed != "default" {
            Engine::validate_database_name(trimmed).map_err(api_err)?;
        }
        caller = caller.with_database(trimmed);
    } else if db_name != "default" {
        caller = caller.with_database(&db_name);
    }
    let req_id = Uuid::new_v4().to_string();
    let sessions = match state.session_registry.list_sessions(&caller) {
        Ok(list) => list,
        Err(err) => {
            db_engine.record_admin_audit_for_tenant(
                &caller.username,
                &caller.tenant_id,
                "list_sessions",
                caller.database.as_deref(),
                "deny",
                &req_id,
                err.code.as_str(),
            );
            return Err(api_err(err));
        }
    };
    db_engine.record_admin_audit_for_tenant(
        &caller.username,
        &caller.tenant_id,
        "list_sessions",
        caller.database.as_deref(),
        "allow",
        &req_id,
        "ok",
    );
    let items: Vec<serde_json::Value> = sessions.into_iter().map(|s| s.to_json_value()).collect();
    Ok(Json(serde_json::json!({
        "experimental": true,
        "sessions_management": state.sessions_management_status(),
        "sessions": items,
    })))
}

/// Internal/experimental engine-side session termination endpoint (`ADR-0038`).
/// Allows same-tenant admins and same-tenant session owners; cross-tenant targets return
/// non-disclosing `404 Not Found` (`"session not found"`).
async fn admin_terminate_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    body: axum::body::Bytes,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let (db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let caller =
        resolve_session_caller_context(&headers, &db_name, &db_engine, session.principal())?;
    let session_id = SessionId::parse_opaque(&raw_id).map_err(api_err)?;
    let expected_generation = if body.is_empty() {
        None
    } else {
        let parsed: TerminateSessionBody = serde_json::from_slice(&body)
            .map_err(|_| api_err(VartaError::invalid_query("invalid terminate request body")))?;
        parsed.expected_generation
    };
    let reason = if caller.is_admin {
        TerminationReason::AdminRequested
    } else {
        TerminationReason::SelfRequested
    };
    let req_id = Uuid::new_v4().to_string();
    let outcome = match state.session_registry.terminate_session_fenced(
        &caller,
        &session_id,
        expected_generation,
        reason,
    ) {
        Ok(out) => out,
        Err(err) => {
            db_engine.record_admin_audit_for_tenant(
                &caller.username,
                &caller.tenant_id,
                "terminate_session",
                Some(session_id.as_str()),
                "deny",
                &req_id,
                err.code.as_str(),
            );
            return Err(api_err(err));
        }
    };
    let (status, generation, cancelled_query_id) = match outcome {
        TerminateSessionOutcome::TerminateRequested {
            generation,
            cancelled_query_id,
            ..
        } => ("terminate_requested", generation, cancelled_query_id),
        TerminateSessionOutcome::AlreadyTerminating { generation, .. } => {
            ("already_terminating", generation, None)
        }
    };
    db_engine.record_admin_audit_for_tenant(
        &caller.username,
        &caller.tenant_id,
        "terminate_session",
        Some(session_id.as_str()),
        "allow",
        &req_id,
        status,
    );
    Ok(Json(serde_json::json!({
        "experimental": true,
        "sessions_management": state.sessions_management_status(),
        "session_id": session_id.as_str(),
        "generation": generation,
        "status": status,
        "cancelled_query_id": cancelled_query_id,
    })))
}

fn validate_safe_backup_label(label: &str, kind: &str) -> std::result::Result<(), ApiError> {
    if label.is_empty()
        || label.len() > 64
        || !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(api_err(VartaError::invalid_query(format!(
            "invalid {kind} '{label}': must be 1..=64 [A-Za-z0-9_-] chars"
        ))));
    }
    Ok(())
}

fn decode_optional_key_hex(
    hex_opt: Option<&str>,
) -> std::result::Result<Option<EncryptionKey>, ApiError> {
    let Some(hex_str) = hex_opt else {
        return Ok(None);
    };
    let trimmed = hex_str.trim();
    if trimmed.len() != 64 {
        return Err(api_err(VartaError::invalid_query(
            "encryption key hex must be exactly 64 hex characters (32 bytes)",
        )));
    }
    let mut bytes = [0u8; 32];
    for (i, chunk) in trimmed.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let s = std::str::from_utf8(chunk)
            .map_err(|_| api_err(VartaError::invalid_query("invalid UTF-8 in key hex")))?;
        bytes[i] = u8::from_str_radix(s, 16)
            .map_err(|_| api_err(VartaError::invalid_query("invalid hex digit in key")))?;
    }
    Ok(Some(EncryptionKey::from_bytes(bytes)))
}

async fn admin_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<BackupRequest>,
) -> std::result::Result<Json<BackupResponse>, ApiError> {
    let (db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let (_permit, _mem_res) = admit_and_reserve(&db_engine, WorkloadClass::Admin, 4096).await?;
    session
        .principal()
        .require(Permission::Admin, "*")
        .map_err(api_err)?;
    validate_safe_backup_label(&req.backup_name, "backup_name")?;
    let Some(root) = state.backup_root_dir.clone() else {
        return Err(api_err(VartaError::forbidden(
            "backup_root_dir is not configured on server",
        )));
    };
    let backup_key = decode_optional_key_hex(req.backup_key_hex.as_deref())?;
    let scoped_label = if db_name == "default" {
        req.backup_name.clone()
    } else {
        format!("{db_name}__{}", req.backup_name)
    };
    let dest = root.join("backups").join(&scoped_label);
    let outcome = session
        .backup_outcome(dest, backup_key, req.allow_unencrypted)
        .await
        .map_err(api_err)?;
    Ok(Json(BackupResponse {
        backup_name: scoped_label,
        commit_seq: outcome.commit_seq,
        wal_seq: Some(outcome.wal_seq),
        commit_seq_verified: Some(outcome.commit_seq_verified),
    }))
}

fn normalize_path_best_effort(path: &std::path::Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    let mut cur = path;
    let mut tail = Vec::new();
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        if let Some(parent) = cur.parent() {
            if let Ok(c) = std::fs::canonicalize(parent) {
                let mut resolved = c;
                for comp in tail.into_iter().rev() {
                    resolved.push(comp);
                }
                return resolved;
            }
            cur = parent;
        } else {
            break;
        }
    }
    path.to_path_buf()
}

/// Rejects canonical path overlap between `backup_root_dir` and the live `data_dir` so HTTP
/// backup/restore operations can never target or nest inside the active database directory.
pub fn validate_backup_root_disjoint(
    backup_root: &std::path::Path,
    data_dir: &std::path::Path,
) -> Result<()> {
    let norm_backup = normalize_path_best_effort(backup_root);
    let norm_data = normalize_path_best_effort(data_dir);
    if norm_backup == norm_data
        || norm_backup.starts_with(&norm_data)
        || norm_data.starts_with(&norm_backup)
    {
        return Err(VartaError::forbidden(
            "backup_root_dir must not overlap with the live data_dir",
        ));
    }
    Ok(())
}

/// Flushes directory metadata for `restored_root` after atomic `rename` publication on Unix.
///
/// On non-Unix platforms (Windows NTFS), directory-handle `FlushFileBuffers` is unavailable under
/// `#![forbid(unsafe_code)]`; file contents inside the staged directory are still fsynced via
/// `File::sync_all()` inside `varta_core::restore_backup_outcome`, and directory existence is
/// verified fail-closed here.
fn sync_restored_root_dir(dir: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    {
        let f = std::fs::File::open(dir).map_err(|e| {
            VartaError::storage_error(format!(
                "failed to open restored root directory '{}' for fsync: {e}",
                dir.display()
            ))
        })?;
        f.sync_all().map_err(|e| {
            VartaError::storage_error(format!(
                "restored root directory fsync '{}' failed: {e}",
                dir.display()
            ))
        })?;
    }
    #[cfg(not(unix))]
    {
        if !dir.is_dir() {
            return Err(VartaError::storage_error(format!(
                "restored root directory '{}' does not exist after restore publish",
                dir.display()
            )));
        }
    }
    Ok(())
}

async fn admin_restore(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RestoreRequest>,
) -> std::result::Result<Json<RestoreResponse>, ApiError> {
    let req_id = Uuid::new_v4().to_string();
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let (_permit, _mem_res) = admit_and_reserve(&state.engine, WorkloadClass::Admin, 4096).await?;
    let principal = session.principal().clone();
    if let Err(err) = principal.require(Permission::Admin, "*") {
        state.engine.record_admin_audit(
            &principal.username,
            "restore_backup",
            None,
            "deny",
            &req_id,
            err.code.as_str(),
        );
        return Err(api_err(err));
    }
    if let Err(err) = principal.require(Permission::Backup, "*") {
        state.engine.record_admin_audit(
            &principal.username,
            "restore_backup",
            None,
            "deny",
            &req_id,
            err.code.as_str(),
        );
        return Err(api_err(err));
    }
    validate_safe_backup_label(&req.backup_name, "backup_name")?;
    validate_safe_backup_label(&req.target_name, "target_name")?;
    let Some(root) = state.backup_root_dir.clone() else {
        return Err(api_err(VartaError::forbidden(
            "backup_root_dir is not configured on server",
        )));
    };
    if let Some(data_dir) = state.engine.data_dir() {
        validate_backup_root_disjoint(&root, data_dir).map_err(api_err)?;
    }
    let backup_key = decode_optional_key_hex(req.backup_key_hex.as_deref())?;
    let target_key = decode_optional_key_hex(req.target_key_hex.as_deref())?;
    let backup_dir = root.join("backups").join(&req.backup_name);
    let restored_root = root.join("restored");
    let target_dir = restored_root.join(&req.target_name);
    let staging_dir = restored_root.join(format!(".staging-{req_id}"));
    let allow_unencrypted = req.allow_unencrypted;

    // Pre-check target existence using symlink_metadata so HTTP restore enforces deterministic
    // no-replace semantics across Unix and Windows for any pre-existing path (non-empty dir,
    // empty dir, regular file, or symlink) without wasting backup decryption/staging work.
    // Note: Unix `RENAME_NOREPLACE`/`RENAME_EXCL` would require `unsafe` libc FFI prohibited by
    // `#![forbid(unsafe_code)]`; concurrent non-empty restores are still serialized atomically
    // by `std::fs::rename` below, and Windows `rename` never replaces an existing directory.
    if std::fs::symlink_metadata(&target_dir).is_ok() {
        state.engine.record_admin_audit(
            &principal.username,
            "restore_backup",
            None,
            "deny",
            &req_id,
            "ALREADY_EXISTS",
        );
        return Err(api_err(VartaError::already_exists(format!(
            "target directory '{}' already exists; restore refuses to overwrite or replace existing paths",
            target_dir.display()
        ))));
    }

    let staging_for_task = staging_dir.clone();
    let target_for_task = target_dir.clone();
    let restore_res = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&restored_root).map_err(|e| {
            VartaError::storage_error(format!("failed to create restored root dir: {e}"))
        })?;
        let outcome = varta_core::restore_backup_outcome(
            backup_dir,
            &staging_for_task,
            backup_key.as_ref(),
            target_key.as_ref(),
            allow_unencrypted,
        )?;
        // Validate verified logical commit_seq BEFORE publishing target_dir so rejected legacy
        // backups leave zero orphan directories (`Wave 82 Track F`).
        let Some(commit_seq) = outcome.commit_seq else {
            let _ = std::fs::remove_dir_all(&staging_for_task);
            return Err(VartaError::unsupported(
                "backup lacks verified logical commit_seq metadata; restore via CLI or restore_backup_outcome",
            ));
        };
        if let Err(e) = std::fs::rename(&staging_for_task, &target_for_task) {
            let _ = std::fs::remove_dir_all(&staging_for_task);
            if e.kind() == std::io::ErrorKind::AlreadyExists
                || std::fs::symlink_metadata(&target_for_task).is_ok()
            {
                return Err(VartaError::already_exists(format!(
                    "target directory '{}' already exists; restore refuses to overwrite or replace existing paths",
                    target_for_task.display()
                )));
            }
            return Err(VartaError::storage_error(format!(
                "failed to publish restored directory: {e}"
            )));
        }
        // Persist the new directory entry on Unix after atomic rename publication.
        sync_restored_root_dir(&restored_root)?;
        Ok::<(u64, Option<u64>, bool), VartaError>((
            commit_seq,
            outcome.wal_seq,
            outcome.commit_seq_verified,
        ))
    })
    .await
    .map_err(|e| api_err(VartaError::internal(format!("restore task panicked: {e}"))))?;

    let (commit_seq, wal_seq, commit_seq_verified) = match restore_res {
        Ok(vals) => vals,
        Err(err) => {
            if staging_dir.exists() {
                let _ = std::fs::remove_dir_all(&staging_dir);
            }
            state.engine.record_admin_audit(
                &principal.username,
                "restore_backup",
                None,
                "deny",
                &req_id,
                err.code.as_str(),
            );
            // Map wrong-key / AEAD failure cleanly to 400 Bad Request instead of 500.
            let is_wrong_key = err.code == ErrorCode::Corruption
                && (err.message.contains("AEAD authentication failed")
                    || err.message.contains("wrong key"));
            if is_wrong_key {
                return Err(ApiError {
                    err: VartaError::invalid_query(
                        "backup decryption failed: wrong key or corrupted backup",
                    ),
                    request_id: req_id,
                    status_override: Some(StatusCode::BAD_REQUEST),
                });
            }
            return Err(ApiError {
                err,
                request_id: req_id,
                status_override: None,
            });
        }
    };

    state.engine.record_admin_audit(
        &principal.username,
        "restore_backup",
        None,
        "allow",
        &req_id,
        "ok",
    );

    Ok(Json(RestoreResponse {
        target_name: req.target_name,
        commit_seq,
        wal_seq,
        commit_seq_verified: Some(commit_seq_verified),
    }))
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn map_contract_info(info: RegisteredContractInfo) -> ContractInfoDto {
    ContractInfoDto {
        name: info.name,
        version: info.version,
        language: match info.language {
            varta_core::QueryLanguage::VartaQl => QueryLanguage::VartaQl,
            varta_core::QueryLanguage::Sql => QueryLanguage::Sql,
        },
        effect: format!("{:?}", info.effect),
        access: match info.access {
            ContractAccess::ReadOnly => "read_only".to_string(),
            ContractAccess::ReadWrite => "read_write".to_string(),
        },
        max_rows: info.limits.max_rows,
        timeout_ms: info.limits.timeout_ms,
    }
}

async fn contracts_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<Json<ContractsListResponse>, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let _session = db_engine.authenticate_token(token).map_err(api_err)?;
    let infos = db_engine.list_query_contracts().map_err(api_err)?;
    Ok(Json(ContractsListResponse {
        contracts: infos.into_iter().map(map_contract_info).collect(),
    }))
}

async fn contracts_register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterContractRequest>,
) -> std::result::Result<(StatusCode, Json<ContractInfoDto>), ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let principal = session.principal().clone();
    let engine = db_engine;
    let info = tokio::task::spawn_blocking(move || {
        let def = parse_vql_contract_def(&req.source, req.version)?;
        engine.register_query_contract(&principal, def)
    })
    .await
    .map_err(|e| api_err(VartaError::internal(format!("contract task panicked: {e}"))))?
    .map_err(api_err)?;
    Ok((StatusCode::CREATED, Json(map_contract_info(info))))
}

async fn contracts_execute(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, version)): Path<(String, u32)>,
    Json(req): Json<ExecuteContractRequest>,
) -> std::result::Result<Json<ContractExecuteResponse>, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let principal = session.principal().clone();
    let params = decode_params(&req.params, &state.limits).map_err(api_err)?;
    let workload = resolve_workload_class(&headers, &session, WorkloadClass::Interactive);
    let (_permit, _mem_res) = admit_and_reserve(
        &db_engine,
        workload,
        estimate_query_memory_bytes(&name, params.len()),
    )
    .await?;
    let engine = db_engine;
    let res = tokio::task::spawn_blocking(move || {
        engine.execute_query_contract(&principal, &name, version, &params)
    })
    .await
    .map_err(|e| api_err(VartaError::internal(format!("contract task panicked: {e}"))))?
    .map_err(api_err)?;
    Ok(Json(ContractExecuteResponse {
        contract_name: res.contract_name,
        contract_version: res.contract_version,
        output: encode_query_output(res.output),
        audit_fingerprint: res.audit_fingerprint,
        elapsed_ms: res.stats.elapsed_ms,
        scanned_rows: res.stats.scanned_rows,
        returned_rows: res.stats.returned_rows,
    }))
}

async fn mutations_register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterGuardedMutationRequest>,
) -> std::result::Result<StatusCode, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let principal = session.principal().clone();
    let engine = db_engine;
    tokio::task::spawn_blocking(move || {
        let def = parse_vql_guarded_mutation(&req.source, req.version)?;
        engine.register_guarded_mutation(&principal, def)
    })
    .await
    .map_err(|e| api_err(VartaError::internal(format!("mutation task panicked: {e}"))))?
    .map_err(api_err)?;
    Ok(StatusCode::CREATED)
}

async fn mutations_set_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(collection): Path<String>,
    Json(req): Json<SetCollectionGuardRequest>,
) -> std::result::Result<StatusCode, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let principal = session.principal().clone();
    db_engine
        .set_guarded_mutation_required(&principal, &collection, req.required)
        .map_err(api_err)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mutations_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, version)): Path<(String, u32)>,
    Json(req): Json<PreviewGuardedMutationRequest>,
) -> std::result::Result<Json<PreviewGuardedResponse>, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let principal = session.principal().clone();
    let params = decode_params(&req.params, &state.limits).map_err(api_err)?;
    let workload = resolve_workload_class(&headers, &session, WorkloadClass::Interactive);
    let (_permit, _mem_res) = admit_and_reserve(
        &db_engine,
        workload,
        estimate_query_memory_bytes(&name, params.len()),
    )
    .await?;
    let engine = db_engine;
    let res = tokio::task::spawn_blocking(move || {
        engine.preview_guarded_mutation(&principal, &name, version, &params, now_unix_ms())
    })
    .await
    .map_err(|e| api_err(VartaError::internal(format!("preview task panicked: {e}"))))?
    .map_err(api_err)?;
    Ok(Json(PreviewGuardedResponse {
        preview_id: res.preview_id,
        intent_name: res.intent_name,
        intent_version: res.intent_version,
        collection: res.collection,
        affected_count: res.affected_count,
        sample_diffs: res
            .sample_diffs
            .into_iter()
            .map(|d| PreviewDiffItemDto {
                id: d.id,
                redacted_doc: encode_row(&d.redacted_doc),
            })
            .collect(),
        collection_epoch: res.collection_epoch,
        catalog_version: res.catalog_version,
        expires_at_unix_ms: res.expires_at_unix_ms,
        requires_approval: res.requires_approval,
    }))
}

async fn mutations_approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(preview_id): Path<String>,
) -> std::result::Result<StatusCode, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let principal = session.principal().clone();
    let engine = db_engine;
    tokio::task::spawn_blocking(move || {
        engine.approve_guarded_mutation(&principal, &preview_id, now_unix_ms())
    })
    .await
    .map_err(|e| api_err(VartaError::internal(format!("approve task panicked: {e}"))))?
    .map_err(api_err)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mutations_execute(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(preview_id): Path<String>,
    Json(req): Json<ExecuteGuardedMutationRequest>,
) -> std::result::Result<Json<ExecuteGuardedResponse>, ApiError> {
    let (_db_name, db_engine) = state.resolve_database(&headers)?;
    let token = extract_bearer(&headers)?;
    let session = db_engine.authenticate_token(token).map_err(api_err)?;
    let principal = session.principal().clone();
    let params = decode_params(&req.params, &state.limits).map_err(api_err)?;
    let workload = resolve_workload_class(&headers, &session, WorkloadClass::Interactive);
    let (_permit, _mem_res) = admit_and_reserve(
        &db_engine,
        workload,
        estimate_query_memory_bytes(&preview_id, params.len()),
    )
    .await?;
    let engine = db_engine;
    let outcome = tokio::task::spawn_blocking(move || {
        engine.execute_guarded_mutation(
            &principal,
            &preview_id,
            &params,
            req.idempotency_key.as_deref(),
            now_unix_ms(),
        )
    })
    .await
    .map_err(|e| api_err(VartaError::internal(format!("execute task panicked: {e}"))))?
    .map_err(api_err)?;
    Ok(Json(ExecuteGuardedResponse {
        preview_id: outcome.preview_id,
        intent_name: outcome.intent_name,
        intent_version: outcome.intent_version,
        affected: outcome.affected,
        commit_seq: outcome.commit_seq,
        replayed_idempotency: outcome.replayed_idempotency,
        audit_fingerprint: outcome.audit_fingerprint,
    }))
}

fn encode_query_output(out: QueryOutput) -> QueryResponse {
    match out {
        QueryOutput::Rows { chunks, total_rows } => {
            let rows = chunks
                .into_iter()
                .flatten()
                .map(|r| encode_row(&r))
                .collect();
            QueryResponse::Rows { rows, total_rows }
        }
        QueryOutput::Mutated { affected } => QueryResponse::Mutated { affected },
        QueryOutput::Explain { plan } => QueryResponse::Explain { plan },
    }
}
