//! MVCC versioned collection storage with snapshot-aware secondary index lookup.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use varta_catalog::{Catalog, CollectionSchema, SchemaMigration};
use varta_types::{Document, IndexKey, Limits, RecordId, Result, Value, VartaError};

/// Monotonically increasing commit sequence number. `0` represents the empty initial state.
pub type CommitSeq = u64;

#[derive(Debug, Clone)]
pub(crate) struct VersionEntry {
    pub seq: CommitSeq,
    /// `Some(doc)` for an active record, `None` for a tombstone (deleted).
    pub doc: Option<Document>,
}

type CompositeIndexEntries = BTreeSet<(Vec<IndexKey>, RecordId)>;
type CompositeIndexState = (Vec<String>, CompositeIndexEntries);

type SingleFieldIndex = BTreeMap<IndexKey, BTreeSet<RecordId>>;

#[derive(Debug, Default)]
pub(crate) struct MvccCollection {
    versions: BTreeMap<RecordId, Vec<VersionEntry>>,
    /// Candidate single-field index entries `key -> set<id>` preserved across snapshots until GC.
    indexes: BTreeMap<String, SingleFieldIndex>,
    /// Candidate composite/unique index entries `(fields, set<(tuple, id)>)` keyed by index name.
    composite_indexes: BTreeMap<String, CompositeIndexState>,
}

impl MvccCollection {
    pub fn visible_at(&self, id: &RecordId, snapshot_seq: CommitSeq) -> Option<&Document> {
        let chain = self.versions.get(id)?;
        // `chain` is sorted ascending by `seq`. Find the latest entry with `seq <= snapshot_seq`.
        let idx = chain.partition_point(|e| e.seq <= snapshot_seq);
        if idx == 0 {
            return None;
        }
        chain[idx - 1].doc.as_ref()
    }

    /// Returns `true` if a version (including a `None` tombstone) exists at `<= snapshot_seq`.
    pub fn has_version_at(&self, id: &RecordId, snapshot_seq: CommitSeq) -> bool {
        self.versions
            .get(id)
            .is_some_and(|chain| chain.partition_point(|e| e.seq <= snapshot_seq) > 0)
    }

    pub fn all_ids(&self) -> impl Iterator<Item = &RecordId> {
        self.versions.keys()
    }

    pub fn latest_seq(&self, id: &RecordId) -> CommitSeq {
        self.versions
            .get(id)
            .and_then(|chain| chain.last())
            .map_or(0, |e| e.seq)
    }

    pub fn apply_mutation(&mut self, seq: CommitSeq, id: RecordId, doc: Option<Document>) {
        if let Some(ref d) = doc {
            for (field, key_map) in &mut self.indexes {
                if let Ok(key) = index_key_for_doc(d, field) {
                    key_map.entry(key).or_default().insert(id.clone());
                }
            }
            for (fields, set) in self.composite_indexes.values_mut() {
                let field_refs: Vec<&str> = fields.iter().map(String::as_str).collect();
                if let Ok(tuple) = index_key_tuple_for_doc(d, &field_refs) {
                    set.insert((tuple, id.clone()));
                }
            }
        }
        let chain = self.versions.entry(id).or_default();
        chain.push(VersionEntry { seq, doc });
    }

    pub fn create_index(&mut self, field: String) -> Result<()> {
        let mut key_map: SingleFieldIndex = BTreeMap::new();
        for (id, chain) in &self.versions {
            for entry in chain {
                if let Some(ref doc) = entry.doc {
                    let key = index_key_for_doc(doc, &field)?;
                    key_map.entry(key).or_default().insert(id.clone());
                }
            }
        }
        self.indexes.insert(field, key_map);
        Ok(())
    }

    pub fn create_composite_index(&mut self, name: String, fields: Vec<String>) -> Result<()> {
        let mut set = BTreeSet::new();
        let field_refs: Vec<&str> = fields.iter().map(String::as_str).collect();
        for (id, chain) in &self.versions {
            for entry in chain {
                if let Some(ref doc) = entry.doc {
                    let tuple = index_key_tuple_for_doc(doc, &field_refs)?;
                    set.insert((tuple, id.clone()));
                }
            }
        }
        self.composite_indexes.insert(name, (fields, set));
        Ok(())
    }

    /// Returns `true` if any live document at `snapshot_seq` (not in `excluded_ids`)
    /// has the exact index `tuple` for `index_name`.
    pub fn has_other_with_tuple(
        &self,
        index_name: &str,
        fields: &[&str],
        tuple: &[IndexKey],
        excluded_ids: &BTreeSet<RecordId>,
        snapshot_seq: CommitSeq,
    ) -> bool {
        if let Some((_, set)) = self.composite_indexes.get(index_name) {
            if let Ok(min_id) = RecordId::new("\x00", &varta_types::Limits::default()) {
                for (cand_tuple, id) in set.range((tuple.to_vec(), min_id)..) {
                    if cand_tuple.as_slice() != tuple {
                        break;
                    }
                    if !excluded_ids.contains(id) {
                        if let Some(doc) = self.visible_at(id, snapshot_seq) {
                            if let Ok(actual) = index_key_tuple_for_doc(doc, fields) {
                                if actual.as_slice() == tuple {
                                    return true;
                                }
                            }
                        }
                    }
                }
                return false;
            }
        }
        if fields.len() == 1 {
            if let Some(key_map) = self.indexes.get(fields[0]) {
                if let [key] = tuple {
                    if let Some(ids) = key_map.get(key) {
                        for id in ids {
                            if !excluded_ids.contains(id) {
                                if let Some(doc) = self.visible_at(id, snapshot_seq) {
                                    if let Ok(actual) = index_key_tuple_for_doc(doc, fields) {
                                        if actual.as_slice() == tuple {
                                            return true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    return false;
                }
            }
        }
        // Fallback scan if no index exists for `fields`.
        for id in self.versions.keys() {
            if excluded_ids.contains(id) {
                continue;
            }
            if let Some(doc) = self.visible_at(id, snapshot_seq) {
                if let Ok(actual) = index_key_tuple_for_doc(doc, fields) {
                    if actual.as_slice() == tuple {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Returns `true` if any live document at `snapshot_seq` (not in `excluded_ids`)
    /// has `field == value`.
    #[allow(dead_code)]
    pub fn has_field_value_at(
        &self,
        field: &str,
        value: &Value,
        excluded_ids: &BTreeSet<RecordId>,
        snapshot_seq: CommitSeq,
    ) -> bool {
        self.has_fields_tuple_at(
            &[field],
            std::slice::from_ref(value),
            excluded_ids,
            snapshot_seq,
        )
    }

    pub fn has_fields_tuple_at(
        &self,
        fields: &[&str],
        values: &[Value],
        excluded_ids: &BTreeSet<RecordId>,
        snapshot_seq: CommitSeq,
    ) -> bool {
        if fields.len() != values.len() {
            return false;
        }
        if let ([field], [value]) = (fields, values) {
            if let Some(key_map) = self.indexes.get(*field) {
                if let Ok(key) = value.to_index_key() {
                    if let Some(ids) = key_map.get(&key) {
                        for id in ids {
                            if excluded_ids.contains(id) {
                                continue;
                            }
                            if let Some(doc) = self.visible_at(id, snapshot_seq) {
                                if doc.get_field(field).as_ref() == Some(value) {
                                    return true;
                                }
                            }
                        }
                    }
                    return false;
                }
            }
        }
        if let Ok(tuple) = values
            .iter()
            .map(Value::to_index_key)
            .collect::<Result<Vec<IndexKey>>>()
        {
            if let Some((_, set)) = self.composite_indexes.values().find(|(cols, _)| {
                cols.len() == fields.len() && cols.iter().zip(fields.iter()).all(|(c, f)| c == f)
            }) {
                if let Ok(min_id) = RecordId::new("\x00", &varta_types::Limits::default()) {
                    for (cand_tuple, id) in set.range((tuple.clone(), min_id)..) {
                        if cand_tuple.as_slice() != tuple.as_slice() {
                            break;
                        }
                        if excluded_ids.contains(id) {
                            continue;
                        }
                        if let Some(doc) = self.visible_at(id, snapshot_seq) {
                            let all_match = fields
                                .iter()
                                .zip(values.iter())
                                .all(|(f, v)| doc.get_field(f).as_ref() == Some(v));
                            if all_match {
                                return true;
                            }
                        }
                    }
                    return false;
                }
            }
        }
        for id in self.versions.keys() {
            if excluded_ids.contains(id) {
                continue;
            }
            if let Some(doc) = self.visible_at(id, snapshot_seq) {
                let all_match = fields
                    .iter()
                    .zip(values.iter())
                    .all(|(f, v)| doc.get_field(f).as_ref() == Some(v));
                if all_match {
                    return true;
                }
            }
        }
        false
    }

    pub fn live_ids_at(&self, snapshot_seq: CommitSeq) -> Vec<RecordId> {
        self.versions
            .keys()
            .filter(|id| self.visible_at(id, snapshot_seq).is_some())
            .cloned()
            .collect()
    }

    /// Exports all retained MVCC versions and tombstones with original `CommitSeq` (`M14`).
    pub fn export_all_versions(&self) -> Vec<(RecordId, CommitSeq, Option<Document>)> {
        let mut out = Vec::new();
        for (id, chain) in &self.versions {
            for entry in chain {
                out.push((id.clone(), entry.seq, entry.doc.clone()));
            }
        }
        out.sort_by_key(|(_, seq, _)| *seq);
        out
    }

    pub fn scan_at(&self, snapshot_seq: CommitSeq) -> Vec<Document> {
        let mut out = Vec::new();
        for id in self.versions.keys() {
            if let Some(doc) = self.visible_at(id, snapshot_seq) {
                out.push(doc.clone());
            }
        }
        out
    }

    pub fn index_range_scan_at_limit(
        &self,
        collection: &str,
        field: &str,
        lower: Bound<&IndexKey>,
        upper: Bound<&IndexKey>,
        snapshot_seq: CommitSeq,
        limit: Option<usize>,
    ) -> Result<Vec<Document>> {
        let key_map = self.indexes.get(field).ok_or_else(|| {
            VartaError::not_found(format!("index '{collection}.{field}' not found"))
        })?;

        let target_key: Option<&IndexKey> = match (lower, upper) {
            (Bound::Included(k) | Bound::Excluded(k), _) => Some(k),
            (_, Bound::Included(k) | Bound::Excluded(k)) => Some(k),
            _ => None,
        };

        if let Some(tk) = target_key {
            if !matches!(tk, IndexKey::Null | IndexKey::Missing) {
                // `IndexKey` discriminant order groups each type contiguously above `Null`,
                // so checking first non-null and last keys detects any heterogeneous types in O(log N).
                let first_mismatch = key_map
                    .range((Bound::Excluded(&IndexKey::Null), Bound::Unbounded))
                    .next()
                    .is_some_and(|(k, _)| std::mem::discriminant(k) != std::mem::discriminant(tk));
                let last_mismatch = key_map.last_key_value().is_some_and(|(k, _)| {
                    !matches!(k, IndexKey::Null | IndexKey::Missing)
                        && std::mem::discriminant(k) != std::mem::discriminant(tk)
                });
                if first_mismatch || last_mismatch {
                    for (key, ids) in
                        key_map.range((Bound::Excluded(&IndexKey::Null), Bound::Unbounded))
                    {
                        if std::mem::discriminant(key) != std::mem::discriminant(tk) {
                            for id in ids {
                                if let Some(doc) = self.visible_at(id, snapshot_seq) {
                                    if let Ok(actual_key) = index_key_for_doc(doc, field) {
                                        if &actual_key == key {
                                            return Err(VartaError::type_error(format!(
                                                "cannot compare indexed field '{field}' against incompatible key type"
                                            )));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut out = Vec::new();
        if limit == Some(0) {
            return Ok(out);
        }
        for (key, ids) in key_map.range((lower, upper)) {
            for id in ids {
                if let Some(doc) = self.visible_at(id, snapshot_seq) {
                    if let Ok(actual_key) = index_key_for_doc(doc, field) {
                        if &actual_key == key {
                            out.push(doc.clone());
                            if limit.is_some_and(|l| out.len() >= l) {
                                return Ok(out);
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn composite_index_point_lookup(
        &self,
        collection: &str,
        index_name: &str,
        keys: &[IndexKey],
        snapshot_seq: CommitSeq,
    ) -> Result<Vec<Document>> {
        let (fields, set) = self.composite_indexes.get(index_name).ok_or_else(|| {
            VartaError::not_found(format!(
                "composite index '{collection}.{index_name}' not found"
            ))
        })?;
        let target = keys.to_vec();
        let field_refs: Vec<&str> = fields.iter().map(String::as_str).collect();
        let mut out = Vec::new();
        let min_id = RecordId::new("\x00", &varta_types::Limits::default())?;
        for (tuple, id) in set.range((target.clone(), min_id)..) {
            if tuple != &target {
                break;
            }
            if let Some(doc) = self.visible_at(id, snapshot_seq) {
                if let Ok(actual) = index_key_tuple_for_doc(doc, &field_refs) {
                    if actual == target {
                        out.push(doc.clone());
                    }
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn collect_ssi_write_keys(
        &self,
        coll_name: &str,
        id: &RecordId,
        latest_seq: CommitSeq,
        staged_doc: &Option<Document>,
        wik: &mut Vec<(String, String, IndexKey)>,
        wck: &mut Vec<(String, String, Vec<IndexKey>)>,
    ) {
        let old_doc = self.visible_at(id, latest_seq);
        for field in self.indexes.keys() {
            if let Some(od) = old_doc {
                if let Ok(k) = index_key_for_doc(od, field) {
                    wik.push((coll_name.to_string(), field.clone(), k));
                }
            }
            if let Some(nd) = staged_doc {
                if let Ok(k) = index_key_for_doc(nd, field) {
                    wik.push((coll_name.to_string(), field.clone(), k));
                }
            }
        }
        for (idx_name, (fields, _)) in &self.composite_indexes {
            let frefs: Vec<&str> = fields.iter().map(String::as_str).collect();
            if let Some(od) = old_doc {
                if let Ok(t) = index_key_tuple_for_doc(od, &frefs) {
                    wck.push((coll_name.to_string(), idx_name.clone(), t));
                }
            }
            if let Some(nd) = staged_doc {
                if let Ok(t) = index_key_tuple_for_doc(nd, &frefs) {
                    wck.push((coll_name.to_string(), idx_name.clone(), t));
                }
            }
        }
    }

    /// Reclaims versions strictly superseded before `safe_gc_seq`.
    /// Returns the number of reclaimed version entries.
    pub fn gc_before(&mut self, safe_gc_seq: CommitSeq) -> usize {
        let mut reclaimed = 0usize;
        let mut empty_ids = Vec::new();

        for (id, chain) in &mut self.versions {
            // Keep the latest version at or before `safe_gc_seq` plus all versions > `safe_gc_seq`.
            let cut = chain.partition_point(|e| e.seq <= safe_gc_seq);
            if cut > 1 {
                let drop_count = cut - 1;
                chain.drain(0..drop_count);
                reclaimed += drop_count;
            }
            // If only a single tombstone remains and its seq <= safe_gc_seq, it can be dropped.
            if chain.len() == 1 && chain[0].seq <= safe_gc_seq && chain[0].doc.is_none() {
                empty_ids.push(id.clone());
                reclaimed += 1;
            }
        }

        for id in empty_ids {
            self.versions.remove(&id);
        }

        if reclaimed > 0 {
            self.rebuild_indexes();
        }
        reclaimed
    }

    fn rebuild_indexes(&mut self) {
        let fields: Vec<String> = self.indexes.keys().cloned().collect();
        for field in fields {
            let mut key_map: SingleFieldIndex = BTreeMap::new();
            for (id, chain) in &self.versions {
                for entry in chain {
                    if let Some(ref doc) = entry.doc {
                        if let Ok(key) = index_key_for_doc(doc, &field) {
                            key_map.entry(key).or_default().insert(id.clone());
                        }
                    }
                }
            }
            self.indexes.insert(field, key_map);
        }
    }
}

pub(crate) fn index_key_for_doc(doc: &Document, field: &str) -> Result<IndexKey> {
    match doc.fields.get(field) {
        None => Ok(IndexKey::Missing),
        Some(val) => val.to_index_key(),
    }
}

pub(crate) fn index_key_tuple_for_doc(doc: &Document, fields: &[&str]) -> Result<Vec<IndexKey>> {
    let mut tuple = Vec::with_capacity(fields.len());
    for field in fields {
        tuple.push(index_key_for_doc(doc, field)?);
    }
    Ok(tuple)
}

/// Multi-collection MVCC store.
#[derive(Debug)]
pub(crate) struct MvccStore {
    pub limits: Limits,
    pub catalog: Catalog,
    pub collections: BTreeMap<String, MvccCollection>,
}

impl MvccStore {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            catalog: Catalog::new(),
            collections: BTreeMap::new(),
        }
    }

    pub fn create_collection(
        &mut self,
        name: String,
        schema: Option<CollectionSchema>,
    ) -> Result<()> {
        self.catalog
            .create_collection(name.clone(), schema, &self.limits)?;
        self.collections.insert(name, MvccCollection::default());
        Ok(())
    }

    pub fn drop_collection(&mut self, name: &str, if_exists: bool) -> Result<bool> {
        let removed = self
            .catalog
            .drop_collection(name, if_exists, &self.limits)?;
        if removed {
            self.collections.remove(name);
        }
        Ok(removed)
    }

    pub fn build_composite_index_online(
        &mut self,
        collection: &str,
        name: String,
        fields: Vec<String>,
        unique: bool,
        latest_seq: CommitSeq,
    ) -> Result<()> {
        let coll = self
            .collections
            .get_mut(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;
        let field_refs: Vec<&str> = fields.iter().map(String::as_str).collect();
        if unique {
            let mut seen = BTreeSet::new();
            for id in coll.live_ids_at(latest_seq) {
                if let Some(doc) = coll.visible_at(&id, latest_seq) {
                    let tuple = index_key_tuple_for_doc(doc, &field_refs)?;
                    // Match PG16 default UNIQUE NULLS DISTINCT semantics (any NULL/Missing makes tuple distinct).
                    if !tuple
                        .iter()
                        .any(|k| matches!(k, IndexKey::Missing | IndexKey::Null))
                        && !seen.insert(tuple)
                    {
                        return Err(VartaError::already_exists(format!(
                            "duplicate key prevents unique index '{collection}.{name}'"
                        )));
                    }
                }
            }
        }
        self.catalog.create_composite_index(
            collection,
            name.clone(),
            fields.clone(),
            unique,
            false,
            &self.limits,
        )?;
        coll.create_composite_index(name.clone(), fields.clone())?;
        if fields.len() == 1 && !coll.indexes.contains_key(&fields[0]) {
            coll.create_index(fields[0].clone())?;
        }
        self.catalog.mark_index_online(collection, &name)?;
        Ok(())
    }

    pub fn migrate_schema(
        &mut self,
        collection: &str,
        new_schema: CollectionSchema,
        migration: &SchemaMigration,
        next_seq: CommitSeq,
    ) -> Result<()> {
        let coll = self
            .collections
            .get_mut(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;
        let live_ids = coll.live_ids_at(next_seq.saturating_sub(1));
        let mut migrated = Vec::with_capacity(live_ids.len());
        for id in live_ids {
            if let Some(doc) = coll.visible_at(&id, next_seq.saturating_sub(1)) {
                let mut updated = doc.clone();
                migration.apply_to_document(&mut updated, &self.limits)?;
                new_schema.validate_document(&updated)?;
                migrated.push((id, updated));
            }
        }
        self.catalog
            .migrate_schema(collection, new_schema, migration)?;
        for (id, updated) in migrated {
            coll.apply_mutation(next_seq, id, Some(updated));
        }
        Ok(())
    }
}

pub(crate) struct SeqVersionSlice {
    pub(crate) id: RecordId,
    pub(crate) before_doc: Option<Document>,
    pub(crate) after_doc: Option<Document>,
    pub(crate) latest_seq: CommitSeq,
    pub(crate) has_prior_in_store: bool,
}

impl MvccCollection {
    /// Collects version slices for every record committed at `target_seq`.
    pub(crate) fn collect_versions_at_seq(&self, target_seq: CommitSeq) -> Vec<SeqVersionSlice> {
        let mut out = Vec::new();
        for (id, chain) in &self.versions {
            if let Ok(idx) = chain.binary_search_by_key(&target_seq, |e| e.seq) {
                let has_prior_in_store = idx > 0;
                let before_doc = if has_prior_in_store {
                    chain[idx - 1].doc.clone()
                } else {
                    None
                };
                let after_doc = chain[idx].doc.clone();
                let latest_seq = chain.last().map_or(0, |e| e.seq);
                out.push(SeqVersionSlice {
                    id: id.clone(),
                    before_doc,
                    after_doc,
                    latest_seq,
                    has_prior_in_store,
                });
            }
        }
        out
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn mk_doc(id: &str, pid: i64, code: &str) -> Document {
        let mut map = BTreeMap::new();
        map.insert("_id".to_string(), Value::String(id.to_string()));
        map.insert("pid".to_string(), Value::Int(pid));
        map.insert("code".to_string(), Value::String(code.to_string()));
        Document::from_object(map, &Limits::default()).expect("valid doc")
    }

    fn mk_id(id: &str) -> RecordId {
        RecordId::new(id, &Limits::default()).expect("valid rid")
    }

    #[test]
    fn indexed_unique_and_fk_lookups_respect_exclusions_and_snapshots() {
        let mut coll = MvccCollection::default();
        // Simulate WAL replay of single-field index (populates `indexes` only) plus composite index.
        coll.create_index("pid".to_string()).expect("single index");
        coll.create_composite_index(
            "uq_pid_code".to_string(),
            vec!["pid".to_string(), "code".to_string()],
        )
        .expect("composite index");

        coll.apply_mutation(1, mk_id("r1"), Some(mk_doc("r1", 10, "a")));
        coll.apply_mutation(2, mk_id("r2"), Some(mk_doc("r2", 20, "b")));
        coll.apply_mutation(3, mk_id("r2"), None);

        let empty = BTreeSet::new();
        let excl_r1 = BTreeSet::from([mk_id("r1")]);

        // Single-field `indexes` path for UNIQUE (`has_other_with_tuple`) and FK (`has_fields_tuple_at`).
        assert!(coll.has_other_with_tuple("uq_pid", &["pid"], &[IndexKey::Int(10)], &empty, 3));
        assert!(!coll.has_other_with_tuple("uq_pid", &["pid"], &[IndexKey::Int(10)], &excl_r1, 3));
        assert!(!coll.has_other_with_tuple("uq_pid", &["pid"], &[IndexKey::Int(20)], &empty, 3));
        assert!(coll.has_other_with_tuple("uq_pid", &["pid"], &[IndexKey::Int(20)], &empty, 2));

        assert!(coll.has_fields_tuple_at(&["pid"], &[Value::Int(10)], &empty, 3));
        assert!(!coll.has_fields_tuple_at(&["pid"], &[Value::Int(10)], &excl_r1, 3));
        assert!(!coll.has_fields_tuple_at(&["pid"], &[Value::Int(20)], &empty, 3));
        assert!(coll.has_fields_tuple_at(&["pid"], &[Value::Int(20)], &empty, 2));
        assert!(!coll.has_fields_tuple_at(&["pid"], &[Value::Int(999)], &empty, 3));

        // Composite index path for FK (`has_fields_tuple_at`).
        assert!(coll.has_fields_tuple_at(
            &["pid", "code"],
            &[Value::Int(10), Value::String("a".to_string())],
            &empty,
            3
        ));
        assert!(!coll.has_fields_tuple_at(
            &["pid", "code"],
            &[Value::Int(10), Value::String("a".to_string())],
            &excl_r1,
            3
        ));
        assert!(!coll.has_fields_tuple_at(
            &["pid", "code"],
            &[Value::Int(20), Value::String("b".to_string())],
            &empty,
            3
        ));
        assert!(coll.has_fields_tuple_at(
            &["pid", "code"],
            &[Value::Int(20), Value::String("b".to_string())],
            &empty,
            2
        ));
    }
}
