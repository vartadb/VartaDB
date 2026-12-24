//! Durable WAL, Manifest, Checkpoint, and Crash-Recovery journal.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};
use varta_catalog::{CollectionDef, CollectionSchema};
use varta_security::{AeadCipher, EncryptionKey};
use varta_types::{
    from_canonical_json_str, to_canonical_json_string, Document, Limits, Result, Value, VartaError,
};

use crate::format::{
    decode_frame, encode_frame, FrameRead, FORMAT_VERSION, MAGIC_CHECKPOINT, MAGIC_MANIFEST,
    MAGIC_WAL,
};
use crate::group_commit::GroupCommitConfig;
use crate::platform::{atomic_write_and_replace, sync_dir, sync_file, DirectoryLock};

const MANIFEST_FILE: &str = "manifest.vdb";
const MANIFEST_TMP: &str = "manifest.tmp";
const WAL_FILE: &str = "wal.log";

/// Deterministic failpoints for crash-recovery and fault-injection testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Failpoint {
    None = 0,
    BeforeWalWrite = 1,
    AfterWalWriteBeforeSync = 2,
    DiskFullOnWal = 3,
    BeforeManifestReplace = 4,
}

impl Failpoint {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::BeforeWalWrite,
            2 => Self::AfterWalWriteBeforeSync,
            3 => Self::DiskFullOnWal,
            4 => Self::BeforeManifestReplace,
            _ => Self::None,
        }
    }
}

/// Configuration for opening a [`DiskJournal`].
#[derive(Debug, Clone)]
pub struct DiskConfig {
    /// Master encryption key. Required unless `allow_unencrypted` is explicitly `true`.
    pub encryption_key: Option<EncryptionKey>,
    /// Explicit opt-out for development/testing without at-rest encryption.
    pub allow_unencrypted: bool,
    /// Maximum WAL/checkpoint frame payload size in bytes.
    pub max_frame_bytes: usize,
    /// Document limits used when deserializing recovered records.
    pub limits: Limits,
    /// Optional batched WAL group commit configuration (`M8-05`, `S09`).
    pub group_commit: Option<GroupCommitConfig>,
}

impl Default for DiskConfig {
    fn default() -> Self {
        Self {
            encryption_key: None,
            allow_unencrypted: false,
            max_frame_bytes: 16 * 1024 * 1024, // 16 MiB
            limits: Limits::default(),
            group_commit: None,
        }
    }
}

/// Atomic storage operation recorded inside a WAL frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StorageOp {
    CreateCollection {
        name: String,
        schema: Option<CollectionSchema>,
    },
    DropCollection {
        name: String,
    },
    CreateIndex {
        collection: String,
        field: String,
        unique: bool,
    },
    PutRecord {
        collection: String,
        /// Canonical JSON string of the full document (including `_id`).
        doc_canonical_json: String,
    },
    DeleteRecord {
        collection: String,
        id: String,
    },
    IdempotencyMarker {
        request_id: String,
        commit_seq: u64,
        /// Optional canonical write-set SHA-256 hex digest recorded atomically in the same WAL
        /// frame as the transaction's mutations (`ADR-0028`, Wave 62 G4 closure).
        /// `#[serde(default)]` preserves backward-compatible recovery of legacy WAL entries
        /// (which replay fail-closed with `ErrorCode::Conflict` on subsequent retry).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload_sha256: Option<String>,
    },
    CreateBranch {
        name: String,
        parent: String,
        base_seq: u64,
    },
    DropBranch {
        name: String,
    },
    BranchPutRecord {
        branch: String,
        collection: String,
        doc_canonical_json: String,
    },
    BranchDeleteRecord {
        branch: String,
        collection: String,
        id: String,
    },
    CreateCompositeIndex {
        collection: String,
        name: String,
        fields: Vec<String>,
        unique: bool,
    },
    CreateRule {
        rule: varta_catalog::RuleDef,
    },
    DropRule {
        name: String,
    },
    CreateSequence {
        sequence: varta_catalog::SequenceDef,
    },
    DropSequence {
        namespace: String,
        name: String,
    },
    AdvanceSequence {
        namespace: String,
        name: String,
        seq_id: u64,
        generation: u64,
        value: i64,
    },
}

impl StorageOp {
    /// Helper to encode a [`Document`] into [`StorageOp::PutRecord`].
    pub fn put_document(collection: impl Into<String>, doc: &Document) -> Result<Self> {
        let obj = Value::Object(doc.to_object());
        let doc_canonical_json = to_canonical_json_string(&obj)?;
        Ok(Self::PutRecord {
            collection: collection.into(),
            doc_canonical_json,
        })
    }

    /// Helper to decode a [`Document`] from canonical JSON.
    pub fn decode_document(doc_canonical_json: &str, limits: &Limits) -> Result<Document> {
        let val = from_canonical_json_str(doc_canonical_json, limits)?;
        match val {
            Value::Object(map) => Document::from_object(map, limits),
            _ => Err(VartaError::corruption(
                "recovered document payload is not a JSON object",
            )),
        }
    }
}

/// Complete transactional WAL entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalEntry {
    pub seq: u64,
    pub txn_id: [u8; 16],
    pub ops: Vec<StorageOp>,
}

/// Versioned database directory manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u16,
    pub encrypted: bool,
    pub checkpoint_seq: u64,
    pub checkpoint_file: Option<String>,
    pub wal_file: String,
}

/// Serializable MVCC version entry (preserving original commit sequence and tombstones).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointVersionEntry {
    pub id: String,
    pub seq: u64,
    pub doc_canonical_json: Option<String>,
}

/// Serializable snapshot of a collection inside a checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointCollection {
    pub def: CollectionDef,
    pub docs_canonical_json: Vec<String>,
    #[serde(default)]
    pub version_history: Vec<CheckpointVersionEntry>,
}

/// Consistent point-in-time Copy-on-Write branch snapshot (`M14`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointBranch {
    pub name: String,
    pub parent: String,
    pub base_seq: u64,
    pub created_at_ns: u64,
    pub delta_bytes: usize,
    pub overlay_puts: Vec<(String, String, String)>,
    pub overlay_deletes: Vec<(String, String)>,
}

/// Consistent point-in-time checkpoint state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointState {
    pub seq: u64,
    pub collections: BTreeMap<String, CheckpointCollection>,
    #[serde(default)]
    pub branches: Vec<CheckpointBranch>,
    #[serde(default)]
    pub min_retained_seq: u64,
    #[serde(default)]
    pub rules: Vec<varta_catalog::RuleDef>,
    #[serde(default)]
    pub sequences: Vec<varta_catalog::SequenceDef>,
    /// Committed client idempotency markers (`request_id -> commit_seq`) covered by this checkpoint
    /// (`W22-A2-FINDING-01`). `#[serde(default)]` preserves backward compatibility with older checkpoints.
    #[serde(default)]
    pub idempotency_markers: Vec<(String, u64)>,
    /// Optional SHA-256 payload fingerprints paired with `idempotency_markers`
    /// (`OD-P3-W24-001` A2). `#[serde(default)]` preserves backward compatibility.
    #[serde(default)]
    pub idempotency_fingerprints: Vec<(String, String)>,
}

/// State recovered on [`DiskJournal::open`].
#[derive(Debug, Clone)]
pub struct RecoveredJournalState {
    pub checkpoint_seq: u64,
    pub latest_seq: u64,
    pub checkpoint: Option<CheckpointState>,
    pub replayed_wal_entries: Vec<WalEntry>,
}

/// Durable WAL, manifest, and checkpoint manager for a single data directory.
#[derive(Debug)]
pub struct DiskJournal {
    dir: PathBuf,
    _lock: DirectoryLock,
    cipher: Option<AeadCipher>,
    max_frame_bytes: usize,
    manifest: Manifest,
    wal_file: File,
    last_seq: u64,
    failpoint: AtomicU8,
}

impl DiskJournal {
    /// Opens or initializes a durable data directory, enforcing exclusive locking,
    /// encryption compatibility, checkpoint loading, and WAL replay.
    pub fn open(
        dir: impl AsRef<Path>,
        config: &DiskConfig,
    ) -> Result<(Self, RecoveredJournalState)> {
        let dir = dir.as_ref().to_path_buf();
        let lock = DirectoryLock::acquire(&dir)?;

        let cipher = match (&config.encryption_key, config.allow_unencrypted) {
            (Some(key), _) => Some(AeadCipher::new(key)),
            (None, true) => None,
            (None, false) => {
                return Err(VartaError::forbidden(
                    "encryption key is required for durable disk mode unless allow_unencrypted is explicitly enabled",
                ));
            }
        };
        let encrypted = cipher.is_some();

        let manifest_path = dir.join(MANIFEST_FILE);
        let manifest = if manifest_path.exists() {
            let f = File::open(&manifest_path).map_err(|e| {
                VartaError::storage_error(format!(
                    "failed to open manifest '{}': {e}",
                    manifest_path.display()
                ))
            })?;
            let mut reader = BufReader::new(f);
            match decode_frame(
                &mut reader,
                MAGIC_MANIFEST,
                config.max_frame_bytes,
                cipher.as_ref(),
            )? {
                FrameRead::Ok { payload, .. } => {
                    let m: Manifest = serde_json::from_slice(&payload).map_err(|e| {
                        VartaError::corruption(format!("corrupt manifest payload: {e}"))
                    })?;
                    if m.format_version != FORMAT_VERSION {
                        return Err(VartaError::unsupported(format!(
                            "unsupported manifest version {}",
                            m.format_version
                        )));
                    }
                    if m.encrypted != encrypted {
                        return Err(VartaError::corruption(
                            "manifest encryption setting does not match engine configuration",
                        ));
                    }
                    m
                }
                FrameRead::Eof | FrameRead::TornTrailingWrite => {
                    return Err(VartaError::corruption(
                        "manifest file is truncated or empty",
                    ));
                }
            }
        } else {
            let m = Manifest {
                format_version: FORMAT_VERSION,
                encrypted,
                checkpoint_seq: 0,
                checkpoint_file: None,
                wal_file: WAL_FILE.to_string(),
            };
            write_manifest_file(&dir, &m, config.max_frame_bytes, cipher.as_ref())?;
            m
        };

        let checkpoint = if let Some(ref ckpt_name) = manifest.checkpoint_file {
            let ckpt_path = dir.join(ckpt_name);
            let f = File::open(&ckpt_path).map_err(|e| {
                VartaError::corruption(format!(
                    "missing referenced checkpoint '{}': {e}",
                    ckpt_path.display()
                ))
            })?;
            let mut reader = BufReader::new(f);
            match decode_frame(
                &mut reader,
                MAGIC_CHECKPOINT,
                config.max_frame_bytes,
                cipher.as_ref(),
            )? {
                FrameRead::Ok { seq, payload } => {
                    let state: CheckpointState = serde_json::from_slice(&payload).map_err(|e| {
                        VartaError::corruption(format!("corrupt checkpoint payload: {e}"))
                    })?;
                    if seq != manifest.checkpoint_seq || state.seq != manifest.checkpoint_seq {
                        return Err(VartaError::corruption(
                            "checkpoint sequence mismatch against manifest",
                        ));
                    }
                    Some(state)
                }
                FrameRead::Eof | FrameRead::TornTrailingWrite => {
                    return Err(VartaError::corruption(
                        "checkpoint file is truncated or empty",
                    ));
                }
            }
        } else {
            None
        };

        // Open and replay WAL strictly after checkpoint_seq.
        let wal_path = dir.join(&manifest.wal_file);
        let mut wal_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&wal_path)
            .map_err(|e| {
                VartaError::storage_error(format!(
                    "failed to open WAL '{}': {e}",
                    wal_path.display()
                ))
            })?;

        let mut last_seq = manifest.checkpoint_seq;
        let mut replayed = Vec::new();
        let mut valid_offset = 0u64;

        loop {
            let frame_start = wal_file
                .stream_position()
                .map_err(|e| VartaError::storage_error(format!("WAL seek error: {e}")))?;

            match decode_frame(
                &mut wal_file,
                MAGIC_WAL,
                config.max_frame_bytes,
                cipher.as_ref(),
            )? {
                FrameRead::Ok { seq, payload } => {
                    let entry: WalEntry = serde_json::from_slice(&payload).map_err(|e| {
                        VartaError::corruption(format!("corrupt WAL entry JSON: {e}"))
                    })?;
                    if entry.seq != seq {
                        return Err(VartaError::corruption(
                            "WAL frame sequence mismatch with entry payload",
                        ));
                    }
                    if seq <= manifest.checkpoint_seq {
                        // Ignore entries already covered by checkpoint only if strictly <= checkpoint_seq
                        // when WAL wasn't truncated before crash.
                        valid_offset = wal_file.stream_position().map_err(|e| {
                            VartaError::storage_error(format!("WAL position error: {e}"))
                        })?;
                        continue;
                    }
                    if seq != last_seq + 1 {
                        return Err(VartaError::corruption(format!(
                            "out-of-order or duplicate WAL sequence: expected {}, got {seq}",
                            last_seq + 1
                        )));
                    }
                    last_seq = seq;
                    replayed.push(entry);
                    valid_offset = wal_file.stream_position().map_err(|e| {
                        VartaError::storage_error(format!("WAL position error: {e}"))
                    })?;
                }
                FrameRead::Eof => break,
                FrameRead::TornTrailingWrite => {
                    // Truncate incomplete trailing frame at EOF.
                    wal_file.set_len(valid_offset).map_err(|e| {
                        VartaError::storage_error(format!("failed to truncate torn WAL tail: {e}"))
                    })?;
                    sync_file(&wal_file)?;
                    wal_file
                        .seek(SeekFrom::Start(valid_offset))
                        .map_err(|e| VartaError::storage_error(format!("WAL seek error: {e}")))?;
                    break;
                }
            }
            let _ = frame_start;
        }

        let journal = Self {
            dir,
            _lock: lock,
            cipher,
            max_frame_bytes: config.max_frame_bytes,
            manifest: manifest.clone(),
            wal_file,
            last_seq,
            failpoint: AtomicU8::new(Failpoint::None as u8),
        };

        let recovered = RecoveredJournalState {
            checkpoint_seq: manifest.checkpoint_seq,
            latest_seq: last_seq,
            checkpoint,
            replayed_wal_entries: replayed,
        };

        Ok((journal, recovered))
    }

    /// Sets a deterministic failpoint for crash/fault-injection tests.
    pub fn set_failpoint(&self, fp: Failpoint) {
        self.failpoint.store(fp as u8, Ordering::SeqCst);
    }

    fn current_failpoint(&self) -> Failpoint {
        Failpoint::from_u8(self.failpoint.load(Ordering::SeqCst))
    }

    /// Returns the latest WAL sequence number durably appended.
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// Appends a complete transactional WAL frame and synchronizes it to disk.
    pub fn append_commit(&mut self, entry: &WalEntry) -> Result<()> {
        if entry.seq != self.last_seq + 1 {
            return Err(VartaError::internal(format!(
                "WAL append sequence mismatch: expected {}, got {}",
                self.last_seq + 1,
                entry.seq
            )));
        }

        let fp = self.current_failpoint();
        if fp == Failpoint::BeforeWalWrite {
            return Err(VartaError::storage_error(
                "injected failpoint: BeforeWalWrite",
            ));
        }
        if fp == Failpoint::DiskFullOnWal {
            return Err(VartaError::storage_error(
                "injected failpoint: simulated ENOSPC disk full",
            ));
        }

        let payload = serde_json::to_vec(entry)
            .map_err(|e| VartaError::internal(format!("failed to encode WAL entry: {e}")))?;
        let frame = encode_frame(
            MAGIC_WAL,
            entry.seq,
            &payload,
            self.max_frame_bytes,
            self.cipher.as_ref(),
        )?;

        self.wal_file
            .write_all(&frame)
            .map_err(|e| VartaError::storage_error(format!("failed writing WAL frame: {e}")))?;

        if fp == Failpoint::AfterWalWriteBeforeSync {
            return Err(VartaError::unknown_commit(
                "injected failpoint: AfterWalWriteBeforeSync",
            ));
        }

        sync_file(&self.wal_file)?;
        self.last_seq = entry.seq;
        Ok(())
    }

    /// Writes an immutable checkpoint, atomically updates the manifest, and retires old WAL.
    pub fn checkpoint(&mut self, state: &CheckpointState) -> Result<()> {
        let ckpt_name = format!("ckpt_{}.vdb", state.seq);
        let ckpt_tmp = self.dir.join(format!("ckpt_{}.tmp", state.seq));
        let ckpt_path = self.dir.join(&ckpt_name);

        let payload = serde_json::to_vec(state)
            .map_err(|e| VartaError::internal(format!("failed to encode checkpoint: {e}")))?;
        let frame = encode_frame(
            MAGIC_CHECKPOINT,
            state.seq,
            &payload,
            self.max_frame_bytes,
            self.cipher.as_ref(),
        )?;

        atomic_write_and_replace(&ckpt_tmp, &ckpt_path, &frame)?;

        if self.current_failpoint() == Failpoint::BeforeManifestReplace {
            return Err(VartaError::storage_error(
                "injected failpoint: BeforeManifestReplace",
            ));
        }

        let new_manifest = Manifest {
            format_version: FORMAT_VERSION,
            encrypted: self.cipher.is_some(),
            checkpoint_seq: state.seq,
            checkpoint_file: Some(ckpt_name),
            wal_file: WAL_FILE.to_string(),
        };
        write_manifest_file(
            &self.dir,
            &new_manifest,
            self.max_frame_bytes,
            self.cipher.as_ref(),
        )?;
        self.manifest = new_manifest;
        self.last_seq = self.last_seq.max(state.seq);

        // Retire old WAL only AFTER new checkpoint + manifest are authoritative.
        self.wal_file.set_len(0).map_err(|e| {
            VartaError::storage_error(format!("failed to truncate retired WAL: {e}"))
        })?;
        self.wal_file
            .seek(SeekFrom::Start(0))
            .map_err(|e| VartaError::storage_error(format!("WAL seek error: {e}")))?;
        sync_file(&self.wal_file)?;
        sync_dir(&self.dir)?;
        Ok(())
    }

    /// Returns the current manifest.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Returns the data directory path.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns the configured maximum frame size in bytes.
    pub fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes
    }

    /// Atomically publishes a pre-written checkpoint artifact in `manifest.vdb` and performs
    /// sequence-bounded WAL reclamation, preserving all committed WAL entries with `seq > ckpt_seq`.
    pub fn publish_checkpoint_and_reclaim_wal(
        &mut self,
        ckpt_seq: u64,
        ckpt_name: String,
    ) -> Result<()> {
        if self.current_failpoint() == Failpoint::BeforeManifestReplace {
            return Err(VartaError::storage_error(
                "injected failpoint: BeforeManifestReplace",
            ));
        }

        let new_manifest = Manifest {
            format_version: FORMAT_VERSION,
            encrypted: self.cipher.is_some(),
            checkpoint_seq: ckpt_seq,
            checkpoint_file: Some(ckpt_name),
            wal_file: WAL_FILE.to_string(),
        };
        write_manifest_file(
            &self.dir,
            &new_manifest,
            self.max_frame_bytes,
            self.cipher.as_ref(),
        )?;
        self.manifest = new_manifest;
        self.last_seq = self.last_seq.max(ckpt_seq);

        // Sequence-bounded WAL reclamation: preserve any committed WAL entries with seq > ckpt_seq
        // that landed concurrently while the checkpoint artifact was written outside the gate.
        self.wal_file
            .seek(SeekFrom::Start(0))
            .map_err(|e| VartaError::storage_error(format!("WAL seek error: {e}")))?;
        let mut retained_bytes = Vec::new();
        while let FrameRead::Ok { seq, payload } = decode_frame(
            &mut self.wal_file,
            MAGIC_WAL,
            self.max_frame_bytes,
            self.cipher.as_ref(),
        )? {
            if seq > ckpt_seq {
                let frame = encode_frame(
                    MAGIC_WAL,
                    seq,
                    &payload,
                    self.max_frame_bytes,
                    self.cipher.as_ref(),
                )?;
                retained_bytes.extend_from_slice(&frame);
            }
        }

        let wal_path = self.dir.join(WAL_FILE);
        let wal_tmp = self.dir.join(format!("{WAL_FILE}.reclaim.tmp"));
        atomic_write_and_replace(&wal_tmp, &wal_path, &retained_bytes)?;
        let mut reopened = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&wal_path)
            .map_err(|e| {
                VartaError::storage_error(format!("failed to reopen reclaimed WAL: {e}"))
            })?;
        reopened
            .seek(SeekFrom::End(0))
            .map_err(|e| VartaError::storage_error(format!("WAL seek error: {e}")))?;
        self.wal_file = reopened;
        sync_dir(&self.dir)?;
        Ok(())
    }
}

/// Encodes, encrypts, fsyncs, and atomically writes a checkpoint artifact file (`ckpt_<seq>.vdb`)
/// without requiring mutable access to [`DiskJournal`].
pub fn write_checkpoint_artifact(
    dir: &Path,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
    state: &CheckpointState,
) -> Result<String> {
    let ckpt_name = format!("ckpt_{}.vdb", state.seq);
    let ckpt_tmp = dir.join(format!("ckpt_{}.tmp", state.seq));
    let ckpt_path = dir.join(&ckpt_name);

    let payload = serde_json::to_vec(state)
        .map_err(|e| VartaError::internal(format!("failed to encode checkpoint: {e}")))?;
    let frame = encode_frame(
        MAGIC_CHECKPOINT,
        state.seq,
        &payload,
        max_frame_bytes,
        cipher,
    )?;
    atomic_write_and_replace(&ckpt_tmp, &ckpt_path, &frame)?;
    Ok(ckpt_name)
}

fn write_manifest_file(
    dir: &Path,
    manifest: &Manifest,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) -> Result<()> {
    let payload = serde_json::to_vec(manifest)
        .map_err(|e| VartaError::internal(format!("failed to encode manifest: {e}")))?;
    let frame = encode_frame(
        MAGIC_MANIFEST,
        manifest.checkpoint_seq,
        &payload,
        max_frame_bytes,
        cipher,
    )?;
    atomic_write_and_replace(&dir.join(MANIFEST_TMP), &dir.join(MANIFEST_FILE), &frame)
}
