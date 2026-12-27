//! Synchronous WAL group commit (`fsync` batching) for P2 write throughput.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use varta_security::AeadCipher;
use varta_types::{ErrorCode, Result, VartaError};

use crate::format::{encode_frame, MAGIC_WAL};
use crate::journal::{Failpoint, StorageOp, WalEntry};
use crate::platform::sync_file;

/// Configuration for synchronous WAL group commit (`fsync` batching).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupCommitConfig {
    /// Maximum time (in microseconds) the batch leader waits for additional concurrent writers.
    pub max_batch_wait_us: u64,
    /// Maximum number of commits coalesced into a single `write_all` + `sync_file` batch.
    pub max_batch_commits: usize,
}

impl Default for GroupCommitConfig {
    fn default() -> Self {
        Self {
            max_batch_wait_us: 2_000, // 2 ms
            max_batch_commits: 64,
        }
    }
}

/// Observability counters for [`GroupCommitter`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupCommitStats {
    /// Total commits durably flushed.
    pub total_commits: u64,
    /// Total `sync_file` (`fsync`) calls executed.
    pub total_fsyncs: u64,
    /// Latest WAL sequence number assigned and synced by this committer.
    pub last_seq: u64,
    /// Whether writes are currently disabled due to a durability failure.
    pub write_disabled: bool,
}

#[derive(Debug)]
struct PendingCommit {
    ticket_id: u64,
    txn_id: [u8; 16],
    commit_seq: Option<u64>,
    ops: Vec<StorageOp>,
}

#[derive(Debug)]
struct CommitState {
    next_ticket_id: u64,
    next_seq: u64,
    leader_active: bool,
    write_disabled: bool,
    failpoint: Failpoint,
    total_commits: u64,
    total_fsyncs: u64,
    pending: Vec<PendingCommit>,
    completed: HashMap<u64, Result<u64>>,
}

#[derive(Debug)]
struct WalWriterHandle {
    wal_path: PathBuf,
    file: File,
    max_frame_bytes: usize,
    cipher: Option<AeadCipher>,
}

/// Coalesces concurrent WAL appends into batched `write_all` + `sync_file` flushes.
///
/// No commit is acknowledged before its batch `fsync` completes.
/// If a durability failure occurs after writing, the batch fails with
/// `ErrorCode::UnknownCommit` and transitions to `write_disabled`.
#[derive(Debug)]
pub struct GroupCommitter {
    config: GroupCommitConfig,
    state: Mutex<CommitState>,
    cv: Condvar,
    wal: Mutex<WalWriterHandle>,
}

impl GroupCommitter {
    /// Opens (or creates) a WAL file for batched group commit starting at `initial_seq`.
    pub fn open(
        wal_path: impl AsRef<Path>,
        initial_seq: u64,
        max_frame_bytes: usize,
        cipher: Option<AeadCipher>,
        config: GroupCommitConfig,
    ) -> Result<Self> {
        let path_ref = wal_path.as_ref();
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path_ref)
            .map_err(|e| {
                VartaError::storage_error(format!(
                    "failed to open group-commit WAL '{}': {e}",
                    path_ref.display()
                ))
            })?;
        file.seek(SeekFrom::End(0)).map_err(|e| {
            VartaError::storage_error(format!("failed seeking group-commit WAL end: {e}"))
        })?;

        Ok(Self {
            config,
            state: Mutex::new(CommitState {
                next_ticket_id: 1,
                next_seq: initial_seq,
                leader_active: false,
                write_disabled: false,
                failpoint: Failpoint::None,
                total_commits: 0,
                total_fsyncs: 0,
                pending: Vec::new(),
                completed: HashMap::new(),
            }),
            cv: Condvar::new(),
            wal: Mutex::new(WalWriterHandle {
                wal_path: path_ref.to_path_buf(),
                file,
                max_frame_bytes,
                cipher,
            }),
        })
    }

    /// Sets a deterministic failpoint for fault-injection testing.
    pub fn set_failpoint(&self, fp: Failpoint) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.failpoint = fp;
    }

    /// Returns a snapshot of [`GroupCommitStats`].
    pub fn stats(&self) -> GroupCommitStats {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        GroupCommitStats {
            total_commits: guard.total_commits,
            total_fsyncs: guard.total_fsyncs,
            last_seq: guard.next_seq,
            write_disabled: guard.write_disabled,
        }
    }

    /// Enqueues a transaction's operations into the group commit pipeline and blocks
    /// until its batch is durably flushed and `fsync`ed.
    pub fn append_and_sync(&self, txn_id: [u8; 16], ops: Vec<StorageOp>) -> Result<u64> {
        self.append_commit_and_sync(txn_id, None, ops)
    }

    /// Enqueues a transaction's operations with an optional logical `commit_seq` tag
    /// (`Some(seq)` for DML commits, `None` for DDL/sequence frames) and blocks until synced.
    pub fn append_commit_and_sync(
        &self,
        txn_id: [u8; 16],
        commit_seq: Option<u64>,
        ops: Vec<StorageOp>,
    ) -> Result<u64> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if guard.write_disabled {
            return Err(VartaError::storage_error(
                "engine is in write_disabled state after prior durability failure",
            ));
        }

        let ticket_id = guard.next_ticket_id;
        guard.next_ticket_id = guard.next_ticket_id.saturating_add(1);
        guard.pending.push(PendingCommit {
            ticket_id,
            txn_id,
            commit_seq,
            ops,
        });
        self.cv.notify_all();

        if !guard.leader_active {
            return self.run_leader_flush(guard, ticket_id, true);
        }

        // Follower path: wait until our ticket appears in `completed`.
        loop {
            if let Some(res) = guard.completed.remove(&ticket_id) {
                return res;
            }
            // If the previous leader finished while we were still in `pending`,
            // become the next leader.
            if !guard.leader_active && guard.pending.iter().any(|item| item.ticket_id == ticket_id)
            {
                return self.run_leader_flush(guard, ticket_id, false);
            }
            guard = self
                .cv
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn run_leader_flush(
        &self,
        mut guard: std::sync::MutexGuard<'_, CommitState>,
        ticket_id: u64,
        coalesce: bool,
    ) -> Result<u64> {
        guard.leader_active = true;

        if coalesce {
            let wait_dur = Duration::from_micros(self.config.max_batch_wait_us);
            if !wait_dur.is_zero() {
                let deadline = Instant::now() + wait_dur;
                while guard.pending.len() < self.config.max_batch_commits {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    if rem.is_zero() {
                        break;
                    }
                    let (new_guard, timeout_res) = self
                        .cv
                        .wait_timeout(guard, rem)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard = new_guard;
                    if timeout_res.timed_out() {
                        break;
                    }
                }
            }
        }

        let batch = std::mem::take(&mut guard.pending);
        let base_seq = guard.next_seq;
        let fp = guard.failpoint;
        if fp != Failpoint::None {
            guard.failpoint = Failpoint::None;
        }
        drop(guard);

        let batch_len = batch.len() as u64;
        let flush_res = self.flush_batch(&batch, base_seq, fp);

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.leader_active = false;

        match flush_res {
            Ok(()) => {
                guard.next_seq = base_seq.saturating_add(batch_len);
                guard.total_commits = guard.total_commits.saturating_add(batch_len);
                guard.total_fsyncs = guard.total_fsyncs.saturating_add(1);
                for (idx, item) in batch.into_iter().enumerate() {
                    let seq = base_seq.saturating_add(idx as u64 + 1);
                    guard.completed.insert(item.ticket_id, Ok(seq));
                }
            }
            Err(err) => {
                if err.code == ErrorCode::UnknownCommit {
                    guard.write_disabled = true;
                }
                for item in batch {
                    guard.completed.insert(item.ticket_id, Err(err.clone()));
                }
            }
        }

        self.cv.notify_all();
        guard
            .completed
            .remove(&ticket_id)
            .unwrap_or_else(|| Err(VartaError::internal("missing group commit result")))
    }

    fn flush_batch(&self, batch: &[PendingCommit], base_seq: u64, fp: Failpoint) -> Result<()> {
        if fp == Failpoint::BeforeWalWrite {
            return Err(VartaError::storage_error(
                "injected failpoint BeforeWalWrite",
            ));
        }
        if fp == Failpoint::DiskFullOnWal {
            return Err(VartaError::storage_error(
                "injected failpoint DiskFullOnWal (ENOSPC)",
            ));
        }

        let mut wal = self
            .wal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut combined = Vec::new();
        for (idx, item) in batch.iter().enumerate() {
            let seq = base_seq.saturating_add(idx as u64 + 1);
            let entry = WalEntry {
                seq,
                txn_id: item.txn_id,
                commit_seq: item.commit_seq,
                ops: item.ops.clone(),
            };
            let plaintext = serde_json::to_vec(&entry)
                .map_err(|e| VartaError::internal(format!("failed to serialize WAL entry: {e}")))?;
            let frame = encode_frame(
                MAGIC_WAL,
                seq,
                &plaintext,
                wal.max_frame_bytes,
                wal.cipher.as_ref(),
            )?;
            combined.extend_from_slice(&frame);
        }

        if let Err(e) = wal.file.write_all(&combined) {
            return Err(VartaError::unknown_commit(format!(
                "group-commit WAL write failed on '{}': {e}",
                wal.wal_path.display()
            )));
        }

        if fp == Failpoint::AfterWalWriteBeforeSync {
            return Err(VartaError::unknown_commit(
                "injected failpoint AfterWalWriteBeforeSync",
            ));
        }

        if let Err(e) = sync_file(&wal.file) {
            return Err(VartaError::unknown_commit(format!(
                "group-commit WAL fsync failed: {e}"
            )));
        }

        Ok(())
    }
}
