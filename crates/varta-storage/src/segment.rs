//! P2 immutable encrypted disk segments (`VDBS` v2), bounded hybrid block cache,
//! and streaming k-way compaction with MVCC version reclamation (ADR-0006).

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use varta_security::AeadCipher;
use varta_types::{Result, VartaError};

use crate::format::{
    decode_frame_with_version, encode_frame_with_version, FrameRead, FORMAT_VERSION_V2,
    MAGIC_SEGMENT,
};
use crate::platform::{sync_dir, sync_file};

/// Default target plaintext size per segment data block (16 KiB).
pub const DEFAULT_BLOCK_TARGET_BYTES: usize = 16 * 1024;
const TRAILER_LEN: usize = 16; // footer_offset (u64) + footer_len (u32) + magic ([u8; 4])

/// Single MVCC record version stored inside a `VDBS` v2 segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentRecord {
    /// Collection name.
    pub collection: String,
    /// Document `_id`.
    pub id: String,
    /// Commit sequence number (higher is newer).
    pub commit_seq: u64,
    /// Canonical JSON document payload, or `None` for a tombstone deletion.
    pub doc_canonical_json: Option<String>,
}

impl SegmentRecord {
    /// Canonical sort order: `(collection ASC, id ASC, commit_seq DESC)`.
    pub fn cmp_key(&self, other: &Self) -> CmpOrdering {
        self.collection
            .cmp(&other.collection)
            .then_with(|| self.id.cmp(&other.id))
            .then_with(|| other.commit_seq.cmp(&self.commit_seq))
    }

    fn estimated_bytes(&self) -> usize {
        self.collection.len()
            + self.id.len()
            + self.doc_canonical_json.as_ref().map_or(0, String::len)
            + 64
    }
}

/// Deterministic double-hashed Bloom filter for `(collection, id)` point-lookup pruning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BloomFilter {
    bits: Vec<u8>,
    num_bits: usize,
    num_hashes: u32,
}

impl BloomFilter {
    /// Creates a Bloom filter sized for `expected_items` (~10 bits/item, 7 hashes).
    pub fn with_capacity(expected_items: usize) -> Self {
        let num_bits = expected_items.saturating_mul(10).max(64);
        let num_bytes = num_bits.div_ceil(8);
        Self {
            bits: vec![0u8; num_bytes],
            num_bits: num_bytes * 8,
            num_hashes: 7,
        }
    }

    /// Inserts `(collection, id)` into the filter.
    pub fn insert(&mut self, collection: &str, id: &str) {
        let (h1, h2) = Self::hash_pair(collection, id);
        for i in 0..self.num_hashes {
            let idx = Self::probe_index(h1, h2, i, self.num_bits);
            self.bits[idx / 8] |= 1u8 << (idx % 8);
        }
    }

    /// Returns `false` if `(collection, id)` is definitely absent; `true` if possibly present.
    pub fn may_contain(&self, collection: &str, id: &str) -> bool {
        if self.num_bits == 0 || self.bits.is_empty() {
            return true;
        }
        let (h1, h2) = Self::hash_pair(collection, id);
        for i in 0..self.num_hashes {
            let idx = Self::probe_index(h1, h2, i, self.num_bits);
            if (self.bits[idx / 8] & (1u8 << (idx % 8))) == 0 {
                return false;
            }
        }
        true
    }

    fn probe_index(h1: u64, h2: u64, i: u32, num_bits: usize) -> usize {
        let combined = h1.wrapping_add(u64::from(i).wrapping_mul(h2));
        (combined % (num_bits as u64)) as usize
    }

    fn hash_pair(collection: &str, id: &str) -> (u64, u64) {
        let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
        let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
        for b in collection
            .as_bytes()
            .iter()
            .chain([0xffu8].iter())
            .chain(id.as_bytes().iter())
        {
            h1 ^= u64::from(*b);
            h1 = h1.wrapping_mul(0x0100_0000_01b3);
            h2 = h2.rotate_left(7) ^ u64::from(*b);
            h2 = h2.wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        (h1, h2 | 1)
    }
}

/// Sparse index entry pointing to a single encrypted data block inside a segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparseIndexEntry {
    /// First collection in the block.
    pub first_collection: String,
    /// First `_id` in the block.
    pub first_id: String,
    /// First `commit_seq` in the block.
    pub first_seq: u64,
    /// Byte offset of the framed block within the segment file.
    pub offset: u64,
    /// Total framed byte length on disk.
    pub len: u32,
    /// Sequential block identifier (also used as frame `seq`).
    pub block_id: u64,
}

/// Segment metadata footer stored before the 16-byte file trailer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentFooter {
    /// On-disk format version (`2`).
    pub format_version: u16,
    /// Unique segment identifier.
    pub segment_id: u64,
    /// Compaction level (`0` = L0 flush, `1+` = compacted).
    pub level: u8,
    /// Minimum `commit_seq` present in this segment.
    pub min_seq: u64,
    /// Maximum `commit_seq` present in this segment.
    pub max_seq: u64,
    /// Total number of MVCC records in this segment.
    pub entry_count: u64,
    /// Byte offset of the Bloom filter frame.
    pub bloom_offset: u64,
    /// Framed byte length of the Bloom filter.
    pub bloom_len: u32,
    /// Byte offset of the sparse index frame.
    pub index_offset: u64,
    /// Framed byte length of the sparse index.
    pub index_len: u32,
}

/// Configuration for [`HybridBlockCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HybridCacheConfig {
    /// Hard RAM budget in bytes for cached decoded segment blocks.
    pub max_cache_bytes: usize,
}

impl Default for HybridCacheConfig {
    fn default() -> Self {
        Self {
            max_cache_bytes: 64 * 1024 * 1024, // 64 MiB
        }
    }
}

/// Observability counters for [`HybridBlockCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HybridCacheStats {
    /// Cache hits.
    pub hits: u64,
    /// Cache misses.
    pub misses: u64,
    /// Clean blocks evicted due to `max_cache_bytes`.
    pub evictions: u64,
    /// Current estimated RAM usage in bytes.
    pub current_bytes: usize,
    /// Configured maximum byte budget.
    pub max_bytes: usize,
}

#[derive(Debug)]
struct CachedBlock {
    records: Arc<Vec<SegmentRecord>>,
    bytes: usize,
}

#[derive(Debug)]
struct HybridCacheInner {
    max_bytes: usize,
    current_bytes: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
    order: VecDeque<(u64, u64)>,
    entries: std::collections::HashMap<(u64, u64), CachedBlock>,
}

/// Bounded adaptive LRU cache for clean decoded `VDBS` segment blocks.
///
/// Eviction only drops clean persisted blocks from RAM and never loses committed writes.
#[derive(Debug)]
pub struct HybridBlockCache {
    inner: Mutex<HybridCacheInner>,
}

impl HybridBlockCache {
    /// Creates a new [`HybridBlockCache`] with the configured byte budget.
    pub fn new(config: HybridCacheConfig) -> Self {
        Self {
            inner: Mutex::new(HybridCacheInner {
                max_bytes: config.max_cache_bytes,
                current_bytes: 0,
                hits: 0,
                misses: 0,
                evictions: 0,
                order: VecDeque::new(),
                entries: std::collections::HashMap::new(),
            }),
        }
    }

    /// Looks up `(segment_id, block_id)` in the cache and updates LRU recency on hit.
    pub fn get(&self, segment_id: u64, block_id: u64) -> Option<Arc<Vec<SegmentRecord>>> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (segment_id, block_id);
        if let Some(entry) = guard.entries.get(&key) {
            let cloned = Arc::clone(&entry.records);
            guard.hits = guard.hits.saturating_add(1);
            guard.order.retain(|k| *k != key);
            guard.order.push_back(key);
            return Some(cloned);
        }
        guard.misses = guard.misses.saturating_add(1);
        None
    }

    /// Inserts a decoded block into the cache, evicting LRU blocks if needed to stay within `max_bytes`.
    pub fn insert(&self, segment_id: u64, block_id: u64, records: Arc<Vec<SegmentRecord>>) {
        let block_bytes: usize = records.iter().map(SegmentRecord::estimated_bytes).sum();
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.max_bytes == 0 || block_bytes > guard.max_bytes {
            return;
        }
        let key = (segment_id, block_id);
        if let Some(old) = guard.entries.remove(&key) {
            guard.current_bytes = guard.current_bytes.saturating_sub(old.bytes);
            guard.order.retain(|k| *k != key);
        }
        while guard.current_bytes.saturating_add(block_bytes) > guard.max_bytes {
            let Some(evict_key) = guard.order.pop_front() else {
                break;
            };
            if let Some(evicted) = guard.entries.remove(&evict_key) {
                guard.current_bytes = guard.current_bytes.saturating_sub(evicted.bytes);
                guard.evictions = guard.evictions.saturating_add(1);
            }
        }
        guard.current_bytes = guard.current_bytes.saturating_add(block_bytes);
        guard.order.push_back(key);
        guard.entries.insert(
            key,
            CachedBlock {
                records,
                bytes: block_bytes,
            },
        );
    }

    /// Returns a snapshot of cache hit/miss/eviction statistics.
    pub fn stats(&self) -> HybridCacheStats {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        HybridCacheStats {
            hits: guard.hits,
            misses: guard.misses,
            evictions: guard.evictions,
            current_bytes: guard.current_bytes,
            max_bytes: guard.max_bytes,
        }
    }
}

/// Options for writing a `VDBS` v2 segment.
#[derive(Debug, Clone, Copy)]
pub struct SegmentWriteOptions {
    /// Segment identifier.
    pub segment_id: u64,
    /// Compaction level (`0` for memtable flush).
    pub level: u8,
    /// Target plaintext size per data block.
    pub block_target_bytes: usize,
    /// Maximum framed block size.
    pub max_frame_bytes: usize,
}

impl SegmentWriteOptions {
    /// Creates default options for a given `segment_id` and `level`.
    pub fn new(segment_id: u64, level: u8) -> Self {
        Self {
            segment_id,
            level,
            block_target_bytes: DEFAULT_BLOCK_TARGET_BYTES,
            max_frame_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Streaming writer for immutable encrypted `VDBS` v2 disk segments.
#[derive(Debug)]
pub struct SegmentWriter {
    path: PathBuf,
    file: File,
    opts: SegmentWriteOptions,
    cipher: Option<AeadCipher>,
    current_block: Vec<SegmentRecord>,
    current_block_bytes: usize,
    offset: u64,
    next_block_id: u64,
    min_seq: u64,
    max_seq: u64,
    entry_count: u64,
    sparse_index: Vec<SparseIndexEntry>,
    bloom: BloomFilter,
    last_record: Option<SegmentRecord>,
}

impl SegmentWriter {
    /// Creates a new segment file at `path` (overwriting any incomplete temp file).
    pub fn create(
        path: impl AsRef<Path>,
        opts: SegmentWriteOptions,
        expected_entries: usize,
        cipher: Option<AeadCipher>,
    ) -> Result<Self> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| {
                    VartaError::storage_error(format!(
                        "failed to create segment directory '{}': {e}",
                        parent.display()
                    ))
                })?;
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .read(true)
            .open(path_ref)
            .map_err(|e| {
                VartaError::storage_error(format!(
                    "failed to create segment '{}': {e}",
                    path_ref.display()
                ))
            })?;
        Ok(Self {
            path: path_ref.to_path_buf(),
            file,
            opts,
            cipher,
            current_block: Vec::new(),
            current_block_bytes: 0,
            offset: 0,
            next_block_id: 1,
            min_seq: u64::MAX,
            max_seq: 0,
            entry_count: 0,
            sparse_index: Vec::new(),
            bloom: BloomFilter::with_capacity(expected_entries),
            last_record: None,
        })
    }

    /// Appends a sorted [`SegmentRecord`] to the segment.
    ///
    /// Records must be supplied in `(collection ASC, id ASC, commit_seq DESC)` order.
    pub fn push(&mut self, record: SegmentRecord) -> Result<()> {
        if let Some(prev) = &self.last_record {
            if prev.cmp_key(&record) == CmpOrdering::Greater {
                return Err(VartaError::invalid_query(
                    "segment records must be appended in sorted (collection, id, seq desc) order",
                ));
            }
        }
        self.min_seq = self.min_seq.min(record.commit_seq);
        self.max_seq = self.max_seq.max(record.commit_seq);
        self.entry_count = self.entry_count.saturating_add(1);
        self.bloom.insert(&record.collection, &record.id);

        let est = record.estimated_bytes();
        self.last_record = Some(record.clone());
        self.current_block.push(record);
        self.current_block_bytes = self.current_block_bytes.saturating_add(est);

        if self.current_block_bytes >= self.opts.block_target_bytes {
            self.flush_block()?;
        }
        Ok(())
    }

    fn flush_block(&mut self) -> Result<()> {
        if self.current_block.is_empty() {
            return Ok(());
        }
        let first = self.current_block[0].clone();
        let plaintext = serde_json::to_vec(&self.current_block)
            .map_err(|e| VartaError::internal(format!("failed to serialize segment block: {e}")))?;
        let block_id = self.next_block_id;
        self.next_block_id = self.next_block_id.saturating_add(1);

        let frame = encode_frame_with_version(
            MAGIC_SEGMENT,
            FORMAT_VERSION_V2,
            block_id,
            &plaintext,
            self.opts.max_frame_bytes,
            self.cipher.as_ref(),
        )?;
        let frame_len = u32::try_from(frame.len())
            .map_err(|_| VartaError::resource_limit("segment block frame exceeds u32::MAX"))?;
        self.file.write_all(&frame).map_err(|e| {
            VartaError::storage_error(format!(
                "failed writing segment block to '{}': {e}",
                self.path.display()
            ))
        })?;

        self.sparse_index.push(SparseIndexEntry {
            first_collection: first.collection,
            first_id: first.id,
            first_seq: first.commit_seq,
            offset: self.offset,
            len: frame_len,
            block_id,
        });
        self.offset = self.offset.saturating_add(u64::from(frame_len));
        self.current_block.clear();
        self.current_block_bytes = 0;
        Ok(())
    }

    /// Finalizes the segment by flushing remaining records, Bloom filter, sparse index,
    /// footer, trailer, and executing `sync_file` + `sync_dir`.
    pub fn finish(mut self) -> Result<SegmentFooter> {
        self.flush_block()?;

        let bloom_bytes = serde_json::to_vec(&self.bloom).map_err(|e| {
            VartaError::internal(format!("failed to serialize segment bloom filter: {e}"))
        })?;
        let bloom_frame = encode_frame_with_version(
            MAGIC_SEGMENT,
            FORMAT_VERSION_V2,
            self.next_block_id,
            &bloom_bytes,
            self.opts.max_frame_bytes,
            self.cipher.as_ref(),
        )?;
        self.next_block_id = self.next_block_id.saturating_add(1);
        let bloom_offset = self.offset;
        let bloom_len = u32::try_from(bloom_frame.len())
            .map_err(|_| VartaError::resource_limit("bloom frame exceeds u32::MAX"))?;
        self.file
            .write_all(&bloom_frame)
            .map_err(|e| VartaError::storage_error(format!("failed writing bloom filter: {e}")))?;
        self.offset = self.offset.saturating_add(u64::from(bloom_len));

        let index_bytes = serde_json::to_vec(&self.sparse_index).map_err(|e| {
            VartaError::internal(format!("failed to serialize segment sparse index: {e}"))
        })?;
        let index_frame = encode_frame_with_version(
            MAGIC_SEGMENT,
            FORMAT_VERSION_V2,
            self.next_block_id,
            &index_bytes,
            self.opts.max_frame_bytes,
            self.cipher.as_ref(),
        )?;
        self.next_block_id = self.next_block_id.saturating_add(1);
        let index_offset = self.offset;
        let index_len = u32::try_from(index_frame.len())
            .map_err(|_| VartaError::resource_limit("sparse index frame exceeds u32::MAX"))?;
        self.file
            .write_all(&index_frame)
            .map_err(|e| VartaError::storage_error(format!("failed writing sparse index: {e}")))?;
        self.offset = self.offset.saturating_add(u64::from(index_len));

        let footer = SegmentFooter {
            format_version: FORMAT_VERSION_V2,
            segment_id: self.opts.segment_id,
            level: self.opts.level,
            min_seq: if self.entry_count == 0 {
                0
            } else {
                self.min_seq
            },
            max_seq: self.max_seq,
            entry_count: self.entry_count,
            bloom_offset,
            bloom_len,
            index_offset,
            index_len,
        };
        let footer_bytes = serde_json::to_vec(&footer).map_err(|e| {
            VartaError::internal(format!("failed to serialize segment footer: {e}"))
        })?;
        let footer_frame = encode_frame_with_version(
            MAGIC_SEGMENT,
            FORMAT_VERSION_V2,
            self.next_block_id,
            &footer_bytes,
            self.opts.max_frame_bytes,
            self.cipher.as_ref(),
        )?;
        let footer_offset = self.offset;
        let footer_len = u32::try_from(footer_frame.len())
            .map_err(|_| VartaError::resource_limit("footer frame exceeds u32::MAX"))?;
        self.file
            .write_all(&footer_frame)
            .map_err(|e| VartaError::storage_error(format!("failed writing footer: {e}")))?;

        let mut trailer = [0u8; TRAILER_LEN];
        trailer[0..8].copy_from_slice(&footer_offset.to_le_bytes());
        trailer[8..12].copy_from_slice(&footer_len.to_le_bytes());
        trailer[12..16].copy_from_slice(&MAGIC_SEGMENT);
        self.file.write_all(&trailer).map_err(|e| {
            VartaError::storage_error(format!("failed writing segment trailer: {e}"))
        })?;

        sync_file(&self.file)?;
        if let Some(parent) = self.path.parent() {
            let sync_parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            sync_dir(sync_parent)?;
        }
        Ok(footer)
    }
}

/// Reader for an immutable encrypted `VDBS` v2 disk segment.
#[derive(Debug)]
pub struct SegmentReader {
    path: PathBuf,
    footer: SegmentFooter,
    bloom: BloomFilter,
    sparse_index: Vec<SparseIndexEntry>,
    max_frame_bytes: usize,
    cipher: Option<AeadCipher>,
}

impl SegmentReader {
    /// Opens a `VDBS` v2 segment, verifying the trailer, footer, Bloom filter, and sparse index.
    pub fn open(
        path: impl AsRef<Path>,
        max_frame_bytes: usize,
        cipher: Option<AeadCipher>,
    ) -> Result<Self> {
        let path_ref = path.as_ref();
        let mut file = File::open(path_ref).map_err(|e| {
            VartaError::storage_error(format!(
                "failed to open segment '{}': {e}",
                path_ref.display()
            ))
        })?;
        let file_len = file
            .metadata()
            .map_err(|e| VartaError::storage_error(format!("failed to stat segment: {e}")))?
            .len();
        if file_len < TRAILER_LEN as u64 {
            return Err(VartaError::corruption(
                "segment file shorter than 16-byte trailer",
            ));
        }

        file.seek(SeekFrom::End(-(TRAILER_LEN as i64)))
            .map_err(|e| VartaError::storage_error(format!("failed seeking trailer: {e}")))?;
        let mut trailer = [0u8; TRAILER_LEN];
        file.read_exact(&mut trailer)
            .map_err(|e| VartaError::storage_error(format!("failed reading trailer: {e}")))?;
        if trailer[12..16] != MAGIC_SEGMENT {
            return Err(VartaError::corruption("invalid segment trailer magic"));
        }
        let footer_offset = u64::from_le_bytes([
            trailer[0], trailer[1], trailer[2], trailer[3], trailer[4], trailer[5], trailer[6],
            trailer[7],
        ]);
        let footer_len = u32::from_le_bytes([trailer[8], trailer[9], trailer[10], trailer[11]]);
        if footer_offset.saturating_add(u64::from(footer_len)) > file_len - TRAILER_LEN as u64 {
            return Err(VartaError::corruption(
                "segment footer bounds exceed file length",
            ));
        }

        let footer_payload = Self::read_framed_region(
            &mut file,
            footer_offset,
            footer_len,
            max_frame_bytes,
            cipher.as_ref(),
        )?;
        let footer: SegmentFooter = serde_json::from_slice(&footer_payload)
            .map_err(|e| VartaError::corruption(format!("invalid segment footer JSON: {e}")))?;
        if footer.format_version != FORMAT_VERSION_V2 {
            return Err(VartaError::unsupported(format!(
                "unsupported segment format version {}",
                footer.format_version
            )));
        }

        let bloom_payload = Self::read_framed_region(
            &mut file,
            footer.bloom_offset,
            footer.bloom_len,
            max_frame_bytes,
            cipher.as_ref(),
        )?;
        let bloom: BloomFilter = serde_json::from_slice(&bloom_payload)
            .map_err(|e| VartaError::corruption(format!("invalid segment bloom JSON: {e}")))?;

        let index_payload = Self::read_framed_region(
            &mut file,
            footer.index_offset,
            footer.index_len,
            max_frame_bytes,
            cipher.as_ref(),
        )?;
        let sparse_index: Vec<SparseIndexEntry> = serde_json::from_slice(&index_payload)
            .map_err(|e| VartaError::corruption(format!("invalid segment index JSON: {e}")))?;

        Ok(Self {
            path: path_ref.to_path_buf(),
            footer,
            bloom,
            sparse_index,
            max_frame_bytes,
            cipher,
        })
    }

    /// Returns the parsed [`SegmentFooter`].
    pub fn footer(&self) -> &SegmentFooter {
        &self.footer
    }

    /// Returns the sparse index entries.
    pub fn sparse_index(&self) -> &[SparseIndexEntry] {
        &self.sparse_index
    }

    /// Returns `false` if `(collection, id)` is definitely not in this segment (Bloom check).
    pub fn may_contain(&self, collection: &str, id: &str) -> bool {
        self.bloom.may_contain(collection, id)
    }

    /// Looks up the newest version of `(collection, id)` with `commit_seq <= read_seq`.
    ///
    /// Returns:
    /// - `Ok(None)` if no version in this segment is visible at `read_seq`.
    /// - `Ok(Some(None))` if the newest visible version is a tombstone deletion.
    /// - `Ok(Some(Some(json)))` if the newest visible version is a live document.
    pub fn get_visible(
        &self,
        collection: &str,
        id: &str,
        read_seq: u64,
        cache: Option<&HybridBlockCache>,
    ) -> Result<Option<Option<String>>> {
        if self.footer.entry_count == 0
            || read_seq < self.footer.min_seq
            || !self.bloom.may_contain(collection, id)
            || self.sparse_index.is_empty()
        {
            return Ok(None);
        }

        // Find the first sparse index entry whose first_key > (collection, id);
        // candidate blocks start at `idx.saturating_sub(1)` because a key can span blocks
        // if it has many MVCC versions.
        let pos = self.sparse_index.partition_point(|e| {
            (e.first_collection.as_str(), e.first_id.as_str()) <= (collection, id)
        });
        let start_block = pos.saturating_sub(1);

        let mut file_opt: Option<File> = None;
        for entry in &self.sparse_index[start_block..] {
            if (entry.first_collection.as_str(), entry.first_id.as_str()) > (collection, id) {
                break;
            }
            let block = self.load_block(entry, cache, &mut file_opt)?;
            for rec in block.iter() {
                if rec.collection == collection && rec.id == id && rec.commit_seq <= read_seq {
                    return Ok(Some(rec.doc_canonical_json.clone()));
                }
            }
        }
        Ok(None)
    }

    /// Reads and verifies a single data block by sparse index entry, using `cache` if provided.
    pub fn read_block(
        &self,
        entry: &SparseIndexEntry,
        cache: Option<&HybridBlockCache>,
    ) -> Result<Arc<Vec<SegmentRecord>>> {
        let mut file_opt = None;
        self.load_block(entry, cache, &mut file_opt)
    }

    /// Returns a streaming iterator yielding all records in this segment one block at a time.
    pub fn iter_records(&self) -> Result<SegmentRecordIter<'_>> {
        let file = File::open(&self.path).map_err(|e| {
            VartaError::storage_error(format!(
                "failed to open segment '{}' for iteration: {e}",
                self.path.display()
            ))
        })?;
        Ok(SegmentRecordIter {
            reader: self,
            file,
            next_block_idx: 0,
            current_records: Vec::new().into_iter(),
        })
    }

    fn load_block(
        &self,
        entry: &SparseIndexEntry,
        cache: Option<&HybridBlockCache>,
        file_opt: &mut Option<File>,
    ) -> Result<Arc<Vec<SegmentRecord>>> {
        if let Some(c) = cache {
            if let Some(hit) = c.get(self.footer.segment_id, entry.block_id) {
                return Ok(hit);
            }
        }
        let file = match file_opt {
            Some(f) => f,
            None => {
                let opened = File::open(&self.path).map_err(|e| {
                    VartaError::storage_error(format!(
                        "failed to open segment '{}': {e}",
                        self.path.display()
                    ))
                })?;
                *file_opt = Some(opened);
                file_opt.as_mut().ok_or_else(|| {
                    VartaError::internal("segment file handle unexpectedly missing")
                })?
            }
        };
        let payload = Self::read_framed_region(
            file,
            entry.offset,
            entry.len,
            self.max_frame_bytes,
            self.cipher.as_ref(),
        )?;
        let records: Vec<SegmentRecord> = serde_json::from_slice(&payload)
            .map_err(|e| VartaError::corruption(format!("invalid segment block JSON: {e}")))?;
        let arc = Arc::new(records);
        if let Some(c) = cache {
            c.insert(self.footer.segment_id, entry.block_id, Arc::clone(&arc));
        }
        Ok(arc)
    }

    fn read_framed_region(
        file: &mut File,
        offset: u64,
        len: u32,
        max_frame_bytes: usize,
        cipher: Option<&AeadCipher>,
    ) -> Result<Vec<u8>> {
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| VartaError::storage_error(format!("failed seeking segment block: {e}")))?;
        let mut bounded = file.take(u64::from(len));
        match decode_frame_with_version(
            &mut bounded,
            MAGIC_SEGMENT,
            FORMAT_VERSION_V2,
            max_frame_bytes,
            cipher,
        )? {
            FrameRead::Ok { payload, .. } => Ok(payload),
            FrameRead::Eof | FrameRead::TornTrailingWrite => {
                Err(VartaError::corruption("truncated segment frame"))
            }
        }
    }
}

/// Streaming block-by-block iterator over a [`SegmentReader`].
#[derive(Debug)]
pub struct SegmentRecordIter<'a> {
    reader: &'a SegmentReader,
    file: File,
    next_block_idx: usize,
    current_records: std::vec::IntoIter<SegmentRecord>,
}

impl Iterator for SegmentRecordIter<'_> {
    type Item = Result<SegmentRecord>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(rec) = self.current_records.next() {
                return Some(Ok(rec));
            }
            let entry = self.reader.sparse_index.get(self.next_block_idx)?;
            self.next_block_idx += 1;
            let payload = match SegmentReader::read_framed_region(
                &mut self.file,
                entry.offset,
                entry.len,
                self.reader.max_frame_bytes,
                self.reader.cipher.as_ref(),
            ) {
                Ok(p) => p,
                Err(e) => return Some(Err(e)),
            };
            let records: Vec<SegmentRecord> = match serde_json::from_slice(&payload) {
                Ok(r) => r,
                Err(e) => {
                    return Some(Err(VartaError::corruption(format!(
                        "invalid segment block JSON: {e}"
                    ))));
                }
            };
            self.current_records = records.into_iter();
        }
    }
}

/// Options controlling streaming k-way compaction and MVCC GC.
#[derive(Debug, Clone, Copy)]
pub struct CompactionOptions {
    /// Target segment ID for the compacted output.
    pub output_segment_id: u64,
    /// Target level for the compacted output.
    pub target_level: u8,
    /// Oldest active snapshot sequence; versions older than the newest visible version at
    /// `min_active_snapshot_seq` can be reclaimed.
    pub min_active_snapshot_seq: u64,
    /// Whether tombstones at or below `min_active_snapshot_seq` may be dropped (bottommost level).
    pub drop_tombstones: bool,
    /// Block target bytes for the output segment.
    pub block_target_bytes: usize,
    /// Max frame bytes.
    pub max_frame_bytes: usize,
}

/// Summary statistics from a streaming compaction run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompactionStats {
    /// Total input records scanned across all input segments.
    pub input_records: u64,
    /// Total output records written to the compacted segment.
    pub output_records: u64,
    /// Obsolete MVCC versions or tombstones reclaimed.
    pub reclaimed_records: u64,
}

#[derive(Debug, Eq, PartialEq)]
struct MergeItem {
    record: SegmentRecord,
    reader_idx: usize,
}

impl Ord for MergeItem {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        // Reverse order for min-heap: smallest (collection ASC, id ASC, seq DESC) pops first.
        other
            .record
            .cmp_key(&self.record)
            .then_with(|| other.reader_idx.cmp(&self.reader_idx))
    }
}

impl PartialOrd for MergeItem {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

/// Performs a streaming k-way merge compaction across `inputs` into `output_path`
/// with `O(k * block_size)` memory usage and MVCC version reclamation.
pub fn compact_segments(
    inputs: &[&SegmentReader],
    output_path: impl AsRef<Path>,
    opts: CompactionOptions,
    cipher: Option<AeadCipher>,
) -> Result<(SegmentFooter, CompactionStats)> {
    let estimated_entries: usize = inputs
        .iter()
        .map(|r| usize::try_from(r.footer().entry_count).unwrap_or(usize::MAX / 4))
        .sum();

    let mut iters: Vec<SegmentRecordIter<'_>> = inputs
        .iter()
        .map(|r| r.iter_records())
        .collect::<Result<Vec<_>>>()?;

    let mut heap = BinaryHeap::new();
    for (idx, iter) in iters.iter_mut().enumerate() {
        if let Some(first) = iter.next() {
            heap.push(MergeItem {
                record: first?,
                reader_idx: idx,
            });
        }
    }

    let mut write_opts = SegmentWriteOptions::new(opts.output_segment_id, opts.target_level);
    write_opts.block_target_bytes = opts.block_target_bytes;
    write_opts.max_frame_bytes = opts.max_frame_bytes;
    let mut writer = SegmentWriter::create(output_path, write_opts, estimated_entries, cipher)?;

    let mut stats = CompactionStats::default();
    let mut current_key: Option<(String, String)> = None;
    let mut emitted_snapshot_anchor = false;

    while let Some(item) = heap.pop() {
        let reader_idx = item.reader_idx;
        if let Some(next_res) = iters[reader_idx].next() {
            heap.push(MergeItem {
                record: next_res?,
                reader_idx,
            });
        }

        let rec = item.record;
        stats.input_records = stats.input_records.saturating_add(1);

        let same_key = current_key
            .as_ref()
            .is_some_and(|(c, i)| c == &rec.collection && i == &rec.id);
        if !same_key {
            current_key = Some((rec.collection.clone(), rec.id.clone()));
            emitted_snapshot_anchor = false;
        }

        if rec.commit_seq > opts.min_active_snapshot_seq {
            writer.push(rec)?;
            stats.output_records = stats.output_records.saturating_add(1);
        } else if !emitted_snapshot_anchor {
            emitted_snapshot_anchor = true;
            if opts.drop_tombstones && rec.doc_canonical_json.is_none() {
                stats.reclaimed_records = stats.reclaimed_records.saturating_add(1);
            } else {
                writer.push(rec)?;
                stats.output_records = stats.output_records.saturating_add(1);
            }
        } else {
            stats.reclaimed_records = stats.reclaimed_records.saturating_add(1);
        }
    }

    let footer = writer.finish()?;
    Ok((footer, stats))
}
