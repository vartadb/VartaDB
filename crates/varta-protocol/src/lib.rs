//! Versioned network request/response DTOs and canonical JSON transport encoding.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use varta_types::{
    from_canonical_json_str, to_canonical_json, ErrorCode, Limits, Result, Value, VartaError,
};

/// `POST /v1/auth/login` request payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// `POST /v1/auth/oidc` request payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcLoginRequest {
    pub token: String,
}

/// `POST /v1/auth/login` response payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginResponse {
    pub token: String,
    pub username: String,
}

/// Query language selector for `/v1/query` and `/v1/transactions/{id}/query`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueryLanguage {
    #[default]
    #[serde(rename = "vartaql", alias = "vql")]
    VartaQl,
    Sql,
}

/// `POST /v1/query` and `POST /v1/transactions/{id}/query` request payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryRequest {
    pub vql: String,
    #[serde(default)]
    pub params: BTreeMap<String, JsonValue>,
    #[serde(default)]
    pub language: QueryLanguage,
}

/// Decodes canonical JSON parameters into typed [`Value`]s.
pub fn decode_params(
    raw: &BTreeMap<String, JsonValue>,
    limits: &Limits,
) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        let s = serde_json::to_string(v)
            .map_err(|e| VartaError::invalid_query(format!("invalid param '{k}': {e}")))?;
        out.insert(k.clone(), from_canonical_json_str(&s, limits)?);
    }
    Ok(out)
}

/// Encodes a row map of [`Value`]s into canonical JSON.
pub fn encode_row(row: &BTreeMap<String, Value>) -> BTreeMap<String, JsonValue> {
    row.iter()
        .map(|(k, v)| (k.clone(), to_canonical_json(v)))
        .collect()
}

/// Unified query response payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QueryResponse {
    Rows {
        rows: Vec<BTreeMap<String, JsonValue>>,
        total_rows: usize,
    },
    Mutated {
        affected: usize,
    },
    Explain {
        plan: String,
    },
}

/// `POST /v1/transactions` response payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeginTxnResponse {
    pub transaction_id: String,
}

/// `POST /v1/transactions/{id}/commit` optional request payload (`M11-01`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommitRequest {
    #[serde(default)]
    pub request_id: Option<String>,
}

/// `POST /v1/transactions/{id}/commit` response payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitResponse {
    pub commit_seq: u64,
}

/// `GET /v1/idempotency/{request_id}` response payload (`M11-01`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdempotencyLookupResponse {
    pub request_id: String,
    pub commit_seq: Option<u64>,
}

/// Single Change Data Capture event DTO (`M11-03`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdcEventDto {
    pub seq: u64,
    pub collection: String,
    pub id: String,
    pub op: String,
    pub doc: Option<BTreeMap<String, JsonValue>>,
}

/// `GET /v1/cdc` response payload (`M11-03`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdcResponse {
    pub events: Vec<CdcEventDto>,
    pub latest_seq: u64,
}

/// `POST /v1/admin/users` request payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub password: String,
    pub grants: BTreeMap<String, Vec<String>>,
}

/// `GET /v1/health` and `GET /v1/ready` response payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub status: String,
    pub version: String,
}

/// Stable error response payload (redacts internal details).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub code: ErrorCode,
    pub message: String,
    pub request_id: String,
}
