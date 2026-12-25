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
    /// Optional negotiated dialect/language version (e.g. `"0.4"` default or `"0.2-legacy"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_version: Option<String>,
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

/// `POST /v1/transactions` optional request payload (`M15-G`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BeginTxnRequest {
    #[serde(default)]
    pub isolation_level: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sqlstate: Option<String>,
    pub message: String,
    pub request_id: String,
}

/// `GET /v1/capabilities` server capability advertisement (`GAP-02`, `GAP-06`, `Wave 65`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilitiesResponse {
    pub api_version: String,
    pub engine_version: String,
    #[serde(default)]
    pub engine_commit: String,
    pub languages: Vec<QueryLanguage>,
    pub catalog_discovery: bool,
    pub metrics: bool,
    pub cdc_stream: bool,
    pub max_result_rows: usize,
    #[serde(default)]
    pub admin_users_list: bool,
    #[serde(default)]
    pub admin_audit_read: bool,
    #[serde(default)]
    pub admin_backup_restore: bool,
    #[serde(default)]
    pub query_contracts: bool,
    #[serde(default)]
    pub guarded_mutations: bool,
    #[serde(default)]
    pub drop_collection: bool,
    #[serde(default)]
    pub multi_database: bool,
    #[serde(default)]
    pub default_vartaql_version: String,
    #[serde(default)]
    pub supported_vartaql_versions: Vec<String>,
    #[serde(default)]
    pub sql_compatibility_profile: String,
    #[serde(default)]
    pub serializable_isolation: bool,
    #[serde(default)]
    pub query_cancel: bool,
    #[serde(default)]
    pub active_queries: bool,
    #[serde(default)]
    pub liveness_telemetry: bool,
    #[serde(default)]
    pub sessions_management: bool,
    #[serde(default)]
    pub query_execution_stats: bool,
    #[serde(default)]
    pub sequence_management: bool,
    #[serde(default)]
    pub wal_gc_monitoring: bool,
    #[serde(default)]
    pub host_resource_metrics: bool,
    #[serde(default)]
    pub capabilities: BTreeMap<String, String>,
}

/// Public principal summary returned by `GET /v1/admin/users` (`GAP-06`, never exposes hashes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminUserDto {
    pub username: String,
    pub grants: BTreeMap<String, Vec<String>>,
}

/// `GET /v1/admin/users` response payload (`GAP-06`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminUsersResponse {
    pub users: Vec<AdminUserDto>,
}

/// Chained audit log entry returned by `GET /v1/admin/audit` (`GAP-06`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntryDto {
    pub seq: u64,
    pub actor: String,
    pub tenant_id: String,
    pub action: String,
    pub target: Option<String>,
    pub decision: String,
    pub request_id: String,
    pub outcome: String,
}

/// `GET /v1/admin/audit` response payload (`GAP-06`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminAuditResponse {
    pub chain_valid: bool,
    pub entries: Vec<AuditEntryDto>,
}

/// `POST /v1/admin/backup` request payload (`GAP-06`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRequest {
    pub backup_name: String,
    #[serde(default)]
    pub backup_key_hex: Option<String>,
    #[serde(default)]
    pub allow_unencrypted: bool,
}

/// `POST /v1/admin/backup` response payload (`GAP-06`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupResponse {
    pub backup_name: String,
    pub commit_seq: u64,
}

/// `POST /v1/admin/restore` request payload (`GAP-06`, always restores to an isolated target).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreRequest {
    pub backup_name: String,
    pub target_name: String,
    #[serde(default)]
    pub backup_key_hex: Option<String>,
    #[serde(default)]
    pub target_key_hex: Option<String>,
    #[serde(default)]
    pub allow_unencrypted: bool,
}

/// `POST /v1/admin/restore` response payload (`GAP-06`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreResponse {
    pub target_name: String,
    pub commit_seq: u64,
}

/// `POST /v1/contracts` request payload (`GAP-04`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterContractRequest {
    pub source: String,
    pub version: u32,
}

/// Public typed contract summary (`GAP-04`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractInfoDto {
    pub name: String,
    pub version: u32,
    pub language: QueryLanguage,
    pub effect: String,
    pub access: String,
    pub max_rows: usize,
    pub timeout_ms: u64,
}

/// `GET /v1/contracts` response payload (`GAP-04`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractsListResponse {
    pub contracts: Vec<ContractInfoDto>,
}

/// `POST /v1/contracts/{name}/{version}/execute` request payload (`GAP-04`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecuteContractRequest {
    #[serde(default)]
    pub params: BTreeMap<String, JsonValue>,
}

/// `POST /v1/contracts/{name}/{version}/execute` response payload (`GAP-04`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractExecuteResponse {
    pub contract_name: String,
    pub contract_version: u32,
    pub output: QueryResponse,
    pub audit_fingerprint: String,
    pub elapsed_ms: u64,
    pub scanned_rows: usize,
    pub returned_rows: usize,
}

/// `POST /v1/mutations/register` request payload (`GAP-05`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterGuardedMutationRequest {
    pub source: String,
    pub version: u32,
}

/// `POST /v1/mutations/policy/{collection}` request payload (`GAP-05`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetCollectionGuardRequest {
    pub required: bool,
}

/// `POST /v1/mutations/{name}/{version}/preview` request payload (`GAP-05`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreviewGuardedMutationRequest {
    #[serde(default)]
    pub params: BTreeMap<String, JsonValue>,
}

/// Redacted diff sample item returned by `/v1/mutations/.../preview` (`GAP-05`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewDiffItemDto {
    pub id: String,
    pub redacted_doc: BTreeMap<String, JsonValue>,
}

/// `POST /v1/mutations/{name}/{version}/preview` response payload (`GAP-05`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewGuardedResponse {
    pub preview_id: String,
    pub intent_name: String,
    pub intent_version: u32,
    pub collection: String,
    pub affected_count: usize,
    pub sample_diffs: Vec<PreviewDiffItemDto>,
    pub collection_epoch: u64,
    pub catalog_version: u64,
    pub expires_at_unix_ms: u64,
    pub requires_approval: bool,
}

/// `POST /v1/mutations/previews/{preview_id}/execute` request payload (`GAP-05`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecuteGuardedMutationRequest {
    #[serde(default)]
    pub params: BTreeMap<String, JsonValue>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// `POST /v1/mutations/previews/{preview_id}/execute` response payload (`GAP-05`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteGuardedResponse {
    pub preview_id: String,
    pub intent_name: String,
    pub intent_version: u32,
    pub affected: usize,
    pub commit_seq: u64,
    pub replayed_idempotency: bool,
    pub audit_fingerprint: String,
}

/// Field metadata returned by `GET /v1/catalog` (`GAP-01`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogFieldDto {
    pub name: String,
    pub field_type: String,
    pub required: bool,
    pub nullable: bool,
}

/// Index metadata returned by `GET /v1/catalog` (`GAP-01`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogIndexDto {
    pub name: String,
    pub fields: Vec<String>,
    pub unique: bool,
    pub online_ready: bool,
}

/// Collection metadata returned by `GET /v1/catalog` (`GAP-01`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogCollectionDto {
    pub name: String,
    pub strict: bool,
    pub schema_version: Option<u32>,
    pub fields: Vec<CatalogFieldDto>,
    pub indexes: Vec<CatalogIndexDto>,
}

/// `GET /v1/catalog` response payload (`GAP-01`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogResponse {
    pub catalog_version: u64,
    pub collections: Vec<CatalogCollectionDto>,
}

/// Summary of an isolated database managed by `varta-server` (`GAP-09`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseInfoDto {
    pub name: String,
    pub is_default: bool,
    pub collection_count: usize,
    pub commit_seq: u64,
    pub ready: bool,
}

/// `GET /v1/databases` response payload (`GAP-09`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabasesListResponse {
    pub databases: Vec<DatabaseInfoDto>,
}

/// `POST /v1/databases` request payload (`GAP-09`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateDatabaseRequest {
    pub name: String,
}

/// Read-only sequence & identity catalog entry returned by `GET /v1/sequences` (`Wave 65`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceInfoDto {
    pub sequence_id: u64,
    pub generation: u64,
    pub database: String,
    pub schema: String,
    pub name: String,
    pub owner: String,
    pub owner_table: Option<String>,
    pub owner_column: Option<String>,
    pub is_identity: bool,
    pub start: i64,
    pub increment: i64,
    pub min_value: i64,
    pub max_value: i64,
    pub cycle: bool,
    pub last_persisted_value: Option<i64>,
    pub is_called: bool,
    pub exhausted: bool,
}

/// Paginated `GET /v1/sequences` response payload (`Wave 65`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequencesListResponse {
    pub sequences: Vec<SequenceInfoDto>,
    pub next_cursor: Option<String>,
}

/// Bounded redacted query fingerprint stats entry returned by `GET /v1/stats/queries` (`Wave 65`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryStatEntryDto {
    pub fingerprint_sha256: String,
    pub normalized_sql_redacted: String,
    pub language: String,
    pub calls: u64,
    pub errors: u64,
    pub cancellations: u64,
    pub total_time_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub rows_returned_total: u64,
}

/// `GET /v1/stats/queries` response payload (`Wave 65`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryStatsResponse {
    pub window_started_at_ms: u64,
    pub overflow_evicted_count: u64,
    pub entries: Vec<QueryStatEntryDto>,
}

/// Read-only storage, WAL, checkpoint, and MVCC GC metadata returned by `GET /v1/admin/wal-gc` (`Wave 65`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WalGcResponse {
    pub database: String,
    pub durability_mode: String,
    pub encryption_enabled: bool,
    pub checkpoint_format_version: u16,
    pub checkpoint_generation: u64,
    pub checkpoint_chunked: bool,
    pub current_commit_seq: u64,
    pub last_checkpoint_seq: u64,
    pub last_checkpoint_epoch_ms: u64,
    pub last_checkpoint_duration_ms: Option<f64>,
    pub checkpoints_completed: u64,
    pub checkpoint_in_flight: bool,
    pub wal_logical_bytes: u64,
    pub wal_retained_min_seq: u64,
    pub wal_reclaim_lag_seqs: u64,
    pub wal_segments_count: u64,
    pub mvcc_oldest_active_snapshot_seq: Option<u64>,
    pub mvcc_min_retained_seq: u64,
    pub mvcc_reclaimable_versions_est: Option<u64>,
    pub gc_runs_completed: u64,
    pub gc_versions_reclaimed: u64,
}
