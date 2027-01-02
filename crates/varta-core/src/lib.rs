//! Embedded engine, session, and transaction facade for VartaDB.

#![forbid(unsafe_code)]

pub mod cdc;
pub mod contracts;
pub mod governor;
pub mod guarded_mutations;
mod info_schema;
pub mod liveness;
pub mod query_registry;
pub mod session_registry;
pub mod varta_undo;

pub use cdc::{
    decode_cdc_offsets_bytes, decode_cdc_segment_bytes, CdcBackpressurePolicy, CdcConfig,
    CdcConsumerOffset, CdcDurabilityMode, CdcEvent, CdcGap, CdcOp, CdcPollResult, CdcStats,
    CdcStore,
};
pub use contracts::{
    parse_vql_contract_def, ContractAccess, ContractDeliveryMode, ContractExecutionResult,
    ContractExecutionStats, ContractFieldSpec, PolicyLimits, ProvisionalStreamEvent,
    QueryContractDef, RegisteredContractInfo,
};
pub use governor::{
    AdmissionController, AdmissionPermit, GovernorConfig, GovernorMetrics, MemoryBudgetTracker,
    MemoryReservation, PressureLevel, ResourceGovernor, ResourcePressureMonitor, WorkloadClass,
};
pub use guarded_mutations::{
    parse_vql_guarded_mutation, GuardedMutationDef, GuardedMutationOutcome, MutationGuard,
    PreviewDiffItem, PreviewResult,
};
pub use liveness::{EngineLivenessSnapshot, LivenessConfig, LivenessState};
pub use query_registry::{
    ActiveQueryGuard, ActiveQueryInfo, ActiveQueryRegistry, CancelOutcome, QueryLifecycleState,
};
pub use session_registry::{
    redact_query_preview, SessionCallerContext, SessionGuard, SessionId, SessionMetadata,
    SessionProtocol, SessionRegistration, SessionRegistry, SessionRegistryConfig, SessionState,
    SessionTerminationHook, TerminateSessionOutcome, TerminationReason, DEFAULT_MAX_PREVIEW_CHARS,
    DEFAULT_MAX_SESSIONS_PER_PROTOCOL, DEFAULT_MAX_SESSIONS_PER_TENANT, DEFAULT_MAX_TOTAL_SESSIONS,
};
pub use varta_observability_proto::MetricRegistry;
pub use varta_query::{CancelToken, PositionalRows};
pub use varta_undo::{UndoConflict, UndoOpKind, UndoOpPreview, UndoOutcome, UndoPreview};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use uuid::Uuid;
pub use varta_catalog::RuleDef;
use varta_catalog::{Catalog, CollectionSchema};
use varta_ir::{
    is_virtual_catalog_name, lower_vql, validate_ir_scope, EnsureTarget, IrQuery, IrStage,
    IrStatement,
};
use varta_query::planner::AllowAllAuthorizer;
use varta_query::{
    eval_row_check, execute_in_txn, execute_in_txn_positional, execute_in_txn_with_info_schema,
    plan_ir_statement, plan_ir_statement_with_options, BoundExpr, ExecutionLimits, Params,
    PhysicalPlan, QueryAction, QueryAuthorizer, QueryOutput,
};
use varta_security::{
    read_security_catalog_marker, AeadCipher, AuditConfig, AuditDurabilityMode, AuditStats,
    AuditSyncPolicy, AuthToken, ChainedAuditEntry, ChainedAuditLog, Credentials, EncryptionKey,
    LoadedSecurityCatalog, OidcConfig, OidcVerifier, Permission, PersistedOidcState,
    PersistedRowFieldPolicy, PersistedTenancyState, PersistedTenantQuota, Principal,
    RowFieldPolicy, SecretString, SecurityCatalogExtendedState, SecurityConfig, SecurityManager,
    TenantManager, TenantQueryGuard, TenantQuota, SECURITY_CATALOG_V1_MARKER_BYTES,
    SECURITY_CATALOG_V2_FORMAT_VERSION, SECURITY_CATALOG_V2_MARKER_BYTES,
};
pub use varta_sql::SqlDialect;
use varta_sql::{parse_sql_to_ir, parse_sql_to_ir_with_dialect};
use varta_storage::format::{
    decode_frame, encode_frame, encode_frame_with_version, FrameRead, FORMAT_VERSION,
    FORMAT_VERSION_V2, MAGIC_CHECKPOINT, MAGIC_MANIFEST,
};
use varta_storage::platform::{atomic_write_and_replace, validate_safe_path};
use varta_storage::{
    peek_manifest_version, read_backup_manifest_v2, read_chunked_live_checkpoint_stream,
    stream_decode_checkpoint_json, stream_pitr_wal_restore_by_commit_seq_from_floor,
    stream_pitr_wal_restore_from_floor, stream_pitr_wal_restore_full_from_floor,
    stream_wal_archive_after_seq, validate_checkpoint_json_meta_streaming,
    validate_checkpoint_json_seq_streaming, write_backup_manifest_v2, BackupManifestV2,
    CheckpointBranch, CheckpointVersionEntry, ChunkedBackupReader, ChunkedBackupWriter, DiskConfig,
    DiskJournal, Failpoint, GroupCommitStats, GroupCommitter, HybridBlockCache, HybridCacheConfig,
    HybridCacheStats, Manifest, SegmentReader, SegmentRecord, SegmentWriteOptions, SegmentWriter,
    StorageOp, StreamedCheckpointMeta, WalArchiveSummary, WalEntry, BACKUP_FORMAT_CHUNKED_V2,
    DEFAULT_BACKUP_CHUNK_BYTES,
};
pub use varta_txn::{BranchDiffEntry, BranchMeta, IsolationLevel, SsiStats};
use varta_txn::{
    CommitPersistenceError, CommitSeq, DurabilityHook, Transaction, TransactionManager, TxnConfig,
    TxnId, WalRecord,
};
use varta_types::{Limits, RecordId, Result, Value, VartaError};
use varta_vql::{
    format_statement, parse_statement, parse_statement_with_dialect, Expr, VartaqlDialect,
    VqlLimits,
};

/// Canonical default VartaQL language version (`LS18`).
pub const DEFAULT_VARTAQL_VERSION: &str = "0.4";
/// Opt-in negotiated legacy VartaQL compatibility version (`LS03`, `LS18`).
pub const LEGACY_VARTAQL_VERSION: &str = "0.2-legacy";
/// Supported SQL compatibility profile (`LS16`, `LS18`).
pub const SQL_COMPATIBILITY_PROFILE: &str = "S1/S2";

/// Query language selector for [`Session`] and [`SessionTransaction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueryLanguage {
    #[default]
    VartaQl,
    Sql,
}

/// Resolves an optional negotiated `language_version` for `language`, failing closed with
/// [`varta_types::ErrorCode::UnsupportedVersion`] on unknown versions (`LS03`, `LS18`).
pub fn resolve_language_version(
    language: QueryLanguage,
    language_version: Option<&str>,
) -> Result<VartaqlDialect> {
    match language {
        QueryLanguage::VartaQl => match language_version.map(str::trim) {
            None | Some("0.4") | Some("v0.4") => Ok(VartaqlDialect::V0_4),
            Some("0.2-legacy") | Some("0.2") | Some("v0.2") | Some("v0.2-legacy") => {
                Ok(VartaqlDialect::V0_2Legacy)
            }
            Some(other) => Err(VartaError::unsupported(format!(
                "unsupported VartaQL language_version '{other}' (supported: '0.4', '0.2-legacy')"
            ))),
        },
        QueryLanguage::Sql => match language_version.map(|s| s.trim().to_ascii_lowercase()) {
            None => Ok(VartaqlDialect::V0_4),
            Some(ref v) if matches!(v.as_str(), "s1" | "s2" | "s1/s2") => Ok(VartaqlDialect::V0_4),
            Some(other) => Err(VartaError::unsupported(format!(
                "unsupported SQL language_version '{other}' (supported profile: 'S1/S2')"
            ))),
        },
    }
}

/// Validates and canonicalizes a single VartaQL statement into VartaQL `v0.4` format (`LS03`, `LS18`).
///
/// When `source_version` is `Some("0.2-legacy")`, legacy `.limit`/`.group_by`/`.agg` stage aliases
/// are migrated to canonical `.take`/`.group`/`.aggregate` **only** if stage order and post-projection
/// visibility are semantically equivalent to VartaQL `v0.4` ordered pipelines.
pub fn format_and_validate_vartaql(
    input: &str,
    source_version: Option<&str>,
    limits: &VqlLimits,
) -> Result<String> {
    let dialect = resolve_language_version(QueryLanguage::VartaQl, source_version)?;
    let stmt = parse_statement_with_dialect(input, dialect, limits)?;
    let ir = lower_vql(&stmt);
    validate_ir_scope(&ir)?;
    let formatted = format_statement(&stmt);
    let reparsed = parse_statement(&formatted, limits)?;
    validate_ir_scope(&lower_vql(&reparsed))?;
    Ok(formatted)
}

pub(crate) fn parse_to_ir(
    input: &str,
    language: QueryLanguage,
    limits: &VqlLimits,
) -> Result<IrStatement> {
    parse_to_ir_versioned(input, language, None, limits)
}

fn parse_to_ir_versioned(
    input: &str,
    language: QueryLanguage,
    language_version: Option<&str>,
    limits: &VqlLimits,
) -> Result<IrStatement> {
    parse_to_ir_versioned_with_sql_dialect(
        input,
        language,
        language_version,
        SqlDialect::Native,
        limits,
    )
}

fn parse_to_ir_versioned_with_sql_dialect(
    input: &str,
    language: QueryLanguage,
    language_version: Option<&str>,
    sql_dialect: SqlDialect,
    limits: &VqlLimits,
) -> Result<IrStatement> {
    let dialect = resolve_language_version(language, language_version)?;
    match language {
        QueryLanguage::VartaQl => Ok(lower_vql(&parse_statement_with_dialect(
            input, dialect, limits,
        )?)),
        QueryLanguage::Sql => parse_sql_to_ir_with_dialect(input, limits, sql_dialect),
    }
}

/// Returns declared output column names in source order for a SQL `SELECT` query
/// (empty for `SELECT *`, non-query statements, or parse errors).
pub fn sql_select_column_order(input: &str, sql_dialect: SqlDialect) -> Vec<String> {
    let Ok(IrStatement::Query(q)) =
        parse_sql_to_ir_with_dialect(input, &VqlLimits::default(), sql_dialect)
    else {
        return Vec::new();
    };
    let mut order = Vec::new();
    for stage in q.stages.iter().rev() {
        if let IrStage::Project(items) = stage {
            for item in items {
                if item.output_name == "*" {
                    return Vec::new();
                }
                order.push(item.output_name.clone());
            }
            break;
        }
    }
    order
}

/// Storage durability mode for [`Engine`].
#[derive(Debug, Clone)]
pub enum DurabilityMode {
    Memory,
    Disk {
        data_dir: PathBuf,
        disk_config: DiskConfig,
    },
}

/// Autonomous storage lifecycle configuration for [`Engine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleConfig {
    pub auto_maintenance: bool,
    pub checkpoint_wal_bytes_threshold: u64,
    pub maintenance_interval_ms: u64,
    pub gc_min_interval_ms: u64,
    /// When true (and group_commit is disabled), uses a short consistency barrier +
    /// pinned MVCC snapshot + sequence-bounded WAL reclamation instead of holding
    /// `checkpoint_write_gate` across serialization and checkpoint fsync (`Wave 18`).
    pub concurrent_checkpoint: bool,
}

impl Default for LifecycleConfig {
    fn default() -> Self {
        Self {
            auto_maintenance: true,
            checkpoint_wal_bytes_threshold: 16 * 1024 * 1024,
            maintenance_interval_ms: 1000,
            gc_min_interval_ms: 500,
            concurrent_checkpoint: true,
        }
    }
}

/// Configuration for opening an [`Engine`].
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub durability: DurabilityMode,
    pub limits: Limits,
    pub txn_config: TxnConfig,
    pub exec_limits: ExecutionLimits,
    pub vql_limits: VqlLimits,
    pub security_config: SecurityConfig,
    pub max_managed_txns: usize,
    pub audit_config: Option<AuditConfig>,
    pub cdc_config: Option<CdcConfig>,
    pub lifecycle_config: LifecycleConfig,
    pub governor_config: GovernorConfig,
    /// When `true`, persists `SecurityManager` identities/RBAC/disabled state, tenancy mappings,
    /// row/field policies, and OIDC config/role grants in an AEAD-sealed `VDBSECC2`
    /// `security_catalog.vdb` (`ADR-0027`, `ADR-0039`). Existing databases with
    /// `security_catalog.vdb` or `security_catalog.initialized` always load fail-closed
    /// regardless of this flag.
    pub durable_security_catalog: bool,
    /// When `true`, `VDBSECC2` persists OIDC `issuer`, `audience`, and `role_grants` while
    /// omitting `hmac_secret` from disk (`ADR-0039`). Reopen/restore fails closed on OIDC login
    /// until [`Engine::supply_oidc_hmac_secret`] or [`Engine::configure_oidc`] provides the secret.
    pub oidc_secret_external_only: bool,
}

pub const SECURITY_CATALOG_FILE: &str = "security_catalog.vdb";
pub const SECURITY_CATALOG_INIT_MARKER: &str = "security_catalog.initialized";
const MAX_EPHEMERAL_OIDC_CLAIMS: usize = 65_536;

fn path_exists_or_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Safely removes stale temporary security-catalog staging files left behind by prior `SIGKILL`
/// crashes (`W71-HYG-01`). Only invoked strictly AFTER `DirectoryLock` is held and the
/// authoritative `security_catalog.vdb` has been AEAD-validated and loaded. Never follows
/// symlinks and never removes directories.
fn sweep_stale_security_catalog_temps(data_dir: &Path) {
    let Ok(entries) = fs::read_dir(data_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let is_sec_tmp = name_str.starts_with(".security_catalog.vdb.tmp.")
            || name_str == "security_catalog.init.tmp";
        if !is_sec_tmp {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_file() {
            if let Err(err) = fs::remove_file(&path) {
                tracing::warn!(
                    target: "varta_audit",
                    event = "security_catalog_tmp_sweep_failed",
                    path = %path.display(),
                    error = %err,
                    "failed to remove stale security catalog temp file"
                );
            }
        }
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            durability: DurabilityMode::Memory,
            limits: Limits::default(),
            txn_config: TxnConfig::default(),
            exec_limits: ExecutionLimits::default(),
            vql_limits: VqlLimits::default(),
            security_config: SecurityConfig::default(),
            max_managed_txns: 256,
            audit_config: None,
            cdc_config: None,
            lifecycle_config: LifecycleConfig::default(),
            governor_config: GovernorConfig::default(),
            durable_security_catalog: false,
            oidc_secret_external_only: false,
        }
    }
}

/// Maximum number of committed `request_id -> CommitSeq` idempotency markers retained in
/// memory and persisted in checkpoints (`W22-A2-FINDING-01`, `OD-P3-W24-001` A3).
/// Evicts lowest `commit_seq` entries in `O(log N)` when capacity or byte budget is exceeded.
pub const MAX_IDEMPOTENCY_MARKERS: usize = 100_000;

/// Maximum byte length allowed for a client `request_id` (`OD-P3-W24-001` A3).
pub const MAX_REQUEST_ID_LEN: usize = 256;

/// Approximate memory/checkpoint byte budget for retained idempotency entries (`OD-P3-W24-001` A3).
pub const MAX_IDEMPOTENCY_BYTES: usize = 32 * 1024 * 1024;

/// Observability snapshot for bounded idempotency tracking (`OD-P3-W24-001` A3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdempotencyMetrics {
    pub utilization_count: usize,
    pub utilization_bytes: usize,
    pub evictions: u64,
    pub duplicate_hits: u64,
    pub payload_conflicts: u64,
}

fn scoped_request_key(tenant_id: &str, request_id: &str) -> String {
    if tenant_id == "default" {
        request_id.to_string()
    } else {
        format!("tenant:{tenant_id}:{request_id}")
    }
}

fn validate_request_id(request_id: &str) -> Result<()> {
    if request_id.is_empty() {
        return Err(VartaError::invalid_query("request_id must not be empty"));
    }
    if request_id.len() > MAX_REQUEST_ID_LEN {
        return Err(VartaError::invalid_query(format!(
            "request_id length {} exceeds MAX_REQUEST_ID_LEN ({MAX_REQUEST_ID_LEN})",
            request_id.len()
        )));
    }
    Ok(())
}

#[derive(Debug, Default)]
struct IdempotencyStore {
    map: BTreeMap<String, CommitSeq>,
    fingerprints: BTreeMap<String, String>,
    /// Eviction order sorted by `(commit_seq, scoped_key)` for `O(log N)` eviction at 100k+.
    order: BTreeSet<(CommitSeq, String)>,
    bytes: usize,
    evictions: u64,
    duplicate_hits: u64,
    payload_conflicts: u64,
}

type IdempotencySnapshot = (Vec<(String, u64)>, Vec<(String, String)>);

impl IdempotencyStore {
    fn entry_bytes(key: &str, fp: Option<&str>) -> usize {
        key.len()
            .saturating_add(fp.map_or(0, str::len))
            .saturating_add(std::mem::size_of::<CommitSeq>())
    }

    fn evict_one_oldest(&mut self) -> bool {
        let Some((seq, key)) = self.order.pop_first() else {
            return false;
        };
        let fp = self.fingerprints.remove(&key);
        if self.map.remove(&key).is_some() {
            let cost = Self::entry_bytes(&key, fp.as_deref());
            self.bytes = self.bytes.saturating_sub(cost);
            self.evictions = self.evictions.saturating_add(1);
            let _ = seq;
            return true;
        }
        false
    }

    fn insert_bounded(&mut self, key: String, commit_seq: CommitSeq, fingerprint: Option<String>) {
        if let Some(old_seq) = self.map.insert(key.clone(), commit_seq) {
            self.order.remove(&(old_seq, key.clone()));
            let old_fp = self.fingerprints.remove(&key);
            self.bytes = self
                .bytes
                .saturating_sub(Self::entry_bytes(&key, old_fp.as_deref()));
        }
        let added = Self::entry_bytes(&key, fingerprint.as_deref());
        if let Some(fp) = fingerprint {
            self.fingerprints.insert(key.clone(), fp);
        }
        self.order.insert((commit_seq, key));
        self.bytes = self.bytes.saturating_add(added);

        while self.map.len() > MAX_IDEMPOTENCY_MARKERS
            || (self.bytes > MAX_IDEMPOTENCY_BYTES && !self.map.is_empty())
        {
            if !self.evict_one_oldest() {
                break;
            }
        }
    }

    fn lookup_with_fingerprint(&self, key: &str) -> Option<(CommitSeq, Option<&str>)> {
        self.map
            .get(key)
            .copied()
            .map(|seq| (seq, self.fingerprints.get(key).map(String::as_str)))
    }

    fn snapshot(&self, max_commit_seq: CommitSeq) -> IdempotencySnapshot {
        let mut markers: Vec<(String, u64)> = self
            .order
            .iter()
            .filter(|(cseq, _)| *cseq <= max_commit_seq)
            .map(|(cseq, k)| (k.clone(), *cseq))
            .collect();
        if markers.len() > MAX_IDEMPOTENCY_MARKERS {
            let drop_n = markers.len() - MAX_IDEMPOTENCY_MARKERS;
            markers.drain(0..drop_n);
        }
        let mut fps = Vec::new();
        for (k, _) in &markers {
            if let Some(fp) = self.fingerprints.get(k) {
                fps.push((k.clone(), fp.clone()));
            }
        }
        (markers, fps)
    }

    fn metrics(&self) -> IdempotencyMetrics {
        IdempotencyMetrics {
            utilization_count: self.map.len(),
            utilization_bytes: self.bytes,
            evictions: self.evictions,
            duplicate_hits: self.duplicate_hits,
            payload_conflicts: self.payload_conflicts,
        }
    }
}

#[derive(Debug)]
struct DurabilityTargets {
    journal: Option<Arc<Mutex<DiskJournal>>>,
    group_committer: Option<Arc<Mutex<Arc<GroupCommitter>>>>,
    cdc_store: Arc<CdcStore>,
}

#[derive(Debug)]
struct CoreDurabilityHook {
    replaying: Arc<std::sync::atomic::AtomicBool>,
    targets: Arc<OnceLock<DurabilityTargets>>,
    idempotency: Arc<Mutex<IdempotencyStore>>,
}

impl DurabilityHook for CoreDurabilityHook {
    fn persist_commit(
        &self,
        record: &WalRecord,
    ) -> std::result::Result<(), CommitPersistenceError> {
        let replaying = self.replaying.load(std::sync::atomic::Ordering::SeqCst);
        if !replaying {
            let targets = self.targets.get().ok_or_else(|| {
                CommitPersistenceError::UncertainOutcome(VartaError::internal(
                    "durability targets uninitialized after replay",
                ))
            })?;
            let mut ops = Vec::with_capacity(record.mutations.len() + 1);
            if let Some(ref req_id) = record.request_id {
                ops.push(StorageOp::IdempotencyMarker {
                    request_id: req_id.clone(),
                    commit_seq: record.seq,
                    payload_sha256: record.payload_sha256.clone(),
                });
            }
            for m in &record.mutations {
                if let Some(ref branch_name) = record.branch {
                    match &m.doc {
                        Some(doc) => ops.push(StorageOp::BranchPutRecord {
                            branch: branch_name.clone(),
                            collection: m.collection.clone(),
                            doc_canonical_json: varta_types::document_to_canonical_json_string(doc)
                                .map_err(CommitPersistenceError::CertainFailure)?,
                        }),
                        None => ops.push(StorageOp::BranchDeleteRecord {
                            branch: branch_name.clone(),
                            collection: m.collection.clone(),
                            id: m.id.as_str().to_string(),
                        }),
                    }
                } else {
                    match &m.doc {
                        Some(doc) => {
                            let op = StorageOp::put_document(&m.collection, doc)
                                .map_err(CommitPersistenceError::CertainFailure)?;
                            ops.push(op);
                        }
                        None => {
                            ops.push(StorageOp::DeleteRecord {
                                collection: m.collection.clone(),
                                id: m.id.as_str().to_string(),
                            });
                        }
                    }
                }
            }

            if let Some(ref gc_slot) = targets.group_committer {
                let gc = {
                    let guard = gc_slot.lock().map_err(|_| {
                        CommitPersistenceError::UncertainOutcome(VartaError::internal(
                            "group_committer lock poisoned",
                        ))
                    })?;
                    Arc::clone(&*guard)
                };
                gc.append_commit_and_sync(*Uuid::new_v4().as_bytes(), Some(record.seq), ops)
                    .map_err(|err| {
                        if err.code == varta_types::ErrorCode::UnknownCommit {
                            CommitPersistenceError::UncertainOutcome(err)
                        } else {
                            CommitPersistenceError::CertainFailure(err)
                        }
                    })?;
            } else if let Some(ref journal_arc) = targets.journal {
                let mut guard = journal_arc.lock().map_err(|_| {
                    CommitPersistenceError::UncertainOutcome(VartaError::internal(
                        "journal lock poisoned",
                    ))
                })?;
                let wal_seq = guard.last_seq().saturating_add(1);
                let entry = WalEntry {
                    seq: wal_seq,
                    txn_id: *Uuid::new_v4().as_bytes(),
                    commit_seq: Some(record.seq),
                    ops,
                };
                guard.append_commit(&entry).map_err(|err| {
                    if err.code == varta_types::ErrorCode::UnknownCommit {
                        CommitPersistenceError::UncertainOutcome(err)
                    } else {
                        CommitPersistenceError::CertainFailure(err)
                    }
                })?;
            }

            if let Some(ref req_id) = record.request_id {
                if let Ok(mut guard) = self.idempotency.lock() {
                    guard.insert_bounded(req_id.clone(), record.seq, record.payload_sha256.clone());
                }
            }
            if record.branch.is_none() {
                let batch: Vec<CdcEvent> = record
                    .mutations
                    .iter()
                    .map(|m| CdcEvent {
                        seq: record.seq,
                        collection: m.collection.clone(),
                        id: m.id.as_str().to_string(),
                        op: if m.doc.is_some() {
                            CdcOp::Put
                        } else {
                            CdcOp::Delete
                        },
                        doc: m.doc.as_ref().map(varta_types::Document::to_object),
                    })
                    .collect();
                targets
                    .cdc_store
                    .publish_batch(batch)
                    .map_err(CommitPersistenceError::CertainFailure)?;
            }
        }
        Ok(())
    }
}

struct RbacAuthorizer<'a> {
    principal: &'a Principal,
}

impl QueryAuthorizer for RbacAuthorizer<'_> {
    fn authorize(&self, action: QueryAction, collection: &str) -> Result<()> {
        if action == QueryAction::Read && is_virtual_catalog_name(collection) {
            return Ok(());
        }
        let perm = match action {
            QueryAction::Read => Permission::Read,
            QueryAction::Write => Permission::Write,
            QueryAction::Ddl => Permission::Ddl,
        };
        self.principal.require(perm, collection)
    }
}

#[derive(Debug)]
struct ManagedTxn {
    owner: String,
    txn: Transaction,
}

type SeqLockMap = Mutex<BTreeMap<(u64, u64), Arc<Mutex<()>>>>;

#[derive(Debug)]
struct EngineInner {
    config: EngineConfig,
    security: Arc<SecurityManager>,
    security_catalog_gen: std::sync::atomic::AtomicU64,
    security_catalog_version: std::sync::atomic::AtomicU32,
    /// Serializes `security_catalog.vdb` writes and monotonic generation updates (`ADR-0039`).
    /// Lock order: acquire BEFORE any tenancy, policy, or OIDC state mutex.
    security_catalog_write_lock: Mutex<()>,
    txn_mgr: TransactionManager,
    catalog: Mutex<Catalog>,
    journal: Option<Arc<Mutex<DiskJournal>>>,
    group_committer: Option<Arc<Mutex<Arc<GroupCommitter>>>>,
    hybrid_cache: Arc<HybridBlockCache>,
    data_dir: Option<PathBuf>,
    managed_txns: Mutex<HashMap<TxnId, ManagedTxn>>,
    idempotency: Arc<Mutex<IdempotencyStore>>,
    /// Serializes commit-time lookup+commit for idempotent transactions so simultaneous
    /// duplicate `request_id` submissions are strictly atomic (`OD-P3-W24-001` A1).
    idempotency_commit_gate: Mutex<()>,
    cdc_store: Arc<CdcStore>,
    tenant_mgr: TenantManager,
    tenant_by_user: Mutex<HashMap<String, String>>,
    roles_by_user: Mutex<HashMap<String, BTreeSet<String>>>,
    collection_tenants: Mutex<HashMap<String, String>>,
    row_policies: Mutex<HashMap<String, RowFieldPolicy>>,
    chained_audit: Arc<ChainedAuditLog>,
    oidc_verifier: Mutex<Option<OidcVerifier>>,
    oidc_role_grants: Mutex<HashMap<String, BTreeMap<String, BTreeSet<Permission>>>>,
    pending_oidc_metadata: Mutex<Option<(String, String)>>,
    oidc_secret_loaded_externally: std::sync::atomic::AtomicBool,
    ephemeral_oidc_claims: Mutex<HashMap<String, (String, BTreeSet<String>)>>,
    contract_registry: Mutex<contracts::ContractRegistry>,
    guarded_registry: Mutex<guarded_mutations::GuardedMutationRegistry>,
    undo_registry: Mutex<varta_undo::UndoRegistry>,
    seq_locks: SeqLockMap,
    governor: Arc<ResourceGovernor>,
    metric_registry: MetricRegistry,
    checkpoints_completed: std::sync::atomic::AtomicU64,
    gc_runs_completed: std::sync::atomic::AtomicU64,
    gc_versions_reclaimed: std::sync::atomic::AtomicU64,
    maintenance_errors: std::sync::atomic::AtomicU64,
    last_maintenance_error: Mutex<Option<String>>,
    checkpoint_mutex: tokio::sync::Mutex<()>,
    checkpoint_write_gate: std::sync::RwLock<()>,
    liveness: liveness::LivenessTracker,
    maintenance_notify: Arc<tokio::sync::Notify>,
    maintenance_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    bg_inflight: Arc<tokio::sync::watch::Sender<usize>>,
    shutting_down: std::sync::atomic::AtomicBool,
}

struct BgOpGuard(Arc<tokio::sync::watch::Sender<usize>>);

impl BgOpGuard {
    fn enter(tx: &Arc<tokio::sync::watch::Sender<usize>>) -> Self {
        tx.send_modify(|n| *n += 1);
        Self(Arc::clone(tx))
    }
}

impl Drop for BgOpGuard {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// Drops `engine` (releasing `DirectoryLock` when it is the last `Arc`) strictly BEFORE `_bg`
/// decrements `bg_inflight` so `shutdown_and_wait()` cannot return while a blocking thread holds
/// the directory lock. Rust drops struct fields in declaration order.
struct EngineBgGuard {
    engine: Engine,
    _bg: BgOpGuard,
}

impl Drop for EngineInner {
    fn drop(&mut self) {
        self.shutting_down
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.maintenance_notify.notify_waiters();
        if let Ok(mut guard) = self.maintenance_handle.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        // Flush and sync buffered audit/CDC segment writers strictly before struct fields drop
        // (`txn_mgr` / `journal` release `DirectoryLock`). Otherwise a background thread dropping
        // the last `Arc<EngineInner>` can release the lock while buffered `SyncWritesAndSecurity`
        // entries are still pending inside `BufWriter::drop`, causing an immediate reopen to miss
        // trailing audit/CDC records.
        let _ = self.chained_audit.flush();
        let _ = self.cdc_store.flush();
    }
}

/// Core VartaDB engine handle shared across embedded sessions and network server handlers.
#[derive(Debug, Clone)]
pub struct Engine {
    inner: Arc<EngineInner>,
}

impl Engine {
    /// Opens a VartaDB engine asynchronously (replaying checkpoint + WAL in Disk mode).
    pub async fn open(config: EngineConfig) -> Result<Self> {
        let cfg_clone = config.clone();
        tokio::task::spawn_blocking(move || Self::open_blocking(cfg_clone))
            .await
            .map_err(|e| VartaError::internal(format!("engine open task panicked: {e}")))?
    }

    fn open_blocking(config: EngineConfig) -> Result<Self> {
        Self::open_blocking_shared(config, None, None)
    }

    fn try_enter_bg_op(&self) -> Result<BgOpGuard> {
        // Increment inside the watch write lock BEFORE reading `shutting_down` so this
        // operation is strictly serialized against `shutdown_and_wait()`, which stores
        // `shutting_down = true` and synchronizes via `bg_inflight.send_if_modified`
        // before awaiting `bg_inflight == 0`.
        let guard = BgOpGuard::enter(&self.inner.bg_inflight);
        if self
            .inner
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(VartaError::storage_error("engine is shutting down"));
        }
        Ok(guard)
    }

    fn spawn_maintenance_task(inner: &Arc<EngineInner>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak = Arc::downgrade(inner);
        let notify = Arc::clone(&inner.maintenance_notify);
        let interval_ms = inner
            .config
            .lifecycle_config
            .maintenance_interval_ms
            .max(10);
        let gc_min_ms = inner.config.lifecycle_config.gc_min_interval_ms;
        let wal_threshold = inner.config.lifecycle_config.checkpoint_wal_bytes_threshold;
        let join = handle.spawn(async move {
            let interval = std::time::Duration::from_millis(interval_ms);
            let gc_min = std::time::Duration::from_millis(gc_min_ms);
            let mut last_gc = std::time::Instant::now()
                .checked_sub(gc_min)
                .unwrap_or_else(std::time::Instant::now);
            loop {
                tokio::select! {
                    _ = notify.notified() => {},
                    _ = tokio::time::sleep(interval) => {},
                }
                let Some(strong) = weak.upgrade() else {
                    break;
                };
                if strong
                    .shutting_down
                    .load(std::sync::atomic::Ordering::SeqCst)
                {
                    break;
                }
                let engine = Engine { inner: strong };
                engine.inner.liveness.record_maintenance_heartbeat();
                if last_gc.elapsed() >= gc_min {
                    if engine
                        .inner
                        .shutting_down
                        .load(std::sync::atomic::Ordering::SeqCst)
                    {
                        break;
                    }
                    let e_gc = engine.clone();
                    let Ok(bg_guard) = engine.try_enter_bg_op() else {
                        break;
                    };
                    match tokio::task::spawn_blocking(move || {
                        let holder = EngineBgGuard {
                            engine: e_gc,
                            _bg: bg_guard,
                        };
                        holder.engine.gc_versions()
                    })
                    .await
                    {
                        Ok(Ok(_)) => {}
                        Ok(Err(err)) => engine.record_maintenance_error("gc", err.to_string()),
                        Err(err) => {
                            engine.record_maintenance_error("gc", format!("join error: {err}"))
                        }
                    }
                    last_gc = std::time::Instant::now();
                }
                if engine.inner.journal.is_some() && engine.wal_bytes() >= wal_threshold {
                    if engine
                        .inner
                        .shutting_down
                        .load(std::sync::atomic::Ordering::SeqCst)
                    {
                        break;
                    }
                    let Ok(_bg_guard) = engine.try_enter_bg_op() else {
                        break;
                    };
                    if let Err(err) = engine.checkpoint_internal_try().await {
                        if !engine
                            .inner
                            .shutting_down
                            .load(std::sync::atomic::Ordering::SeqCst)
                        {
                            engine.record_maintenance_error("checkpoint", err.to_string());
                        }
                    }
                }
            }
        });
        if let Ok(mut guard) = inner.maintenance_handle.lock() {
            *guard = Some(join);
        }
    }

    fn record_maintenance_error(&self, stage: &str, message: String) {
        self.inner
            .maintenance_errors
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.metric_registry.inc_counter(
            "varta_maintenance_errors",
            BTreeMap::from([("stage".to_string(), stage.to_string())]),
            1,
        );
        if let Ok(mut guard) = self.inner.last_maintenance_error.lock() {
            *guard = Some(format!("{stage}: {message}"));
        }
    }

    /// Returns the most recent background maintenance error, if any.
    pub fn last_maintenance_error(&self) -> Option<String> {
        self.inner
            .last_maintenance_error
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Returns the current on-disk `wal.log` size in bytes (0 in Memory mode).
    pub fn wal_bytes(&self) -> u64 {
        self.inner
            .data_dir
            .as_ref()
            .and_then(|dir| std::fs::metadata(dir.join("wal.log")).ok())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    /// Returns a reference to the shared [`ResourceGovernor`].
    pub fn governor(&self) -> &ResourceGovernor {
        &self.inner.governor
    }

    /// Returns a reference to the engine's [`MetricRegistry`].
    pub fn metric_registry(&self) -> &MetricRegistry {
        &self.inner.metric_registry
    }

    /// Returns the data directory for Disk-mode engines (`GAP-09`).
    pub fn data_dir(&self) -> Option<&PathBuf> {
        self.inner.data_dir.as_ref()
    }

    /// Validates a secondary database name (`1..=64` ASCII `[A-Za-z0-9_-]`, not `default`).
    pub fn validate_database_name(name: &str) -> Result<()> {
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(VartaError::invalid_query(format!(
                "invalid database name '{name}': must be 1..=64 [A-Za-z0-9_-] chars"
            )));
        }
        Ok(())
    }

    /// Opens (or creates) an isolated secondary database sharing this engine's security
    /// manager and chained audit log (`GAP-09`, ADR-0011).
    pub fn open_secondary(&self, db_name: &str) -> Result<Engine> {
        Self::validate_database_name(db_name)?;
        if db_name == "default" {
            return Err(VartaError::forbidden(
                "'default' is the primary database and cannot be opened as secondary",
            ));
        }
        let mut child_cfg = self.inner.config.clone();
        if let DurabilityMode::Disk {
            data_dir,
            disk_config,
        } = &self.inner.config.durability
        {
            child_cfg.durability = DurabilityMode::Disk {
                data_dir: data_dir.join("databases").join(db_name),
                disk_config: disk_config.clone(),
            };
        }
        Self::open_blocking_shared(
            child_cfg,
            Some(Arc::clone(&self.inner.security)),
            Some(Arc::clone(&self.inner.chained_audit)),
        )
    }

    /// Async wrapper for [`Engine::open_secondary`].
    pub async fn open_secondary_async(&self, db_name: String) -> Result<Engine> {
        let bg_guard = self.try_enter_bg_op()?;
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine: this,
                _bg: bg_guard,
            };
            holder.engine.open_secondary(&db_name)
        })
        .await
        .map_err(|e| VartaError::internal(format!("open_secondary panicked: {e}")))?
    }

    fn open_blocking_shared(
        config: EngineConfig,
        shared_security: Option<Arc<SecurityManager>>,
        shared_audit: Option<Arc<ChainedAuditLog>>,
    ) -> Result<Self> {
        // Create `txn_mgr` with `replaying = true` and deferred durability targets so
        // `DiskJournal::open_with_checkpoint_handler` acquires `DirectoryLock` strictly BEFORE
        // reading `security_catalog.vdb`/`audit/`/`cdc/`, while streaming live checkpoint
        // `version_history` directly into `MvccCollection` in bounded 4,096-entry batches.
        let idempotency = Arc::new(Mutex::new(IdempotencyStore::default()));
        let replaying = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let durability_targets = Arc::new(OnceLock::new());
        let hook = Arc::new(CoreDurabilityHook {
            replaying: Arc::clone(&replaying),
            targets: Arc::clone(&durability_targets),
            idempotency: Arc::clone(&idempotency),
        });
        let txn_mgr = TransactionManager::with_durability(config.txn_config.clone(), hook);

        let disk_opened = match &config.durability {
            DurabilityMode::Disk {
                data_dir,
                disk_config,
            } => {
                let mut attempts = 0usize;
                let res = loop {
                    match DiskJournal::open_with_checkpoint_handler(
                        data_dir,
                        disk_config,
                        |reader, expected_seq| {
                            stream_apply_checkpoint_to_txn_mgr(
                                reader,
                                expected_seq,
                                &txn_mgr,
                                &config.limits,
                            )
                        },
                    ) {
                        Ok(res) => break res,
                        Err(err)
                            if err.code == varta_types::ErrorCode::StorageError
                                && err.message.contains("already locked by another process")
                                && attempts < 6 =>
                        {
                            attempts += 1;
                            std::thread::sleep(std::time::Duration::from_millis(15));
                        }
                        Err(err) => return Err(err),
                    }
                };
                Some(res)
            }
            DurabilityMode::Memory => None,
        };

        let (security, security_catalog_gen, security_catalog_version, loaded_ext) =
            match shared_security {
                Some(s) => (s, 0u64, 0u32, SecurityCatalogExtendedState::default()),
                None => match &config.durability {
                    DurabilityMode::Disk {
                        data_dir,
                        disk_config,
                    } => {
                        let cat_path = data_dir.join(SECURITY_CATALOG_FILE);
                        let marker_path = data_dir.join(SECURITY_CATALOG_INIT_MARKER);
                        let cat_present = path_exists_or_symlink(&cat_path);
                        let marker_present = path_exists_or_symlink(&marker_path);
                        let (manifest_sec_ver, manifest_sec_gen) = disk_opened
                            .as_ref()
                            .map(|(j, _)| {
                                (
                                    j.manifest().security_catalog_version,
                                    j.manifest().security_catalog_generation,
                                )
                            })
                            .unwrap_or((None, None));
                        if (manifest_sec_ver.is_some() || manifest_sec_gen.is_some())
                            && !cat_present
                        {
                            return Err(VartaError::corruption(
                                "security catalog missing despite manifest security floor; refusing fail-open restart",
                            ));
                        }
                        if cat_present {
                            let Some(ref key) = disk_config.encryption_key else {
                                return Err(VartaError::forbidden(
                                    "encryption key required to open encrypted security catalog",
                                ));
                            };
                            let marker_ver = if marker_present {
                                read_security_catalog_marker(&marker_path)?
                            } else {
                                1
                            };
                            let min_required_version =
                                marker_ver.max(manifest_sec_ver.unwrap_or(1));
                            let loaded = SecurityManager::load_encrypted_catalog_any(
                                config.security_config.clone(),
                                &cat_path,
                                key,
                                min_required_version,
                            )?;
                            if let Some(floor_gen) = manifest_sec_gen {
                                if loaded.generation < floor_gen {
                                    return Err(VartaError::corruption(format!(
                                        "security catalog rollback detected: generation {} < manifest floor {floor_gen}",
                                        loaded.generation
                                    )));
                                }
                            }
                            sweep_stale_security_catalog_temps(data_dir);
                            if loaded.format_version == 1 {
                                tracing::warn!(
                                    target: "varta_audit",
                                    event = "security_catalog_v1_no_policy_maps",
                                    generation = loaded.generation,
                                    "loaded legacy VDBSECC1 security catalog without tenancy/policy/OIDC maps; first mutation or upgrade_security_catalog_v2() will promote to VDBSECC2"
                                );
                            }
                            (
                                Arc::new(loaded.manager),
                                loaded.generation,
                                loaded.format_version,
                                loaded.extended,
                            )
                        } else if marker_present {
                            let _ = read_security_catalog_marker(&marker_path)?;
                            return Err(VartaError::corruption(
                                "security catalog missing after initialization; refusing fail-open restart",
                            ));
                        } else {
                            (
                                Arc::new(SecurityManager::new(config.security_config.clone())),
                                0u64,
                                0u32,
                                SecurityCatalogExtendedState::default(),
                            )
                        }
                    }
                    DurabilityMode::Memory => (
                        Arc::new(SecurityManager::new(config.security_config.clone())),
                        0u64,
                        0u32,
                        SecurityCatalogExtendedState::default(),
                    ),
                },
            };
        let (init_oidc_verifier, init_pending_oidc, init_oidc_role_grants) = match loaded_ext.oidc {
            Some(oidc_state) => {
                let (verifier, pending) = oidc_state.to_verifier()?;
                let grants: HashMap<String, BTreeMap<String, BTreeSet<Permission>>> =
                    oidc_state.role_grants.into_iter().collect();
                (verifier, pending, grants)
            }
            None => (None, None, HashMap::new()),
        };
        let init_tenant_by_user: HashMap<String, String> =
            loaded_ext.tenancy.tenant_by_user.into_iter().collect();
        let init_roles_by_user: HashMap<String, BTreeSet<String>> =
            loaded_ext.tenancy.roles_by_user.into_iter().collect();
        let init_collection_tenants: HashMap<String, String> =
            loaded_ext.tenancy.collection_tenants.into_iter().collect();
        let init_row_policies: HashMap<String, RowFieldPolicy> = loaded_ext
            .row_policies
            .into_iter()
            .map(|(k, v)| (k, RowFieldPolicy::from(v)))
            .collect();
        let init_tenant_mgr = TenantManager::new();
        for (tenant_id, quota) in loaded_ext.tenant_quotas {
            init_tenant_mgr.register_tenant(tenant_id, TenantQuota::from(quota))?;
        }
        let chained_audit = match shared_audit {
            Some(a) => a,
            None => {
                let audit_cfg = match (&config.audit_config, &config.durability) {
                    (Some(c), _) => c.clone(),
                    (None, DurabilityMode::Memory) => AuditConfig::default(),
                    (
                        None,
                        DurabilityMode::Disk {
                            data_dir,
                            disk_config,
                        },
                    ) => AuditConfig {
                        durability: AuditDurabilityMode::DurableSegments,
                        segment_dir: Some(data_dir.join("audit")),
                        encryption_key: disk_config.encryption_key.clone(),
                        sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
                        ..AuditConfig::default()
                    },
                };
                Arc::new(ChainedAuditLog::open(audit_cfg)?)
            }
        };
        let mut catalog = Catalog::new();

        let cdc_cfg = match (&config.cdc_config, &config.durability) {
            (Some(c), _) => c.clone(),
            (None, DurabilityMode::Memory) => CdcConfig::default(),
            (
                None,
                DurabilityMode::Disk {
                    data_dir,
                    disk_config,
                },
            ) => CdcConfig {
                durability: CdcDurabilityMode::DurableSegments,
                segment_dir: Some(data_dir.join("cdc")),
                encryption_key: disk_config.encryption_key.clone(),
                ..CdcConfig::default()
            },
        };
        let cdc_store = Arc::new(CdcStore::open(cdc_cfg)?);
        let cdc_preloaded = cdc_store.stats().map(|s| s.latest_seq > 0).unwrap_or(false);

        match &config.durability {
            DurabilityMode::Memory => {
                let _ = durability_targets.set(DurabilityTargets {
                    journal: None,
                    group_committer: None,
                    cdc_store: Arc::clone(&cdc_store),
                });
                replaying.store(false, std::sync::atomic::Ordering::SeqCst);
                let governor = Arc::new(ResourceGovernor::new(config.governor_config.clone()));
                let inner = Arc::new(EngineInner {
                    config,
                    security,
                    security_catalog_gen: std::sync::atomic::AtomicU64::new(security_catalog_gen),
                    security_catalog_version: std::sync::atomic::AtomicU32::new(
                        security_catalog_version,
                    ),
                    security_catalog_write_lock: Mutex::new(()),
                    txn_mgr,
                    catalog: Mutex::new(catalog),
                    journal: None,
                    group_committer: None,
                    hybrid_cache: Arc::new(HybridBlockCache::new(HybridCacheConfig::default())),
                    data_dir: None,
                    managed_txns: Mutex::new(HashMap::new()),
                    idempotency,
                    idempotency_commit_gate: Mutex::new(()),
                    cdc_store,
                    tenant_mgr: init_tenant_mgr,
                    tenant_by_user: Mutex::new(init_tenant_by_user),
                    roles_by_user: Mutex::new(init_roles_by_user),
                    collection_tenants: Mutex::new(init_collection_tenants),
                    row_policies: Mutex::new(init_row_policies),
                    chained_audit: Arc::clone(&chained_audit),
                    oidc_verifier: Mutex::new(init_oidc_verifier),
                    oidc_role_grants: Mutex::new(init_oidc_role_grants),
                    pending_oidc_metadata: Mutex::new(init_pending_oidc),
                    oidc_secret_loaded_externally: std::sync::atomic::AtomicBool::new(false),
                    ephemeral_oidc_claims: Mutex::new(HashMap::new()),
                    contract_registry: Mutex::new(contracts::ContractRegistry::default()),
                    guarded_registry: Mutex::new(
                        guarded_mutations::GuardedMutationRegistry::default(),
                    ),
                    undo_registry: Mutex::new(varta_undo::UndoRegistry::default()),
                    seq_locks: Mutex::new(BTreeMap::new()),
                    governor,
                    metric_registry: MetricRegistry::new(64),
                    checkpoints_completed: std::sync::atomic::AtomicU64::new(0),
                    gc_runs_completed: std::sync::atomic::AtomicU64::new(0),
                    gc_versions_reclaimed: std::sync::atomic::AtomicU64::new(0),
                    maintenance_errors: std::sync::atomic::AtomicU64::new(0),
                    last_maintenance_error: Mutex::new(None),
                    checkpoint_mutex: tokio::sync::Mutex::new(()),
                    checkpoint_write_gate: std::sync::RwLock::new(()),
                    liveness: liveness::LivenessTracker::new(),
                    maintenance_notify: Arc::new(tokio::sync::Notify::new()),
                    maintenance_handle: Mutex::new(None),
                    bg_inflight: Arc::new(tokio::sync::watch::channel(0usize).0),
                    shutting_down: std::sync::atomic::AtomicBool::new(false),
                });
                if inner.config.lifecycle_config.auto_maintenance {
                    Self::spawn_maintenance_task(&inner);
                }
                Ok(Self { inner })
            }
            DurabilityMode::Disk {
                data_dir,
                disk_config,
            } => {
                let (journal, recovered) = disk_opened.ok_or_else(|| {
                    VartaError::internal("disk journal missing after lock acquisition")
                })?;
                let journal_arc = Arc::new(Mutex::new(journal));
                let data_dir_buf = data_dir.clone();
                let group_committer = if let Some(ref gc_cfg) = disk_config.group_commit {
                    let cipher = disk_config.encryption_key.as_ref().map(AeadCipher::new);
                    let initial_seq = journal_arc
                        .lock()
                        .map_err(|_| VartaError::internal("journal lock poisoned"))?
                        .last_seq();
                    let gc = GroupCommitter::open(
                        data_dir.join("wal.log"),
                        initial_seq,
                        disk_config.max_frame_bytes,
                        cipher,
                        *gc_cfg,
                    )?;
                    Some(Arc::new(Mutex::new(Arc::new(gc))))
                } else {
                    None
                };

                let _ = durability_targets.set(DurabilityTargets {
                    journal: Some(Arc::clone(&journal_arc)),
                    group_committer: group_committer.clone(),
                    cdc_store: Arc::clone(&cdc_store),
                });

                if let Some(ckpt) = recovered.checkpoint {
                    let mut ordered_colls: Vec<(String, varta_catalog::CollectionDef)> =
                        Vec::with_capacity(ckpt.collections.len());
                    let mut remaining = ckpt.collections;
                    while !remaining.is_empty() {
                        let ready_name = remaining
                            .iter()
                            .find(|(name, def)| {
                                def.schema.as_ref().is_none_or(|s| {
                                    s.all_foreign_keys().into_iter().all(|(_, target, _)| {
                                        target == *name || !remaining.contains_key(target)
                                    })
                                })
                            })
                            .map(|(name, _)| name.clone())
                            .or_else(|| remaining.keys().next().cloned());
                        let Some(name) = ready_name else {
                            break;
                        };
                        if let Some(def) = remaining.remove(&name) {
                            ordered_colls.push((name, def));
                        }
                    }

                    let mut legacy_docs = ckpt.legacy_docs;
                    for (coll_name, coll_def) in &ordered_colls {
                        catalog.create_collection(
                            coll_name,
                            coll_def.schema.clone(),
                            &config.limits,
                        )?;
                        for (idx_name, idx_def) in &coll_def.indexes {
                            catalog.create_composite_index(
                                coll_name,
                                idx_name.clone(),
                                idx_def.fields.clone(),
                                idx_def.unique,
                                true,
                                &config.limits,
                            )?;
                        }
                    }
                    let recovered_commit_seq = ckpt.checkpoint_commit_seq.unwrap_or(ckpt.seq);
                    txn_mgr.set_recovered_seq(recovered_commit_seq)?;
                    txn_mgr.set_min_retained_seq(ckpt.min_retained_seq)?;
                    let has_branches = !ckpt.branches.is_empty();
                    const RECOVERY_BATCH_SIZE: usize = 5_000;
                    for (coll_name, _) in &ordered_colls {
                        if let Some(docs_json) = legacy_docs.remove(coll_name) {
                            if has_branches {
                                return Err(VartaError::corruption(format!(
                                    "legacy checkpoint for collection '{coll_name}' without version_history cannot safely recover retained CoW branches"
                                )));
                            }
                            txn_mgr.set_min_retained_seq(recovered_commit_seq)?;
                            let mut iter = docs_json.into_iter();
                            loop {
                                let mut batch = Vec::with_capacity(RECOVERY_BATCH_SIZE);
                                for json_str in iter.by_ref().take(RECOVERY_BATCH_SIZE) {
                                    batch.push(StorageOp::decode_document(
                                        &json_str,
                                        &config.limits,
                                    )?);
                                }
                                if batch.is_empty() {
                                    break;
                                }
                                txn_mgr.restore_checkpoint_collection(
                                    recovered_commit_seq,
                                    coll_name,
                                    batch,
                                )?;
                            }
                        }
                        txn_mgr.validate_self_fks(coll_name)?;
                    }
                    for cb in ckpt.branches {
                        let mut entries =
                            Vec::with_capacity(cb.overlay_puts.len() + cb.overlay_deletes.len());
                        for (cname, id_str, json_str) in cb.overlay_puts {
                            let rid = RecordId::new(id_str, &config.limits)?;
                            let doc = StorageOp::decode_document(&json_str, &config.limits)?;
                            entries.push((cname, rid, Some(doc)));
                        }
                        for (cname, id_str) in cb.overlay_deletes {
                            let rid = RecordId::new(id_str, &config.limits)?;
                            entries.push((cname, rid, None));
                        }
                        txn_mgr.restore_branch_checkpoint(
                            BranchMeta {
                                name: cb.name,
                                parent: cb.parent,
                                base_seq: cb.base_seq,
                                created_at_ns: cb.created_at_ns,
                                delta_bytes: cb.delta_bytes,
                            },
                            entries,
                        )?;
                    }
                    txn_mgr.validate_branch_ancestry()?;
                    for rule in ckpt.rules {
                        let _ = catalog.create_rule(rule, &config.limits);
                    }
                    for seq in ckpt.sequences {
                        catalog.restore_sequence(seq);
                    }
                    if !ckpt.idempotency_markers.is_empty() {
                        let fp_map: BTreeMap<String, String> =
                            ckpt.idempotency_fingerprints.into_iter().collect();
                        if let Ok(mut guard) = idempotency.lock() {
                            for (req_id, cseq) in ckpt.idempotency_markers {
                                let fp = fp_map.get(&req_id).cloned();
                                guard.insert_bounded(req_id, cseq, fp);
                            }
                        }
                    }
                }

                for entry in recovered.replayed_wal_entries {
                    let mut tx: Option<Transaction> = None;
                    for op in entry.ops {
                        match op {
                            StorageOp::CreateCollection { name, schema } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                txn_mgr.create_collection(&name, schema.clone())?;
                                catalog.create_collection(&name, schema, &config.limits)?;
                            }
                            StorageOp::DropCollection { name } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                txn_mgr.drop_collection(&name, true)?;
                                catalog.drop_collection(&name, true, &config.limits)?;
                            }
                            StorageOp::CreateIndex {
                                collection,
                                field,
                                unique,
                            } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                txn_mgr.create_index(&collection, &field, unique)?;
                                catalog.create_index(
                                    &collection,
                                    &field,
                                    unique,
                                    &config.limits,
                                )?;
                            }
                            StorageOp::CreateCompositeIndex {
                                collection,
                                name,
                                fields,
                                unique,
                            } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                txn_mgr.build_index_online(
                                    &collection,
                                    name.clone(),
                                    fields.clone(),
                                    unique,
                                )?;
                                catalog.create_composite_index(
                                    &collection,
                                    name,
                                    fields,
                                    unique,
                                    true,
                                    &config.limits,
                                )?;
                            }
                            StorageOp::IdempotencyMarker {
                                request_id,
                                commit_seq,
                                payload_sha256,
                            } => {
                                if let Ok(mut guard) = idempotency.lock() {
                                    guard.insert_bounded(request_id, commit_seq, payload_sha256);
                                }
                            }
                            StorageOp::CreateBranch {
                                name,
                                parent,
                                base_seq,
                            } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                txn_mgr.replay_create_branch(&name, &parent, base_seq)?;
                            }
                            StorageOp::DropBranch { name } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                let _ = txn_mgr.drop_branch(&name);
                            }
                            StorageOp::CreateRule { rule } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                let _ = catalog.create_rule(rule, &config.limits);
                            }
                            StorageOp::DropRule { name } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                let _ = catalog.drop_rule(&name, true, &config.limits);
                            }
                            StorageOp::CreateSequence { sequence } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                catalog.restore_sequence(sequence);
                            }
                            StorageOp::DropSequence { namespace, name } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                let _ = catalog.drop_sequence(&namespace, &name, true);
                            }
                            StorageOp::AdvanceSequence {
                                namespace,
                                name,
                                seq_id,
                                generation,
                                value,
                            } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                catalog.apply_sequence_advance(
                                    &namespace, &name, seq_id, generation, value,
                                );
                            }
                            StorageOp::BranchPutRecord {
                                branch,
                                collection,
                                doc_canonical_json,
                            } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                let doc = StorageOp::decode_document(
                                    &doc_canonical_json,
                                    &config.limits,
                                )?;
                                txn_mgr.replay_branch_mutation(
                                    &branch,
                                    &collection,
                                    doc.id.clone(),
                                    Some(doc),
                                    entry.seq,
                                )?;
                            }
                            StorageOp::BranchDeleteRecord {
                                branch,
                                collection,
                                id,
                            } => {
                                if let Some(t) = tx.take() {
                                    t.commit()?;
                                }
                                let rec_id = RecordId::new(id, &config.limits)?;
                                txn_mgr.replay_branch_mutation(
                                    &branch,
                                    &collection,
                                    rec_id,
                                    None,
                                    entry.seq,
                                )?;
                            }
                            StorageOp::PutRecord {
                                collection,
                                doc_canonical_json,
                            } => {
                                let t = match tx.as_mut() {
                                    Some(t) => t,
                                    None => {
                                        tx = Some(txn_mgr.begin()?);
                                        tx.as_mut().ok_or_else(|| {
                                            VartaError::internal("missing replay txn")
                                        })?
                                    }
                                };
                                let doc = StorageOp::decode_document(
                                    &doc_canonical_json,
                                    &config.limits,
                                )?;
                                if !cdc_preloaded {
                                    let _ = cdc_store.publish_batch(vec![CdcEvent {
                                        seq: entry.seq,
                                        collection: collection.clone(),
                                        id: doc.id.as_str().to_string(),
                                        op: CdcOp::Put,
                                        doc: Some(doc.to_object()),
                                    }]);
                                }
                                if t.get(&collection, &doc.id)?.is_some() {
                                    let patch = doc.fields.to_btree_map();
                                    t.update(&collection, &doc.id, patch)?;
                                } else {
                                    t.insert(&collection, doc)?;
                                }
                            }
                            StorageOp::DeleteRecord { collection, id } => {
                                let t = match tx.as_mut() {
                                    Some(t) => t,
                                    None => {
                                        tx = Some(txn_mgr.begin()?);
                                        tx.as_mut().ok_or_else(|| {
                                            VartaError::internal("missing replay txn")
                                        })?
                                    }
                                };
                                if !cdc_preloaded {
                                    let _ = cdc_store.publish_batch(vec![CdcEvent {
                                        seq: entry.seq,
                                        collection: collection.clone(),
                                        id: id.clone(),
                                        op: CdcOp::Delete,
                                        doc: None,
                                    }]);
                                }
                                let rid = RecordId::new(id, &config.limits)?;
                                t.delete(&collection, &rid)?;
                            }
                        }
                    }
                    if let Some(t) = tx {
                        t.commit()?;
                    }
                }

                replaying.store(false, std::sync::atomic::Ordering::SeqCst);

                let governor = Arc::new(ResourceGovernor::new(config.governor_config.clone()));
                let inner = Arc::new(EngineInner {
                    config,
                    security,
                    security_catalog_gen: std::sync::atomic::AtomicU64::new(security_catalog_gen),
                    security_catalog_version: std::sync::atomic::AtomicU32::new(
                        security_catalog_version,
                    ),
                    security_catalog_write_lock: Mutex::new(()),
                    txn_mgr,
                    catalog: Mutex::new(catalog),
                    journal: Some(journal_arc),
                    group_committer,
                    hybrid_cache: Arc::new(HybridBlockCache::new(HybridCacheConfig::default())),
                    data_dir: Some(data_dir_buf),
                    managed_txns: Mutex::new(HashMap::new()),
                    idempotency,
                    idempotency_commit_gate: Mutex::new(()),
                    cdc_store,
                    tenant_mgr: init_tenant_mgr,
                    tenant_by_user: Mutex::new(init_tenant_by_user),
                    roles_by_user: Mutex::new(init_roles_by_user),
                    collection_tenants: Mutex::new(init_collection_tenants),
                    row_policies: Mutex::new(init_row_policies),
                    chained_audit: Arc::clone(&chained_audit),
                    oidc_verifier: Mutex::new(init_oidc_verifier),
                    oidc_role_grants: Mutex::new(init_oidc_role_grants),
                    pending_oidc_metadata: Mutex::new(init_pending_oidc),
                    oidc_secret_loaded_externally: std::sync::atomic::AtomicBool::new(false),
                    ephemeral_oidc_claims: Mutex::new(HashMap::new()),
                    contract_registry: Mutex::new(contracts::ContractRegistry::default()),
                    guarded_registry: Mutex::new(
                        guarded_mutations::GuardedMutationRegistry::default(),
                    ),
                    undo_registry: Mutex::new(varta_undo::UndoRegistry::default()),
                    seq_locks: Mutex::new(BTreeMap::new()),
                    governor,
                    metric_registry: MetricRegistry::new(64),
                    checkpoints_completed: std::sync::atomic::AtomicU64::new(0),
                    gc_runs_completed: std::sync::atomic::AtomicU64::new(0),
                    gc_versions_reclaimed: std::sync::atomic::AtomicU64::new(0),
                    maintenance_errors: std::sync::atomic::AtomicU64::new(0),
                    last_maintenance_error: Mutex::new(None),
                    checkpoint_mutex: tokio::sync::Mutex::new(()),
                    checkpoint_write_gate: std::sync::RwLock::new(()),
                    liveness: liveness::LivenessTracker::new(),
                    maintenance_notify: Arc::new(tokio::sync::Notify::new()),
                    maintenance_handle: Mutex::new(None),
                    bg_inflight: Arc::new(tokio::sync::watch::channel(0usize).0),
                    shutting_down: std::sync::atomic::AtomicBool::new(false),
                });
                if inner.config.lifecycle_config.auto_maintenance {
                    Self::spawn_maintenance_task(&inner);
                }
                Ok(Self { inner })
            }
        }
    }

    /// One-time owner bootstrap (must be called before any users exist).
    pub fn bootstrap_owner(
        &self,
        username: impl Into<String>,
        password: &SecretString,
    ) -> Result<Principal> {
        let principal = self.inner.security.bootstrap_owner(username, password)?;
        self.persist_security_catalog_if_enabled()?;
        Ok(principal)
    }

    /// Returns the loaded or persisted security catalog format version (`0` if unpersisted).
    pub fn security_catalog_version(&self) -> u32 {
        self.inner
            .security_catalog_version
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns the loaded or persisted monotonic security catalog generation (`0` if unpersisted).
    pub fn security_catalog_generation(&self) -> u64 {
        self.inner
            .security_catalog_gen
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Explicitly upgrades a legacy `VDBSECC1` (or enables a fresh durable) security catalog
    /// to `VDBSECC2` atomically, returning the new persisted generation (`0` if not durable).
    pub fn upgrade_security_catalog_v2(&self) -> Result<u64> {
        let _write_guard = self
            .inner
            .security_catalog_write_lock
            .lock()
            .map_err(|_| VartaError::internal("security_catalog_write_lock poisoned"))?;
        let Some((data_dir, key_opt)) = self.security_catalog_disk_target() else {
            return Ok(0);
        };
        let extended = self.snapshot_security_extended_locked()?;
        self.persist_security_snapshot_locked(data_dir, key_opt, &extended)
    }

    fn security_catalog_disk_target(&self) -> Option<(&Path, Option<&EncryptionKey>)> {
        let DurabilityMode::Disk {
            data_dir,
            disk_config,
        } = &self.inner.config.durability
        else {
            return None;
        };
        let cat_path = data_dir.join(SECURITY_CATALOG_FILE);
        let marker_path = data_dir.join(SECURITY_CATALOG_INIT_MARKER);
        if !self.inner.config.durable_security_catalog
            && !path_exists_or_symlink(&cat_path)
            && !path_exists_or_symlink(&marker_path)
        {
            return None;
        }
        Some((data_dir.as_path(), disk_config.encryption_key.as_ref()))
    }

    fn snapshot_security_extended_locked(&self) -> Result<SecurityCatalogExtendedState> {
        let tenant_by_user: BTreeMap<String, String> = self
            .inner
            .tenant_by_user
            .lock()
            .map_err(|_| VartaError::internal("tenant_by_user lock poisoned"))?
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let roles_by_user: BTreeMap<String, BTreeSet<String>> = self
            .inner
            .roles_by_user
            .lock()
            .map_err(|_| VartaError::internal("roles_by_user lock poisoned"))?
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let collection_tenants: BTreeMap<String, String> = self
            .inner
            .collection_tenants
            .lock()
            .map_err(|_| VartaError::internal("collection_tenants lock poisoned"))?
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let row_policies: BTreeMap<String, PersistedRowFieldPolicy> = self
            .inner
            .row_policies
            .lock()
            .map_err(|_| VartaError::internal("row_policies lock poisoned"))?
            .iter()
            .map(|(k, v)| (k.clone(), PersistedRowFieldPolicy::from(v)))
            .collect();
        let role_grants: BTreeMap<String, BTreeMap<String, BTreeSet<Permission>>> = self
            .inner
            .oidc_role_grants
            .lock()
            .map_err(|_| VartaError::internal("oidc_role_grants lock poisoned"))?
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let external_only = self.inner.config.oidc_secret_external_only
            || self
                .inner
                .oidc_secret_loaded_externally
                .load(std::sync::atomic::Ordering::SeqCst);
        let oidc = {
            let verifier_opt = self
                .inner
                .oidc_verifier
                .lock()
                .map_err(|_| VartaError::internal("oidc_verifier lock poisoned"))?
                .clone();
            match verifier_opt {
                Some(ref verifier) => Some(PersistedOidcState::from_verifier(
                    verifier,
                    role_grants,
                    external_only,
                )),
                None => {
                    let pending = self
                        .inner
                        .pending_oidc_metadata
                        .lock()
                        .map_err(|_| VartaError::internal("pending_oidc_metadata lock poisoned"))?
                        .clone();
                    pending.map(|(issuer, audience)| PersistedOidcState {
                        issuer,
                        audience,
                        hmac_secret_b64: None,
                        jwks_trust_anchor: None,
                        role_grants,
                    })
                }
            }
        };
        let tenant_quotas: BTreeMap<String, PersistedTenantQuota> = self
            .inner
            .tenant_mgr
            .snapshot_quotas()?
            .into_iter()
            .map(|(k, v)| (k, PersistedTenantQuota::from(v)))
            .collect();
        Ok(SecurityCatalogExtendedState {
            tenancy: PersistedTenancyState {
                tenant_by_user,
                roles_by_user,
                collection_tenants,
            },
            row_policies,
            oidc,
            tenant_quotas,
        })
    }

    fn persist_security_snapshot_locked(
        &self,
        data_dir: &Path,
        key_opt: Option<&EncryptionKey>,
        extended: &SecurityCatalogExtendedState,
    ) -> Result<u64> {
        let Some(key) = key_opt else {
            return Err(VartaError::forbidden(
                "durable security catalog requires disk encryption key",
            ));
        };
        let cat_path = data_dir.join(SECURITY_CATALOG_FILE);
        let marker_path = data_dir.join(SECURITY_CATALOG_INIT_MARKER);
        let current_gen = self
            .inner
            .security_catalog_gen
            .load(std::sync::atomic::Ordering::SeqCst);
        let current_ver = self
            .inner
            .security_catalog_version
            .load(std::sync::atomic::Ordering::SeqCst);
        let next_gen = current_gen.saturating_add(1).max(1);
        // Write VDBSECC2 catalog atomically BEFORE advancing the initialization marker to v2
        // so a crash between the two never bricks reopen.
        self.inner
            .security
            .save_encrypted_catalog_v2(&cat_path, key, next_gen, extended)?;
        self.inner
            .security_catalog_gen
            .store(next_gen, std::sync::atomic::Ordering::SeqCst);
        self.inner.security_catalog_version.store(
            SECURITY_CATALOG_V2_FORMAT_VERSION,
            std::sync::atomic::Ordering::SeqCst,
        );
        let marker_needs_update = if !path_exists_or_symlink(&marker_path) {
            true
        } else if current_ver < SECURITY_CATALOG_V2_FORMAT_VERSION {
            let _ = read_security_catalog_marker(&marker_path)?;
            true
        } else {
            read_security_catalog_marker(&marker_path)? < SECURITY_CATALOG_V2_FORMAT_VERSION
        };
        if marker_needs_update {
            atomic_write_and_replace(
                &data_dir.join("security_catalog.init.tmp"),
                &marker_path,
                SECURITY_CATALOG_V2_MARKER_BYTES,
            )?;
        }
        // Mirror monotonic security-catalog version/generation floor into manifest.vdb
        // strictly after catalog & marker are authoritative (`W71-WIN-03`).
        if let Some(ref journal_arc) = self.inner.journal {
            let mut guard = journal_arc
                .lock()
                .map_err(|_| VartaError::internal("journal lock poisoned"))?;
            guard.advance_security_catalog_floor(SECURITY_CATALOG_V2_FORMAT_VERSION, next_gen)?;
        }
        Ok(next_gen)
    }

    fn persist_security_catalog_if_enabled(&self) -> Result<()> {
        let _write_guard = self
            .inner
            .security_catalog_write_lock
            .lock()
            .map_err(|_| VartaError::internal("security_catalog_write_lock poisoned"))?;
        let Some((data_dir, key_opt)) = self.security_catalog_disk_target() else {
            return Ok(());
        };
        let extended = self.snapshot_security_extended_locked()?;
        let _ = self.persist_security_snapshot_locked(data_dir, key_opt, &extended)?;
        Ok(())
    }

    /// Deterministically advances the authentication clock (test/debug only).
    #[cfg(any(test, debug_assertions))]
    #[doc(hidden)]
    pub fn advance_auth_clock(&self, delta: std::time::Duration) -> Result<()> {
        self.inner.security.advance_clock(delta)
    }

    /// Authenticates credentials and returns an authenticated [`Session`].
    pub async fn authenticate(&self, creds: Credentials) -> Result<Session> {
        if self
            .inner
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(VartaError::storage_error("engine is shutting down"));
        }
        let req_id = Uuid::new_v4().to_string();
        let (principal, token) = self.inner.security.authenticate(&creds, &req_id)?;
        Ok(Session {
            engine: self.clone(),
            principal,
            token,
            seq_state: Arc::new(Mutex::new(varta_catalog::SessionSequenceState::default())),
        })
    }

    /// Validates a bearer token and returns an authenticated [`Session`].
    pub fn authenticate_token(&self, token: AuthToken) -> Result<Session> {
        if self
            .inner
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(VartaError::storage_error("engine is shutting down"));
        }
        let principal = self.inner.security.validate_token(&token)?;
        Ok(Session {
            engine: self.clone(),
            principal,
            token,
            seq_state: Arc::new(Mutex::new(varta_catalog::SessionSequenceState::default())),
        })
    }

    /// Returns the opaque non-secret monotonic handle bound to a valid bearer token.
    pub fn token_handle(&self, token: &AuthToken) -> Result<u64> {
        self.inner.security.token_handle(token)
    }

    /// Returns `true` if the bearer token identified by `handle` is still active and valid.
    pub fn is_token_handle_active(&self, handle: u64) -> bool {
        self.inner.security.is_token_handle_active(handle)
    }

    /// Revokes the bearer token identified by its opaque non-secret `handle`.
    pub fn revoke_token_by_handle(&self, handle: u64, request_id: &str) -> Result<bool> {
        self.inner
            .security
            .revoke_token_by_handle(handle, request_id)
    }

    /// Registers a tenant and its resource quota (`M12-02`, `S05`, `ADR-0039`).
    ///
    /// Persists `VDBSECC2` before committing in-memory quota state when durable security catalog
    /// is enabled.
    pub fn register_tenant(&self, tenant_id: &str, quota: TenantQuota) -> Result<()> {
        if tenant_id.trim().is_empty() {
            return Err(VartaError::invalid_query("tenant_id must not be empty"));
        }
        let _write_guard = self
            .inner
            .security_catalog_write_lock
            .lock()
            .map_err(|_| VartaError::internal("security_catalog_write_lock poisoned"))?;
        if let Some((data_dir, key_opt)) = self.security_catalog_disk_target() {
            let mut extended = self.snapshot_security_extended_locked()?;
            extended
                .tenant_quotas
                .insert(tenant_id.to_string(), PersistedTenantQuota::from(quota));
            let _ = self.persist_security_snapshot_locked(data_dir, key_opt, &extended)?;
        }
        self.inner.tenant_mgr.register_tenant(tenant_id, quota)
    }

    /// Assigns a user's tenant ID and policy roles (`S05`, `ADR-0039`).
    ///
    /// Persists `VDBSECC2` before committing in-memory maps when durable security catalog is enabled.
    pub fn assign_user_tenant_and_roles(
        &self,
        username: &str,
        tenant_id: &str,
        roles: BTreeSet<String>,
    ) -> Result<()> {
        let _write_guard = self
            .inner
            .security_catalog_write_lock
            .lock()
            .map_err(|_| VartaError::internal("security_catalog_write_lock poisoned"))?;
        if let Some((data_dir, key_opt)) = self.security_catalog_disk_target() {
            let mut extended = self.snapshot_security_extended_locked()?;
            extended
                .tenancy
                .tenant_by_user
                .insert(username.to_string(), tenant_id.to_string());
            extended
                .tenancy
                .roles_by_user
                .insert(username.to_string(), roles.clone());
            let _ = self.persist_security_snapshot_locked(data_dir, key_opt, &extended)?;
        }
        self.inner
            .tenant_by_user
            .lock()
            .map_err(|_| VartaError::internal("tenant_by_user lock poisoned"))?
            .insert(username.to_string(), tenant_id.to_string());
        self.inner
            .roles_by_user
            .lock()
            .map_err(|_| VartaError::internal("roles_by_user lock poisoned"))?
            .insert(username.to_string(), roles);
        self.inner
            .ephemeral_oidc_claims
            .lock()
            .map_err(|_| VartaError::internal("ephemeral_oidc_claims lock poisoned"))?
            .remove(username);
        Ok(())
    }

    /// Returns the explicitly assigned tenant ID for `username`, if any.
    pub fn assigned_tenant(&self, username: &str) -> Result<Option<String>> {
        Ok(self
            .inner
            .tenant_by_user
            .lock()
            .map_err(|_| VartaError::internal("tenant_by_user lock poisoned"))?
            .get(username)
            .cloned())
    }

    /// Assigns a collection to a tenant (`default` if unassigned) (`S05`, `ADR-0039`).
    ///
    /// Persists `VDBSECC2` before committing in-memory maps when durable security catalog is enabled.
    pub fn set_collection_tenant(&self, collection: &str, tenant_id: &str) -> Result<()> {
        let _write_guard = self
            .inner
            .security_catalog_write_lock
            .lock()
            .map_err(|_| VartaError::internal("security_catalog_write_lock poisoned"))?;
        if let Some((data_dir, key_opt)) = self.security_catalog_disk_target() {
            let mut extended = self.snapshot_security_extended_locked()?;
            extended
                .tenancy
                .collection_tenants
                .insert(collection.to_string(), tenant_id.to_string());
            let _ = self.persist_security_snapshot_locked(data_dir, key_opt, &extended)?;
        }
        self.inner
            .collection_tenants
            .lock()
            .map_err(|_| VartaError::internal("collection_tenants lock poisoned"))?
            .insert(collection.to_string(), tenant_id.to_string());
        Ok(())
    }

    fn remove_collection_tenant_if_present(&self, collection: &str) -> Result<()> {
        let _write_guard = self
            .inner
            .security_catalog_write_lock
            .lock()
            .map_err(|_| VartaError::internal("security_catalog_write_lock poisoned"))?;
        let present = self
            .inner
            .collection_tenants
            .lock()
            .map_err(|_| VartaError::internal("collection_tenants lock poisoned"))?
            .contains_key(collection);
        if !present {
            return Ok(());
        }
        if let Some((data_dir, key_opt)) = self.security_catalog_disk_target() {
            let mut extended = self.snapshot_security_extended_locked()?;
            extended.tenancy.collection_tenants.remove(collection);
            let _ = self.persist_security_snapshot_locked(data_dir, key_opt, &extended)?;
        }
        self.inner
            .collection_tenants
            .lock()
            .map_err(|_| VartaError::internal("collection_tenants lock poisoned"))?
            .remove(collection);
        Ok(())
    }

    /// Returns `true` if `collection` carries an admin-owned protected policy
    /// (row/field policy or guarded-mutation requirement) (`VQL11`, `LS13`).
    pub fn is_protected_collection(&self, collection: &str) -> Result<bool> {
        let has_row_policy = self
            .inner
            .row_policies
            .lock()
            .map_err(|_| VartaError::internal("row_policies lock poisoned"))?
            .contains_key(collection);
        Ok(has_row_policy || self.is_guarded_mutation_required(collection)?)
    }

    /// Principal-checked variant of [`Self::set_row_field_policy`]: only global admins may
    /// define or replace protected row/field policy (`VQL11`, `LS13`). Audited.
    pub fn set_row_field_policy_as(
        &self,
        principal: &Principal,
        collection: &str,
        policy: RowFieldPolicy,
    ) -> Result<()> {
        let req_id = Uuid::new_v4().to_string();
        let (actor_tenant, _) = self.user_tenant_and_roles(principal)?;
        if !principal.has_permission(Permission::Admin, "*") {
            let _ = self.inner.chained_audit.append(
                &principal.username,
                &actor_tenant,
                "protected_policy_set",
                Some(collection.to_string()),
                "deny",
                &req_id,
                "forbidden:not_admin",
            );
            return Err(opaque_forbidden());
        }
        self.set_row_field_policy(collection, policy)?;
        let _ = self.inner.chained_audit.append(
            &principal.username,
            &actor_tenant,
            "protected_policy_set",
            Some(collection.to_string()),
            "allow",
            &req_id,
            "ok",
        );
        Ok(())
    }

    /// Attaches a [`RowFieldPolicy`] to a collection (`M12-04`, `S05`, `ADR-0039`).
    ///
    /// Trusted embedded-host API; network/principal callers must use
    /// [`Self::set_row_field_policy_as`]. Persists `VDBSECC2` before committing in-memory state
    /// when durable security catalog is enabled.
    pub fn set_row_field_policy(&self, collection: &str, policy: RowFieldPolicy) -> Result<()> {
        let _write_guard = self
            .inner
            .security_catalog_write_lock
            .lock()
            .map_err(|_| VartaError::internal("security_catalog_write_lock poisoned"))?;
        if let Some((data_dir, key_opt)) = self.security_catalog_disk_target() {
            let mut extended = self.snapshot_security_extended_locked()?;
            extended.row_policies.insert(
                collection.to_string(),
                PersistedRowFieldPolicy::from(&policy),
            );
            let _ = self.persist_security_snapshot_locked(data_dir, key_opt, &extended)?;
        }
        self.inner
            .row_policies
            .lock()
            .map_err(|_| VartaError::internal("row_policies lock poisoned"))?
            .insert(collection.to_string(), policy);
        Ok(())
    }

    /// Configures OIDC HS256 verification and role-to-RBAC-grant mapping (`M12-03`, `S05`, `ADR-0039`).
    ///
    /// Persists `VDBSECC2` before committing in-memory state when durable security catalog is
    /// enabled. When `EngineConfig.oidc_secret_external_only` is `true`, omits `hmac_secret` from
    /// disk while keeping `verifier` active in memory for the current process.
    pub fn configure_oidc(
        &self,
        verifier: OidcVerifier,
        role_grants: HashMap<String, BTreeMap<String, BTreeSet<Permission>>>,
    ) -> Result<()> {
        let _write_guard = self
            .inner
            .security_catalog_write_lock
            .lock()
            .map_err(|_| VartaError::internal("security_catalog_write_lock poisoned"))?;
        if let Some((data_dir, key_opt)) = self.security_catalog_disk_target() {
            let mut extended = self.snapshot_security_extended_locked()?;
            let grants_btree: BTreeMap<String, BTreeMap<String, BTreeSet<Permission>>> =
                role_grants
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
            extended.oidc = Some(PersistedOidcState::from_verifier(
                &verifier,
                grants_btree,
                self.inner.config.oidc_secret_external_only,
            ));
            let _ = self.persist_security_snapshot_locked(data_dir, key_opt, &extended)?;
        }
        *self
            .inner
            .oidc_verifier
            .lock()
            .map_err(|_| VartaError::internal("oidc_verifier lock poisoned"))? = Some(verifier);
        *self
            .inner
            .oidc_role_grants
            .lock()
            .map_err(|_| VartaError::internal("oidc_role_grants lock poisoned"))? = role_grants;
        *self
            .inner
            .pending_oidc_metadata
            .lock()
            .map_err(|_| VartaError::internal("pending_oidc_metadata lock poisoned"))? = None;
        self.inner
            .oidc_secret_loaded_externally
            .store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    /// Supplies the external HS256 secret for a `VDBSECC2` catalog loaded with
    /// `oidc_secret_external_only` (`ADR-0039`). Never persists the secret to disk.
    pub fn supply_oidc_hmac_secret(&self, hmac_secret: EncryptionKey) -> Result<()> {
        let _write_guard = self
            .inner
            .security_catalog_write_lock
            .lock()
            .map_err(|_| VartaError::internal("security_catalog_write_lock poisoned"))?;
        let (issuer, audience) = {
            let pending = self
                .inner
                .pending_oidc_metadata
                .lock()
                .map_err(|_| VartaError::internal("pending_oidc_metadata lock poisoned"))?;
            pending.clone().ok_or_else(|| {
                VartaError::not_found(
                    "no pending external-only OIDC configuration awaiting HMAC secret",
                )
            })?
        };
        let verifier = OidcVerifier::new(OidcConfig {
            issuer,
            audience,
            hmac_secret,
        });
        *self
            .inner
            .oidc_verifier
            .lock()
            .map_err(|_| VartaError::internal("oidc_verifier lock poisoned"))? = Some(verifier);
        *self
            .inner
            .pending_oidc_metadata
            .lock()
            .map_err(|_| VartaError::internal("pending_oidc_metadata lock poisoned"))? = None;
        self.inner
            .oidc_secret_loaded_externally
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    /// Authenticates an OIDC HS256 JWT and returns an authenticated [`Session`] (`M12-03`, `S05`).
    pub async fn authenticate_oidc(&self, jwt: &str, now_unix: u64) -> Result<Session> {
        if self
            .inner
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(VartaError::storage_error("engine is shutting down"));
        }
        let req_id = Uuid::new_v4().to_string();
        let verifier = self
            .inner
            .oidc_verifier
            .lock()
            .map_err(|_| VartaError::internal("oidc_verifier lock poisoned"))?
            .clone()
            .ok_or_else(|| VartaError::unauthenticated("OIDC authentication is not configured"))?;
        let claims = match verifier.verify_token(jwt, now_unix) {
            Ok(c) => c,
            Err(e) => {
                let _ = self.inner.chained_audit.append(
                    "anonymous",
                    "default",
                    "oidc_login",
                    None,
                    "deny",
                    &req_id,
                    "unauthenticated",
                );
                return Err(e);
            }
        };

        let mut grants: BTreeMap<String, BTreeSet<Permission>> = BTreeMap::new();
        {
            let role_map = self
                .inner
                .oidc_role_grants
                .lock()
                .map_err(|_| VartaError::internal("oidc_role_grants lock poisoned"))?;
            for role in &claims.roles {
                if let Some(col_grants) = role_map.get(role) {
                    for (coll, perms) in col_grants {
                        grants
                            .entry(coll.clone())
                            .or_default()
                            .extend(perms.iter().copied());
                    }
                }
            }
        }
        let roles: BTreeSet<String> = claims.roles.iter().cloned().collect();
        // Bind federated claims strictly to ephemeral in-memory state (`ADR-0039`) so OIDC
        // logins never trigger full `security_catalog.vdb` fsync write amplification and never
        // overwrite persistent local-user assignments.
        {
            let mut eph = self
                .inner
                .ephemeral_oidc_claims
                .lock()
                .map_err(|_| VartaError::internal("ephemeral_oidc_claims lock poisoned"))?;
            if !eph.contains_key(&claims.sub) && eph.len() >= MAX_EPHEMERAL_OIDC_CLAIMS {
                return Err(VartaError::resource_limit(
                    "ephemeral OIDC session claim cache capacity exceeded",
                ));
            }
            eph.insert(claims.sub.clone(), (claims.tenant_id.clone(), roles));
        }
        let principal = Principal {
            username: claims.sub.clone(),
            grants,
        };
        let token = self
            .inner
            .security
            .issue_federated_session(principal.clone(), &req_id)?;
        let _ = self.inner.chained_audit.append(
            &claims.sub,
            &claims.tenant_id,
            "oidc_login",
            None,
            "allow",
            &req_id,
            "ok",
        );
        Ok(Session {
            engine: self.clone(),
            principal,
            token,
            seq_state: Arc::new(Mutex::new(varta_catalog::SessionSequenceState::default())),
        })
    }

    /// Returns a snapshot of the tamper-evident chained audit log (`M12-04`, `S05`).
    pub fn audit_chain_entries(&self) -> Result<Vec<ChainedAuditEntry>> {
        self.inner.chained_audit.entries()
    }

    /// Retrieves historical audit entries strictly after `after_seq` (`OD-118`).
    pub fn historical_audit_entries(
        &self,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<ChainedAuditEntry>> {
        self.inner
            .chained_audit
            .historical_entries(after_seq, limit)
    }

    /// Returns observable audit queue, retention, and durability telemetry (`OD-118`).
    pub fn audit_stats(&self) -> Result<AuditStats> {
        self.inner.chained_audit.stats()
    }

    /// Returns observable CDC queue, retention, and consumer telemetry (`OD-119`).
    pub fn cdc_stats(&self) -> Result<CdcStats> {
        self.inner.cdc_store.stats()
    }

    /// Returns observable SSI lock/history/abort telemetry (`M15-E`, `ADR-0018`).
    pub fn ssi_stats(&self) -> Result<SsiStats> {
        self.inner.txn_mgr.ssi_stats()
    }

    /// Returns the engine's configured default transaction [`IsolationLevel`].
    pub fn default_isolation(&self) -> IsolationLevel {
        self.inner.config.txn_config.default_isolation
    }

    /// Verifies the cryptographic SHA-256 hash chain across retained in-memory audit entries (`M12-04`, `S05`).
    pub fn verify_audit_chain(&self) -> Result<()> {
        self.inner.chained_audit.verify_chain()
    }

    /// Verifies the cryptographic SHA-256 hash chain across all retained durable audit segments (`OD-118`).
    pub fn verify_durable_audit_chain(&self) -> Result<()> {
        self.inner.chained_audit.verify_durable_chain()
    }

    /// Flushes durable audit and CDC buffers (`OD-118`, `OD-119`).
    pub fn flush_streams(&self) -> Result<()> {
        self.inner.chained_audit.flush()?;
        self.inner.cdc_store.flush()?;
        Ok(())
    }

    /// Appends a chained audit entry for server-level administrative operations (`GAP-09`).
    pub fn record_admin_audit(
        &self,
        actor: &str,
        action: &str,
        target: Option<&str>,
        decision: &str,
        req_id: &str,
        outcome: &str,
    ) {
        self.record_admin_audit_for_tenant(
            actor, "default", action, target, decision, req_id, outcome,
        );
    }

    /// Appends a chained audit entry scoped to an explicit tenant ID.
    #[allow(clippy::too_many_arguments)]
    pub fn record_admin_audit_for_tenant(
        &self,
        actor: &str,
        tenant_id: &str,
        action: &str,
        target: Option<&str>,
        decision: &str,
        req_id: &str,
        outcome: &str,
    ) {
        let _ = self.inner.chained_audit.append(
            actor,
            tenant_id,
            action,
            target.map(ToString::to_string),
            decision,
            req_id,
            outcome,
        );
    }

    /// Injects a deterministic storage [`Failpoint`] on the active `DiskJournal` / `GroupCommitter` (`S09`).
    pub fn set_storage_failpoint(&self, fp: Failpoint) -> Result<()> {
        if let Some(ref gc_slot) = self.inner.group_committer {
            let guard = gc_slot
                .lock()
                .map_err(|_| VartaError::internal("group_committer lock poisoned"))?;
            guard.set_failpoint(fp);
        }
        if let Some(ref j_arc) = self.inner.journal {
            let guard = j_arc
                .lock()
                .map_err(|_| VartaError::internal("journal lock poisoned"))?;
            guard.set_failpoint(fp);
        }
        Ok(())
    }

    /// Returns [`GroupCommitStats`] when batched group commit is enabled (`S09`).
    pub fn group_commit_stats(&self) -> Option<GroupCommitStats> {
        let gc_slot = self.inner.group_committer.as_ref()?;
        let guard = gc_slot.lock().ok()?;
        Some(guard.stats())
    }

    /// Returns [`HybridCacheStats`] for the bounded block cache (`S09`).
    pub fn hybrid_cache_stats(&self) -> HybridCacheStats {
        self.inner.hybrid_cache.stats()
    }

    /// Reclaims superseded MVCC versions no longer visible to any active snapshot.
    pub fn gc_versions(&self) -> Result<usize> {
        let reclaimed = self.inner.txn_mgr.gc_versions()?;
        self.inner
            .gc_runs_completed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .gc_versions_reclaimed
            .fetch_add(reclaimed as u64, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .metric_registry
            .inc_counter("varta_gc_runs_completed", BTreeMap::new(), 1);
        if reclaimed > 0 {
            self.inner.metric_registry.inc_counter(
                "varta_gc_versions_reclaimed",
                BTreeMap::new(),
                reclaimed as u64,
            );
        }
        Ok(reclaimed)
    }

    /// Runs a single-flight consistent checkpoint in Disk mode, waiting if another checkpoint is in flight.
    pub async fn checkpoint(&self) -> Result<u64> {
        self.checkpoint_internal().await
    }

    /// Runs a single-flight consistent checkpoint in Disk mode and returns the atomically
    /// captured `(wal_seq, commit_seq)` pair (`R-12`, `ADR-0040`).
    pub async fn checkpoint_outcome(&self) -> Result<CheckpointOutcome> {
        self.checkpoint_internal_outcome().await
    }

    async fn checkpoint_internal(&self) -> Result<u64> {
        self.checkpoint_internal_outcome().await.map(|o| o.wal_seq)
    }

    async fn checkpoint_internal_outcome(&self) -> Result<CheckpointOutcome> {
        let _sf = self.inner.checkpoint_mutex.lock().await;
        self.run_checkpoint_blocking().await
    }

    async fn checkpoint_internal_try(&self) -> Result<u64> {
        let Ok(_sf) = self.inner.checkpoint_mutex.try_lock() else {
            return Ok(0);
        };
        self.run_checkpoint_blocking().await.map(|o| o.wal_seq)
    }

    /// Returns a point-in-time liveness and checkpoint-gate telemetry snapshot (`Wave 17`).
    pub fn liveness_snapshot(&self, cfg: LivenessConfig) -> EngineLivenessSnapshot {
        let active_snapshots = self.inner.txn_mgr.active_snapshot_count().unwrap_or(0) as u64;
        let maintenance_errors = self
            .inner
            .maintenance_errors
            .load(std::sync::atomic::Ordering::Relaxed);
        self.inner.liveness.snapshot(
            cfg,
            self.inner.config.lifecycle_config.auto_maintenance,
            active_snapshots,
            maintenance_errors,
        )
    }

    pub(crate) fn checkpoint_write_read_guard(&self) -> Result<std::sync::RwLockReadGuard<'_, ()>> {
        self.inner.liveness.inc_gate_waiters();
        let t0 = std::time::Instant::now();
        let res = self
            .inner
            .checkpoint_write_gate
            .read()
            .map_err(|_| VartaError::internal("checkpoint_write_gate lock poisoned"));
        self.inner
            .liveness
            .record_gate_wait_us(t0.elapsed().as_micros() as u64);
        self.inner.liveness.dec_gate_waiters();
        self.inner.liveness.record_commit();
        res
    }

    async fn run_checkpoint_blocking(&self) -> Result<CheckpointOutcome> {
        let bg_guard = self.try_enter_bg_op()?;
        let engine = self.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine,
                _bg: bg_guard,
            };
            let engine = &holder.engine;
            struct InFlightGuard<'a>(&'a liveness::LivenessTracker);
            impl Drop for InFlightGuard<'_> {
                fn drop(&mut self) {
                    self.0.set_checkpoint_in_flight(false);
                }
            }
            let Some(ref journal_arc) = engine.inner.journal else {
                return Err(VartaError::unsupported(
                    "checkpoint is only supported in Disk durability mode",
                ));
            };
            engine.inner.liveness.set_checkpoint_in_flight(true);
            let _in_flight_guard = InFlightGuard(&engine.inner.liveness);
            // Serialize checkpoint snapshot export + WAL truncation against concurrent commits
            // so no committed WAL entry can land between export and wal_file.set_len(0).
            let gate_wait_t0 = std::time::Instant::now();
            let _write_gate = engine
                .inner
                .checkpoint_write_gate
                .write()
                .map_err(|_| VartaError::internal("checkpoint_write_gate lock poisoned"))?;
            engine
                .inner
                .liveness
                .record_gate_wait_us(gate_wait_t0.elapsed().as_micros() as u64);
            let gate_hold_t0 = std::time::Instant::now();
            struct HoldTimer<'a>(&'a liveness::LivenessTracker, std::time::Instant);
            impl Drop for HoldTimer<'_> {
                fn drop(&mut self) {
                    self.0
                        .record_gate_hold_us(self.1.elapsed().as_micros() as u64);
                }
            }
            let hold_timer = HoldTimer(&engine.inner.liveness, gate_hold_t0);

            let use_concurrent = engine.inner.config.lifecycle_config.concurrent_checkpoint
                && engine.inner.group_committer.is_none();

            if use_concurrent {
                let tx = engine.inner.txn_mgr.begin()?;
                let snap_seq = tx.snapshot_seq();
                let cat_snapshot = {
                    let guard = engine
                        .inner
                        .catalog
                        .lock()
                        .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                    guard.clone()
                };
                let branches = Session::build_checkpoint_branches(&engine.inner.txn_mgr)?;
                let min_retained_seq = engine.inner.txn_mgr.min_retained_seq()?;
                let (idempotency_markers, idempotency_fingerprints) = {
                    let guard = engine
                        .inner
                        .idempotency
                        .lock()
                        .map_err(|_| VartaError::internal("idempotency lock poisoned"))?;
                    guard.snapshot(snap_seq)
                };
                let (ckpt_seq, next_gen, dir_buf, max_frame_bytes) = {
                    let j = journal_arc
                        .lock()
                        .map_err(|_| VartaError::internal("journal lock poisoned"))?;
                    (
                        j.last_seq().max(snap_seq),
                        j.next_checkpoint_generation(),
                        j.dir().to_path_buf(),
                        j.max_frame_bytes(),
                    )
                };
                // Release the exclusive write gate immediately after pinning the MVCC snapshot
                // and capturing the WAL watermark so foreground writes proceed concurrently.
                drop(_write_gate);
                drop(hold_timer);

                #[cfg(test)]
                if let Some((entered, committed)) = test_ckpt_hooks::AFTER_SNAPSHOT_HOOK
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                {
                    entered.wait();
                    committed.wait();
                }

                struct RollbackGuard(Option<varta_txn::Transaction>);
                impl Drop for RollbackGuard {
                    fn drop(&mut self) {
                        if let Some(t) = self.0.take() {
                            t.rollback();
                        }
                    }
                }
                let _tx_pin = RollbackGuard(Some(tx));

                let mut coll_defs = BTreeMap::new();
                for coll_name in cat_snapshot.list_collections() {
                    let def = cat_snapshot.get_collection(coll_name)?.clone();
                    coll_defs.insert(coll_name.to_string(), def);
                }

                let cipher = match &engine.inner.config.durability {
                    DurabilityMode::Disk { disk_config, .. } => {
                        disk_config.encryption_key.as_ref().map(AeadCipher::new)
                    }
                    DurabilityMode::Memory => None,
                };
                let rules = cat_snapshot.list_rules();
                let sequences = cat_snapshot.all_sequences();
                let (idx_name, _idx) = varta_storage::write_chunked_live_checkpoint_with(
                    &dir_buf,
                    ckpt_seq,
                    max_frame_bytes,
                    cipher.as_ref(),
                    next_gen,
                    varta_storage::DEFAULT_LIVE_CKPT_CHUNK_BYTES,
                    |writer| {
                        stream_checkpoint_state_json(
                            writer,
                            ckpt_seq,
                            snap_seq,
                            &coll_defs,
                            &engine.inner.txn_mgr,
                            &branches,
                            min_retained_seq,
                            &rules,
                            &sequences,
                            &idempotency_markers,
                            &idempotency_fingerprints,
                        )
                    },
                )?;
                let mut j = journal_arc
                    .lock()
                    .map_err(|_| VartaError::internal("journal lock poisoned"))?;
                j.publish_chunked_checkpoint_and_reclaim_wal(ckpt_seq, next_gen, idx_name)?;
                return Ok(CheckpointOutcome {
                    wal_seq: ckpt_seq,
                    commit_seq: Some(snap_seq),
                });
            }

            let _hold_timer = hold_timer;

            let tx = engine.inner.txn_mgr.begin()?;
            let seq = tx.snapshot_seq();
            let cat_snapshot = {
                let guard = engine
                    .inner
                    .catalog
                    .lock()
                    .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                guard.clone()
            };

            let mut coll_defs = BTreeMap::new();
            for coll_name in cat_snapshot.list_collections() {
                let def = cat_snapshot.get_collection(coll_name)?.clone();
                coll_defs.insert(coll_name.to_string(), def);
            }

            let branches = Session::build_checkpoint_branches(&engine.inner.txn_mgr)?;
            let min_retained_seq = engine.inner.txn_mgr.min_retained_seq()?;
            let (idempotency_markers, idempotency_fingerprints) = {
                let guard = engine
                    .inner
                    .idempotency
                    .lock()
                    .map_err(|_| VartaError::internal("idempotency lock poisoned"))?;
                guard.snapshot(seq)
            };
            let gc_last_seq = engine
                .inner
                .group_committer
                .as_ref()
                .and_then(|slot| slot.lock().ok().map(|g| g.stats().last_seq))
                .unwrap_or(0);
            // Acquire journal_arc strictly AFTER txn_mgr/group_committer queries to preserve
            // lock ordering (txn_mgr -> journal) and prevent AB-BA deadlock with concurrent commits.
            let (ckpt_seq, next_gen, dir_buf, max_frame_bytes) = {
                let j = journal_arc
                    .lock()
                    .map_err(|_| VartaError::internal("journal lock poisoned"))?;
                (
                    j.last_seq().max(gc_last_seq).max(seq),
                    j.next_checkpoint_generation(),
                    j.dir().to_path_buf(),
                    j.max_frame_bytes(),
                )
            };
            let cipher = match &engine.inner.config.durability {
                DurabilityMode::Disk { disk_config, .. } => {
                    disk_config.encryption_key.as_ref().map(AeadCipher::new)
                }
                DurabilityMode::Memory => None,
            };
            let rules = cat_snapshot.list_rules();
            let sequences = cat_snapshot.all_sequences();
            let (idx_name, _idx) = varta_storage::write_chunked_live_checkpoint_with(
                &dir_buf,
                ckpt_seq,
                max_frame_bytes,
                cipher.as_ref(),
                next_gen,
                varta_storage::DEFAULT_LIVE_CKPT_CHUNK_BYTES,
                |writer| {
                    stream_checkpoint_state_json(
                        writer,
                        ckpt_seq,
                        seq,
                        &coll_defs,
                        &engine.inner.txn_mgr,
                        &branches,
                        min_retained_seq,
                        &rules,
                        &sequences,
                        &idempotency_markers,
                        &idempotency_fingerprints,
                    )
                },
            )?;
            tx.rollback();
            let mut j = journal_arc
                .lock()
                .map_err(|_| VartaError::internal("journal lock poisoned"))?;
            j.publish_chunked_checkpoint_and_reclaim_wal(ckpt_seq, next_gen, idx_name)?;
            drop(j);

            if let (
                Some(ref gc_slot),
                Some(ref data_dir),
                DurabilityMode::Disk { disk_config, .. },
            ) = (
                &engine.inner.group_committer,
                &engine.inner.data_dir,
                &engine.inner.config.durability,
            ) {
                if let Some(ref gc_cfg) = disk_config.group_commit {
                    let cipher = disk_config.encryption_key.as_ref().map(AeadCipher::new);
                    let fresh_gc = GroupCommitter::open(
                        data_dir.join("wal.log"),
                        ckpt_seq,
                        disk_config.max_frame_bytes,
                        cipher,
                        *gc_cfg,
                    )?;
                    let mut guard = gc_slot
                        .lock()
                        .map_err(|_| VartaError::internal("group_committer lock poisoned"))?;
                    *guard = Arc::new(fresh_gc);
                }
            }
            Ok(CheckpointOutcome {
                wal_seq: ckpt_seq,
                commit_seq: Some(seq),
            })
        })
        .await
        .map_err(|e| VartaError::internal(format!("checkpoint panicked: {e}")))??;

        self.inner
            .checkpoints_completed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.liveness.record_checkpoint();
        self.inner
            .metric_registry
            .inc_counter("varta_checkpoints_completed", BTreeMap::new(), 1);
        Ok(outcome)
    }

    /// Exports a collection's committed snapshot to an encrypted `VDBS` v2 segment file (`M8`, `S09`).
    pub fn write_v2_segment(&self, collection: &str, segment_path: &Path) -> Result<usize> {
        let tx = self.inner.txn_mgr.begin()?;
        let mut docs = tx.scan(collection)?;
        let seq = tx.snapshot_seq();
        tx.rollback();
        docs.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));

        let cipher = match &self.inner.config.durability {
            DurabilityMode::Disk { disk_config, .. } => {
                disk_config.encryption_key.as_ref().map(AeadCipher::new)
            }
            DurabilityMode::Memory => None,
        };
        let mut writer = SegmentWriter::create(
            segment_path,
            SegmentWriteOptions::new(1, 0),
            docs.len().max(1),
            cipher,
        )?;
        for d in &docs {
            let canonical = varta_types::to_canonical_json_string(&Value::Object(d.to_object()))?;
            writer.push(SegmentRecord {
                collection: collection.to_string(),
                id: d.id.as_str().to_string(),
                commit_seq: seq,
                doc_canonical_json: Some(canonical),
            })?;
        }
        writer.finish()?;
        Ok(docs.len())
    }

    /// Reads a record from a `VDBS` v2 segment through the engine's bounded [`HybridBlockCache`] (`M8`, `S09`).
    pub fn read_v2_segment_record(
        &self,
        segment_path: &Path,
        collection: &str,
        id: &str,
    ) -> Result<Option<String>> {
        let (max_frame_bytes, cipher) = match &self.inner.config.durability {
            DurabilityMode::Disk { disk_config, .. } => (
                disk_config.max_frame_bytes,
                disk_config.encryption_key.as_ref().map(AeadCipher::new),
            ),
            DurabilityMode::Memory => (16 * 1024 * 1024, None),
        };
        let reader = SegmentReader::open(segment_path, max_frame_bytes, cipher)?;
        let rec = reader.get_visible(collection, id, u64::MAX, Some(&self.inner.hybrid_cache))?;
        Ok(rec.flatten())
    }

    fn user_tenant_and_roles(&self, principal: &Principal) -> Result<(String, BTreeSet<String>)> {
        let persistent_tenant = self
            .inner
            .tenant_by_user
            .lock()
            .map_err(|_| VartaError::internal("tenant_by_user lock poisoned"))?
            .get(&principal.username)
            .cloned();
        let persistent_roles = self
            .inner
            .roles_by_user
            .lock()
            .map_err(|_| VartaError::internal("roles_by_user lock poisoned"))?
            .get(&principal.username)
            .cloned();
        let eph = if persistent_tenant.is_none() || persistent_roles.is_none() {
            self.inner
                .ephemeral_oidc_claims
                .lock()
                .map_err(|_| VartaError::internal("ephemeral_oidc_claims lock poisoned"))?
                .get(&principal.username)
                .cloned()
        } else {
            None
        };
        let tenant = persistent_tenant
            .or_else(|| eph.as_ref().map(|(t, _)| t.clone()))
            .unwrap_or_else(|| "default".to_string());
        let mut roles = persistent_roles
            .or_else(|| eph.map(|(_, r)| r))
            .unwrap_or_default();
        if principal.has_permission(Permission::Admin, "*") {
            roles.insert("owner".to_string());
        }
        Ok((tenant, roles))
    }

    fn collection_tenant(&self, collection: &str) -> Result<String> {
        Ok(self
            .inner
            .collection_tenants
            .lock()
            .map_err(|_| VartaError::internal("collection_tenants lock poisoned"))?
            .get(collection)
            .cloned()
            .unwrap_or_else(|| "default".to_string()))
    }

    pub(crate) fn ensure_direct_mutation_allowed(&self, ir: &IrStatement) -> Result<()> {
        match ir {
            IrStatement::Update { collection, .. } | IrStatement::Delete { collection, .. }
                if self.is_guarded_mutation_required(collection)? =>
            {
                return Err(VartaError::forbidden(format!(
                    "direct mutation on '{collection}' denied: guarded mutation preview and approval required"
                )));
            }
            IrStatement::Merge(m) if self.is_guarded_mutation_required(&m.target_collection)? => {
                return Err(VartaError::forbidden(format!(
                    "direct mutation on '{}' denied: guarded mutation preview and approval required",
                    m.target_collection
                )));
            }
            IrStatement::TransactionBlock(stmts) => {
                for s in stmts {
                    self.ensure_direct_mutation_allowed(s)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn attach_and_validate_check_constraints(&self, plan: &mut PhysicalPlan) -> Result<()> {
        match plan {
            PhysicalPlan::Insert {
                collection, doc, ..
            } => {
                // Populate PostgreSQL GENERATED {ALWAYS | BY DEFAULT} AS IDENTITY columns
                // and DEFAULT gen_random_uuid() / UUID canonical normalization before CHECK validation.
                type IdentityCols = Vec<(String, varta_catalog::IdentitySpec)>;
                type UuidCols = Vec<(String, bool)>;
                let (identity_cols, uuid_cols): (IdentityCols, UuidCols) = {
                    let cat = self
                        .inner
                        .catalog
                        .lock()
                        .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                    cat.get_collection(collection)
                        .ok()
                        .and_then(|meta| meta.schema.as_ref())
                        .map(|schema| {
                            let ids = schema
                                .fields
                                .iter()
                                .filter_map(|(name, fd)| {
                                    fd.identity
                                        .as_ref()
                                        .map(|spec| (name.clone(), spec.clone()))
                                })
                                .collect();
                            let uuids = schema
                                .fields
                                .iter()
                                .filter(|(_, fd)| fd.is_uuid || fd.default_gen_uuid)
                                .map(|(name, fd)| (name.clone(), fd.default_gen_uuid))
                                .collect();
                            (ids, uuids)
                        })
                        .unwrap_or_default()
                };
                for (col, spec) in identity_cols {
                    let omitted = match doc.fields.get(&col) {
                        None | Some(Value::Null) => true,
                        Some(_) => false,
                    };
                    if omitted {
                        let (_sid, _gen, next_val) =
                            self.advance_sequence_durable("public", &spec.sequence_name)?;
                        doc.fields.insert(col, Value::Int(next_val));
                    } else if spec.always {
                        return Err(VartaError::invalid_query(format!(
                            "cannot insert a non-DEFAULT value into column '{col}' defined as GENERATED ALWAYS AS IDENTITY"
                        )));
                    }
                }
                for (col, default_gen_uuid) in uuid_cols {
                    match doc.fields.get(&col) {
                        None | Some(Value::Null) if default_gen_uuid => {
                            doc.fields
                                .insert(col, Value::String(varta_types::generate_uuid_v4()));
                        }
                        Some(Value::String(raw)) => {
                            let canon = varta_types::normalize_uuid(raw)?;
                            doc.fields.insert(col, Value::String(canon));
                        }
                        _ => {}
                    }
                }
                let checks = self.bind_collection_check_exprs(collection)?;
                if !checks.is_empty() {
                    let row_obj = doc.to_object();
                    for chk in &checks {
                        if !eval_row_check(&row_obj, chk)? {
                            return Err(VartaError::check_violation(
                                varta_types::ErrorCode::ConstraintViolation,
                                "CHECK constraint violated on INSERT",
                            ));
                        }
                    }
                }
                Ok(())
            }
            PhysicalPlan::Update {
                collection,
                check_exprs,
                ..
            }
            | PhysicalPlan::Merge {
                target_collection: collection,
                check_exprs,
                ..
            } => {
                *check_exprs = self.bind_collection_check_exprs(collection)?;
                Ok(())
            }
            PhysicalPlan::TransactionBlock(steps) => {
                for step in steps {
                    self.attach_and_validate_check_constraints(step)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn bind_collection_check_exprs(&self, collection: &str) -> Result<Vec<BoundExpr>> {
        let raw_exprs = {
            let cat = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            let coll = cat.get_collection(collection)?;
            coll.schema
                .as_ref()
                .map(|s| s.check_expressions.clone())
                .unwrap_or_default()
        };
        let empty_params = Params::new();
        let mut bound = Vec::with_capacity(raw_exprs.len());
        for raw in raw_exprs {
            let ast = varta_sql::parse_sql_check_expr(&raw, &self.inner.config.vql_limits)?;
            bound.push(varta_query::planner::bind_expr(
                &ast,
                &empty_params,
                &self.inner.config.limits,
            )?);
        }
        Ok(bound)
    }

    fn collections_have_active_rules(&self, collections: &[String]) -> Result<bool> {
        if collections.is_empty() {
            return Ok(false);
        }
        let cat = self
            .inner
            .catalog
            .lock()
            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
        Ok(!cat.rules_for_collections(collections).is_empty())
    }

    fn evaluate_rule_assertion_in_txn(
        &self,
        rule_name: &str,
        rule_version: u64,
        assertion_sql: &str,
        tx: &mut Transaction,
    ) -> Result<()> {
        let ir = parse_sql_to_ir(assertion_sql, &self.inner.config.vql_limits)?;
        if varta_ir::statement_effect(&ir) != varta_ir::IrEffect::Read {
            return Err(VartaError::invalid_query(format!(
                "VartaRule '{rule_name}' assertion must be a read-only SELECT query"
            )));
        }
        let auth = AllowAllAuthorizer;
        let plan = {
            let cat = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            plan_ir_statement(&ir, &cat, &Params::new(), &self.inner.config.limits, &auth)?
        };
        let out = execute_in_txn(
            tx,
            &plan,
            &self.inner.config.exec_limits,
            &CancelToken::new(),
        )?;
        match out {
            QueryOutput::Rows { chunks, .. } => {
                for chunk in chunks {
                    for row in chunk {
                        if row.len() != 1 {
                            return Err(VartaError::invalid_query(format!(
                                "VartaRule '{rule_name}' assertion must project exactly 1 boolean column"
                            )));
                        }
                        let val = row.into_values().next().unwrap_or(Value::Null);
                        match val {
                            Value::Bool(true) => {}
                            Value::Bool(false) | Value::Null => {
                                return Err(VartaError::constraint_violation(format!(
                                    "VartaRule '{rule_name}' v{rule_version} violated"
                                )));
                            }
                            _ => {
                                return Err(VartaError::invalid_query(format!(
                                    "VartaRule '{rule_name}' assertion must evaluate to boolean"
                                )));
                            }
                        }
                    }
                }
                Ok(())
            }
            _ => Err(VartaError::invalid_query(format!(
                "VartaRule '{rule_name}' assertion must return rows"
            ))),
        }
    }

    fn enforce_rules_before_commit(
        &self,
        _principal: &Principal,
        tx: &mut Transaction,
    ) -> Result<()> {
        let written = tx.written_collections();
        if written.is_empty() {
            return Ok(());
        }
        let rules: Vec<RuleDef> = {
            let cat = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            cat.rules_for_collections(&written)
        };
        if rules.is_empty() {
            return Ok(());
        }
        if tx.isolation() != IsolationLevel::Serializable {
            return Err(VartaError::invalid_query(
                "mutations on rule-governed collections require IsolationLevel::Serializable",
            ));
        }
        for rule in rules {
            self.evaluate_rule_assertion_in_txn(&rule.name, rule.version, &rule.assertion_sql, tx)?;
        }
        Ok(())
    }

    fn create_rule_internal(
        &self,
        principal: &Principal,
        name: &str,
        assertion_sql: &str,
        req_id: &str,
    ) -> Result<RuleDef> {
        principal.require(Permission::Admin, "*")?;
        let ir = parse_sql_to_ir(assertion_sql, &self.inner.config.vql_limits)?;
        if varta_ir::statement_effect(&ir) != varta_ir::IrEffect::Read {
            return Err(VartaError::invalid_query(
                "VartaRule assertion must be a read-only SELECT query",
            ));
        }
        if extract_ir_as_of(&ir).is_some() {
            return Err(VartaError::invalid_query(
                "VartaRule assertion cannot use AS OF SYSTEM TIME",
            ));
        }
        if let IrStatement::Query(q) = &ir {
            for stage in &q.stages {
                if let IrStage::Project(items) = stage {
                    if items.len() != 1 {
                        return Err(VartaError::invalid_query(format!(
                            "VartaRule '{name}' assertion must project exactly 1 boolean column"
                        )));
                    }
                }
            }
        }
        let (actor_tenant, _) = self.user_tenant_and_roles(principal)?;
        let _tenant_guard = match self.inner.tenant_mgr.acquire_query_slot(&actor_tenant) {
            Ok(g) => Some(g),
            Err(e) if e.code == varta_types::ErrorCode::NotFound => None,
            Err(e) => return Err(e),
        };
        let mut scope_collections = collect_ir_collections(&ir);
        scope_collections.sort();
        scope_collections.dedup();
        if scope_collections.is_empty() {
            return Err(VartaError::invalid_query(
                "VartaRule assertion must reference at least one collection",
            ));
        }
        if scope_collections.iter().any(|c| {
            c.eq_ignore_ascii_case("information_schema") || c.starts_with("information_schema.")
        }) {
            return Err(VartaError::invalid_query(
                "VartaRule cannot reference information_schema",
            ));
        }
        {
            let cat = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            for coll in &scope_collections {
                cat.get_collection(coll)?;
            }
        }

        let created_at_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let rule = RuleDef {
            name: name.to_string(),
            version: 1,
            scope_collections,
            assertion_sql: assertion_sql.to_string(),
            enabled: true,
            created_at_ns,
        };

        // Pre-validate existing data before registering.
        let mut pre_tx = self
            .inner
            .txn_mgr
            .begin_with_isolation(IsolationLevel::Serializable)?;
        if let Err(e) = self.evaluate_rule_assertion_in_txn(name, 1, assertion_sql, &mut pre_tx) {
            pre_tx.rollback();
            return Err(e);
        }
        pre_tx.rollback();

        {
            let mut cat = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            cat.create_rule(rule.clone(), &self.inner.config.limits)?;
        }

        // Post-registration validation closes the race window with concurrent commits.
        let mut post_tx = self
            .inner
            .txn_mgr
            .begin_with_isolation(IsolationLevel::Serializable)?;
        let post_res = self.evaluate_rule_assertion_in_txn(name, 1, assertion_sql, &mut post_tx);
        post_tx.rollback();
        if let Err(e) = post_res {
            if let Ok(mut cat) = self.inner.catalog.lock() {
                let _ = cat.drop_rule(name, true, &self.inner.config.limits);
            }
            return Err(e);
        }

        if let Err(e) =
            Session::persist_ddl_ops(self, vec![StorageOp::CreateRule { rule: rule.clone() }])
        {
            if let Ok(mut cat) = self.inner.catalog.lock() {
                let _ = cat.drop_rule(name, true, &self.inner.config.limits);
            }
            return Err(e);
        }

        self.record_admin_audit(
            &principal.username,
            "rule_create",
            Some(name),
            "allow",
            req_id,
            "ok",
        );
        Ok(rule)
    }

    /// Advances a native sequence and durably persists `StorageOp::AdvanceSequence` to WAL
    /// before returning `Ok((seq_id, generation, value))`.
    /// Uses a per-`(seq_id, generation)` mutex so concurrent allocations on the same sequence
    /// serialize reservation + WAL fsync in strict order without holding the global `catalog`
    /// lock across disk I/O or blocking unrelated sequences.
    fn advance_sequence_durable(&self, namespace: &str, name: &str) -> Result<(u64, u64, i64)> {
        let (seq_id, generation) = {
            let cat = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            let def = cat.get_sequence(namespace, name)?;
            (def.id, def.generation)
        };
        let lock_arc = {
            let mut locks = self
                .inner
                .seq_locks
                .lock()
                .map_err(|_| VartaError::internal("sequence lock map poisoned"))?;
            Arc::clone(
                locks
                    .entry((seq_id, generation))
                    .or_insert_with(|| Arc::new(Mutex::new(()))),
            )
        };
        let _seq_guard = lock_arc
            .lock()
            .map_err(|_| VartaError::internal("per-sequence lock poisoned"))?;
        let (cur_id, cur_gen, value) = {
            let mut cat = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            let def = cat.get_sequence(namespace, name)?;
            if def.id != seq_id || def.generation != generation {
                return Err(VartaError::conflict(format!(
                    "sequence '{namespace}.{name}' was dropped or recreated during allocation"
                )));
            }
            cat.advance_sequence(namespace, name)?
        };
        Session::persist_ddl_ops(
            self,
            vec![StorageOp::AdvanceSequence {
                namespace: namespace.to_ascii_lowercase(),
                name: name.to_ascii_lowercase(),
                seq_id: cur_id,
                generation: cur_gen,
                value,
            }],
        )?;
        Ok((cur_id, cur_gen, value))
    }

    fn drop_rule_internal(
        &self,
        principal: &Principal,
        name: &str,
        if_exists: bool,
        req_id: &str,
    ) -> Result<bool> {
        principal.require(Permission::Admin, "*")?;
        let dropped = {
            let mut cat = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            cat.drop_rule(name, if_exists, &self.inner.config.limits)?
        };
        if dropped {
            Session::persist_ddl_ops(
                self,
                vec![StorageOp::DropRule {
                    name: name.to_string(),
                }],
            )?;
        }
        self.record_admin_audit(
            &principal.username,
            "rule_drop",
            Some(name),
            "allow",
            req_id,
            if dropped { "ok" } else { "noop" },
        );
        Ok(dropped)
    }

    fn list_rules_internal(&self, principal: &Principal) -> Result<Vec<RuleDef>> {
        principal.require(Permission::Read, "*")?;
        let cat = self
            .inner
            .catalog
            .lock()
            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
        Ok(cat.list_rules())
    }

    fn authorize_ir_and_acquire_tenant(
        &self,
        principal: &Principal,
        ir: &IrStatement,
        req_id: &str,
    ) -> Result<(Option<TenantQueryGuard>, Option<String>)> {
        let (actor_tenant, actor_roles) = self.user_tenant_and_roles(principal)?;
        let collections = collect_ir_collections(ir);
        let primary_collection = collections.first().cloned();
        let is_global_admin = principal.has_permission(Permission::Admin, "*");

        for coll in &collections {
            if is_virtual_catalog_name(coll) {
                continue;
            }
            let coll_tenant = self.collection_tenant(coll)?;
            if TenantManager::authorize_tenant_access(&actor_tenant, &coll_tenant, is_global_admin)
                .is_err()
            {
                let _ = self.inner.chained_audit.append(
                    &principal.username,
                    &actor_tenant,
                    "tenant_access",
                    Some(coll.clone()),
                    "deny",
                    req_id,
                    format!("forbidden:collection_tenant={coll_tenant}"),
                );
                return Err(opaque_forbidden());
            }
        }

        // VQL11 / LS13: admin-owned protected collection policy on DDL drop paths.
        if let IrStatement::DropCollection { collection, .. } = ir {
            if self.is_protected_collection(collection)? {
                if !is_global_admin {
                    let _ = self.inner.chained_audit.append(
                        &principal.username,
                        &actor_tenant,
                        "protected_drop",
                        Some(collection.clone()),
                        "deny",
                        req_id,
                        "forbidden:protected_collection",
                    );
                    return Err(opaque_forbidden());
                }
                let _ = self.inner.chained_audit.append(
                    &principal.username,
                    &actor_tenant,
                    "protected_drop",
                    Some(collection.clone()),
                    "allow",
                    req_id,
                    "admin_drop_with_protected_policy",
                );
            }
        }

        // Enforce RowFieldPolicy predicate/sort protection on all referenced collections.
        {
            let policies = self
                .inner
                .row_policies
                .lock()
                .map_err(|_| VartaError::internal("row_policies lock poisoned"))?;
            for coll in &collections {
                if let Some(policy) = policies.get(coll) {
                    for field in collect_ir_predicate_fields(ir) {
                        if policy
                            .authorize_predicate_field(&field, &actor_roles)
                            .is_err()
                        {
                            // Exact hidden field goes only to the restricted chained audit (LS06/L11).
                            let _ = self.inner.chained_audit.append(
                                &principal.username,
                                &actor_tenant,
                                "predicate_policy",
                                Some(coll.clone()),
                                "deny",
                                req_id,
                                format!("forbidden:hidden_field={field}"),
                            );
                            return Err(opaque_forbidden());
                        }
                    }
                }
            }
        }

        let guard = match self.inner.tenant_mgr.acquire_query_slot(&actor_tenant) {
            Ok(g) => Some(g),
            Err(e) if e.code == varta_types::ErrorCode::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok((guard, primary_collection))
    }

    fn apply_row_field_policy_to_output(
        &self,
        principal: &Principal,
        collection: Option<&str>,
        out: QueryOutput,
    ) -> Result<QueryOutput> {
        let Some(coll) = collection else {
            return Ok(out);
        };
        let policy_opt = self
            .inner
            .row_policies
            .lock()
            .map_err(|_| VartaError::internal("row_policies lock poisoned"))?
            .get(coll)
            .cloned();
        let Some(policy) = policy_opt else {
            return Ok(out);
        };
        let (_, actor_roles) = self.user_tenant_and_roles(principal)?;
        match out {
            QueryOutput::Rows { chunks, .. } => {
                let mut filtered_chunks = Vec::with_capacity(chunks.len());
                let mut total = 0usize;
                for chunk in chunks {
                    let mut out_chunk = Vec::with_capacity(chunk.len());
                    for mut row in chunk {
                        if policy.apply_to_row(&mut row, &principal.username, &actor_roles) {
                            total += 1;
                            out_chunk.push(row);
                        }
                    }
                    if !out_chunk.is_empty() {
                        filtered_chunks.push(out_chunk);
                    }
                }
                Ok(QueryOutput::Rows {
                    chunks: filtered_chunks,
                    total_rows: total,
                })
            }
            other => Ok(other),
        }
    }

    fn apply_row_field_policy_to_positional(
        &self,
        principal: &Principal,
        collection: Option<&str>,
        out: QueryOutput,
        pos: Option<PositionalRows>,
    ) -> Result<(QueryOutput, Option<PositionalRows>)> {
        let Some(coll) = collection else {
            return Ok((out, pos));
        };
        let policy_opt = self
            .inner
            .row_policies
            .lock()
            .map_err(|_| VartaError::internal("row_policies lock poisoned"))?
            .get(coll)
            .cloned();
        let Some(policy) = policy_opt else {
            return Ok((out, pos));
        };
        let Some(mut pr) = pos else {
            return Ok((
                self.apply_row_field_policy_to_output(principal, Some(coll), out)?,
                None,
            ));
        };
        let (_, actor_roles) = self.user_tenant_and_roles(principal)?;
        match out {
            QueryOutput::Rows { chunks, .. } => {
                let map_rows: Vec<BTreeMap<String, Value>> = chunks.into_iter().flatten().collect();
                let mut kept_maps = Vec::with_capacity(map_rows.len());
                let mut kept_pos = Vec::with_capacity(pr.rows.len());
                for (mut map_row, mut pos_row) in map_rows.into_iter().zip(pr.rows) {
                    if policy.apply_to_row(&mut map_row, &principal.username, &actor_roles) {
                        for (col_idx, col_name) in pr.columns.iter().enumerate() {
                            if let Some((exempt_roles, rule)) = policy.field_masks.get(col_name) {
                                let exempt = actor_roles.iter().any(|r| exempt_roles.contains(r));
                                if !exempt {
                                    if let Some(val) = pos_row.get_mut(col_idx) {
                                        *val = rule.apply(val);
                                    }
                                }
                            }
                        }
                        kept_maps.push(map_row);
                        kept_pos.push(pos_row);
                    }
                }
                let total_rows = kept_maps.len();
                let chunk_size = self.inner.config.exec_limits.stream_chunk_size.max(1);
                let out_chunks = if kept_maps.is_empty() {
                    Vec::new()
                } else {
                    kept_maps
                        .chunks(chunk_size)
                        .map(<[BTreeMap<String, Value>]>::to_vec)
                        .collect()
                };
                pr.rows = kept_pos;
                Ok((
                    QueryOutput::Rows {
                        chunks: out_chunks,
                        total_rows,
                    },
                    Some(pr),
                ))
            }
            other => Ok((other, Some(pr))),
        }
    }

    /// Returns `true` if the engine is ready to accept reads and writes.
    pub fn is_ready(&self) -> bool {
        !self
            .inner
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
            && !self.inner.txn_mgr.is_write_disabled().unwrap_or(true)
    }

    /// Initiates graceful shutdown, stopping new admissions and rolling back dangling managed txns.
    pub fn shutdown(&self) {
        self.inner
            .shutting_down
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner.maintenance_notify.notify_waiters();
        if let Ok(mut guard) = self.inner.maintenance_handle.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        if let Ok(mut guard) = self.inner.managed_txns.lock() {
            for (_, m) in guard.drain() {
                m.txn.rollback();
            }
        }
    }

    /// Initiates graceful shutdown and deterministically awaits exit of the background
    /// maintenance task and all in-flight background GC/checkpoint operations before returning.
    ///
    /// This guarantees that no detached background task retains a strong `Arc<EngineInner>`
    /// holding the database directory lock after the caller drops its last `Engine`/`Session`.
    ///
    /// Embedded callers that reopen the same data directory immediately in-process MUST await
    /// this method before calling `Engine::open` again (`W71-LIFE-01`); relying solely on `Drop`
    /// triggers asynchronous task abort and can transiently encounter a fail-closed lock error.
    pub async fn shutdown_and_wait(&self) {
        self.inner
            .shutting_down
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner.maintenance_notify.notify_waiters();
        let handle = self
            .inner
            .maintenance_handle
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(h) = handle {
            h.abort();
            let _ = h.await;
        }
        if let Ok(mut guard) = self.inner.managed_txns.lock() {
            for (_, m) in guard.drain() {
                m.txn.rollback();
            }
        }
        // Synchronize with `try_enter_bg_op()` via the `watch` channel write lock so no
        // caller can pass `try_enter_bg_op()` without being observed by `wait_for` below.
        self.inner.bg_inflight.send_if_modified(|_| false);
        let mut rx = self.inner.bg_inflight.subscribe();
        let _ = rx.wait_for(|&n| n == 0).await;
    }

    /// Returns a reference to the [`SecurityManager`].
    pub fn security(&self) -> &SecurityManager {
        &self.inner.security
    }

    fn latest_wal_seq(&self) -> u64 {
        if let Some(ref gc_slot) = self.inner.group_committer {
            gc_slot.lock().ok().map(|g| g.stats().last_seq).unwrap_or(0)
        } else if let Some(ref journal_arc) = self.inner.journal {
            journal_arc.lock().ok().map(|j| j.last_seq()).unwrap_or(0)
        } else {
            0
        }
    }

    /// Returns a snapshot of runtime engine observability metrics.
    pub fn metrics(&self) -> EngineMetrics {
        EngineMetrics {
            active_snapshots: self.inner.txn_mgr.active_snapshot_count().unwrap_or(0),
            latest_commit_seq: self.inner.txn_mgr.latest_seq().unwrap_or(0),
            latest_wal_seq: self.latest_wal_seq(),
            write_disabled: self.inner.txn_mgr.is_write_disabled().unwrap_or(true),
            shutting_down: self
                .inner
                .shutting_down
                .load(std::sync::atomic::Ordering::SeqCst),
            checkpoints_completed: self
                .inner
                .checkpoints_completed
                .load(std::sync::atomic::Ordering::Relaxed),
            gc_runs_completed: self
                .inner
                .gc_runs_completed
                .load(std::sync::atomic::Ordering::Relaxed),
            gc_versions_reclaimed: self
                .inner
                .gc_versions_reclaimed
                .load(std::sync::atomic::Ordering::Relaxed),
            maintenance_errors: self
                .inner
                .maintenance_errors
                .load(std::sync::atomic::Ordering::Relaxed),
            wal_bytes: self.wal_bytes(),
        }
    }

    /// Returns a snapshot of the current catalog (collections, schemas, and indexes).
    pub fn catalog_snapshot(&self) -> Result<Catalog> {
        let guard = self
            .inner
            .catalog
            .lock()
            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
        Ok(guard.clone())
    }

    /// Looks up whether a client `request_id` was durably committed (`M11-01`).
    pub fn lookup_request_id(&self, request_id: &str) -> Result<Option<CommitSeq>> {
        let guard = self
            .inner
            .idempotency
            .lock()
            .map_err(|_| VartaError::internal("idempotency lock poisoned"))?;
        Ok(guard.map.get(request_id).copied())
    }

    /// Tenant-scoped lookup of a committed client `request_id` (`OD-P3-W24-001` A2).
    pub fn lookup_request_id_for_tenant(
        &self,
        tenant_id: &str,
        request_id: &str,
    ) -> Result<Option<CommitSeq>> {
        let key = scoped_request_key(tenant_id, request_id);
        self.lookup_request_id(&key)
    }

    /// Returns bounded idempotency retention & conflict metrics (`OD-P3-W24-001` A3).
    pub fn idempotency_metrics(&self) -> Result<IdempotencyMetrics> {
        let guard = self
            .inner
            .idempotency
            .lock()
            .map_err(|_| VartaError::internal("idempotency lock poisoned"))?;
        Ok(guard.metrics())
    }
}

/// Runtime observability snapshot for [`Engine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineMetrics {
    pub active_snapshots: usize,
    pub latest_commit_seq: CommitSeq,
    /// Latest 1-based WAL frame sequence number (`wal.log`); may exceed `latest_commit_seq`
    /// because DDL and sequence operations append WAL frames without advancing `CommitSeq`.
    pub latest_wal_seq: u64,
    pub write_disabled: bool,
    pub shutting_down: bool,
    pub checkpoints_completed: u64,
    pub gc_runs_completed: u64,
    pub gc_versions_reclaimed: u64,
    pub maintenance_errors: u64,
    pub wal_bytes: u64,
}

/// Domain-separated checkpoint metadata returned atomically by [`Engine::checkpoint_outcome`]
/// and [`Session::checkpoint_outcome`] (`R-12`, `ADR-0040`).
///
/// Both fields are captured from the same pinned snapshot inside `checkpoint_mutex` and
/// `checkpoint_write_gate` and match the persisted checkpoint header verbatim, avoiding any
/// post-checkpoint `EngineMetrics::latest_commit_seq` race under concurrent writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointOutcome {
    /// Physical 1-based WAL frame sequence covered by this checkpoint.
    pub wal_seq: u64,
    /// Logical DML commit watermark captured atomically at the checkpoint snapshot.
    /// Live checkpoints always return `Some(snap_seq)`.
    pub commit_seq: Option<CommitSeq>,
}

/// Domain-separated backup metadata returned by [`Session::backup_outcome`] and
/// [`Session::backup_chunked_outcome`] (`R-12`, `W71-PITR-SEQ-DRIFT`, `ADR-0040`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupOutcome {
    /// Logical DML commit watermark captured in this backup (`EngineMetrics::latest_commit_seq`).
    /// Safe to pass to [`restore_pitr_to_commit_seq`] when `commit_seq_verified` is `true`.
    pub commit_seq: CommitSeq,
    /// Whether `commit_seq` was established from verified logical `CommitSeq` metadata
    /// (`true` for all current-format checkpoints, base-0 disk DBs, and memory DBs;
    /// `false` for legacy pre-ADR-0040 live checkpoints lacking `checkpoint_commit_seq`).
    pub commit_seq_verified: bool,
    /// Latest 1-based physical WAL frame sequence covered by this backup
    /// (`wal_archive_last_seq` when `frames_copied > 0`, else `checkpoint_seq`).
    /// Safe to pass to [`restore_pitr_to_wal_seq`].
    pub wal_seq: u64,
    /// Logical DML commit sequence corresponding to the base checkpoint (when available).
    pub checkpoint_commit_seq: Option<CommitSeq>,
    /// Base checkpoint sequence written to `BackupManifestV2::checkpoint_seq`
    /// (physical `wal_seq` for checkpointed disk databases, logical `seq` for base-0 / memory).
    pub checkpoint_seq: u64,
    /// Number of contiguous delta WAL frames copied into `wal_archive.log`.
    pub frames_copied: u64,
}

/// Domain-separated restore metadata returned by [`restore_backup_outcome`] (`R-12`, `ADR-0040`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// Verified logical DML commit sequence of the restored snapshot, or `None` for legacy
    /// backups lacking `checkpoint_commit_seq` metadata (and with no DML delta frames).
    pub commit_seq: Option<CommitSeq>,
    /// Physical 1-based WAL sequence corresponding to the restored snapshot when known.
    pub wal_seq: Option<u64>,
    /// `true` iff `commit_seq` was proven from authenticated logical `CommitSeq` metadata.
    pub commit_seq_verified: bool,
}

/// Authenticated user session bound to a [`Principal`] and [`AuthToken`].
#[derive(Debug, Clone)]
pub struct Session {
    engine: Engine,
    principal: Principal,
    token: AuthToken,
    seq_state: Arc<Mutex<varta_catalog::SessionSequenceState>>,
}

#[allow(clippy::too_many_arguments)]
fn stream_checkpoint_state_json<W: std::io::Write>(
    writer: &mut W,
    seq: u64,
    snap_seq: CommitSeq,
    coll_defs: &BTreeMap<String, varta_catalog::CollectionDef>,
    txn_mgr: &TransactionManager,
    branches: &[CheckpointBranch],
    min_retained_seq: u64,
    rules: &[varta_catalog::RuleDef],
    sequences: &[varta_catalog::SequenceDef],
    idempotency_markers: &[(String, u64)],
    idempotency_fingerprints: &[(String, String)],
) -> Result<()> {
    const BATCH_RECORDS: usize = 4_096;
    let map_io =
        |e: std::io::Error| VartaError::storage_error(format!("checkpoint write error: {e}"));
    let map_json = |e: serde_json::Error| {
        VartaError::internal(format!("streaming checkpoint serialize error: {e}"))
    };

    writer.write_all(br#"{"seq":"#).map_err(map_io)?;
    serde_json::to_writer(&mut *writer, &seq).map_err(map_json)?;
    writer
        .write_all(br#","checkpoint_commit_seq":"#)
        .map_err(map_io)?;
    serde_json::to_writer(&mut *writer, &snap_seq).map_err(map_json)?;
    writer.write_all(br#","collections":{"#).map_err(map_io)?;

    for (idx, (name, def)) in coll_defs.iter().enumerate() {
        if idx > 0 {
            writer.write_all(b",").map_err(map_io)?;
        }
        serde_json::to_writer(&mut *writer, name).map_err(map_json)?;
        writer.write_all(br#":{"def":"#).map_err(map_io)?;
        serde_json::to_writer(&mut *writer, def).map_err(map_json)?;
        writer
            .write_all(br#","docs_canonical_json":[],"version_history":["#)
            .map_err(map_io)?;

        let mut cursor: Option<RecordId> = None;
        let mut first_entry = true;
        loop {
            let (next_cursor, batch) = txn_mgr.export_retained_versions_json_batch(
                name,
                cursor.as_ref(),
                snap_seq,
                BATCH_RECORDS,
            )?;
            for (id, ver_seq, doc_canonical_json) in batch {
                if !first_entry {
                    writer.write_all(b",").map_err(map_io)?;
                }
                first_entry = false;
                serde_json::to_writer(
                    &mut *writer,
                    &CheckpointVersionEntry {
                        id,
                        seq: ver_seq,
                        doc_canonical_json,
                    },
                )
                .map_err(map_json)?;
            }
            match next_cursor {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        writer.write_all(b"]}").map_err(map_io)?;
    }

    writer.write_all(br#"},"branches":"#).map_err(map_io)?;
    serde_json::to_writer(&mut *writer, branches).map_err(map_json)?;
    writer
        .write_all(br#","min_retained_seq":"#)
        .map_err(map_io)?;
    serde_json::to_writer(&mut *writer, &min_retained_seq).map_err(map_json)?;
    writer.write_all(br#","rules":"#).map_err(map_io)?;
    serde_json::to_writer(&mut *writer, rules).map_err(map_json)?;
    writer.write_all(br#","sequences":"#).map_err(map_io)?;
    serde_json::to_writer(&mut *writer, sequences).map_err(map_json)?;
    writer
        .write_all(br#","idempotency_markers":"#)
        .map_err(map_io)?;
    serde_json::to_writer(&mut *writer, idempotency_markers).map_err(map_json)?;
    writer
        .write_all(br#","idempotency_fingerprints":"#)
        .map_err(map_io)?;
    serde_json::to_writer(&mut *writer, idempotency_fingerprints).map_err(map_json)?;
    writer.write_all(b"}").map_err(map_io)?;
    Ok(())
}

/// Streams a checkpoint JSON stream directly into `txn_mgr` in bounded 4,096-entry batches,
/// verifying `seq == expected_seq` and rejecting trailing non-whitespace bytes.
fn stream_apply_checkpoint_to_txn_mgr(
    reader: &mut dyn Read,
    expected_seq: u64,
    txn_mgr: &TransactionManager,
    limits: &Limits,
) -> Result<StreamedCheckpointMeta> {
    const STREAM_BATCH_SIZE: usize = 4_096;
    let mut max_ver_seq = 0u64;
    let meta = stream_decode_checkpoint_json(
        reader,
        expected_seq,
        STREAM_BATCH_SIZE,
        |coll_name, def| {
            txn_mgr.create_collection(coll_name, def.schema.clone())?;
            for (idx_name, idx_def) in &def.indexes {
                txn_mgr.build_index_online(
                    coll_name,
                    idx_name.clone(),
                    idx_def.fields.clone(),
                    idx_def.unique,
                )?;
            }
            Ok(())
        },
        |coll_name, entries| {
            let mut batch = Vec::with_capacity(entries.len());
            for entry in entries {
                max_ver_seq = max_ver_seq.max(entry.seq);
                let rid = RecordId::new(&entry.id, limits)?;
                let doc = match entry.doc_canonical_json {
                    Some(ref j) => Some(StorageOp::decode_document(j, limits)?),
                    None => None,
                };
                batch.push((rid, entry.seq, doc));
            }
            // Do not bump `txn_mgr.latest_seq` to physical WAL watermark `expected_seq`;
            // `Engine::open_blocking_shared` sets the recovered logical `CommitSeq` from
            // `checkpoint_commit_seq.unwrap_or(seq)` once streaming completes (`ADR-0040`).
            txn_mgr.restore_checkpoint_versions(0, coll_name, batch)
        },
    )?;
    if let Some(ckpt_cs) = meta.checkpoint_commit_seq {
        if ckpt_cs > meta.seq {
            return Err(VartaError::corruption(format!(
                "checkpoint_commit_seq ({ckpt_cs}) exceeds checkpoint seq ({})",
                meta.seq
            )));
        }
        if max_ver_seq > ckpt_cs {
            return Err(VartaError::corruption(format!(
                "checkpoint version seq ({max_ver_seq}) exceeds checkpoint_commit_seq ({ckpt_cs})"
            )));
        }
    }
    Ok(meta)
}

impl Session {
    /// Returns the authenticated [`Principal`].
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// Returns RBAC-, tenant-, and row-policy-filtered `(column_name, FieldType, nullable)`
    /// headers derived from the catalog schema for a single-table SQL `SELECT` query.
    /// Used to populate empty-result `RowDescription` metadata for `pgx`/`database/sql`/`JDBC`/`GORM`.
    pub fn sql_select_column_schema(
        &self,
        input: &str,
        sql_dialect: SqlDialect,
    ) -> Vec<(String, varta_types::FieldType, bool)> {
        let Ok(actor) = self.ensure_valid() else {
            return Vec::new();
        };
        let Ok(IrStatement::Query(q)) =
            parse_sql_to_ir_with_dialect(input, &VqlLimits::default(), sql_dialect)
        else {
            return Vec::new();
        };
        if q.derived_from.is_some()
            || !q.ctes.is_empty()
            || is_virtual_catalog_name(&q.collection)
            || q.stages.iter().any(|s| {
                matches!(
                    s,
                    IrStage::Join(_)
                        | IrStage::GroupBy(_)
                        | IrStage::Aggregate(_)
                        | IrStage::Union(_)
                        | IrStage::SetOp { .. }
                )
            })
        {
            return Vec::new();
        }
        let is_global_admin = actor.has_permission(Permission::Admin, "*");
        if !is_global_admin && !actor.has_permission(Permission::Read, &q.collection) {
            return Vec::new();
        }
        let Ok(coll_tenant) = self.engine.collection_tenant(&q.collection) else {
            return Vec::new();
        };
        let Ok((actor_tenant, actor_roles)) = self.engine.user_tenant_and_roles(&actor) else {
            return Vec::new();
        };
        if !is_global_admin && coll_tenant != actor_tenant {
            return Vec::new();
        }
        let Ok(cat) = self.engine.catalog_snapshot() else {
            return Vec::new();
        };
        let Ok(coll) = cat.get_collection(&q.collection) else {
            return Vec::new();
        };
        let hidden_fields: std::collections::BTreeSet<String> = if is_global_admin {
            std::collections::BTreeSet::new()
        } else {
            let pol_opt = self
                .engine
                .inner
                .row_policies
                .lock()
                .ok()
                .and_then(|g| g.get(&coll.name).cloned());
            match pol_opt {
                Some(pol) => pol
                    .field_masks
                    .keys()
                    .filter(|f| pol.authorize_predicate_field(f, &actor_roles).is_err())
                    .cloned()
                    .collect(),
                None => std::collections::BTreeSet::new(),
            }
        };

        let mut table_cols: Vec<(String, varta_types::FieldType, bool)> =
            vec![("_id".to_string(), varta_types::FieldType::String, false)];
        if let Some(ref schema) = coll.schema {
            for (fname, fdef) in &schema.fields {
                if fname == "_id" || hidden_fields.contains(fname) {
                    continue;
                }
                table_cols.push((fname.clone(), fdef.field_type, fdef.nullable));
            }
        }

        let mut project_items = None;
        for stage in q.stages.iter().rev() {
            if let IrStage::Project(items) = stage {
                project_items = Some(items);
                break;
            }
        }
        let Some(items) = project_items else {
            return table_cols;
        };
        if items.iter().any(|it| it.output_name == "*") {
            return table_cols;
        }
        let by_name: BTreeMap<&str, (varta_types::FieldType, bool)> = table_cols
            .iter()
            .map(|(n, ty, nu)| (n.as_str(), (*ty, *nu)))
            .collect();
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let raw_col = item.path.rsplit('.').next().unwrap_or(item.path.as_str());
            if let Some(&(ty, nullable)) = by_name.get(raw_col) {
                out.push((item.output_name.clone(), ty, nullable));
            } else {
                out.push((item.output_name.clone(), varta_types::FieldType::Null, true));
            }
        }
        out
    }

    /// Returns the session's bearer [`AuthToken`].
    pub fn token(&self) -> &AuthToken {
        &self.token
    }

    /// Allocates the next durable value from a native sequence in `namespace` (defaults to `"public"`).
    /// Persists `StorageOp::AdvanceSequence` to WAL **before** returning `Ok(value)`, ensuring
    /// rollback survival and zero lost acknowledged allocations across crashes and checkpoints.
    pub fn sequence_nextval(&self, namespace: &str, name: &str) -> Result<i64> {
        let actor = self.ensure_valid()?;
        actor.require(Permission::Write, name)?;
        let (seq_id, generation, value) = self.engine.advance_sequence_durable(namespace, name)?;
        let mut st = self
            .seq_state
            .lock()
            .map_err(|_| VartaError::internal("session sequence state lock poisoned"))?;
        st.record_nextval(seq_id, generation, value);
        Ok(value)
    }

    /// Reads the session-local `CURRVAL` for a native sequence in `namespace`.
    /// Generation-fenced: fails closed if `NEXTVAL` was not called in this session for the
    /// current sequence generation (including after `DROP` + recreate).
    pub fn sequence_currval(&self, namespace: &str, name: &str) -> Result<i64> {
        let actor = self.ensure_valid()?;
        actor.require(Permission::Read, name)?;
        let (seq_id, generation) = {
            let cat = self
                .engine
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            let def = cat.get_sequence(namespace, name)?;
            (def.id, def.generation)
        };
        let st = self
            .seq_state
            .lock()
            .map_err(|_| VartaError::internal("session sequence state lock poisoned"))?;
        st.currval(seq_id, generation, name)
    }

    fn ensure_valid(&self) -> Result<Principal> {
        self.engine.inner.security.validate_token(&self.token)
    }

    /// Creates a new user with explicit RBAC grants (requires Admin).
    pub fn create_user(
        &self,
        username: impl Into<String>,
        password: &SecretString,
        grants: BTreeMap<String, BTreeSet<Permission>>,
    ) -> Result<Principal> {
        let actor = self.ensure_valid()?;
        let req_id = Uuid::new_v4().to_string();
        let principal = self
            .engine
            .inner
            .security
            .create_user(&actor, username, password, grants, &req_id)?;
        self.engine.persist_security_catalog_if_enabled()?;
        Ok(principal)
    }

    /// Updates an existing user's RBAC grants and persists the encrypted security catalog if enabled.
    pub fn update_user_grants(
        &self,
        username: &str,
        grants: BTreeMap<String, BTreeSet<Permission>>,
    ) -> Result<()> {
        let actor = self.ensure_valid()?;
        let req_id = Uuid::new_v4().to_string();
        self.engine
            .inner
            .security
            .update_user_grants(&actor, username, grants, &req_id)?;
        self.engine.persist_security_catalog_if_enabled()
    }

    /// Disables a user account, revokes active tokens, and persists the encrypted security catalog if enabled.
    pub fn disable_user(&self, username: &str) -> Result<()> {
        let actor = self.ensure_valid()?;
        let req_id = Uuid::new_v4().to_string();
        self.engine
            .inner
            .security
            .disable_user(&actor, username, &req_id)?;
        self.engine.persist_security_catalog_if_enabled()
    }

    /// Re-enables a disabled user account and persists the encrypted security catalog if enabled.
    pub fn enable_user(&self, username: &str) -> Result<()> {
        let actor = self.ensure_valid()?;
        let req_id = Uuid::new_v4().to_string();
        self.engine
            .inner
            .security
            .enable_user(&actor, username, &req_id)?;
        self.engine.persist_security_catalog_if_enabled()
    }

    /// Rotates a user's Argon2id password verifier, revokes active tokens, and persists if enabled.
    pub fn rotate_password(&self, username: &str, new_password: &SecretString) -> Result<()> {
        let actor = self.ensure_valid()?;
        let req_id = Uuid::new_v4().to_string();
        self.engine
            .inner
            .security
            .rotate_password(&actor, username, new_password, &req_id)?;
        self.engine.persist_security_catalog_if_enabled()
    }

    /// Returns a cloned bearer token handle (redacted in `Debug`).
    pub fn token_clone(&self) -> AuthToken {
        self.token.clone()
    }

    /// Lists all registered principals without secrets (requires `Admin`).
    pub fn list_users(&self) -> Result<Vec<Principal>> {
        let actor = self.ensure_valid()?;
        self.engine.inner.security.list_users(&actor)
    }

    /// Returns the most recent chained audit log entries and chain verification status (requires `Admin`).
    pub fn audit_chain_snapshot(&self, limit: usize) -> Result<(Vec<ChainedAuditEntry>, bool)> {
        let actor = self.ensure_valid()?;
        actor.require(Permission::Admin, "*")?;
        let mut entries = self.engine.audit_chain_entries()?;
        let cap = limit.clamp(1, 500);
        if entries.len() > cap {
            let start = entries.len() - cap;
            entries = entries.split_off(start);
        }
        let valid = self.engine.verify_audit_chain().is_ok();
        Ok((entries, valid))
    }

    /// Executes a single VartaQL statement in an implicit transaction (or DDL).
    pub async fn query(&self, vql: &str, params: Params) -> Result<QueryOutput> {
        self.query_with_language(vql, params, QueryLanguage::VartaQl)
            .await
    }

    /// Executes a single statement in the specified [`QueryLanguage`] (`VartaQl` or `Sql`).
    pub async fn query_with_language(
        &self,
        input: &str,
        params: Params,
        language: QueryLanguage,
    ) -> Result<QueryOutput> {
        self.query_with_language_version(input, params, language, None)
            .await
    }

    /// Executes a single SQL statement under an explicit [`SqlDialect`].
    pub async fn query_with_sql_dialect(
        &self,
        input: &str,
        params: Params,
        sql_dialect: SqlDialect,
    ) -> Result<QueryOutput> {
        self.query_with_sql_dialect_cancel(input, params, sql_dialect, None)
            .await
    }

    /// Executes a single SQL statement under an explicit [`SqlDialect`] with cooperative [`CancelToken`].
    pub async fn query_with_sql_dialect_cancel(
        &self,
        input: &str,
        params: Params,
        sql_dialect: SqlDialect,
        cancel: Option<&CancelToken>,
    ) -> Result<QueryOutput> {
        let principal = self.ensure_valid()?;
        let bg_guard = self.engine.try_enter_bg_op()?;
        let engine = self.engine.clone();
        let seq_state = self.seq_state.clone();
        let input = input.to_string();
        let cancel_token = cancel.cloned();
        tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine,
                _bg: bg_guard,
            };
            Self::execute_single_blocking_with_sql_dialect(
                &holder.engine,
                &principal,
                &seq_state,
                &input,
                &params,
                QueryLanguage::Sql,
                None,
                sql_dialect,
                None,
                cancel_token.as_ref(),
            )
        })
        .await
        .map_err(|e| VartaError::internal(format!("query worker panicked: {e}")))?
    }

    /// Executes a single SQL statement under an explicit [`SqlDialect`] and also returns
    /// positional rows preserving duplicate output column names (`W64_03`).
    pub async fn query_positional_with_sql_dialect(
        &self,
        input: &str,
        params: Params,
        sql_dialect: SqlDialect,
    ) -> Result<(QueryOutput, Option<PositionalRows>)> {
        self.query_positional_with_sql_dialect_cancel(input, params, sql_dialect, None)
            .await
    }

    /// Executes a single SQL statement under an explicit [`SqlDialect`] with cooperative
    /// [`CancelToken`], also returning positional rows when a `Project` stage ran (`W64_03`).
    pub async fn query_positional_with_sql_dialect_cancel(
        &self,
        input: &str,
        params: Params,
        sql_dialect: SqlDialect,
        cancel: Option<&CancelToken>,
    ) -> Result<(QueryOutput, Option<PositionalRows>)> {
        let principal = self.ensure_valid()?;
        let bg_guard = self.engine.try_enter_bg_op()?;
        let engine = self.engine.clone();
        let seq_state = self.seq_state.clone();
        let input = input.to_string();
        let cancel_token = cancel.cloned();
        tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine,
                _bg: bg_guard,
            };
            Self::execute_single_blocking_with_sql_dialect_inner(
                &holder.engine,
                &principal,
                &seq_state,
                &input,
                &params,
                QueryLanguage::Sql,
                None,
                sql_dialect,
                None,
                cancel_token.as_ref(),
                true,
            )
        })
        .await
        .map_err(|e| VartaError::internal(format!("query worker panicked: {e}")))?
    }

    /// Executes a single statement with explicit negotiated `language_version` (`LS03`, `LS18`).
    pub async fn query_with_language_version(
        &self,
        input: &str,
        params: Params,
        language: QueryLanguage,
        language_version: Option<&str>,
    ) -> Result<QueryOutput> {
        self.query_with_language_version_cancel(input, params, language, language_version, None)
            .await
    }

    /// Executes a single statement with explicit negotiated `language_version` and cooperative [`CancelToken`].
    pub async fn query_with_language_version_cancel(
        &self,
        input: &str,
        params: Params,
        language: QueryLanguage,
        language_version: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Result<QueryOutput> {
        let principal = self.ensure_valid()?;
        let bg_guard = self.engine.try_enter_bg_op()?;
        let engine = self.engine.clone();
        let seq_state = self.seq_state.clone();
        let input = input.to_string();
        let ver = language_version.map(ToString::to_string);
        let cancel_token = cancel.cloned();
        tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine,
                _bg: bg_guard,
            };
            Self::execute_single_blocking(
                &holder.engine,
                &principal,
                &seq_state,
                &input,
                &params,
                language,
                ver.as_deref(),
                None,
                cancel_token.as_ref(),
            )
        })
        .await
        .map_err(|e| VartaError::internal(format!("query worker panicked: {e}")))?
    }

    /// Executes a single statement against a Copy-on-Write branch (`M14-D`, `ADR-0019`).
    pub async fn query_on_branch(
        &self,
        branch: &str,
        input: &str,
        params: Params,
        language: QueryLanguage,
    ) -> Result<QueryOutput> {
        let principal = self.ensure_valid()?;
        let bg_guard = self.engine.try_enter_bg_op()?;
        let engine = self.engine.clone();
        let seq_state = self.seq_state.clone();
        let branch = branch.to_string();
        let input = input.to_string();
        tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine,
                _bg: bg_guard,
            };
            Self::execute_single_blocking(
                &holder.engine,
                &principal,
                &seq_state,
                &input,
                &params,
                language,
                None,
                Some(&branch),
                None,
            )
        })
        .await
        .map_err(|e| VartaError::internal(format!("query worker panicked: {e}")))?
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_single_blocking(
        engine: &Engine,
        principal: &Principal,
        seq_state: &Arc<Mutex<varta_catalog::SessionSequenceState>>,
        input: &str,
        params: &Params,
        language: QueryLanguage,
        language_version: Option<&str>,
        branch: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Result<QueryOutput> {
        Self::execute_single_blocking_with_sql_dialect(
            engine,
            principal,
            seq_state,
            input,
            params,
            language,
            language_version,
            SqlDialect::Native,
            branch,
            cancel,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_single_blocking_with_sql_dialect(
        engine: &Engine,
        principal: &Principal,
        seq_state: &Arc<Mutex<varta_catalog::SessionSequenceState>>,
        input: &str,
        params: &Params,
        language: QueryLanguage,
        language_version: Option<&str>,
        sql_dialect: SqlDialect,
        branch: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Result<QueryOutput> {
        Self::execute_single_blocking_with_sql_dialect_inner(
            engine,
            principal,
            seq_state,
            input,
            params,
            language,
            language_version,
            sql_dialect,
            branch,
            cancel,
            false,
        )
        .map(|(out, _)| out)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_single_blocking_with_sql_dialect_inner(
        engine: &Engine,
        principal: &Principal,
        seq_state: &Arc<Mutex<varta_catalog::SessionSequenceState>>,
        input: &str,
        params: &Params,
        language: QueryLanguage,
        language_version: Option<&str>,
        sql_dialect: SqlDialect,
        branch: Option<&str>,
        cancel: Option<&CancelToken>,
        collect_positional: bool,
    ) -> Result<(QueryOutput, Option<PositionalRows>)> {
        let cancel_token = cancel.cloned().unwrap_or_default();
        cancel_token.check()?;
        let req_id = Uuid::new_v4().to_string();
        let ir = parse_to_ir_versioned_with_sql_dialect(
            input,
            language,
            language_version,
            sql_dialect,
            &engine.inner.config.vql_limits,
        )?;
        match &ir {
            IrStatement::CreateBranch { name, parent } => {
                principal.require(Permission::Write, "*")?;
                let meta = engine
                    .inner
                    .txn_mgr
                    .create_branch(name, parent.as_deref())?;
                Self::persist_ddl_ops(
                    engine,
                    vec![StorageOp::CreateBranch {
                        name: meta.name.clone(),
                        parent: meta.parent.clone(),
                        base_seq: meta.base_seq,
                    }],
                )?;
                engine.record_admin_audit(
                    &principal.username,
                    "branch_create",
                    Some(name),
                    "allow",
                    &req_id,
                    "ok",
                );
                return Ok((QueryOutput::Mutated { affected: 0 }, None));
            }
            IrStatement::DropBranch { name } => {
                principal.require(Permission::Write, "*")?;
                engine.inner.txn_mgr.drop_branch(name)?;
                Self::persist_ddl_ops(engine, vec![StorageOp::DropBranch { name: name.clone() }])?;
                engine.record_admin_audit(
                    &principal.username,
                    "branch_drop",
                    Some(name),
                    "allow",
                    &req_id,
                    "ok",
                );
                return Ok((QueryOutput::Mutated { affected: 0 }, None));
            }
            IrStatement::ListBranches => {
                principal.require(Permission::Read, "*")?;
                let branches = engine.inner.txn_mgr.list_branches()?;
                let total_rows = branches.len();
                let rows: Vec<BTreeMap<String, Value>> = branches
                    .into_iter()
                    .map(|b| {
                        let mut doc = BTreeMap::new();
                        doc.insert("name".to_string(), Value::String(b.name));
                        doc.insert("parent".to_string(), Value::String(b.parent));
                        doc.insert(
                            "base_seq".to_string(),
                            Value::Int(i64::try_from(b.base_seq).unwrap_or(i64::MAX)),
                        );
                        doc.insert(
                            "created_at_ns".to_string(),
                            Value::Int(i64::try_from(b.created_at_ns).unwrap_or(i64::MAX)),
                        );
                        doc.insert(
                            "delta_bytes".to_string(),
                            Value::Int(i64::try_from(b.delta_bytes).unwrap_or(i64::MAX)),
                        );
                        doc
                    })
                    .collect();
                let chunks = if rows.is_empty() {
                    Vec::new()
                } else {
                    vec![rows]
                };
                return Ok((QueryOutput::Rows { chunks, total_rows }, None));
            }
            IrStatement::CreateRule {
                name,
                assertion_sql,
            } => {
                let _rule = engine.create_rule_internal(principal, name, assertion_sql, &req_id)?;
                return Ok((QueryOutput::Mutated { affected: 0 }, None));
            }
            IrStatement::DropRule { name, if_exists } => {
                let dropped = engine.drop_rule_internal(principal, name, *if_exists, &req_id)?;
                return Ok((
                    QueryOutput::Mutated {
                        affected: usize::from(dropped),
                    },
                    None,
                ));
            }
            IrStatement::CreateSequence {
                name,
                start,
                increment,
                min_value,
                max_value,
                cycle,
                if_not_exists,
            } => {
                principal.require(Permission::Ddl, "*")?;
                let namespace = "public";
                let created_def = {
                    let mut cat = engine
                        .inner
                        .catalog
                        .lock()
                        .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                    let created = cat.create_sequence(
                        varta_catalog::SequenceSpec {
                            namespace: namespace.to_string(),
                            name: name.clone(),
                            owner: principal.username.clone(),
                            start: *start,
                            increment: *increment,
                            min_value: *min_value,
                            max_value: *max_value,
                            cycle: *cycle,
                        },
                        *if_not_exists,
                        &engine.inner.config.limits,
                    )?;
                    if created {
                        Some(cat.get_sequence(namespace, name)?.clone())
                    } else {
                        None
                    }
                };
                if let Some(seq_def) = created_def {
                    Session::persist_ddl_ops(
                        engine,
                        vec![StorageOp::CreateSequence { sequence: seq_def }],
                    )?;
                    return Ok((QueryOutput::Mutated { affected: 1 }, None));
                }
                return Ok((QueryOutput::Mutated { affected: 0 }, None));
            }
            IrStatement::DropSequence { name, if_exists } => {
                principal.require(Permission::Ddl, "*")?;
                let namespace = "public";
                let dropped = {
                    let mut cat = engine
                        .inner
                        .catalog
                        .lock()
                        .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                    cat.drop_sequence(namespace, name, *if_exists)?
                };
                if let Some(dropped_id) = dropped {
                    if let Ok(mut locks) = engine.inner.seq_locks.lock() {
                        locks.retain(|(id, _), _| *id != dropped_id);
                    }
                    Session::persist_ddl_ops(
                        engine,
                        vec![StorageOp::DropSequence {
                            namespace: namespace.to_string(),
                            name: name.clone(),
                        }],
                    )?;
                    return Ok((QueryOutput::Mutated { affected: 1 }, None));
                }
                return Ok((QueryOutput::Mutated { affected: 0 }, None));
            }
            IrStatement::Explain(inner) => {
                if let IrStatement::SequenceExpr { name, kind, alias } = inner.as_ref() {
                    let namespace = "public";
                    match kind {
                        varta_ir::SequenceExprKind::NextVal => {
                            principal.require(Permission::Write, name)?;
                        }
                        varta_ir::SequenceExprKind::CurrVal => {
                            principal.require(Permission::Read, name)?;
                        }
                    }
                    let cat = engine
                        .inner
                        .catalog
                        .lock()
                        .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                    let _ = cat.get_sequence(namespace, name)?;
                    drop(cat);
                    let mut row = BTreeMap::new();
                    row.insert(
                        "plan".to_string(),
                        Value::String(format!(
                            "SequenceExpr({kind:?}) sequence={namespace}.{name} alias={}",
                            alias.as_deref().unwrap_or("<default>")
                        )),
                    );
                    return Ok((
                        QueryOutput::Rows {
                            chunks: vec![vec![row]],
                            total_rows: 1,
                        },
                        None,
                    ));
                }
            }
            IrStatement::SequenceExpr { name, kind, alias } => {
                let namespace = "public";
                let (val, default_col) = match kind {
                    varta_ir::SequenceExprKind::NextVal => {
                        principal.require(Permission::Write, name)?;
                        let (seq_id, generation, value) =
                            engine.advance_sequence_durable(namespace, name)?;
                        let mut st = seq_state.lock().map_err(|_| {
                            VartaError::internal("session sequence state lock poisoned")
                        })?;
                        st.record_nextval(seq_id, generation, value);
                        (value, "nextval")
                    }
                    varta_ir::SequenceExprKind::CurrVal => {
                        principal.require(Permission::Read, name)?;
                        let (seq_id, generation) = {
                            let cat = engine
                                .inner
                                .catalog
                                .lock()
                                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                            let def = cat.get_sequence(namespace, name)?;
                            (def.id, def.generation)
                        };
                        let st = seq_state.lock().map_err(|_| {
                            VartaError::internal("session sequence state lock poisoned")
                        })?;
                        (st.currval(seq_id, generation, name)?, "currval")
                    }
                };
                let mut row = BTreeMap::new();
                row.insert(
                    alias.clone().unwrap_or_else(|| default_col.to_string()),
                    Value::Int(val),
                );
                return Ok((
                    QueryOutput::Rows {
                        chunks: vec![vec![row]],
                        total_rows: 1,
                    },
                    None,
                ));
            }
            IrStatement::ListRules => {
                let rules = engine.list_rules_internal(principal)?;
                let total_rows = rules.len();
                let rows: Vec<BTreeMap<String, Value>> = rules
                    .into_iter()
                    .map(|r| {
                        let mut doc = BTreeMap::new();
                        doc.insert("name".to_string(), Value::String(r.name));
                        doc.insert(
                            "version".to_string(),
                            Value::Int(i64::try_from(r.version).unwrap_or(i64::MAX)),
                        );
                        doc.insert(
                            "scope_collections".to_string(),
                            Value::String(r.scope_collections.join(",")),
                        );
                        doc.insert("assertion_sql".to_string(), Value::String(r.assertion_sql));
                        doc.insert("enabled".to_string(), Value::Bool(r.enabled));
                        doc
                    })
                    .collect();
                let chunks = if rows.is_empty() {
                    Vec::new()
                } else {
                    vec![rows]
                };
                return Ok((QueryOutput::Rows { chunks, total_rows }, None));
            }
            _ => {}
        }
        engine.ensure_direct_mutation_allowed(&ir)?;
        let (_tenant_guard, primary_coll) =
            engine.authorize_ir_and_acquire_tenant(principal, &ir, &req_id)?;
        let as_of = extract_ir_as_of(&ir);
        let auth = RbacAuthorizer { principal };

        let mut plan = {
            let cat_guard = engine
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            plan_ir_statement_with_options(
                &ir,
                &cat_guard,
                params,
                &engine.inner.config.limits,
                &auth,
                sql_dialect == SqlDialect::Postgres,
            )?
        };
        engine.attach_and_validate_check_constraints(&mut plan)?;

        let (out, pos) = match plan {
            PhysicalPlan::Begin | PhysicalPlan::Commit | PhysicalPlan::Rollback => {
                Err(VartaError::invalid_query(
                    "use session.begin() / commit() / rollback() for explicit transactions",
                ))
            }
            PhysicalPlan::CreateCollection { collection } => {
                Self::apply_create_collection(engine, &collection, None)?;
                engine.inner.security.audit(
                    &principal.username,
                    "create_collection",
                    Some(&collection),
                    "allow",
                    &req_id,
                    "ok",
                );
                Ok((QueryOutput::Mutated { affected: 0 }, None))
            }
            PhysicalPlan::DropCollection {
                collection,
                if_exists,
            } => {
                let dropped = Self::apply_drop_collection(engine, &collection, if_exists)?;
                engine.inner.security.audit(
                    &principal.username,
                    "drop_collection",
                    Some(&collection),
                    "allow",
                    &req_id,
                    "ok",
                );
                Ok((
                    QueryOutput::Mutated {
                        affected: usize::from(dropped),
                    },
                    None,
                ))
            }
            PhysicalPlan::CreateTable {
                collection,
                schema,
                unique_indexes,
            } => {
                let identity_specs: Vec<varta_catalog::IdentitySpec> = schema
                    .fields
                    .values()
                    .filter_map(|fd| fd.identity.clone())
                    .collect();
                Self::apply_create_collection(engine, &collection, Some(schema))?;
                for id_spec in identity_specs {
                    let seq_def = {
                        let mut cat = engine
                            .inner
                            .catalog
                            .lock()
                            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                        cat.create_sequence(
                            varta_catalog::SequenceSpec {
                                namespace: "public".to_string(),
                                name: id_spec.sequence_name.clone(),
                                owner: principal.username.clone(),
                                start: Some(1),
                                increment: 1,
                                min_value: Some(1),
                                max_value: Some(i64::MAX),
                                cycle: false,
                            },
                            false,
                            &engine.inner.config.limits,
                        )?;
                        cat.get_sequence("public", &id_spec.sequence_name)?.clone()
                    };
                    Self::persist_ddl_ops(
                        engine,
                        vec![StorageOp::CreateSequence { sequence: seq_def }],
                    )?;
                }
                for (idx_name, cols) in unique_indexes {
                    engine.inner.txn_mgr.build_index_online(
                        &collection,
                        idx_name.clone(),
                        cols.clone(),
                        true,
                    )?;
                    // Always persist under `idx_name` (matching live `build_index_online` and
                    // `catalog.create_composite_index` above) so single-column PK/UNIQUE indexes
                    // do not collide with a subsequent `CREATE [UNIQUE] INDEX` whose legacy
                    // `StorageOp::CreateIndex` uses the column name (`W73-WAL-UNIQUE-IDX-REPLAY-01`).
                    Self::persist_ddl_ops(
                        engine,
                        vec![StorageOp::CreateCompositeIndex {
                            collection: collection.clone(),
                            name: idx_name.clone(),
                            fields: cols.clone(),
                            unique: true,
                        }],
                    )?;
                    let mut cat = engine
                        .inner
                        .catalog
                        .lock()
                        .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                    cat.create_composite_index(
                        &collection,
                        idx_name.clone(),
                        cols.clone(),
                        true,
                        true,
                        &engine.inner.config.limits,
                    )?;
                }
                engine.inner.security.audit(
                    &principal.username,
                    "create_table",
                    Some(&collection),
                    "allow",
                    &req_id,
                    "ok",
                );
                Ok((QueryOutput::Mutated { affected: 0 }, None))
            }
            PhysicalPlan::CreateIndex {
                collection,
                field,
                unique,
                if_not_exists,
            } => {
                Self::apply_create_index(engine, &collection, &field, unique, if_not_exists)?;
                engine.inner.security.audit(
                    &principal.username,
                    "create_index",
                    Some(&collection),
                    "allow",
                    &req_id,
                    "ok",
                );
                Ok((QueryOutput::Mutated { affected: 0 }, None))
            }
            _ => {
                let ir_colls = collect_ir_collections(&ir);
                let iso = if engine.collections_have_active_rules(&ir_colls)? {
                    IsolationLevel::Serializable
                } else {
                    IsolationLevel::SnapshotIsolation
                };
                let mut tx = match (branch, as_of) {
                    (Some(b), None) => engine.inner.txn_mgr.begin_on_branch(b, iso)?,
                    (Some(_), Some(_)) => {
                        return Err(VartaError::invalid_query(
                            "AS OF SYSTEM TIME cannot be combined with branch execution",
                        ));
                    }
                    (None, Some(varta_ir::AsOfSpec::Seq(seq))) => {
                        engine.inner.txn_mgr.begin_as_of_seq(seq)?
                    }
                    (None, Some(varta_ir::AsOfSpec::TimestampNs(ts))) => {
                        engine.inner.txn_mgr.begin_as_of_timestamp_ns(ts)?
                    }
                    (None, None) => engine.inner.txn_mgr.begin_with_isolation(iso)?,
                };
                let (out, pos) = if collect_positional {
                    let info_map = if info_schema::plan_uses_info_schema(&plan) {
                        info_schema::build_info_schema_map(engine, principal)?
                    } else {
                        BTreeMap::new()
                    };
                    let (o, p, _) = execute_in_txn_positional(
                        &mut tx,
                        &plan,
                        &engine.inner.config.exec_limits,
                        &cancel_token,
                        &info_map,
                    )?;
                    (o, p)
                } else if info_schema::plan_uses_info_schema(&plan) {
                    let info_map = info_schema::build_info_schema_map(engine, principal)?;
                    let (o, _) = execute_in_txn_with_info_schema(
                        &mut tx,
                        &plan,
                        &engine.inner.config.exec_limits,
                        &cancel_token,
                        &info_map,
                    )?;
                    (o, None)
                } else {
                    let o = execute_in_txn(
                        &mut tx,
                        &plan,
                        &engine.inner.config.exec_limits,
                        &cancel_token,
                    )?;
                    (o, None)
                };
                if matches!(out, QueryOutput::Mutated { .. })
                    || !tx.written_collections().is_empty()
                {
                    let _gate = engine.checkpoint_write_read_guard()?;
                    engine.enforce_rules_before_commit(principal, &mut tx)?;
                    tx.commit()?;
                } else {
                    tx.rollback();
                }
                Ok((out, pos))
            }
        }?;
        let (actor_tenant, _) = engine.user_tenant_and_roles(principal)?;
        let _ = engine.inner.chained_audit.append(
            &principal.username,
            &actor_tenant,
            "query",
            primary_coll.clone(),
            "allow",
            &req_id,
            "ok",
        );
        engine.apply_row_field_policy_to_positional(principal, primary_coll.as_deref(), out, pos)
    }

    fn build_checkpoint_branches(txn_mgr: &TransactionManager) -> Result<Vec<CheckpointBranch>> {
        let exported = txn_mgr.export_branch_checkpoints()?;
        let mut out = Vec::with_capacity(exported.len());
        for (meta, entries) in exported {
            let mut overlay_puts = Vec::new();
            let mut overlay_deletes = Vec::new();
            for (cname, rid, doc_opt) in entries {
                if let Some(doc) = doc_opt {
                    let obj = Value::Object(doc.to_object());
                    let json = varta_types::to_canonical_json_string(&obj)?;
                    overlay_puts.push((cname, rid.as_str().to_string(), json));
                } else {
                    overlay_deletes.push((cname, rid.as_str().to_string()));
                }
            }
            out.push(CheckpointBranch {
                name: meta.name,
                parent: meta.parent,
                base_seq: meta.base_seq,
                created_at_ns: meta.created_at_ns,
                delta_bytes: meta.delta_bytes,
                overlay_puts,
                overlay_deletes,
            });
        }
        Ok(out)
    }

    fn persist_ddl_ops(engine: &Engine, ops: Vec<StorageOp>) -> Result<()> {
        let _gate = engine.checkpoint_write_read_guard()?;
        if let Some(ref gc_slot) = engine.inner.group_committer {
            let gc = {
                let guard = gc_slot
                    .lock()
                    .map_err(|_| VartaError::internal("group_committer lock poisoned"))?;
                Arc::clone(&*guard)
            };
            gc.append_and_sync(*Uuid::new_v4().as_bytes(), ops)?;
        } else if let Some(ref journal_arc) = engine.inner.journal {
            let mut guard = journal_arc
                .lock()
                .map_err(|_| VartaError::internal("journal lock poisoned"))?;
            let wal_seq = guard.last_seq().saturating_add(1);
            guard.append_commit(&WalEntry {
                seq: wal_seq,
                txn_id: *Uuid::new_v4().as_bytes(),
                commit_seq: None,
                ops,
            })?;
        }
        Ok(())
    }

    fn apply_create_collection(
        engine: &Engine,
        collection: &str,
        schema: Option<CollectionSchema>,
    ) -> Result<()> {
        engine
            .inner
            .txn_mgr
            .create_collection(collection, schema.clone())?;
        Self::persist_ddl_ops(
            engine,
            vec![StorageOp::CreateCollection {
                name: collection.to_string(),
                schema: schema.clone(),
            }],
        )?;
        let mut cat = engine
            .inner
            .catalog
            .lock()
            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
        cat.create_collection(collection, schema, &engine.inner.config.limits)?;
        Ok(())
    }

    fn apply_drop_collection(engine: &Engine, collection: &str, if_exists: bool) -> Result<bool> {
        if engine.is_guarded_mutation_required(collection)? {
            return Err(VartaError::forbidden(format!(
                "drop denied for '{collection}': guarded mutation policy is enabled; disable policy first"
            )));
        }
        {
            let cat = engine
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            let referencing_rules = cat.rules_for_collections(&[collection.to_string()]);
            if !referencing_rules.is_empty() {
                return Err(VartaError::conflict(format!(
                    "cannot drop collection '{collection}': referenced by VartaRule '{}'",
                    referencing_rules[0].name
                )));
            }
        }
        let dropped = engine
            .inner
            .txn_mgr
            .drop_collection(collection, if_exists)?;
        if !dropped {
            return Ok(false);
        }
        Self::persist_ddl_ops(
            engine,
            vec![StorageOp::DropCollection {
                name: collection.to_string(),
            }],
        )?;
        let mut cat = engine
            .inner
            .catalog
            .lock()
            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
        cat.drop_collection(collection, true, &engine.inner.config.limits)?;
        drop(cat);
        engine.remove_collection_tenant_if_present(collection)?;
        Ok(true)
    }

    fn apply_create_index(
        engine: &Engine,
        collection: &str,
        field: &str,
        unique: bool,
        if_not_exists: bool,
    ) -> Result<()> {
        if if_not_exists {
            let cat = engine
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            let coll = cat.get_collection(collection)?;
            if let Some(existing) = coll.indexes.get(field) {
                let expected_fields = [field];
                if existing.unique != unique || existing.index_fields() != expected_fields {
                    return Err(VartaError::already_exists(format!(
                        "index '{collection}.{field}' already exists with conflicting definition (unique={}, fields={:?}; requested unique={unique}, fields={expected_fields:?})",
                        existing.unique,
                        existing.index_fields()
                    )));
                }
                return Ok(());
            }
        }
        engine
            .inner
            .txn_mgr
            .create_index(collection, field, unique)?;
        Self::persist_ddl_ops(
            engine,
            vec![StorageOp::CreateIndex {
                collection: collection.to_string(),
                field: field.to_string(),
                unique,
            }],
        )?;
        let mut cat = engine
            .inner
            .catalog
            .lock()
            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
        cat.create_index(collection, field, unique, &engine.inner.config.limits)
    }

    /// Begins an explicit session-bound transaction using default isolation.
    pub async fn begin(&self) -> Result<SessionTransaction> {
        self.begin_with_isolation(self.engine.inner.config.txn_config.default_isolation)
            .await
    }

    /// Begins an explicit session-bound transaction with the specified [`IsolationLevel`] (`M15-A`).
    pub async fn begin_with_isolation(
        &self,
        isolation: IsolationLevel,
    ) -> Result<SessionTransaction> {
        let principal = self.ensure_valid()?;
        let txn = self.engine.inner.txn_mgr.begin_with_isolation(isolation)?;
        Ok(SessionTransaction {
            engine: self.engine.clone(),
            principal,
            token: self.token.clone(),
            txn: Some(txn),
        })
    }

    /// Creates a Copy-on-Write branch atomically (`M14-B`, `ADR-0019`).
    pub fn create_branch(&self, name: &str, parent: Option<&str>) -> Result<BranchMeta> {
        let principal = self.ensure_valid()?;
        principal.require(Permission::Write, "*")?;
        let meta = self.engine.inner.txn_mgr.create_branch(name, parent)?;
        Self::persist_ddl_ops(
            &self.engine,
            vec![StorageOp::CreateBranch {
                name: meta.name.clone(),
                parent: meta.parent.clone(),
                base_seq: meta.base_seq,
            }],
        )?;
        self.engine.record_admin_audit(
            &principal.username,
            "branch_create",
            Some(name),
            "allow",
            &Uuid::new_v4().to_string(),
            "ok",
        );
        Ok(meta)
    }

    /// Creates a versioned cross-record VartaRule (`TD02`, `ADR-0020`).
    pub fn create_rule(&self, name: &str, assertion_sql: &str) -> Result<RuleDef> {
        let principal = self.ensure_valid()?;
        self.engine.create_rule_internal(
            &principal,
            name,
            assertion_sql,
            &Uuid::new_v4().to_string(),
        )
    }

    /// Drops a VartaRule (`TD02`, `ADR-0020`).
    pub fn drop_rule(&self, name: &str, if_exists: bool) -> Result<bool> {
        let principal = self.ensure_valid()?;
        self.engine
            .drop_rule_internal(&principal, name, if_exists, &Uuid::new_v4().to_string())
    }

    /// Lists all registered VartaRules (`TD02`, `ADR-0020`).
    pub fn list_rules(&self) -> Result<Vec<RuleDef>> {
        let principal = self.ensure_valid()?;
        self.engine.list_rules_internal(&principal)
    }

    /// Drops a Copy-on-Write branch and unpins its `base_seq` (`M14-B`, `ADR-0019`).
    pub fn drop_branch(&self, name: &str) -> Result<()> {
        let principal = self.ensure_valid()?;
        principal.require(Permission::Write, "*")?;
        self.engine.inner.txn_mgr.drop_branch(name)?;
        Self::persist_ddl_ops(
            &self.engine,
            vec![StorageOp::DropBranch {
                name: name.to_string(),
            }],
        )?;
        self.engine.record_admin_audit(
            &principal.username,
            "branch_drop",
            Some(name),
            "allow",
            &Uuid::new_v4().to_string(),
            "ok",
        );
        Ok(())
    }

    /// Lists all active Copy-on-Write branches (`M14-B`).
    pub fn list_branches(&self) -> Result<Vec<BranchMeta>> {
        let principal = self.ensure_valid()?;
        principal.require(Permission::Read, "*")?;
        self.engine.inner.txn_mgr.list_branches()
    }

    /// Computes a deterministic diff and parent conflict check for `name` (`M14-C`).
    pub fn diff_branch(&self, name: &str) -> Result<Vec<BranchDiffEntry>> {
        let principal = self.ensure_valid()?;
        principal.require(Permission::Read, "*")?;
        self.engine.inner.txn_mgr.diff_branch(name)
    }

    /// Pins a historical commit sequence against MVCC GC (`M14-A`, `ADR-0019`).
    pub fn pin_temporal_seq(&self, seq: CommitSeq) -> Result<u64> {
        let principal = self.ensure_valid()?;
        principal.require(Permission::Read, "*")?;
        self.engine.inner.txn_mgr.pin_temporal_seq(seq)
    }

    /// Releases a temporal GC pin (`M14-A`, `ADR-0019`).
    pub fn unpin_temporal(&self, pin_id: u64) -> Result<()> {
        let _principal = self.ensure_valid()?;
        self.engine.inner.txn_mgr.unpin_temporal(pin_id)
    }

    /// Begins a transaction on `branch` (`M14-B`, `ADR-0019`).
    pub async fn begin_on_branch(
        &self,
        branch: &str,
        isolation: IsolationLevel,
    ) -> Result<SessionTransaction> {
        let principal = self.ensure_valid()?;
        let txn = self
            .engine
            .inner
            .txn_mgr
            .begin_on_branch(branch, isolation)?;
        Ok(SessionTransaction {
            engine: self.engine.clone(),
            principal,
            token: self.token.clone(),
            txn: Some(txn),
        })
    }

    /// Begins a strictly read-only temporal `as_of` snapshot at `seq` (`M14-A`, `ADR-0019`).
    pub async fn begin_as_of_seq(&self, seq: CommitSeq) -> Result<SessionTransaction> {
        let principal = self.ensure_valid()?;
        let txn = self.engine.inner.txn_mgr.begin_as_of_seq(seq)?;
        Ok(SessionTransaction {
            engine: self.engine.clone(),
            principal,
            token: self.token.clone(),
            txn: Some(txn),
        })
    }

    /// Begins a strictly read-only temporal `as_of` snapshot at `ts_ns` (`M14-A`, `ADR-0019`).
    pub async fn begin_as_of_timestamp_ns(&self, ts_ns: u64) -> Result<SessionTransaction> {
        let principal = self.ensure_valid()?;
        let txn = self.engine.inner.txn_mgr.begin_as_of_timestamp_ns(ts_ns)?;
        Ok(SessionTransaction {
            engine: self.engine.clone(),
            principal,
            token: self.token.clone(),
            txn: Some(txn),
        })
    }

    /// Begins a server-managed transaction handle bound to this session's principal.
    pub fn begin_managed(&self) -> Result<TxnId> {
        self.begin_managed_with_isolation(self.engine.inner.config.txn_config.default_isolation)
    }

    /// Begins a server-managed transaction handle with the specified [`IsolationLevel`] (`M15-A`).
    pub fn begin_managed_with_isolation(&self, isolation: IsolationLevel) -> Result<TxnId> {
        let principal = self.ensure_valid()?;
        let mut guard = self
            .engine
            .inner
            .managed_txns
            .lock()
            .map_err(|_| VartaError::internal("managed_txns lock poisoned"))?;
        if guard.len() >= self.engine.inner.config.max_managed_txns {
            return Err(VartaError::resource_limit(
                "too many active managed transactions",
            ));
        }
        let txn = self.engine.inner.txn_mgr.begin_with_isolation(isolation)?;
        let id = txn.id();
        guard.insert(
            id,
            ManagedTxn {
                owner: principal.username,
                txn,
            },
        );
        Ok(id)
    }

    /// Executes a VartaQL statement inside a server-managed transaction, enforcing ownership.
    pub async fn query_managed(
        &self,
        txn_id: TxnId,
        vql: &str,
        params: Params,
    ) -> Result<QueryOutput> {
        self.query_managed_with_language(txn_id, vql, params, QueryLanguage::VartaQl)
            .await
    }

    /// Executes a statement in the specified [`QueryLanguage`] inside a server-managed transaction.
    pub async fn query_managed_with_language(
        &self,
        txn_id: TxnId,
        input: &str,
        params: Params,
        language: QueryLanguage,
    ) -> Result<QueryOutput> {
        self.query_managed_with_language_version(txn_id, input, params, language, None)
            .await
    }

    /// Executes a SQL statement under an explicit [`SqlDialect`] inside a server-managed transaction.
    pub async fn query_managed_with_sql_dialect(
        &self,
        txn_id: TxnId,
        input: &str,
        params: Params,
        sql_dialect: SqlDialect,
    ) -> Result<QueryOutput> {
        self.query_managed_with_sql_dialect_cancel(txn_id, input, params, sql_dialect, None)
            .await
    }

    /// Executes a SQL statement under an explicit [`SqlDialect`] with cooperative [`CancelToken`]
    /// inside a server-managed transaction.
    pub async fn query_managed_with_sql_dialect_cancel(
        &self,
        txn_id: TxnId,
        input: &str,
        params: Params,
        sql_dialect: SqlDialect,
        cancel: Option<&CancelToken>,
    ) -> Result<QueryOutput> {
        self.query_managed_inner(
            txn_id,
            input,
            params,
            QueryLanguage::Sql,
            None,
            sql_dialect,
            cancel,
        )
        .await
    }

    /// Executes a statement with explicit negotiated `language_version` inside a server-managed transaction.
    pub async fn query_managed_with_language_version(
        &self,
        txn_id: TxnId,
        input: &str,
        params: Params,
        language: QueryLanguage,
        language_version: Option<&str>,
    ) -> Result<QueryOutput> {
        self.query_managed_with_language_version_cancel(
            txn_id,
            input,
            params,
            language,
            language_version,
            None,
        )
        .await
    }

    /// Executes a statement with explicit negotiated `language_version` and cooperative [`CancelToken`]
    /// inside a server-managed transaction.
    pub async fn query_managed_with_language_version_cancel(
        &self,
        txn_id: TxnId,
        input: &str,
        params: Params,
        language: QueryLanguage,
        language_version: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Result<QueryOutput> {
        self.query_managed_inner(
            txn_id,
            input,
            params,
            language,
            language_version,
            SqlDialect::Native,
            cancel,
        )
        .await
    }

    /// Executes a SQL statement with explicit [`SqlDialect`] inside a server-managed transaction,
    /// returning positional rows when a `Project` stage executes (`W64_03`).
    pub async fn query_managed_positional_with_sql_dialect_cancel(
        &self,
        txn_id: TxnId,
        input: &str,
        params: Params,
        sql_dialect: SqlDialect,
        cancel: Option<&CancelToken>,
    ) -> Result<(QueryOutput, Option<PositionalRows>)> {
        self.query_managed_inner_pos(
            txn_id,
            input,
            params,
            QueryLanguage::Sql,
            None,
            sql_dialect,
            cancel,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn query_managed_inner(
        &self,
        txn_id: TxnId,
        input: &str,
        params: Params,
        language: QueryLanguage,
        language_version: Option<&str>,
        sql_dialect: SqlDialect,
        cancel: Option<&CancelToken>,
    ) -> Result<QueryOutput> {
        self.query_managed_inner_pos(
            txn_id,
            input,
            params,
            language,
            language_version,
            sql_dialect,
            cancel,
            false,
        )
        .await
        .map(|(out, _)| out)
    }

    #[allow(clippy::too_many_arguments)]
    async fn query_managed_inner_pos(
        &self,
        txn_id: TxnId,
        input: &str,
        params: Params,
        language: QueryLanguage,
        language_version: Option<&str>,
        sql_dialect: SqlDialect,
        cancel: Option<&CancelToken>,
        collect_positional: bool,
    ) -> Result<(QueryOutput, Option<PositionalRows>)> {
        let principal = self.ensure_valid()?;
        let bg_guard = self.engine.try_enter_bg_op()?;
        let engine = self.engine.clone();
        let input = input.to_string();
        let ver = language_version.map(ToString::to_string);
        let cancel_token = cancel.cloned().unwrap_or_default();
        tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine,
                _bg: bg_guard,
            };
            let engine = &holder.engine;
            cancel_token.check()?;
            let req_id = Uuid::new_v4().to_string();
            let ir = parse_to_ir_versioned_with_sql_dialect(
                &input,
                language,
                ver.as_deref(),
                sql_dialect,
                &engine.inner.config.vql_limits,
            )?;
            if let Some(sp_res) = match &ir {
                IrStatement::Savepoint(name) => Some((0u8, name.clone())),
                IrStatement::ReleaseSavepoint(name) => Some((1u8, name.clone())),
                IrStatement::RollbackToSavepoint(name) => Some((2u8, name.clone())),
                _ => None,
            } {
                let mut guard = engine
                    .inner
                    .managed_txns
                    .lock()
                    .map_err(|_| VartaError::internal("managed_txns lock poisoned"))?;
                let managed = guard
                    .get_mut(&txn_id)
                    .ok_or_else(|| VartaError::not_found("transaction not found"))?;
                if managed.owner != principal.username {
                    return Err(VartaError::forbidden(
                        "transaction belongs to a different principal",
                    ));
                }
                match sp_res.0 {
                    0 => managed.txn.savepoint(&sp_res.1)?,
                    1 => managed.txn.release_savepoint(&sp_res.1)?,
                    _ => managed.txn.rollback_to_savepoint(&sp_res.1)?,
                }
                return Ok((QueryOutput::Mutated { affected: 0 }, None));
            }
            engine.ensure_direct_mutation_allowed(&ir)?;
            let (_tenant_guard, primary_coll) =
                engine.authorize_ir_and_acquire_tenant(&principal, &ir, &req_id)?;
            let auth = RbacAuthorizer {
                principal: &principal,
            };
            let mut plan = {
                let cat = engine
                    .inner
                    .catalog
                    .lock()
                    .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                plan_ir_statement_with_options(
                    &ir,
                    &cat,
                    &params,
                    &engine.inner.config.limits,
                    &auth,
                    sql_dialect == SqlDialect::Postgres,
                )?
            };
            engine.attach_and_validate_check_constraints(&mut plan)?;

            let (out, pos) = {
                let mut guard = engine
                    .inner
                    .managed_txns
                    .lock()
                    .map_err(|_| VartaError::internal("managed_txns lock poisoned"))?;
                let managed = guard
                    .get_mut(&txn_id)
                    .ok_or_else(|| VartaError::not_found("transaction not found"))?;
                if managed.owner != principal.username {
                    return Err(VartaError::forbidden(
                        "transaction belongs to a different principal",
                    ));
                }
                if collect_positional {
                    let info_map = if info_schema::plan_uses_info_schema(&plan) {
                        info_schema::build_info_schema_map(engine, &principal)?
                    } else {
                        BTreeMap::new()
                    };
                    let (o, p, _) = execute_in_txn_positional(
                        &mut managed.txn,
                        &plan,
                        &engine.inner.config.exec_limits,
                        &cancel_token,
                        &info_map,
                    )?;
                    (o, p)
                } else if info_schema::plan_uses_info_schema(&plan) {
                    let info_map = info_schema::build_info_schema_map(engine, &principal)?;
                    let (o, _) = execute_in_txn_with_info_schema(
                        &mut managed.txn,
                        &plan,
                        &engine.inner.config.exec_limits,
                        &cancel_token,
                        &info_map,
                    )?;
                    (o, None)
                } else {
                    let o = execute_in_txn(
                        &mut managed.txn,
                        &plan,
                        &engine.inner.config.exec_limits,
                        &cancel_token,
                    )?;
                    (o, None)
                }
            };
            engine.apply_row_field_policy_to_positional(
                &principal,
                primary_coll.as_deref(),
                out,
                pos,
            )
        })
        .await
        .map_err(|e| VartaError::internal(format!("managed query panicked: {e}")))?
    }

    /// Commits a server-managed transaction, enforcing principal ownership.
    pub async fn commit_managed(&self, txn_id: TxnId) -> Result<CommitSeq> {
        self.commit_managed_with_request_id(txn_id, None).await
    }

    /// Commits a server-managed transaction with a durable client `request_id` (`M11-01`).
    ///
    /// If `request_id` was already committed, returns the prior `CommitSeq` deterministically.
    pub async fn commit_managed_idempotent(
        &self,
        txn_id: TxnId,
        request_id: &str,
    ) -> Result<CommitSeq> {
        self.commit_managed_with_request_id(txn_id, Some(request_id.to_string()))
            .await
    }

    async fn commit_managed_with_request_id(
        &self,
        txn_id: TxnId,
        request_id: Option<String>,
    ) -> Result<CommitSeq> {
        let principal = self.ensure_valid()?;
        let bg_guard = self.engine.try_enter_bg_op()?;
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine,
                _bg: bg_guard,
            };
            let engine = &holder.engine;
            let mut managed = {
                let mut guard = engine
                    .inner
                    .managed_txns
                    .lock()
                    .map_err(|_| VartaError::internal("managed_txns lock poisoned"))?;
                let owner_ok = guard
                    .get(&txn_id)
                    .ok_or_else(|| VartaError::not_found("transaction not found"))?
                    .owner
                    == principal.username;
                if !owner_ok {
                    return Err(VartaError::forbidden(
                        "transaction belongs to a different principal",
                    ));
                }
                guard
                    .remove(&txn_id)
                    .ok_or_else(|| VartaError::not_found("transaction not found"))?
            };

            if let Some(ref req_id) = request_id {
                validate_request_id(req_id)?;
                let (actor_tenant, _) = engine.user_tenant_and_roles(&principal)?;
                let scoped_key = scoped_request_key(&actor_tenant, req_id);
                let payload_hash =
                    varta_security::sha256_hex(&managed.txn.canonical_write_set_bytes()?);

                let _idem_guard =
                    engine.inner.idempotency_commit_gate.lock().map_err(|_| {
                        VartaError::internal("idempotency_commit_gate lock poisoned")
                    })?;
                let existing_entry: Option<(CommitSeq, Option<String>)> = engine
                    .inner
                    .idempotency
                    .lock()
                    .map_err(|_| VartaError::internal("idempotency lock poisoned"))?
                    .lookup_with_fingerprint(&scoped_key)
                    .map(|(s, fp)| (s, fp.map(ToString::to_string)));
                if let Some((prior_seq, prior_fp)) = existing_entry {
                    match prior_fp {
                        Some(fp) => {
                            if fp != payload_hash {
                                if let Ok(mut st) = engine.inner.idempotency.lock() {
                                    st.payload_conflicts = st.payload_conflicts.saturating_add(1);
                                }
                                managed.txn.rollback();
                                return Err(VartaError::conflict(
                                    "request_id was already committed with a different payload",
                                ));
                            }
                            if let Ok(mut st) = engine.inner.idempotency.lock() {
                                st.duplicate_hits = st.duplicate_hits.saturating_add(1);
                            }
                            managed.txn.rollback();
                            return Ok(prior_seq);
                        }
                        None => {
                            // Fail-closed legacy handling (`ADR-0028`): recovered markers without a
                            // stored SHA-256 fingerprint cannot safely verify payload equivalence.
                            if let Ok(mut st) = engine.inner.idempotency.lock() {
                                st.payload_conflicts = st.payload_conflicts.saturating_add(1);
                            }
                            managed.txn.rollback();
                            return Err(VartaError::conflict(
                                "request_id was already committed under a legacy record without a payload fingerprint; replay rejected (fail-closed)",
                            ));
                        }
                    }
                }

                managed.txn.set_request_id(scoped_key.clone());
                managed
                    .txn
                    .set_request_payload_sha256(payload_hash.clone());
                let _gate = engine.checkpoint_write_read_guard()?;
                engine.enforce_rules_before_commit(&principal, &mut managed.txn)?;
                let cseq = managed.txn.commit()?;
                if let Ok(mut st) = engine.inner.idempotency.lock() {
                    st.insert_bounded(scoped_key, cseq, Some(payload_hash));
                }
                return Ok(cseq);
            }

            let _gate = engine.checkpoint_write_read_guard()?;
            engine.enforce_rules_before_commit(&principal, &mut managed.txn)?;
            managed.txn.commit()
        })
        .await
        .map_err(|e| VartaError::internal(format!("commit worker panicked: {e}")))?
    }

    /// Looks up whether `request_id` was durably committed (`M11-01`).
    pub fn lookup_request_id(&self, request_id: &str) -> Result<Option<CommitSeq>> {
        let _ = self.ensure_valid()?;
        self.engine.lookup_request_id(request_id)
    }

    /// Streams Change Data Capture (CDC) events strictly after `after_seq`,
    /// filtered by RBAC, tenant isolation, and [`RowFieldPolicy`] (`M11-03`, `S05`, `OD-119`).
    pub fn cdc_since(&self, after_seq: CommitSeq, limit: usize) -> Result<Vec<CdcEvent>> {
        Ok(self.cdc_poll(after_seq, limit)?.events)
    }

    /// Polls committed CDC events strictly after `after_seq` with explicit gap detection (`OD-119`).
    pub fn cdc_poll(&self, after_seq: CommitSeq, limit: usize) -> Result<CdcPollResult> {
        let principal = self.ensure_valid()?;
        let (actor_tenant, actor_roles) = self.engine.user_tenant_and_roles(&principal)?;
        let raw = self
            .engine
            .inner
            .cdc_store
            .poll_since(after_seq, usize::MAX)?;
        let policies = self
            .engine
            .inner
            .row_policies
            .lock()
            .map_err(|_| VartaError::internal("row_policies lock poisoned"))?;
        let mut out = Vec::new();
        for ev in raw.events {
            let coll_tenant = self.engine.collection_tenant(&ev.collection)?;
            if TenantManager::authorize_tenant_access(
                &actor_tenant,
                &coll_tenant,
                principal.has_permission(Permission::Admin, "*"),
            )
            .is_err()
            {
                continue;
            }
            if principal.require(Permission::Read, &ev.collection).is_ok() {
                let mut cloned = ev;
                if let Some(policy) = policies.get(&cloned.collection) {
                    if let Some(ref mut doc) = cloned.doc {
                        if !policy.apply_to_row(doc, &principal.username, &actor_roles) {
                            continue;
                        }
                    }
                }
                out.push(cloned);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(CdcPollResult {
            events: out,
            gap_detected: raw.gap_detected,
            earliest_available_seq: raw.earliest_available_seq,
            latest_seq: raw.latest_seq,
        })
    }

    /// Commits a persistent CDC consumer offset scoped to the authenticated principal (`OD-119`).
    pub fn cdc_commit_offset(&self, consumer_id: &str, seq: CommitSeq) -> Result<()> {
        let principal = self.ensure_valid()?;
        self.engine
            .inner
            .cdc_store
            .commit_offset(consumer_id, &principal.username, seq)
    }

    /// Retrieves a persistent CDC consumer offset scoped to the authenticated principal (`OD-119`).
    pub fn cdc_get_offset(&self, consumer_id: &str) -> Result<Option<CommitSeq>> {
        let principal = self.ensure_valid()?;
        self.engine
            .inner
            .cdc_store
            .get_offset(consumer_id, &principal.username)
    }

    /// Rolls back a server-managed transaction, enforcing principal ownership.
    pub fn rollback_managed(&self, txn_id: TxnId) -> Result<()> {
        let principal = self.ensure_valid()?;
        let mut guard = self
            .engine
            .inner
            .managed_txns
            .lock()
            .map_err(|_| VartaError::internal("managed_txns lock poisoned"))?;
        let owner_ok = guard
            .get(&txn_id)
            .ok_or_else(|| VartaError::not_found("transaction not found"))?
            .owner
            == principal.username;
        if !owner_ok {
            return Err(VartaError::forbidden(
                "transaction belongs to a different principal",
            ));
        }
        if let Some(m) = guard.remove(&txn_id) {
            m.txn.rollback();
        }
        Ok(())
    }

    /// Writes a consistent checkpoint in Disk mode (requires Backup or Admin).
    pub async fn checkpoint(&self) -> Result<u64> {
        self.checkpoint_outcome().await.map(|o| o.wal_seq)
    }

    /// Writes a consistent checkpoint in Disk mode and returns the atomically captured
    /// `(wal_seq, commit_seq)` pair (`R-12`, `ADR-0040`).
    pub async fn checkpoint_outcome(&self) -> Result<CheckpointOutcome> {
        let principal = self.ensure_valid()?;
        principal.require(Permission::Backup, "*")?;
        self.engine.checkpoint_internal_outcome().await
    }

    /// Creates a consistent, encrypted chunked backup snapshot (`VDBK` v2, `ADR-0029`)
    /// in `dest_dir` (requires `Backup` permission).
    /// Fails if `dest_dir` already contains a backup or live database.
    ///
    /// Always returns the logical DML [`CommitSeq`] (`EngineMetrics::latest_commit_seq`),
    /// never the physical WAL sequence (`R-12`). Use [`Session::backup_outcome`] or
    /// [`Session::backup_chunked_outcome`] when both `commit_seq` and `wal_seq` are needed.
    pub async fn backup(
        &self,
        dest_dir: impl AsRef<Path>,
        backup_key: Option<EncryptionKey>,
        allow_unencrypted: bool,
    ) -> Result<CommitSeq> {
        self.backup_outcome(dest_dir, backup_key, allow_unencrypted)
            .await
            .map(|outcome| outcome.commit_seq)
    }

    /// Creates a consistent, encrypted chunked backup snapshot (`VDBK` v2, `ADR-0029`)
    /// and returns domain-separated [`BackupOutcome`] metadata (`R-12`).
    pub async fn backup_outcome(
        &self,
        dest_dir: impl AsRef<Path>,
        backup_key: Option<EncryptionKey>,
        allow_unencrypted: bool,
    ) -> Result<BackupOutcome> {
        self.backup_chunked_outcome(
            dest_dir,
            backup_key,
            allow_unencrypted,
            DEFAULT_BACKUP_CHUNK_BYTES,
        )
        .await
    }

    /// Creates a consistent, encrypted chunked backup snapshot using an explicit chunk size
    /// (`MIN_BACKUP_CHUNK_BYTES..=MAX_BACKUP_CHUNK_BYTES`, `ADR-0029`).
    ///
    /// Always returns the logical DML [`CommitSeq`] (`EngineMetrics::latest_commit_seq`),
    /// never the physical WAL sequence (`R-12`). Use [`Session::backup_chunked_outcome`]
    /// when both `commit_seq` and `wal_seq` are needed.
    pub async fn backup_chunked(
        &self,
        dest_dir: impl AsRef<Path>,
        backup_key: Option<EncryptionKey>,
        allow_unencrypted: bool,
        chunk_size_bytes: usize,
    ) -> Result<CommitSeq> {
        self.backup_chunked_outcome(dest_dir, backup_key, allow_unencrypted, chunk_size_bytes)
            .await
            .map(|outcome| outcome.commit_seq)
    }

    /// Creates a consistent, encrypted chunked backup snapshot using an explicit chunk size
    /// (`MIN_BACKUP_CHUNK_BYTES..=MAX_BACKUP_CHUNK_BYTES`, `ADR-0029`) and returns
    /// domain-separated [`BackupOutcome`] metadata (`R-12`).
    pub async fn backup_chunked_outcome(
        &self,
        dest_dir: impl AsRef<Path>,
        backup_key: Option<EncryptionKey>,
        allow_unencrypted: bool,
        chunk_size_bytes: usize,
    ) -> Result<BackupOutcome> {
        let principal = self.ensure_valid()?;
        principal.require(Permission::Backup, "*")?;
        let dest = dest_dir.as_ref().to_path_buf();
        // Serialize backups against live checkpoints so `VDLI`/`VDLC` generations and
        // `wal.log` reclamation cannot race with base-checkpoint + delta capture (`ADR-0040`).
        let _ckpt_sf = self.engine.inner.checkpoint_mutex.lock().await;
        let bg_guard = self.engine.try_enter_bg_op()?;
        let engine = self.engine.clone();
        let req_id = Uuid::new_v4().to_string();

        let res = tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine,
                _bg: bg_guard,
            };
            let engine = &holder.engine;
            validate_safe_path(&dest)?;
            if dest.join("manifest.vdb").exists() || dest.join("backup.vdb").exists() {
                return Err(VartaError::already_exists(format!(
                    "destination '{}' already contains database or backup files",
                    dest.display()
                )));
            }
            let cipher = match (backup_key.as_ref(), allow_unencrypted) {
                (Some(k), _) => Some(AeadCipher::new(k)),
                (None, true) => None,
                (None, false) => {
                    return Err(VartaError::forbidden(
                        "backup encryption key is required unless allow_unencrypted is true",
                    ));
                }
            };

            // Fail closed before creating dest or writing chunks if the database has an
            // initialized security catalog that would be missing or stripped from an
            // unencrypted backup.
            if let Some(ref src_dir) = engine.inner.data_dir {
                let src_cat = src_dir.join(SECURITY_CATALOG_FILE);
                let src_marker = src_dir.join(SECURITY_CATALOG_INIT_MARKER);
                let src_cat_present = path_exists_or_symlink(&src_cat);
                let src_marker_present = path_exists_or_symlink(&src_marker);
                if src_marker_present && !src_cat_present {
                    return Err(VartaError::corruption(
                        "security catalog missing after initialization; refusing incomplete backup",
                    ));
                }
                if src_cat_present && backup_key.is_none() {
                    return Err(VartaError::forbidden(
                        "backup encryption key is required to back up initialized security catalog",
                    ));
                }
            }

            // Acquire exclusive write gate for a consistent snapshot of `(live_manifest,
            // base_checkpoint, wal.log, security_catalog)` without torn concurrent WAL appends.
            // Lock order matches `run_checkpoint_blocking` (must NOT acquire
            // `idempotency_commit_gate` here: `commit_managed_with_request_id` acquires
            // `idempotency_commit_gate -> checkpoint_write_gate`, and `_write_gate` already
            // excludes all in-flight commits and `idempotency` inserts under its read guard):
            // `checkpoint_mutex -> checkpoint_write_gate -> txn_mgr -> catalog -> idempotency -> journal -> security_catalog_write_lock`.
            let _write_gate = engine
                .inner
                .checkpoint_write_gate
                .write()
                .map_err(|_| VartaError::internal("checkpoint_write_gate lock poisoned"))?;

            fs::create_dir_all(&dest).map_err(|e| {
                VartaError::storage_error(format!(
                    "failed to create backup directory '{}': {e}",
                    dest.display()
                ))
            })?;

            let tx = engine.inner.txn_mgr.begin()?;
            let seq = tx.snapshot_seq();
            let live_ckpt_info: Option<(Manifest, usize)> =
                if let Some(ref journal_arc) = engine.inner.journal {
                    let j = journal_arc
                        .lock()
                        .map_err(|_| VartaError::internal("journal lock poisoned"))?;
                    Some((j.manifest().clone(), j.max_frame_bytes()))
                } else {
                    None
                };

            let (src_cipher, max_wal_frame) = match &engine.inner.config.durability {
                DurabilityMode::Disk { disk_config, .. } => (
                    disk_config.encryption_key.as_ref().map(AeadCipher::new),
                    disk_config.max_frame_bytes.max(64 * 1024 * 1024),
                ),
                DurabilityMode::Memory => (None, 64 * 1024 * 1024),
            };

            let (
                manifest_ckpt_seq,
                manifest_ckpt_gen,
                manifest_ckpt_commit_seq,
                summary,
                wal_summary,
                outcome_commit_seq,
                outcome_wal_seq,
            ) = if let (Some(ref src_dir), Some((ref live_manifest, live_max_frame))) =
                (&engine.inner.data_dir, &live_ckpt_info)
            {
                if live_manifest.checkpoint_seq > 0 {
                    // Checkpointed live DB (`ADR-0040`): back up the authentic base checkpoint at
                    // `C = live_manifest.checkpoint_seq` plus contiguous WAL frames `C+1..=W`.
                    tx.rollback();
                    let base_ckpt_seq = live_manifest.checkpoint_seq;
                    let ckpt_file = live_manifest.checkpoint_file.as_deref().ok_or_else(|| {
                        VartaError::corruption(
                            "live manifest declares checkpoint_seq > 0 without checkpoint_file",
                        )
                    })?;
                    let ckpt_file = validate_wal_archive_name(ckpt_file)?;
                    let mut chunk_writer =
                        ChunkedBackupWriter::new(&dest, chunk_size_bytes, cipher.as_ref())?;
                    let ckpt_commit_seq = if live_manifest.checkpoint_chunked {
                        read_chunked_live_checkpoint_stream(
                            src_dir,
                            ckpt_file,
                            base_ckpt_seq,
                            live_manifest.checkpoint_generation,
                            *live_max_frame,
                            src_cipher.as_ref(),
                            |reader| {
                                struct TeeReader<'a, R, W> {
                                    reader: R,
                                    writer: &'a mut W,
                                }
                                impl<R: Read, W: Write> Read for TeeReader<'_, R, W> {
                                    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                                        let n = self.reader.read(buf)?;
                                        if n > 0 {
                                            self.writer.write_all(&buf[..n])?;
                                        }
                                        Ok(n)
                                    }
                                }
                                let tee = TeeReader {
                                    reader,
                                    writer: &mut chunk_writer,
                                };
                                let mut buf_reader = BufReader::with_capacity(64 * 1024, tee);
                                let cs_opt = validate_checkpoint_json_meta_streaming(
                                    &mut buf_reader,
                                    base_ckpt_seq,
                                )?;
                                let _ = std::io::copy(&mut buf_reader, &mut std::io::sink())
                                    .map_err(|e| {
                                        VartaError::corruption(format!(
                                            "failed draining live checkpoint stream to backup: {e}"
                                        ))
                                    })?;
                                Ok(cs_opt)
                            },
                        )?
                    } else {
                        let ckpt_path = src_dir.join(ckpt_file);
                        if fs::symlink_metadata(&ckpt_path)
                            .map(|m| m.file_type().is_symlink())
                            .unwrap_or(false)
                        {
                            return Err(VartaError::corruption(format!(
                                "live checkpoint '{ckpt_file}' must not be a symlink"
                            )));
                        }
                        let f = fs::File::open(&ckpt_path).map_err(|e| {
                            VartaError::corruption(format!(
                                "live checkpoint '{ckpt_file}' missing: {e}"
                            ))
                        })?;
                        let mut b_reader = BufReader::new(f);
                        match decode_frame(
                            &mut b_reader,
                            MAGIC_CHECKPOINT,
                            max_wal_frame,
                            src_cipher.as_ref(),
                        )? {
                            FrameRead::Ok { seq: f_seq, payload } => {
                                if f_seq != base_ckpt_seq {
                                    return Err(VartaError::corruption(
                                        "live v1 checkpoint sequence mismatch against manifest",
                                    ));
                                }
                                let cs_opt = validate_checkpoint_json_meta_streaming(
                                    std::io::Cursor::new(&payload),
                                    base_ckpt_seq,
                                )?;
                                chunk_writer.write_all(&payload).map_err(|e| {
                                    VartaError::storage_error(format!(
                                        "failed writing live v1 checkpoint into backup chunks: {e}"
                                    ))
                                })?;
                                cs_opt
                            }
                            FrameRead::Eof | FrameRead::TornTrailingWrite => {
                                return Err(VartaError::corruption(
                                    "live v1 checkpoint is truncated",
                                ));
                            }
                        }
                    };
                    let summary = chunk_writer.finish()?;
                    let src_wal = src_dir.join("wal.log");
                    let wal_summary = if src_wal.exists() {
                        stream_wal_archive_after_seq(
                            &src_wal,
                            &dest.join("wal_archive.log"),
                            base_ckpt_seq,
                            src_cipher.as_ref(),
                            cipher.as_ref(),
                            max_wal_frame,
                        )?
                    } else {
                        WalArchiveSummary {
                            frames_copied: 0,
                            first_seq: None,
                            last_seq: None,
                        }
                    };
                    let ckpt_gen = if live_manifest.checkpoint_chunked {
                        live_manifest.checkpoint_generation
                    } else {
                        0
                    };
                    let ret_commit_seq = if wal_summary.frames_copied == 0 {
                        ckpt_commit_seq.unwrap_or(seq)
                    } else {
                        seq
                    };
                    let ret_wal_seq = wal_summary.last_seq.unwrap_or(base_ckpt_seq);
                    (
                        base_ckpt_seq,
                        ckpt_gen,
                        ckpt_commit_seq,
                        summary,
                        wal_summary,
                        ret_commit_seq,
                        ret_wal_seq,
                    )
                } else {
                    // Base-0 disk DB: stream MVCC snapshot at `seq` plus contiguous WAL `1..=W`.
                    let cat_snapshot = {
                        let guard = engine
                            .inner
                            .catalog
                            .lock()
                            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                        guard.clone()
                    };
                    let mut coll_defs = BTreeMap::new();
                    for coll_name in cat_snapshot.list_collections() {
                        let def = cat_snapshot.get_collection(coll_name)?.clone();
                        coll_defs.insert(coll_name.to_string(), def);
                    }
                    let branches = Session::build_checkpoint_branches(&engine.inner.txn_mgr)?;
                    let min_retained_seq = engine.inner.txn_mgr.min_retained_seq()?;
                    let (idempotency_markers, idempotency_fingerprints) = {
                        let guard = engine
                            .inner
                            .idempotency
                            .lock()
                            .map_err(|_| VartaError::internal("idempotency lock poisoned"))?;
                        guard.snapshot(seq)
                    };
                    let rules = cat_snapshot.list_rules();
                    let sequences = cat_snapshot.all_sequences();

                    let mut chunk_writer =
                        ChunkedBackupWriter::new(&dest, chunk_size_bytes, cipher.as_ref())?;
                    stream_checkpoint_state_json(
                        &mut chunk_writer,
                        seq,
                        seq,
                        &coll_defs,
                        &engine.inner.txn_mgr,
                        &branches,
                        min_retained_seq,
                        &rules,
                        &sequences,
                        &idempotency_markers,
                        &idempotency_fingerprints,
                    )?;
                    tx.rollback();
                    let summary = chunk_writer.finish()?;

                    let src_wal = src_dir.join("wal.log");
                    let wal_summary = if src_wal.exists() {
                        stream_wal_archive_after_seq(
                            &src_wal,
                            &dest.join("wal_archive.log"),
                            0,
                            src_cipher.as_ref(),
                            cipher.as_ref(),
                            max_wal_frame,
                        )?
                    } else {
                        WalArchiveSummary {
                            frames_copied: 0,
                            first_seq: None,
                            last_seq: None,
                        }
                    };
                    let ret_wal_seq = wal_summary.last_seq.unwrap_or(seq);
                    (seq, 0u64, Some(seq), summary, wal_summary, seq, ret_wal_seq)
                }
            } else {
                // Memory mode: stream MVCC snapshot at `seq` with no WAL archive.
                let cat_snapshot = {
                    let guard = engine
                        .inner
                        .catalog
                        .lock()
                        .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                    guard.clone()
                };
                let mut coll_defs = BTreeMap::new();
                for coll_name in cat_snapshot.list_collections() {
                    let def = cat_snapshot.get_collection(coll_name)?.clone();
                    coll_defs.insert(coll_name.to_string(), def);
                }
                let branches = Session::build_checkpoint_branches(&engine.inner.txn_mgr)?;
                let min_retained_seq = engine.inner.txn_mgr.min_retained_seq()?;
                let (idempotency_markers, idempotency_fingerprints) = {
                    let guard = engine
                        .inner
                        .idempotency
                        .lock()
                        .map_err(|_| VartaError::internal("idempotency lock poisoned"))?;
                    guard.snapshot(seq)
                };
                let rules = cat_snapshot.list_rules();
                let sequences = cat_snapshot.all_sequences();

                let mut chunk_writer =
                    ChunkedBackupWriter::new(&dest, chunk_size_bytes, cipher.as_ref())?;
                stream_checkpoint_state_json(
                    &mut chunk_writer,
                    seq,
                    seq,
                    &coll_defs,
                    &engine.inner.txn_mgr,
                    &branches,
                    min_retained_seq,
                    &rules,
                    &sequences,
                    &idempotency_markers,
                    &idempotency_fingerprints,
                )?;
                tx.rollback();
                let summary = chunk_writer.finish()?;
                let wal_summary = WalArchiveSummary {
                    frames_copied: 0,
                    first_seq: None,
                    last_seq: None,
                };
                (seq, 0u64, Some(seq), summary, wal_summary, seq, seq)
            };

            let wal_archive_file = (wal_summary.frames_copied > 0)
                .then(|| "wal_archive.log".to_string());

            let mut has_security_catalog = false;
            if let Some(ref src_dir) = engine.inner.data_dir {
                let src_cat = src_dir.join(SECURITY_CATALOG_FILE);
                let src_marker = src_dir.join(SECURITY_CATALOG_INIT_MARKER);
                let src_cat_present = path_exists_or_symlink(&src_cat);
                let src_marker_present = path_exists_or_symlink(&src_marker);
                if src_cat_present || src_marker_present {
                    if !src_cat_present {
                        return Err(VartaError::corruption(
                            "security catalog missing after initialization; refusing incomplete backup",
                        ));
                    }
                    let Some(ref bk) = backup_key else {
                        return Err(VartaError::forbidden(
                            "backup encryption key is required to back up initialized security catalog",
                        ));
                    };
                    let _write_guard = engine
                        .inner
                        .security_catalog_write_lock
                        .lock()
                        .map_err(|_| VartaError::internal("security_catalog_write_lock poisoned"))?;
                    let gen = engine
                        .inner
                        .security_catalog_gen
                        .load(std::sync::atomic::Ordering::SeqCst);
                    let ver = engine
                        .inner
                        .security_catalog_version
                        .load(std::sync::atomic::Ordering::SeqCst);
                    let extended = engine.snapshot_security_extended_locked()?;
                    if ver >= SECURITY_CATALOG_V2_FORMAT_VERSION || extended.has_any_state() {
                        engine.inner.security.save_encrypted_catalog_v2(
                            &dest.join(SECURITY_CATALOG_FILE),
                            bk,
                            gen.max(1),
                            &extended,
                        )?;
                        atomic_write_and_replace(
                            &dest.join("security_catalog.init.tmp"),
                            &dest.join(SECURITY_CATALOG_INIT_MARKER),
                            SECURITY_CATALOG_V2_MARKER_BYTES,
                        )?;
                    } else {
                        engine.inner.security.save_encrypted_catalog(
                            &dest.join(SECURITY_CATALOG_FILE),
                            bk,
                            gen,
                        )?;
                        atomic_write_and_replace(
                            &dest.join("security_catalog.init.tmp"),
                            &dest.join(SECURITY_CATALOG_INIT_MARKER),
                            SECURITY_CATALOG_V1_MARKER_BYTES,
                        )?;
                    }
                    has_security_catalog = true;
                }
            }

            let manifest = BackupManifestV2 {
                format_version: BACKUP_FORMAT_CHUNKED_V2,
                encrypted: cipher.is_some(),
                checkpoint_seq: manifest_ckpt_seq,
                chunk_size_bytes,
                total_payload_bytes: summary.total_payload_bytes,
                chunk_chain_sha256: summary.chunk_chain_sha256,
                chunks: summary.chunks,
                wal_archive_file,
                has_security_catalog,
                wal_archive_first_seq: wal_summary.first_seq,
                wal_archive_last_seq: wal_summary.last_seq,
                checkpoint_generation: Some(manifest_ckpt_gen),
                checkpoint_commit_seq: manifest_ckpt_commit_seq,
            };
            write_backup_manifest_v2(&dest, &manifest, cipher.as_ref())?;

            Ok(BackupOutcome {
                commit_seq: outcome_commit_seq,
                commit_seq_verified: manifest_ckpt_commit_seq.is_some(),
                wal_seq: outcome_wal_seq,
                checkpoint_commit_seq: manifest_ckpt_commit_seq,
                checkpoint_seq: manifest_ckpt_seq,
                frames_copied: wal_summary.frames_copied,
            })
        })
        .await
        .map_err(|e| VartaError::internal(format!("backup task panicked: {e}")))?;

        let outcome = if res.is_ok() { "ok" } else { "error" };
        self.engine.inner.security.audit(
            &principal.username,
            "backup",
            None,
            "allow",
            &req_id,
            outcome,
        );
        res
    }

    /// Returns the opaque non-secret handle identifying this session's bearer token.
    pub fn token_handle(&self) -> Result<u64> {
        self.engine.inner.security.token_handle(&self.token)
    }

    /// Logs out and revokes the session's bearer token.
    pub fn logout(&self) -> Result<()> {
        let req_id = Uuid::new_v4().to_string();
        self.engine
            .inner
            .security
            .revoke_token(&self.token, &req_id)
    }
}

/// Explicit session-bound embedded transaction.
#[derive(Debug)]
pub struct SessionTransaction {
    engine: Engine,
    principal: Principal,
    token: AuthToken,
    txn: Option<Transaction>,
}

impl SessionTransaction {
    /// Executes a VartaQL statement within this transaction.
    pub async fn query(&mut self, vql: &str, params: Params) -> Result<QueryOutput> {
        self.query_with_language(vql, params, QueryLanguage::VartaQl)
            .await
    }

    /// Executes a statement in the specified [`QueryLanguage`] (`VartaQl` or `Sql`) within this transaction.
    pub async fn query_with_language(
        &mut self,
        input: &str,
        params: Params,
        language: QueryLanguage,
    ) -> Result<QueryOutput> {
        self.query_with_language_version(input, params, language, None)
            .await
    }

    /// Executes a statement with explicit negotiated `language_version` within this transaction.
    pub async fn query_with_language_version(
        &mut self,
        input: &str,
        params: Params,
        language: QueryLanguage,
        language_version: Option<&str>,
    ) -> Result<QueryOutput> {
        let principal = self.engine.inner.security.validate_token(&self.token)?;
        let ir = parse_to_ir_versioned(
            input,
            language,
            language_version,
            &self.engine.inner.config.vql_limits,
        )?;
        match &ir {
            IrStatement::Savepoint(name) => {
                let tx = self
                    .txn
                    .as_mut()
                    .ok_or_else(|| VartaError::invalid_query("transaction already finished"))?;
                tx.savepoint(name)?;
                return Ok(QueryOutput::Mutated { affected: 0 });
            }
            IrStatement::ReleaseSavepoint(name) => {
                let tx = self
                    .txn
                    .as_mut()
                    .ok_or_else(|| VartaError::invalid_query("transaction already finished"))?;
                tx.release_savepoint(name)?;
                return Ok(QueryOutput::Mutated { affected: 0 });
            }
            IrStatement::RollbackToSavepoint(name) => {
                let tx = self
                    .txn
                    .as_mut()
                    .ok_or_else(|| VartaError::invalid_query("transaction already finished"))?;
                tx.rollback_to_savepoint(name)?;
                return Ok(QueryOutput::Mutated { affected: 0 });
            }
            _ => {}
        }
        if matches!(
            ir,
            IrStatement::CreateCollection { .. }
                | IrStatement::DropCollection { .. }
                | IrStatement::CreateTable { .. }
                | IrStatement::CreateIndex { .. }
                | IrStatement::CreateBranch { .. }
                | IrStatement::DropBranch { .. }
                | IrStatement::ListBranches
                | IrStatement::CreateRule { .. }
                | IrStatement::DropRule { .. }
                | IrStatement::CreateSequence { .. }
                | IrStatement::DropSequence { .. }
                | IrStatement::SequenceExpr { .. }
                | IrStatement::ListRules
                | IrStatement::TransactionBlock(_)
                | IrStatement::Begin
                | IrStatement::Commit
                | IrStatement::Rollback
        ) {
            return Err(VartaError::invalid_query(
                "DDL, transaction blocks, and transaction control cannot run inside an active SessionTransaction",
            ));
        }

        if extract_ir_as_of(&ir).is_some() {
            return Err(VartaError::invalid_query(
                "AS OF SYSTEM TIME cannot run inside an active SessionTransaction",
            ));
        }
        self.engine.ensure_direct_mutation_allowed(&ir)?;
        let req_id = Uuid::new_v4().to_string();
        let (_tenant_guard, primary_coll) = self
            .engine
            .authorize_ir_and_acquire_tenant(&principal, &ir, &req_id)?;
        let auth = RbacAuthorizer {
            principal: &principal,
        };
        let mut plan = {
            let cat = self
                .engine
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            plan_ir_statement(&ir, &cat, &params, &self.engine.inner.config.limits, &auth)?
        };
        self.engine
            .attach_and_validate_check_constraints(&mut plan)?;
        let tx = self
            .txn
            .as_mut()
            .ok_or_else(|| VartaError::invalid_query("transaction already finished"))?;
        let out = if info_schema::plan_uses_info_schema(&plan) {
            let info_map = info_schema::build_info_schema_map(&self.engine, &self.principal)?;
            let (o, _) = execute_in_txn_with_info_schema(
                tx,
                &plan,
                &self.engine.inner.config.exec_limits,
                &CancelToken::new(),
                &info_map,
            )?;
            o
        } else {
            execute_in_txn(
                tx,
                &plan,
                &self.engine.inner.config.exec_limits,
                &CancelToken::new(),
            )?
        };
        self.engine
            .apply_row_field_policy_to_output(&self.principal, primary_coll.as_deref(), out)
    }

    /// Commits the transaction.
    pub async fn commit(mut self) -> Result<CommitSeq> {
        let principal = self.engine.inner.security.validate_token(&self.token)?;
        let mut tx = self
            .txn
            .take()
            .ok_or_else(|| VartaError::invalid_query("transaction already finished"))?;
        let bg_guard = self.engine.try_enter_bg_op()?;
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine,
                _bg: bg_guard,
            };
            let engine = &holder.engine;
            let _gate = engine.checkpoint_write_read_guard()?;
            engine.enforce_rules_before_commit(&principal, &mut tx)?;
            tx.commit()
        })
        .await
        .map_err(|e| VartaError::internal(format!("commit worker panicked: {e}")))?
    }

    /// Rolls back the transaction.
    pub fn rollback(mut self) {
        if let Some(tx) = self.txn.take() {
            tx.rollback();
        }
    }
}

/// Verifies an encrypted/checksummed backup in `backup_dir` and restores it into a fresh `target_dir`.
/// Never overwrites an existing live database directory.
///
/// Returns the verified logical DML [`CommitSeq`] when available; for legacy backups lacking
/// `checkpoint_commit_seq` metadata (and with no DML delta frames), preserves readability by
/// returning the checkpoint sequence. Callers that must distinguish verified logical commit
/// metadata from legacy physical sequences should use [`restore_backup_outcome`] (`R-12`).
pub fn restore_backup(
    backup_dir: impl AsRef<Path>,
    target_dir: impl AsRef<Path>,
    backup_key: Option<&EncryptionKey>,
    target_key: Option<&EncryptionKey>,
    allow_unencrypted: bool,
) -> Result<CommitSeq> {
    let outcome = restore_backup_outcome(
        backup_dir,
        target_dir,
        backup_key,
        target_key,
        allow_unencrypted,
    )?;
    Ok(outcome.commit_seq.or(outcome.wal_seq).unwrap_or(0))
}

/// Verifies an encrypted/checksummed backup in `backup_dir`, restores it into a fresh
/// `target_dir`, and returns domain-separated [`RestoreOutcome`] metadata (`R-12`, `ADR-0040`).
///
/// For legacy backups lacking `checkpoint_commit_seq` metadata (and with no DML delta frames),
/// returns `commit_seq: None`, `commit_seq_verified: false`, and `wal_seq: Some(...)` instead of
/// misrepresenting a physical WAL sequence as a verified logical `CommitSeq`.
pub fn restore_backup_outcome(
    backup_dir: impl AsRef<Path>,
    target_dir: impl AsRef<Path>,
    backup_key: Option<&EncryptionKey>,
    target_key: Option<&EncryptionKey>,
    allow_unencrypted: bool,
) -> Result<RestoreOutcome> {
    restore_pitr_inner_outcome(
        backup_dir.as_ref(),
        target_dir.as_ref(),
        backup_key,
        target_key,
        None,
        allow_unencrypted,
    )
}

fn validate_wal_archive_name(name: &str) -> Result<&str> {
    if name.is_empty() || name.contains('\0') || name.contains('/') || name.contains('\\') {
        return Err(VartaError::corruption(format!(
            "invalid WAL archive filename '{name}' in backup manifest"
        )));
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(name),
        _ => Err(VartaError::corruption(format!(
            "invalid WAL archive filename '{name}' in backup manifest"
        ))),
    }
}

struct RestoreStagingGuard {
    target_dir: PathBuf,
    created_dir: bool,
    committed: bool,
}

impl RestoreStagingGuard {
    fn new(target_dir: PathBuf, created_dir: bool) -> Self {
        Self {
            target_dir,
            created_dir,
            committed: false,
        }
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for RestoreStagingGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if self.created_dir {
            let _ = fs::remove_dir_all(&self.target_dir);
        } else if let Ok(entries) = fs::read_dir(&self.target_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let _ = fs::remove_dir_all(&p);
                } else {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }
}

/// Explicit target coordinate for Point-in-Time Recovery (`W71-PITR-SEQ-DRIFT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PitrTarget {
    /// 1-based physical WAL frame sequence (`EngineMetrics::latest_wal_seq`).
    WalSeq(u64),
    /// Logical DML transaction commit sequence (`EngineMetrics::latest_commit_seq`).
    CommitSeq(CommitSeq),
}

/// Restores an encrypted backup to a logical DML transaction commit sequence
/// (`EngineMetrics::latest_commit_seq`), eliminating the `wal_seq` vs `CommitSeq`
/// ambiguity (`W71-PITR-SEQ-DRIFT`, `ADR-0040`).
///
/// Fails closed if:
/// - `target_commit_seq == 0` (`ErrorCode::InvalidQuery`),
/// - `target_commit_seq` precedes a post-checkpoint backup's `checkpoint_commit_seq`
///   floor (`ErrorCode::NotFound`), or
/// - any DML frame in `wal_archive.log` lacks `commit_seq` metadata (legacy pre-RC8 WAL
///   format) — use [`restore_pitr_to_wal_seq`] explicitly in that case.
pub fn restore_pitr_to_commit_seq(
    backup_dir: impl AsRef<Path>,
    target_dir: impl AsRef<Path>,
    backup_key: Option<&EncryptionKey>,
    target_key: Option<&EncryptionKey>,
    target_commit_seq: CommitSeq,
    allow_unencrypted: bool,
) -> Result<CommitSeq> {
    if target_commit_seq == 0 {
        return Err(VartaError::invalid_query(
            "target_commit_seq must be >= 1 (0 is not a valid commit target)",
        ));
    }
    restore_pitr_inner(
        backup_dir.as_ref(),
        target_dir.as_ref(),
        backup_key,
        target_key,
        Some(PitrTarget::CommitSeq(target_commit_seq)),
        allow_unencrypted,
    )
}

/// Restores an encrypted backup to an explicit 1-based WAL frame sequence
/// (`EngineMetrics::latest_wal_seq`).
pub fn restore_pitr_to_wal_seq(
    backup_dir: impl AsRef<Path>,
    target_dir: impl AsRef<Path>,
    backup_key: Option<&EncryptionKey>,
    target_key: Option<&EncryptionKey>,
    target_wal_seq: u64,
    allow_unencrypted: bool,
) -> Result<u64> {
    restore_pitr_inner(
        backup_dir.as_ref(),
        target_dir.as_ref(),
        backup_key,
        target_key,
        Some(PitrTarget::WalSeq(target_wal_seq)),
        allow_unencrypted,
    )
}

/// Restores an encrypted backup with optional Point-in-Time Recovery (`target_seq`) (`M11-02`,
/// `ADR-0036`).
///
/// **Warning (`W71-PITR-SEQ-DRIFT`):** `target_seq` is interpreted as a 1-based **WAL frame
/// sequence** (`EngineMetrics::latest_wal_seq`), NOT a DML `CommitSeq`. When `target_seq` is
/// `None`, returns the logical DML `CommitSeq` (falling back to checkpoint sequence only for
/// legacy backups lacking `checkpoint_commit_seq` metadata; `R-12`); when `Some(wal_seq)` is
/// provided, returns the restored physical `wal_seq`. Prefer
/// [`restore_pitr_to_commit_seq`] when targeting `EngineMetrics::latest_commit_seq` or
/// `commit_managed_idempotent` return values, or [`restore_pitr_to_wal_seq`] when targeting
/// explicit WAL frame numbers.
///
/// Security-preserving fail-closed contract:
/// - Restores and AEAD-validates the backup's **backup-time** `security_catalog.vdb` snapshot
///   (and writes `security_catalog.initialized`) **before** publishing `manifest.vdb` on both
///   full restores (`target_seq = None`) and targeted WAL PITR (`target_seq = Some(seq)`), so
///   backup-time disabled accounts, revoked grants, rotated passwords, and owner bootstrap
///   fencing are always preserved (never silently dropped or downgraded to an empty security
///   state). Security changes made **after** the backup was taken are not in the snapshot and
///   must be re-applied and verified by operators after restore.
/// - Fails closed before creating `target_dir` if the manifest declares
///   `has_security_catalog` without `security_catalog.vdb`, if
///   `security_catalog.initialized` exists without `security_catalog.vdb`, if a v2 backup
///   contains an undeclared `security_catalog.vdb`, or if the catalog is corrupt/wrong-key.
/// - For targeted PITR (`target_seq = Some(wal_seq)`), requires either a contiguous WAL archive
///   covering `1..=wal_seq` (rejecting gaps, duplicates, missing segments, torn trailing frames,
///   and unreachable targets), or `wal_archive_file == None` with `wal_seq == ckpt_seq`.
/// - Emits canonical v1 `manifest.vdb` (`checkpoint_file: None`, `checkpoint_chunked: false`,
///   `checkpoint_generation: 0`) for WAL-only PITR and v2 chunked `manifest.vdb` for
///   checkpoint restores. Cleans up staged files on failure so no partial directory remains.
pub fn restore_pitr(
    backup_dir: impl AsRef<Path>,
    target_dir: impl AsRef<Path>,
    backup_key: Option<&EncryptionKey>,
    target_key: Option<&EncryptionKey>,
    target_seq: Option<u64>,
    allow_unencrypted: bool,
) -> Result<u64> {
    restore_pitr_inner(
        backup_dir.as_ref(),
        target_dir.as_ref(),
        backup_key,
        target_key,
        target_seq.map(PitrTarget::WalSeq),
        allow_unencrypted,
    )
}

fn restore_pitr_inner(
    backup_dir: &Path,
    target_dir: &Path,
    backup_key: Option<&EncryptionKey>,
    target_key: Option<&EncryptionKey>,
    target_seq: Option<PitrTarget>,
    allow_unencrypted: bool,
) -> Result<u64> {
    let outcome = restore_pitr_inner_outcome(
        backup_dir,
        target_dir,
        backup_key,
        target_key,
        target_seq,
        allow_unencrypted,
    )?;
    match target_seq {
        Some(PitrTarget::WalSeq(_)) => Ok(outcome.wal_seq.or(outcome.commit_seq).unwrap_or(0)),
        Some(PitrTarget::CommitSeq(_)) | None => {
            Ok(outcome.commit_seq.or(outcome.wal_seq).unwrap_or(0))
        }
    }
}

fn restore_pitr_inner_outcome(
    backup_dir: &Path,
    target_dir: &Path,
    backup_key: Option<&EncryptionKey>,
    target_key: Option<&EncryptionKey>,
    target_seq: Option<PitrTarget>,
    allow_unencrypted: bool,
) -> Result<RestoreOutcome> {
    validate_safe_path(backup_dir)?;
    validate_safe_path(target_dir)?;

    if target_dir.join("manifest.vdb").exists()
        || target_dir.join("wal.log").exists()
        || (target_dir.exists()
            && fs::read_dir(target_dir)
                .map_err(|e| {
                    VartaError::storage_error(format!(
                        "failed inspecting restore target directory '{}': {e}",
                        target_dir.display()
                    ))
                })?
                .next()
                .is_some())
    {
        return Err(VartaError::already_exists(format!(
            "target directory '{}' is non-empty or already contains a database; restore refuses to overwrite existing files",
            target_dir.display()
        )));
    }

    if matches!(target_seq, Some(PitrTarget::CommitSeq(0))) {
        return Err(VartaError::invalid_query(
            "target_commit_seq must be >= 1 (0 is not a valid commit target)",
        ));
    }

    let backup_cipher = match (backup_key, allow_unencrypted) {
        (Some(k), _) => Some(AeadCipher::new(k)),
        (None, true) => None,
        (None, false) => {
            return Err(VartaError::forbidden(
                "backup key is required to verify and restore encrypted backup",
            ));
        }
    };
    let target_cipher = match (target_key, allow_unencrypted) {
        (Some(k), _) => Some(AeadCipher::new(k)),
        (None, true) => None,
        (None, false) => {
            return Err(VartaError::forbidden(
                "target encryption key is required for restored database",
            ));
        }
    };

    enum RecoveryCkptSource {
        Legacy(varta_storage::CheckpointState),
        StreamedV2(BackupManifestV2),
    }

    struct BackupHeader {
        ckpt_seq: u64,
        ckpt_source: RecoveryCkptSource,
        wal_archive_declared: Option<String>,
        manifest_has_sec_cat: bool,
        is_v2_manifest: bool,
        wal_expected_floor: Option<u64>,
        wal_expected_last: Option<u64>,
        post_ckpt_delta: bool,
        ckpt_commit_seq: Option<u64>,
        ckpt_generation: Option<u64>,
    }

    let max_frame = 64 * 1024 * 1024;
    let live_max_frame = DiskConfig::default().max_frame_bytes;
    let manifest_path = backup_dir.join("manifest.vdb");
    let manifest_ver = peek_manifest_version(&manifest_path)?;
    let hdr = match manifest_ver {
        FORMAT_VERSION => {
            let m_file = fs::File::open(&manifest_path)
                .map_err(|e| VartaError::not_found(format!("backup manifest not found: {e}")))?;
            let mut m_reader = BufReader::new(m_file);
            let manifest: Manifest = match decode_frame(
                &mut m_reader,
                MAGIC_MANIFEST,
                max_frame,
                backup_cipher.as_ref(),
            )? {
                FrameRead::Ok { payload, .. } => serde_json::from_slice(&payload)
                    .map_err(|e| VartaError::corruption(format!("corrupt backup manifest: {e}")))?,
                FrameRead::Eof | FrameRead::TornTrailingWrite => {
                    return Err(VartaError::corruption("backup manifest is truncated"));
                }
            };
            let ckpt_name = validate_wal_archive_name(
                manifest.checkpoint_file.as_deref().unwrap_or("backup.vdb"),
            )?;
            let ckpt_path = backup_dir.join(ckpt_name);
            if fs::symlink_metadata(&ckpt_path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                return Err(VartaError::corruption(format!(
                    "backup payload '{ckpt_name}' must not be a symlink"
                )));
            }
            let b_file = fs::File::open(&ckpt_path).map_err(|e| {
                VartaError::corruption(format!("backup payload '{ckpt_name}' missing: {e}"))
            })?;
            let mut b_reader = BufReader::new(b_file);
            let st: varta_storage::CheckpointState = match decode_frame(
                &mut b_reader,
                MAGIC_CHECKPOINT,
                max_frame,
                backup_cipher.as_ref(),
            )? {
                FrameRead::Ok { seq, payload } => {
                    let st: varta_storage::CheckpointState = serde_json::from_slice(&payload)
                        .map_err(|e| {
                            VartaError::corruption(format!("corrupt backup state: {e}"))
                        })?;
                    if seq != manifest.checkpoint_seq || st.seq != manifest.checkpoint_seq {
                        return Err(VartaError::corruption("backup sequence mismatch"));
                    }
                    st
                }
                FrameRead::Eof | FrameRead::TornTrailingWrite => {
                    return Err(VartaError::corruption("backup checkpoint is truncated"));
                }
            };
            BackupHeader {
                ckpt_seq: manifest.checkpoint_seq,
                ckpt_source: RecoveryCkptSource::Legacy(st),
                wal_archive_declared: None,
                manifest_has_sec_cat: false,
                is_v2_manifest: false,
                wal_expected_floor: None,
                wal_expected_last: None,
                post_ckpt_delta: false,
                ckpt_commit_seq: None,
                ckpt_generation: None,
            }
        }
        BACKUP_FORMAT_CHUNKED_V2 => {
            let manifest = read_backup_manifest_v2(backup_dir, backup_cipher.as_ref())?;
            if let Some(ref name) = manifest.wal_archive_file {
                let _ = validate_wal_archive_name(name)?;
            }
            let seq = manifest.checkpoint_seq;
            let wal_file = manifest.wal_archive_file.clone();
            let has_sec = manifest.has_security_catalog;
            let wal_last = manifest.wal_archive_last_seq;
            let ckpt_cs = manifest.checkpoint_commit_seq;
            let ckpt_gen = manifest.checkpoint_generation;
            // Enforce trusted checkpoint-floor metadata bound inside AEAD-authenticated
            // `BackupManifestV2`; never infer the floor from the first WAL frame (`ADR-0040`).
            let (wal_expected_floor, post_ckpt_delta) = match (
                &wal_file,
                manifest.wal_archive_first_seq,
                manifest.wal_archive_last_seq,
            ) {
                (None, Some(_), _) | (None, _, Some(_)) => {
                    return Err(VartaError::corruption(
                        "backup v2 manifest specifies WAL archive bounds without wal_archive_file",
                    ));
                }
                (None, None, None) => (None, false),
                (Some(_), None, last_opt) => {
                    if let Some(last) = last_opt {
                        if last < 1 {
                            return Err(VartaError::corruption(
                                "backup v2 manifest wal_archive_last_seq must be >= 1",
                            ));
                        }
                    }
                    // Pre-ADR-0040 legacy v2 backup: strictly require WAL sequence floor 1.
                    (Some(1u64), false)
                }
                (Some(_), Some(0), _) => {
                    return Err(VartaError::corruption(
                        "backup v2 manifest wal_archive_first_seq must be >= 1",
                    ));
                }
                (Some(_), Some(1), last_opt) => {
                    if let Some(last) = last_opt {
                        if last < 1 {
                            return Err(VartaError::corruption(
                                "backup v2 manifest wal_archive_last_seq must be >= wal_archive_first_seq",
                            ));
                        }
                    }
                    (Some(1u64), false)
                }
                (Some(_), Some(first), last_opt) => {
                    if seq == 0 {
                        return Err(VartaError::corruption(
                            "backup v2 manifest claims post-checkpoint WAL floor > 1 with checkpoint_seq == 0",
                        ));
                    }
                    let expected = seq.checked_add(1).ok_or_else(|| {
                        VartaError::corruption("backup v2 manifest checkpoint_seq overflow")
                    })?;
                    if first != expected {
                        return Err(VartaError::corruption(format!(
                            "backup v2 manifest wal_archive_first_seq ({first}) does not match checkpoint_seq + 1 ({expected})"
                        )));
                    }
                    if let Some(last) = last_opt {
                        if last < first {
                            return Err(VartaError::corruption(format!(
                                "backup v2 manifest wal_archive_last_seq ({last}) < wal_archive_first_seq ({first})"
                            )));
                        }
                    }
                    (Some(expected), true)
                }
            };
            BackupHeader {
                ckpt_seq: seq,
                ckpt_source: RecoveryCkptSource::StreamedV2(manifest),
                wal_archive_declared: wal_file,
                manifest_has_sec_cat: has_sec,
                is_v2_manifest: true,
                wal_expected_floor,
                wal_expected_last: wal_last,
                post_ckpt_delta,
                ckpt_commit_seq: ckpt_cs,
                ckpt_generation: ckpt_gen,
            }
        }
        other => {
            return Err(VartaError::unsupported(format!(
                "unsupported backup manifest version {other}"
            )));
        }
    };

    let wal_archive: Option<PathBuf> = match hdr.wal_archive_declared {
        Some(ref name) => {
            let path = backup_dir.join(name);
            if fs::symlink_metadata(&path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                return Err(VartaError::corruption(format!(
                    "backup WAL archive '{name}' must not be a symlink"
                )));
            }
            if !path.exists() {
                return Err(VartaError::corruption(format!(
                    "backup manifest declares WAL archive '{name}', but file is missing"
                )));
            }
            Some(path)
        }
        None if !hdr.is_v2_manifest => {
            let legacy_wal = backup_dir.join("wal_archive.log");
            if fs::symlink_metadata(&legacy_wal)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                return Err(VartaError::corruption(
                    "legacy backup WAL archive 'wal_archive.log' must not be a symlink",
                ));
            }
            legacy_wal.exists().then_some(legacy_wal)
        }
        None => None,
    };

    // Validate and load security metadata BEFORE creating target_dir or writing any file.
    let backup_sec_cat = backup_dir.join(SECURITY_CATALOG_FILE);
    let backup_sec_marker = backup_dir.join(SECURITY_CATALOG_INIT_MARKER);
    let bak_cat_present = path_exists_or_symlink(&backup_sec_cat);
    let bak_marker_present = path_exists_or_symlink(&backup_sec_marker);
    if hdr.manifest_has_sec_cat && !bak_cat_present {
        return Err(VartaError::corruption(
            "backup manifest declares security catalog, but security_catalog.vdb is missing",
        ));
    }
    if bak_marker_present && !bak_cat_present {
        return Err(VartaError::corruption(
            "security catalog initialization marker present without security_catalog.vdb",
        ));
    }
    if hdr.is_v2_manifest && !hdr.manifest_has_sec_cat && bak_cat_present {
        return Err(VartaError::corruption(
            "unexpected undeclared security_catalog.vdb in v2 backup directory",
        ));
    }
    let restored_sec_cat = if bak_cat_present {
        let (Some(bk), Some(tk)) = (backup_key, target_key) else {
            return Err(VartaError::forbidden(
                "backup and target encryption keys are required to restore encrypted security catalog",
            ));
        };
        let min_required_version = if bak_marker_present {
            read_security_catalog_marker(&backup_sec_marker)?
        } else {
            1
        };
        let loaded = SecurityManager::load_encrypted_catalog_any(
            SecurityConfig::default(),
            &backup_sec_cat,
            bk,
            min_required_version,
        )?;
        Some((loaded, tk))
    } else {
        None
    };

    // Validate pre-floor target constraints and choose recovery mode BEFORE creating target_dir.
    let use_wal_pitr = if hdr.post_ckpt_delta {
        match target_seq {
            Some(PitrTarget::WalSeq(ws)) if ws < hdr.ckpt_seq => {
                return Err(VartaError::not_found(format!(
                    "target WalSeq({ws}) precedes post-checkpoint floor checkpoint_seq={}",
                    hdr.ckpt_seq
                )));
            }
            Some(PitrTarget::CommitSeq(cs)) => {
                let Some(ckpt_cs) = hdr.ckpt_commit_seq else {
                    return Err(VartaError::unsupported(
                        "post-checkpoint backup lacks checkpoint_commit_seq metadata; use restore_pitr_to_wal_seq",
                    ));
                };
                if cs < ckpt_cs {
                    return Err(VartaError::not_found(format!(
                        "target CommitSeq({cs}) precedes post-checkpoint floor checkpoint_commit_seq={ckpt_cs}"
                    )));
                }
            }
            _ => {}
        }
        false
    } else {
        match (target_seq, &wal_archive) {
            (Some(_), Some(_)) => true,
            (Some(target), None) => {
                let ok = match target {
                    PitrTarget::WalSeq(ws) => ws == hdr.ckpt_seq,
                    PitrTarget::CommitSeq(cs) => {
                        let Some(ckpt_cs) = hdr.ckpt_commit_seq else {
                            return Err(VartaError::unsupported(
                                "backup lacks checkpoint_commit_seq metadata; logical CommitSeq target cannot be verified — use restore_pitr_to_wal_seq or restore_backup",
                            ));
                        };
                        cs == ckpt_cs
                    }
                };
                if !ok {
                    return Err(VartaError::not_found(format!(
                        "target {target:?} cannot be reconstructed: backup has no WAL archive covering floor..target (checkpoint_seq={}, checkpoint_commit_seq={:?})",
                        hdr.ckpt_seq, hdr.ckpt_commit_seq
                    )));
                }
                false
            }
            (None, _) => false,
        }
    };

    // Persist backup-time security catalog and marker before WAL/checkpoint files and
    // before manifest.vdb so a crash mid-restore can never expose restored data without
    // its security catalog.
    fn persist_restored_security_catalog(
        target_dir: &Path,
        restored_sec_cat: Option<(LoadedSecurityCatalog, &EncryptionKey)>,
    ) -> Result<()> {
        if let Some((loaded, tk)) = restored_sec_cat {
            if loaded.format_version >= SECURITY_CATALOG_V2_FORMAT_VERSION {
                loaded.manager.save_encrypted_catalog_v2(
                    &target_dir.join(SECURITY_CATALOG_FILE),
                    tk,
                    loaded.generation,
                    &loaded.extended,
                )?;
                atomic_write_and_replace(
                    &target_dir.join("security_catalog.init.tmp"),
                    &target_dir.join(SECURITY_CATALOG_INIT_MARKER),
                    SECURITY_CATALOG_V2_MARKER_BYTES,
                )?;
            } else {
                loaded.manager.save_encrypted_catalog(
                    &target_dir.join(SECURITY_CATALOG_FILE),
                    tk,
                    loaded.generation,
                )?;
                atomic_write_and_replace(
                    &target_dir.join("security_catalog.init.tmp"),
                    &target_dir.join(SECURITY_CATALOG_INIT_MARKER),
                    SECURITY_CATALOG_V1_MARKER_BYTES,
                )?;
            }
        }
        Ok(())
    }

    let restored_sec_floor = restored_sec_cat
        .as_ref()
        .map(|(loaded, _)| (loaded.format_version, loaded.generation));

    // For v2 chunked backups, pre-open reader BEFORE creating target_dir so unexpected extra
    // chunk files fail closed without touching target_dir.
    let v2_manifest_holder: Option<BackupManifestV2> = match hdr.ckpt_source {
        RecoveryCkptSource::StreamedV2(manifest) => Some(manifest),
        RecoveryCkptSource::Legacy(state) => {
            let created_dir = !target_dir.exists();
            fs::create_dir_all(target_dir).map_err(|e| {
                VartaError::storage_error(format!(
                    "failed to create restore directory '{}': {e}",
                    target_dir.display()
                ))
            })?;
            let mut staging_guard = RestoreStagingGuard::new(target_dir.to_path_buf(), created_dir);
            persist_restored_security_catalog(target_dir, restored_sec_cat)?;
            if use_wal_pitr {
                if let (Some(target), Some(wal_path)) = (target_seq, wal_archive.as_ref()) {
                    let last_seq = match target {
                        PitrTarget::WalSeq(ws) => stream_pitr_wal_restore_from_floor(
                            wal_path,
                            &target_dir.join("wal.log"),
                            1,
                            ws,
                            None,
                            backup_cipher.as_ref(),
                            target_cipher.as_ref(),
                            max_frame,
                        )?,
                        PitrTarget::CommitSeq(cs) => {
                            stream_pitr_wal_restore_by_commit_seq_from_floor(
                                wal_path,
                                &target_dir.join("wal.log"),
                                1,
                                0,
                                cs,
                                None,
                                backup_cipher.as_ref(),
                                target_cipher.as_ref(),
                                max_frame,
                            )?
                        }
                    };
                    let target_manifest = Manifest {
                        format_version: FORMAT_VERSION,
                        encrypted: target_cipher.is_some(),
                        checkpoint_seq: 0,
                        checkpoint_file: None,
                        wal_file: "wal.log".to_string(),
                        checkpoint_generation: 0,
                        checkpoint_chunked: false,
                        security_catalog_version: restored_sec_floor.map(|(v, _)| v),
                        security_catalog_generation: restored_sec_floor.map(|(_, g)| g),
                    };
                    let tm_payload = serde_json::to_vec(&target_manifest).map_err(|e| {
                        VartaError::internal(format!("restore manifest error: {e}"))
                    })?;
                    let tm_frame = encode_frame(
                        MAGIC_MANIFEST,
                        0,
                        &tm_payload,
                        live_max_frame,
                        target_cipher.as_ref(),
                    )?;
                    atomic_write_and_replace(
                        &target_dir.join("manifest.tmp"),
                        &target_dir.join("manifest.vdb"),
                        &tm_frame,
                    )?;
                    staging_guard.commit();
                    return Ok(match target {
                        PitrTarget::WalSeq(_) => RestoreOutcome {
                            commit_seq: None,
                            wal_seq: Some(last_seq),
                            commit_seq_verified: false,
                        },
                        PitrTarget::CommitSeq(_) => RestoreOutcome {
                            commit_seq: Some(last_seq),
                            wal_seq: None,
                            commit_seq_verified: true,
                        },
                    });
                }
            }
            let restored_gen = 1u64;
            let (restored_idx_name, _idx) = varta_storage::write_chunked_live_checkpoint(
                target_dir,
                live_max_frame,
                target_cipher.as_ref(),
                &state,
                restored_gen,
                varta_storage::DEFAULT_LIVE_CKPT_CHUNK_BYTES,
            )?;
            let target_manifest = Manifest {
                format_version: FORMAT_VERSION_V2,
                encrypted: target_cipher.is_some(),
                checkpoint_seq: state.seq,
                checkpoint_file: Some(restored_idx_name),
                wal_file: "wal.log".to_string(),
                checkpoint_generation: restored_gen,
                checkpoint_chunked: true,
                security_catalog_version: restored_sec_floor.map(|(v, _)| v),
                security_catalog_generation: restored_sec_floor.map(|(_, g)| g),
            };
            let tm_payload = serde_json::to_vec(&target_manifest)
                .map_err(|e| VartaError::internal(format!("restore manifest error: {e}")))?;
            let tm_frame = encode_frame_with_version(
                MAGIC_MANIFEST,
                FORMAT_VERSION_V2,
                state.seq,
                &tm_payload,
                live_max_frame,
                target_cipher.as_ref(),
            )?;
            atomic_write_and_replace(
                &target_dir.join("manifest.tmp"),
                &target_dir.join("manifest.vdb"),
                &tm_frame,
            )?;
            staging_guard.commit();
            // Legacy v1 checkpoint format carries no `checkpoint_commit_seq` metadata.
            return Ok(RestoreOutcome {
                commit_seq: None,
                wal_seq: Some(state.seq),
                commit_seq_verified: false,
            });
        }
    };
    let manifest_ref = v2_manifest_holder
        .as_ref()
        .ok_or_else(|| VartaError::internal("missing v2 backup manifest"))?;
    let mut chunk_reader =
        ChunkedBackupReader::new(backup_dir, manifest_ref, backup_cipher.as_ref())?;
    if use_wal_pitr {
        // Validate JSON structure, sequence, and chain digest in bounded RAM without
        // materializing CheckpointState or staging unused checkpoint chunks.
        {
            let mut buf_reader = BufReader::with_capacity(64 * 1024, &mut chunk_reader);
            validate_checkpoint_json_seq_streaming(&mut buf_reader, manifest_ref.checkpoint_seq)?;
        }
        chunk_reader.verify_complete()?;
    }

    let created_dir = !target_dir.exists();
    fs::create_dir_all(target_dir).map_err(|e| {
        VartaError::storage_error(format!(
            "failed to create restore directory '{}': {e}",
            target_dir.display()
        ))
    })?;
    let mut staging_guard = RestoreStagingGuard::new(target_dir.to_path_buf(), created_dir);

    persist_restored_security_catalog(target_dir, restored_sec_cat)?;

    if use_wal_pitr {
        if let (Some(target), Some(wal_path)) = (target_seq, wal_archive.as_ref()) {
            let last_seq = match target {
                PitrTarget::WalSeq(ws) => stream_pitr_wal_restore_from_floor(
                    wal_path,
                    &target_dir.join("wal.log"),
                    1,
                    ws,
                    hdr.wal_expected_last,
                    backup_cipher.as_ref(),
                    target_cipher.as_ref(),
                    max_frame,
                )?,
                PitrTarget::CommitSeq(cs) => stream_pitr_wal_restore_by_commit_seq_from_floor(
                    wal_path,
                    &target_dir.join("wal.log"),
                    1,
                    0,
                    cs,
                    hdr.wal_expected_last,
                    backup_cipher.as_ref(),
                    target_cipher.as_ref(),
                    max_frame,
                )?,
            };
            // Canonical WAL-only manifest uses v1 (DiskJournal::open requires v2 manifests to
            // reference a chunked VDLI checkpoint with generation >= 1).
            let target_manifest = Manifest {
                format_version: FORMAT_VERSION,
                encrypted: target_cipher.is_some(),
                checkpoint_seq: 0,
                checkpoint_file: None,
                wal_file: "wal.log".to_string(),
                checkpoint_generation: 0,
                checkpoint_chunked: false,
                security_catalog_version: restored_sec_floor.map(|(v, _)| v),
                security_catalog_generation: restored_sec_floor.map(|(_, g)| g),
            };
            let tm_payload = serde_json::to_vec(&target_manifest)
                .map_err(|e| VartaError::internal(format!("restore manifest error: {e}")))?;
            let tm_frame = encode_frame(
                MAGIC_MANIFEST,
                0,
                &tm_payload,
                live_max_frame,
                target_cipher.as_ref(),
            )?;
            atomic_write_and_replace(
                &target_dir.join("manifest.tmp"),
                &target_dir.join("manifest.vdb"),
                &tm_frame,
            )?;
            staging_guard.commit();
            return Ok(match target {
                PitrTarget::WalSeq(_) => RestoreOutcome {
                    commit_seq: None,
                    wal_seq: Some(last_seq),
                    commit_seq_verified: false,
                },
                PitrTarget::CommitSeq(_) => RestoreOutcome {
                    commit_seq: Some(last_seq),
                    wal_seq: None,
                    commit_seq_verified: true,
                },
            });
        }
    }

    let restored_gen = hdr.ckpt_generation.unwrap_or(1).max(1);
    let (restored_idx_name, _idx) = varta_storage::write_chunked_live_checkpoint_with(
        target_dir,
        hdr.ckpt_seq,
        live_max_frame,
        target_cipher.as_ref(),
        restored_gen,
        varta_storage::DEFAULT_LIVE_CKPT_CHUNK_BYTES,
        |chunk_writer| {
            struct TeeReader<'a, R, W> {
                reader: R,
                writer: &'a mut W,
            }
            impl<R: Read, W: Write> Read for TeeReader<'_, R, W> {
                fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                    let n = self.reader.read(buf)?;
                    if n > 0 {
                        self.writer.write_all(&buf[..n])?;
                    }
                    Ok(n)
                }
            }
            let tee = TeeReader {
                reader: &mut chunk_reader,
                writer: chunk_writer,
            };
            let mut buf_reader = BufReader::with_capacity(64 * 1024, tee);
            validate_checkpoint_json_seq_streaming(&mut buf_reader, manifest_ref.checkpoint_seq)?;
            // Drain any remaining trailing whitespace/EOF bytes into the chunk writer so
            // total_payload_bytes and chain SHA-256 cover the exact backup payload.
            let _ = std::io::copy(&mut buf_reader, &mut std::io::sink()).map_err(|e| {
                VartaError::corruption(format!("corrupt chunked backup trailing bytes: {e}"))
            })?;
            Ok(())
        },
    )?;
    chunk_reader.verify_complete()?;

    let return_outcome = if hdr.post_ckpt_delta {
        let wal_path = wal_archive
            .as_ref()
            .ok_or_else(|| VartaError::corruption("missing post-checkpoint WAL archive"))?;
        let expected_floor = hdr
            .wal_expected_floor
            .ok_or_else(|| VartaError::internal("missing post-checkpoint WAL floor"))?;
        match target_seq {
            None => {
                let (last_ws, last_cs) = stream_pitr_wal_restore_full_from_floor(
                    wal_path,
                    &target_dir.join("wal.log"),
                    expected_floor,
                    hdr.ckpt_commit_seq,
                    hdr.wal_expected_last,
                    backup_cipher.as_ref(),
                    target_cipher.as_ref(),
                    max_frame,
                )?;
                let verified_cs = last_cs.or(hdr.ckpt_commit_seq);
                RestoreOutcome {
                    commit_seq: verified_cs,
                    wal_seq: Some(last_ws),
                    commit_seq_verified: verified_cs.is_some(),
                }
            }
            Some(PitrTarget::WalSeq(ws)) => {
                let restored_ws = stream_pitr_wal_restore_from_floor(
                    wal_path,
                    &target_dir.join("wal.log"),
                    expected_floor,
                    ws,
                    hdr.wal_expected_last,
                    backup_cipher.as_ref(),
                    target_cipher.as_ref(),
                    max_frame,
                )?;
                RestoreOutcome {
                    commit_seq: None,
                    wal_seq: Some(restored_ws),
                    commit_seq_verified: false,
                }
            }
            Some(PitrTarget::CommitSeq(cs)) => {
                let ckpt_cs = hdr.ckpt_commit_seq.ok_or_else(|| {
                    VartaError::unsupported(
                        "post-checkpoint backup lacks checkpoint_commit_seq metadata; use restore_pitr_to_wal_seq",
                    )
                })?;
                let restored_cs = stream_pitr_wal_restore_by_commit_seq_from_floor(
                    wal_path,
                    &target_dir.join("wal.log"),
                    expected_floor,
                    ckpt_cs,
                    cs,
                    hdr.wal_expected_last,
                    backup_cipher.as_ref(),
                    target_cipher.as_ref(),
                    max_frame,
                )?;
                RestoreOutcome {
                    commit_seq: Some(restored_cs),
                    wal_seq: None,
                    commit_seq_verified: true,
                }
            }
        }
    } else {
        match target_seq {
            Some(PitrTarget::CommitSeq(cs)) => RestoreOutcome {
                commit_seq: Some(cs),
                wal_seq: Some(hdr.ckpt_seq),
                commit_seq_verified: hdr.ckpt_commit_seq.is_some(),
            },
            Some(PitrTarget::WalSeq(ws)) => RestoreOutcome {
                commit_seq: hdr.ckpt_commit_seq,
                wal_seq: Some(ws),
                commit_seq_verified: hdr.ckpt_commit_seq.is_some(),
            },
            None => RestoreOutcome {
                commit_seq: hdr.ckpt_commit_seq,
                wal_seq: Some(hdr.ckpt_seq),
                commit_seq_verified: hdr.ckpt_commit_seq.is_some(),
            },
        }
    };

    let target_manifest = Manifest {
        format_version: FORMAT_VERSION_V2,
        encrypted: target_cipher.is_some(),
        checkpoint_seq: hdr.ckpt_seq,
        checkpoint_file: Some(restored_idx_name),
        wal_file: "wal.log".to_string(),
        checkpoint_generation: restored_gen,
        checkpoint_chunked: true,
        security_catalog_version: restored_sec_floor.map(|(v, _)| v),
        security_catalog_generation: restored_sec_floor.map(|(_, g)| g),
    };
    let tm_payload = serde_json::to_vec(&target_manifest)
        .map_err(|e| VartaError::internal(format!("restore manifest error: {e}")))?;
    let tm_frame = encode_frame_with_version(
        MAGIC_MANIFEST,
        FORMAT_VERSION_V2,
        hdr.ckpt_seq,
        &tm_payload,
        live_max_frame,
        target_cipher.as_ref(),
    )?;
    atomic_write_and_replace(
        &target_dir.join("manifest.tmp"),
        &target_dir.join("manifest.vdb"),
        &tm_frame,
    )?;
    staging_guard.commit();

    Ok(return_outcome)
}

/// Non-enumerating public denial diagnostic (`LS06`, `L11`): never names hidden
/// fields, collections, tenants, or row counts. Details go to the restricted audit.
fn opaque_forbidden() -> VartaError {
    VartaError::forbidden("access denied")
}

fn collect_ir_collections(ir: &IrStatement) -> Vec<String> {
    let mut out = Vec::new();
    match ir {
        IrStatement::CreateCollection { collection }
        | IrStatement::DropCollection { collection, .. }
        | IrStatement::CreateTable { collection, .. }
        | IrStatement::CreateIndex { collection, .. }
        | IrStatement::Insert { collection, .. }
        | IrStatement::Get { collection, .. }
        | IrStatement::Update { collection, .. }
        | IrStatement::Delete { collection, .. } => out.push(collection.clone()),
        IrStatement::Merge(m) => {
            out.push(m.target_collection.clone());
            match &m.source {
                varta_ir::MergeSource::Table { collection, .. } => out.push(collection.clone()),
                varta_ir::MergeSource::Subquery { query, .. } => {
                    collect_query_collections(query, &mut out);
                }
            }
        }
        IrStatement::Ensure {
            target: EnsureTarget::Get { collection, .. },
            ..
        } => out.push(collection.clone()),
        IrStatement::Ensure {
            target: EnsureTarget::ImplicitCurrent,
            ..
        } => {}
        IrStatement::TransactionBlock(stmts) => {
            for s in stmts {
                out.extend(collect_ir_collections(s));
            }
        }
        IrStatement::Query(q) => collect_query_collections(q, &mut out),
        IrStatement::Explain(inner) => return collect_ir_collections(inner),
        IrStatement::Begin
        | IrStatement::Commit
        | IrStatement::Rollback
        | IrStatement::Savepoint(_)
        | IrStatement::ReleaseSavepoint(_)
        | IrStatement::RollbackToSavepoint(_)
        | IrStatement::CreateBranch { .. }
        | IrStatement::DropBranch { .. }
        | IrStatement::ListBranches
        | IrStatement::CreateRule { .. }
        | IrStatement::DropRule { .. }
        | IrStatement::CreateSequence { .. }
        | IrStatement::DropSequence { .. }
        | IrStatement::SequenceExpr { .. }
        | IrStatement::ListRules => {}
    }
    out
}

fn collect_query_collections(q: &IrQuery, out: &mut Vec<String>) {
    let mut visible_ctes = std::collections::BTreeSet::new();
    collect_query_collections_with_ctes(q, &mut visible_ctes, out);
}

fn collect_query_collections_with_ctes(
    q: &IrQuery,
    visible_ctes: &mut std::collections::BTreeSet<String>,
    out: &mut Vec<String>,
) {
    let mut local_ctes = visible_ctes.clone();
    for (name, cte_q) in &q.ctes {
        collect_query_collections_with_ctes(cte_q, &mut local_ctes, out);
        local_ctes.insert(name.clone());
    }
    if let Some(ref derived_q) = q.derived_from {
        collect_query_collections_with_ctes(derived_q, &mut local_ctes, out);
    } else if !local_ctes.contains(&q.collection) {
        out.push(q.collection.clone());
    }
    for sub in &q.subqueries {
        collect_query_collections_with_ctes(sub, &mut local_ctes, out);
    }
    for stage in &q.stages {
        match stage {
            IrStage::Join(spec) => {
                if !local_ctes.contains(&spec.right_collection) {
                    out.push(spec.right_collection.clone());
                }
            }
            IrStage::Union(other) | IrStage::SetOp { right: other, .. } => {
                collect_query_collections_with_ctes(other, &mut local_ctes, out);
            }
            _ => {}
        }
    }
}

fn extract_ir_as_of(ir: &IrStatement) -> Option<varta_ir::AsOfSpec> {
    match ir {
        IrStatement::Query(q) => q.stages.iter().find_map(|s| match s {
            IrStage::AsOf(spec) => Some(*spec),
            _ => None,
        }),
        _ => None,
    }
}

fn collect_ir_predicate_fields(ir: &IrStatement) -> Vec<String> {
    let mut out = Vec::new();
    match ir {
        IrStatement::Query(q) => collect_query_predicate_fields(q, &mut out),
        IrStatement::Update { filter, sort, .. } | IrStatement::Delete { filter, sort, .. } => {
            if let Some(f) = filter {
                collect_expr_fields(f, &mut out);
            }
            for k in sort {
                out.push(k.field.clone());
            }
        }
        IrStatement::Ensure { predicate, .. } => collect_expr_fields(predicate, &mut out),
        IrStatement::Merge(m) => {
            collect_expr_fields(&m.on_condition, &mut out);
            if let varta_ir::MergeSource::Subquery { query, .. } = &m.source {
                collect_query_predicate_fields(query, &mut out);
            }
            for cl in &m.when_clauses {
                match cl {
                    varta_ir::MergeWhenClause::Matched { condition, action } => {
                        if let Some(c) = condition {
                            collect_expr_fields(c, &mut out);
                        }
                        if let varta_ir::MergeMatchedAction::Update { assignments } = action {
                            for (_, vexpr) in assignments {
                                collect_value_expr_fields(vexpr, &mut out);
                            }
                        }
                    }
                    varta_ir::MergeWhenClause::NotMatched { condition, action } => {
                        if let Some(c) = condition {
                            collect_expr_fields(c, &mut out);
                        }
                        let varta_ir::MergeNotMatchedAction::Insert { values, .. } = action;
                        for vexpr in values {
                            collect_value_expr_fields(vexpr, &mut out);
                        }
                    }
                }
            }
            for f in &mut out {
                if let Some((prefix, rest)) = f.split_once('.') {
                    if m.target_alias.as_deref() == Some(prefix)
                        || prefix == m.target_collection
                        || matches!(&m.source, varta_ir::MergeSource::Table { collection, alias } if collection == prefix || alias.as_deref() == Some(prefix))
                        || matches!(&m.source, varta_ir::MergeSource::Subquery { alias: Some(a), .. } if a == prefix)
                    {
                        *f = rest.to_string();
                    }
                }
            }
        }
        IrStatement::TransactionBlock(stmts) => {
            for s in stmts {
                out.extend(collect_ir_predicate_fields(s));
            }
        }
        IrStatement::Explain(inner) => return collect_ir_predicate_fields(inner),
        _ => {}
    }
    out
}

fn collect_query_predicate_fields(q: &IrQuery, out: &mut Vec<String>) {
    if let Some(ref derived_q) = q.derived_from {
        collect_query_predicate_fields(derived_q, out);
    }
    for (_, cte_q) in &q.ctes {
        collect_query_predicate_fields(cte_q, out);
    }
    for sub_q in &q.subqueries {
        collect_query_predicate_fields(sub_q, out);
    }
    for stage in &q.stages {
        match stage {
            IrStage::Filter(expr) => collect_expr_fields(expr, out),
            IrStage::Join(spec) => {
                out.push(spec.left_field.clone());
                out.push(spec.right_field.clone());
            }
            IrStage::GroupBy(fields) => out.extend(fields.iter().cloned()),
            IrStage::Aggregate(specs) => {
                for s in specs {
                    if let Some(ref f) = s.field {
                        out.push(f.clone());
                    }
                }
            }
            IrStage::Sort(keys) => {
                for k in keys {
                    out.push(k.field.clone());
                }
            }
            IrStage::Union(other) | IrStage::SetOp { right: other, .. } => {
                collect_query_predicate_fields(other, out);
            }
            IrStage::Project(items) => {
                for item in items {
                    if let Some(ref expr) = item.expr {
                        collect_value_expr_fields(expr, out);
                    } else if item.output_name != item.path {
                        // Renamed/nested projections would bypass output masking keyed on the
                        // source field name, so they are authorized like predicates (VQL11).
                        out.push(item.path.clone());
                    }
                }
            }
            IrStage::Distinct | IrStage::Offset(_) | IrStage::Limit(_) | IrStage::AsOf(_) => {}
        }
    }
}

fn collect_value_expr_fields(val: &varta_vql::ValueExpr, out: &mut Vec<String>) {
    match val {
        varta_vql::ValueExpr::Literal(_) | varta_vql::ValueExpr::Param(_) => {}
        varta_vql::ValueExpr::Field(field) => out.push(field.clone()),
        varta_vql::ValueExpr::Array(items) | varta_vql::ValueExpr::Call { args: items, .. } => {
            for it in items {
                collect_value_expr_fields(it, out);
            }
        }
        varta_vql::ValueExpr::Object(map) => {
            for v in map.values() {
                collect_value_expr_fields(v, out);
            }
        }
        varta_vql::ValueExpr::UnaryNeg(inner) | varta_vql::ValueExpr::Cast { expr: inner, .. } => {
            collect_value_expr_fields(inner, out);
        }
        varta_vql::ValueExpr::Binary { lhs, rhs, .. } => {
            collect_value_expr_fields(lhs, out);
            collect_value_expr_fields(rhs, out);
        }
        varta_vql::ValueExpr::If {
            cond,
            then_expr,
            else_expr,
        } => {
            collect_expr_fields(cond, out);
            collect_value_expr_fields(then_expr, out);
            collect_value_expr_fields(else_expr, out);
        }
        varta_vql::ValueExpr::ScalarSubquery(_) => {}
    }
}

fn collect_expr_fields(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::BoolLiteral(_) => {}
        Expr::Or(parts) | Expr::And(parts) => {
            for p in parts {
                collect_expr_fields(p, out);
            }
        }
        Expr::Not(inner) => collect_expr_fields(inner, out),
        Expr::Compare { field, .. } | Expr::IsNull(field) | Expr::IsMissing(field) => {
            out.push(field.clone());
        }
        Expr::CompareExpr { lhs, rhs, .. } | Expr::IsDistinctFrom { lhs, rhs, .. } => {
            collect_value_expr_fields(lhs, out);
            collect_value_expr_fields(rhs, out);
        }
        Expr::Like {
            expr,
            pattern,
            escape,
            ..
        } => {
            collect_value_expr_fields(expr, out);
            collect_value_expr_fields(pattern, out);
            if let Some(esc) = escape {
                collect_value_expr_fields(esc, out);
            }
        }
        Expr::ExistsSubquery { .. } => {}
        Expr::InSubquery { expr, .. } => collect_value_expr_fields(expr, out),
    }
}

#[cfg(test)]
mod test_ckpt_hooks {
    use std::sync::{Arc, Barrier, Mutex};
    pub(super) static AFTER_SNAPSHOT_HOOK: Mutex<Option<(Arc<Barrier>, Arc<Barrier>)>> =
        Mutex::new(None);
}

#[cfg(test)]
mod wave24_retention_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a3_bounded_idempotency_store_retention_at_99999_100000_and_eviction() {
        let mut store = IdempotencyStore::default();
        let t0 = Instant::now();
        for i in 1..=99_999u64 {
            store.insert_bounded(format!("r_{i:06}"), i, Some(format!("fp_{i:06}")));
        }
        assert_eq!(store.map.len(), 99_999);
        assert_eq!(store.evictions, 0);

        store.insert_bounded(
            "r_100000".to_string(),
            100_000,
            Some("fp_100000".to_string()),
        );
        assert_eq!(store.map.len(), 100_000);
        assert_eq!(store.evictions, 0);

        // Capacity + 1 must evict oldest (r_000001) in O(log N)
        let evict_t0 = Instant::now();
        store.insert_bounded(
            "r_100001".to_string(),
            100_001,
            Some("fp_100001".to_string()),
        );
        let evict_us = evict_t0.elapsed().as_micros();
        assert_eq!(store.map.len(), 100_000);
        assert_eq!(store.evictions, 1);
        assert!(
            !store.map.contains_key("r_000001"),
            "oldest entry must be evicted"
        );
        assert_eq!(store.map.get("r_100001"), Some(&100_001));

        // Sustained eviction: push 5,000 more entries
        for i in 100_002..=105_001u64 {
            store.insert_bounded(format!("r_{i:06}"), i, Some(format!("fp_{i:06}")));
        }
        let m = store.metrics();
        assert_eq!(m.utilization_count, MAX_IDEMPOTENCY_MARKERS);
        assert_eq!(m.evictions, 5_001);
        assert!(!store.map.contains_key("r_005001"));
        assert_eq!(store.map.get("r_005002"), Some(&5_002));
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "{{\"kind\":\"a3_retention_bench\",\"inserted\":105001,\"retained\":{},\"bytes\":{},\"evictions\":{},\"single_evict_us\":{},\"total_ms\":{total_ms:.2}}}",
            m.utilization_count, m.utilization_bytes, m.evictions, evict_us
        );
    }

    #[tokio::test]
    #[allow(clippy::expect_used)]
    async fn shutdown_and_wait_blocks_on_engine_bg_guard_and_rejects_late_entry() {
        let dir = std::env::temp_dir().join(format!(
            "varta_bg_guard_{}",
            varta_types::RecordId::generate().as_str()
        ));
        std::fs::create_dir_all(&dir).expect("create tempdir");
        let key = varta_security::EncryptionKey::from_bytes([0x66u8; 32]);
        let make_cfg = || EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir.clone(),
                disk_config: varta_storage::DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..varta_storage::DiskConfig::default()
                },
            },
            ..EngineConfig::default()
        };

        let eng = Engine::open(make_cfg()).await.expect("open engine");
        let bg_guard = eng.try_enter_bg_op().expect("enter bg op before shutdown");
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        let holder_eng = eng.clone();
        let worker = tokio::task::spawn_blocking(move || {
            let holder = EngineBgGuard {
                engine: holder_eng,
                _bg: bg_guard,
            };
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
            drop(holder);
        });
        entered_rx.await.expect("worker entered");

        let shutdown_eng = eng.clone();
        let mut shutdown_task = tokio::spawn(async move {
            shutdown_eng.shutdown_and_wait().await;
        });

        // `shutdown_and_wait()` must remain pending while `EngineBgGuard` is held.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut shutdown_task)
                .await
                .is_err(),
            "shutdown_and_wait must wait for in-flight EngineBgGuard"
        );
        // Late `try_enter_bg_op()` must fail closed once shutting down.
        assert!(eng.metrics().shutting_down);
        let late_err = eng.try_enter_bg_op().err().expect("late entry must fail");
        assert_eq!(late_err.code, varta_types::ErrorCode::StorageError);

        // Release the blocking worker; shutdown completes deterministically and immediate reopen succeeds.
        release_tx.send(()).expect("release worker");
        shutdown_task.await.expect("shutdown join");
        worker.await.expect("worker join");
        drop(eng);

        let reopened = Engine::open(make_cfg())
            .await
            .expect("immediate reopen after shutdown_and_wait must succeed with zero sleep");
        reopened.shutdown_and_wait().await;
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::expect_used, clippy::unwrap_used)]
    async fn r12_a2_checkpoint_outcome_atomic_under_concurrent_commit() {
        use std::sync::{Arc, Barrier};

        let dir = std::env::temp_dir().join(format!(
            "varta_r12_a2_ckpt_hook_{}",
            varta_types::RecordId::generate().as_str()
        ));
        std::fs::create_dir_all(&dir).expect("create tempdir");
        let key = varta_security::EncryptionKey::from_bytes([0x44u8; 32]);
        let owner_pw = varta_security::SecretString::new("R12A2Owner#2026!");
        let cfg = EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: dir.clone(),
                disk_config: varta_storage::DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..varta_storage::DiskConfig::default()
                },
            },
            durable_security_catalog: true,
            lifecycle_config: LifecycleConfig {
                auto_maintenance: false,
                concurrent_checkpoint: true,
                ..LifecycleConfig::default()
            },
            ..EngineConfig::default()
        };

        let eng = Engine::open(cfg).await.expect("open engine");
        eng.bootstrap_owner("owner", &owner_pw).expect("bootstrap");
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw,
            })
            .await
            .expect("login");

        for ddl in [
            "CREATE TABLE items (_id TEXT PRIMARY KEY, tag TEXT, n INT);",
            "CREATE UNIQUE INDEX idx_items_tag ON items (tag);",
            "CREATE SEQUENCE seq_items START 1 INCREMENT 1 NO CYCLE;",
        ] {
            owner
                .query_with_language(ddl, Params::new(), QueryLanguage::Sql)
                .await
                .expect("ddl");
        }
        for i in 1..=3 {
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .expect("nextval");
            owner
                .query_with_language(
                    &format!("INSERT INTO items (_id, tag, n) VALUES ('i{i:02}', 't{i:02}', {i});"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .expect("insert");
        }
        for _ in 0..5 {
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_items') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .expect("nextval tail");
        }
        assert_eq!(eng.metrics().latest_wal_seq, 14);
        assert_eq!(eng.metrics().latest_commit_seq, 3);

        // Deterministic barrier hook: fire DML commits strictly after checkpoint pins its
        // MVCC snapshot & drops `checkpoint_write_gate`, and strictly before it returns!
        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                if let Ok(mut g) = test_ckpt_hooks::AFTER_SNAPSHOT_HOOK.lock() {
                    *g = None;
                }
            }
        }
        let entered = Arc::new(Barrier::new(2));
        let committed = Arc::new(Barrier::new(2));
        *test_ckpt_hooks::AFTER_SNAPSHOT_HOOK
            .lock()
            .expect("hook lock") = Some((Arc::clone(&entered), Arc::clone(&committed)));
        let _hook_guard = HookGuard;

        let ckpt_owner = owner.clone();
        let ckpt_task = tokio::spawn(async move { ckpt_owner.checkpoint_outcome().await });

        let entered_w = Arc::clone(&entered);
        tokio::task::spawn_blocking(move || {
            entered_w.wait();
        })
        .await
        .expect("entered wait");

        // Advance logical CommitSeq from 3 -> 5 and physical wal_seq from 14 -> 16 mid-checkpoint.
        for i in 4..=5 {
            owner
                .query_with_language(
                    &format!("INSERT INTO items (_id, tag, n) VALUES ('i{i:02}', 't{i:02}', {i});"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .expect("concurrent insert");
        }
        assert_eq!(eng.metrics().latest_commit_seq, 5);
        assert_eq!(eng.metrics().latest_wal_seq, 16);

        let committed_w = Arc::clone(&committed);
        tokio::task::spawn_blocking(move || {
            committed_w.wait();
        })
        .await
        .expect("committed wait");

        let outcome = ckpt_task.await.expect("ckpt join").expect("ckpt ok");
        drop(_hook_guard);

        // Returned outcome MUST reflect the pinned snapshot (wal_seq=14, commit_seq=Some(3)),
        // never the concurrent post-snapshot `latest_commit_seq=5`!
        assert_eq!(
            outcome,
            CheckpointOutcome {
                wal_seq: 14,
                commit_seq: Some(3),
            }
        );

        drop(owner);
        eng.shutdown_and_wait().await;
        drop(eng);

        // Verify persisted live checkpoint header matches returned CheckpointOutcome verbatim.
        let cipher = AeadCipher::new(&key);
        let dcfg = DiskConfig {
            encryption_key: Some(key.clone()),
            ..DiskConfig::default()
        };
        let (journal, _) = DiskJournal::open(&dir, &dcfg).expect("open journal");
        let m = journal.manifest().clone();
        assert_eq!(m.checkpoint_seq, 14);
        assert!(m.checkpoint_chunked);
        let persisted_cs = read_chunked_live_checkpoint_stream(
            &dir,
            m.checkpoint_file.as_deref().expect("ckpt file"),
            m.checkpoint_seq,
            m.checkpoint_generation,
            journal.max_frame_bytes(),
            Some(&cipher),
            |r| validate_checkpoint_json_meta_streaming(r, m.checkpoint_seq),
        )
        .expect("read live ckpt meta");
        assert_eq!(persisted_cs, Some(3));
        drop(journal);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
