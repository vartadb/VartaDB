//! Transaction coordinator, snapshot isolation, conflict detection, and bounds.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use varta_catalog::{CollectionSchema, SchemaMigration};
use varta_types::{Document, ErrorCode, IndexKey, Limits, RecordId, Result, Value, VartaError};

use crate::mvcc::{index_key_for_doc, index_key_tuple_for_doc, CommitSeq, MvccStore};
use crate::ssi::{IsolationLevel, SsiStats, SsiTracker, SsiWriteSet};

/// Unique identifier for a transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TxnId(Uuid);

impl TxnId {
    /// Generates a new random [`TxnId`].
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TxnId {
    fn default() -> Self {
        Self::new()
    }
}

/// Configuration and resource bounds for the transaction manager.
#[derive(Debug, Clone)]
pub struct TxnConfig {
    pub max_active_snapshots: usize,
    pub max_writes_per_txn: usize,
    pub txn_timeout: Duration,
    pub limits: Limits,
    pub default_isolation: IsolationLevel,
    pub max_siread_entries: usize,
    pub max_siread_bytes: usize,
    pub max_ssi_history_txns: usize,
    pub temporal_retention_seqs: u64,
    pub max_temporal_pins: usize,
    pub max_branches: usize,
    pub max_branch_bytes: usize,
}

impl Default for TxnConfig {
    fn default() -> Self {
        Self {
            max_active_snapshots: 256,
            max_writes_per_txn: 10_000,
            txn_timeout: Duration::from_secs(30),
            limits: Limits::default(),
            default_isolation: IsolationLevel::SnapshotIsolation,
            max_siread_entries: 16_384,
            max_siread_bytes: 16 * 1024 * 1024,
            max_ssi_history_txns: 4_096,
            temporal_retention_seqs: 0,
            max_temporal_pins: 128,
            max_branches: 16,
            max_branch_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Single mutation entry within a committed transaction frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalMutation {
    pub collection: String,
    pub id: RecordId,
    /// `Some(doc)` for insert/update, `None` for delete.
    pub doc: Option<Document>,
}

/// Complete transactional WAL record passed to the durability hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalRecord {
    pub seq: CommitSeq,
    pub txn_id: TxnId,
    pub request_id: Option<String>,
    /// Canonical SHA-256 hex digest of the committed write set paired with `request_id`
    /// (`ADR-0028`, Wave 62 G4 closure).
    pub payload_sha256: Option<String>,
    pub branch: Option<String>,
    pub mutations: Vec<WalMutation>,
}

/// Historical record change discovered for a target commit sequence (`TD03`, `ADR-0021`).
#[derive(Debug, Clone)]
pub struct UndoTargetRecord {
    pub collection: String,
    pub id: RecordId,
    pub before_doc: Option<Document>,
    pub after_doc: Option<Document>,
    pub latest_seq: CommitSeq,
}

/// Metadata for a Copy-on-Write branch (`M14-B`, `ADR-0019`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BranchMeta {
    pub name: String,
    pub parent: String,
    pub base_seq: CommitSeq,
    pub created_at_ns: u64,
    pub delta_bytes: usize,
}

/// Deterministic difference entry between a branch overlay and its parent (`M14-C`, `ADR-0019`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BranchDiffEntry {
    pub collection: String,
    pub id: RecordId,
    /// `"insert"`, `"update"`, or `"delete"`.
    pub kind: String,
    pub has_parent_conflict: bool,
}

/// Outcome classification when persisting a commit frame fails.
#[derive(Debug)]
pub enum CommitPersistenceError {
    /// Failure occurred before the frame could have been written; safe to abort.
    CertainFailure(VartaError),
    /// Frame may have been written or sync status is uncertain; triggers write-disabled + `UNKNOWN_COMMIT`.
    UncertainOutcome(VartaError),
}

/// Hook for persisting committed transaction frames (in-memory no-op in M2, WAL+fsync in M3).
pub trait DurabilityHook: Send + Sync + std::fmt::Debug {
    fn persist_commit(&self, record: &WalRecord)
        -> std::result::Result<(), CommitPersistenceError>;
}

/// Default no-op durability hook for the `Memory` profile.
#[derive(Debug, Default)]
pub struct MemoryDurabilityHook;

impl DurabilityHook for MemoryDurabilityHook {
    fn persist_commit(
        &self,
        _record: &WalRecord,
    ) -> std::result::Result<(), CommitPersistenceError> {
        Ok(())
    }
}

#[derive(Debug)]
struct CoordinatorInner {
    latest_seq: CommitSeq,
    min_retained_seq: CommitSeq,
    next_pin_id: u64,
    temporal_pins: BTreeMap<u64, CommitSeq>,
    seq_timestamps: BTreeMap<CommitSeq, u64>,
    write_disabled: bool,
    active_snapshots: HashMap<TxnId, CommitSeq>,
    collection_epochs: HashMap<String, u64>,
    store: MvccStore,
    branches: BTreeMap<String, BranchMeta>,
    branch_stores: BTreeMap<String, MvccStore>,
    active_branch_txns: HashMap<TxnId, String>,
    ssi: SsiTracker,
}

fn current_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos().min(u128::from(u64::MAX)) as u64)
}

/// Coordinates MVCC snapshots, DDL serialization, conflict detection, and commits.
#[derive(Debug, Clone)]
pub struct TransactionManager {
    config: TxnConfig,
    durability: Arc<dyn DurabilityHook>,
    inner: Arc<Mutex<CoordinatorInner>>,
}

impl TransactionManager {
    /// Creates a new [`TransactionManager`] with the in-memory durability hook.
    pub fn new(config: TxnConfig) -> Self {
        Self::with_durability(config, Arc::new(MemoryDurabilityHook))
    }

    /// Creates a new [`TransactionManager`] with a custom [`DurabilityHook`].
    pub fn with_durability(config: TxnConfig, durability: Arc<dyn DurabilityHook>) -> Self {
        let store = MvccStore::new(config.limits.clone());
        let ssi = SsiTracker::new(
            config.max_siread_entries,
            config.max_siread_bytes,
            config.max_ssi_history_txns,
        );
        Self {
            config,
            durability,
            inner: Arc::new(Mutex::new(CoordinatorInner {
                latest_seq: 0,
                min_retained_seq: 0,
                next_pin_id: 1,
                temporal_pins: BTreeMap::new(),
                seq_timestamps: BTreeMap::from([(0, current_unix_ns())]),
                write_disabled: false,
                active_snapshots: HashMap::new(),
                collection_epochs: HashMap::new(),
                store,
                branches: BTreeMap::new(),
                branch_stores: BTreeMap::new(),
                active_branch_txns: HashMap::new(),
                ssi,
            })),
        }
    }

    /// Returns the latest published commit sequence.
    pub fn latest_seq(&self) -> Result<CommitSeq> {
        let guard = self.lock_inner()?;
        Ok(guard.latest_seq)
    }

    /// Returns the per-collection mutation epoch (`S07`).
    pub fn collection_epoch(&self, collection: &str) -> Result<u64> {
        let guard = self.lock_inner()?;
        Ok(guard
            .collection_epochs
            .get(collection)
            .copied()
            .unwrap_or(0))
    }

    /// Returns the number of currently active snapshots.
    pub fn active_snapshot_count(&self) -> Result<usize> {
        let guard = self.lock_inner()?;
        Ok(guard.active_snapshots.len())
    }

    /// Returns `true` if storage transitioned to write-disabled state after an uncertain sync.
    pub fn is_write_disabled(&self) -> Result<bool> {
        let guard = self.lock_inner()?;
        Ok(guard.write_disabled)
    }

    /// Clears write-disabled state after verified recovery (used by M3 recovery).
    pub fn clear_write_disabled(&self) -> Result<()> {
        let mut guard = self.lock_inner()?;
        guard.write_disabled = false;
        Ok(())
    }

    /// Begins a new transaction using `config.default_isolation`.
    pub fn begin(&self) -> Result<Transaction> {
        self.begin_with_isolation(self.config.default_isolation)
    }

    /// Begins a new transaction with explicit [`IsolationLevel`] (`M15-A`, `ADR-0018`).
    pub fn begin_with_isolation(&self, isolation: IsolationLevel) -> Result<Transaction> {
        let mut guard = self.lock_inner()?;
        if guard.active_snapshots.len() >= self.config.max_active_snapshots {
            return Err(VartaError::resource_limit(format!(
                "active snapshot limit ({}) exceeded",
                self.config.max_active_snapshots
            )));
        }

        let txn_id = TxnId::new();
        let snapshot_seq = guard.latest_seq;
        if isolation == IsolationLevel::Serializable || !guard.ssi.is_empty() {
            let safe_seq = guard
                .active_snapshots
                .values()
                .copied()
                .min()
                .unwrap_or(snapshot_seq);
            guard.ssi.prune(safe_seq);
            guard.ssi.begin(txn_id, isolation, snapshot_seq)?;
        }
        guard.active_snapshots.insert(txn_id, snapshot_seq);
        let now = Instant::now();

        Ok(Transaction {
            id: txn_id,
            isolation,
            snapshot_seq,
            deadline: now + self.config.txn_timeout,
            config: self.config.clone(),
            durability: Arc::clone(&self.durability),
            inner: Arc::clone(&self.inner),
            write_set: BTreeMap::new(),
            savepoints: Vec::new(),
            request_id: None,
            request_payload_sha256: None,
            expected_collection_epoch: None,
            branch: "main".to_string(),
            read_only: false,
            finished: false,
        })
    }

    /// Begins a strictly read-only temporal `as_of` snapshot at `seq` (`M14-A`, `ADR-0019`).
    pub fn begin_as_of_seq(&self, seq: CommitSeq) -> Result<Transaction> {
        let mut guard = self.lock_inner()?;
        if seq > guard.latest_seq {
            return Err(VartaError::invalid_query(format!(
                "temporal as_of sequence {seq} exceeds latest commit sequence {}",
                guard.latest_seq
            )));
        }
        if seq < guard.min_retained_seq {
            return Err(VartaError::invalid_query(format!(
                "temporal as_of sequence {seq} was already reclaimed (min_retained_seq={})",
                guard.min_retained_seq
            )));
        }
        if guard.active_snapshots.len() >= self.config.max_active_snapshots {
            return Err(VartaError::resource_limit(format!(
                "active snapshot limit ({}) exceeded",
                self.config.max_active_snapshots
            )));
        }
        let txn_id = TxnId::new();
        guard.active_snapshots.insert(txn_id, seq);
        Ok(Transaction {
            id: txn_id,
            isolation: IsolationLevel::SnapshotIsolation,
            snapshot_seq: seq,
            deadline: Instant::now() + self.config.txn_timeout,
            config: self.config.clone(),
            durability: Arc::clone(&self.durability),
            inner: Arc::clone(&self.inner),
            write_set: BTreeMap::new(),
            savepoints: Vec::new(),
            request_id: None,
            request_payload_sha256: None,
            expected_collection_epoch: None,
            branch: "main".to_string(),
            read_only: true,
            finished: false,
        })
    }

    /// Begins a strictly read-only temporal `as_of` snapshot at or before `ts_ns` (`M14-A`, `ADR-0019`).
    pub fn begin_as_of_timestamp_ns(&self, ts_ns: u64) -> Result<Transaction> {
        let seq = {
            let guard = self.lock_inner()?;
            guard
                .seq_timestamps
                .iter()
                .rev()
                .find(|(_, ts)| **ts <= ts_ns)
                .map(|(s, _)| *s)
                .ok_or_else(|| {
                    VartaError::not_found(format!(
                        "no retained commit sequence at or before timestamp {ts_ns}"
                    ))
                })?
        };
        self.begin_as_of_seq(seq)
    }

    /// Pins a historical commit sequence against MVCC GC (`M14-A`, `ADR-0019`).
    pub fn pin_temporal_seq(&self, seq: CommitSeq) -> Result<u64> {
        let mut guard = self.lock_inner()?;
        if seq > guard.latest_seq || seq < guard.min_retained_seq {
            return Err(VartaError::invalid_query(format!(
                "cannot pin sequence {seq} outside retained window [{}..={}]",
                guard.min_retained_seq, guard.latest_seq
            )));
        }
        if guard.temporal_pins.len() >= self.config.max_temporal_pins {
            return Err(VartaError::resource_limit(format!(
                "max_temporal_pins ({}) reached",
                self.config.max_temporal_pins
            )));
        }
        let pin_id = guard.next_pin_id;
        guard.next_pin_id = guard.next_pin_id.saturating_add(1);
        guard.temporal_pins.insert(pin_id, seq);
        Ok(pin_id)
    }

    /// Releases a temporal GC pin (`M14-A`, `ADR-0019`).
    pub fn unpin_temporal(&self, pin_id: u64) -> Result<()> {
        let mut guard = self.lock_inner()?;
        guard.temporal_pins.remove(&pin_id);
        Ok(())
    }

    /// Creates a Copy-on-Write branch atomically at `latest_seq` (`M14-B`, `ADR-0019`).
    pub fn create_branch(&self, name: &str, parent: Option<&str>) -> Result<BranchMeta> {
        let parent_name = parent.unwrap_or("main");
        if name.is_empty()
            || name == "main"
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(VartaError::invalid_query(format!(
                "invalid branch name '{name}': must be 1..=64 [A-Za-z0-9_-] chars and not 'main'"
            )));
        }
        let mut guard = self.lock_inner()?;
        if guard.branches.len() >= self.config.max_branches {
            return Err(VartaError::resource_limit(format!(
                "branch limit ({}) exceeded",
                self.config.max_branches
            )));
        }
        if guard.branches.contains_key(name) {
            return Err(VartaError::already_exists(format!(
                "branch '{name}' already exists"
            )));
        }
        let base_seq = if parent_name == "main" {
            guard.latest_seq
        } else if let Some(pm) = guard.branches.get(parent_name) {
            pm.base_seq.max(guard.latest_seq)
        } else {
            return Err(VartaError::not_found(format!(
                "parent branch '{parent_name}' not found"
            )));
        };

        let mut overlay = MvccStore::new(self.config.limits.clone());
        let coll_names: Vec<String> = guard.store.collections.keys().cloned().collect();
        for cname in coll_names {
            let schema = guard
                .store
                .catalog
                .get_collection(&cname)
                .ok()
                .and_then(|c| c.schema.clone());
            overlay.create_collection(cname.clone(), schema)?;
            if let Ok(cdef) = guard.store.catalog.get_collection(&cname) {
                for (iname, idef) in &cdef.indexes {
                    if idef.online_ready {
                        overlay.build_composite_index_online(
                            &cname,
                            iname.clone(),
                            idef.fields.clone(),
                            idef.unique,
                            0,
                        )?;
                    }
                }
            }
        }
        let meta = BranchMeta {
            name: name.to_string(),
            parent: parent_name.to_string(),
            base_seq,
            created_at_ns: current_unix_ns(),
            delta_bytes: 0,
        };
        guard.branches.insert(name.to_string(), meta.clone());
        guard.branch_stores.insert(name.to_string(), overlay);
        Ok(meta)
    }

    /// Replays a `CreateBranch` frame from WAL/checkpoint (`M14-B`).
    pub fn replay_create_branch(
        &self,
        name: &str,
        parent: &str,
        base_seq: CommitSeq,
    ) -> Result<()> {
        let mut guard = self.lock_inner()?;
        if guard.branches.contains_key(name) {
            return Ok(());
        }
        let mut overlay = MvccStore::new(self.config.limits.clone());
        let coll_names: Vec<String> = guard.store.collections.keys().cloned().collect();
        for cname in coll_names {
            let schema = guard
                .store
                .catalog
                .get_collection(&cname)
                .ok()
                .and_then(|c| c.schema.clone());
            overlay.create_collection(cname.clone(), schema)?;
        }
        guard.branches.insert(
            name.to_string(),
            BranchMeta {
                name: name.to_string(),
                parent: parent.to_string(),
                base_seq,
                created_at_ns: 0,
                delta_bytes: 0,
            },
        );
        guard.branch_stores.insert(name.to_string(), overlay);
        Ok(())
    }

    /// Replays a branch-scoped mutation from WAL/checkpoint (`M14-B`).
    pub fn replay_branch_mutation(
        &self,
        branch: &str,
        collection: &str,
        id: RecordId,
        doc: Option<Document>,
        seq: CommitSeq,
    ) -> Result<()> {
        let mut guard = self.lock_inner()?;
        if let Some(store) = guard.branch_stores.get_mut(branch) {
            if let Some(coll) = store.collections.get_mut(collection) {
                coll.apply_mutation(seq, id, doc);
            }
        }
        guard.latest_seq = guard.latest_seq.max(seq);
        Ok(())
    }

    /// Drops a Copy-on-Write branch and unpins its `base_seq` for GC (`M14-B`, `ADR-0019`).
    pub fn drop_branch(&self, name: &str) -> Result<()> {
        if name == "main" {
            return Err(VartaError::invalid_query(
                "cannot drop default 'main' branch",
            ));
        }
        let mut guard = self.lock_inner()?;
        if !guard.branches.contains_key(name) {
            return Err(VartaError::not_found(format!("branch '{name}' not found")));
        }
        if guard.branches.values().any(|b| b.parent == name) {
            return Err(VartaError::conflict(format!(
                "cannot drop branch '{name}' while child branches exist"
            )));
        }
        if guard.active_branch_txns.values().any(|b| b == name) {
            return Err(VartaError::conflict(format!(
                "cannot drop branch '{name}' while active transactions exist"
            )));
        }
        guard.branches.remove(name);
        guard.branch_stores.remove(name);
        Ok(())
    }

    /// Lists all active Copy-on-Write branches (`M14-B`).
    pub fn list_branches(&self) -> Result<Vec<BranchMeta>> {
        let guard = self.lock_inner()?;
        Ok(guard.branches.values().cloned().collect())
    }

    /// Computes a deterministic diff and parent conflict check for `name` (`M14-C`).
    pub fn diff_branch(&self, name: &str) -> Result<Vec<BranchDiffEntry>> {
        let guard = self.lock_inner()?;
        let meta = guard
            .branches
            .get(name)
            .ok_or_else(|| VartaError::not_found(format!("branch '{name}' not found")))?;
        let overlay = guard
            .branch_stores
            .get(name)
            .ok_or_else(|| VartaError::not_found(format!("branch '{name}' store missing")))?;
        let latest = guard.latest_seq;
        let mut diffs = Vec::new();
        for (cname, ocoll) in &overlay.collections {
            let main_coll = guard.store.collections.get(cname);
            for id in ocoll.all_ids() {
                if !ocoll.has_version_at(id, latest) {
                    continue;
                }
                let in_overlay = ocoll.visible_at(id, latest).is_some();
                let in_base =
                    main_coll.is_some_and(|mc| mc.visible_at(id, meta.base_seq).is_some());
                let kind = match (in_base, in_overlay) {
                    (false, true) => "insert",
                    (true, false) => "delete",
                    (true, true) => "update",
                    (false, false) => continue,
                };
                let has_parent_conflict =
                    main_coll.is_some_and(|mc| mc.latest_seq(id) > meta.base_seq);
                diffs.push(BranchDiffEntry {
                    collection: cname.clone(),
                    id: id.clone(),
                    kind: kind.to_string(),
                    has_parent_conflict,
                });
            }
        }
        Ok(diffs)
    }

    /// Exports all active branches and their overlay entries for checkpointing (`M14`).
    #[allow(clippy::type_complexity)]
    pub fn export_branch_checkpoints(
        &self,
    ) -> Result<Vec<(BranchMeta, Vec<(String, RecordId, Option<Document>)>)>> {
        let guard = self.lock_inner()?;
        let latest = guard.latest_seq;
        let mut out = Vec::with_capacity(guard.branches.len());
        for (name, meta) in &guard.branches {
            let mut entries = Vec::new();
            if let Some(overlay) = guard.branch_stores.get(name) {
                for (cname, ocoll) in &overlay.collections {
                    for id in ocoll.all_ids() {
                        if ocoll.has_version_at(id, latest) {
                            let doc = ocoll.visible_at(id, latest).cloned();
                            entries.push((cname.clone(), id.clone(), doc));
                        }
                    }
                }
            }
            out.push((meta.clone(), entries));
        }
        Ok(out)
    }

    /// Sets the recovered latest sequence after checkpoint load (`M14-R01`).
    pub fn set_recovered_seq(&self, seq: CommitSeq) -> Result<()> {
        let mut guard = self.lock_inner()?;
        guard.latest_seq = guard.latest_seq.max(seq);
        Ok(())
    }

    /// Returns the minimum retained commit sequence (`min_retained_seq`) for checkpointing (`M14`).
    pub fn min_retained_seq(&self) -> Result<CommitSeq> {
        let guard = self.lock_inner()?;
        Ok(guard.min_retained_seq)
    }

    /// Restores the `min_retained_seq` retention watermark after checkpoint load (`M14`).
    pub fn set_min_retained_seq(&self, seq: CommitSeq) -> Result<()> {
        let mut guard = self.lock_inner()?;
        guard.min_retained_seq = guard.min_retained_seq.max(seq);
        Ok(())
    }

    /// Exports all retained MVCC versions and tombstones for `collection` (`M14`).
    #[allow(clippy::type_complexity)]
    pub fn export_retained_versions_for_checkpoint(
        &self,
        collection: &str,
    ) -> Result<Vec<(RecordId, CommitSeq, Option<Document>)>> {
        let guard = self.lock_inner()?;
        let coll =
            guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
        Ok(coll.export_all_versions())
    }

    /// Exports a bounded paginated batch of retained MVCC versions strictly after `after_id`,
    /// serializing canonical JSON directly from `&Document` without cloning `Document`s.
    #[allow(clippy::type_complexity)]
    pub fn export_retained_versions_json_batch(
        &self,
        collection: &str,
        after_id: Option<&RecordId>,
        max_seq: CommitSeq,
        max_records: usize,
    ) -> Result<(Option<RecordId>, Vec<(String, CommitSeq, Option<String>)>)> {
        let guard = self.lock_inner()?;
        let coll =
            guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
        coll.export_version_batch_json(after_id, max_seq, max_records)
    }

    fn resolve_branch_parent_doc(
        guard: &CoordinatorInner,
        branch: &str,
        coll_name: &str,
        id: &RecordId,
    ) -> Option<Document> {
        let meta = guard.branches.get(branch)?;
        let mut cur = meta.parent.as_str();
        let mut seq_bound = meta.base_seq;
        while cur != "main" {
            if let Some(bc) = guard
                .branch_stores
                .get(cur)
                .and_then(|s| s.collections.get(coll_name))
            {
                if bc.has_version_at(id, seq_bound) {
                    return bc.visible_at(id, seq_bound).cloned();
                }
            }
            let pmeta = guard.branches.get(cur)?;
            seq_bound = seq_bound.min(pmeta.base_seq);
            cur = pmeta.parent.as_str();
        }
        guard
            .store
            .collections
            .get(coll_name)
            .and_then(|c| c.visible_at(id, seq_bound).cloned())
    }

    /// Inspects retained MVCC history at `target_seq` (on `main` or `branch`) for selective
    /// compensating undo (`TD03`, `ADR-0021`). Fails closed if history has expired.
    pub fn inspect_commit_for_undo(
        &self,
        target_seq: CommitSeq,
        branch: Option<&str>,
        collections_filter: Option<&[String]>,
    ) -> Result<Vec<UndoTargetRecord>> {
        if target_seq == 0 {
            return Err(VartaError::invalid_query("cannot undo commit sequence 0"));
        }
        let guard = self.lock_inner()?;
        if target_seq > guard.latest_seq {
            return Err(VartaError::not_found(format!(
                "commit sequence {target_seq} not found"
            )));
        }
        if guard.min_retained_seq > 0 && target_seq <= guard.min_retained_seq {
            return Err(VartaError::snapshot_expired(format!(
                "history for commit sequence {target_seq} expired (min_retained_seq={})",
                guard.min_retained_seq
            )));
        }

        let mut records = Vec::new();
        match branch {
            None => {
                for (coll_name, coll) in &guard.store.collections {
                    if let Some(filter) = collections_filter {
                        if !filter.iter().any(|c| c == coll_name) {
                            continue;
                        }
                    }
                    for slice in coll.collect_versions_at_seq(target_seq) {
                        records.push(UndoTargetRecord {
                            collection: coll_name.clone(),
                            id: slice.id,
                            before_doc: slice.before_doc,
                            after_doc: slice.after_doc,
                            latest_seq: slice.latest_seq,
                        });
                    }
                }
            }
            Some(bname) => {
                let meta = guard
                    .branches
                    .get(bname)
                    .ok_or_else(|| VartaError::not_found(format!("branch '{bname}' not found")))?;
                let b_store = guard.branch_stores.get(bname).ok_or_else(|| {
                    VartaError::not_found(format!("branch '{bname}' store not found"))
                })?;
                if target_seq <= meta.base_seq {
                    for (coll_name, coll) in &guard.store.collections {
                        if let Some(filter) = collections_filter {
                            if !filter.iter().any(|c| c == coll_name) {
                                continue;
                            }
                        }
                        for slice in coll.collect_versions_at_seq(target_seq) {
                            let branch_latest = b_store
                                .collections
                                .get(coll_name)
                                .map_or(0, |bc| bc.latest_seq(&slice.id));
                            records.push(UndoTargetRecord {
                                collection: coll_name.clone(),
                                id: slice.id,
                                before_doc: slice.before_doc,
                                after_doc: slice.after_doc,
                                latest_seq: slice.latest_seq.max(branch_latest),
                            });
                        }
                    }
                } else {
                    for (coll_name, coll) in &b_store.collections {
                        if let Some(filter) = collections_filter {
                            if !filter.iter().any(|c| c == coll_name) {
                                continue;
                            }
                        }
                        for slice in coll.collect_versions_at_seq(target_seq) {
                            let before_doc = if slice.has_prior_in_store {
                                slice.before_doc
                            } else {
                                Self::resolve_branch_parent_doc(&guard, bname, coll_name, &slice.id)
                            };
                            records.push(UndoTargetRecord {
                                collection: coll_name.clone(),
                                id: slice.id,
                                before_doc,
                                after_doc: slice.after_doc,
                                latest_seq: slice.latest_seq,
                            });
                        }
                    }
                }
            }
        }
        if records.is_empty() {
            return Err(VartaError::not_found(format!(
                "no retained mutations found at commit sequence {target_seq}"
            )));
        }
        Ok(records)
    }

    /// Restores a bounded batch of retained MVCC versions/tombstones with their exact original
    /// `CommitSeq`s (`M14` historical visibility preservation).
    pub fn restore_checkpoint_versions(
        &self,
        ckpt_seq: CommitSeq,
        collection: &str,
        entries: Vec<(RecordId, CommitSeq, Option<Document>)>,
    ) -> Result<()> {
        let mut guard = self.lock_inner()?;
        guard.latest_seq = guard.latest_seq.max(ckpt_seq);
        let coll =
            guard.store.collections.get_mut(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
        for (id, ver_seq, doc_opt) in entries {
            coll.apply_mutation(ver_seq, id, doc_opt);
        }
        Ok(())
    }

    /// Restores a bounded batch of checkpoint documents directly at `seq` without
    /// consuming user transaction write limits, emitting CDC, or generating audit events (`M14-R01`).
    pub fn restore_checkpoint_collection(
        &self,
        seq: CommitSeq,
        collection: &str,
        docs: Vec<Document>,
    ) -> Result<()> {
        let mut guard = self.lock_inner()?;
        guard.latest_seq = guard.latest_seq.max(seq);
        let coll_def = guard.store.catalog.get_collection(collection)?.clone();
        if let Some(ref schema) = coll_def.schema {
            for doc in &docs {
                coll_def.validate_document(doc)?;
                for (fk_fields, target_coll_name, target_fields) in schema.all_foreign_keys() {
                    if target_coll_name == collection {
                        continue;
                    }
                    let mut fk_vals = Vec::with_capacity(fk_fields.len());
                    let mut any_null = false;
                    for ff in &fk_fields {
                        match doc.get_field(ff) {
                            Some(v) if !matches!(v, Value::Null) => fk_vals.push(v),
                            _ => {
                                any_null = true;
                                break;
                            }
                        }
                    }
                    if any_null {
                        continue;
                    }
                    let target_coll =
                        guard
                            .store
                            .collections
                            .get(target_coll_name)
                            .ok_or_else(|| {
                                VartaError::not_found(format!(
                                    "foreign key target collection '{target_coll_name}' not found"
                                ))
                            })?;
                    let empty_excl = BTreeSet::new();
                    if !target_coll.has_fields_tuple_at(&target_fields, &fk_vals, &empty_excl, 0) {
                        return Err(VartaError::foreign_key_violation(
                            ErrorCode::InvalidQuery,
                            format!(
                                "foreign key violation during checkpoint recovery on '{collection}'"
                            ),
                        ));
                    }
                }
            }
        }
        let unique_indexes: Vec<(String, Vec<String>)> = coll_def
            .indexes
            .iter()
            .filter(|(_, def)| def.unique)
            .map(|(n, def)| (n.clone(), def.fields.clone()))
            .collect();
        let coll =
            guard.store.collections.get_mut(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
        for doc in docs {
            let id = doc.id.clone();
            for (idx_name, fields) in &unique_indexes {
                let field_refs: Vec<&str> = fields.iter().map(String::as_str).collect();
                let tuple = index_key_tuple_for_doc(&doc, &field_refs)?;
                let mut excl = BTreeSet::new();
                excl.insert(id.clone());
                if !tuple
                    .iter()
                    .any(|k| matches!(k, IndexKey::Missing | IndexKey::Null))
                    && coll.has_other_with_tuple(idx_name, &field_refs, &tuple, &excl, 0)
                {
                    return Err(VartaError::conflict(format!(
                        "unique constraint violation during checkpoint recovery on '{collection}.{idx_name}'"
                    )));
                }
            }
            coll.apply_mutation(0, id, Some(doc));
        }
        Ok(())
    }

    /// Validates self-referencing foreign keys on `collection` after all recovery chunks are loaded (`M14-R01`).
    pub fn validate_self_fks(&self, collection: &str) -> Result<()> {
        let guard = self.lock_inner()?;
        let coll_def = guard.store.catalog.get_collection(collection)?;
        let Some(ref schema) = coll_def.schema else {
            return Ok(());
        };
        let self_fks: Vec<_> = schema
            .all_foreign_keys()
            .into_iter()
            .filter(|(_, t, _)| *t == collection)
            .collect();
        if self_fks.is_empty() {
            return Ok(());
        }
        let coll =
            guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
        let empty_excl = BTreeSet::new();
        for id in coll.all_ids() {
            if let Some(doc) = coll.visible_at(id, 0) {
                for (fk_fields, _, target_fields) in &self_fks {
                    let mut fk_vals = Vec::with_capacity(fk_fields.len());
                    let mut any_null = false;
                    for ff in fk_fields {
                        match doc.get_field(ff) {
                            Some(v) if !matches!(v, Value::Null) => fk_vals.push(v),
                            _ => {
                                any_null = true;
                                break;
                            }
                        }
                    }
                    if !any_null
                        && !coll.has_fields_tuple_at(target_fields, &fk_vals, &empty_excl, 0)
                    {
                        return Err(VartaError::foreign_key_violation(
                            ErrorCode::InvalidQuery,
                            format!(
                                "self-referencing foreign key violation during checkpoint recovery on '{collection}'"
                            ),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Restores a branch and its overlay entries from a checkpoint (`M14`).
    pub fn restore_branch_checkpoint(
        &self,
        meta: BranchMeta,
        entries: Vec<(String, RecordId, Option<Document>)>,
    ) -> Result<()> {
        if meta.name.is_empty()
            || meta.name == "main"
            || meta.name.len() > 64
            || !meta
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(VartaError::corruption(format!(
                "invalid branch name '{}' in checkpoint",
                meta.name
            )));
        }
        let mut guard = self.lock_inner()?;
        let latest = guard.latest_seq;
        if meta.base_seq > latest {
            return Err(VartaError::corruption(format!(
                "branch '{}' base_seq {} exceeds recovered checkpoint seq {}",
                meta.name, meta.base_seq, latest
            )));
        }
        if meta.parent == meta.name {
            return Err(VartaError::corruption(format!(
                "branch '{}' cannot be its own parent",
                meta.name
            )));
        }
        let mut store = MvccStore::new(self.config.limits.clone());
        for (cname, id, doc_opt) in entries {
            if !store.collections.contains_key(&cname) {
                let _ = store.create_collection(cname.clone(), None);
            }
            if let Some(ocoll) = store.collections.get_mut(&cname) {
                ocoll.apply_mutation(latest, id, doc_opt);
            }
        }
        guard.branches.insert(meta.name.clone(), meta.clone());
        guard.branch_stores.insert(meta.name, store);
        Ok(())
    }

    /// Validates that all restored checkpoint branches form an acyclic DAG rooted at `main` (`M14-R02`).
    pub fn validate_branch_ancestry(&self) -> Result<()> {
        let guard = self.lock_inner()?;
        for name in guard.branches.keys() {
            let mut cur = name.as_str();
            let mut seen = std::collections::HashSet::new();
            while cur != "main" {
                if !seen.insert(cur) {
                    return Err(VartaError::corruption(format!(
                        "branch ancestry cycle detected involving '{cur}'"
                    )));
                }
                let meta = guard.branches.get(cur).ok_or_else(|| {
                    VartaError::corruption(format!("missing parent branch '{cur}' in checkpoint"))
                })?;
                cur = meta.parent.as_str();
            }
        }
        Ok(())
    }

    /// Begins a transaction on `branch` (`"main"` uses the zero-overhead fast path).
    pub fn begin_on_branch(&self, branch: &str, isolation: IsolationLevel) -> Result<Transaction> {
        if branch == "main" {
            return self.begin_with_isolation(isolation);
        }
        let mut guard = self.lock_inner()?;
        if !guard.branches.contains_key(branch) {
            return Err(VartaError::not_found(format!(
                "branch '{branch}' not found"
            )));
        }
        if guard.active_snapshots.len() >= self.config.max_active_snapshots {
            return Err(VartaError::resource_limit(format!(
                "active snapshot limit ({}) exceeded",
                self.config.max_active_snapshots
            )));
        }
        let txn_id = TxnId::new();
        let snapshot_seq = guard.latest_seq;
        if isolation == IsolationLevel::Serializable || !guard.ssi.is_empty() {
            let safe_seq = guard
                .active_snapshots
                .values()
                .copied()
                .min()
                .unwrap_or(snapshot_seq);
            guard.ssi.prune(safe_seq);
            guard.ssi.begin(txn_id, isolation, snapshot_seq)?;
        }
        guard.active_snapshots.insert(txn_id, snapshot_seq);
        guard.active_branch_txns.insert(txn_id, branch.to_string());
        Ok(Transaction {
            id: txn_id,
            isolation,
            snapshot_seq,
            deadline: Instant::now() + self.config.txn_timeout,
            config: self.config.clone(),
            durability: Arc::clone(&self.durability),
            inner: Arc::clone(&self.inner),
            write_set: BTreeMap::new(),
            savepoints: Vec::new(),
            request_id: None,
            request_payload_sha256: None,
            expected_collection_epoch: None,
            branch: branch.to_string(),
            read_only: false,
            finished: false,
        })
    }

    /// Returns observable SSI lock/history/abort statistics (`M15-E`).
    pub fn ssi_stats(&self) -> Result<SsiStats> {
        let guard = self.lock_inner()?;
        Ok(guard.ssi.stats())
    }

    /// Creates a collection. Requires quiescent active transactions in P1.
    pub fn create_collection(
        &self,
        name: impl Into<String>,
        schema: Option<CollectionSchema>,
    ) -> Result<()> {
        let mut guard = self.lock_inner()?;
        if guard.write_disabled {
            return Err(VartaError::storage_error(
                "engine is write-disabled pending recovery",
            ));
        }
        if !guard.active_snapshots.is_empty() {
            return Err(VartaError::conflict(
                "DDL requires quiescent active transactions in P1",
            ));
        }
        guard.store.create_collection(name.into(), schema)
    }

    /// Drops a collection and all stored MVCC documents/indexes. Requires quiescent active
    /// transactions (`GAP-08`).
    pub fn drop_collection(&self, name: &str, if_exists: bool) -> Result<bool> {
        let mut guard = self.lock_inner()?;
        if guard.write_disabled {
            return Err(VartaError::storage_error(
                "engine is write-disabled pending recovery",
            ));
        }
        if !guard.active_snapshots.is_empty() {
            return Err(VartaError::conflict(
                "DDL requires quiescent active transactions in P1",
            ));
        }
        let removed = guard.store.drop_collection(name, if_exists)?;
        if removed {
            let entry = guard.collection_epochs.entry(name.to_string()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        Ok(removed)
    }

    /// Creates a secondary index (single-field, unique or non-unique).
    pub fn create_index(
        &self,
        collection: &str,
        field: impl Into<String>,
        unique: bool,
    ) -> Result<()> {
        let field = field.into();
        self.build_index_online(collection, field.clone(), vec![field], unique)
    }

    /// Creates and backfills a composite or single-field index online without blocking
    /// concurrent active reader snapshots (`M9-02`, `M9-03`).
    pub fn build_index_online(
        &self,
        collection: &str,
        name: impl Into<String>,
        fields: Vec<String>,
        unique: bool,
    ) -> Result<()> {
        let mut guard = self.lock_inner()?;
        if guard.write_disabled {
            return Err(VartaError::storage_error(
                "engine is write-disabled pending recovery",
            ));
        }
        let latest_seq = guard.latest_seq;
        guard.store.build_composite_index_online(
            collection,
            name.into(),
            fields,
            unique,
            latest_seq,
        )
    }

    /// Applies an online schema migration to a collection (`M9-03`).
    pub fn migrate_schema(
        &self,
        collection: &str,
        new_schema: CollectionSchema,
        migration: &SchemaMigration,
    ) -> Result<CommitSeq> {
        let mut guard = self.lock_inner()?;
        if guard.write_disabled {
            return Err(VartaError::storage_error(
                "engine is write-disabled pending recovery",
            ));
        }
        let next_seq = guard.latest_seq.saturating_add(1);
        guard
            .store
            .migrate_schema(collection, new_schema, migration, next_seq)?;
        guard.latest_seq = next_seq;
        guard.seq_timestamps.insert(next_seq, current_unix_ns());
        Ok(next_seq)
    }

    /// Reclaims superseded MVCC versions that are no longer visible to any active snapshot.
    pub fn gc_versions(&self) -> Result<usize> {
        let mut guard = self.lock_inner()?;
        let min_active_snapshot = guard
            .active_snapshots
            .values()
            .copied()
            .min()
            .unwrap_or(guard.latest_seq);
        let mut safe_seq = min_active_snapshot;
        if let Some(pin_min) = guard.temporal_pins.values().copied().min() {
            safe_seq = safe_seq.min(pin_min);
        }
        if let Some(branch_min) = guard.branches.values().map(|b| b.base_seq).min() {
            safe_seq = safe_seq.min(branch_min);
        }
        if self.config.temporal_retention_seqs > 0 {
            safe_seq = safe_seq.min(
                guard
                    .latest_seq
                    .saturating_sub(self.config.temporal_retention_seqs),
            );
        }

        let mut reclaimed = 0usize;
        for coll in guard.store.collections.values_mut() {
            reclaimed += coll.gc_before(safe_seq);
        }
        if reclaimed > 0 {
            guard.min_retained_seq = guard.min_retained_seq.max(safe_seq);
            let min_ret = guard.min_retained_seq;
            guard.seq_timestamps.retain(|s, _| *s >= min_ret);
        }
        // SSI rw-antidependency history only needs transactions newer than the oldest
        // active snapshot, never pinned by CoW branches or temporal retention windows.
        guard.ssi.prune(min_active_snapshot);
        Ok(reclaimed)
    }

    fn lock_inner(&self) -> Result<std::sync::MutexGuard<'_, CoordinatorInner>> {
        self.inner
            .lock()
            .map_err(|_| VartaError::internal("transaction coordinator lock poisoned"))
    }
}

type WriteSetSnapshot = BTreeMap<(String, RecordId), Option<Document>>;

/// Active snapshot-isolated transaction with local write buffering (read-own-writes).
#[derive(Debug)]
pub struct Transaction {
    id: TxnId,
    isolation: IsolationLevel,
    snapshot_seq: CommitSeq,
    deadline: Instant,
    config: TxnConfig,
    durability: Arc<dyn DurabilityHook>,
    inner: Arc<Mutex<CoordinatorInner>>,
    write_set: WriteSetSnapshot,
    savepoints: Vec<(String, WriteSetSnapshot)>,
    request_id: Option<String>,
    request_payload_sha256: Option<String>,
    expected_collection_epoch: Option<(String, u64)>,
    branch: String,
    read_only: bool,
    finished: bool,
}

impl Transaction {
    /// Returns this transaction's ID.
    pub fn id(&self) -> TxnId {
        self.id
    }

    /// Returns this transaction's isolation level (`M15-A`).
    pub fn isolation_level(&self) -> IsolationLevel {
        self.isolation
    }

    /// Arms a serialized collection-epoch precondition checked under the commit lock (`S07`).
    pub fn require_collection_epoch(&mut self, collection: impl Into<String>, expected_epoch: u64) {
        self.expected_collection_epoch = Some((collection.into(), expected_epoch));
    }

    /// Associates a durable client `request_id` for idempotent commit reconciliation (`M11-01`).
    pub fn set_request_id(&mut self, request_id: impl Into<String>) {
        self.request_id = Some(request_id.into());
    }

    /// Associates a canonical write-set SHA-256 hex fingerprint persisted atomically in the WAL
    /// alongside `request_id` (`ADR-0028`, Wave 62 G4 closure).
    pub fn set_request_payload_sha256(&mut self, sha256_hex: impl Into<String>) {
        self.request_payload_sha256 = Some(sha256_hex.into());
    }

    /// Returns a deterministic canonical length-prefixed byte representation of the staged write set
    /// for idempotency payload fingerprinting (`OD-P3-W24-001` A2).
    pub fn canonical_write_set_bytes(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        out.extend_from_slice(&(self.write_set.len() as u64).to_be_bytes());
        // `self.write_set` is a `BTreeMap`, so iteration order is already deterministic.
        for ((coll, id), doc_opt) in &self.write_set {
            out.extend_from_slice(&(coll.len() as u64).to_be_bytes());
            out.extend_from_slice(coll.as_bytes());
            out.extend_from_slice(&(id.as_str().len() as u64).to_be_bytes());
            out.extend_from_slice(id.as_str().as_bytes());
            match doc_opt {
                Some(doc) => {
                    let doc_json = varta_types::document_to_canonical_json_string(doc)?;
                    out.push(1);
                    out.extend_from_slice(&(doc_json.len() as u64).to_be_bytes());
                    out.extend_from_slice(doc_json.as_bytes());
                }
                None => out.push(0),
            }
        }
        Ok(out)
    }

    /// Returns the captured snapshot sequence.
    pub fn snapshot_seq(&self) -> CommitSeq {
        self.snapshot_seq
    }

    fn ensure_active(&self) -> Result<()> {
        if self.finished {
            return Err(VartaError::invalid_query("transaction is already finished"));
        }
        if Instant::now() > self.deadline {
            return Err(VartaError::deadline_exceeded(
                "transaction snapshot expired",
            ));
        }
        Ok(())
    }

    fn lock_inner(&self) -> Result<std::sync::MutexGuard<'_, CoordinatorInner>> {
        self.inner
            .lock()
            .map_err(|_| VartaError::internal("transaction coordinator lock poisoned"))
    }

    fn release_snapshot(&mut self) {
        if !self.finished {
            self.finished = true;
            if let Ok(mut guard) = self.inner.lock() {
                guard.active_snapshots.remove(&self.id);
                guard.active_branch_txns.remove(&self.id);
                if !guard.ssi.is_empty() {
                    guard.ssi.release_unfinished(self.id);
                    let safe_seq = guard
                        .active_snapshots
                        .values()
                        .copied()
                        .min()
                        .unwrap_or(guard.latest_seq);
                    guard.ssi.prune(safe_seq);
                }
            }
        }
    }

    /// Returns the transaction's isolation level.
    pub fn isolation(&self) -> IsolationLevel {
        self.isolation
    }

    /// Returns the distinct collection names touched by staged writes in this transaction (`TD02`).
    pub fn written_collections(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for (coll, _) in self.write_set.keys() {
            set.insert(coll.clone());
        }
        set.into_iter().collect()
    }

    /// Creates a named savepoint capturing the current staged write-set (`Wave 7`).
    pub fn savepoint(&mut self, name: &str) -> Result<()> {
        self.ensure_active()?;
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(VartaError::invalid_query("savepoint name cannot be empty"));
        }
        self.savepoints
            .push((trimmed.to_string(), self.write_set.clone()));
        Ok(())
    }

    /// Releases the most recent savepoint matching `name` and any nested savepoints after it (`Wave 7`).
    pub fn release_savepoint(&mut self, name: &str) -> Result<()> {
        self.ensure_active()?;
        let trimmed = name.trim();
        let pos = self
            .savepoints
            .iter()
            .rposition(|(n, _)| n.eq_ignore_ascii_case(trimmed))
            .ok_or_else(|| {
                VartaError::invalid_query(format!("savepoint '{trimmed}' does not exist"))
            })?;
        self.savepoints.truncate(pos);
        Ok(())
    }

    /// Rolls back the staged write-set to the most recent savepoint matching `name` (`Wave 7`).
    ///
    /// Preserves the target savepoint (for repeated `ROLLBACK TO`) while discarding
    /// any nested savepoints created after it, matching PostgreSQL semantics.
    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<()> {
        self.ensure_active()?;
        let trimmed = name.trim();
        let pos = self
            .savepoints
            .iter()
            .rposition(|(n, _)| n.eq_ignore_ascii_case(trimmed))
            .ok_or_else(|| {
                VartaError::invalid_query(format!("savepoint '{trimmed}' does not exist"))
            })?;
        let snapshot = self.savepoints[pos].1.clone();
        self.write_set = snapshot;
        self.savepoints.truncate(pos + 1);
        Ok(())
    }

    /// Reads a document by `_id`, honoring staged own writes before the MVCC snapshot.
    pub fn get(&self, collection: &str, id: &RecordId) -> Result<Option<Document>> {
        self.ensure_active()?;
        let mut guard = self.lock_inner()?;
        if !guard.store.collections.contains_key(collection) {
            return Err(VartaError::not_found(format!(
                "collection '{collection}' not found"
            )));
        }
        if let Some(staged) = self.write_set.get(&(collection.to_string(), id.clone())) {
            return Ok(staged.clone());
        }
        if self.isolation == IsolationLevel::Serializable {
            let scope = self.ssi_scope_coll(collection);
            guard.ssi.record_read_point(self.id, &scope, id);
        }
        if self.branch != "main" {
            let base_seq = guard.branches.get(&self.branch).map_or(0, |b| b.base_seq);
            if let Some(bcoll) = guard
                .branch_stores
                .get(&self.branch)
                .and_then(|s| s.collections.get(collection))
            {
                if bcoll.has_version_at(id, self.snapshot_seq) {
                    return Ok(bcoll.visible_at(id, self.snapshot_seq).cloned());
                }
            }
            let coll = guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
            return Ok(coll.visible_at(id, base_seq).cloned());
        }
        let coll =
            guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
        Ok(coll.visible_at(id, self.snapshot_seq).cloned())
    }

    fn ssi_scope_coll(&self, collection: &str) -> String {
        if self.branch == "main" {
            collection.to_string()
        } else {
            format!("__branch:{}:{collection}", self.branch)
        }
    }

    /// Stages an insert into the transaction's write buffer.
    pub fn insert(&mut self, collection: &str, doc: Document) -> Result<RecordId> {
        self.ensure_active()?;
        if self.read_only {
            return Err(VartaError::invalid_query(
                "temporal as_of snapshot is read-only",
            ));
        }
        doc.validate(&self.config.limits)?;

        if self.write_set.len() >= self.config.max_writes_per_txn {
            return Err(VartaError::resource_limit(format!(
                "transaction write limit ({}) exceeded",
                self.config.max_writes_per_txn
            )));
        }

        let key = (collection.to_string(), doc.id.clone());
        {
            let guard = self.lock_inner()?;
            let coll_def = guard.store.catalog.get_collection(collection)?;
            coll_def.validate_document(&doc)?;
            for field in coll_def.indexes.keys() {
                let _ = index_key_for_doc(&doc, field)?;
            }

            let exists = match self.write_set.get(&key) {
                Some(Some(_)) => true,
                Some(None) => false,
                None => guard
                    .store
                    .collections
                    .get(collection)
                    .and_then(|c| c.visible_at(&doc.id, self.snapshot_seq))
                    .is_some(),
            };

            if exists {
                return Err(VartaError::already_exists(format!(
                    "record '{}' already exists in '{collection}'",
                    doc.id.as_str()
                )));
            }
        }

        let id = doc.id.clone();
        self.write_set.insert(key, Some(doc));
        Ok(id)
    }

    /// Stages a field patch on an existing document (no implicit upsert).
    pub fn update(
        &mut self,
        collection: &str,
        id: &RecordId,
        patch: BTreeMap<String, Value>,
    ) -> Result<Document> {
        self.ensure_active()?;
        if self.read_only {
            return Err(VartaError::invalid_query(
                "temporal as_of snapshot is read-only",
            ));
        }
        if patch.contains_key("_id") {
            return Err(VartaError::invalid_query("_id is immutable"));
        }
        for key in patch.keys() {
            if key.starts_with('_') {
                return Err(VartaError::invalid_query(format!(
                    "field '{key}' uses reserved '_' prefix"
                )));
            }
        }

        if self.write_set.len() >= self.config.max_writes_per_txn
            && !self
                .write_set
                .contains_key(&(collection.to_string(), id.clone()))
        {
            return Err(VartaError::resource_limit(format!(
                "transaction write limit ({}) exceeded",
                self.config.max_writes_per_txn
            )));
        }

        let key = (collection.to_string(), id.clone());
        let updated = {
            let guard = self.lock_inner()?;
            let coll_def = guard.store.catalog.get_collection(collection)?;

            let current = match self.write_set.get(&key) {
                Some(Some(doc)) => doc.clone(),
                Some(None) => {
                    return Err(VartaError::not_found(format!(
                        "record '{}' not found in '{collection}'",
                        id.as_str()
                    )));
                }
                None => guard
                    .store
                    .collections
                    .get(collection)
                    .and_then(|c| c.visible_at(id, self.snapshot_seq))
                    .cloned()
                    .ok_or_else(|| {
                        VartaError::not_found(format!(
                            "record '{}' not found in '{collection}'",
                            id.as_str()
                        ))
                    })?,
            };

            let mut updated = current;
            for (k, v) in patch {
                updated.fields.insert(k, v);
            }
            updated.validate(&self.config.limits)?;
            coll_def.validate_document(&updated)?;
            for field in coll_def.indexes.keys() {
                let _ = index_key_for_doc(&updated, field)?;
            }
            updated
        };

        self.write_set.insert(key, Some(updated.clone()));
        Ok(updated)
    }

    /// Stages a delete on an existing document.
    pub fn delete(&mut self, collection: &str, id: &RecordId) -> Result<Document> {
        self.ensure_active()?;
        if self.read_only {
            return Err(VartaError::invalid_query(
                "temporal as_of snapshot is read-only",
            ));
        }
        if self.write_set.len() >= self.config.max_writes_per_txn
            && !self
                .write_set
                .contains_key(&(collection.to_string(), id.clone()))
        {
            return Err(VartaError::resource_limit(format!(
                "transaction write limit ({}) exceeded",
                self.config.max_writes_per_txn
            )));
        }

        let key = (collection.to_string(), id.clone());
        let current = {
            let guard = self.lock_inner()?;
            let _ = guard.store.catalog.get_collection(collection)?;

            match self.write_set.get(&key) {
                Some(Some(doc)) => doc.clone(),
                Some(None) => {
                    return Err(VartaError::not_found(format!(
                        "record '{}' not found in '{collection}'",
                        id.as_str()
                    )));
                }
                None => guard
                    .store
                    .collections
                    .get(collection)
                    .and_then(|c| c.visible_at(id, self.snapshot_seq))
                    .cloned()
                    .ok_or_else(|| {
                        VartaError::not_found(format!(
                            "record '{}' not found in '{collection}'",
                            id.as_str()
                        ))
                    })?,
            }
        };

        self.write_set.insert(key, None);
        Ok(current)
    }

    /// Visits all documents visible in `collection` without cloning when reading on `main`
    /// with no staged writes for `collection`. Falls back to `scan` for branches or staged writes.
    pub fn visit_collection_docs<F>(&self, collection: &str, mut f: F) -> Result<()>
    where
        F: FnMut(&Document) -> Result<()>,
    {
        self.ensure_active()?;
        let has_staged_for_coll = self.write_set.keys().any(|(c, _)| c == collection);
        if self.branch == "main" && !has_staged_for_coll {
            let mut guard = self.lock_inner()?;
            if !guard.store.collections.contains_key(collection) {
                return Err(VartaError::not_found(format!(
                    "collection '{collection}' not found"
                )));
            }
            if self.isolation == IsolationLevel::Serializable {
                let scope = self.ssi_scope_coll(collection);
                guard.ssi.record_read_collection(self.id, &scope);
            }
            let coll = guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
            return coll.visit_at(self.snapshot_seq, f);
        }
        for doc in self.scan(collection)? {
            f(&doc)?;
        }
        Ok(())
    }

    /// Scans all documents in `collection` visible in this transaction (snapshot + own writes).
    pub fn scan(&self, collection: &str) -> Result<Vec<Document>> {
        self.ensure_active()?;
        let has_staged_for_coll = self.write_set.keys().any(|(c, _)| c == collection);
        let mut guard = self.lock_inner()?;
        if !guard.store.collections.contains_key(collection) {
            return Err(VartaError::not_found(format!(
                "collection '{collection}' not found"
            )));
        }
        if self.isolation == IsolationLevel::Serializable {
            let scope = self.ssi_scope_coll(collection);
            guard.ssi.record_read_collection(self.id, &scope);
        }
        if self.branch == "main" && !has_staged_for_coll {
            let coll = guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
            return Ok(coll.scan_at(self.snapshot_seq));
        }
        let mut merged: BTreeMap<RecordId, Document> = if self.branch != "main" {
            let base_seq = guard.branches.get(&self.branch).map_or(0, |b| b.base_seq);
            let coll = guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
            let mut m: BTreeMap<RecordId, Document> = coll
                .scan_at(base_seq)
                .into_iter()
                .map(|d| (d.id.clone(), d))
                .collect();
            if let Some(bcoll) = guard
                .branch_stores
                .get(&self.branch)
                .and_then(|s| s.collections.get(collection))
            {
                for id in bcoll.all_ids() {
                    if bcoll.has_version_at(id, self.snapshot_seq) {
                        match bcoll.visible_at(id, self.snapshot_seq) {
                            Some(doc) => {
                                m.insert(id.clone(), doc.clone());
                            }
                            None => {
                                m.remove(id);
                            }
                        }
                    }
                }
            }
            m
        } else {
            let coll = guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
            coll.scan_at(self.snapshot_seq)
                .into_iter()
                .map(|d| (d.id.clone(), d))
                .collect()
        };

        for ((c, id), staged) in &self.write_set {
            if c == collection {
                match staged {
                    Some(doc) => {
                        merged.insert(id.clone(), doc.clone());
                    }
                    None => {
                        merged.remove(id);
                    }
                }
            }
        }

        Ok(merged.into_values().collect())
    }

    /// Performs an index range scan preserving snapshot visibility and staged own writes.
    pub fn index_range_scan(
        &self,
        collection: &str,
        field: &str,
        lower: Bound<&IndexKey>,
        upper: Bound<&IndexKey>,
    ) -> Result<Vec<Document>> {
        self.index_range_scan_limit(collection, field, lower, upper, None)
    }

    /// Performs an index range scan with an optional early-exit limit when no staged writes
    /// exist for `collection` in the current transaction.
    pub fn index_range_scan_limit(
        &self,
        collection: &str,
        field: &str,
        lower: Bound<&IndexKey>,
        upper: Bound<&IndexKey>,
        limit: Option<usize>,
    ) -> Result<Vec<Document>> {
        self.ensure_active()?;
        let has_staged_for_coll = self.write_set.keys().any(|(c, _)| c == collection);
        let mut guard = self.lock_inner()?;
        if !guard.store.collections.contains_key(collection) {
            return Err(VartaError::not_found(format!(
                "collection '{collection}' not found"
            )));
        }
        if self.isolation == IsolationLevel::Serializable {
            let scope = self.ssi_scope_coll(collection);
            guard
                .ssi
                .record_read_index_range(self.id, &scope, field, lower, upper);
        }
        let mut base = if self.branch != "main" {
            let base_seq = guard.branches.get(&self.branch).map_or(0, |b| b.base_seq);
            let coll = guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
            let mut m =
                coll.index_range_scan_at_limit(collection, field, lower, upper, base_seq, None)?;
            if let Some(bcoll) = guard
                .branch_stores
                .get(&self.branch)
                .and_then(|s| s.collections.get(collection))
            {
                let mut touched = std::collections::BTreeSet::new();
                let mut added = Vec::new();
                for id in bcoll.all_ids() {
                    if bcoll.has_version_at(id, self.snapshot_seq) {
                        touched.insert(id.clone());
                        if let Some(doc) = bcoll.visible_at(id, self.snapshot_seq) {
                            if let Ok(key) = index_key_for_doc(doc, field) {
                                let in_lo = match lower {
                                    Bound::Unbounded => true,
                                    Bound::Included(k) => &key >= k,
                                    Bound::Excluded(k) => &key > k,
                                };
                                let in_hi = match upper {
                                    Bound::Unbounded => true,
                                    Bound::Included(k) => &key <= k,
                                    Bound::Excluded(k) => &key < k,
                                };
                                if in_lo && in_hi {
                                    added.push((key, doc.clone()));
                                }
                            }
                        }
                    }
                }
                if !touched.is_empty() {
                    m.retain(|d| !touched.contains(&d.id));
                    let mut combined: Vec<(IndexKey, Document)> = m
                        .into_iter()
                        .filter_map(|d| index_key_for_doc(&d, field).ok().map(|k| (k, d)))
                        .collect();
                    combined.extend(added);
                    combined
                        .sort_by(|(ka, da), (kb, db)| ka.cmp(kb).then_with(|| da.id.cmp(&db.id)));
                    m = combined.into_iter().map(|(_, d)| d).collect();
                }
            }
            if !has_staged_for_coll {
                if let Some(l) = limit {
                    m.truncate(l);
                }
            }
            m
        } else {
            let coll = guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
            let effective_limit = if has_staged_for_coll { None } else { limit };
            coll.index_range_scan_at_limit(
                collection,
                field,
                lower,
                upper,
                self.snapshot_seq,
                effective_limit,
            )?
        };
        drop(guard);

        if !has_staged_for_coll {
            return Ok(base);
        }

        // Remove records modified/deleted in `write_set`, then re-insert matching staged docs.
        base.retain(|doc| {
            !self
                .write_set
                .contains_key(&(collection.to_string(), doc.id.clone()))
        });

        let target_key: Option<&IndexKey> = match (lower, upper) {
            (Bound::Included(k) | Bound::Excluded(k), _) => Some(k),
            (_, Bound::Included(k) | Bound::Excluded(k)) => Some(k),
            _ => None,
        };
        let mut staged_matches: Vec<(IndexKey, Document)> = Vec::new();
        for ((c, _id), staged) in &self.write_set {
            if c == collection {
                if let Some(doc) = staged {
                    if let Ok(key) = index_key_for_doc(doc, field) {
                        if let Some(tk) = target_key {
                            if !matches!(tk, IndexKey::Null | IndexKey::Missing)
                                && !matches!(key, IndexKey::Null | IndexKey::Missing)
                                && std::mem::discriminant(&key) != std::mem::discriminant(tk)
                            {
                                return Err(VartaError::type_error(format!(
                                    "cannot compare indexed field '{field}' against incompatible key type"
                                )));
                            }
                        }
                        let in_lower = match lower {
                            Bound::Unbounded => true,
                            Bound::Included(k) => &key >= k,
                            Bound::Excluded(k) => &key > k,
                        };
                        let in_upper = match upper {
                            Bound::Unbounded => true,
                            Bound::Included(k) => &key <= k,
                            Bound::Excluded(k) => &key < k,
                        };
                        if in_lower && in_upper {
                            staged_matches.push((key, doc.clone()));
                        }
                    }
                }
            }
        }

        let mut combined: Vec<(IndexKey, Document)> = base
            .into_iter()
            .filter_map(|d| index_key_for_doc(&d, field).ok().map(|k| (k, d)))
            .collect();
        combined.extend(staged_matches);
        combined.sort_by(|(ka, da), (kb, db)| ka.cmp(kb).then_with(|| da.id.cmp(&db.id)));
        let mut docs: Vec<Document> = combined.into_iter().map(|(_, d)| d).collect();
        if let Some(lim) = limit {
            docs.truncate(lim);
        }
        Ok(docs)
    }

    /// Performs a composite index equality lookup with precise SSI tracking and RYOW merge.
    pub fn composite_index_point_lookup(
        &self,
        collection: &str,
        index_name: &str,
        fields: &[String],
        keys: &[IndexKey],
    ) -> Result<Vec<Document>> {
        self.ensure_active()?;
        let has_staged_for_coll = self.write_set.keys().any(|(c, _)| c == collection);
        let mut guard = self.lock_inner()?;
        if !guard.store.collections.contains_key(collection) {
            return Err(VartaError::not_found(format!(
                "collection '{collection}' not found"
            )));
        }
        if self.isolation == IsolationLevel::Serializable {
            let scope = self.ssi_scope_coll(collection);
            guard
                .ssi
                .record_read_composite_point(self.id, &scope, index_name, keys);
        }
        let coll =
            guard.store.collections.get(collection).ok_or_else(|| {
                VartaError::not_found(format!("collection '{collection}' not found"))
            })?;
        let mut base =
            coll.composite_index_point_lookup(collection, index_name, keys, self.snapshot_seq)?;
        drop(guard);

        if !has_staged_for_coll {
            return Ok(base);
        }

        base.retain(|doc| {
            !self
                .write_set
                .contains_key(&(collection.to_string(), doc.id.clone()))
        });
        let field_refs: Vec<&str> = fields.iter().map(String::as_str).collect();
        for ((c, _id), staged) in &self.write_set {
            if c == collection {
                if let Some(doc) = staged {
                    if let Ok(tuple) = index_key_tuple_for_doc(doc, &field_refs) {
                        if tuple.as_slice() == keys {
                            base.push(doc.clone());
                        }
                    }
                }
            }
        }
        base.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(base)
    }

    /// Commits the transaction atomically. Read-only transactions do not bump commit sequence.
    pub fn commit(mut self) -> Result<CommitSeq> {
        let check = self.ensure_active();
        if let Err(err) = check {
            self.release_snapshot();
            return Err(err);
        }

        if self.write_set.is_empty() {
            let seq = self.snapshot_seq;
            if self.isolation == IsolationLevel::Serializable {
                let inner = Arc::clone(&self.inner);
                let mut guard = inner
                    .lock()
                    .map_err(|_| VartaError::internal("transaction coordinator lock poisoned"))?;
                guard.active_snapshots.remove(&self.id);
                guard.active_branch_txns.remove(&self.id);
                let empty_ws = SsiWriteSet {
                    keys: &[],
                    index_keys: &[],
                    composite_keys: &[],
                };
                let res =
                    guard
                        .ssi
                        .validate_before_wal(self.id, self.isolation, seq, seq, &empty_ws);
                if let Err(err) = res {
                    self.finished = true;
                    return Err(err);
                }
                let safe_seq = guard
                    .active_snapshots
                    .values()
                    .copied()
                    .min()
                    .unwrap_or(guard.latest_seq);
                guard.ssi.prune(safe_seq);
                self.finished = true;
                return Ok(seq);
            }
            self.release_snapshot();
            return Ok(seq);
        }

        self.finished = true;
        let inner = Arc::clone(&self.inner);
        let mut guard = inner
            .lock()
            .map_err(|_| VartaError::internal("transaction coordinator lock poisoned"))?;
        guard.active_snapshots.remove(&self.id);
        guard.active_branch_txns.remove(&self.id);
        let res = self.commit_locked(&mut guard);
        if res.is_err() {
            guard.ssi.release_unfinished(self.id);
            let safe_seq = guard
                .active_snapshots
                .values()
                .copied()
                .min()
                .unwrap_or(guard.latest_seq);
            guard.ssi.prune(safe_seq);
        }
        res
    }

    fn commit_locked(&mut self, guard: &mut CoordinatorInner) -> Result<CommitSeq> {
        if guard.write_disabled {
            return Err(VartaError::storage_error(
                "engine is write-disabled pending recovery",
            ));
        }

        if let Some((ref expected_coll, expected_epoch)) = self.expected_collection_epoch {
            let actual_epoch = guard
                .collection_epochs
                .get(expected_coll)
                .copied()
                .unwrap_or(0);
            if actual_epoch != expected_epoch {
                return Err(VartaError::conflict(format!(
                    "stale preview: collection '{expected_coll}' mutation epoch changed ({expected_epoch} -> {actual_epoch})"
                )));
            }
        }

        // 1. Write-write conflict detection, schema, unique index & FK validation.
        let mut staged_by_coll: BTreeMap<String, BTreeSet<RecordId>> = BTreeMap::new();
        for (coll_name, id) in self.write_set.keys() {
            staged_by_coll
                .entry(coll_name.clone())
                .or_default()
                .insert(id.clone());
        }
        let mut seen_unique_tuples: BTreeMap<(String, String), BTreeSet<Vec<IndexKey>>> =
            BTreeMap::new();

        for ((coll_name, id), staged) in &self.write_set {
            let coll_def = guard.store.catalog.get_collection(coll_name)?;
            if let Some(doc) = staged {
                coll_def.validate_document(doc)?;
                for (idx_name, idx_def) in &coll_def.indexes {
                    let fields = idx_def.index_fields();
                    let tuple = index_key_tuple_for_doc(doc, &fields)?;
                    // Match PG16 default UNIQUE NULLS DISTINCT semantics (any NULL/Missing makes tuple distinct).
                    if idx_def.unique
                        && !tuple
                            .iter()
                            .any(|k| matches!(k, IndexKey::Missing | IndexKey::Null))
                    {
                        let seen = seen_unique_tuples
                            .entry((coll_name.clone(), idx_name.clone()))
                            .or_default();
                        if !seen.insert(tuple.clone()) {
                            return Err(VartaError::already_exists(format!(
                                "duplicate key in unique index '{coll_name}.{idx_name}'"
                            )));
                        }
                        let coll = guard.store.collections.get(coll_name).ok_or_else(|| {
                            VartaError::not_found(format!("collection '{coll_name}' not found"))
                        })?;
                        let excluded = staged_by_coll.get(coll_name).cloned().unwrap_or_default();
                        if coll.has_other_with_tuple(
                            idx_name,
                            &fields,
                            &tuple,
                            &excluded,
                            guard.latest_seq,
                        ) {
                            return Err(VartaError::already_exists(format!(
                                "unique constraint violation on '{coll_name}.{idx_name}'"
                            )));
                        }
                    }
                }

                // Outbound foreign key referential integrity check (M9-04, OD-33, OD-34).
                if let Some(schema) = &coll_def.schema {
                    for (fk_fields, target_coll_name, target_fields) in schema.all_foreign_keys() {
                        let mut fk_vals = Vec::with_capacity(fk_fields.len());
                        let mut any_null_or_missing = false;
                        for f in &fk_fields {
                            match doc.get_field(f) {
                                Some(Value::Null) | None => {
                                    any_null_or_missing = true;
                                    break;
                                }
                                Some(v) => fk_vals.push(v),
                            }
                        }
                        if any_null_or_missing {
                            continue;
                        }
                        let staged_match = staged_by_coll.contains_key(target_coll_name)
                            && self.write_set.iter().any(|((c, _), target_staged)| {
                                c == target_coll_name
                                    && target_staged.as_ref().is_some_and(|td| {
                                        target_fields
                                            .iter()
                                            .zip(fk_vals.iter())
                                            .all(|(tf, fv)| td.get_field(tf).as_ref() == Some(fv))
                                    })
                            });
                        if !staged_match {
                            let target_coll = guard
                                .store
                                .collections
                                .get(target_coll_name)
                                .ok_or_else(|| {
                                    VartaError::not_found(format!(
                                        "foreign key target collection '{target_coll_name}' not found"
                                    ))
                                })?;
                            let excluded = staged_by_coll
                                .get(target_coll_name)
                                .cloned()
                                .unwrap_or_default();
                            if !target_coll.has_fields_tuple_at(
                                &target_fields,
                                &fk_vals,
                                &excluded,
                                guard.latest_seq,
                            ) {
                                return Err(VartaError::foreign_key_violation(
                                    ErrorCode::InvalidQuery,
                                    format!(
                                        "foreign key violation on '{coll_name}.({})' -> '{target_coll_name}.({})'",
                                        fk_fields.join(","),
                                        target_fields.join(",")
                                    ),
                                ));
                            }
                        }
                    }
                }
            }

            // Inbound foreign key referential integrity check on parent DELETE / key UPDATE (`OD-33`).
            let parent_coll = guard.store.collections.get(coll_name).ok_or_else(|| {
                VartaError::not_found(format!("collection '{coll_name}' not found"))
            })?;
            if let Some(old_doc) = parent_coll.visible_at(id, guard.latest_seq) {
                let child_names: Vec<String> = guard
                    .store
                    .catalog
                    .list_collections()
                    .into_iter()
                    .map(str::to_string)
                    .collect();
                for child_name in child_names {
                    let child_def = guard.store.catalog.get_collection(&child_name)?;
                    let Some(child_schema) = &child_def.schema else {
                        continue;
                    };
                    for (fk_fields, target_coll_name, target_fields) in
                        child_schema.all_foreign_keys()
                    {
                        if target_coll_name != coll_name {
                            continue;
                        }
                        let mut old_vals = Vec::with_capacity(target_fields.len());
                        let mut any_null_or_missing = false;
                        for tf in &target_fields {
                            match old_doc.get_field(tf) {
                                Some(Value::Null) | None => {
                                    any_null_or_missing = true;
                                    break;
                                }
                                Some(v) => old_vals.push(v),
                            }
                        }
                        if any_null_or_missing {
                            continue;
                        }
                        // Check if parent key still exists in staged write set or other committed parent rows.
                        let still_in_staged_parent =
                            self.write_set.iter().any(|((c, _), p_staged)| {
                                c == coll_name
                                    && p_staged.as_ref().is_some_and(|pd| {
                                        target_fields
                                            .iter()
                                            .zip(old_vals.iter())
                                            .all(|(tf, ov)| pd.get_field(tf).as_ref() == Some(ov))
                                    })
                            });
                        if still_in_staged_parent {
                            continue;
                        }
                        let parent_excluded =
                            staged_by_coll.get(coll_name).cloned().unwrap_or_default();
                        if parent_coll.has_fields_tuple_at(
                            &target_fields,
                            &old_vals,
                            &parent_excluded,
                            guard.latest_seq,
                        ) {
                            continue;
                        }
                        // Check if any staged or committed child row still references `old_vals`.
                        let staged_child_ref = self.write_set.iter().any(|((c, _), c_staged)| {
                            c == &child_name
                                && c_staged.as_ref().is_some_and(|cd| {
                                    fk_fields
                                        .iter()
                                        .zip(old_vals.iter())
                                        .all(|(ff, ov)| cd.get_field(ff).as_ref() == Some(ov))
                                })
                        });
                        if staged_child_ref {
                            return Err(VartaError::foreign_key_violation(
                                ErrorCode::ConstraintViolation,
                                format!(
                                    "referential integrity violation: '{coll_name}' record is referenced by staged '{child_name}'"
                                ),
                            ));
                        }
                        let child_coll =
                            guard.store.collections.get(&child_name).ok_or_else(|| {
                                VartaError::not_found(format!(
                                    "collection '{child_name}' not found"
                                ))
                            })?;
                        let child_excluded =
                            staged_by_coll.get(&child_name).cloned().unwrap_or_default();
                        if child_coll.has_fields_tuple_at(
                            &fk_fields,
                            &old_vals,
                            &child_excluded,
                            guard.latest_seq,
                        ) {
                            return Err(VartaError::foreign_key_violation(
                                ErrorCode::ConstraintViolation,
                                format!(
                                    "referential integrity violation: '{coll_name}' record is referenced by '{child_name}'"
                                ),
                            ));
                        }
                    }
                }
            }
            let coll = guard.store.collections.get(coll_name).ok_or_else(|| {
                VartaError::not_found(format!("collection '{coll_name}' not found"))
            })?;
            if coll.latest_seq(id) > self.snapshot_seq {
                return Err(VartaError::conflict(format!(
                    "write-write conflict on '{coll_name}/{}'",
                    id.as_str()
                )));
            }
        }

        // 1b. SSI rw-antidependency validation (M15-C/D, ADR-0018) before WAL persistence.
        let write_keys: Vec<(String, RecordId)> = self
            .write_set
            .keys()
            .map(|(c, id)| (self.ssi_scope_coll(c), id.clone()))
            .collect();
        if self.isolation == IsolationLevel::Serializable {
            let mut fk_read_colls: Vec<String> = Vec::new();
            for (coll_name, staged) in &self.write_set {
                if let Ok(coll_def) = guard.store.catalog.get_collection(&coll_name.0) {
                    if let Some(schema) = &coll_def.schema {
                        for (_, target_coll_name, _) in schema.all_foreign_keys() {
                            fk_read_colls.push(target_coll_name.to_string());
                        }
                    }
                    if staged.is_none() {
                        let child_names: Vec<String> = guard
                            .store
                            .catalog
                            .list_collections()
                            .into_iter()
                            .map(str::to_string)
                            .collect();
                        for child_name in child_names {
                            if let Ok(cdef) = guard.store.catalog.get_collection(&child_name) {
                                if let Some(cschema) = &cdef.schema {
                                    if cschema
                                        .all_foreign_keys()
                                        .iter()
                                        .any(|(_, t, _)| t == &coll_name.0)
                                    {
                                        fk_read_colls.push(child_name);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for fc in fk_read_colls {
                let scoped = self.ssi_scope_coll(&fc);
                guard.ssi.record_read_collection(self.id, &scoped);
            }
        }
        let next_seq = guard.latest_seq.saturating_add(1);
        let track_ssi = self.isolation == IsolationLevel::Serializable || !guard.ssi.is_empty();
        let (write_index_keys, write_composite_keys) = if track_ssi {
            let mut wik = Vec::new();
            let mut wck = Vec::new();
            for ((coll_name, id), staged_doc) in &self.write_set {
                if let Some(coll) = guard.store.collections.get(coll_name) {
                    let scoped_coll = self.ssi_scope_coll(coll_name);
                    coll.collect_ssi_write_keys(
                        &scoped_coll,
                        id,
                        guard.latest_seq,
                        staged_doc,
                        &mut wik,
                        &mut wck,
                    );
                }
            }
            (wik, wck)
        } else {
            (Vec::new(), Vec::new())
        };
        let ssi_writes = SsiWriteSet {
            keys: &write_keys,
            index_keys: &write_index_keys,
            composite_keys: &write_composite_keys,
        };
        if track_ssi {
            guard.ssi.validate_before_wal(
                self.id,
                self.isolation,
                self.snapshot_seq,
                next_seq,
                &ssi_writes,
            )?;
        }

        // 2. Assign monotonic sequence & persist WAL frame before atomic publication.
        let mutations = self
            .write_set
            .iter()
            .map(|((c, id), doc)| WalMutation {
                collection: c.clone(),
                id: id.clone(),
                doc: doc.clone(),
            })
            .collect();
        let wal_record = WalRecord {
            seq: next_seq,
            txn_id: self.id,
            request_id: self.request_id.clone(),
            payload_sha256: self.request_payload_sha256.clone(),
            branch: if self.branch == "main" {
                None
            } else {
                Some(self.branch.clone())
            },
            mutations,
        };

        if self.branch != "main" {
            let mut added_bytes = 0usize;
            for ((_, id), doc) in &self.write_set {
                added_bytes +=
                    64 + id.as_str().len() + doc.as_ref().map_or(0, |d| d.fields.len() * 64 + 64);
            }
            if let Some(meta) = guard.branches.get(&self.branch) {
                if meta.delta_bytes.saturating_add(added_bytes) > self.config.max_branch_bytes {
                    guard.ssi.release_unfinished(self.id);
                    return Err(VartaError::resource_limit(format!(
                        "branch '{}' quota ({} bytes) exceeded",
                        self.branch, self.config.max_branch_bytes
                    )));
                }
            }
        }

        match self.durability.persist_commit(&wal_record) {
            Ok(()) => {}
            Err(CommitPersistenceError::CertainFailure(err)) => {
                guard.ssi.release_unfinished(self.id);
                return Err(err);
            }
            Err(CommitPersistenceError::UncertainOutcome(err)) => {
                guard.ssi.release_unfinished(self.id);
                guard.write_disabled = true;
                return Err(VartaError::unknown_commit(format!(
                    "commit outcome uncertain after WAL failure: {}",
                    err.message
                )));
            }
        }

        // 3. Publish all mutations atomically while holding the coordinator lock.
        let write_set = std::mem::take(&mut self.write_set);
        let mut mutated_colls = BTreeSet::new();
        if self.branch != "main" {
            let mut added_bytes = 0usize;
            for ((coll_name, id), doc) in write_set {
                mutated_colls.insert(coll_name.clone());
                added_bytes +=
                    64 + id.as_str().len() + doc.as_ref().map_or(0, |d| d.fields.len() * 64 + 64);
                if let Some(coll) = guard
                    .branch_stores
                    .get_mut(&self.branch)
                    .and_then(|s| s.collections.get_mut(&coll_name))
                {
                    coll.apply_mutation(next_seq, id, doc);
                }
            }
            if let Some(meta) = guard.branches.get_mut(&self.branch) {
                meta.delta_bytes = meta.delta_bytes.saturating_add(added_bytes);
            }
        } else {
            for ((coll_name, id), doc) in write_set {
                mutated_colls.insert(coll_name.clone());
                if let Some(coll) = guard.store.collections.get_mut(&coll_name) {
                    coll.apply_mutation(next_seq, id, doc);
                }
            }
            for coll_name in mutated_colls {
                let entry = guard.collection_epochs.entry(coll_name).or_insert(0);
                *entry = entry.saturating_add(1);
            }
        }
        guard.latest_seq = next_seq;
        guard.seq_timestamps.insert(next_seq, current_unix_ns());
        if track_ssi {
            guard
                .ssi
                .finalize_commit(self.id, self.isolation, next_seq, &ssi_writes);
            let safe_seq = guard
                .active_snapshots
                .values()
                .copied()
                .min()
                .unwrap_or(guard.latest_seq);
            guard.ssi.prune(safe_seq);
        }
        Ok(next_seq)
    }

    /// Explicitly aborts the transaction, discarding all staged writes.
    pub fn rollback(mut self) {
        self.write_set.clear();
        self.release_snapshot();
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        self.release_snapshot();
    }
}
