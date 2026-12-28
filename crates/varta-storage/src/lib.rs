//! Memory and durable disk storage engines, WAL, checkpoints, and recovery.

#![forbid(unsafe_code)]

pub mod backup_stream;
pub mod format;
pub mod group_commit;
pub mod journal;
pub mod live_ckpt_stream;
pub mod platform;
pub mod segment;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

pub use backup_stream::{
    peek_manifest_version, read_backup_manifest_v2, stream_pitr_wal_restore,
    stream_pitr_wal_restore_by_commit_seq, stream_pitr_wal_restore_by_commit_seq_from_floor,
    stream_pitr_wal_restore_from_floor, stream_pitr_wal_restore_full_from_floor,
    stream_wal_archive, stream_wal_archive_after_seq, validate_checkpoint_json_meta_streaming,
    write_backup_manifest_v2, BackupChunkMeta, BackupManifestV2, BackupStreamSummary,
    ChunkedBackupReader, ChunkedBackupWriter, WalArchiveSummary, BACKUP_FORMAT_CHUNKED_V2,
    DEFAULT_BACKUP_CHUNK_BYTES, MAGIC_BACKUP_CHUNK, MAX_BACKUP_CHUNKS, MAX_BACKUP_CHUNK_BYTES,
    MIN_BACKUP_CHUNK_BYTES,
};

pub use group_commit::{GroupCommitConfig, GroupCommitStats, GroupCommitter};
pub use journal::{
    write_checkpoint_artifact, CheckpointBranch, CheckpointCollection, CheckpointState,
    CheckpointVersionEntry, DiskConfig, DiskJournal, Failpoint, Manifest, RecoveredJournalMeta,
    RecoveredJournalState, StorageOp, WalEntry,
};
pub use live_ckpt_stream::{
    cleanup_orphan_live_checkpoints, live_ckpt_index_name, peek_live_manifest_version,
    read_chunked_live_checkpoint, read_chunked_live_checkpoint_stream, read_live_checkpoint_index,
    stream_decode_checkpoint_json, validate_checkpoint_json_seq_streaming,
    write_chunked_live_checkpoint, write_chunked_live_checkpoint_with, LiveCheckpointChunkWriter,
    LiveCheckpointIndex, LiveChunkMeta, StreamedCheckpointMeta, DEFAULT_LIVE_CKPT_CHUNK_BYTES,
    MAGIC_LIVE_CKPT_CHUNK, MAGIC_LIVE_CKPT_INDEX, MAX_LIVE_CKPT_CHUNKS, MAX_LIVE_CKPT_CHUNK_BYTES,
    MIN_LIVE_CKPT_CHUNK_BYTES,
};
pub use platform::DirectoryLock;
pub use segment::{
    compact_segments, BloomFilter, CompactionOptions, CompactionStats, HybridBlockCache,
    HybridCacheConfig, HybridCacheStats, SegmentFooter, SegmentReader, SegmentRecord,
    SegmentWriteOptions, SegmentWriter, SparseIndexEntry,
};

use varta_catalog::{Catalog, CollectionSchema};
use varta_types::{Document, IndexKey, Limits, RecordId, Result, Value, VartaError};

/// In-memory collection storage with primary `_id` map and non-unique scalar secondary indexes.
#[derive(Debug, Default)]
struct MemoryCollection {
    records: BTreeMap<RecordId, Document>,
    indexes: BTreeMap<String, BTreeSet<(IndexKey, RecordId)>>,
}

impl MemoryCollection {
    fn index_key_for_doc(doc: &Document, field: &str) -> Result<IndexKey> {
        match doc.fields.get(field) {
            None => Ok(IndexKey::Missing),
            Some(val) => val.to_index_key(),
        }
    }

    fn insert_into_indexes(&mut self, doc: &Document) -> Result<()> {
        // Validate all index keys before mutating any index.
        let mut keys = Vec::with_capacity(self.indexes.len());
        for field in self.indexes.keys() {
            let key = Self::index_key_for_doc(doc, field)?;
            keys.push((field.clone(), key));
        }
        for (field, key) in keys {
            if let Some(set) = self.indexes.get_mut(&field) {
                set.insert((key, doc.id.clone()));
            }
        }
        Ok(())
    }

    fn remove_from_indexes(&mut self, doc: &Document) {
        for (field, set) in &mut self.indexes {
            if let Ok(key) = Self::index_key_for_doc(doc, field) {
                set.remove(&(key, doc.id.clone()));
            }
        }
    }
}

/// In-memory storage engine for VartaDB P1 (`Memory` durability profile).
#[derive(Debug)]
pub struct MemoryEngine {
    limits: Limits,
    catalog: Catalog,
    collections: BTreeMap<String, MemoryCollection>,
}

impl Default for MemoryEngine {
    fn default() -> Self {
        Self::new(Limits::default())
    }
}

impl MemoryEngine {
    /// Creates an empty [`MemoryEngine`] with the given [`Limits`].
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            catalog: Catalog::new(),
            collections: BTreeMap::new(),
        }
    }

    /// Returns a reference to the engine's [`Catalog`].
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// Returns the configured [`Limits`].
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Creates a new collection in the catalog and initializes its storage.
    pub fn create_collection(
        &mut self,
        name: impl Into<String>,
        schema: Option<CollectionSchema>,
    ) -> Result<()> {
        let name = name.into();
        self.catalog
            .create_collection(name.clone(), schema, &self.limits)?;
        self.collections.insert(name, MemoryCollection::default());
        Ok(())
    }

    /// Creates a non-unique single-field scalar secondary index and backfills existing records.
    pub fn create_index(
        &mut self,
        collection: &str,
        field: impl Into<String>,
        unique: bool,
    ) -> Result<()> {
        let field = field.into();
        let coll_storage = self
            .collections
            .get_mut(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;

        // Build index entries first so failure (e.g. non-scalar value) leaves catalog unchanged.
        let mut entries = BTreeSet::new();
        for (id, doc) in &coll_storage.records {
            let key = MemoryCollection::index_key_for_doc(doc, &field)?;
            entries.insert((key, id.clone()));
        }

        self.catalog
            .create_index(collection, field.clone(), unique, &self.limits)?;
        coll_storage.indexes.insert(field, entries);
        Ok(())
    }

    /// Inserts a new document. Fails with `AlreadyExists` if `_id` already exists.
    pub fn insert(&mut self, collection: &str, doc: Document) -> Result<RecordId> {
        doc.validate(&self.limits)?;
        let coll_def = self.catalog.get_collection(collection)?;
        coll_def.validate_document(&doc)?;

        let coll = self
            .collections
            .get_mut(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;

        if coll.records.contains_key(&doc.id) {
            return Err(VartaError::already_exists(format!(
                "record '{}' already exists in '{collection}'",
                doc.id.as_str()
            )));
        }

        coll.insert_into_indexes(&doc)?;
        let id = doc.id.clone();
        coll.records.insert(id.clone(), doc);
        Ok(id)
    }

    /// Retrieves a document by primary key `_id`. Returns `Ok(None)` if not found.
    pub fn get(&self, collection: &str, id: &RecordId) -> Result<Option<Document>> {
        let coll = self
            .collections
            .get(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;
        Ok(coll.records.get(id).cloned())
    }

    /// Patches fields on an existing document (no implicit upsert; `_id` cannot be modified).
    pub fn update(
        &mut self,
        collection: &str,
        id: &RecordId,
        patch: BTreeMap<String, Value>,
    ) -> Result<Document> {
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

        let coll_def = self.catalog.get_collection(collection)?;
        let coll = self
            .collections
            .get_mut(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;

        let existing = coll.records.get(id).cloned().ok_or_else(|| {
            VartaError::not_found(format!(
                "record '{}' not found in '{collection}'",
                id.as_str()
            ))
        })?;

        let mut updated = existing.clone();
        for (k, v) in patch {
            updated.fields.insert(k, v);
        }
        updated.validate(&self.limits)?;
        coll_def.validate_document(&updated)?;

        coll.remove_from_indexes(&existing);
        if let Err(err) = coll.insert_into_indexes(&updated) {
            // Roll back index removal if new document fails index key extraction.
            let _ = coll.insert_into_indexes(&existing);
            return Err(err);
        }
        coll.records.insert(id.clone(), updated.clone());
        Ok(updated)
    }

    /// Deletes a document by `_id`. Fails with `NotFound` if the record does not exist.
    pub fn delete(&mut self, collection: &str, id: &RecordId) -> Result<Document> {
        let coll = self
            .collections
            .get_mut(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;

        let removed = coll.records.remove(id).ok_or_else(|| {
            VartaError::not_found(format!(
                "record '{}' not found in '{collection}'",
                id.as_str()
            ))
        })?;
        coll.remove_from_indexes(&removed);
        Ok(removed)
    }

    /// Scans all documents in `collection` ordered by `_id`.
    pub fn scan(&self, collection: &str) -> Result<Vec<Document>> {
        let coll = self
            .collections
            .get(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;
        Ok(coll.records.values().cloned().collect())
    }

    /// Performs an ordered range scan over a secondary index on `field`,
    /// returning documents ordered by `(IndexKey, RecordId)`.
    pub fn index_range_scan(
        &self,
        collection: &str,
        field: &str,
        lower: Bound<&IndexKey>,
        upper: Bound<&IndexKey>,
    ) -> Result<Vec<Document>> {
        let coll = self
            .collections
            .get(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;
        let index = coll.indexes.get(field).ok_or_else(|| {
            VartaError::not_found(format!("index '{collection}.{field}' not found"))
        })?;

        let min_id = RecordId::new("_", &self.limits).unwrap_or_else(|_| RecordId::generate());
        let _ = min_id;

        let mut results = Vec::new();
        for (key, id) in index {
            let in_lower = match lower {
                Bound::Unbounded => true,
                Bound::Included(k) => key >= k,
                Bound::Excluded(k) => key > k,
            };
            if !in_lower {
                continue;
            }
            let in_upper = match upper {
                Bound::Unbounded => true,
                Bound::Included(k) => key <= k,
                Bound::Excluded(k) => key < k,
            };
            if !in_upper {
                break;
            }
            if let Some(doc) = coll.records.get(id) {
                results.push(doc.clone());
            }
        }
        Ok(results)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use proptest::prelude::*;
    use varta_types::ErrorCode;

    use super::*;

    fn make_user(id: &str, name: &str, age: i64) -> Document {
        let limits = Limits::default();
        let mut map = BTreeMap::new();
        map.insert("_id".to_string(), Value::String(id.to_string()));
        map.insert("name".to_string(), Value::String(name.to_string()));
        map.insert("age".to_string(), Value::Int(age));
        Document::from_object(map, &limits).expect("valid user doc")
    }

    #[test]
    fn crud_and_secondary_index_lifecycle() {
        let mut engine = MemoryEngine::default();
        engine.create_collection("users", None).expect("create");
        engine
            .create_index("users", "age", false)
            .expect("create index");

        let u1 = make_user("u1", "Ayu", 28);
        let u2 = make_user("u2", "Budi", 35);
        let u3 = make_user("u3", "Citra", 28);

        engine.insert("users", u1.clone()).expect("insert u1");
        engine.insert("users", u2).expect("insert u2");
        engine.insert("users", u3).expect("insert u3");

        // Duplicate _id rejected
        assert_eq!(
            engine.insert("users", u1.clone()).unwrap_err().code,
            ErrorCode::AlreadyExists
        );

        // Index lookup for age == 28 returns u1, u3 in deterministic _id order
        let key28 = IndexKey::Int(28);
        let res = engine
            .index_range_scan(
                "users",
                "age",
                Bound::Included(&key28),
                Bound::Included(&key28),
            )
            .expect("index scan");
        let ids: Vec<&str> = res.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["u1", "u3"]);

        // Update u1 age to 40 and verify index reflects the change
        let mut patch = BTreeMap::new();
        patch.insert("age".to_string(), Value::Int(40));
        engine.update("users", &u1.id, patch).expect("update u1");

        let res_after = engine
            .index_range_scan(
                "users",
                "age",
                Bound::Included(&key28),
                Bound::Included(&key28),
            )
            .expect("index scan");
        let ids_after: Vec<&str> = res_after.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids_after, vec!["u3"]);

        // Delete u3 and verify NotFound on missing
        engine
            .delete("users", &RecordId::new("u3", engine.limits()).expect("id"))
            .expect("delete u3");
        assert_eq!(
            engine
                .delete(
                    "users",
                    &RecordId::new("missing", engine.limits()).expect("id")
                )
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
    }

    proptest! {
        #[test]
        fn prop_index_scan_matches_full_scan(ages in proptest::collection::vec(-100i64..100i64, 1..40)) {
            let mut engine = MemoryEngine::default();
            engine.create_collection("items", None).expect("create");
            engine.create_index("items", "age", false).expect("index");

            for (idx, age) in ages.iter().enumerate() {
                let doc = make_user(&format!("id_{idx:03}"), "user", *age);
                engine.insert("items", doc).expect("insert");
            }

            let lo = IndexKey::Int(0);
            let hi = IndexKey::Int(50);
            let via_index = engine
                .index_range_scan("items", "age", Bound::Included(&lo), Bound::Included(&hi))
                .expect("index scan");
            let mut idx_ids: Vec<String> = via_index.into_iter().map(|d| d.id.as_str().to_string()).collect();
            idx_ids.sort();

            let mut scan_ids: Vec<String> = engine
                .scan("items")
                .expect("scan")
                .into_iter()
                .filter(|d| matches!(d.fields.get("age"), Some(Value::Int(v)) if (0..=50).contains(v)))
                .map(|d| d.id.as_str().to_string())
                .collect();
            scan_ids.sort();

            prop_assert_eq!(idx_ids, scan_ids);
        }
    }
}
