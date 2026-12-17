//! AEAD-encrypted durable Raft WAL, HardState, ConfState, and Snapshot storage.

use crate::codec::{crc32_accidental_corruption, WAL_FRAME_MAGIC};
use crate::types::{
    ClusterId, ConsensusError, DiskFaultController, GroupId, LogIndex, NodeId, Term,
};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use prost::Message as ProstMessage;
use raft::eraftpb::{ConfState, Entry, HardState, Snapshot, SnapshotMetadata};
use raft::{Error as RaftError, RaftState, Storage, StorageError};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use zeroize::Zeroizing;

const META_FILE_NAME: &str = "raft_meta.enc";
const WAL_FILE_NAME: &str = "raft_wal.enc";
const SNAP_FILE_NAME: &str = "raft_snap.enc";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PersistedMeta {
    pub hard_state_bytes: Vec<u8>,
    pub conf_state_bytes: Vec<u8>,
    pub applied_index: LogIndex,
    pub snapshot_index: LogIndex,
    pub snapshot_term: Term,
    pub sm_state_bytes: Vec<u8>,
}

/// Encrypt plaintext with XChaCha20-Poly1305 using random 24-byte nonce and domain-separated AAD.
pub fn aead_encrypt(
    key: &[u8; 32],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, ConsensusError> {
    let cipher = XChaCha20Poly1305::new(key.into());
    let mut nonce_bytes = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| ConsensusError::Internal("AEAD encryption failed".into()))?;
    let mut out = Vec::with_capacity(24 + ct.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypt ciphertext with XChaCha20-Poly1305 verifying domain-separated AAD.
pub fn aead_decrypt(key: &[u8; 32], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, ConsensusError> {
    if sealed.len() < 24 {
        return Err(ConsensusError::CorruptData(
            "AEAD ciphertext too short".into(),
        ));
    }
    let cipher = XChaCha20Poly1305::new(key.into());
    let nonce = XNonce::from_slice(&sealed[..24]);
    cipher
        .decrypt(
            nonce,
            Payload {
                msg: &sealed[24..],
                aad,
            },
        )
        .map_err(|_| {
            ConsensusError::CorruptData(
                "AEAD authentication failed (wrong key or tampered data)".into(),
            )
        })
}

fn domain_aad(cluster_id: ClusterId, group_id: GroupId, node_id: NodeId, kind: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(24 + kind.len());
    aad.extend_from_slice(&cluster_id.to_le_bytes());
    aad.extend_from_slice(&group_id.to_le_bytes());
    aad.extend_from_slice(&node_id.to_le_bytes());
    aad.extend_from_slice(kind);
    aad
}

fn atomic_write_and_fsync(
    path: &Path,
    bytes: &[u8],
    faults: &DiskFaultController,
) -> Result<(), ConsensusError> {
    if faults
        .fail_next_fsync
        .swap(false, std::sync::atomic::Ordering::SeqCst)
    {
        return Err(ConsensusError::StorageIo("injected fsync failure".into()));
    }
    let tmp = path.with_extension("tmp");
    {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
        f.write_all(bytes)
            .map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
        f.sync_all()
            .map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
    }
    fs::rename(&tmp, path).map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    faults
        .fsync_calls
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

#[derive(Debug)]
struct StorageInner {
    hard_state: HardState,
    conf_state: ConfState,
    entries: BTreeMap<LogIndex, Entry>,
    snapshot: Snapshot,
    applied_index: LogIndex,
    sm_state_bytes: Vec<u8>,
}

/// Thread-safe AEAD-encrypted `raft::Storage` implementation.
#[derive(Clone)]
pub struct EncryptedRaftStorage {
    cluster_id: ClusterId,
    group_id: GroupId,
    node_id: NodeId,
    data_dir: PathBuf,
    key: Zeroizing<[u8; 32]>,
    faults: Arc<DiskFaultController>,
    inner: Arc<RwLock<StorageInner>>,
}

impl std::fmt::Debug for EncryptedRaftStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncryptedRaftStorage")
            .field("cluster_id", &self.cluster_id)
            .field("group_id", &self.group_id)
            .field("node_id", &self.node_id)
            .field("data_dir", &self.data_dir)
            .finish()
    }
}

impl EncryptedRaftStorage {
    /// Open or initialize durable AEAD storage for a single consensus node.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        cluster_id: ClusterId,
        group_id: GroupId,
        node_id: NodeId,
        data_dir: &Path,
        key: [u8; 32],
        initial_voters: &[NodeId],
        initial_learners: &[NodeId],
        faults: Arc<DiskFaultController>,
    ) -> Result<Self, ConsensusError> {
        fs::create_dir_all(data_dir).map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
        let key = Zeroizing::new(key);

        let meta_path = data_dir.join(META_FILE_NAME);
        let wal_path = data_dir.join(WAL_FILE_NAME);
        let snap_path = data_dir.join(SNAP_FILE_NAME);

        let mut hard_state = HardState::default();
        let mut conf_state = ConfState {
            voters: initial_voters.to_vec(),
            learners: initial_learners.to_vec(),
            ..Default::default()
        };
        let mut applied_index = 0u64;
        let mut sm_state_bytes = Vec::new();

        if meta_path.exists() {
            let sealed =
                fs::read(&meta_path).map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
            let aad = domain_aad(cluster_id, group_id, node_id, b"meta");
            let pt = aead_decrypt(&key, &aad, &sealed)?;
            let meta: PersistedMeta = serde_json::from_slice(&pt)
                .map_err(|e| ConsensusError::CorruptData(format!("meta json: {e}")))?;
            if !meta.hard_state_bytes.is_empty() {
                hard_state = HardState::decode(meta.hard_state_bytes.as_slice())
                    .map_err(|e| ConsensusError::CorruptData(format!("hard_state: {e}")))?;
            }
            if !meta.conf_state_bytes.is_empty() {
                conf_state = ConfState::decode(meta.conf_state_bytes.as_slice())
                    .map_err(|e| ConsensusError::CorruptData(format!("conf_state: {e}")))?;
            }
            applied_index = meta.applied_index;
            sm_state_bytes = meta.sm_state_bytes;
        }

        let mut snapshot = Snapshot::default();
        if snap_path.exists() {
            let sealed =
                fs::read(&snap_path).map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
            let aad = domain_aad(cluster_id, group_id, node_id, b"snap");
            let pt = aead_decrypt(&key, &aad, &sealed)?;
            snapshot = Snapshot::decode(pt.as_slice())
                .map_err(|e| ConsensusError::CorruptData(format!("snapshot decode: {e}")))?;
        }

        let mut entries = BTreeMap::new();
        if wal_path.exists() {
            let mut f =
                File::open(&wal_path).map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
            let mut raw = Vec::new();
            f.read_to_end(&mut raw)
                .map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
            let mut offset = 0usize;
            while offset < raw.len() {
                if raw.len() - offset < 12 {
                    // Incomplete trailing WAL frame: truncate cleanly and stop.
                    break;
                }
                if raw[offset..offset + 4] != WAL_FRAME_MAGIC {
                    return Err(ConsensusError::CorruptData("WAL bad magic".into()));
                }
                let len = u32::from_le_bytes([
                    raw[offset + 4],
                    raw[offset + 5],
                    raw[offset + 6],
                    raw[offset + 7],
                ]) as usize;
                if raw.len() - offset < 12 + len {
                    // Incomplete trailing frame after crash: truncate cleanly.
                    break;
                }
                let expected_crc = u32::from_le_bytes([
                    raw[offset + 8],
                    raw[offset + 9],
                    raw[offset + 10],
                    raw[offset + 11],
                ]);
                let frame_payload = &raw[offset + 12..offset + 12 + len];
                if crc32_accidental_corruption(frame_payload) != expected_crc {
                    return Err(ConsensusError::CorruptData(
                        "WAL frame CRC32 mismatch".into(),
                    ));
                }
                let aad = domain_aad(cluster_id, group_id, node_id, b"wal");
                let pt = aead_decrypt(&key, &aad, frame_payload)?;
                let entry = Entry::decode(pt.as_slice())
                    .map_err(|e| ConsensusError::CorruptData(format!("WAL entry decode: {e}")))?;
                // DEF-02: truncate any conflicting suffix entries >= entry.index on replay
                let stale_suffix: Vec<LogIndex> =
                    entries.range(entry.index..).map(|(k, _)| *k).collect();
                for k in stale_suffix {
                    entries.remove(&k);
                }
                entries.insert(entry.index, entry);
                offset += 12 + len;
            }
            // DEF-03: truncate incomplete trailing WAL frame on disk so subsequent appends remain valid
            if offset < raw.len() {
                drop(f);
                let wal_file = OpenOptions::new()
                    .write(true)
                    .open(&wal_path)
                    .map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
                wal_file
                    .set_len(offset as u64)
                    .map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
                wal_file
                    .sync_all()
                    .map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
            }
        }

        let storage = Self {
            cluster_id,
            group_id,
            node_id,
            data_dir: data_dir.to_path_buf(),
            key,
            faults,
            inner: Arc::new(RwLock::new(StorageInner {
                hard_state,
                conf_state,
                entries,
                snapshot,
                applied_index,
                sm_state_bytes,
            })),
        };

        if !meta_path.exists() {
            storage.persist_meta_locked()?;
        }
        Ok(storage)
    }

    /// Persist `HardState`, `ConfState`, `applied_index`, and SM state atomically with `fsync`.
    pub fn persist_meta_locked(&self) -> Result<(), ConsensusError> {
        let meta = {
            let g = self
                .inner
                .read()
                .map_err(|_| ConsensusError::Internal("storage lock poisoned".into()))?;
            let snap_meta = g.snapshot.metadata.as_ref();
            PersistedMeta {
                hard_state_bytes: g.hard_state.encode_to_vec(),
                conf_state_bytes: g.conf_state.encode_to_vec(),
                applied_index: g.applied_index,
                snapshot_index: snap_meta.map(|m| m.index).unwrap_or(0),
                snapshot_term: snap_meta.map(|m| m.term).unwrap_or(0),
                sm_state_bytes: g.sm_state_bytes.clone(),
            }
        };
        let pt = serde_json::to_vec(&meta)
            .map_err(|e| ConsensusError::Internal(format!("meta json: {e}")))?;
        let aad = domain_aad(self.cluster_id, self.group_id, self.node_id, b"meta");
        let sealed = aead_encrypt(&self.key, &aad, &pt)?;
        atomic_write_and_fsync(&self.data_dir.join(META_FILE_NAME), &sealed, &self.faults)
    }

    /// Append entries to AEAD WAL, update in-memory log, and `fsync`.
    pub fn append_and_persist(
        &self,
        entries: &[Entry],
        hard_state: Option<&HardState>,
    ) -> Result<(), ConsensusError> {
        if self
            .faults
            .fail_next_wal_append
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ConsensusError::StorageIo(
                "injected WAL append failure".into(),
            ));
        }
        if !entries.is_empty() {
            let wal_path = self.data_dir.join(WAL_FILE_NAME);
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&wal_path)
                .map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
            let aad = domain_aad(self.cluster_id, self.group_id, self.node_id, b"wal");
            for entry in entries {
                let pt = entry.encode_to_vec();
                let sealed = aead_encrypt(&self.key, &aad, &pt)?;
                let crc = crc32_accidental_corruption(&sealed);
                let mut frame = Vec::with_capacity(12 + sealed.len());
                frame.extend_from_slice(&WAL_FRAME_MAGIC);
                frame.extend_from_slice(&(sealed.len() as u32).to_le_bytes());
                frame.extend_from_slice(&crc.to_le_bytes());
                frame.extend_from_slice(&sealed);
                f.write_all(&frame)
                    .map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
                self.faults
                    .wal_writes
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            if self
                .faults
                .fail_next_fsync
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(ConsensusError::StorageIo(
                    "injected WAL fsync failure".into(),
                ));
            }
            f.sync_all()
                .map_err(|e| ConsensusError::StorageIo(e.to_string()))?;
            self.faults
                .fsync_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

            let mut g = self
                .inner
                .write()
                .map_err(|_| ConsensusError::Internal("storage lock poisoned".into()))?;
            // Handle Raft log overwrite if new entries conflict with existing suffix.
            if let Some(first_new) = entries.first() {
                let to_remove: Vec<LogIndex> = g
                    .entries
                    .range(first_new.index..)
                    .map(|(k, _)| *k)
                    .collect();
                for k in to_remove {
                    g.entries.remove(&k);
                }
            }
            for e in entries {
                g.entries.insert(e.index, e.clone());
            }
        }

        if let Some(hs) = hard_state {
            {
                let mut g = self
                    .inner
                    .write()
                    .map_err(|_| ConsensusError::Internal("storage lock poisoned".into()))?;
                g.hard_state = *hs;
            }
            self.persist_meta_locked()?;
        }
        Ok(())
    }

    /// Persist a new snapshot and compact older WAL entries.
    pub fn apply_or_save_snapshot(
        &self,
        snap: Snapshot,
        is_install: bool,
    ) -> Result<(), ConsensusError> {
        if self
            .faults
            .fail_next_snapshot_persist
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ConsensusError::StorageIo(
                "injected snapshot persist failure".into(),
            ));
        }
        let pt = snap.encode_to_vec();
        let aad = domain_aad(self.cluster_id, self.group_id, self.node_id, b"snap");
        let sealed = aead_encrypt(&self.key, &aad, &pt)?;
        atomic_write_and_fsync(&self.data_dir.join(SNAP_FILE_NAME), &sealed, &self.faults)?;

        {
            let mut g = self
                .inner
                .write()
                .map_err(|_| ConsensusError::Internal("storage lock poisoned".into()))?;
            let meta = snap.metadata.clone().unwrap_or_default();
            if g.hard_state.commit < meta.index {
                g.hard_state.commit = meta.index;
            }
            if is_install {
                if let Some(cs) = meta.conf_state {
                    g.conf_state = cs;
                }
                g.applied_index = meta.index;
                g.sm_state_bytes = snap.data.to_vec();
                let obsolete: Vec<LogIndex> =
                    g.entries.range(..=meta.index).map(|(k, _)| *k).collect();
                for k in obsolete {
                    g.entries.remove(&k);
                }
            }
            g.snapshot = snap;
        }
        self.persist_meta_locked()
    }

    /// Compact log entries up to `compact_idx` (exclusive of `compact_idx`).
    pub fn compact(&self, compact_idx: LogIndex) -> Result<(), ConsensusError> {
        let mut g = self
            .inner
            .write()
            .map_err(|_| ConsensusError::Internal("storage lock poisoned".into()))?;
        let snap_idx = g.snapshot.metadata.as_ref().map(|m| m.index).unwrap_or(0);
        if compact_idx > g.applied_index || compact_idx > snap_idx {
            return Err(ConsensusError::InvalidInput(format!(
                "compact_idx {compact_idx} exceeds applied_index {} or snapshot_index {snap_idx}",
                g.applied_index
            )));
        }
        let keys: Vec<LogIndex> = g.entries.range(..compact_idx).map(|(k, _)| *k).collect();
        for k in keys {
            g.entries.remove(&k);
        }
        Ok(())
    }

    pub fn set_conf_state(&self, cs: ConfState) -> Result<(), ConsensusError> {
        {
            let mut g = self
                .inner
                .write()
                .map_err(|_| ConsensusError::Internal("storage lock poisoned".into()))?;
            g.conf_state = cs;
        }
        self.persist_meta_locked()
    }

    pub fn set_applied_and_sm_state(
        &self,
        applied_index: LogIndex,
        sm_state_bytes: Vec<u8>,
    ) -> Result<(), ConsensusError> {
        let (prev_applied, prev_commit, prev_sm) = {
            let mut g = self
                .inner
                .write()
                .map_err(|_| ConsensusError::Internal("storage lock poisoned".into()))?;
            let prev = (
                g.applied_index,
                g.hard_state.commit,
                std::mem::take(&mut g.sm_state_bytes),
            );
            g.applied_index = applied_index;
            if g.hard_state.commit < applied_index {
                g.hard_state.commit = applied_index;
            }
            g.sm_state_bytes = sm_state_bytes;
            prev
        };
        if let Err(e) = self.persist_meta_locked() {
            if let Ok(mut g) = self.inner.write() {
                g.applied_index = prev_applied;
                g.hard_state.commit = prev_commit;
                g.sm_state_bytes = prev_sm;
            }
            return Err(e);
        }
        Ok(())
    }

    pub fn applied_index(&self) -> LogIndex {
        self.inner.read().map(|g| g.applied_index).unwrap_or(0)
    }

    pub fn sm_state_bytes(&self) -> Vec<u8> {
        self.inner
            .read()
            .map(|g| g.sm_state_bytes.clone())
            .unwrap_or_default()
    }

    pub fn conf_state(&self) -> ConfState {
        self.inner
            .read()
            .map(|g| g.conf_state.clone())
            .unwrap_or_default()
    }

    pub fn snapshot_index(&self) -> LogIndex {
        self.inner
            .read()
            .map(|g| g.snapshot.metadata.as_ref().map(|m| m.index).unwrap_or(0))
            .unwrap_or(0)
    }

    pub fn entries_len(&self) -> usize {
        self.inner.read().map(|g| g.entries.len()).unwrap_or(0)
    }
}

impl Storage for EncryptedRaftStorage {
    fn initial_state(&self) -> raft::Result<RaftState> {
        let g = self
            .inner
            .read()
            .map_err(|_| RaftError::Store(StorageError::Other("lock poisoned".into())))?;
        Ok(RaftState {
            hard_state: g.hard_state,
            conf_state: g.conf_state.clone(),
        })
    }

    fn entries(
        &self,
        low: u64,
        high: u64,
        max_size: impl Into<Option<u64>>,
        _context: raft::GetEntriesContext,
    ) -> raft::Result<Vec<Entry>> {
        let g = self
            .inner
            .read()
            .map_err(|_| RaftError::Store(StorageError::Other("lock poisoned".into())))?;
        let snap_idx = g.snapshot.metadata.as_ref().map(|m| m.index).unwrap_or(0);
        if low <= snap_idx {
            return Err(RaftError::Store(StorageError::Compacted));
        }
        let max_sz = max_size.into().unwrap_or(u64::MAX);
        let mut out = Vec::new();
        let mut total = 0u64;
        for idx in low..high {
            if let Some(e) = g.entries.get(&idx) {
                let sz = e.encoded_len() as u64;
                if !out.is_empty() && total.saturating_add(sz) > max_sz {
                    break;
                }
                total = total.saturating_add(sz);
                out.push(e.clone());
            } else {
                return Err(RaftError::Store(StorageError::Unavailable));
            }
        }
        Ok(out)
    }

    fn term(&self, idx: u64) -> raft::Result<u64> {
        let g = self
            .inner
            .read()
            .map_err(|_| RaftError::Store(StorageError::Other("lock poisoned".into())))?;
        let snap_idx = g.snapshot.metadata.as_ref().map(|m| m.index).unwrap_or(0);
        let snap_term = g.snapshot.metadata.as_ref().map(|m| m.term).unwrap_or(0);
        if idx == snap_idx {
            return Ok(snap_term);
        }
        if idx < snap_idx {
            return Err(RaftError::Store(StorageError::Compacted));
        }
        g.entries
            .get(&idx)
            .map(|e| e.term)
            .ok_or(RaftError::Store(StorageError::Unavailable))
    }

    fn first_index(&self) -> raft::Result<u64> {
        let g = self
            .inner
            .read()
            .map_err(|_| RaftError::Store(StorageError::Other("lock poisoned".into())))?;
        let snap_idx = g.snapshot.metadata.as_ref().map(|m| m.index).unwrap_or(0);
        Ok(snap_idx + 1)
    }

    fn last_index(&self) -> raft::Result<u64> {
        let g = self
            .inner
            .read()
            .map_err(|_| RaftError::Store(StorageError::Other("lock poisoned".into())))?;
        let snap_idx = g.snapshot.metadata.as_ref().map(|m| m.index).unwrap_or(0);
        Ok(g.entries.keys().next_back().copied().unwrap_or(snap_idx))
    }

    fn snapshot(&self, request_index: u64, _to: u64) -> raft::Result<Snapshot> {
        let g = self
            .inner
            .read()
            .map_err(|_| RaftError::Store(StorageError::Other("lock poisoned".into())))?;
        let snap_idx = g.snapshot.metadata.as_ref().map(|m| m.index).unwrap_or(0);
        if snap_idx >= request_index && !g.snapshot.data.is_empty() {
            return Ok(g.snapshot.clone());
        }
        let meta = SnapshotMetadata {
            conf_state: Some(g.conf_state.clone()),
            index: g.applied_index,
            term: g
                .entries
                .get(&g.applied_index)
                .map(|e| e.term)
                .unwrap_or_else(|| g.snapshot.metadata.as_ref().map(|m| m.term).unwrap_or(0)),
        };
        Ok(Snapshot {
            data: g.sm_state_bytes.clone(),
            metadata: Some(meta),
        })
    }
}
