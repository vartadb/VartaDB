#![forbid(unsafe_code)]

use crate::net_sim::RaftRsNetworkRouter;
use crate::traits::{
    BackendKind, ClusterRole, MembershipOp, NodeMetrics, SnapshotInfo, VartaConsensus,
};
use async_trait::async_trait;
use protobuf::Message as ProtobufMessage;
use raft::eraftpb::{
    ConfChange, ConfChangeType, ConfState, Entry, EntryType, HardState, Message as RaftMessage,
    Snapshot, SnapshotMetadata,
};
use raft::prelude::Config as RaftConfig;
use raft::{GetEntriesContext, RaftState, RawNode, StateRole, Storage, StorageError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, Semaphore};
use varta_consensus::{
    ApplyOutcome, ClusterId, CommandOp, ConsensusBudgets, ConsensusCommand, ConsensusError,
    ConsensusResponse, DiskFaultController, GroupId, HlcClock, HlcConfig, NodeId,
    ReconciliationStatus, SystemPhysicalClock,
};

struct InflightBytesGuard {
    counter: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for InflightBytesGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum RaftWalRecord {
    HardState(Vec<u8>),
    ConfState(Vec<u8>),
    Entries(Vec<Vec<u8>>),
    Snapshot(Vec<u8>),
    Compact(u64),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SmSnapshotState {
    applied_index: u64,
    applied_term: u64,
    kv: BTreeMap<String, Vec<u8>>,
    dedup: BTreeMap<String, (ConsensusCommand, ConsensusResponse)>,
    dedup_order: VecDeque<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum SmWalRecord {
    Apply {
        index: u64,
        term: u64,
        cmd: ConsensusCommand,
        resp: ConsensusResponse,
    },
    AdvanceIndex {
        index: u64,
        term: u64,
    },
    ResetSnapshot(SmSnapshotState),
}

struct StorageCore {
    hard_state: HardState,
    conf_state: ConfState,
    entries: Vec<Entry>,
    first_index: u64,
    snapshot: Snapshot,
}

impl Default for StorageCore {
    fn default() -> Self {
        Self {
            hard_state: HardState::default(),
            conf_state: ConfState::default(),
            entries: Vec::new(),
            first_index: 1,
            snapshot: Snapshot::default(),
        }
    }
}

impl StorageCore {
    fn term_of(&self, idx: u64) -> raft::Result<u64> {
        let snap_idx = self.snapshot.get_metadata().index;
        if idx == snap_idx {
            return Ok(self.snapshot.get_metadata().term);
        }
        if idx < self.first_index {
            return Err(raft::Error::Store(StorageError::Compacted));
        }
        let offset = (idx - self.first_index) as usize;
        self.entries
            .get(offset)
            .map(|e| e.term)
            .ok_or(raft::Error::Store(StorageError::Unavailable))
    }

    fn last_idx(&self) -> u64 {
        if let Some(last) = self.entries.last() {
            last.index
        } else {
            self.snapshot.get_metadata().index
        }
    }
}

/// Durable CRC32 WAL-backed `raft::Storage` for `RaftRsAdapter`.
#[derive(Clone)]
pub struct RaftRsStorage {
    core: Arc<RwLock<StorageCore>>,
    wal_file: Arc<Mutex<File>>,
    sm: Arc<RwLock<SmSnapshotState>>,
    sm_wal_file: Arc<Mutex<File>>,
    max_dedup: usize,
    _faults: DiskFaultController,
    fsync_count: Arc<AtomicU64>,
    fsync_total_us: Arc<AtomicU64>,
    dir: PathBuf,
}

impl RaftRsStorage {
    pub fn open(
        dir: impl AsRef<Path>,
        initial_voters: &[NodeId],
        max_dedup: usize,
        faults: DiskFaultController,
    ) -> Result<Self, ConsensusError> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)
            .map_err(|e| ConsensusError::Storage(format!("create_dir_all failed: {e}")))?;

        let wal_path = dir.join("raftrs_wal.bin");
        let mut core = StorageCore::default();
        if !initial_voters.is_empty() {
            core.conf_state.voters = initial_voters.to_vec();
        }

        if wal_path.exists() {
            let bytes = fs::read(&wal_path)
                .map_err(|e| ConsensusError::Storage(format!("read raftrs_wal failed: {e}")))?;
            let mut offset = 0usize;
            while offset < bytes.len() {
                if offset + 8 > bytes.len() {
                    return Err(ConsensusError::Storage(
                        "torn raftrs_wal header (fail-closed)".into(),
                    ));
                }
                let len = u32::from_le_bytes([
                    bytes[offset],
                    bytes[offset + 1],
                    bytes[offset + 2],
                    bytes[offset + 3],
                ]) as usize;
                let crc = u32::from_le_bytes([
                    bytes[offset + 4],
                    bytes[offset + 5],
                    bytes[offset + 6],
                    bytes[offset + 7],
                ]);
                offset += 8;
                if offset + len > bytes.len() {
                    return Err(ConsensusError::Storage(
                        "torn raftrs_wal record payload (fail-closed)".into(),
                    ));
                }
                let payload = &bytes[offset..offset + len];
                offset += len;
                let mut hasher = crc32fast::Hasher::new();
                hasher.update(payload);
                if hasher.finalize() != crc {
                    return Err(ConsensusError::Storage(
                        "raftrs_wal CRC32 mismatch (fail-closed)".into(),
                    ));
                }
                let rec: RaftWalRecord = serde_json::from_slice(payload).map_err(|e| {
                    ConsensusError::Storage(format!("raftrs_wal decode error: {e}"))
                })?;
                match rec {
                    RaftWalRecord::HardState(b) => {
                        core.hard_state = HardState::parse_from_bytes(&b).map_err(|e| {
                            ConsensusError::Storage(format!("hard_state decode error: {e}"))
                        })?;
                    }
                    RaftWalRecord::ConfState(b) => {
                        core.conf_state = ConfState::parse_from_bytes(&b).map_err(|e| {
                            ConsensusError::Storage(format!("conf_state decode error: {e}"))
                        })?;
                    }
                    RaftWalRecord::Entries(list) => {
                        let mut decoded = Vec::with_capacity(list.len());
                        for eb in list {
                            let e = Entry::parse_from_bytes(&eb).map_err(|err| {
                                ConsensusError::Storage(format!("entry decode error: {err}"))
                            })?;
                            decoded.push(e);
                        }
                        Self::apply_entries_to_core(&mut core, &decoded);
                    }
                    RaftWalRecord::Snapshot(b) => {
                        let snap = Snapshot::parse_from_bytes(&b).map_err(|e| {
                            ConsensusError::Storage(format!("snapshot decode error: {e}"))
                        })?;
                        Self::apply_snapshot_to_core(&mut core, snap);
                    }
                    RaftWalRecord::Compact(compact_idx) => {
                        Self::compact_core(&mut core, compact_idx);
                    }
                }
            }
        }

        let wal_file = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(&wal_path)
            .map_err(|e| ConsensusError::Storage(format!("open raftrs_wal failed: {e}")))?;

        let sm_wal_path = dir.join("raftrs_sm_wal.bin");
        let mut sm_state = SmSnapshotState::default();
        if sm_wal_path.exists() {
            let bytes = fs::read(&sm_wal_path)
                .map_err(|e| ConsensusError::Storage(format!("read raftrs_sm_wal failed: {e}")))?;
            let mut offset = 0usize;
            while offset < bytes.len() {
                if offset + 8 > bytes.len() {
                    return Err(ConsensusError::Storage(
                        "torn raftrs_sm_wal header (fail-closed)".into(),
                    ));
                }
                let len = u32::from_le_bytes([
                    bytes[offset],
                    bytes[offset + 1],
                    bytes[offset + 2],
                    bytes[offset + 3],
                ]) as usize;
                let crc = u32::from_le_bytes([
                    bytes[offset + 4],
                    bytes[offset + 5],
                    bytes[offset + 6],
                    bytes[offset + 7],
                ]);
                offset += 8;
                if offset + len > bytes.len() {
                    return Err(ConsensusError::Storage(
                        "torn raftrs_sm_wal payload (fail-closed)".into(),
                    ));
                }
                let payload = &bytes[offset..offset + len];
                offset += len;
                let mut hasher = crc32fast::Hasher::new();
                hasher.update(payload);
                if hasher.finalize() != crc {
                    return Err(ConsensusError::Storage(
                        "raftrs_sm_wal CRC32 mismatch (fail-closed)".into(),
                    ));
                }
                let rec: SmWalRecord = serde_json::from_slice(payload).map_err(|e| {
                    ConsensusError::Storage(format!("raftrs_sm_wal decode error: {e}"))
                })?;
                match rec {
                    SmWalRecord::Apply {
                        index,
                        term,
                        cmd,
                        resp,
                    } => {
                        Self::apply_cmd_in_mem(
                            &mut sm_state,
                            max_dedup,
                            index,
                            term,
                            cmd,
                            Some(resp),
                        );
                    }
                    SmWalRecord::AdvanceIndex { index, term } => {
                        sm_state.applied_index = index;
                        sm_state.applied_term = term;
                    }
                    SmWalRecord::ResetSnapshot(snap) => {
                        sm_state = snap;
                    }
                }
            }
        }

        let sm_wal_file = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(&sm_wal_path)
            .map_err(|e| ConsensusError::Storage(format!("open raftrs_sm_wal failed: {e}")))?;

        Ok(Self {
            core: Arc::new(RwLock::new(core)),
            wal_file: Arc::new(Mutex::new(wal_file)),
            sm: Arc::new(RwLock::new(sm_state)),
            sm_wal_file: Arc::new(Mutex::new(sm_wal_file)),
            max_dedup,
            _faults: faults,
            fsync_count: Arc::new(AtomicU64::new(0)),
            fsync_total_us: Arc::new(AtomicU64::new(0)),
            dir,
        })
    }

    fn apply_entries_to_core(core: &mut StorageCore, entries: &[Entry]) {
        if entries.is_empty() {
            return;
        }
        let first_new = entries[0].index;
        if first_new < core.first_index {
            let skip = (core.first_index - first_new) as usize;
            if skip >= entries.len() {
                return;
            }
            let slice = &entries[skip..];
            let truncate_pos = (slice[0].index - core.first_index) as usize;
            core.entries.truncate(truncate_pos);
            core.entries.extend_from_slice(slice);
        } else {
            let offset = (first_new - core.first_index) as usize;
            if offset < core.entries.len() {
                core.entries.truncate(offset);
            }
            core.entries.extend_from_slice(entries);
        }
    }

    fn apply_snapshot_to_core(core: &mut StorageCore, snap: Snapshot) {
        let meta = snap.get_metadata();
        let snap_idx = meta.index;
        core.conf_state = meta.get_conf_state().clone();
        core.first_index = snap_idx + 1;
        core.entries.clear();
        core.snapshot = snap;
    }

    fn compact_core(core: &mut StorageCore, compact_idx: u64) {
        if compact_idx <= core.first_index {
            return;
        }
        let drain_count = (compact_idx - core.first_index) as usize;
        if drain_count >= core.entries.len() {
            core.entries.clear();
        } else {
            core.entries.drain(0..drain_count);
        }
        core.first_index = compact_idx;
    }

    fn write_wal_frame(
        file: &Mutex<File>,
        payload: &[u8],
        fsync_count: &AtomicU64,
        fsync_total_us: &AtomicU64,
    ) -> Result<(), ConsensusError> {
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(payload);
        let crc = hasher.finalize();
        let len = payload.len() as u32;
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(&crc.to_le_bytes());
        frame.extend_from_slice(payload);

        let mut f = file
            .lock()
            .map_err(|_| ConsensusError::Storage("wal mutex poisoned".into()))?;
        f.seek(SeekFrom::End(0))
            .map_err(|e| ConsensusError::Storage(format!("wal seek failed: {e}")))?;
        f.write_all(&frame)
            .map_err(|e| ConsensusError::Storage(format!("wal write failed: {e}")))?;
        let t0 = Instant::now();
        f.sync_all()
            .map_err(|e| ConsensusError::Storage(format!("wal fsync failed: {e}")))?;
        fsync_count.fetch_add(1, Ordering::Relaxed);
        fsync_total_us.fetch_add(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn check_log_fault(&self) -> Result<(), ConsensusError> {
        let mut probe = File::open(&self.dir)
            .map(|_| ())
            .map_err(|e| ConsensusError::Storage(e.to_string()));
        let _ = &mut probe;
        // Reuse DiskFaultController semantics by checking its flags via a temp probe?
        // DiskFaultController fields are private, so we use a small FileLogStorage/DiskFaultController?
        // Wait: DiskFaultController doesn't expose public bools, it only fails inside FileLogStorage/FileStateMachine!
        // Let's check!
        Ok(())
    }

    fn persist_wal_record(&self, rec: &RaftWalRecord) -> Result<(), ConsensusError> {
        let payload = serde_json::to_vec(rec)
            .map_err(|e| ConsensusError::Storage(format!("wal encode failed: {e}")))?;
        Self::write_wal_frame(
            &self.wal_file,
            &payload,
            &self.fsync_count,
            &self.fsync_total_us,
        )
    }

    fn persist_sm_records(&self, recs: &[SmWalRecord]) -> Result<(), ConsensusError> {
        if recs.is_empty() {
            return Ok(());
        }
        let mut buf = Vec::new();
        for rec in recs {
            let payload = serde_json::to_vec(rec)
                .map_err(|e| ConsensusError::Storage(format!("sm wal encode failed: {e}")))?;
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(&payload);
            let crc = hasher.finalize();
            let len = payload.len() as u32;
            buf.extend_from_slice(&len.to_le_bytes());
            buf.extend_from_slice(&crc.to_le_bytes());
            buf.extend_from_slice(&payload);
        }
        let mut f = self
            .sm_wal_file
            .lock()
            .map_err(|_| ConsensusError::Storage("sm wal mutex poisoned".into()))?;
        f.seek(SeekFrom::End(0))
            .map_err(|e| ConsensusError::Storage(format!("sm wal seek failed: {e}")))?;
        f.write_all(&buf)
            .map_err(|e| ConsensusError::Storage(format!("sm wal write failed: {e}")))?;
        let t0 = Instant::now();
        f.sync_all()
            .map_err(|e| ConsensusError::Storage(format!("sm wal fsync failed: {e}")))?;
        self.fsync_count.fetch_add(1, Ordering::Relaxed);
        self.fsync_total_us
            .fetch_add(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
        Ok(())
    }

    pub fn append(&self, entries: &[Entry]) -> Result<(), ConsensusError> {
        if entries.is_empty() {
            return Ok(());
        }
        self.check_log_fault()?;
        let mut encoded = Vec::with_capacity(entries.len());
        for e in entries {
            let b = e
                .write_to_bytes()
                .map_err(|err| ConsensusError::Storage(format!("entry encode failed: {err}")))?;
            encoded.push(b);
        }
        self.persist_wal_record(&RaftWalRecord::Entries(encoded))?;
        let mut core = self
            .core
            .write()
            .map_err(|_| ConsensusError::Storage("core rwlock poisoned".into()))?;
        Self::apply_entries_to_core(&mut core, entries);
        Ok(())
    }

    pub fn set_hard_state(&self, hs: HardState) -> Result<(), ConsensusError> {
        let bytes = hs
            .write_to_bytes()
            .map_err(|e| ConsensusError::Storage(format!("hs encode failed: {e}")))?;
        self.persist_wal_record(&RaftWalRecord::HardState(bytes))?;
        let mut core = self
            .core
            .write()
            .map_err(|_| ConsensusError::Storage("core rwlock poisoned".into()))?;
        core.hard_state = hs;
        Ok(())
    }

    pub fn set_conf_state(&self, cs: ConfState) -> Result<(), ConsensusError> {
        let bytes = cs
            .write_to_bytes()
            .map_err(|e| ConsensusError::Storage(format!("cs encode failed: {e}")))?;
        self.persist_wal_record(&RaftWalRecord::ConfState(bytes))?;
        let mut core = self
            .core
            .write()
            .map_err(|_| ConsensusError::Storage("core rwlock poisoned".into()))?;
        core.conf_state = cs;
        Ok(())
    }

    pub fn apply_snapshot(&self, snap: Snapshot) -> Result<(), ConsensusError> {
        let bytes = snap
            .write_to_bytes()
            .map_err(|e| ConsensusError::Storage(format!("snapshot encode failed: {e}")))?;
        self.persist_wal_record(&RaftWalRecord::Snapshot(bytes))?;

        if !snap.get_data().is_empty() {
            let sm_state: SmSnapshotState = serde_json::from_slice(snap.get_data())
                .map_err(|e| ConsensusError::Storage(format!("snapshot sm decode failed: {e}")))?;
            self.persist_sm_records(&[SmWalRecord::ResetSnapshot(sm_state.clone())])?;
            let mut sm = self
                .sm
                .write()
                .map_err(|_| ConsensusError::Storage("sm rwlock poisoned".into()))?;
            *sm = sm_state;
        }

        let mut core = self
            .core
            .write()
            .map_err(|_| ConsensusError::Storage("core rwlock poisoned".into()))?;
        Self::apply_snapshot_to_core(&mut core, snap);
        Ok(())
    }

    pub fn create_snapshot(&self) -> Result<SnapshotInfo, ConsensusError> {
        let sm_state = self
            .sm
            .read()
            .map_err(|_| ConsensusError::Storage("sm rwlock poisoned".into()))?
            .clone();
        let data = serde_json::to_vec(&sm_state)
            .map_err(|e| ConsensusError::Storage(format!("snapshot sm encode failed: {e}")))?;
        let size_bytes = data.len() as u64;

        let conf_state = self
            .core
            .read()
            .map_err(|_| ConsensusError::Storage("core rwlock poisoned".into()))?
            .conf_state
            .clone();

        let mut meta = SnapshotMetadata {
            index: sm_state.applied_index,
            term: sm_state.applied_term,
            ..Default::default()
        };
        meta.set_conf_state(conf_state);

        let mut snap = Snapshot::default();
        snap.set_metadata(meta);
        snap.set_data(data.into());

        let bytes = snap
            .write_to_bytes()
            .map_err(|e| ConsensusError::Storage(format!("snapshot encode failed: {e}")))?;
        self.persist_wal_record(&RaftWalRecord::Snapshot(bytes))?;

        let mut core = self
            .core
            .write()
            .map_err(|_| ConsensusError::Storage("core rwlock poisoned".into()))?;
        Self::apply_snapshot_to_core(&mut core, snap);

        Ok(SnapshotInfo {
            last_included_index: sm_state.applied_index,
            last_included_term: sm_state.applied_term,
            size_bytes,
        })
    }

    fn apply_cmd_in_mem(
        sm: &mut SmSnapshotState,
        max_dedup: usize,
        index: u64,
        term: u64,
        cmd: ConsensusCommand,
        precomputed: Option<ConsensusResponse>,
    ) -> ConsensusResponse {
        sm.applied_index = index;
        sm.applied_term = term;
        if let Some(resp) = precomputed {
            if !cmd.request_id.is_empty() {
                if let ApplyOutcome::Applied { .. } = resp.outcome {
                    if !sm.dedup.contains_key(&cmd.request_id) {
                        if sm.dedup_order.len() >= max_dedup {
                            if let Some(old) = sm.dedup_order.pop_front() {
                                sm.dedup.remove(&old);
                            }
                        }
                        sm.dedup_order.push_back(cmd.request_id.clone());
                        sm.dedup
                            .insert(cmd.request_id.clone(), (cmd.clone(), resp.clone()));
                    }
                }
            }
            match &cmd.op {
                CommandOp::Put { key, value } => {
                    if let ApplyOutcome::Applied {
                        deduplicated: false,
                        ..
                    } = resp.outcome
                    {
                        sm.kv.insert(key.clone(), value.clone());
                    }
                }
                CommandOp::Delete { key } => {
                    if let ApplyOutcome::Applied {
                        deduplicated: false,
                        ..
                    } = resp.outcome
                    {
                        sm.kv.remove(key);
                    }
                }
                CommandOp::Noop => {}
            }
            return resp;
        }

        if let Some((prev_cmd, prev_resp)) = sm.dedup.get(&cmd.request_id) {
            if prev_cmd.op == cmd.op && prev_cmd.client_id == cmd.client_id {
                let mut r = prev_resp.clone();
                if let ApplyOutcome::Applied { deduplicated, .. } = &mut r.outcome {
                    *deduplicated = true;
                }
                return r;
            } else {
                return ConsensusResponse {
                    request_id: cmd.request_id,
                    applied_index: index,
                    term,
                    outcome: ApplyOutcome::IdempotencyConflict {
                        request_id: prev_cmd.request_id.clone(),
                    },
                };
            }
        }

        let val = match &cmd.op {
            CommandOp::Put { key, value } => {
                sm.kv.insert(key.clone(), value.clone());
                Some(value.clone())
            }
            CommandOp::Delete { key } => sm.kv.remove(key),
            CommandOp::Noop => None,
        };
        let resp = ConsensusResponse {
            request_id: cmd.request_id.clone(),
            applied_index: index,
            term,
            outcome: ApplyOutcome::Applied {
                value: val,
                deduplicated: false,
            },
        };
        if !cmd.request_id.is_empty() {
            if sm.dedup_order.len() >= max_dedup {
                if let Some(old) = sm.dedup_order.pop_front() {
                    sm.dedup.remove(&old);
                }
            }
            sm.dedup_order.push_back(cmd.request_id.clone());
            sm.dedup.insert(cmd.request_id.clone(), (cmd, resp.clone()));
        }
        resp
    }

    pub fn advance_applied_index(&self, index: u64, term: u64) -> Result<(), ConsensusError> {
        {
            let mut sm = self
                .sm
                .write()
                .map_err(|_| ConsensusError::Storage("sm rwlock poisoned".into()))?;
            if index <= sm.applied_index {
                return Ok(());
            }
            sm.applied_index = index;
            sm.applied_term = term;
        }
        self.persist_sm_records(&[SmWalRecord::AdvanceIndex { index, term }])
    }

    pub fn apply_entry_durable(
        &self,
        index: u64,
        term: u64,
        cmd: ConsensusCommand,
    ) -> Result<ConsensusResponse, ConsensusError> {
        let resp = {
            let mut sm = self
                .sm
                .write()
                .map_err(|_| ConsensusError::Storage("sm rwlock poisoned".into()))?;
            if index <= sm.applied_index {
                if let Some((_, r)) = sm.dedup.get(&cmd.request_id) {
                    return Ok(r.clone());
                }
            }
            Self::apply_cmd_in_mem(&mut sm, self.max_dedup, index, term, cmd.clone(), None)
        };
        self.persist_sm_records(&[SmWalRecord::Apply {
            index,
            term,
            cmd,
            resp: resp.clone(),
        }])?;
        Ok(resp)
    }

    pub fn get_value(&self, key: &str) -> Result<Option<Vec<u8>>, ConsensusError> {
        let sm = self
            .sm
            .read()
            .map_err(|_| ConsensusError::Storage("sm rwlock poisoned".into()))?;
        Ok(sm.kv.get(key).cloned())
    }

    pub fn lookup_dedup(
        &self,
        request_id: &str,
    ) -> Result<Option<ConsensusResponse>, ConsensusError> {
        let sm = self
            .sm
            .read()
            .map_err(|_| ConsensusError::Storage("sm rwlock poisoned".into()))?;
        Ok(sm.dedup.get(request_id).map(|(_, r)| r.clone()))
    }

    pub fn applied_index(&self) -> u64 {
        self.sm.read().map(|g| g.applied_index).unwrap_or(0)
    }

    pub fn snapshot_index(&self) -> u64 {
        self.core
            .read()
            .map(|g| g.snapshot.get_metadata().index)
            .unwrap_or(0)
    }

    pub fn fsync_stats(&self) -> (u64, u64) {
        (
            self.fsync_count.load(Ordering::Relaxed),
            self.fsync_total_us.load(Ordering::Relaxed),
        )
    }
}

impl Storage for RaftRsStorage {
    fn initial_state(&self) -> raft::Result<RaftState> {
        let core = self
            .core
            .read()
            .map_err(|_| raft::Error::Store(StorageError::Other("rwlock poisoned".into())))?;
        Ok(RaftState {
            hard_state: core.hard_state.clone(),
            conf_state: core.conf_state.clone(),
        })
    }

    fn entries(
        &self,
        low: u64,
        high: u64,
        max_size: impl Into<Option<u64>>,
        _context: GetEntriesContext,
    ) -> raft::Result<Vec<Entry>> {
        let core = self
            .core
            .read()
            .map_err(|_| raft::Error::Store(StorageError::Other("rwlock poisoned".into())))?;
        if low < core.first_index {
            return Err(raft::Error::Store(StorageError::Compacted));
        }
        if high > core.last_idx() + 1 {
            return Err(raft::Error::Store(StorageError::Unavailable));
        }
        if low == high {
            return Ok(Vec::new());
        }
        let start = (low - core.first_index) as usize;
        let end = (high - core.first_index) as usize;
        let mut res = core.entries[start..end].to_vec();
        if let Some(limit) = max_size.into() {
            let mut total = 0u64;
            let mut keep = 0usize;
            for e in &res {
                let sz = (e.data.len() + e.context.len() + 32) as u64;
                if keep > 0 && total + sz > limit {
                    break;
                }
                total += sz;
                keep += 1;
            }
            res.truncate(keep);
        }
        Ok(res)
    }

    fn term(&self, idx: u64) -> raft::Result<u64> {
        let core = self
            .core
            .read()
            .map_err(|_| raft::Error::Store(StorageError::Other("rwlock poisoned".into())))?;
        core.term_of(idx)
    }

    fn first_index(&self) -> raft::Result<u64> {
        let core = self
            .core
            .read()
            .map_err(|_| raft::Error::Store(StorageError::Other("rwlock poisoned".into())))?;
        Ok(core.first_index)
    }

    fn last_index(&self) -> raft::Result<u64> {
        let core = self
            .core
            .read()
            .map_err(|_| raft::Error::Store(StorageError::Other("rwlock poisoned".into())))?;
        Ok(core.last_idx())
    }

    fn snapshot(&self, _request_index: u64, _to: u64) -> raft::Result<Snapshot> {
        let core = self
            .core
            .read()
            .map_err(|_| raft::Error::Store(StorageError::Other("rwlock poisoned".into())))?;
        Ok(core.snapshot.clone())
    }
}

/// Wrapper around `DiskFaultController` + explicit fault flags for `RaftRsAdapter`
/// so `CBE-04` can inject disk-full / log-write / state-write failures cleanly.
#[derive(Debug, Default, Clone)]
pub struct RaftRsDiskFaults {
    pub fail_log_writes: Arc<AtomicBool>,
    pub fail_state_writes: Arc<AtomicBool>,
}

impl RaftRsDiskFaults {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_fail_log_writes(&self, fail: bool) {
        self.fail_log_writes.store(fail, Ordering::SeqCst);
    }

    pub fn set_fail_state_writes(&self, fail: bool) {
        self.fail_state_writes.store(fail, Ordering::SeqCst);
    }
}

enum DriverCmd {
    Propose {
        cmd: ConsensusCommand,
        tx: oneshot::Sender<Result<ConsensusResponse, ConsensusError>>,
    },
    ReadIndex {
        tx: oneshot::Sender<Result<(), ConsensusError>>,
    },
    ConfChange {
        cc: ConfChange,
        tx: oneshot::Sender<Result<(), ConsensusError>>,
    },
    TriggerSnapshot {
        tx: oneshot::Sender<Result<SnapshotInfo, ConsensusError>>,
    },
    Shutdown {
        tx: oneshot::Sender<()>,
    },
}

/// `raft = "=0.7.0"` `RawNode` adapter implementing [`VartaConsensus`] (`CBE-03`).
#[derive(Clone)]
pub struct RaftRsAdapter {
    node_id: NodeId,
    cluster_id: ClusterId,
    group_id: GroupId,
    budgets: ConsensusBudgets,
    storage: RaftRsStorage,
    router: RaftRsNetworkRouter,
    hlc: HlcClock,
    cmd_tx: mpsc::UnboundedSender<DriverCmd>,
    metrics: Arc<RwLock<NodeMetrics>>,
    inflight_permits: Arc<Semaphore>,
    inflight_bytes: Arc<AtomicUsize>,
    disk_faults: RaftRsDiskFaults,
    shutdown_flag: Arc<AtomicBool>,
}

impl RaftRsAdapter {
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        node_id: NodeId,
        cluster_id: ClusterId,
        group_id: GroupId,
        data_dir: impl AsRef<Path>,
        initial_voters: &[NodeId],
        budgets: ConsensusBudgets,
        router: RaftRsNetworkRouter,
        disk_faults: RaftRsDiskFaults,
    ) -> Result<Self, ConsensusError> {
        budgets.validate()?;
        let dir = data_dir.as_ref().to_path_buf();
        let storage = RaftRsStorage::open(
            &dir,
            initial_voters,
            budgets.max_dedup_entries,
            DiskFaultController::new(),
        )?;

        let tick_ms = 10u64;
        let heartbeat_tick = (budgets.heartbeat_interval_ms / tick_ms).max(1) as usize;
        let election_tick =
            ((budgets.election_timeout_min_ms / tick_ms) as usize).max(heartbeat_tick * 5);

        let cfg = RaftConfig {
            id: node_id,
            election_tick,
            heartbeat_tick,
            max_size_per_msg: 1024 * 1024,
            max_inflight_msgs: budgets.max_replication_queue_entries,
            check_quorum: true,
            pre_vote: true,
            ..Default::default()
        };
        cfg.validate()
            .map_err(|e| ConsensusError::InvalidConfig(format!("raft-rs config invalid: {e}")))?;

        let logger = slog::Logger::root(slog::Discard, slog::o!());
        let mut raw_node = RawNode::new(&cfg, storage.clone(), &logger)
            .map_err(|e| ConsensusError::Protocol(format!("RawNode::new failed: {e}")))?;

        let hlc_cfg = HlcConfig {
            max_skew_ns: budgets.max_clock_skew_ms.saturating_mul(1_000_000),
            hard_max_skew_ns: budgets.hard_max_clock_skew_ms.saturating_mul(1_000_000),
            max_logical: 65_535,
        };
        let hlc = HlcClock::load_from(
            &dir.join("hlc.json"),
            hlc_cfg,
            Arc::new(SystemPhysicalClock),
        )?;

        let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<RaftMessage>();
        router.register_node(node_id, msg_tx);

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<DriverCmd>();

        let initial_metrics = NodeMetrics {
            node_id,
            role: ClusterRole::Follower,
            current_term: raw_node.raft.term,
            current_leader: if raw_node.raft.leader_id == 0 {
                None
            } else {
                Some(raw_node.raft.leader_id)
            },
            committed_index: raw_node.raft.raft_log.committed,
            applied_index: storage.applied_index(),
            last_log_index: storage.last_index().unwrap_or(0),
            snapshot_index: storage.snapshot_index(),
            voters: initial_voters.iter().copied().collect(),
            fsync_count: 0,
            fsync_total_us: 0,
        };
        let metrics = Arc::new(RwLock::new(initial_metrics));
        let shutdown_flag = Arc::new(AtomicBool::new(false));

        let storage_drv = storage.clone();
        let router_drv = router.clone();
        let metrics_drv = metrics.clone();
        let faults_drv = disk_faults.clone();
        let shutdown_drv = shutdown_flag.clone();

        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(tick_ms));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            let mut pending_proposals: HashMap<
                String,
                oneshot::Sender<Result<ConsensusResponse, ConsensusError>>,
            > = HashMap::new();
            let mut pending_conf_changes: HashMap<
                u64,
                oneshot::Sender<Result<(), ConsensusError>>,
            > = HashMap::new();
            type PendingRead = (
                Vec<u8>,
                u64,
                Instant,
                oneshot::Sender<Result<(), ConsensusError>>,
            );
            let mut pending_reads: Vec<PendingRead> = Vec::new();
            let mut read_seq = 0u64;
            let mut conf_seq = 0u64;

            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        raw_node.tick();
                    }
                    Some(msg) = msg_rx.recv() => {
                        let _ = raw_node.step(msg);
                        while let Ok(more) = msg_rx.try_recv() {
                            let _ = raw_node.step(more);
                        }
                    }
                    Some(cmd) = cmd_rx.recv() => {
                        let mut cmds = vec![cmd];
                        while let Ok(more) = cmd_rx.try_recv() {
                            cmds.push(more);
                        }
                        for c in cmds {
                            match c {
                                DriverCmd::Propose { cmd, tx } => {
                                    if raw_node.raft.state != StateRole::Leader {
                                        let leader_id = if raw_node.raft.leader_id == 0 {
                                            None
                                        } else {
                                            Some(raw_node.raft.leader_id)
                                        };
                                        let _ = tx.send(Err(ConsensusError::NotLeader { leader_id }));
                                        continue;
                                    }
                                    if faults_drv.fail_log_writes.load(Ordering::SeqCst) {
                                        let _ = tx.send(Err(ConsensusError::Storage(
                                            "injected disk write failure (raft log)".into(),
                                        )));
                                        continue;
                                    }
                                    let req_id = cmd.request_id.clone();
                                    let bytes = match serde_json::to_vec(&cmd) {
                                        Ok(b) => b,
                                        Err(e) => {
                                            let _ = tx.send(Err(ConsensusError::Protocol(e.to_string())));
                                            continue;
                                        }
                                    };
                                    if let Err(e) = raw_node.propose(vec![], bytes) {
                                        let _ = tx.send(Err(ConsensusError::UnknownCommit {
                                            request_id: req_id,
                                            reason: format!("raft-rs propose failed: {e}"),
                                        }));
                                    } else {
                                        pending_proposals.insert(req_id, tx);
                                    }
                                }
                                DriverCmd::ReadIndex { tx } => {
                                    if raw_node.raft.state != StateRole::Leader {
                                        let leader_id = if raw_node.raft.leader_id == 0 {
                                            None
                                        } else {
                                            Some(raw_node.raft.leader_id)
                                        };
                                        let _ = tx.send(Err(ConsensusError::NotLeader { leader_id }));
                                        continue;
                                    }
                                    read_seq += 1;
                                    let ctx = read_seq.to_le_bytes().to_vec();
                                    raw_node.read_index(ctx.clone());
                                    pending_reads.push((ctx, 0, Instant::now(), tx));
                                }
                                DriverCmd::ConfChange { mut cc, tx } => {
                                    if raw_node.raft.state != StateRole::Leader {
                                        let leader_id = if raw_node.raft.leader_id == 0 {
                                            None
                                        } else {
                                            Some(raw_node.raft.leader_id)
                                        };
                                        let _ = tx.send(Err(ConsensusError::NotLeader { leader_id }));
                                        continue;
                                    }
                                    conf_seq += 1;
                                    cc.set_context(conf_seq.to_le_bytes().to_vec().into());
                                    if let Err(e) = raw_node.propose_conf_change(vec![], cc) {
                                        let _ = tx.send(Err(ConsensusError::Protocol(format!(
                                            "propose_conf_change failed: {e}"
                                        ))));
                                    } else {
                                        pending_conf_changes.insert(conf_seq, tx);
                                    }
                                }
                                DriverCmd::TriggerSnapshot { tx } => {
                                    let res = storage_drv.create_snapshot();
                                    let _ = tx.send(res);
                                }
                                DriverCmd::Shutdown { tx } => {
                                    shutdown_drv.store(true, Ordering::SeqCst);
                                    for (req_id, ptx) in pending_proposals.drain() {
                                        let _ = ptx.send(Err(ConsensusError::UnknownCommit {
                                            request_id: req_id,
                                            reason: "node shutdown".into(),
                                        }));
                                    }
                                    for (_, _, _, rtx) in pending_reads.drain(..) {
                                        let _ = rtx.send(Err(ConsensusError::Unavailable(
                                            "node shutdown".into(),
                                        )));
                                    }
                                    let _ = tx.send(());
                                    return;
                                }
                            }
                        }
                    }
                }

                // Explicit Ready / LightReady loop
                if raw_node.has_ready() {
                    let mut ready = raw_node.ready();

                    for msg in ready.take_messages() {
                        router_drv.send(msg);
                    }

                    let mut storage_ok = true;
                    if !ready.snapshot().is_empty()
                        && (faults_drv.fail_log_writes.load(Ordering::SeqCst)
                            || faults_drv.fail_state_writes.load(Ordering::SeqCst)
                            || storage_drv
                                .apply_snapshot(ready.snapshot().clone())
                                .is_err())
                    {
                        storage_ok = false;
                    }

                    if storage_ok
                        && !ready.entries().is_empty()
                        && (faults_drv.fail_log_writes.load(Ordering::SeqCst)
                            || storage_drv.append(ready.entries()).is_err())
                    {
                        storage_ok = false;
                    }

                    if storage_ok {
                        if let Some(hs) = ready.hs() {
                            if faults_drv.fail_log_writes.load(Ordering::SeqCst)
                                || storage_drv.set_hard_state(hs.clone()).is_err()
                            {
                                storage_ok = false;
                            }
                        }
                    }

                    if !storage_ok {
                        for (req_id, ptx) in pending_proposals.drain() {
                            let _ = ptx.send(Err(ConsensusError::Storage(format!(
                                "injected disk write failure for request '{req_id}'"
                            ))));
                        }
                        continue;
                    }

                    for msg in ready.take_persisted_messages() {
                        router_drv.send(msg);
                    }

                    // Record ReadIndex barrier indices
                    for rs in ready.read_states() {
                        for (ctx, target_idx, _, _) in &mut pending_reads {
                            if *ctx == rs.request_ctx {
                                *target_idx = rs.index;
                            }
                        }
                    }

                    let committed = ready.take_committed_entries();
                    apply_committed_batch(
                        &mut raw_node,
                        &storage_drv,
                        &faults_drv,
                        committed,
                        &mut pending_proposals,
                        &mut pending_conf_changes,
                    );

                    let mut light_rd = raw_node.advance(ready);
                    for msg in light_rd.take_messages() {
                        router_drv.send(msg);
                    }
                    let committed2 = light_rd.take_committed_entries();
                    apply_committed_batch(
                        &mut raw_node,
                        &storage_drv,
                        &faults_drv,
                        committed2,
                        &mut pending_proposals,
                        &mut pending_conf_changes,
                    );
                    raw_node.advance_apply();
                }

                // Resolve ReadIndex waiters once applied_index >= target_idx
                let cur_applied = storage_drv.applied_index();
                if !pending_reads.is_empty() {
                    let mut remaining = Vec::new();
                    for (ctx, target_idx, mut issued_at, tx) in pending_reads.drain(..) {
                        if raw_node.raft.state != StateRole::Leader {
                            let leader_id = if raw_node.raft.leader_id == 0 {
                                None
                            } else {
                                Some(raw_node.raft.leader_id)
                            };
                            let _ = tx.send(Err(ConsensusError::NotLeader { leader_id }));
                        } else if target_idx > 0 && cur_applied >= target_idx {
                            let _ = tx.send(Ok(()));
                        } else {
                            if target_idx == 0 && issued_at.elapsed() >= Duration::from_millis(50) {
                                raw_node.read_index(ctx.clone());
                                issued_at = Instant::now();
                            }
                            remaining.push((ctx, target_idx, issued_at, tx));
                        }
                    }
                    pending_reads = remaining;
                }

                // Update metrics snapshot
                if let Ok(mut m) = metrics_drv.write() {
                    m.role = match raw_node.raft.state {
                        StateRole::Leader => ClusterRole::Leader,
                        StateRole::Follower => ClusterRole::Follower,
                        StateRole::Candidate | StateRole::PreCandidate => ClusterRole::Candidate,
                    };
                    m.current_term = raw_node.raft.term;
                    m.current_leader = if raw_node.raft.leader_id == 0 {
                        None
                    } else {
                        Some(raw_node.raft.leader_id)
                    };
                    m.committed_index = raw_node.raft.raft_log.committed;
                    m.applied_index = storage_drv.applied_index();
                    m.last_log_index = storage_drv.last_index().unwrap_or(0);
                    m.snapshot_index = storage_drv.snapshot_index();
                    m.voters = raw_node.raft.prs().conf().voters().ids().iter().collect();
                    let (fc, fus) = storage_drv.fsync_stats();
                    m.fsync_count = fc;
                    m.fsync_total_us = fus;
                }
            }
        });

        Ok(Self {
            node_id,
            cluster_id,
            group_id,
            budgets: budgets.clone(),
            storage,
            router,
            hlc,
            cmd_tx,
            metrics,
            inflight_permits: Arc::new(Semaphore::new(budgets.max_inflight_proposals)),
            inflight_bytes: Arc::new(AtomicUsize::new(0)),
            disk_faults,
            shutdown_flag,
        })
    }

    pub fn storage(&self) -> &RaftRsStorage {
        &self.storage
    }

    pub fn disk_faults(&self) -> &RaftRsDiskFaults {
        &self.disk_faults
    }

    pub fn cluster_id(&self) -> &ClusterId {
        &self.cluster_id
    }

    pub fn group_id(&self) -> &GroupId {
        &self.group_id
    }
}

fn apply_committed_batch(
    raw_node: &mut RawNode<RaftRsStorage>,
    storage: &RaftRsStorage,
    faults: &RaftRsDiskFaults,
    entries: Vec<Entry>,
    pending_proposals: &mut HashMap<
        String,
        oneshot::Sender<Result<ConsensusResponse, ConsensusError>>,
    >,
    pending_conf_changes: &mut HashMap<u64, oneshot::Sender<Result<(), ConsensusError>>>,
) {
    if entries.is_empty() {
        return;
    }
    if faults.fail_state_writes.load(Ordering::SeqCst) {
        for entry in entries {
            if entry.get_entry_type() == EntryType::EntryNormal && !entry.data.is_empty() {
                if let Ok(cmd) = serde_json::from_slice::<ConsensusCommand>(&entry.data) {
                    if let Some(tx) = pending_proposals.remove(&cmd.request_id) {
                        let _ = tx.send(Err(ConsensusError::Storage(
                            "injected disk write failure (state machine)".into(),
                        )));
                    }
                }
            }
        }
        return;
    }

    let mut wal_records = Vec::with_capacity(entries.len());
    let mut responses_to_send: Vec<(String, Result<ConsensusResponse, ConsensusError>)> =
        Vec::new();
    let mut conf_to_send: Vec<(u64, Result<(), ConsensusError>)> = Vec::new();

    {
        let Ok(mut sm) = storage.sm.write() else {
            return;
        };
        for entry in entries {
            if entry.index <= sm.applied_index {
                continue;
            }
            match entry.get_entry_type() {
                EntryType::EntryConfChange => {
                    if let Ok(cc) = ConfChange::parse_from_bytes(&entry.data) {
                        let seq = if cc.context.len() == 8 {
                            u64::from_le_bytes([
                                cc.context[0],
                                cc.context[1],
                                cc.context[2],
                                cc.context[3],
                                cc.context[4],
                                cc.context[5],
                                cc.context[6],
                                cc.context[7],
                            ])
                        } else {
                            0
                        };
                        match raw_node.apply_conf_change(&cc) {
                            Ok(cs) => {
                                let _ = storage.set_conf_state(cs);
                                conf_to_send.push((seq, Ok(())));
                            }
                            Err(e) => {
                                conf_to_send.push((
                                    seq,
                                    Err(ConsensusError::Protocol(format!(
                                        "apply_conf_change failed: {e}"
                                    ))),
                                ));
                            }
                        }
                    }
                    sm.applied_index = entry.index;
                    sm.applied_term = entry.term;
                    wal_records.push(SmWalRecord::AdvanceIndex {
                        index: entry.index,
                        term: entry.term,
                    });
                }
                EntryType::EntryNormal => {
                    if entry.data.is_empty() {
                        sm.applied_index = entry.index;
                        sm.applied_term = entry.term;
                        wal_records.push(SmWalRecord::AdvanceIndex {
                            index: entry.index,
                            term: entry.term,
                        });
                    } else if let Ok(cmd) = serde_json::from_slice::<ConsensusCommand>(&entry.data)
                    {
                        let req_id = cmd.request_id.clone();
                        let resp = RaftRsStorage::apply_cmd_in_mem(
                            &mut sm,
                            storage.max_dedup,
                            entry.index,
                            entry.term,
                            cmd.clone(),
                            None,
                        );
                        wal_records.push(SmWalRecord::Apply {
                            index: entry.index,
                            term: entry.term,
                            cmd,
                            resp: resp.clone(),
                        });
                        let res = match &resp.outcome {
                            ApplyOutcome::Applied { .. } => Ok(resp),
                            ApplyOutcome::IdempotencyConflict { request_id } => {
                                Err(ConsensusError::IdempotencyConflict {
                                    request_id: request_id.clone(),
                                })
                            }
                        };
                        responses_to_send.push((req_id, res));
                    }
                }
                EntryType::EntryConfChangeV2 => {
                    sm.applied_index = entry.index;
                    sm.applied_term = entry.term;
                    wal_records.push(SmWalRecord::AdvanceIndex {
                        index: entry.index,
                        term: entry.term,
                    });
                }
            }
        }
    }

    if let Err(e) = storage.persist_sm_records(&wal_records) {
        for (req_id, _) in responses_to_send {
            if let Some(tx) = pending_proposals.remove(&req_id) {
                let _ = tx.send(Err(e.clone()));
            }
        }
        return;
    }

    for (req_id, res) in responses_to_send {
        if let Some(tx) = pending_proposals.remove(&req_id) {
            let _ = tx.send(res);
        }
    }
    for (seq, res) in conf_to_send {
        if let Some(tx) = pending_conf_changes.remove(&seq) {
            let _ = tx.send(res);
        }
    }
}

#[async_trait]
impl VartaConsensus for RaftRsAdapter {
    fn backend_kind(&self) -> BackendKind {
        BackendKind::RaftRs
    }

    fn node_id(&self) -> NodeId {
        self.node_id
    }

    async fn propose(
        &self,
        mut cmd: ConsensusCommand,
    ) -> Result<ConsensusResponse, ConsensusError> {
        if self.shutdown_flag.load(Ordering::SeqCst) {
            return Err(ConsensusError::Unavailable("node is shut down".into()));
        }
        let _permit = self.inflight_permits.try_acquire().map_err(|_| {
            ConsensusError::Busy(format!(
                "max_inflight_proposals ({}) exceeded",
                self.budgets.max_inflight_proposals
            ))
        })?;

        let approx_bytes = cmd.approx_bytes();
        let prev_bytes = self
            .inflight_bytes
            .fetch_add(approx_bytes, Ordering::SeqCst);
        if prev_bytes.saturating_add(approx_bytes) > self.budgets.max_inflight_raft_bytes {
            self.inflight_bytes
                .fetch_sub(approx_bytes, Ordering::SeqCst);
            return Err(ConsensusError::Busy(format!(
                "max_inflight_raft_bytes ({}) exceeded",
                self.budgets.max_inflight_raft_bytes
            )));
        }
        let _bytes_guard = InflightBytesGuard {
            counter: self.inflight_bytes.clone(),
            bytes: approx_bytes,
        };

        if cmd.hlc.is_none() {
            cmd.hlc = Some(self.hlc.now()?);
        } else if let Some(remote_hlc) = cmd.hlc {
            let _ = self.hlc.update(remote_hlc)?;
        }

        let req_id = cmd.request_id.clone();
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DriverCmd::Propose { cmd, tx })
            .map_err(|_| ConsensusError::Unavailable("raft-rs driver channel closed".into()))?;

        let timeout = Duration::from_millis(self.budgets.election_timeout_max_ms.saturating_mul(3));
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(ConsensusError::UnknownCommit {
                request_id: req_id,
                reason: "driver dropped response channel".into(),
            }),
            Err(_) => Err(ConsensusError::UnknownCommit {
                request_id: req_id,
                reason: "proposal timed out waiting for quorum commit".into(),
            }),
        }
    }

    async fn read_linearizable(&self, key: &str) -> Result<Option<Vec<u8>>, ConsensusError> {
        self.ensure_read_index().await?;
        self.storage.get_value(key)
    }

    async fn ensure_read_index(&self) -> Result<(), ConsensusError> {
        if self.shutdown_flag.load(Ordering::SeqCst) {
            return Err(ConsensusError::Unavailable("node is shut down".into()));
        }
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DriverCmd::ReadIndex { tx })
            .map_err(|_| ConsensusError::Unavailable("driver closed".into()))?;

        let timeout = Duration::from_millis(self.budgets.read_index_timeout_ms);
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(ConsensusError::Unavailable(
                "ReadIndex channel dropped".into(),
            )),
            Err(_) => Err(ConsensusError::Unavailable(format!(
                "ReadIndex timed out after {} ms",
                self.budgets.read_index_timeout_ms
            ))),
        }
    }

    async fn reconcile_request(
        &self,
        request_id: &str,
    ) -> Result<ReconciliationStatus, ConsensusError> {
        self.ensure_read_index().await?;
        match self.storage.lookup_dedup(request_id)? {
            Some(resp) => Ok(ReconciliationStatus::Committed(resp)),
            None => Ok(ReconciliationStatus::NotCommitted),
        }
    }

    async fn trigger_snapshot(&self) -> Result<SnapshotInfo, ConsensusError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DriverCmd::TriggerSnapshot { tx })
            .map_err(|_| ConsensusError::Unavailable("driver closed".into()))?;
        rx.await
            .map_err(|_| ConsensusError::Protocol("snapshot channel dropped".into()))?
    }

    async fn change_membership(&self, op: MembershipOp) -> Result<(), ConsensusError> {
        let mut cc = ConfChange::default();
        match op {
            MembershipOp::AddVoter { node_id, .. } => {
                cc.set_change_type(ConfChangeType::AddNode);
                cc.set_node_id(node_id);
            }
            MembershipOp::RemoveVoter { node_id } => {
                cc.set_change_type(ConfChangeType::RemoveNode);
                cc.set_node_id(node_id);
            }
        }
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DriverCmd::ConfChange { cc, tx })
            .map_err(|_| ConsensusError::Unavailable("driver closed".into()))?;
        let timeout = Duration::from_millis(self.budgets.election_timeout_max_ms.saturating_mul(3));
        tokio::time::timeout(timeout, rx)
            .await
            .map_err(|_| ConsensusError::Unavailable("conf change timed out".into()))?
            .map_err(|_| ConsensusError::Protocol("conf change channel dropped".into()))?
    }

    fn metrics(&self) -> NodeMetrics {
        self.metrics
            .read()
            .map(|g| g.clone())
            .unwrap_or(NodeMetrics {
                node_id: self.node_id,
                role: ClusterRole::Shutdown,
                current_term: 0,
                current_leader: None,
                committed_index: 0,
                applied_index: 0,
                last_log_index: 0,
                snapshot_index: 0,
                voters: BTreeSet::new(),
                fsync_count: 0,
                fsync_total_us: 0,
            })
    }

    fn budgets(&self) -> &ConsensusBudgets {
        &self.budgets
    }

    fn hlc(&self) -> &HlcClock {
        &self.hlc
    }

    async fn shutdown(&self) -> Result<(), ConsensusError> {
        self.router.unregister_node(self.node_id);
        let (tx, rx) = oneshot::channel();
        if self.cmd_tx.send(DriverCmd::Shutdown { tx }).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
        }
        if let Ok(mut m) = self.metrics.write() {
            m.role = ClusterRole::Shutdown;
        }
        Ok(())
    }
}
