//! Bounded durable Change Data Capture (`CDC`) store (`OD-119`, `ADR-0017`).

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value as JsonValue};
use varta_security::{AeadCipher, EncryptionKey, NONCE_LEN};
use varta_txn::CommitSeq;
use varta_types::{json as vjson, Limits, Result, Value, VartaError};

/// Default maximum retained in-memory CDC events.
pub const DEFAULT_MAX_CDC_EVENTS: usize = 16_384;
/// Default maximum retained in-memory CDC bytes (16 MiB).
pub const DEFAULT_MAX_CDC_BYTES: usize = 16 * 1024 * 1024;
/// Default maximum bytes per rotated durable CDC segment (8 MiB).
pub const DEFAULT_MAX_CDC_SEGMENT_BYTES: usize = 8 * 1024 * 1024;
/// Default maximum number of retained durable CDC segments.
pub const DEFAULT_MAX_CDC_SEGMENTS: usize = 16;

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

/// Explicit gap descriptor returned when a consumer requests expired history (`OD-119`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdcGap {
    pub requested_after_seq: CommitSeq,
    pub earliest_available_seq: CommitSeq,
}

/// Result of a bounded CDC poll with explicit gap detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdcPollResult {
    pub events: Vec<CdcEvent>,
    pub gap_detected: Option<CdcGap>,
    pub earliest_available_seq: CommitSeq,
    pub latest_seq: CommitSeq,
}

/// Slow-consumer backpressure policy for [`CdcStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CdcBackpressurePolicy {
    /// Evict oldest events when buffer bounds are exceeded and report explicit `CdcGap` to lagging consumers.
    #[default]
    EvictWithGap,
    /// Reject new publications with `ResourceLimit` when a registered consumer exceeds `max_consumer_lag_events`.
    ReturnError,
}

/// Durability mode for [`CdcStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CdcDurabilityMode {
    /// Ephemeral bounded in-memory ring buffer.
    #[default]
    MemoryBounded,
    /// Bounded in-memory ring buffer backed by rotated durable change segments on disk.
    DurableSegments,
}

/// Configuration for [`CdcStore`] (`OD-119`, `ADR-0017`).
#[derive(Debug, Clone)]
pub struct CdcConfig {
    pub max_memory_events: usize,
    pub max_memory_bytes: usize,
    pub durability: CdcDurabilityMode,
    pub segment_dir: Option<PathBuf>,
    pub encryption_key: Option<EncryptionKey>,
    pub max_segment_bytes: usize,
    pub max_retained_segments: usize,
    pub max_consumer_lag_events: Option<u64>,
    pub backpressure: CdcBackpressurePolicy,
}

impl Default for CdcConfig {
    fn default() -> Self {
        Self {
            max_memory_events: DEFAULT_MAX_CDC_EVENTS,
            max_memory_bytes: DEFAULT_MAX_CDC_BYTES,
            durability: CdcDurabilityMode::MemoryBounded,
            segment_dir: None,
            encryption_key: None,
            max_segment_bytes: DEFAULT_MAX_CDC_SEGMENT_BYTES,
            max_retained_segments: DEFAULT_MAX_CDC_SEGMENTS,
            max_consumer_lag_events: None,
            backpressure: CdcBackpressurePolicy::EvictWithGap,
        }
    }
}

/// Persistent consumer offset record (`OD-119`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdcConsumerOffset {
    pub consumer_id: String,
    pub principal: String,
    pub committed_seq: CommitSeq,
}

/// Observable telemetry for [`CdcStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdcStats {
    pub queue_events: usize,
    pub queue_bytes: usize,
    pub earliest_memory_seq: CommitSeq,
    pub earliest_available_seq: CommitSeq,
    pub latest_seq: CommitSeq,
    pub evicted_memory_events: u64,
    pub retained_segments: usize,
    pub durable_bytes_on_disk: u64,
    pub registered_consumers: usize,
}

fn cdc_io_err(e: std::io::Error) -> VartaError {
    if e.kind() == std::io::ErrorKind::InvalidData {
        VartaError::corruption(format!("corrupt CDC segment data: {e}"))
    } else {
        VartaError::internal(format!("CDC segment I/O failed: {e}"))
    }
}

/// Decodes raw CDC segment bytes (`cdc_<seq>.seg`) using the production line decoder (`KL-03`).
pub fn decode_cdc_segment_bytes(
    data: &[u8],
    encryption_key: Option<&EncryptionKey>,
) -> Result<Vec<CdcEvent>> {
    let cipher = encryption_key.map(AeadCipher::new);
    DurableCdcWriter::read_segment_events_reader(std::io::Cursor::new(data), cipher.as_ref())
}

/// Decodes raw CDC consumer offsets JSON (`offsets.json`) using the production offset parser (`KL-03`).
pub fn decode_cdc_offsets_bytes(data: &[u8]) -> Result<BTreeMap<String, CdcConsumerOffset>> {
    let obj: JsonValue = serde_json::from_slice(data)
        .map_err(|e| VartaError::corruption(format!("corrupt cdc offsets: {e}")))?;
    let map = obj
        .as_object()
        .ok_or_else(|| VartaError::corruption("corrupt cdc offsets: expected JSON object"))?;
    let mut loaded = BTreeMap::new();
    for (k, val) in map {
        let cid = val["consumer_id"]
            .as_str()
            .unwrap_or(k.as_str())
            .to_string();
        let prin = val["principal"]
            .as_str()
            .ok_or_else(|| VartaError::corruption("missing offset principal"))?
            .to_string();
        let seq = val["committed_seq"]
            .as_u64()
            .ok_or_else(|| VartaError::corruption("missing offset seq"))?;
        loaded.insert(
            k.clone(),
            CdcConsumerOffset {
                consumer_id: cid,
                principal: prin,
                committed_seq: seq,
            },
        );
    }
    Ok(loaded)
}

fn estimate_cdc_event_bytes(ev: &CdcEvent) -> usize {
    let doc_bytes = ev.doc.as_ref().map_or(0, |m| {
        m.iter()
            .map(|(k, v)| k.len() + estimate_value_bytes(v) + 16)
            .sum()
    });
    std::mem::size_of::<CdcEvent>() + ev.collection.len() + ev.id.len() + doc_bytes
}

fn estimate_value_bytes(v: &Value) -> usize {
    match v {
        Value::String(s) => s.len() + 24,
        Value::Bytes(b) => b.len() + 24,
        Value::Array(a) => a.iter().map(estimate_value_bytes).sum::<usize>() + 24,
        Value::Object(o) => {
            o.iter()
                .map(|(k, val)| k.len() + estimate_value_bytes(val) + 16)
                .sum::<usize>()
                + 24
        }
        _ => std::mem::size_of::<Value>(),
    }
}

struct DurableCdcWriter {
    dir: PathBuf,
    cipher: Option<AeadCipher>,
    max_segment_bytes: usize,
    max_retained_segments: usize,
    current_seg_idx: u64,
    current_seg_bytes: usize,
    writer: BufWriter<File>,
    segments: VecDeque<(u64, PathBuf, CommitSeq)>, // (seg_idx, path, first_seq)
    inject_write_failure: bool,
}

impl std::fmt::Debug for DurableCdcWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableCdcWriter")
            .field("dir", &self.dir)
            .field("current_seg_idx", &self.current_seg_idx)
            .field("segments_len", &self.segments.len())
            .finish()
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Result<Vec<u8>> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(VartaError::corruption("odd hex length in CDC segment"));
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| VartaError::corruption("invalid hex char in CDC segment"))?;
        let lo = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| VartaError::corruption("invalid hex char in CDC segment"))?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

fn event_to_json(ev: &CdcEvent) -> Result<Vec<u8>> {
    let op_str = match ev.op {
        CdcOp::Put => "put",
        CdcOp::Delete => "delete",
    };
    let doc_json = ev
        .doc
        .as_ref()
        .map(|m| vjson::to_canonical_json(&Value::Object(m.clone())));
    serde_json::to_vec(&json!({
        "seq": ev.seq,
        "collection": ev.collection,
        "id": ev.id,
        "op": op_str,
        "doc": doc_json,
    }))
    .map_err(|e| VartaError::internal(format!("cdc serialize failed: {e}")))
}

fn event_from_json(bytes: &[u8]) -> Result<CdcEvent> {
    let v: JsonValue = serde_json::from_slice(bytes)
        .map_err(|e| VartaError::corruption(format!("corrupt cdc event json: {e}")))?;
    let seq = v["seq"]
        .as_u64()
        .ok_or_else(|| VartaError::corruption("missing cdc seq"))?;
    let collection = v["collection"]
        .as_str()
        .ok_or_else(|| VartaError::corruption("missing cdc collection"))?
        .to_string();
    let id = v["id"]
        .as_str()
        .ok_or_else(|| VartaError::corruption("missing cdc id"))?
        .to_string();
    let op = match v["op"].as_str() {
        Some("put") => CdcOp::Put,
        Some("delete") => CdcOp::Delete,
        _ => return Err(VartaError::corruption("invalid cdc op")),
    };
    let doc = if v["doc"].is_null() {
        None
    } else {
        match vjson::from_canonical_json_str(&v["doc"].to_string(), &Limits::default())? {
            Value::Object(m) => Some(m),
            _ => return Err(VartaError::corruption("cdc doc must be object")),
        }
    };
    Ok(CdcEvent {
        seq,
        collection,
        id,
        op,
        doc,
    })
}

impl DurableCdcWriter {
    fn segment_path(dir: &Path, seg_idx: u64) -> PathBuf {
        dir.join(format!("cdc_{seg_idx:06}.seg"))
    }

    fn offsets_path(dir: &Path) -> PathBuf {
        dir.join("offsets.json")
    }

    fn list_segment_files(dir: &Path) -> Result<Vec<(u64, PathBuf)>> {
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).map_err(cdc_io_err)? {
            let p = entry.map_err(cdc_io_err)?.path();
            if !p.is_file() {
                continue;
            }
            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                if let Some(rest) = name
                    .strip_prefix("cdc_")
                    .and_then(|s| s.strip_suffix(".seg"))
                {
                    if let Ok(idx) = rest.parse::<u64>() {
                        out.push((idx, p));
                    }
                }
            }
        }
        out.sort_by_key(|(idx, _)| *idx);
        Ok(out)
    }

    fn decode_line(line: &str, cipher: Option<&AeadCipher>) -> Result<CdcEvent> {
        let trimmed = line.trim();
        if let Some(c) = cipher {
            let raw = hex_decode(trimmed)?;
            if raw.len() < NONCE_LEN {
                return Err(VartaError::corruption("truncated cdc ciphertext"));
            }
            let nonce: &[u8; NONCE_LEN] = raw[..NONCE_LEN]
                .try_into()
                .map_err(|_| VartaError::corruption("invalid cdc nonce"))?;
            let pt = c
                .open(nonce, &raw[NONCE_LEN..], b"varta-cdc-v1")
                .map_err(|e| {
                    VartaError::corruption(format!("cdc AEAD verification failed: {e}"))
                })?;
            event_from_json(&pt)
        } else {
            event_from_json(trimmed.as_bytes())
        }
    }

    fn read_segment_events_reader<R: std::io::Read>(
        reader: R,
        cipher: Option<&AeadCipher>,
    ) -> Result<Vec<CdcEvent>> {
        let reader = BufReader::new(reader);
        let mut out = Vec::new();
        for line_res in reader.lines() {
            let line = line_res.map_err(cdc_io_err)?;
            if line.trim().is_empty() {
                continue;
            }
            out.push(Self::decode_line(&line, cipher)?);
        }
        Ok(out)
    }

    fn read_segment_events(path: &Path, cipher: Option<&AeadCipher>) -> Result<Vec<CdcEvent>> {
        let file = File::open(path).map_err(cdc_io_err)?;
        Self::read_segment_events_reader(file, cipher)
    }

    fn encode_event(&self, ev: &CdcEvent) -> Result<String> {
        let pt = event_to_json(ev)?;
        if let Some(ref c) = self.cipher {
            let (nonce, ct) = c.seal(&pt, b"varta-cdc-v1")?;
            let mut combined = Vec::with_capacity(NONCE_LEN + ct.len());
            combined.extend_from_slice(&nonce);
            combined.extend_from_slice(&ct);
            Ok(hex_encode(&combined))
        } else {
            String::from_utf8(pt).map_err(|e| VartaError::internal(format!("cdc utf8 error: {e}")))
        }
    }

    fn append_event(&mut self, ev: &CdcEvent) -> Result<()> {
        if self.inject_write_failure {
            return Err(VartaError::internal(
                "simulated CDC segment write failure (disk full)",
            ));
        }
        let encoded = self.encode_event(ev)?;
        let line_bytes = encoded.len() + 1;
        if self.current_seg_bytes > 0
            && self.current_seg_bytes + line_bytes > self.max_segment_bytes
        {
            self.writer.flush().map_err(cdc_io_err)?;
            let _ = self.writer.get_ref().sync_data();
            self.current_seg_idx = self.current_seg_idx.saturating_add(1);
            let next_path = Self::segment_path(&self.dir, self.current_seg_idx);
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&next_path)
                .map_err(cdc_io_err)?;
            self.writer = BufWriter::new(file);
            self.current_seg_bytes = 0;
            self.segments
                .push_back((self.current_seg_idx, next_path, ev.seq));
            while self.segments.len() > self.max_retained_segments {
                if let Some((_, old_path, _)) = self.segments.pop_front() {
                    let _ = fs::remove_file(old_path);
                }
            }
        }
        if let Some(last) = self.segments.back_mut() {
            if last.2 == 0 {
                last.2 = ev.seq;
            }
        }
        writeln!(self.writer, "{encoded}").map_err(cdc_io_err)?;
        self.current_seg_bytes += line_bytes;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.writer.flush().map_err(cdc_io_err)?;
        self.writer.get_ref().sync_data().map_err(cdc_io_err)?;
        Ok(())
    }

    fn persist_offsets(&self, offsets: &BTreeMap<String, CdcConsumerOffset>) -> Result<()> {
        if self.inject_write_failure {
            return Err(VartaError::internal(
                "simulated CDC offset write failure (disk full)",
            ));
        }
        let tmp_path = self.dir.join("offsets.tmp");
        let target_path = Self::offsets_path(&self.dir);
        let mut map = serde_json::Map::new();
        for (k, off) in offsets {
            map.insert(
                k.clone(),
                json!({
                    "consumer_id": off.consumer_id,
                    "principal": off.principal,
                    "committed_seq": off.committed_seq,
                }),
            );
        }
        let data = serde_json::to_vec_pretty(&JsonValue::Object(map))
            .map_err(|e| VartaError::internal(format!("cdc offsets serialize failed: {e}")))?;
        {
            let mut f = File::create(&tmp_path).map_err(cdc_io_err)?;
            f.write_all(&data).map_err(cdc_io_err)?;
            f.sync_data().map_err(cdc_io_err)?;
        }
        fs::rename(&tmp_path, &target_path).map_err(cdc_io_err)?;
        Ok(())
    }
}

#[derive(Debug)]
struct CdcState {
    events: VecDeque<CdcEvent>,
    in_memory_bytes: usize,
    max_events: usize,
    max_bytes: usize,
    earliest_available_seq: CommitSeq,
    latest_seq: CommitSeq,
    evicted_memory_events: u64,
    max_consumer_lag_events: Option<u64>,
    backpressure: CdcBackpressurePolicy,
    consumers: BTreeMap<String, CdcConsumerOffset>,
    durable: Option<DurableCdcWriter>,
}

/// Bounded, commit-ordered CDC stream with optional durable segments & consumer offsets (`OD-119`).
#[derive(Debug)]
pub struct CdcStore {
    state: Mutex<CdcState>,
}

impl Default for CdcStore {
    fn default() -> Self {
        Self {
            state: Mutex::new(CdcState {
                events: VecDeque::new(),
                in_memory_bytes: 0,
                max_events: DEFAULT_MAX_CDC_EVENTS,
                max_bytes: DEFAULT_MAX_CDC_BYTES,
                earliest_available_seq: 0,
                latest_seq: 0,
                evicted_memory_events: 0,
                max_consumer_lag_events: None,
                backpressure: CdcBackpressurePolicy::EvictWithGap,
                consumers: BTreeMap::new(),
                durable: None,
            }),
        }
    }
}

impl CdcStore {
    /// Opens or creates a [`CdcStore`] from [`CdcConfig`], recovering any durable segments & offsets.
    pub fn open(cfg: CdcConfig) -> Result<Self> {
        let mut state = CdcState {
            events: VecDeque::new(),
            in_memory_bytes: 0,
            max_events: cfg.max_memory_events.max(1),
            max_bytes: cfg.max_memory_bytes.max(512),
            earliest_available_seq: 0,
            latest_seq: 0,
            evicted_memory_events: 0,
            max_consumer_lag_events: cfg.max_consumer_lag_events,
            backpressure: cfg.backpressure,
            consumers: BTreeMap::new(),
            durable: None,
        };

        if cfg.durability == CdcDurabilityMode::DurableSegments {
            let dir = cfg.segment_dir.ok_or_else(|| {
                VartaError::invalid_query("DurableSegments CDC mode requires segment_dir")
            })?;
            fs::create_dir_all(&dir).map_err(cdc_io_err)?;
            let cipher = cfg.encryption_key.as_ref().map(AeadCipher::new);
            let files = DurableCdcWriter::list_segment_files(&dir)?;
            let mut segments = VecDeque::new();
            for (seg_idx, path) in &files {
                let seg_events = DurableCdcWriter::read_segment_events(path, cipher.as_ref())?;
                let first_seq = seg_events.first().map_or(0, |e| e.seq);
                segments.push_back((*seg_idx, path.clone(), first_seq));
                for ev in seg_events {
                    if state.earliest_available_seq == 0 {
                        state.earliest_available_seq = ev.seq;
                    }
                    state.latest_seq = state.latest_seq.max(ev.seq);
                    Self::push_ring(&mut state, ev);
                }
            }
            let offsets_path = DurableCdcWriter::offsets_path(&dir);
            if offsets_path.exists() {
                let raw = fs::read(&offsets_path).map_err(cdc_io_err)?;
                state.consumers = decode_cdc_offsets_bytes(&raw)?;
            }
            let next_seg_idx = segments
                .back()
                .map_or(1, |(idx, _, _)| idx.saturating_add(1));
            let active_path = DurableCdcWriter::segment_path(&dir, next_seg_idx);
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&active_path)
                .map_err(cdc_io_err)?;
            segments.push_back((next_seg_idx, active_path, 0));
            while segments.len() > cfg.max_retained_segments.max(1) {
                if let Some((_, old_path, _)) = segments.pop_front() {
                    let _ = fs::remove_file(old_path);
                }
            }
            if let Some((_, _, first_s)) = segments.front() {
                if *first_s > 0 {
                    state.earliest_available_seq = *first_s;
                }
            }
            state.durable = Some(DurableCdcWriter {
                dir,
                cipher,
                max_segment_bytes: cfg.max_segment_bytes.max(512),
                max_retained_segments: cfg.max_retained_segments.max(1),
                current_seg_idx: next_seg_idx,
                current_seg_bytes: 0,
                writer: BufWriter::new(file),
                segments,
                inject_write_failure: false,
            });
        }

        Ok(Self {
            state: Mutex::new(state),
        })
    }

    fn push_ring(state: &mut CdcState, ev: CdcEvent) {
        let ev_bytes = estimate_cdc_event_bytes(&ev);
        while !state.events.is_empty()
            && (state.events.len() >= state.max_events
                || state.in_memory_bytes + ev_bytes > state.max_bytes)
        {
            if let Some(evicted) = state.events.pop_front() {
                state.in_memory_bytes = state
                    .in_memory_bytes
                    .saturating_sub(estimate_cdc_event_bytes(&evicted));
                state.evicted_memory_events = state.evicted_memory_events.saturating_add(1);
            }
        }
        state.in_memory_bytes = state.in_memory_bytes.saturating_add(ev_bytes);
        state.events.push_back(ev);
        if state.durable.is_none() {
            state.earliest_available_seq = state.events.front().map_or(0, |e| e.seq);
        }
    }

    /// Publishes a committed mutation batch to the CDC stream.
    pub fn publish_batch(&self, batch: Vec<CdcEvent>) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("cdc_store lock poisoned"))?;
        if guard.backpressure == CdcBackpressurePolicy::ReturnError {
            if let Some(max_lag) = guard.max_consumer_lag_events {
                for off in guard.consumers.values() {
                    let lag = guard.latest_seq.saturating_sub(off.committed_seq);
                    if lag >= max_lag {
                        return Err(VartaError::resource_limit(format!(
                            "CDC consumer '{}' lag ({lag}) reached backpressure limit ({max_lag})",
                            off.consumer_id
                        )));
                    }
                }
            }
        }
        for ev in batch {
            let first_s_opt = if let Some(ref mut durable) = guard.durable {
                durable.append_event(&ev)?;
                Some(durable.segments.front().map_or(0, |s| s.2))
            } else {
                None
            };
            if let Some(first_s) = first_s_opt {
                if guard.earliest_available_seq == 0 {
                    guard.earliest_available_seq = ev.seq;
                } else if first_s > 0 {
                    guard.earliest_available_seq = first_s;
                }
            }
            guard.latest_seq = guard.latest_seq.max(ev.seq);
            Self::push_ring(&mut guard, ev);
        }
        Ok(())
    }

    /// Reads committed CDC events strictly after `after_seq` with explicit gap detection.
    pub fn poll_since(&self, after_seq: CommitSeq, limit: usize) -> Result<CdcPollResult> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("cdc_store lock poisoned"))?;
        let earliest = guard.earliest_available_seq;
        let latest = guard.latest_seq;
        let gap_detected = if earliest > 1 && after_seq.saturating_add(1) < earliest {
            Some(CdcGap {
                requested_after_seq: after_seq,
                earliest_available_seq: earliest,
            })
        } else {
            None
        };

        let earliest_mem = guard.events.front().map_or(u64::MAX, |e| e.seq);
        let mut events = Vec::new();
        if after_seq < earliest_mem && guard.durable.is_some() {
            if let Some(ref mut durable) = guard.durable {
                let _ = durable.flush();
                let paths: Vec<PathBuf> =
                    durable.segments.iter().map(|(_, p, _)| p.clone()).collect();
                let cipher = durable.cipher.as_ref();
                for p in paths {
                    for ev in DurableCdcWriter::read_segment_events(&p, cipher)? {
                        if ev.seq > after_seq {
                            events.push(ev);
                            if events.len() >= limit {
                                return Ok(CdcPollResult {
                                    events,
                                    gap_detected,
                                    earliest_available_seq: earliest,
                                    latest_seq: latest,
                                });
                            }
                        }
                    }
                }
            }
        } else {
            for ev in guard.events.iter() {
                if ev.seq > after_seq {
                    events.push(ev.clone());
                    if events.len() >= limit {
                        break;
                    }
                }
            }
        }
        Ok(CdcPollResult {
            events,
            gap_detected,
            earliest_available_seq: earliest,
            latest_seq: latest,
        })
    }

    /// Commits a persistent consumer offset (`consumer_id`, scoped by `principal`).
    pub fn commit_offset(
        &self,
        consumer_id: impl Into<String>,
        principal: impl Into<String>,
        seq: CommitSeq,
    ) -> Result<()> {
        let cid = consumer_id.into();
        let prin = principal.into();
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("cdc_store lock poisoned"))?;
        if let Some(existing) = guard.consumers.get(&cid) {
            if existing.principal != prin {
                return Err(VartaError::forbidden(
                    "CDC consumer offset belongs to a different principal",
                ));
            }
        }
        guard.consumers.insert(
            cid.clone(),
            CdcConsumerOffset {
                consumer_id: cid,
                principal: prin,
                committed_seq: seq,
            },
        );
        let snapshot = guard.consumers.clone();
        if let Some(ref durable) = guard.durable {
            durable.persist_offsets(&snapshot)?;
        }
        Ok(())
    }

    /// Retrieves a consumer's persisted committed offset.
    pub fn get_offset(&self, consumer_id: &str, principal: &str) -> Result<Option<CommitSeq>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("cdc_store lock poisoned"))?;
        match guard.consumers.get(consumer_id) {
            None => Ok(None),
            Some(off) if off.principal != principal => Err(VartaError::forbidden(
                "CDC consumer offset belongs to a different principal",
            )),
            Some(off) => Ok(Some(off.committed_seq)),
        }
    }

    /// Flushes any buffered durable CDC writes to disk.
    pub fn flush(&self) -> Result<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("cdc_store lock poisoned"))?;
        if let Some(ref mut durable) = guard.durable {
            durable.flush()?;
        }
        Ok(())
    }

    /// Returns observable CDC queue, retention, and consumer telemetry.
    pub fn stats(&self) -> Result<CdcStats> {
        let guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("cdc_store lock poisoned"))?;
        let earliest_memory_seq = guard.events.front().map_or(0, |e| e.seq);
        let (retained_segments, durable_bytes_on_disk) = match guard.durable {
            Some(ref d) => {
                let bytes = d
                    .segments
                    .iter()
                    .filter_map(|(_, p, _)| fs::metadata(p).ok().map(|m| m.len()))
                    .sum();
                (d.segments.len(), bytes)
            }
            None => (0, 0),
        };
        Ok(CdcStats {
            queue_events: guard.events.len(),
            queue_bytes: guard.in_memory_bytes,
            earliest_memory_seq,
            earliest_available_seq: guard.earliest_available_seq,
            latest_seq: guard.latest_seq,
            evicted_memory_events: guard.evicted_memory_events,
            retained_segments,
            durable_bytes_on_disk,
            registered_consumers: guard.consumers.len(),
        })
    }

    /// Injects a disk-full / writer failure in tests.
    #[doc(hidden)]
    pub fn set_write_failure_for_test(&self, fail: bool) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some(ref mut d) = guard.durable {
                d.inject_write_failure = fail;
            }
        }
    }
}
