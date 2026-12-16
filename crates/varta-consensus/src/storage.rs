#![forbid(unsafe_code)]

//! Durable file-backed OpenRaft `RaftLogStorage` and `RaftStateMachine` (`A02`).

use crate::types::{
    ApplyOutcome, CommandOp, ConsensusCommand, ConsensusResponse, NodeId, TypeConfig,
};
use openraft::storage::{LogFlushed, LogState, RaftLogStorage, RaftStateMachine, Snapshot};
use openraft::{
    BasicNode, Entry, EntryPayload, ErrorSubject, ErrorVerb, LogId, OptionalSend, RaftLogReader,
    RaftSnapshotBuilder, SnapshotMeta, StorageError, StorageIOError, StoredMembership, Vote,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, Cursor, Write};
use std::ops::RangeBounds;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Injectable disk fault controller for testing storage I/O failures.
#[derive(Debug, Default, Clone)]
pub struct DiskFaultController {
    fail_log_writes: Arc<AtomicBool>,
    fail_state_writes: Arc<AtomicBool>,
}

impl DiskFaultController {
    /// Creates a new fault controller with all faults disabled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enables or disables simulated disk write failures on the Raft log.
    pub fn set_fail_log_writes(&self, fail: bool) {
        self.fail_log_writes.store(fail, Ordering::SeqCst);
    }

    /// Enables or disables simulated disk write failures on the state machine.
    pub fn set_fail_state_writes(&self, fail: bool) {
        self.fail_state_writes.store(fail, Ordering::SeqCst);
    }

    fn check_log_write(&self) -> io::Result<()> {
        if self.fail_log_writes.load(Ordering::SeqCst) {
            return Err(io::Error::other("injected disk write failure (raft log)"));
        }
        Ok(())
    }

    fn check_state_write(&self) -> io::Result<()> {
        if self.fail_state_writes.load(Ordering::SeqCst) {
            return Err(io::Error::other(
                "injected disk write failure (state machine)",
            ));
        }
        Ok(())
    }
}

fn atomic_write_fsync(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

fn to_storage_io_err(
    subject: ErrorSubject<NodeId>,
    verb: ErrorVerb,
    err: io::Error,
) -> StorageError<NodeId> {
    StorageError::IO {
        source: StorageIOError::new(subject, verb, openraft::AnyError::new(&err)),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedLogState {
    vote: Option<Vote<NodeId>>,
    committed: Option<LogId<NodeId>>,
    last_purged_log_id: Option<LogId<NodeId>>,
    logs: BTreeMap<u64, Entry<TypeConfig>>,
}

/// Durable file-backed Raft log storage.
#[derive(Debug, Clone)]
pub struct FileLogStorage {
    dir: PathBuf,
    inner: Arc<Mutex<PersistedLogState>>,
    faults: DiskFaultController,
}

impl FileLogStorage {
    /// Opens or creates durable Raft log storage in `dir`.
    pub fn open(dir: impl AsRef<Path>, faults: DiskFaultController) -> io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let log_path = dir.join("raft_log.json");
        let state = if log_path.exists() {
            let bytes = fs::read(&log_path)?;
            serde_json::from_slice(&bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        } else {
            PersistedLogState::default()
        };
        Ok(Self {
            dir,
            inner: Arc::new(Mutex::new(state)),
            faults,
        })
    }

    fn log_file_path(dir: &Path) -> PathBuf {
        dir.join("raft_log.json")
    }
}

impl RaftLogReader<TypeConfig> for FileLogStorage {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<Entry<TypeConfig>>, StorageError<NodeId>> {
        let inner = self.inner.clone();
        let start = match range.start_bound() {
            std::ops::Bound::Included(&s) => std::ops::Bound::Included(s),
            std::ops::Bound::Excluded(&s) => std::ops::Bound::Excluded(s),
            std::ops::Bound::Unbounded => std::ops::Bound::Unbounded,
        };
        let end = match range.end_bound() {
            std::ops::Bound::Included(&e) => std::ops::Bound::Included(e),
            std::ops::Bound::Excluded(&e) => std::ops::Bound::Excluded(e),
            std::ops::Bound::Unbounded => std::ops::Bound::Unbounded,
        };
        let entries = tokio::task::spawn_blocking(move || {
            let guard = inner
                .lock()
                .map_err(|_| io::Error::other("log storage mutex poisoned"))?;
            Ok::<_, io::Error>(
                guard
                    .logs
                    .range((start, end))
                    .map(|(_, e)| e.clone())
                    .collect::<Vec<_>>(),
            )
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Logs,
                ErrorVerb::Read,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))?;
        Ok(entries)
    }
}

impl RaftLogStorage<TypeConfig> for FileLogStorage {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, StorageError<NodeId>> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let guard = inner
                .lock()
                .map_err(|_| io::Error::other("log storage mutex poisoned"))?;
            let last_purged_log_id = guard.last_purged_log_id;
            let last_log_id = guard
                .logs
                .iter()
                .next_back()
                .map(|(_, e)| e.log_id)
                .or(last_purged_log_id);
            Ok::<_, io::Error>(LogState {
                last_purged_log_id,
                last_log_id,
            })
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Logs,
                ErrorVerb::Read,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &Vote<NodeId>) -> Result<(), StorageError<NodeId>> {
        let inner = self.inner.clone();
        let dir = self.dir.clone();
        let faults = self.faults.clone();
        let vote = *vote;
        tokio::task::spawn_blocking(move || {
            faults.check_log_write()?;
            let mut guard = inner
                .lock()
                .map_err(|_| io::Error::other("log storage mutex poisoned"))?;
            let prev = guard.vote;
            guard.vote = Some(vote);
            let encoded = serde_json::to_vec(&*guard)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if let Err(e) = atomic_write_fsync(&Self::log_file_path(&dir), &encoded) {
                guard.vote = prev;
                return Err(e);
            }
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Vote,
                ErrorVerb::Write,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Vote, ErrorVerb::Write, e))
    }

    async fn read_vote(&mut self) -> Result<Option<Vote<NodeId>>, StorageError<NodeId>> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let guard = inner
                .lock()
                .map_err(|_| io::Error::other("log storage mutex poisoned"))?;
            Ok::<_, io::Error>(guard.vote)
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Vote,
                ErrorVerb::Read,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Vote, ErrorVerb::Read, e))
    }

    async fn save_committed(
        &mut self,
        committed: Option<LogId<NodeId>>,
    ) -> Result<(), StorageError<NodeId>> {
        let inner = self.inner.clone();
        let dir = self.dir.clone();
        let faults = self.faults.clone();
        tokio::task::spawn_blocking(move || {
            faults.check_log_write()?;
            let mut guard = inner
                .lock()
                .map_err(|_| io::Error::other("log storage mutex poisoned"))?;
            let prev = guard.committed;
            guard.committed = committed;
            let encoded = serde_json::to_vec(&*guard)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if let Err(e) = atomic_write_fsync(&Self::log_file_path(&dir), &encoded) {
                guard.committed = prev;
                return Err(e);
            }
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Logs,
                ErrorVerb::Write,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, e))
    }

    async fn read_committed(&mut self) -> Result<Option<LogId<NodeId>>, StorageError<NodeId>> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let guard = inner
                .lock()
                .map_err(|_| io::Error::other("log storage mutex poisoned"))?;
            Ok::<_, io::Error>(guard.committed)
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Logs,
                ErrorVerb::Read,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))
    }

    async fn append<I>(
        &mut self,
        entries: I,
        callback: LogFlushed<TypeConfig>,
    ) -> Result<(), StorageError<NodeId>>
    where
        I: IntoIterator<Item = Entry<TypeConfig>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let batch: Vec<Entry<TypeConfig>> = entries.into_iter().collect();
        let inner = self.inner.clone();
        let dir = self.dir.clone();
        let faults = self.faults.clone();

        let io_res = tokio::task::spawn_blocking(move || {
            faults.check_log_write()?;
            let mut guard = inner
                .lock()
                .map_err(|_| io::Error::other("log storage mutex poisoned"))?;
            let snapshot_logs = guard.logs.clone();
            for entry in batch {
                guard.logs.insert(entry.log_id.index, entry);
            }
            let encoded = serde_json::to_vec(&*guard)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if let Err(e) = atomic_write_fsync(&Self::log_file_path(&dir), &encoded) {
                guard.logs = snapshot_logs;
                return Err(e);
            }
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))
        .and_then(|r| r);

        match io_res {
            Ok(()) => {
                callback.log_io_completed(Ok(()));
                Ok(())
            }
            Err(e) => {
                let err_copy = io::Error::new(e.kind(), e.to_string());
                callback.log_io_completed(Err(e));
                Err(to_storage_io_err(
                    ErrorSubject::Logs,
                    ErrorVerb::Write,
                    err_copy,
                ))
            }
        }
    }

    async fn truncate(&mut self, log_id: LogId<NodeId>) -> Result<(), StorageError<NodeId>> {
        let inner = self.inner.clone();
        let dir = self.dir.clone();
        let faults = self.faults.clone();
        tokio::task::spawn_blocking(move || {
            faults.check_log_write()?;
            let mut guard = inner
                .lock()
                .map_err(|_| io::Error::other("log storage mutex poisoned"))?;
            let snapshot_logs = guard.logs.clone();
            let keys: Vec<u64> = guard.logs.range(log_id.index..).map(|(&k, _)| k).collect();
            for k in keys {
                guard.logs.remove(&k);
            }
            let encoded = serde_json::to_vec(&*guard)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if let Err(e) = atomic_write_fsync(&Self::log_file_path(&dir), &encoded) {
                guard.logs = snapshot_logs;
                return Err(e);
            }
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Logs,
                ErrorVerb::Delete,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Delete, e))
    }

    async fn purge(&mut self, log_id: LogId<NodeId>) -> Result<(), StorageError<NodeId>> {
        let inner = self.inner.clone();
        let dir = self.dir.clone();
        let faults = self.faults.clone();
        tokio::task::spawn_blocking(move || {
            faults.check_log_write()?;
            let mut guard = inner
                .lock()
                .map_err(|_| io::Error::other("log storage mutex poisoned"))?;
            let snapshot_logs = guard.logs.clone();
            let prev_purged = guard.last_purged_log_id;
            guard.last_purged_log_id = Some(log_id);
            let keys: Vec<u64> = guard.logs.range(..=log_id.index).map(|(&k, _)| k).collect();
            for k in keys {
                guard.logs.remove(&k);
            }
            let encoded = serde_json::to_vec(&*guard)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if let Err(e) = atomic_write_fsync(&Self::log_file_path(&dir), &encoded) {
                guard.logs = snapshot_logs;
                guard.last_purged_log_id = prev_purged;
                return Err(e);
            }
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Logs,
                ErrorVerb::Delete,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Delete, e))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DedupRecord {
    command: ConsensusCommand,
    response: ConsensusResponse,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedStateMachine {
    last_applied_log: Option<LogId<NodeId>>,
    last_membership: StoredMembership<NodeId, BasicNode>,
    kv: BTreeMap<String, Vec<u8>>,
    dedup: BTreeMap<String, DedupRecord>,
    dedup_order: VecDeque<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSnapshot {
    meta: SnapshotMeta<NodeId, BasicNode>,
    data: Vec<u8>,
}

/// Durable file-backed state machine with idempotent `request_id` deduplication.
#[derive(Debug, Clone)]
pub struct FileStateMachine {
    dir: PathBuf,
    max_dedup_entries: usize,
    inner: Arc<Mutex<PersistedStateMachine>>,
    snapshot: Arc<Mutex<Option<StoredSnapshot>>>,
    faults: DiskFaultController,
}

impl FileStateMachine {
    /// Opens or creates a durable state machine in `dir`.
    pub fn open(
        dir: impl AsRef<Path>,
        max_dedup_entries: usize,
        faults: DiskFaultController,
    ) -> io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let sm_path = dir.join("state_machine.json");
        let state = if sm_path.exists() {
            let bytes = fs::read(&sm_path)?;
            serde_json::from_slice(&bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        } else {
            PersistedStateMachine::default()
        };

        let snap_path = dir.join("snapshot.json");
        let snap = if snap_path.exists() {
            let bytes = fs::read(&snap_path)?;
            Some(
                serde_json::from_slice(&bytes)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
            )
        } else {
            None
        };

        Ok(Self {
            dir,
            max_dedup_entries: max_dedup_entries.max(1),
            inner: Arc::new(Mutex::new(state)),
            snapshot: Arc::new(Mutex::new(snap)),
            faults,
        })
    }

    fn sm_file_path(dir: &Path) -> PathBuf {
        dir.join("state_machine.json")
    }

    fn snap_file_path(dir: &Path) -> PathBuf {
        dir.join("snapshot.json")
    }

    /// Reads a key from the state machine (callers must perform `ReadIndex` first).
    pub async fn get_value(&self, key: &str) -> Result<Option<Vec<u8>>, io::Error> {
        let inner = self.inner.clone();
        let key = key.to_string();
        tokio::task::spawn_blocking(move || {
            let guard = inner
                .lock()
                .map_err(|_| io::Error::other("sm mutex poisoned"))?;
            Ok(guard.kv.get(&key).cloned())
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))?
    }

    /// Returns the durable `applied_index` (0 if no entries applied yet).
    pub async fn applied_index(&self) -> Result<u64, io::Error> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let guard = inner
                .lock()
                .map_err(|_| io::Error::other("sm mutex poisoned"))?;
            Ok(guard.last_applied_log.map(|id| id.index).unwrap_or(0))
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))?
    }

    /// Looks up a `request_id` in the durable deduplication table.
    pub async fn lookup_dedup(
        &self,
        request_id: &str,
    ) -> Result<Option<ConsensusResponse>, io::Error> {
        let inner = self.inner.clone();
        let req_id = request_id.to_string();
        tokio::task::spawn_blocking(move || {
            let guard = inner
                .lock()
                .map_err(|_| io::Error::other("sm mutex poisoned"))?;
            Ok(guard.dedup.get(&req_id).map(|rec| rec.response.clone()))
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))?
    }

    fn apply_command_in_memory(
        guard: &mut PersistedStateMachine,
        max_dedup_entries: usize,
        log_id: LogId<NodeId>,
        cmd: ConsensusCommand,
    ) -> ConsensusResponse {
        if let Some(existing) = guard.dedup.get(&cmd.request_id) {
            if existing.command.op == cmd.op && existing.command.client_id == cmd.client_id {
                let mut replay = existing.response.clone();
                if let ApplyOutcome::Applied {
                    ref mut deduplicated,
                    ..
                } = replay.outcome
                {
                    *deduplicated = true;
                }
                return replay;
            }
            return ConsensusResponse {
                request_id: cmd.request_id,
                applied_index: log_id.index,
                term: log_id.leader_id.term,
                outcome: ApplyOutcome::IdempotencyConflict {
                    request_id: existing.command.request_id.clone(),
                },
            };
        }

        let value = match &cmd.op {
            CommandOp::Put { key, value } => {
                guard.kv.insert(key.clone(), value.clone());
                Some(value.clone())
            }
            CommandOp::Delete { key } => guard.kv.remove(key),
            CommandOp::Noop => None,
        };

        let resp = ConsensusResponse {
            request_id: cmd.request_id.clone(),
            applied_index: log_id.index,
            term: log_id.leader_id.term,
            outcome: ApplyOutcome::Applied {
                value,
                deduplicated: false,
            },
        };

        if guard.dedup.len() >= max_dedup_entries {
            if let Some(oldest) = guard.dedup_order.pop_front() {
                guard.dedup.remove(&oldest);
            }
        }
        guard.dedup_order.push_back(cmd.request_id.clone());
        guard.dedup.insert(
            cmd.request_id.clone(),
            DedupRecord {
                command: cmd,
                response: resp.clone(),
            },
        );
        resp
    }
}

impl RaftSnapshotBuilder<TypeConfig> for FileStateMachine {
    async fn build_snapshot(&mut self) -> Result<Snapshot<TypeConfig>, StorageError<NodeId>> {
        let inner = self.inner.clone();
        let snap_lock = self.snapshot.clone();
        let dir = self.dir.clone();
        let faults = self.faults.clone();

        tokio::task::spawn_blocking(move || {
            faults.check_state_write()?;
            let guard = inner
                .lock()
                .map_err(|_| io::Error::other("sm mutex poisoned"))?;
            let data = serde_json::to_vec(&*guard)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let last_applied_log = guard.last_applied_log;
            let last_membership = guard.last_membership.clone();
            drop(guard);

            let snapshot_id = format!(
                "snap-{}",
                last_applied_log
                    .map(|l| format!("{}-{}", l.leader_id.term, l.index))
                    .unwrap_or_else(|| "0-0".to_string())
            );
            let meta = SnapshotMeta {
                last_log_id: last_applied_log,
                last_membership,
                snapshot_id,
            };
            let stored = StoredSnapshot {
                meta: meta.clone(),
                data: data.clone(),
            };
            let encoded = serde_json::to_vec(&stored)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            atomic_write_fsync(&Self::snap_file_path(&dir), &encoded)?;
            let mut sguard = snap_lock
                .lock()
                .map_err(|_| io::Error::other("snapshot mutex poisoned"))?;
            *sguard = Some(stored);
            Ok::<_, io::Error>(Snapshot {
                meta,
                snapshot: Box::new(Cursor::new(data)),
            })
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Snapshot(None),
                ErrorVerb::Write,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Write, e))
    }
}

impl RaftStateMachine<TypeConfig> for FileStateMachine {
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> Result<(Option<LogId<NodeId>>, StoredMembership<NodeId, BasicNode>), StorageError<NodeId>>
    {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let guard = inner
                .lock()
                .map_err(|_| io::Error::other("sm mutex poisoned"))?;
            Ok::<_, io::Error>((guard.last_applied_log, guard.last_membership.clone()))
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::StateMachine,
                ErrorVerb::Read,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::StateMachine, ErrorVerb::Read, e))
    }

    async fn apply<I>(&mut self, entries: I) -> Result<Vec<ConsensusResponse>, StorageError<NodeId>>
    where
        I: IntoIterator<Item = Entry<TypeConfig>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let batch: Vec<Entry<TypeConfig>> = entries.into_iter().collect();
        let inner = self.inner.clone();
        let dir = self.dir.clone();
        let max_dedup = self.max_dedup_entries;
        let faults = self.faults.clone();

        tokio::task::spawn_blocking(move || {
            faults.check_state_write()?;
            let mut guard = inner
                .lock()
                .map_err(|_| io::Error::other("sm mutex poisoned"))?;
            let rollback_state = guard.clone();
            let mut responses = Vec::with_capacity(batch.len());

            for entry in batch {
                let log_id = entry.log_id;
                guard.last_applied_log = Some(log_id);
                match entry.payload {
                    EntryPayload::Blank => {
                        responses.push(ConsensusResponse {
                            request_id: String::new(),
                            applied_index: log_id.index,
                            term: log_id.leader_id.term,
                            outcome: ApplyOutcome::Applied {
                                value: None,
                                deduplicated: false,
                            },
                        });
                    }
                    EntryPayload::Normal(cmd) => {
                        let resp =
                            Self::apply_command_in_memory(&mut guard, max_dedup, log_id, cmd);
                        responses.push(resp);
                    }
                    EntryPayload::Membership(mem) => {
                        guard.last_membership = StoredMembership::new(Some(log_id), mem);
                        responses.push(ConsensusResponse {
                            request_id: String::new(),
                            applied_index: log_id.index,
                            term: log_id.leader_id.term,
                            outcome: ApplyOutcome::Applied {
                                value: None,
                                deduplicated: false,
                            },
                        });
                    }
                }
            }

            let encoded = serde_json::to_vec(&*guard)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if let Err(e) = atomic_write_fsync(&Self::sm_file_path(&dir), &encoded) {
                *guard = rollback_state;
                return Err(e);
            }
            Ok::<_, io::Error>(responses)
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::StateMachine,
                ErrorVerb::Write,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::StateMachine, ErrorVerb::Write, e))
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn begin_receiving_snapshot(
        &mut self,
    ) -> Result<Box<Cursor<Vec<u8>>>, StorageError<NodeId>> {
        Ok(Box::new(Cursor::new(Vec::new())))
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMeta<NodeId, BasicNode>,
        snapshot: Box<Cursor<Vec<u8>>>,
    ) -> Result<(), StorageError<NodeId>> {
        let inner = self.inner.clone();
        let snap_lock = self.snapshot.clone();
        let dir = self.dir.clone();
        let faults = self.faults.clone();
        let meta = meta.clone();
        let data = snapshot.into_inner();

        tokio::task::spawn_blocking(move || {
            faults.check_state_write()?;
            let new_state: PersistedStateMachine = serde_json::from_slice(&data)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let encoded_sm = serde_json::to_vec(&new_state)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            atomic_write_fsync(&Self::sm_file_path(&dir), &encoded_sm)?;

            let stored = StoredSnapshot { meta, data };
            let encoded_snap = serde_json::to_vec(&stored)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            atomic_write_fsync(&Self::snap_file_path(&dir), &encoded_snap)?;

            let mut guard = inner
                .lock()
                .map_err(|_| io::Error::other("sm mutex poisoned"))?;
            *guard = new_state;
            let mut sguard = snap_lock
                .lock()
                .map_err(|_| io::Error::other("snapshot mutex poisoned"))?;
            *sguard = Some(stored);
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Snapshot(None),
                ErrorVerb::Write,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Write, e))
    }

    async fn get_current_snapshot(
        &mut self,
    ) -> Result<Option<Snapshot<TypeConfig>>, StorageError<NodeId>> {
        let snap_lock = self.snapshot.clone();
        tokio::task::spawn_blocking(move || {
            let guard = snap_lock
                .lock()
                .map_err(|_| io::Error::other("snapshot mutex poisoned"))?;
            Ok::<_, io::Error>(guard.as_ref().map(|s| Snapshot {
                meta: s.meta.clone(),
                snapshot: Box::new(Cursor::new(s.data.clone())),
            }))
        })
        .await
        .map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Snapshot(None),
                ErrorVerb::Read,
                io::Error::other(e.to_string()),
            )
        })?
        .map_err(|e| to_storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Read, e))
    }
}
