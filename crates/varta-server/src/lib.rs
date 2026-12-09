//! TLS-first HTTP JSON API server for VartaDB (/v1).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use hyper::body::Incoming;
use hyper::Request;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as HyperBuilder;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;
use tracing::{error, warn};
use uuid::Uuid;
use varta_core::{CdcOp, Engine};
use varta_protocol::{
    decode_params, encode_row, BeginTxnResponse, CdcEventDto, CdcResponse, CommitRequest,
    CommitResponse, CreateUserRequest, ErrorResponse, IdempotencyLookupResponse, LoginRequest,
    LoginResponse, OidcLoginRequest, QueryRequest, QueryResponse, StatusResponse,
};
use varta_query::QueryOutput;
use varta_security::{AuthToken, Credentials, Permission, SecretString};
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
        }
    }
}

#[derive(Clone)]
struct AppState {
    engine: Engine,
    limits: Limits,
}

/// Builds the [`axum::Router`] for `/v1` endpoints.
pub fn build_router(engine: Engine, limits: Limits, max_body_bytes: usize) -> Router {
    let state = AppState { engine, limits };
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/ready", get(ready))
        .route("/v1/metrics", get(prometheus_metrics))
        .route("/v1/auth/login", post(login))
        .route("/v1/auth/oidc", post(oidc_login))
        .route("/v1/auth/logout", post(logout))
        .route("/v1/query", post(query))
        .route("/v1/transactions", post(begin_txn))
        .route("/v1/transactions/{id}/query", post(txn_query))
        .route("/v1/transactions/{id}/commit", post(txn_commit))
        .route("/v1/transactions/{id}/rollback", post(txn_rollback))
        .route("/v1/idempotency/{request_id}", get(idempotency_lookup))
        .route("/v1/cdc", get(cdc_stream))
        .route("/v1/admin/users", post(admin_create_user))
        .route("/v1/admin/checkpoint", post(admin_checkpoint))
        .layer(DefaultBodyLimit::max(max_body_bytes))
        .with_state(state)
}

/// Running server handle with bound address and graceful shutdown trigger.
#[derive(Debug)]
pub struct ServerHandle {
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl ServerHandle {
    /// Signals the server to stop accepting connections and drain.
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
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

    let listener = TcpListener::bind(config.bind_addr).await.map_err(|e| {
        VartaError::storage_error(format!("failed to bind {}: {e}", config.bind_addr))
    })?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| VartaError::storage_error(format!("failed to read local_addr: {e}")))?;

    let app = build_router(engine.clone(), config.limits, config.max_body_bytes);
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    engine.shutdown();
                    break;
                }
                accept_res = listener.accept() => {
                    let (stream, _peer) = match accept_res {
                        Ok(s) => s,
                        Err(_) => continue,
                    };
                    let app_clone = app.clone();
                    let acceptor = tls_acceptor.clone();
                    tokio::spawn(async move {
                        let service = hyper::service::service_fn(move |req: Request<Incoming>| {
                            let mut app = app_clone.clone();
                            async move {
                                tower_call(&mut app, req).await
                            }
                        });
                        match acceptor {
                            Some(tls) => {
                                if let Ok(tls_stream) = tls.accept(stream).await {
                                    let _ = HyperBuilder::new(TokioExecutor::new())
                                        .serve_connection(TokioIo::new(tls_stream), service)
                                        .await;
                                }
                            }
                            None => {
                                let _ = HyperBuilder::new(TokioExecutor::new())
                                    .serve_connection(TokioIo::new(stream), service)
                                    .await;
                            }
                        }
                    });
                }
            }
        }
    });

    Ok(ServerHandle {
        local_addr,
        shutdown_tx: Some(shutdown_tx),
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
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self.err.code {
            ErrorCode::InvalidQuery | ErrorCode::TypeError | ErrorCode::UnknownField => {
                StatusCode::BAD_REQUEST
            }
            ErrorCode::Unauthenticated => StatusCode::UNAUTHORIZED,
            ErrorCode::Forbidden => StatusCode::FORBIDDEN,
            ErrorCode::NotFound => StatusCode::NOT_FOUND,
            ErrorCode::AlreadyExists | ErrorCode::Conflict => StatusCode::CONFLICT,
            ErrorCode::DeadlineExceeded => StatusCode::REQUEST_TIMEOUT,
            ErrorCode::ResourceLimit => StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::UnsupportedVersion | ErrorCode::UnsupportedFeature => {
                StatusCode::NOT_IMPLEMENTED
            }
            ErrorCode::StorageError
            | ErrorCode::Corruption
            | ErrorCode::UnknownCommit
            | ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        };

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

        (
            status,
            Json(ErrorResponse {
                code: self.err.code,
                message,
                request_id: self.request_id,
            }),
        )
            .into_response()
    }
}

fn api_err(err: VartaError) -> ApiError {
    ApiError {
        err,
        request_id: Uuid::new_v4().to_string(),
    }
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

async fn prometheus_metrics(State(state): State<AppState>) -> Response {
    let m = state.engine.metrics();
    let ready_val = u8::from(state.engine.is_ready());
    let body = format!(
        "# HELP vartadb_active_snapshots Current active MVCC reader snapshots\n\
         # TYPE vartadb_active_snapshots gauge\n\
         vartadb_active_snapshots {}\n\
         # HELP vartadb_latest_commit_seq Latest committed sequence number\n\
         # TYPE vartadb_latest_commit_seq gauge\n\
         vartadb_latest_commit_seq {}\n\
         # HELP vartadb_write_disabled Whether engine is write-disabled (1=disabled)\n\
         # TYPE vartadb_write_disabled gauge\n\
         vartadb_write_disabled {}\n\
         # HELP vartadb_shutting_down Whether engine is shutting down (1=shutting_down)\n\
         # TYPE vartadb_shutting_down gauge\n\
         vartadb_shutting_down {}\n\
         # HELP vartadb_ready Engine readiness (1=ready)\n\
         # TYPE vartadb_ready gauge\n\
         vartadb_ready {}\n",
        m.active_snapshots,
        m.latest_commit_seq,
        u8::from(m.write_disabled),
        u8::from(m.shutting_down),
        ready_val,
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
    Json(req): Json<LoginRequest>,
) -> std::result::Result<Json<LoginResponse>, ApiError> {
    let session = state
        .engine
        .authenticate(Credentials {
            username: req.username,
            password: SecretString::new(req.password),
        })
        .await
        .map_err(api_err)?;
    Ok(Json(LoginResponse {
        token: session.token().expose().to_string(),
        username: session.principal().username.clone(),
    }))
}

async fn oidc_login(
    State(state): State<AppState>,
    Json(req): Json<OidcLoginRequest>,
) -> std::result::Result<Json<LoginResponse>, ApiError> {
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let session = state
        .engine
        .authenticate_oidc(&req.token, now_unix)
        .await
        .map_err(api_err)?;
    Ok(Json(LoginResponse {
        token: session.token().expose().to_string(),
        username: session.principal().username.clone(),
    }))
}

async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<StatusCode, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    session.logout().map_err(api_err)?;
    Ok(StatusCode::NO_CONTENT)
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
) -> std::result::Result<Json<QueryResponse>, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let params = decode_params(&req.params, &state.limits).map_err(api_err)?;
    let out = session
        .query_with_language(&req.vql, params, map_proto_lang(req.language))
        .await
        .map_err(api_err)?;
    Ok(Json(encode_query_output(out)))
}

async fn begin_txn(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<Json<BeginTxnResponse>, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let id = session.begin_managed().map_err(api_err)?;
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
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let txn_id: TxnId = serde_json::from_value(serde_json::Value::String(id))
        .map_err(|_| api_err(VartaError::invalid_query("invalid transaction_id")))?;
    let params = decode_params(&req.params, &state.limits).map_err(api_err)?;
    let out = session
        .query_managed_with_language(txn_id, &req.vql, params, map_proto_lang(req.language))
        .await
        .map_err(api_err)?;
    Ok(Json(encode_query_output(out)))
}

async fn txn_commit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<CommitRequest>>,
) -> std::result::Result<Json<CommitResponse>, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let txn_id: TxnId = serde_json::from_value(serde_json::Value::String(id))
        .map_err(|_| api_err(VartaError::invalid_query("invalid transaction_id")))?;
    let seq = match body.and_then(|Json(b)| b.request_id) {
        Some(req_id) => session
            .commit_managed_idempotent(txn_id, &req_id)
            .await
            .map_err(api_err)?,
        None => session.commit_managed(txn_id).await.map_err(api_err)?,
    };
    Ok(Json(CommitResponse { commit_seq: seq }))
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
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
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
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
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
    let latest_seq = state.engine.metrics().latest_commit_seq;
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
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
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

async fn admin_checkpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<Json<CommitResponse>, ApiError> {
    let token = extract_bearer(&headers)?;
    let session = state.engine.authenticate_token(token).map_err(api_err)?;
    let seq = session.checkpoint().await.map_err(api_err)?;
    Ok(Json(CommitResponse { commit_seq: seq }))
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
