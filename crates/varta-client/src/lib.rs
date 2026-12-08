//! Asynchronous Rust client SDK for VartaDB (/v1).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use reqwest::Certificate;
use serde::de::DeserializeOwned;
use serde_json::Value as JsonValue;
use varta_protocol::{
    BeginTxnResponse, CommitResponse, ErrorResponse, LoginRequest, LoginResponse, QueryRequest,
    QueryResponse, StatusResponse,
};
use varta_types::{Result, VartaError};

/// Asynchronous TLS-first client for VartaDB `/v1`.
#[derive(Debug, Clone)]
pub struct VartaClient {
    base_url: String,
    http: reqwest::Client,
    token: Option<String>,
}

impl VartaClient {
    /// Connects to a VartaDB server using strict TLS certificate validation.
    /// Provide `ca_cert_pem` to trust a custom/self-signed CA certificate.
    pub fn connect(base_url: impl Into<String>, ca_cert_pem: Option<&[u8]>) -> Result<Self> {
        let mut builder = reqwest::Client::builder().use_rustls_tls();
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
        })
    }

    /// Sets the bearer token explicitly.
    pub fn set_token(&mut self, token: impl Into<String>) {
        self.token = Some(token.into());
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

    /// Executes a single VQL statement via `POST /v1/query`.
    pub async fn query(
        &self,
        vql: &str,
        params: BTreeMap<String, JsonValue>,
    ) -> Result<QueryResponse> {
        let token = self.require_token()?;
        let resp = self
            .http
            .post(format!("{}/v1/query", self.base_url))
            .bearer_auth(token)
            .json(&QueryRequest {
                vql: vql.to_string(),
                params,
            })
            .send()
            .await
            .map_err(map_reqwest_err)?;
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

    /// Executes a VQL statement inside an open transaction.
    pub async fn txn_query(
        &self,
        txn_id: &str,
        vql: &str,
        params: BTreeMap<String, JsonValue>,
    ) -> Result<QueryResponse> {
        let token = self.require_token()?;
        let resp = self
            .http
            .post(format!("{}/v1/transactions/{txn_id}/query", self.base_url))
            .bearer_auth(token)
            .json(&QueryRequest {
                vql: vql.to_string(),
                params,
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
