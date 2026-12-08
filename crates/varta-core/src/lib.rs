//! Embedded engine, session, and transaction facade for VartaDB.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use uuid::Uuid;
use varta_catalog::{Catalog, CollectionSchema};
use varta_query::{
    execute_in_txn, plan_statement, CancelToken, ExecutionLimits, Params, PhysicalPlan,
    QueryAction, QueryAuthorizer, QueryOutput,
};
use varta_security::{
    AeadCipher, AuthToken, Credentials, EncryptionKey, Permission, Principal, SecretString,
    SecurityConfig, SecurityManager,
};
use varta_storage::format::{
    decode_frame, encode_frame, FrameRead, FORMAT_VERSION, MAGIC_CHECKPOINT, MAGIC_MANIFEST,
    MAGIC_WAL,
};
use varta_storage::platform::{atomic_write_and_replace, validate_safe_path};
use varta_storage::{
    CheckpointCollection, CheckpointState, DiskConfig, DiskJournal, Manifest, StorageOp, WalEntry,
};
use varta_txn::{
    CommitPersistenceError, CommitSeq, DurabilityHook, Transaction, TransactionManager, TxnConfig,
    TxnId, WalRecord,
};
use varta_types::{Limits, RecordId, Result, Value, VartaError};
use varta_vql::{parse_statement, Statement, VqlLimits};

/// Storage durability mode for [`Engine`].
#[derive(Debug, Clone)]
pub enum DurabilityMode {
    Memory,
    Disk {
        data_dir: PathBuf,
        disk_config: DiskConfig,
    },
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
        }
    }
}

/// Type of committed mutation emitted on the CDC stream (`M11-03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CdcOp {
    Put,
    Delete,
}

/// Single committed Change Data Capture event (`M11-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdcEvent {
    pub seq: CommitSeq,
    pub collection: String,
    pub id: String,
    pub op: CdcOp,
    pub doc: Option<BTreeMap<String, Value>>,
}

#[derive(Debug)]
struct CoreDurabilityHook {
    replaying: Arc<std::sync::atomic::AtomicBool>,
    journal: Option<Arc<Mutex<DiskJournal>>>,
    idempotency: Arc<Mutex<BTreeMap<String, CommitSeq>>>,
    cdc_log: Arc<Mutex<Vec<CdcEvent>>>,
}

impl DurabilityHook for CoreDurabilityHook {
    fn persist_commit(
        &self,
        record: &WalRecord,
    ) -> std::result::Result<(), CommitPersistenceError> {
        let replaying = self.replaying.load(std::sync::atomic::Ordering::SeqCst);
        if !replaying {
            if let Some(ref journal_arc) = self.journal {
                let mut ops = Vec::with_capacity(record.mutations.len() + 1);
                if let Some(ref req_id) = record.request_id {
                    ops.push(StorageOp::IdempotencyMarker {
                        request_id: req_id.clone(),
                        commit_seq: record.seq,
                    });
                }
                for m in &record.mutations {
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
                let mut guard = journal_arc.lock().map_err(|_| {
                    CommitPersistenceError::UncertainOutcome(VartaError::internal(
                        "journal lock poisoned",
                    ))
                })?;
                let wal_seq = guard.last_seq().saturating_add(1);
                let entry = WalEntry {
                    seq: wal_seq,
                    txn_id: *Uuid::new_v4().as_bytes(),
                    ops,
                };
                guard
                    .append_commit(&entry)
                    .map_err(CommitPersistenceError::UncertainOutcome)?;
            }

            if let Some(ref req_id) = record.request_id {
                if let Ok(mut guard) = self.idempotency.lock() {
                    guard.insert(req_id.clone(), record.seq);
                }
            }
            if let Ok(mut cdc) = self.cdc_log.lock() {
                for m in &record.mutations {
                    cdc.push(CdcEvent {
                        seq: record.seq,
                        collection: m.collection.clone(),
                        id: m.id.as_str().to_string(),
                        op: if m.doc.is_some() {
                            CdcOp::Put
                        } else {
                            CdcOp::Delete
                        },
                        doc: m.doc.as_ref().map(varta_types::Document::to_object),
                    });
                }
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

#[derive(Debug)]
struct EngineInner {
    config: EngineConfig,
    security: SecurityManager,
    txn_mgr: TransactionManager,
    catalog: Mutex<Catalog>,
    journal: Option<Arc<Mutex<DiskJournal>>>,
    data_dir: Option<PathBuf>,
    managed_txns: Mutex<HashMap<TxnId, ManagedTxn>>,
    idempotency: Arc<Mutex<BTreeMap<String, CommitSeq>>>,
    cdc_log: Arc<Mutex<Vec<CdcEvent>>>,
    shutting_down: std::sync::atomic::AtomicBool,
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
        let security = SecurityManager::new(config.security_config.clone());
        let mut catalog = Catalog::new();

        let idempotency = Arc::new(Mutex::new(BTreeMap::new()));
        let cdc_log = Arc::new(Mutex::new(Vec::new()));
        let replaying = Arc::new(std::sync::atomic::AtomicBool::new(false));

        match &config.durability {
            DurabilityMode::Memory => {
                let hook = Arc::new(CoreDurabilityHook {
                    replaying,
                    journal: None,
                    idempotency: Arc::clone(&idempotency),
                    cdc_log: Arc::clone(&cdc_log),
                });
                let txn_mgr = TransactionManager::with_durability(config.txn_config.clone(), hook);
                Ok(Self {
                    inner: Arc::new(EngineInner {
                        config,
                        security,
                        txn_mgr,
                        catalog: Mutex::new(catalog),
                        journal: None,
                        data_dir: None,
                        managed_txns: Mutex::new(HashMap::new()),
                        idempotency,
                        cdc_log,
                        shutting_down: std::sync::atomic::AtomicBool::new(false),
                    }),
                })
            }
            DurabilityMode::Disk {
                data_dir,
                disk_config,
            } => {
                let (journal, recovered) = DiskJournal::open(data_dir, disk_config)?;
                let journal_arc = Arc::new(Mutex::new(journal));
                let data_dir_buf = data_dir.clone();

                replaying.store(true, std::sync::atomic::Ordering::SeqCst);
                let hook = Arc::new(CoreDurabilityHook {
                    replaying: Arc::clone(&replaying),
                    journal: Some(Arc::clone(&journal_arc)),
                    idempotency: Arc::clone(&idempotency),
                    cdc_log: Arc::clone(&cdc_log),
                });
                let txn_mgr = TransactionManager::with_durability(config.txn_config.clone(), hook);

                if let Some(ckpt) = recovered.checkpoint {
                    for (coll_name, coll_snap) in ckpt.collections {
                        txn_mgr.create_collection(&coll_name, coll_snap.def.schema.clone())?;
                        catalog.create_collection(
                            &coll_name,
                            coll_snap.def.schema,
                            &config.limits,
                        )?;
                        for field in coll_snap.def.indexes.keys() {
                            txn_mgr.create_index(&coll_name, field, false)?;
                            catalog.create_index(&coll_name, field, false, &config.limits)?;
                        }
                        if !coll_snap.docs_canonical_json.is_empty() {
                            let mut tx = txn_mgr.begin()?;
                            for json_str in coll_snap.docs_canonical_json {
                                let doc = StorageOp::decode_document(&json_str, &config.limits)?;
                                tx.insert(&coll_name, doc)?;
                            }
                            tx.commit()?;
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
                            StorageOp::IdempotencyMarker {
                                request_id,
                                commit_seq,
                            } => {
                                if let Ok(mut guard) = idempotency.lock() {
                                    guard.insert(request_id, commit_seq);
                                }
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
                                if let Ok(mut cdc) = cdc_log.lock() {
                                    cdc.push(CdcEvent {
                                        seq: entry.seq,
                                        collection: collection.clone(),
                                        id: doc.id.as_str().to_string(),
                                        op: CdcOp::Put,
                                        doc: Some(doc.to_object()),
                                    });
                                }
                                if t.get(&collection, &doc.id)?.is_some() {
                                    let patch = doc.fields.clone();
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
                                if let Ok(mut cdc) = cdc_log.lock() {
                                    cdc.push(CdcEvent {
                                        seq: entry.seq,
                                        collection: collection.clone(),
                                        id: id.clone(),
                                        op: CdcOp::Delete,
                                        doc: None,
                                    });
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

                Ok(Self {
                    inner: Arc::new(EngineInner {
                        config,
                        security,
                        txn_mgr,
                        catalog: Mutex::new(catalog),
                        journal: Some(journal_arc),
                        data_dir: Some(data_dir_buf),
                        managed_txns: Mutex::new(HashMap::new()),
                        idempotency,
                        cdc_log,
                        shutting_down: std::sync::atomic::AtomicBool::new(false),
                    }),
                })
            }
        }
    }

    /// One-time owner bootstrap (must be called before any users exist).
    pub fn bootstrap_owner(
        &self,
        username: impl Into<String>,
        password: &SecretString,
    ) -> Result<Principal> {
        self.inner.security.bootstrap_owner(username, password)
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
        })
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
        if let Ok(mut guard) = self.inner.managed_txns.lock() {
            for (_, m) in guard.drain() {
                m.txn.rollback();
            }
        }
    }

    /// Returns a reference to the [`SecurityManager`].
    pub fn security(&self) -> &SecurityManager {
        &self.inner.security
    }

    /// Returns a snapshot of runtime engine observability metrics.
    pub fn metrics(&self) -> EngineMetrics {
        EngineMetrics {
            active_snapshots: self.inner.txn_mgr.active_snapshot_count().unwrap_or(0),
            latest_commit_seq: self.inner.txn_mgr.latest_seq().unwrap_or(0),
            write_disabled: self.inner.txn_mgr.is_write_disabled().unwrap_or(true),
            shutting_down: self
                .inner
                .shutting_down
                .load(std::sync::atomic::Ordering::SeqCst),
        }
    }

    /// Looks up whether a client `request_id` was durably committed (`M11-01`).
    pub fn lookup_request_id(&self, request_id: &str) -> Result<Option<CommitSeq>> {
        let guard = self
            .inner
            .idempotency
            .lock()
            .map_err(|_| VartaError::internal("idempotency lock poisoned"))?;
        Ok(guard.get(request_id).copied())
    }
}

/// Runtime observability snapshot for [`Engine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineMetrics {
    pub active_snapshots: usize,
    pub latest_commit_seq: CommitSeq,
    pub write_disabled: bool,
    pub shutting_down: bool,
}

/// Authenticated user session bound to a [`Principal`] and [`AuthToken`].
#[derive(Debug, Clone)]
pub struct Session {
    engine: Engine,
    principal: Principal,
    token: AuthToken,
}

impl Session {
    /// Returns the authenticated [`Principal`].
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// Returns the session's bearer [`AuthToken`].
    pub fn token(&self) -> &AuthToken {
        &self.token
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
        self.engine
            .inner
            .security
            .create_user(&actor, username, password, grants, &req_id)
    }

    /// Executes a single VQL statement in an implicit transaction (or DDL).
    pub async fn query(&self, vql: &str, params: Params) -> Result<QueryOutput> {
        let principal = self.ensure_valid()?;
        let engine = self.engine.clone();
        let vql = vql.to_string();
        tokio::task::spawn_blocking(move || {
            Self::execute_single_blocking(&engine, &principal, &vql, &params)
        })
        .await
        .map_err(|e| VartaError::internal(format!("query worker panicked: {e}")))?
    }

    fn execute_single_blocking(
        engine: &Engine,
        principal: &Principal,
        vql: &str,
        params: &Params,
    ) -> Result<QueryOutput> {
        let req_id = Uuid::new_v4().to_string();
        let stmt = parse_statement(vql, &engine.inner.config.vql_limits)?;
        let auth = RbacAuthorizer { principal };

        let plan = {
            let cat_guard = engine
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            plan_statement(
                &stmt,
                &cat_guard,
                params,
                &engine.inner.config.limits,
                &auth,
            )?
        };

        match plan {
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
                Ok(QueryOutput::Mutated { affected: 0 })
            }
            PhysicalPlan::CreateIndex { collection, field } => {
                Self::apply_create_index(engine, &collection, &field)?;
                engine.inner.security.audit(
                    &principal.username,
                    "create_index",
                    Some(&collection),
                    "allow",
                    &req_id,
                    "ok",
                );
                Ok(QueryOutput::Mutated { affected: 0 })
            }
            _ => {
                let mut tx = engine.inner.txn_mgr.begin()?;
                let out = execute_in_txn(
                    &mut tx,
                    &plan,
                    &engine.inner.config.exec_limits,
                    &CancelToken::new(),
                )?;
                if matches!(out, QueryOutput::Mutated { .. }) {
                    tx.commit()?;
                } else {
                    tx.rollback();
                }
                Ok(out)
            }
        }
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
        if let Some(ref journal_arc) = engine.inner.journal {
            let mut guard = journal_arc
                .lock()
                .map_err(|_| VartaError::internal("journal lock poisoned"))?;
            let wal_seq = guard.last_seq().saturating_add(1);
            guard.append_commit(&WalEntry {
                seq: wal_seq,
                txn_id: *Uuid::new_v4().as_bytes(),
                ops: vec![StorageOp::CreateCollection {
                    name: collection.to_string(),
                    schema: schema.clone(),
                }],
            })?;
        }
        let mut cat = engine
            .inner
            .catalog
            .lock()
            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
        cat.create_collection(collection, schema, &engine.inner.config.limits)?;
        Ok(())
    }

    fn apply_create_index(engine: &Engine, collection: &str, field: &str) -> Result<()> {
        engine
            .inner
            .txn_mgr
            .create_index(collection, field, false)?;
        if let Some(ref journal_arc) = engine.inner.journal {
            let mut guard = journal_arc
                .lock()
                .map_err(|_| VartaError::internal("journal lock poisoned"))?;
            let wal_seq = guard.last_seq().saturating_add(1);
            guard.append_commit(&WalEntry {
                seq: wal_seq,
                txn_id: *Uuid::new_v4().as_bytes(),
                ops: vec![StorageOp::CreateIndex {
                    collection: collection.to_string(),
                    field: field.to_string(),
                    unique: false,
                }],
            })?;
        }
        let mut cat = engine
            .inner
            .catalog
            .lock()
            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
        cat.create_index(collection, field, false, &engine.inner.config.limits)
    }

    /// Begins an explicit session-bound transaction.
    pub async fn begin(&self) -> Result<SessionTransaction> {
        let principal = self.ensure_valid()?;
        let txn = self.engine.inner.txn_mgr.begin()?;
        Ok(SessionTransaction {
            engine: self.engine.clone(),
            principal,
            token: self.token.clone(),
            txn: Some(txn),
        })
    }

    /// Begins a server-managed transaction handle bound to this session's principal.
    pub fn begin_managed(&self) -> Result<TxnId> {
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
        let txn = self.engine.inner.txn_mgr.begin()?;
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

    /// Executes a VQL statement inside a server-managed transaction, enforcing ownership.
    pub async fn query_managed(
        &self,
        txn_id: TxnId,
        vql: &str,
        params: Params,
    ) -> Result<QueryOutput> {
        let principal = self.ensure_valid()?;
        let engine = self.engine.clone();
        let vql = vql.to_string();
        tokio::task::spawn_blocking(move || {
            let stmt = parse_statement(&vql, &engine.inner.config.vql_limits)?;
            let auth = RbacAuthorizer {
                principal: &principal,
            };
            let plan = {
                let cat = engine
                    .inner
                    .catalog
                    .lock()
                    .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                plan_statement(&stmt, &cat, &params, &engine.inner.config.limits, &auth)?
            };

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
            execute_in_txn(
                &mut managed.txn,
                &plan,
                &engine.inner.config.exec_limits,
                &CancelToken::new(),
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
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            if let Some(ref req_id) = request_id {
                if let Some(prior_seq) = engine.lookup_request_id(req_id)? {
                    let mut guard = engine
                        .inner
                        .managed_txns
                        .lock()
                        .map_err(|_| VartaError::internal("managed_txns lock poisoned"))?;
                    if let Some(m) = guard.remove(&txn_id) {
                        m.txn.rollback();
                    }
                    return Ok(prior_seq);
                }
            }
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
            if let Some(req_id) = request_id {
                managed.txn.set_request_id(req_id);
            }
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
    /// filtered by the session principal's `Permission::Read` RBAC grants (`M11-03`).
    pub fn cdc_since(&self, after_seq: CommitSeq, limit: usize) -> Result<Vec<CdcEvent>> {
        let principal = self.ensure_valid()?;
        let guard = self
            .engine
            .inner
            .cdc_log
            .lock()
            .map_err(|_| VartaError::internal("cdc_log lock poisoned"))?;
        let mut out = Vec::new();
        for ev in guard.iter() {
            if ev.seq <= after_seq {
                continue;
            }
            if principal.require(Permission::Read, &ev.collection).is_ok() {
                out.push(ev.clone());
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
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
        let principal = self.ensure_valid()?;
        principal.require(Permission::Backup, "*")?;
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            let Some(ref journal_arc) = engine.inner.journal else {
                return Err(VartaError::unsupported(
                    "checkpoint is only supported in Disk durability mode",
                ));
            };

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

            let mut collections = BTreeMap::new();
            for coll_name in cat_snapshot.list_collections() {
                let def = cat_snapshot.get_collection(coll_name)?.clone();
                let docs = tx.scan(coll_name)?;
                let mut docs_json = Vec::with_capacity(docs.len());
                for d in docs {
                    let obj = Value::Object(d.to_object());
                    docs_json.push(varta_types::to_canonical_json_string(&obj)?);
                }
                collections.insert(
                    coll_name.to_string(),
                    CheckpointCollection {
                        def,
                        docs_canonical_json: docs_json,
                    },
                );
            }
            tx.rollback();

            let mut j = journal_arc
                .lock()
                .map_err(|_| VartaError::internal("journal lock poisoned"))?;
            j.checkpoint(&CheckpointState { seq, collections })?;
            Ok(seq)
        })
        .await
        .map_err(|e| VartaError::internal(format!("checkpoint panicked: {e}")))?
    }

    /// Creates a consistent, encrypted backup snapshot in `dest_dir` (requires `Backup` permission).
    /// Fails if `dest_dir` already contains a backup or live database.
    pub async fn backup(
        &self,
        dest_dir: impl AsRef<Path>,
        backup_key: Option<EncryptionKey>,
        allow_unencrypted: bool,
    ) -> Result<CommitSeq> {
        let principal = self.ensure_valid()?;
        principal.require(Permission::Backup, "*")?;
        let dest = dest_dir.as_ref().to_path_buf();
        let engine = self.engine.clone();
        let req_id = Uuid::new_v4().to_string();

        let res = tokio::task::spawn_blocking(move || {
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

            fs::create_dir_all(&dest).map_err(|e| {
                VartaError::storage_error(format!(
                    "failed to create backup directory '{}': {e}",
                    dest.display()
                ))
            })?;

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

            let mut collections = BTreeMap::new();
            for coll_name in cat_snapshot.list_collections() {
                let def = cat_snapshot.get_collection(coll_name)?.clone();
                let docs = tx.scan(coll_name)?;
                let mut docs_json = Vec::with_capacity(docs.len());
                for d in docs {
                    let obj = Value::Object(d.to_object());
                    docs_json.push(varta_types::to_canonical_json_string(&obj)?);
                }
                collections.insert(
                    coll_name.to_string(),
                    CheckpointCollection {
                        def,
                        docs_canonical_json: docs_json,
                    },
                );
            }
            tx.rollback();

            let state = CheckpointState { seq, collections };
            let payload = serde_json::to_vec(&state)
                .map_err(|e| VartaError::internal(format!("backup encode error: {e}")))?;
            let max_frame = 64 * 1024 * 1024;
            let frame = encode_frame(MAGIC_CHECKPOINT, seq, &payload, max_frame, cipher.as_ref())?;
            atomic_write_and_replace(&dest.join("backup.tmp"), &dest.join("backup.vdb"), &frame)?;

            let manifest = Manifest {
                format_version: FORMAT_VERSION,
                encrypted: cipher.is_some(),
                checkpoint_seq: seq,
                checkpoint_file: Some("backup.vdb".to_string()),
                wal_file: "wal.log".to_string(),
            };
            let m_payload = serde_json::to_vec(&manifest)
                .map_err(|e| VartaError::internal(format!("backup manifest error: {e}")))?;
            let m_frame =
                encode_frame(MAGIC_MANIFEST, seq, &m_payload, max_frame, cipher.as_ref())?;
            atomic_write_and_replace(
                &dest.join("manifest.tmp"),
                &dest.join("manifest.vdb"),
                &m_frame,
            )?;

            // Archive WAL frames for PITR if running in Disk mode (`M11-02`).
            if let Some(ref src_dir) = engine.inner.data_dir {
                let src_wal = src_dir.join("wal.log");
                if src_wal.exists() {
                    let src_cipher = match &engine.inner.config.durability {
                        DurabilityMode::Disk { disk_config, .. } => {
                            disk_config.encryption_key.as_ref().map(AeadCipher::new)
                        }
                        DurabilityMode::Memory => None,
                    };
                    let f = fs::File::open(&src_wal).map_err(|e| {
                        VartaError::storage_error(format!("failed opening WAL for archive: {e}"))
                    })?;
                    let mut reader = BufReader::new(f);
                    let mut archived_bytes = Vec::new();
                    while let FrameRead::Ok {
                        seq: frame_seq,
                        payload,
                    } = decode_frame(&mut reader, MAGIC_WAL, max_frame, src_cipher.as_ref())?
                    {
                        let re_framed = encode_frame(
                            MAGIC_WAL,
                            frame_seq,
                            &payload,
                            max_frame,
                            cipher.as_ref(),
                        )?;
                        archived_bytes.extend_from_slice(&re_framed);
                    }
                    if !archived_bytes.is_empty() {
                        atomic_write_and_replace(
                            &dest.join("wal_archive.tmp"),
                            &dest.join("wal_archive.log"),
                            &archived_bytes,
                        )?;
                    }
                }
            }

            Ok(seq)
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
    /// Executes a VQL statement within this transaction.
    pub async fn query(&mut self, vql: &str, params: Params) -> Result<QueryOutput> {
        let _ = self.engine.inner.security.validate_token(&self.token)?;
        let stmt = parse_statement(vql, &self.engine.inner.config.vql_limits)?;
        if matches!(
            stmt,
            Statement::CreateCollection { .. }
                | Statement::CreateIndex { .. }
                | Statement::Begin
                | Statement::Commit
                | Statement::Rollback
        ) {
            return Err(VartaError::invalid_query(
                "DDL and transaction control cannot run inside an active SessionTransaction",
            ));
        }

        let auth = RbacAuthorizer {
            principal: &self.principal,
        };
        let plan = {
            let cat = self
                .engine
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            plan_statement(
                &stmt,
                &cat,
                &params,
                &self.engine.inner.config.limits,
                &auth,
            )?
        };
        let tx = self
            .txn
            .as_mut()
            .ok_or_else(|| VartaError::invalid_query("transaction already finished"))?;
        execute_in_txn(
            tx,
            &plan,
            &self.engine.inner.config.exec_limits,
            &CancelToken::new(),
        )
    }

    /// Commits the transaction.
    pub async fn commit(mut self) -> Result<CommitSeq> {
        let _ = self.engine.inner.security.validate_token(&self.token)?;
        let tx = self
            .txn
            .take()
            .ok_or_else(|| VartaError::invalid_query("transaction already finished"))?;
        tokio::task::spawn_blocking(move || tx.commit())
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
pub fn restore_backup(
    backup_dir: impl AsRef<Path>,
    target_dir: impl AsRef<Path>,
    backup_key: Option<&EncryptionKey>,
    target_key: Option<&EncryptionKey>,
    allow_unencrypted: bool,
) -> Result<CommitSeq> {
    restore_pitr(
        backup_dir,
        target_dir,
        backup_key,
        target_key,
        None,
        allow_unencrypted,
    )
}

/// Restores an encrypted backup with optional Point-in-Time Recovery (`target_seq`) (`M11-02`).
///
/// When `target_seq` is `Some(seq)` and `wal_archive.log` exists in `backup_dir`,
/// replays WAL entries up to `seq` on top of an empty/checkpoint state and writes the
/// resulting database at `target_dir`.
pub fn restore_pitr(
    backup_dir: impl AsRef<Path>,
    target_dir: impl AsRef<Path>,
    backup_key: Option<&EncryptionKey>,
    target_key: Option<&EncryptionKey>,
    target_seq: Option<CommitSeq>,
    allow_unencrypted: bool,
) -> Result<CommitSeq> {
    let backup_dir = backup_dir.as_ref();
    let target_dir = target_dir.as_ref();
    validate_safe_path(backup_dir)?;
    validate_safe_path(target_dir)?;

    if target_dir.join("manifest.vdb").exists() || target_dir.join("wal.log").exists() {
        return Err(VartaError::already_exists(format!(
            "target directory '{}' already contains a database; restore refuses to overwrite live data",
            target_dir.display()
        )));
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

    let max_frame = 64 * 1024 * 1024;
    let m_file = fs::File::open(backup_dir.join("manifest.vdb"))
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

    let ckpt_name = manifest.checkpoint_file.as_deref().unwrap_or("backup.vdb");
    let b_file = fs::File::open(backup_dir.join(ckpt_name)).map_err(|e| {
        VartaError::corruption(format!("backup payload '{ckpt_name}' missing: {e}"))
    })?;
    let mut b_reader = BufReader::new(b_file);
    let state: CheckpointState = match decode_frame(
        &mut b_reader,
        MAGIC_CHECKPOINT,
        max_frame,
        backup_cipher.as_ref(),
    )? {
        FrameRead::Ok { seq, payload } => {
            let st: CheckpointState = serde_json::from_slice(&payload)
                .map_err(|e| VartaError::corruption(format!("corrupt backup state: {e}")))?;
            if seq != manifest.checkpoint_seq || st.seq != manifest.checkpoint_seq {
                return Err(VartaError::corruption("backup sequence mismatch"));
            }
            st
        }
        FrameRead::Eof | FrameRead::TornTrailingWrite => {
            return Err(VartaError::corruption("backup checkpoint is truncated"));
        }
    };

    fs::create_dir_all(target_dir).map_err(|e| {
        VartaError::storage_error(format!(
            "failed to create restore directory '{}': {e}",
            target_dir.display()
        ))
    })?;

    let wal_archive = backup_dir.join("wal_archive.log");
    if let Some(target) = target_seq {
        if wal_archive.exists() {
            let wf = fs::File::open(&wal_archive).map_err(|e| {
                VartaError::storage_error(format!("failed opening WAL archive for PITR: {e}"))
            })?;
            let mut w_reader = BufReader::new(wf);
            let mut wal_out = Vec::new();
            let mut last_seq = 0u64;
            while let FrameRead::Ok { seq, payload } =
                decode_frame(&mut w_reader, MAGIC_WAL, max_frame, backup_cipher.as_ref())?
            {
                if seq <= target {
                    let frame =
                        encode_frame(MAGIC_WAL, seq, &payload, max_frame, target_cipher.as_ref())?;
                    wal_out.extend_from_slice(&frame);
                    last_seq = seq;
                }
            }
            atomic_write_and_replace(
                &target_dir.join("wal.tmp"),
                &target_dir.join("wal.log"),
                &wal_out,
            )?;
            let target_manifest = Manifest {
                format_version: FORMAT_VERSION,
                encrypted: target_cipher.is_some(),
                checkpoint_seq: 0,
                checkpoint_file: None,
                wal_file: "wal.log".to_string(),
            };
            let tm_payload = serde_json::to_vec(&target_manifest)
                .map_err(|e| VartaError::internal(format!("restore manifest error: {e}")))?;
            let tm_frame = encode_frame(
                MAGIC_MANIFEST,
                0,
                &tm_payload,
                max_frame,
                target_cipher.as_ref(),
            )?;
            atomic_write_and_replace(
                &target_dir.join("manifest.tmp"),
                &target_dir.join("manifest.vdb"),
                &tm_frame,
            )?;
            return Ok(last_seq);
        }
    }

    let restored_ckpt_name = format!("ckpt_{}.vdb", state.seq);
    let ckpt_payload = serde_json::to_vec(&state)
        .map_err(|e| VartaError::internal(format!("restore encode error: {e}")))?;
    let ckpt_frame = encode_frame(
        MAGIC_CHECKPOINT,
        state.seq,
        &ckpt_payload,
        max_frame,
        target_cipher.as_ref(),
    )?;
    atomic_write_and_replace(
        &target_dir.join("ckpt.tmp"),
        &target_dir.join(&restored_ckpt_name),
        &ckpt_frame,
    )?;

    let target_manifest = Manifest {
        format_version: FORMAT_VERSION,
        encrypted: target_cipher.is_some(),
        checkpoint_seq: state.seq,
        checkpoint_file: Some(restored_ckpt_name),
        wal_file: "wal.log".to_string(),
    };
    let tm_payload = serde_json::to_vec(&target_manifest)
        .map_err(|e| VartaError::internal(format!("restore manifest error: {e}")))?;
    let tm_frame = encode_frame(
        MAGIC_MANIFEST,
        state.seq,
        &tm_payload,
        max_frame,
        target_cipher.as_ref(),
    )?;
    atomic_write_and_replace(
        &target_dir.join("manifest.tmp"),
        &target_dir.join("manifest.vdb"),
        &tm_frame,
    )?;

    Ok(state.seq)
}
