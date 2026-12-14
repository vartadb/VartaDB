//! Asynchronous Rust client SDK for VartaDB (/v1).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::Certificate;
use serde::de::DeserializeOwned;
use serde_json::Value as JsonValue;
use varta_protocol::{
    BeginTxnResponse, CapabilitiesResponse, CatalogResponse, CdcResponse, CommitResponse,
    DatabasesListResponse, ErrorResponse, LoginRequest, LoginResponse, OidcLoginRequest,
    QueryLanguage, QueryRequest, QueryResponse, StatusResponse,
};
use varta_types::{Result, VartaError};

/// Asynchronous TLS-first client for VartaDB `/v1`.
#[derive(Debug, Clone)]
pub struct VartaClient {
    base_url: String,
    http: reqwest::Client,
    token: Option<String>,
    database: Option<String>,
}

impl VartaClient {
    /// Connects to a VartaDB server using strict TLS certificate validation.
    /// Provide `ca_cert_pem` to trust a custom/self-signed CA certificate.
    pub fn connect(base_url: impl Into<String>, ca_cert_pem: Option<&[u8]>) -> Result<Self> {
        Self::connect_with_timeout(base_url, ca_cert_pem, None)
    }

    /// Connects to a VartaDB server with an optional request timeout (`S10`).
    pub fn connect_with_timeout(
        base_url: impl Into<String>,
        ca_cert_pem: Option<&[u8]>,
        timeout: Option<Duration>,
    ) -> Result<Self> {
        let mut builder = reqwest::Client::builder().use_rustls_tls();
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }
        if let Some(pem) = ca_cert_pem {
            let cert = Certificate::from_pem(pem).map_err(|e| {
                VartaError::invalid_query(format!("invalid CA certificate PEM: {e}"))
            })?;
            builder = builder.add_root_certificate(cert);
        }
        let http = builder
            .build()
            .map_err(|e| VartaError::internal(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            http,
            token: None,
            database: None,
        })
    }

    /// Sets the bearer token explicitly.
    pub fn set_token(&mut self, token: impl Into<String>) {
        self.token = Some(token.into());
    }

    /// Selects the target database for subsequent queries and catalog calls (`X-VartaDB-Database`).
    pub fn set_database(&mut self, database: Option<String>) {
        self.database = database;
    }

    /// Returns the currently selected database name, if any.
    pub fn current_database(&self) -> Option<&str> {
        self.database.as_deref()
    }

    /// Checks `GET /v1/health`.
    pub async fn health(&self) -> Result<StatusResponse> {
        let resp = self
            .http
            .get(format!("{}/v1/health", self.base_url))
            .send()
            .await
            .map_err(map_reqwest_err)?;
        decode_response(resp).await
    }

    /// Checks `GET /v1/ready`.
    pub async fn ready(&self) -> Result<StatusResponse> {
        let resp = self
            .http
            .get(format!("{}/v1/ready", self.base_url))
            .send()
            .await
            .map_err(map_reqwest_err)?;
        decode_response(resp).await
    }

    /// Queries `GET /v1/capabilities` for language/version and feature negotiation (`LS18`).
    pub async fn capabilities(&self) -> Result<CapabilitiesResponse> {
        let resp = self
            .http
            .get(format!("{}/v1/capabilities", self.base_url))
            .send()
            .await
            .map_err(map_reqwest_err)?;
        decode_response(resp).await
    }

    /// Lists databases via `GET /v1/databases`.
    pub async fn databases(&self) -> Result<DatabasesListResponse> {
        let token = self.require_token()?;
        let resp = self
            .http
            .get(format!("{}/v1/databases", self.base_url))
            .bearer_auth(token)
            .send()
            .await
            .map_err(map_reqwest_err)?;
        decode_response(resp).await
    }

    /// Fetches the active database catalog via `GET /v1/catalog`.
    pub async fn catalog(&self) -> Result<CatalogResponse> {
        let token = self.require_token()?;
        let mut req = self
            .http
            .get(format!("{}/v1/catalog", self.base_url))
            .bearer_auth(token);
        if let Some(ref db) = self.database {
            req = req.header("X-VartaDB-Database", db);
        }
        let resp = req.send().await.map_err(map_reqwest_err)?;
        decode_response(resp).await
    }

    /// Authenticates via `POST /v1/auth/login` and stores the returned bearer token.
    pub async fn login(&mut self, username: &str, password: &str) -> Result<LoginResponse> {
        let resp = self
            .http
            .post(format!("{}/v1/auth/login", self.base_url))
            .json(&LoginRequest {
                username: username.to_string(),
                password: password.to_string(),
            })
            .send()
            .await
            .map_err(map_reqwest_err)?;
        let out: LoginResponse = decode_response(resp).await?;
        self.token = Some(out.token.clone());
        Ok(out)
    }

    /// Authenticates via `POST /v1/auth/oidc` and stores the returned bearer token.
    pub async fn login_oidc(&mut self, oidc_jwt: &str) -> Result<LoginResponse> {
        let resp = self
            .http
            .post(format!("{}/v1/auth/oidc", self.base_url))
            .json(&OidcLoginRequest {
                token: oidc_jwt.to_string(),
            })
            .send()
            .await
            .map_err(map_reqwest_err)?;
        let out: LoginResponse = decode_response(resp).await?;
        self.token = Some(out.token.clone());
        Ok(out)
    }

    /// Fetches Change Data Capture events via `GET /v1/cdc`.
    pub async fn cdc(&self, after_seq: u64, limit: usize) -> Result<CdcResponse> {
        let token = self.require_token()?;
        let resp = self
            .http
            .get(format!(
                "{}/v1/cdc?after_seq={after_seq}&limit={limit}",
                self.base_url
            ))
            .bearer_auth(token)
            .send()
            .await
            .map_err(map_reqwest_err)?;
        decode_response(resp).await
    }

    /// Logs out via `POST /v1/auth/logout` and clears the local token.
    pub async fn logout(&mut self) -> Result<()> {
        let token = self.require_token()?;
        let resp = self
            .http
            .post(format!("{}/v1/auth/logout", self.base_url))
            .bearer_auth(token)
            .send()
            .await
            .map_err(map_reqwest_err)?;
        if !resp.status().is_success() {
            return Err(decode_error(resp).await);
        }
        self.token = None;
        Ok(())
    }

    /// Executes a single VartaQL statement via `POST /v1/query`.
    pub async fn query(
        &self,
        vql: &str,
        params: BTreeMap<String, JsonValue>,
    ) -> Result<QueryResponse> {
        self.query_with_language(vql, params, QueryLanguage::VartaQl)
            .await
    }

    /// Executes a single statement in the specified [`QueryLanguage`] via `POST /v1/query`.
    pub async fn query_with_language(
        &self,
        query: &str,
        params: BTreeMap<String, JsonValue>,
        language: QueryLanguage,
    ) -> Result<QueryResponse> {
        self.query_with_version(query, params, language, None).await
    }

    /// Executes a single statement with explicit negotiated `language_version` via `POST /v1/query`.
    pub async fn query_with_version(
        &self,
        query: &str,
        params: BTreeMap<String, JsonValue>,
        language: QueryLanguage,
        language_version: Option<&str>,
    ) -> Result<QueryResponse> {
        let token = self.require_token()?;
        let mut req = self
            .http
            .post(format!("{}/v1/query", self.base_url))
            .bearer_auth(token)
            .json(&QueryRequest {
                vql: query.to_string(),
                params,
                language,
                language_version: language_version.map(ToString::to_string),
            });
        if let Some(ref db) = self.database {
            req = req.header("X-VartaDB-Database", db);
        }
        let resp = req.send().await.map_err(map_reqwest_err)?;
        decode_response(resp).await
    }

    /// Begins a server-managed transaction via `POST /v1/transactions`.
    pub async fn begin_transaction(&self) -> Result<String> {
        let token = self.require_token()?;
        let resp = self
            .http
            .post(format!("{}/v1/transactions", self.base_url))
            .bearer_auth(token)
            .send()
            .await
            .map_err(map_reqwest_err)?;
        let out: BeginTxnResponse = decode_response(resp).await?;
        Ok(out.transaction_id)
    }

    /// Begins a server-managed transaction with explicit isolation (`"snapshot_isolation"` or `"serializable"`).
    pub async fn begin_transaction_with_isolation(&self, isolation_level: &str) -> Result<String> {
        let token = self.require_token()?;
        let req = varta_protocol::BeginTxnRequest {
            isolation_level: Some(isolation_level.to_string()),
        };
        let resp = self
            .http
            .post(format!("{}/v1/transactions", self.base_url))
            .bearer_auth(token)
            .json(&req)
            .send()
            .await
            .map_err(map_reqwest_err)?;
        let out: BeginTxnResponse = decode_response(resp).await?;
        Ok(out.transaction_id)
    }

    /// Executes a VartaQL statement inside an open transaction.
    pub async fn txn_query(
        &self,
        txn_id: &str,
        vql: &str,
        params: BTreeMap<String, JsonValue>,
    ) -> Result<QueryResponse> {
        self.txn_query_with_language(txn_id, vql, params, QueryLanguage::VartaQl)
            .await
    }

    /// Executes a statement in the specified [`QueryLanguage`] inside an open transaction.
    pub async fn txn_query_with_language(
        &self,
        txn_id: &str,
        query: &str,
        params: BTreeMap<String, JsonValue>,
        language: QueryLanguage,
    ) -> Result<QueryResponse> {
        self.txn_query_with_version(txn_id, query, params, language, None)
            .await
    }

    /// Executes a statement with explicit negotiated `language_version` inside an open transaction.
    pub async fn txn_query_with_version(
        &self,
        txn_id: &str,
        query: &str,
        params: BTreeMap<String, JsonValue>,
        language: QueryLanguage,
        language_version: Option<&str>,
    ) -> Result<QueryResponse> {
        let token = self.require_token()?;
        let resp = self
            .http
            .post(format!("{}/v1/transactions/{txn_id}/query", self.base_url))
            .bearer_auth(token)
            .json(&QueryRequest {
                vql: query.to_string(),
                params,
                language,
                language_version: language_version.map(ToString::to_string),
            })
            .send()
            .await
            .map_err(map_reqwest_err)?;
        decode_response(resp).await
    }

    /// Commits a server-managed transaction.
    pub async fn commit_transaction(&self, txn_id: &str) -> Result<u64> {
        let token = self.require_token()?;
        let resp = self
            .http
            .post(format!("{}/v1/transactions/{txn_id}/commit", self.base_url))
            .bearer_auth(token)
            .send()
            .await
            .map_err(map_reqwest_err)?;
        let out: CommitResponse = decode_response(resp).await?;
        Ok(out.commit_seq)
    }

    /// Rolls back a server-managed transaction.
    pub async fn rollback_transaction(&self, txn_id: &str) -> Result<()> {
        let token = self.require_token()?;
        let resp = self
            .http
            .post(format!(
                "{}/v1/transactions/{txn_id}/rollback",
                self.base_url
            ))
            .bearer_auth(token)
            .send()
            .await
            .map_err(map_reqwest_err)?;
        if !resp.status().is_success() {
            return Err(decode_error(resp).await);
        }
        Ok(())
    }

    fn require_token(&self) -> Result<&str> {
        self.token
            .as_deref()
            .ok_or_else(|| VartaError::unauthenticated("client is not authenticated"))
    }
}

fn map_reqwest_err(e: reqwest::Error) -> VartaError {
    if e.is_timeout() {
        return VartaError::deadline_exceeded(format!("request timed out: {e}"));
    }
    VartaError::storage_error(format!("HTTP/TLS transport error: {e}"))
}

async fn decode_response<T: DeserializeOwned>(resp: reqwest::Response) -> Result<T> {
    if resp.status().is_success() {
        resp.json::<T>()
            .await
            .map_err(|e| VartaError::internal(format!("invalid server JSON response: {e}")))
    } else {
        Err(decode_error(resp).await)
    }
}

async fn decode_error(resp: reqwest::Response) -> VartaError {
    let status = resp.status();
    if let Ok(err) = resp.json::<ErrorResponse>().await {
        return VartaError::new(err.code, err.message);
    }
    VartaError::internal(format!("server returned HTTP {status}"))
}
