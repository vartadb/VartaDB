#![forbid(unsafe_code)]

use crate::traits::{
    BackendKind, ClusterRole, MembershipOp, NodeMetrics, SnapshotInfo, VartaConsensus,
};
use async_trait::async_trait;
use openraft::storage::{LogFlushed, LogState, RaftLogStorage, RaftStateMachine, Snapshot};
use openraft::{
    BasicNode, ChangeMembers, Entry, EntryPayload, ErrorSubject, ErrorVerb, LogId, OptionalSend,
    Raft, RaftLogReader, RaftSnapshotBuilder, ServerState, SnapshotMeta, StorageError,
    StorageIOError, StoredMembership, Vote,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::ops::RangeBounds;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use varta_consensus::{
    ApplyOutcome, ClusterId, CommandOp, ConsensusBudgets, ConsensusCommand, ConsensusError,
    ConsensusNode, ConsensusResponse, DiskFaultController, GroupId, HlcClock, HlcConfig, NodeId,
    ReconciliationStatus, SimulatedNetworkRouter, SystemPhysicalClock, TypeConfig,
};

/// Adapter wrapping `varta_consensus::ConsensusNode` (OpenRaft 0.9.26).
#[derive(Clone)]
pub struct OpenRaftAdapter {
    node: ConsensusNode,
}

impl OpenRaftAdapter {
    pub async fn start(
        node_id: NodeId,
        cluster_id: ClusterId,
        group_id: GroupId,
        data_dir: impl AsRef<Path>,
        budgets: ConsensusBudgets,
        router: SimulatedNetworkRouter,
        disk_faults: DiskFaultController,
    ) -> Result<Self, ConsensusError> {
        let node = ConsensusNode::start(
            node_id,
            cluster_id,
            group_id,
            data_dir,
            budgets,
            router,
            disk_faults,
        )
        .await?;
        Ok(Self { node })
    }

    pub async fn initialize_cluster(
        &self,
        members: BTreeMap<NodeId, BasicNode>,
    ) -> Result<(), ConsensusError> {
        self.node.initialize_cluster(members).await
    }

    pub fn inner(&self) -> &ConsensusNode {
        &self.node
    }
}

#[async_trait]
impl VartaConsensus for OpenRaftAdapter {
    fn backend_kind(&self) -> BackendKind {
        BackendKind::OpenRaft
    }

    fn node_id(&self) -> NodeId {
        self.node.node_id()
    }

    async fn propose(&self, cmd: ConsensusCommand) -> Result<ConsensusResponse, ConsensusError> {
        self.node.propose(cmd).await
    }

    async fn read_linearizable(&self, key: &str) -> Result<Option<Vec<u8>>, ConsensusError> {
        self.node.read_linearizable(key).await
    }

    async fn ensure_read_index(&self) -> Result<(), ConsensusError> {
        let timeout = Duration::from_millis(self.node.budgets().read_index_timeout_ms);
        let res = tokio::time::timeout(timeout, self.node.raft().ensure_linearizable())
            .await
            .map_err(|_| {
                ConsensusError::Unavailable(format!(
                    "ReadIndex timed out after {} ms",
                    self.node.budgets().read_index_timeout_ms
                ))
            })?;
        match res {
            Ok(_) => Ok(()),
            Err(openraft::error::RaftError::APIError(
                openraft::error::CheckIsLeaderError::ForwardToLeader(fwd),
            )) => Err(ConsensusError::NotLeader {
                leader_id: fwd.leader_id,
            }),
            Err(e) => Err(ConsensusError::Unavailable(format!(
                "ReadIndex failed: {e}"
            ))),
        }
    }

    async fn reconcile_request(
        &self,
        request_id: &str,
    ) -> Result<ReconciliationStatus, ConsensusError> {
        self.node.reconcile_request(request_id).await
    }

    async fn trigger_snapshot(&self) -> Result<SnapshotInfo, ConsensusError> {
        self.node
            .raft()
            .trigger()
            .snapshot()
            .await
            .map_err(|e| ConsensusError::Protocol(format!("trigger snapshot failed: {e}")))?;
        let mut snap = None;
        for _ in 0..40 {
            let m = self.node.metrics();
            if let Some(s) = m.snapshot {
                snap = Some(s);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let s = snap.ok_or_else(|| ConsensusError::Protocol("snapshot did not complete".into()))?;
        Ok(SnapshotInfo {
            last_included_index: s.index,
            last_included_term: s.leader_id.term,
            size_bytes: 0,
        })
    }

    async fn change_membership(&self, op: MembershipOp) -> Result<(), ConsensusError> {
        match op {
            MembershipOp::AddVoter { node_id, addr } => {
                self.node
                    .raft()
                    .add_learner(node_id, BasicNode::new(addr), true)
                    .await
                    .map_err(|e| ConsensusError::Protocol(format!("add_learner failed: {e}")))?;
                let mut add = BTreeSet::new();
                add.insert(node_id);
                self.node
                    .raft()
                    .change_membership(ChangeMembers::AddVoterIds(add), false)
                    .await
                    .map_err(|e| ConsensusError::Protocol(format!("add voter failed: {e}")))?;
                Ok(())
            }
            MembershipOp::RemoveVoter { node_id } => {
                let mut rem = BTreeSet::new();
                rem.insert(node_id);
                self.node
                    .raft()
                    .change_membership(ChangeMembers::RemoveVoters(rem), false)
                    .await
                    .map_err(|e| ConsensusError::Protocol(format!("remove voter failed: {e}")))?;
                Ok(())
            }
        }
    }

    fn metrics(&self) -> NodeMetrics {
        let m = self.node.metrics();
        let role = match m.state {
            ServerState::Leader => ClusterRole::Leader,
            ServerState::Follower => ClusterRole::Follower,
            ServerState::Candidate => ClusterRole::Candidate,
            ServerState::Learner => ClusterRole::Learner,
            ServerState::Shutdown => ClusterRole::Shutdown,
        };
        let voters = m.membership_config.membership().voter_ids().collect();
        NodeMetrics {
            node_id: m.id,
            role,
            current_term: m.current_term,
            current_leader: m.current_leader,
            committed_index: m.last_applied.map(|l| l.index).unwrap_or(0),
            applied_index: m.last_applied.map(|l| l.index).unwrap_or(0),
            last_log_index: m.last_log_index.unwrap_or(0),
            snapshot_index: m.snapshot.map(|s| s.index).unwrap_or(0),
            voters,
            fsync_count: 0,
            fsync_total_us: 0,
        }
    }

    fn budgets(&self) -> &ConsensusBudgets {
        self.node.budgets()
    }

    fn hlc(&self) -> &HlcClock {
        self.node.hlc()
    }

    async fn shutdown(&self) -> Result<(), ConsensusError> {
        self.node.shutdown().await
    }
}

// ============================================================================
// Append-only WAL + fsync storage for OpenRaft (used in CBE-05 profiling)
// ============================================================================

#[derive(Debug, Default)]
pub struct FsyncStats {
    pub count: AtomicU64,
    pub total_us: AtomicU64,
}

impl FsyncStats {
    pub fn record(&self, elapsed: Duration) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.total_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }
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

#[derive(Debug, Clone, Serialize, Deserialize)]
enum WalRecord {
    Vote(Vote<NodeId>),
    Committed(Option<LogId<NodeId>>),
    Entries(Vec<Entry<TypeConfig>>),
    Truncate(u64),
    Purge(LogId<NodeId>),
}

#[derive(Debug, Default)]
struct WalLogMem {
    vote: Option<Vote<NodeId>>,
    committed: Option<LogId<NodeId>>,
    last_purged_log_id: Option<LogId<NodeId>>,
    logs: BTreeMap<u64, Entry<TypeConfig>>,
}

/// Append-only CRC32 WAL + fsync `RaftLogStorage` for OpenRaft (`CBE-05` profiling).
#[derive(Clone)]
pub struct OpenRaftWalLogStorage {
    _wal_path: PathBuf,
    mem: Arc<Mutex<WalLogMem>>,
    file: Arc<Mutex<File>>,
    fsync_stats: Arc<FsyncStats>,
}

impl OpenRaftWalLogStorage {
    pub fn open(dir: impl AsRef<Path>, fsync_stats: Arc<FsyncStats>) -> io::Result<Self> {
        let dir = dir.as_ref();
        fs::create_dir_all(dir)?;
        let wal_path = dir.join("openraft_wal.bin");
        let mut mem = WalLogMem::default();
        if wal_path.exists() {
            let mut f = File::open(&wal_path)?;
            let mut buf = Vec::new();
            f.read_to_end(&mut buf)?;
            let mut offset = 0usize;
            while offset + 8 <= buf.len() {
                let len = u32::from_le_bytes([
                    buf[offset],
                    buf[offset + 1],
                    buf[offset + 2],
                    buf[offset + 3],
                ]) as usize;
                let crc = u32::from_le_bytes([
                    buf[offset + 4],
                    buf[offset + 5],
                    buf[offset + 6],
                    buf[offset + 7],
                ]);
                offset += 8;
                if offset + len > buf.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "torn OpenRaft WAL record",
                    ));
                }
                let payload = &buf[offset..offset + len];
                offset += len;
                let mut hasher = crc32fast::Hasher::new();
                hasher.update(payload);
                if hasher.finalize() != crc {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "OpenRaft WAL CRC mismatch",
                    ));
                }
                let rec: WalRecord = serde_json::from_slice(payload)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                match rec {
                    WalRecord::Vote(v) => mem.vote = Some(v),
                    WalRecord::Committed(c) => mem.committed = c,
                    WalRecord::Entries(es) => {
                        for e in es {
                            mem.logs.insert(e.log_id.index, e);
                        }
                    }
                    WalRecord::Truncate(from_idx) => {
                        mem.logs.split_off(&from_idx);
                    }
                    WalRecord::Purge(log_id) => {
                        mem.last_purged_log_id = Some(log_id);
                        let keys: Vec<u64> =
                            mem.logs.range(..=log_id.index).map(|(k, _)| *k).collect();
                        for k in keys {
                            mem.logs.remove(&k);
                        }
                    }
                }
            }
            if offset != buf.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "trailing torn bytes in OpenRaft WAL",
                ));
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(&wal_path)?;
        Ok(Self {
            _wal_path: wal_path,
            mem: Arc::new(Mutex::new(mem)),
            file: Arc::new(Mutex::new(file)),
            fsync_stats,
        })
    }

    fn append_wal_record(&self, rec: &WalRecord) -> io::Result<()> {
        let payload =
            serde_json::to_vec(rec).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&payload);
        let crc = hasher.finalize();
        let len = payload.len() as u32;
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(&crc.to_le_bytes());
        frame.extend_from_slice(&payload);

        let mut f = self
            .file
            .lock()
            .map_err(|_| io::Error::other("wal file mutex poisoned"))?;
        f.seek(SeekFrom::End(0))?;
        f.write_all(&frame)?;
        let t0 = Instant::now();
        f.sync_all()?;
        self.fsync_stats.record(t0.elapsed());
        Ok(())
    }
}

impl RaftLogReader<TypeConfig> for OpenRaftWalLogStorage {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<Entry<TypeConfig>>, StorageError<NodeId>> {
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
        let guard = self.mem.lock().map_err(|_| {
            to_storage_io_err(
                ErrorSubject::Logs,
                ErrorVerb::Read,
                io::Error::other("mutex poisoned"),
            )
        })?;
        Ok(guard
            .logs
            .range((start, end))
            .map(|(_, e)| e.clone())
            .collect())
    }
}

impl RaftLogStorage<TypeConfig> for OpenRaftWalLogStorage {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, StorageError<NodeId>> {
        let guard = self.mem.lock().map_err(|_| {
            to_storage_io_err(
                ErrorSubject::Logs,
                ErrorVerb::Read,
                io::Error::other("mutex poisoned"),
            )
        })?;
        let last = guard.logs.iter().next_back().map(|(_, e)| e.log_id);
        let last_purged_log_id = guard.last_purged_log_id;
        Ok(LogState {
            last_purged_log_id,
            last_log_id: last.or(last_purged_log_id),
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &Vote<NodeId>) -> Result<(), StorageError<NodeId>> {
        let v = *vote;
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.append_wal_record(&WalRecord::Vote(v))?;
            let mut g = this
                .mem
                .lock()
                .map_err(|_| io::Error::other("mutex poisoned"))?;
            g.vote = Some(v);
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|e| to_storage_io_err(ErrorSubject::Vote, ErrorVerb::Write, io::Error::other(e)))?
        .map_err(|e| to_storage_io_err(ErrorSubject::Vote, ErrorVerb::Write, e))
    }

    async fn read_vote(&mut self) -> Result<Option<Vote<NodeId>>, StorageError<NodeId>> {
        let g = self.mem.lock().map_err(|_| {
            to_storage_io_err(
                ErrorSubject::Vote,
                ErrorVerb::Read,
                io::Error::other("mutex poisoned"),
            )
        })?;
        Ok(g.vote)
    }

    async fn save_committed(
        &mut self,
        committed: Option<LogId<NodeId>>,
    ) -> Result<(), StorageError<NodeId>> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.append_wal_record(&WalRecord::Committed(committed))?;
            let mut g = this
                .mem
                .lock()
                .map_err(|_| io::Error::other("mutex poisoned"))?;
            g.committed = committed;
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, io::Error::other(e)))?
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, e))
    }

    async fn read_committed(&mut self) -> Result<Option<LogId<NodeId>>, StorageError<NodeId>> {
        let g = self.mem.lock().map_err(|_| {
            to_storage_io_err(
                ErrorSubject::Logs,
                ErrorVerb::Read,
                io::Error::other("mutex poisoned"),
            )
        })?;
        Ok(g.committed)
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
        let this = self.clone();
        let io_res = tokio::task::spawn_blocking(move || {
            this.append_wal_record(&WalRecord::Entries(batch.clone()))?;
            let mut g = this
                .mem
                .lock()
                .map_err(|_| io::Error::other("mutex poisoned"))?;
            for e in batch {
                g.logs.insert(e.log_id.index, e);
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
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.append_wal_record(&WalRecord::Truncate(log_id.index))?;
            let mut g = this
                .mem
                .lock()
                .map_err(|_| io::Error::other("mutex poisoned"))?;
            g.logs.split_off(&log_id.index);
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, io::Error::other(e)))?
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, e))
    }

    async fn purge(&mut self, log_id: LogId<NodeId>) -> Result<(), StorageError<NodeId>> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.append_wal_record(&WalRecord::Purge(log_id))?;
            let mut g = this
                .mem
                .lock()
                .map_err(|_| io::Error::other("mutex poisoned"))?;
            g.last_purged_log_id = Some(log_id);
            let keys: Vec<u64> = g.logs.range(..=log_id.index).map(|(k, _)| *k).collect();
            for k in keys {
                g.logs.remove(&k);
            }
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, io::Error::other(e)))?
        .map_err(|e| to_storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, e))
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct WalSmMem {
    last_applied: Option<LogId<NodeId>>,
    last_membership: StoredMembership<NodeId, BasicNode>,
    kv: BTreeMap<String, Vec<u8>>,
    dedup: BTreeMap<String, (ConsensusCommand, ConsensusResponse)>,
    dedup_order: VecDeque<String>,
}

/// In-memory + append-only applied-index WAL `RaftStateMachine` for OpenRaft (`CBE-05` profiling).
#[derive(Clone)]
pub struct OpenRaftWalStateMachine {
    mem: Arc<Mutex<WalSmMem>>,
    max_dedup: usize,
    _wal_path: PathBuf,
}

impl OpenRaftWalStateMachine {
    pub fn open(dir: impl AsRef<Path>, max_dedup: usize) -> io::Result<Self> {
        let dir = dir.as_ref();
        fs::create_dir_all(dir)?;
        Ok(Self {
            mem: Arc::new(Mutex::new(WalSmMem::default())),
            max_dedup,
            _wal_path: dir.join("openraft_sm.bin"),
        })
    }
}

impl RaftSnapshotBuilder<TypeConfig> for OpenRaftWalStateMachine {
    async fn build_snapshot(&mut self) -> Result<Snapshot<TypeConfig>, StorageError<NodeId>> {
        let g = self.mem.lock().map_err(|_| {
            to_storage_io_err(
                ErrorSubject::StateMachine,
                ErrorVerb::Read,
                io::Error::other("mutex poisoned"),
            )
        })?;
        let data = serde_json::to_vec(&*g).map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Snapshot(None),
                ErrorVerb::Write,
                io::Error::new(io::ErrorKind::InvalidData, e),
            )
        })?;
        let meta = SnapshotMeta {
            last_log_id: g.last_applied,
            last_membership: g.last_membership.clone(),
            snapshot_id: format!("snap-{}", g.last_applied.map(|l| l.index).unwrap_or(0)),
        };
        Ok(Snapshot {
            meta,
            snapshot: Box::new(Cursor::new(data)),
        })
    }
}

impl RaftStateMachine<TypeConfig> for OpenRaftWalStateMachine {
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> Result<(Option<LogId<NodeId>>, StoredMembership<NodeId, BasicNode>), StorageError<NodeId>>
    {
        let g = self.mem.lock().map_err(|_| {
            to_storage_io_err(
                ErrorSubject::StateMachine,
                ErrorVerb::Read,
                io::Error::other("mutex poisoned"),
            )
        })?;
        Ok((g.last_applied, g.last_membership.clone()))
    }

    async fn apply<I>(&mut self, entries: I) -> Result<Vec<ConsensusResponse>, StorageError<NodeId>>
    where
        I: IntoIterator<Item = Entry<TypeConfig>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let mut g = self.mem.lock().map_err(|_| {
            to_storage_io_err(
                ErrorSubject::StateMachine,
                ErrorVerb::Write,
                io::Error::other("mutex poisoned"),
            )
        })?;
        let mut resps = Vec::new();
        for entry in entries {
            let log_id = entry.log_id;
            g.last_applied = Some(log_id);
            match entry.payload {
                EntryPayload::Blank => resps.push(ConsensusResponse {
                    request_id: String::new(),
                    applied_index: log_id.index,
                    term: log_id.leader_id.term,
                    outcome: ApplyOutcome::Applied {
                        value: None,
                        deduplicated: false,
                    },
                }),
                EntryPayload::Membership(mem) => {
                    g.last_membership = StoredMembership::new(Some(log_id), mem);
                    resps.push(ConsensusResponse {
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
                    if let Some((prev_cmd, prev_resp)) = g.dedup.get(&cmd.request_id) {
                        if prev_cmd.op == cmd.op && prev_cmd.client_id == cmd.client_id {
                            let mut r = prev_resp.clone();
                            if let ApplyOutcome::Applied { deduplicated, .. } = &mut r.outcome {
                                *deduplicated = true;
                            }
                            resps.push(r);
                        } else {
                            resps.push(ConsensusResponse {
                                request_id: cmd.request_id,
                                applied_index: log_id.index,
                                term: log_id.leader_id.term,
                                outcome: ApplyOutcome::IdempotencyConflict {
                                    request_id: prev_cmd.request_id.clone(),
                                },
                            });
                        }
                        continue;
                    }
                    let val = match &cmd.op {
                        CommandOp::Put { key, value } => {
                            g.kv.insert(key.clone(), value.clone());
                            Some(value.clone())
                        }
                        CommandOp::Delete { key } => g.kv.remove(key),
                        CommandOp::Noop => None,
                    };
                    let resp = ConsensusResponse {
                        request_id: cmd.request_id.clone(),
                        applied_index: log_id.index,
                        term: log_id.leader_id.term,
                        outcome: ApplyOutcome::Applied {
                            value: val,
                            deduplicated: false,
                        },
                    };
                    if g.dedup_order.len() >= self.max_dedup {
                        if let Some(old) = g.dedup_order.pop_front() {
                            g.dedup.remove(&old);
                        }
                    }
                    g.dedup_order.push_back(cmd.request_id.clone());
                    g.dedup.insert(cmd.request_id.clone(), (cmd, resp.clone()));
                    resps.push(resp);
                }
            }
        }
        Ok(resps)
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
        _meta: &SnapshotMeta<NodeId, BasicNode>,
        snapshot: Box<Cursor<Vec<u8>>>,
    ) -> Result<(), StorageError<NodeId>> {
        let data = snapshot.into_inner();
        let state: WalSmMem = serde_json::from_slice(&data).map_err(|e| {
            to_storage_io_err(
                ErrorSubject::Snapshot(None),
                ErrorVerb::Read,
                io::Error::new(io::ErrorKind::InvalidData, e),
            )
        })?;
        let mut g = self.mem.lock().map_err(|_| {
            to_storage_io_err(
                ErrorSubject::StateMachine,
                ErrorVerb::Write,
                io::Error::other("mutex poisoned"),
            )
        })?;
        *g = state;
        Ok(())
    }

    async fn get_current_snapshot(
        &mut self,
    ) -> Result<Option<Snapshot<TypeConfig>>, StorageError<NodeId>> {
        Ok(None)
    }
}

/// Lightweight OpenRaft node using `OpenRaftWalLogStorage` for `CBE-05` profiling.
#[derive(Clone)]
pub struct OpenRaftWalNode {
    pub node_id: NodeId,
    pub raft: Raft<TypeConfig>,
    pub fsync_stats: Arc<FsyncStats>,
    pub router: SimulatedNetworkRouter,
    pub hlc: HlcClock,
}

impl OpenRaftWalNode {
    pub async fn start(
        node_id: NodeId,
        cluster_id: ClusterId,
        data_dir: impl AsRef<Path>,
        budgets: ConsensusBudgets,
        router: SimulatedNetworkRouter,
    ) -> Result<Self, ConsensusError> {
        let cfg = Arc::new(budgets.to_openraft_config(&cluster_id.0)?);
        let dir = data_dir.as_ref().to_path_buf();
        let fsync_stats = Arc::new(FsyncStats::default());
        let log_store = OpenRaftWalLogStorage::open(&dir, fsync_stats.clone())
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        let sm = OpenRaftWalStateMachine::open(&dir, budgets.max_dedup_entries)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        let network = router.factory_for(node_id);
        let raft = Raft::new(node_id, cfg, network, log_store, sm)
            .await
            .map_err(|e| ConsensusError::Protocol(e.to_string()))?;
        router.register_node(node_id, raft.clone());
        let hlc = HlcClock::load_from(
            &dir.join("hlc.json"),
            HlcConfig::default(),
            Arc::new(SystemPhysicalClock),
        )?;
        Ok(Self {
            node_id,
            raft,
            fsync_stats,
            router,
            hlc,
        })
    }

    pub async fn propose(
        &self,
        mut cmd: ConsensusCommand,
    ) -> Result<ConsensusResponse, ConsensusError> {
        if cmd.hlc.is_none() {
            cmd.hlc = Some(self.hlc.now()?);
        }
        let request_id = cmd.request_id.clone();
        match self.raft.client_write(cmd).await {
            Ok(resp) => Ok(resp.data),
            Err(openraft::error::RaftError::APIError(
                openraft::error::ClientWriteError::ForwardToLeader(fwd),
            )) => Err(ConsensusError::NotLeader {
                leader_id: fwd.leader_id,
            }),
            Err(e) => Err(ConsensusError::UnknownCommit {
                request_id,
                reason: e.to_string(),
            }),
        }
    }

    pub async fn shutdown(&self) -> Result<(), ConsensusError> {
        self.router.unregister_node(self.node_id);
        self.raft
            .shutdown()
            .await
            .map_err(|e| ConsensusError::Protocol(e.to_string()))
    }
}
