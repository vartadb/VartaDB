//! Durable WAL, Manifest, Checkpoint, and Crash-Recovery journal.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};
use varta_catalog::{CollectionDef, CollectionSchema};
use varta_security::{AeadCipher, EncryptionKey};
use varta_types::{
    document_to_canonical_json_string, from_canonical_json_str, Document, Limits, Result, Value,
    VartaError,
};

use crate::format::{
    decode_frame, decode_frame_with_version, encode_frame, encode_frame_with_version, FrameRead,
    FORMAT_VERSION, FORMAT_VERSION_V2, MAGIC_CHECKPOINT, MAGIC_MANIFEST, MAGIC_WAL,
};
use crate::group_commit::GroupCommitConfig;
use crate::live_ckpt_stream::{
    cleanup_orphan_live_checkpoints, live_ckpt_index_name, peek_live_manifest_version,
    read_chunked_live_checkpoint_stream, write_chunked_live_checkpoint,
    DEFAULT_LIVE_CKPT_CHUNK_BYTES,
};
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
        let doc_canonical_json = document_to_canonical_json_string(doc)?;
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
    /// Logical DML transaction commit sequence (`EngineMetrics::latest_commit_seq`).
    /// `None` for DDL/sequence frames and legacy pre-`W71-PITR-SEQ-DRIFT` WAL entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_seq: Option<u64>,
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
    /// Monotonic generation counter for `ADR-0031` chunked live checkpoints (`0` for legacy v1).
    #[serde(default)]
    pub checkpoint_generation: u64,
    /// True when `checkpoint_file` points to a `VDLI` v2 chunked live checkpoint index.
    #[serde(default)]
    pub checkpoint_chunked: bool,
    /// Monotonic floor of the persisted `security_catalog.vdb` format version (`W71-WIN-03`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_catalog_version: Option<u32>,
    /// Monotonic floor of the persisted `security_catalog.vdb` generation (`W71-WIN-03`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_catalog_generation: Option<u64>,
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

/// State recovered on [`DiskJournal::open_with_checkpoint_handler`] with caller-defined
/// checkpoint parsing output `T` (enabling bounded-memory streaming recovery).
#[derive(Debug, Clone)]
pub struct RecoveredJournalMeta<T> {
    pub checkpoint_seq: u64,
    pub latest_seq: u64,
    pub checkpoint: Option<T>,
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

/// Validates that `name` is a single normal path component with no separators, traversal,
/// absolute prefix, drive prefix, or NUL bytes.
fn validate_single_component_name<'a>(name: &'a str, label: &str) -> Result<&'a str> {
    if name.is_empty() || name.contains('\0') || name.contains('/') || name.contains('\\') {
        return Err(VartaError::corruption(format!(
            "invalid {label} '{name}': must be a single filename component"
        )));
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(name),
        _ => Err(VartaError::corruption(format!(
            "invalid {label} '{name}': must be a single filename component"
        ))),
    }
}

/// Rejects leaf symlinks so crafted links inside a data directory cannot escape confinement.
fn reject_leaf_symlink(path: &Path, label: &str) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(VartaError::corruption(format!(
            "{label} '{}' must not be a symlink",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(VartaError::storage_error(format!(
            "failed inspecting {label} '{}': {e}",
            path.display()
        ))),
    }
}

/// Builds the optional AEAD cipher from `config`, failing closed when neither an encryption key
/// nor explicit `allow_unencrypted` opt-out is configured.
fn build_cipher(config: &DiskConfig) -> Result<Option<AeadCipher>> {
    match (&config.encryption_key, config.allow_unencrypted) {
        (Some(key), _) => Ok(Some(AeadCipher::new(key))),
        (None, true) => Ok(None),
        (None, false) => Err(VartaError::forbidden(
            "encryption key is required for durable disk mode unless allow_unencrypted is explicitly enabled",
        )),
    }
}

/// Reads, authenticates, and validates `manifest.vdb` without touching any checkpoint or WAL file.
fn read_and_validate_manifest(
    manifest_path: &Path,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) -> Result<Manifest> {
    reject_leaf_symlink(manifest_path, "manifest file")?;
    let manifest_ver = peek_live_manifest_version(manifest_path)?;
    let f = File::open(manifest_path).map_err(|e| {
        VartaError::storage_error(format!(
            "failed to open manifest '{}': {e}",
            manifest_path.display()
        ))
    })?;
    let mut reader = BufReader::new(f);
    let frame_res = match manifest_ver {
        FORMAT_VERSION => decode_frame(&mut reader, MAGIC_MANIFEST, max_frame_bytes, cipher)?,
        FORMAT_VERSION_V2 => decode_frame_with_version(
            &mut reader,
            MAGIC_MANIFEST,
            FORMAT_VERSION_V2,
            max_frame_bytes,
            cipher,
        )?,
        other => {
            return Err(VartaError::unsupported(format!(
                "unsupported manifest version {other}"
            )));
        }
    };
    let (seq, payload) = match frame_res {
        FrameRead::Ok { seq, payload } => (seq, payload),
        FrameRead::Eof | FrameRead::TornTrailingWrite => {
            return Err(VartaError::corruption(
                "manifest file is truncated or empty",
            ));
        }
    };
    let mut trailing = [0u8; 1];
    let trailing_n = reader.read(&mut trailing).map_err(|e| {
        VartaError::storage_error(format!(
            "failed checking trailing bytes in manifest '{}': {e}",
            manifest_path.display()
        ))
    })?;
    if trailing_n != 0 {
        return Err(VartaError::corruption(
            "manifest file contains unexpected trailing bytes",
        ));
    }
    let m: Manifest = serde_json::from_slice(&payload)
        .map_err(|e| VartaError::corruption(format!("corrupt manifest payload: {e}")))?;
    if m.format_version != manifest_ver {
        return Err(VartaError::corruption(
            "manifest inner version mismatch against frame header",
        ));
    }
    if seq != m.checkpoint_seq {
        return Err(VartaError::corruption(
            "manifest sequence mismatch against frame header",
        ));
    }
    if m.format_version == FORMAT_VERSION && (m.checkpoint_chunked || m.checkpoint_generation != 0)
    {
        return Err(VartaError::corruption(
            "v1 manifest cannot set checkpoint_chunked=true or checkpoint_generation > 0",
        ));
    }
    if m.format_version == FORMAT_VERSION_V2 {
        if !m.checkpoint_chunked || m.checkpoint_generation == 0 {
            return Err(VartaError::corruption(
                "v2 manifest requires checkpoint_chunked=true and generation >= 1",
            ));
        }
        let expected_idx = live_ckpt_index_name(m.checkpoint_seq, m.checkpoint_generation);
        match m.checkpoint_file.as_deref() {
            Some(name) if name == expected_idx => {}
            Some("") | None => {
                return Err(VartaError::corruption(
                    "v2 manifest requires a non-empty checkpoint_file index",
                ));
            }
            Some(name) => {
                return Err(VartaError::corruption(format!(
                    "v2 manifest checkpoint_file mismatch: got='{name}' expected='{expected_idx}'"
                )));
            }
        }
    }
    if m.encrypted != cipher.is_some() {
        return Err(VartaError::corruption(
            "manifest encryption setting does not match engine configuration",
        ));
    }
    Ok(m)
}

impl DiskJournal {
    /// Reads, decrypts, and validates `manifest.vdb` in `dir` without acquiring a directory
    /// lock, opening/replaying `wal.log`, or reading/deserializing any checkpoint payload.
    ///
    /// Because manifest updates use atomic temp-file write + sync + rename, concurrent read-only
    /// inspection observes either the complete prior manifest or the complete new manifest.
    /// Fails closed if `manifest.vdb` is missing, a symlink, truncated, has trailing bytes,
    /// fails magic/version/CRC/AEAD verification, violates v1/v2 metadata invariants, or does
    /// not match `config`'s encryption settings/key.
    pub fn read_manifest_only(dir: impl AsRef<Path>, config: &DiskConfig) -> Result<Manifest> {
        let cipher = build_cipher(config)?;
        let manifest_path = dir.as_ref().join(MANIFEST_FILE);
        reject_leaf_symlink(&manifest_path, "manifest file")?;
        if !manifest_path.exists() {
            return Err(VartaError::not_found(format!(
                "manifest file '{}' does not exist",
                manifest_path.display()
            )));
        }
        read_and_validate_manifest(&manifest_path, config.max_frame_bytes, cipher.as_ref())
    }

    /// Opens or initializes a durable data directory, enforcing exclusive locking,
    /// encryption compatibility, checkpoint loading, and WAL replay.
    pub fn open(
        dir: impl AsRef<Path>,
        config: &DiskConfig,
    ) -> Result<(Self, RecoveredJournalState)> {
        let (journal, meta) = Self::open_with_checkpoint_handler(
            dir,
            config,
            |reader, expected_seq| -> Result<CheckpointState> {
                let state: CheckpointState = serde_json::from_reader(reader).map_err(|e| {
                    VartaError::corruption(format!("corrupt checkpoint payload: {e}"))
                })?;
                if state.seq != expected_seq {
                    return Err(VartaError::corruption(
                        "checkpoint sequence mismatch against manifest",
                    ));
                }
                Ok(state)
            },
        )?;
        Ok((
            journal,
            RecoveredJournalState {
                checkpoint_seq: meta.checkpoint_seq,
                latest_seq: meta.latest_seq,
                checkpoint: meta.checkpoint,
                replayed_wal_entries: meta.replayed_wal_entries,
            },
        ))
    }

    /// Opens or initializes a durable data directory while streaming the checkpoint payload
    /// through `parse_ckpt(reader, expected_seq)` so large live checkpoints never need to be
    /// materialized in full as a [`CheckpointState`] in RAM.
    pub fn open_with_checkpoint_handler<T, F>(
        dir: impl AsRef<Path>,
        config: &DiskConfig,
        parse_ckpt: F,
    ) -> Result<(Self, RecoveredJournalMeta<T>)>
    where
        F: FnOnce(&mut dyn Read, u64) -> Result<T>,
    {
        let dir = dir.as_ref().to_path_buf();
        let lock = DirectoryLock::acquire(&dir)?;

        let cipher = build_cipher(config)?;
        let encrypted = cipher.is_some();

        let manifest_path = dir.join(MANIFEST_FILE);
        reject_leaf_symlink(&manifest_path, "manifest file")?;
        let manifest = if manifest_path.exists() {
            read_and_validate_manifest(&manifest_path, config.max_frame_bytes, cipher.as_ref())?
        } else {
            // Fail closed if database artifacts exist without manifest.vdb (e.g., deleted
            // manifest or interrupted restore killed mid-flight before manifest publication).
            for entry in std::fs::read_dir(&dir).map_err(|e| {
                VartaError::storage_error(format!(
                    "failed to inspect data directory '{}': {e}",
                    dir.display()
                ))
            })? {
                let entry = entry.map_err(|e| {
                    VartaError::storage_error(format!(
                        "failed to read entry in data directory '{}': {e}",
                        dir.display()
                    ))
                })?;
                let fname = entry.file_name();
                let name = fname.to_string_lossy();
                let is_orphan_artifact = name == WAL_FILE
                    || name == "wal.tmp"
                    || name == "wal.log.reclaim.tmp"
                    || name == "manifest.tmp"
                    || name == "security_catalog.vdb"
                    || name == "security_catalog.initialized"
                    || name == "security_catalog.init.tmp"
                    || name.starts_with("ckpt_")
                    || name.starts_with(".security_catalog.vdb.tmp.");
                if is_orphan_artifact {
                    return Err(VartaError::corruption(format!(
                        "manifest file missing in '{}' while database artifact '{}' is present; refusing fail-open initialization",
                        dir.display(),
                        name
                    )));
                }
            }
            let m = Manifest {
                format_version: FORMAT_VERSION,
                encrypted,
                checkpoint_seq: 0,
                checkpoint_file: None,
                wal_file: WAL_FILE.to_string(),
                checkpoint_generation: 0,
                checkpoint_chunked: false,
                security_catalog_version: None,
                security_catalog_generation: None,
            };
            write_manifest_file(&dir, &m, config.max_frame_bytes, cipher.as_ref())?;
            m
        };

        let checkpoint = if let Some(ref ckpt_name) = manifest.checkpoint_file {
            if manifest.checkpoint_chunked || manifest.format_version == FORMAT_VERSION_V2 {
                let parsed = read_chunked_live_checkpoint_stream(
                    &dir,
                    ckpt_name,
                    manifest.checkpoint_seq,
                    manifest.checkpoint_generation,
                    config.max_frame_bytes,
                    cipher.as_ref(),
                    |reader| parse_ckpt(reader, manifest.checkpoint_seq),
                )?;
                Some(parsed)
            } else {
                let safe_ckpt =
                    validate_single_component_name(ckpt_name, "manifest checkpoint_file")?;
                let ckpt_path = dir.join(safe_ckpt);
                reject_leaf_symlink(&ckpt_path, "checkpoint file")?;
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
                        if seq != manifest.checkpoint_seq {
                            return Err(VartaError::corruption(
                                "checkpoint sequence mismatch against manifest",
                            ));
                        }
                        let mut cursor = Cursor::new(payload);
                        Some(parse_ckpt(&mut cursor, manifest.checkpoint_seq)?)
                    }
                    FrameRead::Eof | FrameRead::TornTrailingWrite => {
                        return Err(VartaError::corruption(
                            "checkpoint file is truncated or empty",
                        ));
                    }
                }
            }
        } else {
            None
        };

        // Open and replay WAL strictly after checkpoint_seq.
        let safe_wal = validate_single_component_name(&manifest.wal_file, "manifest wal_file")?;
        let wal_path = dir.join(safe_wal);
        reject_leaf_symlink(&wal_path, "WAL file")?;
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

        let recovered = RecoveredJournalMeta {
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

    fn ensure_v1_checkpoint_allowed(&self) -> Result<()> {
        if self.manifest.format_version >= FORMAT_VERSION_V2
            || self.manifest.checkpoint_chunked
            || self.manifest.checkpoint_generation > 0
        {
            return Err(VartaError::unsupported(format!(
                "refusing downgrade from format v{} (chunked={}, generation={}) to legacy v{} checkpoint",
                self.manifest.format_version,
                self.manifest.checkpoint_chunked,
                self.manifest.checkpoint_generation,
                FORMAT_VERSION
            )));
        }
        Ok(())
    }

    /// Writes an immutable legacy v1 checkpoint, atomically updates the manifest, and retires old WAL.
    /// Fails closed with `UnsupportedVersion` once the journal has been promoted to format v2.
    pub fn checkpoint(&mut self, state: &CheckpointState) -> Result<()> {
        self.ensure_v1_checkpoint_allowed()?;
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
            checkpoint_generation: self.manifest.checkpoint_generation,
            checkpoint_chunked: false,
            security_catalog_version: self.manifest.security_catalog_version,
            security_catalog_generation: self.manifest.security_catalog_generation,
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

    /// Monotonically advances the mirrored security-catalog version and generation floor in
    /// `manifest.vdb` (`W71-WIN-03`). Rejects attempts to lower an already-recorded floor.
    pub fn advance_security_catalog_floor(&mut self, version: u32, generation: u64) -> Result<()> {
        let cur_ver = self.manifest.security_catalog_version.unwrap_or(0);
        let cur_gen = self.manifest.security_catalog_generation.unwrap_or(0);
        if version < cur_ver || generation < cur_gen {
            return Err(VartaError::corruption(format!(
                "refusing to lower manifest security catalog floor ({cur_ver}, {cur_gen}) -> ({version}, {generation})"
            )));
        }
        if version == cur_ver
            && generation == cur_gen
            && self.manifest.security_catalog_version.is_some()
        {
            return Ok(());
        }
        let mut new_manifest = self.manifest.clone();
        new_manifest.security_catalog_version = Some(version);
        new_manifest.security_catalog_generation = Some(generation);
        write_manifest_file(
            &self.dir,
            &new_manifest,
            self.max_frame_bytes,
            self.cipher.as_ref(),
        )?;
        self.manifest = new_manifest;
        Ok(())
    }

    /// Returns the data directory path.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns the configured maximum frame size in bytes.
    pub fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes
    }

    /// Returns the next monotonic live checkpoint generation counter (`ADR-0031`).
    pub fn next_checkpoint_generation(&self) -> u64 {
        self.manifest.checkpoint_generation.saturating_add(1)
    }

    /// Writes a chunked, AEAD-authenticated live checkpoint (`VDLC`/`VDLI` v2, `ADR-0031`) and
    /// atomically publishes it in `manifest.vdb` v2 before retiring old WAL and orphan files.
    pub fn checkpoint_chunked(
        &mut self,
        state: &CheckpointState,
        chunk_size_bytes: usize,
    ) -> Result<()> {
        let gen = self.next_checkpoint_generation();
        let (idx_name, _idx) = write_chunked_live_checkpoint(
            &self.dir,
            self.max_frame_bytes,
            self.cipher.as_ref(),
            state,
            gen,
            chunk_size_bytes,
        )?;
        self.publish_chunked_checkpoint_and_reclaim_wal(state.seq, gen, idx_name)
    }

    /// Atomically publishes a pre-written `VDLI` v2 chunked checkpoint index in `manifest.vdb` v2,
    /// performs sequence-bounded WAL reclamation preserving `seq > ckpt_seq`, and prunes orphaned
    /// temp / superseded-generation files strictly after the manifest becomes authoritative.
    pub fn publish_chunked_checkpoint_and_reclaim_wal(
        &mut self,
        ckpt_seq: u64,
        generation: u64,
        index_file_name: String,
    ) -> Result<()> {
        if generation == 0 || generation <= self.manifest.checkpoint_generation {
            return Err(VartaError::corruption(format!(
                "non-monotonic checkpoint generation {generation} <= {}",
                self.manifest.checkpoint_generation
            )));
        }
        if self.current_failpoint() == Failpoint::BeforeManifestReplace {
            return Err(VartaError::storage_error(
                "injected failpoint: BeforeManifestReplace",
            ));
        }
        let new_manifest = Manifest {
            format_version: FORMAT_VERSION_V2,
            encrypted: self.cipher.is_some(),
            checkpoint_seq: ckpt_seq,
            checkpoint_file: Some(index_file_name.clone()),
            wal_file: WAL_FILE.to_string(),
            checkpoint_generation: generation,
            checkpoint_chunked: true,
            security_catalog_version: self.manifest.security_catalog_version,
            security_catalog_generation: self.manifest.security_catalog_generation,
        };
        write_manifest_file(
            &self.dir,
            &new_manifest,
            self.max_frame_bytes,
            self.cipher.as_ref(),
        )?;
        self.manifest = new_manifest;
        self.last_seq = self.last_seq.max(ckpt_seq);
        self.reclaim_wal_after_seq(ckpt_seq)?;
        let _ = cleanup_orphan_live_checkpoints(&self.dir, generation, Some(&index_file_name));
        Ok(())
    }

    /// Atomically publishes a pre-written legacy v1 checkpoint artifact in `manifest.vdb` and
    /// performs sequence-bounded WAL reclamation, preserving all committed WAL entries with
    /// `seq > ckpt_seq`. Fails closed with `UnsupportedVersion` once promoted to format v2.
    pub fn publish_checkpoint_and_reclaim_wal(
        &mut self,
        ckpt_seq: u64,
        ckpt_name: String,
    ) -> Result<()> {
        self.ensure_v1_checkpoint_allowed()?;
        let _ = validate_single_component_name(&ckpt_name, "checkpoint_file")?;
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
            checkpoint_generation: self.manifest.checkpoint_generation,
            checkpoint_chunked: false,
            security_catalog_version: self.manifest.security_catalog_version,
            security_catalog_generation: self.manifest.security_catalog_generation,
        };
        write_manifest_file(
            &self.dir,
            &new_manifest,
            self.max_frame_bytes,
            self.cipher.as_ref(),
        )?;
        self.manifest = new_manifest;
        self.last_seq = self.last_seq.max(ckpt_seq);
        self.reclaim_wal_after_seq(ckpt_seq)
    }

    fn reclaim_wal_after_seq(&mut self, ckpt_seq: u64) -> Result<()> {
        self.wal_file
            .seek(SeekFrom::Start(0))
            .map_err(|e| VartaError::storage_error(format!("WAL seek error: {e}")))?;
        let wal_path = self.dir.join(WAL_FILE);
        let wal_tmp = self.dir.join(format!("{WAL_FILE}.reclaim.tmp"));
        {
            let tmp_file = File::create(&wal_tmp).map_err(|e| {
                VartaError::storage_error(format!("failed creating WAL reclaim temp file: {e}"))
            })?;
            let mut writer = BufWriter::new(tmp_file);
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
                    writer.write_all(&frame).map_err(|e| {
                        VartaError::storage_error(format!("failed writing reclaimed WAL: {e}"))
                    })?;
                }
            }
            writer.flush().map_err(|e| {
                VartaError::storage_error(format!("failed flushing reclaimed WAL: {e}"))
            })?;
            let inner = writer.into_inner().map_err(|e| {
                VartaError::storage_error(format!("failed finalizing reclaimed WAL writer: {e}"))
            })?;
            sync_file(&inner)?;
        }
        std::fs::rename(&wal_tmp, &wal_path).map_err(|e| {
            VartaError::storage_error(format!("failed replacing reclaimed WAL: {e}"))
        })?;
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
    let frame = encode_frame_with_version(
        MAGIC_MANIFEST,
        manifest.format_version,
        manifest.checkpoint_seq,
        &payload,
        max_frame_bytes,
        cipher,
    )?;
    atomic_write_and_replace(&dir.join(MANIFEST_TMP), &dir.join(MANIFEST_FILE), &frame)
}

/// Convenience helper returning the default chunk size (`4 MiB`) for chunked live checkpoints.
pub const fn default_live_ckpt_chunk_bytes() -> usize {
    DEFAULT_LIVE_CKPT_CHUNK_BYTES
}
