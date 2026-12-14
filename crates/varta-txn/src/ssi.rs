//! Serializable Snapshot Isolation (`M15`, `ADR-0018`) dependency tracking & bounded SIREAD locks.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use serde::{Deserialize, Serialize};
use varta_types::{IndexKey, RecordId, Result, VartaError};

use crate::coordinator::TxnId;
use crate::mvcc::CommitSeq;

/// Transaction isolation level (`M15-A`, `ADR-0018`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum IsolationLevel {
    /// Default Phase 2.6 Snapshot Isolation (first-committer-wins write-write + `ADR-0015` FK checks).
    #[default]
    SnapshotIsolation,
    /// Full Serializable Snapshot Isolation (SSI) preventing write-skew and phantom anomalies (`SQLSTATE 40001`).
    Serializable,
}

/// Observable SSI resource and abort metrics (`M15-E`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SsiStats {
    pub active_serializable: usize,
    pub history_entries: usize,
    pub siread_entries: usize,
    pub siread_bytes: usize,
    pub coarsened_count: u64,
    pub serialization_aborts: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct SsiTxnState {
    pub isolation: IsolationLevel,
    pub snapshot_seq: CommitSeq,
    pub commit_seq: Option<CommitSeq>,
    pub aborted: bool,
    pub in_conflict: bool,
    pub out_conflict: bool,
    pub read_points: BTreeSet<(String, RecordId)>,
    pub read_index_points: BTreeSet<(String, String, IndexKey)>,
    pub read_index_ranges: Vec<(String, String, Bound<IndexKey>, Bound<IndexKey>)>,
    pub read_composite_points: BTreeSet<(String, String, Vec<IndexKey>)>,
    pub read_collections: BTreeSet<String>,
    pub write_points: BTreeSet<(String, RecordId)>,
    pub write_index_keys: BTreeSet<(String, String, IndexKey)>,
    pub write_composite_keys: BTreeSet<(String, String, Vec<IndexKey>)>,
    pub write_collections: BTreeSet<String>,
    pub approx_bytes: usize,
}

fn bound_contains(lower: &Bound<IndexKey>, upper: &Bound<IndexKey>, key: &IndexKey) -> bool {
    let in_lower = match lower {
        Bound::Unbounded => true,
        Bound::Included(k) => key >= k,
        Bound::Excluded(k) => key > k,
    };
    let in_upper = match upper {
        Bound::Unbounded => true,
        Bound::Included(k) => key <= k,
        Bound::Excluded(k) => key < k,
    };
    in_lower && in_upper
}

impl SsiTxnState {
    fn new(_id: TxnId, isolation: IsolationLevel, snapshot_seq: CommitSeq) -> Self {
        Self {
            isolation,
            snapshot_seq,
            commit_seq: None,
            aborted: false,
            in_conflict: false,
            out_conflict: false,
            read_points: BTreeSet::new(),
            read_index_points: BTreeSet::new(),
            read_index_ranges: Vec::new(),
            read_composite_points: BTreeSet::new(),
            read_collections: BTreeSet::new(),
            write_points: BTreeSet::new(),
            write_index_keys: BTreeSet::new(),
            write_composite_keys: BTreeSet::new(),
            write_collections: BTreeSet::new(),
            approx_bytes: std::mem::size_of::<Self>(),
        }
    }

    fn siread_entry_count(&self) -> usize {
        self.read_points.len()
            + self.read_index_points.len()
            + self.read_index_ranges.len()
            + self.read_composite_points.len()
            + self.read_collections.len()
    }

    fn reads_intersect(
        &self,
        w_points: &BTreeSet<(String, RecordId)>,
        w_index_keys: &BTreeSet<(String, String, IndexKey)>,
        w_composite_keys: &BTreeSet<(String, String, Vec<IndexKey>)>,
        w_colls: &BTreeSet<String>,
    ) -> bool {
        if self.read_collections.iter().any(|c| w_colls.contains(c)) {
            return true;
        }
        if self.read_points.iter().any(|p| w_points.contains(p)) {
            return true;
        }
        if self
            .read_index_points
            .iter()
            .any(|p| w_index_keys.contains(p))
        {
            return true;
        }
        if self
            .read_composite_points
            .iter()
            .any(|p| w_composite_keys.contains(p))
        {
            return true;
        }
        self.read_index_ranges.iter().any(|(c, f, lo, hi)| {
            w_index_keys
                .iter()
                .any(|(wc, wf, wk)| wc == c && wf == f && bound_contains(lo, hi, wk))
        })
    }

    fn writes_intersect(
        &self,
        r_points: &BTreeSet<(String, RecordId)>,
        r_index_points: &BTreeSet<(String, String, IndexKey)>,
        r_index_ranges: &[(String, String, Bound<IndexKey>, Bound<IndexKey>)],
        r_composite_points: &BTreeSet<(String, String, Vec<IndexKey>)>,
        r_colls: &BTreeSet<String>,
    ) -> bool {
        if self.write_collections.iter().any(|c| r_colls.contains(c)) {
            return true;
        }
        if self.write_points.iter().any(|p| r_points.contains(p)) {
            return true;
        }
        if self
            .write_index_keys
            .iter()
            .any(|p| r_index_points.contains(p))
        {
            return true;
        }
        if self
            .write_composite_keys
            .iter()
            .any(|p| r_composite_points.contains(p))
        {
            return true;
        }
        r_index_ranges.iter().any(|(c, f, lo, hi)| {
            self.write_index_keys
                .iter()
                .any(|(wc, wf, wk)| wc == c && wf == f && bound_contains(lo, hi, wk))
        })
    }
}

enum SsiReadTarget<'a> {
    Point(&'a str, &'a RecordId),
    IndexPoint(&'a str, &'a str, &'a IndexKey),
    IndexRange(&'a str, &'a str, &'a Bound<IndexKey>, &'a Bound<IndexKey>),
    CompositePoint(&'a str, &'a str, &'a [IndexKey]),
    Collection(&'a str),
}

pub(crate) struct SsiWriteSet<'a> {
    pub keys: &'a [(String, RecordId)],
    pub index_keys: &'a [(String, String, IndexKey)],
    pub composite_keys: &'a [(String, String, Vec<IndexKey>)],
}

#[derive(Debug)]
pub(crate) struct SsiTracker {
    pub max_siread_entries: usize,
    pub max_siread_bytes: usize,
    pub max_history_txns: usize,
    pub txns: BTreeMap<TxnId, SsiTxnState>,
    pub total_siread_entries: usize,
    pub total_siread_bytes: usize,
    pub coarsened_count: u64,
    pub serialization_aborts: u64,
}

impl SsiTracker {
    pub fn new(
        max_siread_entries: usize,
        max_siread_bytes: usize,
        max_history_txns: usize,
    ) -> Self {
        Self {
            max_siread_entries: max_siread_entries.max(16),
            max_siread_bytes: max_siread_bytes.max(4096),
            max_history_txns: max_history_txns.max(16),
            txns: BTreeMap::new(),
            total_siread_entries: 0,
            total_siread_bytes: 0,
            coarsened_count: 0,
            serialization_aborts: 0,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.txns.is_empty()
    }

    pub fn begin(
        &mut self,
        id: TxnId,
        isolation: IsolationLevel,
        snapshot_seq: CommitSeq,
    ) -> Result<()> {
        if isolation == IsolationLevel::Serializable {
            if self.txns.len() >= self.max_history_txns {
                return Err(VartaError::resource_limit(format!(
                    "SSI dependency history limit ({}) exceeded; active long-running transaction pinning history",
                    self.max_history_txns
                )));
            }
            self.txns
                .insert(id, SsiTxnState::new(id, isolation, snapshot_seq));
        }
        Ok(())
    }

    pub fn record_read_point(&mut self, id: TxnId, collection: &str, record_id: &RecordId) {
        let Some(cur) = self.txns.get(&id) else {
            return;
        };
        if cur.aborted || cur.read_collections.contains(collection) {
            return;
        }
        let key = (collection.to_string(), record_id.clone());
        if cur.read_points.contains(&key) {
            return;
        }

        let entry_bytes = 64 + collection.len() + record_id.as_str().len();
        if self.total_siread_entries >= self.max_siread_entries
            || self.total_siread_bytes + entry_bytes > self.max_siread_bytes
        {
            self.coarsen_txn_collection(id, collection);
            self.check_read_against_committed(id, SsiReadTarget::Collection(collection));
            return;
        }

        if let Some(st) = self.txns.get_mut(&id) {
            st.read_points.insert(key);
            st.approx_bytes += entry_bytes;
            self.total_siread_entries += 1;
            self.total_siread_bytes += entry_bytes;
        }
        self.check_read_against_committed(id, SsiReadTarget::Point(collection, record_id));
    }

    pub fn record_read_index_point(
        &mut self,
        id: TxnId,
        collection: &str,
        field: &str,
        key: &IndexKey,
    ) {
        let Some(cur) = self.txns.get(&id) else {
            return;
        };
        if cur.aborted || cur.read_collections.contains(collection) {
            return;
        }
        let k = (collection.to_string(), field.to_string(), key.clone());
        if cur.read_index_points.contains(&k) {
            return;
        }

        let entry_bytes = 96 + collection.len() + field.len();
        if self.total_siread_entries >= self.max_siread_entries
            || self.total_siread_bytes + entry_bytes > self.max_siread_bytes
        {
            self.coarsen_txn_collection(id, collection);
            self.check_read_against_committed(id, SsiReadTarget::Collection(collection));
            return;
        }

        if let Some(st) = self.txns.get_mut(&id) {
            st.read_index_points.insert(k);
            st.approx_bytes += entry_bytes;
            self.total_siread_entries += 1;
            self.total_siread_bytes += entry_bytes;
        }
        self.check_read_against_committed(id, SsiReadTarget::IndexPoint(collection, field, key));
    }

    pub fn record_read_index_range(
        &mut self,
        id: TxnId,
        collection: &str,
        field: &str,
        lower: Bound<&IndexKey>,
        upper: Bound<&IndexKey>,
    ) {
        if let (Bound::Included(lo), Bound::Included(hi)) = (lower, upper) {
            if lo == hi {
                self.record_read_index_point(id, collection, field, lo);
                return;
            }
        }
        let Some(cur) = self.txns.get(&id) else {
            return;
        };
        if cur.aborted || cur.read_collections.contains(collection) {
            return;
        }
        let entry_bytes = 128 + collection.len() + field.len();
        if self.total_siread_entries >= self.max_siread_entries
            || self.total_siread_bytes + entry_bytes > self.max_siread_bytes
        {
            self.coarsen_txn_collection(id, collection);
            self.check_read_against_committed(id, SsiReadTarget::Collection(collection));
            return;
        }

        let owned_lo = lower.cloned();
        let owned_hi = upper.cloned();
        if let Some(st) = self.txns.get_mut(&id) {
            st.read_index_ranges.push((
                collection.to_string(),
                field.to_string(),
                owned_lo.clone(),
                owned_hi.clone(),
            ));
            st.approx_bytes += entry_bytes;
            self.total_siread_entries += 1;
            self.total_siread_bytes += entry_bytes;
        }
        self.check_read_against_committed(
            id,
            SsiReadTarget::IndexRange(collection, field, &owned_lo, &owned_hi),
        );
    }

    pub fn record_read_composite_point(
        &mut self,
        id: TxnId,
        collection: &str,
        index_name: &str,
        keys: &[IndexKey],
    ) {
        let Some(cur) = self.txns.get(&id) else {
            return;
        };
        if cur.aborted || cur.read_collections.contains(collection) {
            return;
        }
        let k = (
            collection.to_string(),
            index_name.to_string(),
            keys.to_vec(),
        );
        if cur.read_composite_points.contains(&k) {
            return;
        }
        let entry_bytes = 96 + collection.len() + index_name.len() + keys.len() * 32;
        if self.total_siread_entries >= self.max_siread_entries
            || self.total_siread_bytes + entry_bytes > self.max_siread_bytes
        {
            self.coarsen_txn_collection(id, collection);
            self.check_read_against_committed(id, SsiReadTarget::Collection(collection));
            return;
        }

        if let Some(st) = self.txns.get_mut(&id) {
            st.read_composite_points.insert(k);
            st.approx_bytes += entry_bytes;
            self.total_siread_entries += 1;
            self.total_siread_bytes += entry_bytes;
        }
        self.check_read_against_committed(
            id,
            SsiReadTarget::CompositePoint(collection, index_name, keys),
        );
    }

    pub fn record_read_collection(&mut self, id: TxnId, collection: &str) {
        let Some(cur) = self.txns.get(&id) else {
            return;
        };
        if cur.aborted {
            return;
        }
        self.coarsen_txn_collection(id, collection);
        self.check_read_against_committed(id, SsiReadTarget::Collection(collection));
    }

    fn coarsen_txn_collection(&mut self, id: TxnId, collection: &str) {
        let Some(st) = self.txns.get_mut(&id) else {
            return;
        };
        let mut removed_any = false;
        let to_remove: Vec<(String, RecordId)> = st
            .read_points
            .iter()
            .filter(|(c, _)| c == collection)
            .cloned()
            .collect();
        for k in to_remove {
            removed_any = true;
            let b = 64 + k.0.len() + k.1.as_str().len();
            st.read_points.remove(&k);
            st.approx_bytes = st.approx_bytes.saturating_sub(b);
            self.total_siread_entries = self.total_siread_entries.saturating_sub(1);
            self.total_siread_bytes = self.total_siread_bytes.saturating_sub(b);
        }
        let ip_remove: Vec<(String, String, IndexKey)> = st
            .read_index_points
            .iter()
            .filter(|(c, _, _)| c == collection)
            .cloned()
            .collect();
        for k in ip_remove {
            removed_any = true;
            let b = 96 + k.0.len() + k.1.len();
            st.read_index_points.remove(&k);
            st.approx_bytes = st.approx_bytes.saturating_sub(b);
            self.total_siread_entries = self.total_siread_entries.saturating_sub(1);
            self.total_siread_bytes = self.total_siread_bytes.saturating_sub(b);
        }
        let prev_ranges = st.read_index_ranges.len();
        st.read_index_ranges.retain(|(c, f, _, _)| {
            if c == collection {
                let b = 128 + c.len() + f.len();
                st.approx_bytes = st.approx_bytes.saturating_sub(b);
                self.total_siread_entries = self.total_siread_entries.saturating_sub(1);
                self.total_siread_bytes = self.total_siread_bytes.saturating_sub(b);
                false
            } else {
                true
            }
        });
        if st.read_index_ranges.len() != prev_ranges {
            removed_any = true;
        }
        let cp_remove: Vec<(String, String, Vec<IndexKey>)> = st
            .read_composite_points
            .iter()
            .filter(|(c, _, _)| c == collection)
            .cloned()
            .collect();
        for k in cp_remove {
            removed_any = true;
            let b = 96 + k.0.len() + k.1.len() + k.2.len() * 32;
            st.read_composite_points.remove(&k);
            st.approx_bytes = st.approx_bytes.saturating_sub(b);
            self.total_siread_entries = self.total_siread_entries.saturating_sub(1);
            self.total_siread_bytes = self.total_siread_bytes.saturating_sub(b);
        }
        if removed_any {
            self.coarsened_count += 1;
        }
        if st.read_collections.insert(collection.to_string()) {
            let b = 48 + collection.len();
            st.approx_bytes += b;
            self.total_siread_entries += 1;
            self.total_siread_bytes += b;
        }
    }

    fn check_read_against_committed(&mut self, reader_id: TxnId, target: SsiReadTarget<'_>) {
        let Some(reader_snap) = self.txns.get(&reader_id).map(|t| t.snapshot_seq) else {
            return;
        };
        let mut hit_writers = Vec::new();
        for (wid, wt) in &self.txns {
            if *wid == reader_id || wt.aborted {
                continue;
            }
            let Some(cseq) = wt.commit_seq else {
                continue;
            };
            if cseq <= reader_snap {
                continue;
            }
            let intersects = match target {
                SsiReadTarget::Point(collection, rid) => wt
                    .write_points
                    .contains(&(collection.to_string(), rid.clone())),
                SsiReadTarget::IndexPoint(collection, field, key) => wt
                    .write_index_keys
                    .contains(&(collection.to_string(), field.to_string(), key.clone())),
                SsiReadTarget::IndexRange(collection, field, lo, hi) => {
                    wt.write_index_keys.iter().any(|(wc, wf, wk)| {
                        wc == collection && wf == field && bound_contains(lo, hi, wk)
                    })
                }
                SsiReadTarget::CompositePoint(collection, idx_name, keys) => wt
                    .write_composite_keys
                    .contains(&(collection.to_string(), idx_name.to_string(), keys.to_vec())),
                SsiReadTarget::Collection(collection) => wt.write_collections.contains(collection),
            };
            if intersects {
                hit_writers.push(*wid);
            }
        }
        if !hit_writers.is_empty() {
            if let Some(rt) = self.txns.get_mut(&reader_id) {
                rt.out_conflict = true;
            }
            for wid in hit_writers {
                if let Some(wt) = self.txns.get_mut(&wid) {
                    wt.in_conflict = true;
                }
            }
        }
    }

    /// Validates `Serializable` commit or updates `SIREAD` conflicts for `SnapshotIsolation` writes.
    pub fn validate_before_wal(
        &mut self,
        id: TxnId,
        isolation: IsolationLevel,
        snapshot_seq: CommitSeq,
        next_seq: CommitSeq,
        writes: &SsiWriteSet<'_>,
    ) -> Result<()> {
        if isolation == IsolationLevel::SnapshotIsolation
            && (self.txns.is_empty() || writes.keys.is_empty())
        {
            return Ok(());
        }

        let mut w_points = BTreeSet::new();
        let mut w_index_keys = BTreeSet::new();
        let mut w_composite_keys = BTreeSet::new();
        let mut w_colls = BTreeSet::new();
        for (c, rid) in writes.keys {
            w_points.insert((c.clone(), rid.clone()));
            w_colls.insert(c.clone());
        }
        for (c, f, k) in writes.index_keys {
            w_index_keys.insert((c.clone(), f.clone(), k.clone()));
        }
        for (c, idx, ks) in writes.composite_keys {
            w_composite_keys.insert((c.clone(), idx.clone(), ks.clone()));
        }

        if isolation == IsolationLevel::SnapshotIsolation {
            // Mixed SI + Serializable: mark concurrent Serializable readers as having out_conflict.
            for (rid, rt) in &mut self.txns {
                if *rid == id || rt.aborted || rt.isolation != IsolationLevel::Serializable {
                    continue;
                }
                if rt.snapshot_seq < next_seq
                    && rt.commit_seq.is_none_or(|c| c > snapshot_seq)
                    && rt.reads_intersect(&w_points, &w_index_keys, &w_composite_keys, &w_colls)
                {
                    rt.out_conflict = true;
                }
            }
            return Ok(());
        }

        // Serializable read-only check (protects against read-only anomalies).
        if writes.keys.is_empty() {
            let (in_c, out_c) = self
                .txns
                .get(&id)
                .map_or((false, false), |t| (t.in_conflict, t.out_conflict));
            if in_c && out_c {
                self.mark_aborted(id);
                return Err(VartaError::conflict(
                    "serializable read-only transaction aborted due to rw-antidependency cycle (SQLSTATE 40001)",
                ));
            }
            if let Some(st) = self.txns.get_mut(&id) {
                st.commit_seq = Some(snapshot_seq);
            }
            return Ok(());
        }

        let (
            r_points,
            r_index_points,
            r_index_ranges,
            r_composite_points,
            r_colls,
            mut self_in,
            mut self_out,
        ) = self
            .txns
            .get(&id)
            .map(|t| {
                (
                    t.read_points.clone(),
                    t.read_index_points.clone(),
                    t.read_index_ranges.clone(),
                    t.read_composite_points.clone(),
                    t.read_collections.clone(),
                    t.in_conflict,
                    t.out_conflict,
                )
            })
            .unwrap_or_default();

        // 1. Check T_reader --rw--> self
        let mut readers_to_mark = Vec::new();
        for (rid, rt) in &self.txns {
            if *rid == id || rt.aborted {
                continue;
            }
            if rt.snapshot_seq < next_seq
                && rt.commit_seq.is_none_or(|c| c > snapshot_seq)
                && rt.reads_intersect(&w_points, &w_index_keys, &w_composite_keys, &w_colls)
            {
                if rt.commit_seq.is_some() && rt.in_conflict {
                    self.mark_aborted(id);
                    return Err(VartaError::conflict(
                        "serialization failure: rw-antidependency pivot already committed (SQLSTATE 40001)",
                    ));
                }
                self_in = true;
                readers_to_mark.push(*rid);
            }
        }

        // 2. Check self --rw--> T_writer
        let mut writers_to_mark = Vec::new();
        for (wid, wt) in &self.txns {
            if *wid == id || wt.aborted {
                continue;
            }
            let Some(cseq) = wt.commit_seq else {
                continue;
            };
            if cseq > snapshot_seq
                && wt.writes_intersect(
                    &r_points,
                    &r_index_points,
                    &r_index_ranges,
                    &r_composite_points,
                    &r_colls,
                )
            {
                if wt.out_conflict {
                    self.mark_aborted(id);
                    return Err(VartaError::conflict(
                        "serialization failure: concurrent writer forms rw-cycle (SQLSTATE 40001)",
                    ));
                }
                self_out = true;
                writers_to_mark.push(*wid);
            }
        }

        // 3. Pivot rule on self
        if self_in && self_out {
            self.mark_aborted(id);
            return Err(VartaError::conflict(
                "serialization failure: dangerous rw-antidependency structure (SQLSTATE 40001)",
            ));
        }

        for rid in readers_to_mark {
            if let Some(rt) = self.txns.get_mut(&rid) {
                rt.out_conflict = true;
            }
        }
        for wid in writers_to_mark {
            if let Some(wt) = self.txns.get_mut(&wid) {
                wt.in_conflict = true;
            }
        }
        if let Some(st) = self.txns.get_mut(&id) {
            st.in_conflict = self_in;
            st.out_conflict = self_out;
            st.write_points = w_points;
            st.write_index_keys = w_index_keys;
            st.write_composite_keys = w_composite_keys;
            st.write_collections = w_colls;
        }
        Ok(())
    }

    pub fn finalize_commit(
        &mut self,
        id: TxnId,
        isolation: IsolationLevel,
        next_seq: CommitSeq,
        writes: &SsiWriteSet<'_>,
    ) {
        if let Some(st) = self.txns.get_mut(&id) {
            st.commit_seq = Some(next_seq);
            return;
        }
        if isolation == IsolationLevel::SnapshotIsolation
            && !self.txns.is_empty()
            && !writes.keys.is_empty()
        {
            // Retain brief SI write summary only while concurrent Serializable transactions exist.
            let mut st = SsiTxnState::new(id, isolation, next_seq);
            st.commit_seq = Some(next_seq);
            for (c, rid) in writes.keys {
                st.write_points.insert((c.clone(), rid.clone()));
                st.write_collections.insert(c.clone());
            }
            for (c, f, k) in writes.index_keys {
                st.write_index_keys
                    .insert((c.clone(), f.clone(), k.clone()));
            }
            for (c, idx, ks) in writes.composite_keys {
                st.write_composite_keys
                    .insert((c.clone(), idx.clone(), ks.clone()));
            }
            self.txns.insert(id, st);
        }
    }

    pub fn mark_aborted(&mut self, id: TxnId) {
        if let Some(mut st) = self.txns.remove(&id) {
            self.serialization_aborts += 1;
            let s_entries = st.siread_entry_count();
            self.total_siread_entries = self.total_siread_entries.saturating_sub(s_entries);
            let removed_bytes = st
                .approx_bytes
                .saturating_sub(std::mem::size_of::<SsiTxnState>());
            self.total_siread_bytes = self.total_siread_bytes.saturating_sub(removed_bytes);
            st.aborted = true;
        }
    }

    pub fn release_unfinished(&mut self, id: TxnId) {
        if self.txns.is_empty() {
            return;
        }
        if let Some(st) = self.txns.get(&id) {
            if st.commit_seq.is_none() {
                if let Some(removed) = self.txns.remove(&id) {
                    let s_entries = removed.siread_entry_count();
                    self.total_siread_entries = self.total_siread_entries.saturating_sub(s_entries);
                    let removed_bytes = removed
                        .approx_bytes
                        .saturating_sub(std::mem::size_of::<SsiTxnState>());
                    self.total_siread_bytes = self.total_siread_bytes.saturating_sub(removed_bytes);
                }
            }
        }
    }

    /// Reclaims only committed dependency summaries that are strictly older than all active snapshots.
    /// Never silently discards an active or overlapping serialization dependency.
    pub fn prune(&mut self, min_active_snapshot: CommitSeq) {
        if self.txns.is_empty() {
            return;
        }
        let to_prune: Vec<TxnId> = self
            .txns
            .iter()
            .filter_map(|(id, st)| {
                st.commit_seq
                    .filter(|c| *c <= min_active_snapshot)
                    .map(|_| *id)
            })
            .collect();
        for id in to_prune {
            if let Some(removed) = self.txns.remove(&id) {
                let s_entries = removed.siread_entry_count();
                self.total_siread_entries = self.total_siread_entries.saturating_sub(s_entries);
                let removed_bytes = removed
                    .approx_bytes
                    .saturating_sub(std::mem::size_of::<SsiTxnState>());
                self.total_siread_bytes = self.total_siread_bytes.saturating_sub(removed_bytes);
            }
        }
    }

    pub fn stats(&self) -> SsiStats {
        let active_serializable = self
            .txns
            .values()
            .filter(|t| t.isolation == IsolationLevel::Serializable && t.commit_seq.is_none())
            .count();
        SsiStats {
            active_serializable,
            history_entries: self.txns.len(),
            siread_entries: self.total_siread_entries,
            siread_bytes: self.total_siread_bytes,
            coarsened_count: self.coarsened_count,
            serialization_aborts: self.serialization_aborts,
        }
    }
}
