use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use varta_security::sha256_hex;

use crate::schema::{
    assess_compatibility, schema_fingerprint_sha256, topological_table_order, CellValue,
    CompatibilityStatus, LogicalRow, MigrateError, MySqlTable, PgSequence, PgTable,
    PgTableMetadata, SourceCatalogReader, SourceDialect,
};

const MAX_DIFF_DIGEST_SAMPLES: usize = 16;

/// In-memory synthetic PostgreSQL fixture implementing strictly read-only [`SourceCatalogReader`].
#[derive(Debug, Default)]
pub struct SyntheticPgSource {
    schemas: BTreeMap<String, PgTable>,
    metadata: BTreeMap<String, PgTableMetadata>,
    rows: HashMap<String, Vec<LogicalRow>>,
    sequences: Vec<PgSequence>,
}

impl SyntheticPgSource {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_table(&mut self, table: PgTable, data: Vec<LogicalRow>) {
        let name = table.name.clone();
        self.schemas.insert(name.clone(), table);
        self.rows.insert(name, data);
    }

    pub fn add_table_with_metadata(
        &mut self,
        table: PgTable,
        metadata: PgTableMetadata,
        data: Vec<LogicalRow>,
    ) {
        let name = table.name.clone();
        self.schemas.insert(name.clone(), table);
        self.metadata.insert(name.clone(), metadata);
        self.rows.insert(name, data);
    }

    pub fn add_sequence(&mut self, seq: PgSequence) {
        self.sequences.push(seq);
    }
}

impl SourceCatalogReader for SyntheticPgSource {
    fn dialect(&self) -> SourceDialect {
        SourceDialect::Postgres
    }

    fn list_tables(&self) -> Result<Vec<String>, MigrateError> {
        Ok(self.schemas.keys().cloned().collect())
    }

    fn describe_table(&self, table: &str) -> Result<PgTable, MigrateError> {
        self.schemas
            .get(table)
            .cloned()
            .ok_or_else(|| MigrateError::Source(format!("table '{table}' not found")))
    }

    fn fetch_batch(
        &self,
        table: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<LogicalRow>, MigrateError> {
        let all = self
            .rows
            .get(table)
            .ok_or_else(|| MigrateError::Source(format!("table '{table}' not found")))?;
        if offset >= all.len() {
            return Ok(Vec::new());
        }
        let end = (offset + limit).min(all.len());
        Ok(all[offset..end].to_vec())
    }

    fn count_rows(&self, table: &str) -> Result<usize, MigrateError> {
        self.rows
            .get(table)
            .map(|r| r.len())
            .ok_or_else(|| MigrateError::Source(format!("table '{table}' not found")))
    }

    fn table_metadata(&self, table: &str) -> Result<PgTableMetadata, MigrateError> {
        Ok(self.metadata.get(table).cloned().unwrap_or_default())
    }

    fn sequences(&self) -> Result<Vec<PgSequence>, MigrateError> {
        Ok(self.sequences.clone())
    }
}

/// In-memory synthetic MySQL fixture implementing strictly read-only [`SourceCatalogReader`].
#[derive(Debug, Default)]
pub struct SyntheticMySqlSource {
    schemas: BTreeMap<String, MySqlTable>,
    rows: HashMap<String, Vec<LogicalRow>>,
}

impl SyntheticMySqlSource {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_table(&mut self, table: MySqlTable, data: Vec<LogicalRow>) {
        let name = table.name.clone();
        self.schemas.insert(name.clone(), table);
        self.rows.insert(name, data);
    }
}

impl SourceCatalogReader for SyntheticMySqlSource {
    fn dialect(&self) -> SourceDialect {
        SourceDialect::MySql
    }

    fn list_tables(&self) -> Result<Vec<String>, MigrateError> {
        Ok(self.schemas.keys().cloned().collect())
    }

    fn describe_table(&self, table: &str) -> Result<PgTable, MigrateError> {
        self.schemas
            .get(table)
            .map(MySqlTable::to_source_table)
            .ok_or_else(|| MigrateError::Source(format!("table '{table}' not found")))
    }

    fn fetch_batch(
        &self,
        table: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<LogicalRow>, MigrateError> {
        let all = self
            .rows
            .get(table)
            .ok_or_else(|| MigrateError::Source(format!("table '{table}' not found")))?;
        if offset >= all.len() {
            return Ok(Vec::new());
        }
        let end = (offset + limit).min(all.len());
        Ok(all[offset..end].to_vec())
    }

    fn count_rows(&self, table: &str) -> Result<usize, MigrateError> {
        self.rows
            .get(table)
            .map(|r| r.len())
            .ok_or_else(|| MigrateError::Source(format!("table '{table}' not found")))
    }
}

/// Target VartaDB sink for prototype migration & reconciliation.
#[derive(Debug, Default)]
pub struct VartaTargetSink {
    pub tables: HashMap<String, Vec<LogicalRow>>,
    applied_offsets: HashSet<(String, usize)>,
}

impl VartaTargetSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn append_batch(&mut self, table: &str, batch: Vec<LogicalRow>) {
        self.tables
            .entry(table.to_string())
            .or_default()
            .extend(batch);
    }

    /// Idempotent, constraint-checked batch append:
    /// - Duplicate `(table, offset)` batches are ignored (`Ok(false)`).
    /// - `NOT NULL` and `PRIMARY KEY` violations fail atomically without mutating `tables` (rollback).
    pub fn append_batch_idempotent(
        &mut self,
        table: &str,
        offset: usize,
        batch: Vec<LogicalRow>,
        schema: Option<&PgTable>,
    ) -> Result<bool, MigrateError> {
        let key = (table.to_string(), offset);
        if self.applied_offsets.contains(&key) {
            return Ok(false);
        }

        if let Some(tbl) = schema {
            let existing = self.tables.get(table).map(Vec::as_slice).unwrap_or(&[]);
            let mut seen_pks: HashSet<Vec<CellValue>> = HashSet::new();
            let pk_cols: Vec<&str> = tbl
                .columns
                .iter()
                .filter(|c| c.is_primary_key)
                .map(|c| c.name.as_str())
                .collect();

            if !pk_cols.is_empty() {
                for row in existing {
                    let pk_key: Vec<CellValue> = pk_cols
                        .iter()
                        .map(|c| row.get(*c).cloned().unwrap_or(CellValue::Null))
                        .collect();
                    seen_pks.insert(pk_key);
                }
            }

            for row in &batch {
                for col in &tbl.columns {
                    if !col.nullable {
                        match row.get(&col.name) {
                            None | Some(CellValue::Null) => {
                                return Err(MigrateError::Target(format!(
                                    "NOT NULL constraint violation on {table}.{} (batch rolled back)",
                                    col.name
                                )));
                            }
                            _ => {}
                        }
                    }
                }
                if !pk_cols.is_empty() {
                    let pk_key: Vec<CellValue> = pk_cols
                        .iter()
                        .map(|c| row.get(*c).cloned().unwrap_or(CellValue::Null))
                        .collect();
                    if !seen_pks.insert(pk_key) {
                        return Err(MigrateError::Target(format!(
                            "PRIMARY KEY constraint violation on {table} (batch rolled back)"
                        )));
                    }
                }
            }
        }

        self.tables
            .entry(table.to_string())
            .or_default()
            .extend(batch);
        self.applied_offsets.insert(key);
        Ok(true)
    }
}

/// Persisted lifecycle phase for resumable migration checkpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MigrationPhase {
    #[default]
    Initialized,
    DataLoading,
    PostLoadIndexesAndSequences,
    Reconciled,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TableProgress {
    pub next_offset: usize,
    pub batches_done: usize,
    #[serde(default)]
    pub rows_committed: usize,
    pub completed: bool,
    #[serde(default)]
    pub indexes_built: bool,
    #[serde(default)]
    pub sequences_migrated: bool,
    #[serde(default)]
    pub last_batch_sha256: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SequenceProgress {
    pub resumed_start: i64,
    pub increment_by: i64,
    pub migrated: bool,
}

fn default_ckpt_version() -> u32 {
    2
}

/// Resumable migration checkpoint persisted atomically (`write -> fsync -> rename -> dir fsync`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MigrationCheckpoint {
    #[serde(default = "default_ckpt_version")]
    pub version: u32,
    #[serde(default)]
    pub source_dialect: SourceDialect,
    #[serde(default)]
    pub schema_fingerprint_sha256: String,
    #[serde(default)]
    pub phase: MigrationPhase,
    pub tables: BTreeMap<String, TableProgress>,
    #[serde(default)]
    pub sequences: BTreeMap<String, SequenceProgress>,
}

impl MigrationCheckpoint {
    pub fn load_or_new(path: &Path) -> Result<Self, MigrateError> {
        if path.exists() {
            let bytes = std::fs::read(path)?;
            let ckpt: Self = serde_json::from_slice(&bytes).map_err(|e| {
                MigrateError::CheckpointIntegrity(format!(
                    "failed to parse checkpoint '{}': {e}",
                    path.display()
                ))
            })?;
            Ok(ckpt)
        } else {
            Ok(Self {
                version: default_ckpt_version(),
                ..Self::default()
            })
        }
    }

    /// Validates that an existing checkpoint matches the current source schema fingerprint.
    /// Legacy v1 checkpoints without a fingerprint adopt the current fingerprint on load.
    pub fn verify_or_bind_schema_fingerprint(
        &mut self,
        fingerprint: &str,
        dialect: SourceDialect,
    ) -> Result<(), MigrateError> {
        if self.schema_fingerprint_sha256.is_empty() {
            self.schema_fingerprint_sha256 = fingerprint.to_string();
            self.source_dialect = dialect;
            return Ok(());
        }
        if self.schema_fingerprint_sha256 != fingerprint {
            return Err(MigrateError::CheckpointIntegrity(format!(
                "source schema fingerprint mismatch: checkpoint={}, current={fingerprint}",
                self.schema_fingerprint_sha256
            )));
        }
        if self.source_dialect != dialect {
            return Err(MigrateError::CheckpointIntegrity(format!(
                "source dialect mismatch: checkpoint={:?}, current={dialect:?}",
                self.source_dialect
            )));
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<(), MigrateError> {
        atomic_write_json_fsync(path, self)
    }
}

/// Atomically writes pretty JSON (`tmp -> write_all -> sync_all -> rename -> parent dir sync_all`).
pub fn atomic_write_json_fsync<T: Serialize>(path: &Path, value: &T) -> Result<(), MigrateError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let bytes = serde_json::to_vec_pretty(value)?;
    let tmp = path.with_extension("tmp");
    {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(())
}

/// Computes the canonical, length-prefixed, type-tagged byte encoding for a single [`LogicalRow`].
///
/// Distinct types and boundary shifts (e.g., `Int(1)` vs `Text("1")`) always encode differently.
pub fn canonical_row_encoding(row: &LogicalRow) -> Vec<u8> {
    let mut out = Vec::with_capacity(row.len() * 24 + 16);
    out.extend_from_slice(b"varta-row-v1|");
    out.extend_from_slice(&(row.len() as u64).to_be_bytes());
    for (k, v) in row {
        out.extend_from_slice(&(k.len() as u64).to_be_bytes());
        out.extend_from_slice(k.as_bytes());
        match v {
            CellValue::Null => out.push(b'N'),
            CellValue::Bool(b) => {
                out.push(b'B');
                out.push(u8::from(*b));
            }
            CellValue::Int(i) => {
                out.push(b'I');
                out.extend_from_slice(&i.to_be_bytes());
            }
            CellValue::Text(s) => {
                out.push(b'T');
                out.extend_from_slice(&(s.len() as u64).to_be_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            CellValue::Bytes(b) => {
                out.push(b'Y');
                out.extend_from_slice(&(b.len() as u64).to_be_bytes());
                out.extend_from_slice(b);
            }
            CellValue::Decimal(d) => {
                out.push(b'D');
                out.extend_from_slice(&(d.len() as u64).to_be_bytes());
                out.extend_from_slice(d.as_bytes());
            }
            CellValue::Timestamp(ts) => {
                out.push(b'S');
                out.extend_from_slice(&(ts.len() as u64).to_be_bytes());
                out.extend_from_slice(ts.as_bytes());
            }
        }
    }
    out
}

/// Computes lowercase hex SHA-256 of a canonicalized [`LogicalRow`].
pub fn row_sha256(row: &LogicalRow) -> String {
    sha256_hex(&canonical_row_encoding(row))
}

/// Computes an order-independent, duplicate-sensitive SHA-256 digest over a row multiset.
///
/// Unlike XOR checksums, two identical duplicate rows never cancel out.
pub fn table_sha256(rows: &[LogicalRow]) -> (String, Vec<String>) {
    let mut row_digests: Vec<String> = rows.iter().map(row_sha256).collect();
    row_digests.sort();
    let mut buf = Vec::with_capacity(row_digests.len() * 65 + 48);
    buf.extend_from_slice(b"varta-migrate-table-sha256-v1\n");
    buf.extend_from_slice(row_digests.len().to_string().as_bytes());
    buf.push(b'\n');
    for d in &row_digests {
        buf.extend_from_slice(d.as_bytes());
        buf.push(b'\n');
    }
    (sha256_hex(&buf), row_digests)
}

/// Computes multiset differences between sorted source and target per-row SHA-256 digests.
pub fn diff_row_digests(
    src_sorted: &[String],
    tgt_sorted: &[String],
) -> (usize, usize, Vec<String>, Vec<String>) {
    let mut counts: BTreeMap<&str, isize> = BTreeMap::new();
    for d in src_sorted {
        *counts.entry(d.as_str()).or_insert(0) += 1;
    }
    for d in tgt_sorted {
        *counts.entry(d.as_str()).or_insert(0) -= 1;
    }
    let mut missing = 0usize;
    let mut extra = 0usize;
    let mut sample_missing = Vec::new();
    let mut sample_extra = Vec::new();
    for (digest, delta) in counts {
        if delta > 0 {
            let n = delta as usize;
            missing += n;
            if sample_missing.len() < MAX_DIFF_DIGEST_SAMPLES {
                sample_missing.push(digest.to_string());
            }
        } else if delta < 0 {
            let n = (-delta) as usize;
            extra += n;
            if sample_extra.len() < MAX_DIFF_DIGEST_SAMPLES {
                sample_extra.push(digest.to_string());
            }
        }
    }
    (missing, extra, sample_missing, sample_extra)
}

/// Computes the exact collision-free target `START WITH` value for a migrated sequence or identity.
#[allow(clippy::too_many_arguments)]
pub fn compute_resume_sequence_start(
    seq_name: &str,
    increment_by: i64,
    min_value: Option<i64>,
    max_value: Option<i64>,
    cycle: bool,
    source_start: i64,
    source_last_value: Option<i64>,
    source_is_called: bool,
    target_extreme: Option<i64>,
) -> Result<i64, MigrateError> {
    if increment_by == 0 {
        return Err(MigrateError::Sequence(format!(
            "sequence '{seq_name}' has invalid INCREMENT BY 0"
        )));
    }
    let eff_min = min_value.unwrap_or(if increment_by > 0 { 1 } else { i64::MIN });
    let eff_max = max_value.unwrap_or(if increment_by > 0 { i64::MAX } else { -1 });
    if eff_min > eff_max {
        return Err(MigrateError::Sequence(format!(
            "sequence '{seq_name}' MINVALUE ({eff_min}) > MAXVALUE ({eff_max})"
        )));
    }

    let source_next = match (source_last_value, source_is_called) {
        (Some(last), true) => match last.checked_add(increment_by) {
            Some(v) if v >= eff_min && v <= eff_max => v,
            _ if cycle => {
                if increment_by > 0 {
                    eff_min
                } else {
                    eff_max
                }
            }
            _ => {
                return Err(MigrateError::Sequence(format!(
                    "sequence '{seq_name}' exhausted past [{eff_min}, {eff_max}]"
                )));
            }
        },
        (Some(last), false) => last,
        (None, _) => source_start,
    };

    let target_next = match target_extreme {
        Some(ext) => match ext.checked_add(increment_by) {
            Some(v) if v >= eff_min && v <= eff_max => Some(v),
            _ => {
                return Err(MigrateError::Sequence(format!(
                    "sequence '{seq_name}' target extreme {ext} + {increment_by} exceeds [{eff_min}, {eff_max}]"
                )));
            }
        },
        None => None,
    };

    let chosen = match target_next {
        Some(tn) if increment_by > 0 => source_next.max(tn),
        Some(tn) => source_next.min(tn),
        None => source_next,
    };

    if chosen < eff_min || chosen > eff_max {
        return Err(MigrateError::Sequence(format!(
            "sequence '{seq_name}' computed start {chosen} outside [{eff_min}, {eff_max}]"
        )));
    }
    Ok(chosen)
}

/// Run bounded-batch migration with resumable checkpoints and optional fault injection.
pub fn run_batch_migration(
    source: &dyn SourceCatalogReader,
    target: &mut VartaTargetSink,
    checkpoint_path: &Path,
    batch_size: usize,
    fail_on_batch: Option<(&str, usize)>,
) -> Result<MigrationCheckpoint, MigrateError> {
    let compat = assess_compatibility(source)?;
    if compat.overall == CompatibilityStatus::Incompatible {
        return Err(MigrateError::Incompatible(
            "source schema has compatibility blockers".to_string(),
        ));
    }

    let fingerprint = schema_fingerprint_sha256(source)?;
    let mut ckpt = MigrationCheckpoint::load_or_new(checkpoint_path)?;
    ckpt.verify_or_bind_schema_fingerprint(&fingerprint, source.dialect())?;
    ckpt.phase = MigrationPhase::DataLoading;
    ckpt.save(checkpoint_path)?;

    let tables = topological_table_order(source)?;
    let step = batch_size.max(1);

    for table in tables {
        let table_schema = source.describe_table(&table)?;
        let progress = ckpt.tables.entry(table.clone()).or_default().clone();
        if progress.completed {
            continue;
        }
        let mut offset = progress.next_offset;
        let mut batch_idx = progress.batches_done;
        let mut rows_committed = progress.rows_committed;

        loop {
            if let Some((ftbl, fbatch)) = fail_on_batch {
                if ftbl == table && fbatch == batch_idx {
                    return Err(MigrateError::SimulatedFault {
                        table: table.clone(),
                        batch_index: batch_idx,
                    });
                }
            }

            let batch = source.fetch_batch(&table, offset, step)?;
            if batch.is_empty() {
                if let Some(entry) = ckpt.tables.get_mut(&table) {
                    entry.completed = true;
                }
                ckpt.save(checkpoint_path)?;
                break;
            }

            let count = batch.len();
            let (batch_hash, _) = table_sha256(&batch);
            target.append_batch_idempotent(&table, offset, batch, Some(&table_schema))?;
            offset += count;
            batch_idx += 1;
            rows_committed += count;

            ckpt.tables.insert(
                table.clone(),
                TableProgress {
                    next_offset: offset,
                    batches_done: batch_idx,
                    rows_committed,
                    completed: false,
                    indexes_built: false,
                    sequences_migrated: false,
                    last_batch_sha256: Some(batch_hash),
                },
            );
            ckpt.save(checkpoint_path)?;
        }
    }

    ckpt.phase = MigrationPhase::Reconciled;
    ckpt.save(checkpoint_path)?;
    Ok(ckpt)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SequenceReconciliation {
    pub sequence_name: String,
    pub table: Option<String>,
    pub column: Option<String>,
    pub expected_next: i64,
    pub increment_by: i64,
    pub target_max_value: Option<i64>,
    pub migrated: bool,
    pub collision_free: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableReconciliation {
    pub table: String,
    pub source_rows: usize,
    pub target_rows: usize,
    pub source_checksum: u64,
    pub target_checksum: u64,
    #[serde(default)]
    pub source_sha256: String,
    #[serde(default)]
    pub target_sha256: String,
    #[serde(default)]
    pub missing_rows: usize,
    #[serde(default)]
    pub extra_rows: usize,
    #[serde(default)]
    pub sample_missing_digests: Vec<String>,
    #[serde(default)]
    pub sample_extra_digests: Vec<String>,
    pub constraint_violations: Vec<String>,
    pub matched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconciliationReport {
    pub passed: bool,
    pub tables: Vec<TableReconciliation>,
    #[serde(default)]
    pub sequences: Vec<SequenceReconciliation>,
}

impl ReconciliationReport {
    pub fn to_json_pretty(&self) -> Result<String, MigrateError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("## Reconciliation Summary\n\n");
        out.push_str(&format!(
            "- **Passed:** `{}`\n\n",
            if self.passed { "PASS" } else { "FAIL" }
        ));
        out.push_str(
            "| Table | Src Rows | Tgt Rows | Src SHA-256 (prefix) | Tgt SHA-256 (prefix) | Missing | Extra | Violations | Matched |\n",
        );
        out.push_str("| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |\n");
        for t in &self.tables {
            let s_pre: String = t.source_sha256.chars().take(12).collect();
            let t_pre: String = t.target_sha256.chars().take(12).collect();
            out.push_str(&format!(
                "| `{}` | {} | {} | `{}` | `{}` | {} | {} | {} | `{}` |\n",
                t.table,
                t.source_rows,
                t.target_rows,
                s_pre,
                t_pre,
                t.missing_rows,
                t.extra_rows,
                t.constraint_violations.len(),
                t.matched
            ));
        }
        if !self.sequences.is_empty() {
            out.push_str("\n### Sequence & Identity Resume Checks\n\n");
            out.push_str(
                "| Sequence | Table.Column | Target Max | Resumed Start | Inc | Collision-Free |\n",
            );
            out.push_str("| :--- | :--- | :---: | :---: | :---: | :---: |\n");
            for s in &self.sequences {
                let owner = match (&s.table, &s.column) {
                    (Some(tbl), Some(col)) => format!("{tbl}.{col}"),
                    _ => "standalone".to_string(),
                };
                out.push_str(&format!(
                    "| `{}` | `{}` | {:?} | {} | {} | `{}` |\n",
                    s.sequence_name,
                    owner,
                    s.target_max_value,
                    s.expected_next,
                    s.increment_by,
                    s.collision_free
                ));
            }
        }
        out
    }
}

/// Deterministic FNV-1a 64-bit logical row-set checksum (order-independent via XOR).
///
/// Retained for backward compatibility with Wave 1–22 reports; use [`table_sha256`] and
/// [`row_sha256`] for collision- and duplicate-safe cryptographic reconciliation.
pub fn logical_rows_checksum(rows: &[LogicalRow]) -> u64 {
    let mut acc = 0u64;
    for row in rows {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for (k, v) in row {
            for &b in k.as_bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            h ^= 0xFF;
            let val_bytes = format!("{v:?}");
            for &b in val_bytes.as_bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        acc ^= h;
    }
    acc
}

/// Checks `NOT NULL`, `PRIMARY KEY`, `UNIQUE`, and `FOREIGN KEY` constraints on a target snapshot.
pub fn validate_target_constraints(
    table: &PgTable,
    metadata: &PgTableMetadata,
    target_rows: &[LogicalRow],
    parent_key_sets: &BTreeMap<String, BTreeMap<Vec<String>, HashSet<Vec<CellValue>>>>,
) -> Vec<String> {
    let mut violations = Vec::new();
    let pk_cols: Vec<&str> = table
        .columns
        .iter()
        .filter(|c| c.is_primary_key)
        .map(|c| c.name.as_str())
        .collect();
    let mut seen_pks: HashSet<Vec<CellValue>> = HashSet::new();
    type UniqueTracker<'a> = (&'a str, &'a [String], HashSet<Vec<CellValue>>);
    let mut seen_uniques: Vec<UniqueTracker<'_>> = metadata
        .unique_constraints
        .iter()
        .map(|u| (u.name.as_str(), u.columns.as_slice(), HashSet::new()))
        .collect();

    for (idx, row) in target_rows.iter().enumerate() {
        for col in &table.columns {
            if !col.nullable && matches!(row.get(&col.name), None | Some(CellValue::Null)) {
                violations.push(format!(
                    "row {idx}: NOT NULL violation on column '{}'",
                    col.name
                ));
            }
        }
        if !pk_cols.is_empty() {
            let pk_vals: Vec<CellValue> = pk_cols
                .iter()
                .map(|c| row.get(*c).cloned().unwrap_or(CellValue::Null))
                .collect();
            if !seen_pks.insert(pk_vals) {
                violations.push(format!("row {idx}: duplicate PRIMARY KEY"));
            }
        }
        for (uq_name, uq_cols, seen) in &mut seen_uniques {
            let vals: Vec<CellValue> = uq_cols
                .iter()
                .map(|c| row.get(c).cloned().unwrap_or(CellValue::Null))
                .collect();
            // PostgreSQL treats NULLs as distinct for UNIQUE constraints unless NULLS NOT DISTINCT.
            if vals.iter().any(|v| matches!(v, CellValue::Null)) {
                continue;
            }
            if !seen.insert(vals) {
                violations.push(format!(
                    "row {idx}: UNIQUE constraint '{uq_name}' violation"
                ));
            }
        }
        for fk in &metadata.foreign_keys {
            let fk_vals: Vec<CellValue> = fk
                .columns
                .iter()
                .map(|c| row.get(c).cloned().unwrap_or(CellValue::Null))
                .collect();
            if fk_vals.iter().any(|v| matches!(v, CellValue::Null)) {
                continue;
            }
            let exists = parent_key_sets
                .get(&fk.referenced_table)
                .and_then(|m| m.get(&fk.referenced_columns))
                .map(|set| set.contains(&fk_vals))
                .unwrap_or(false);
            if !exists {
                violations.push(format!(
                    "row {idx}: FOREIGN KEY '{}' violation referencing '{}'",
                    fk.name, fk.referenced_table
                ));
            }
        }
    }
    violations
}

/// Verify row counts, SHA-256 canonicalized per-row & table checksums, and constraints.
pub fn reconcile_migration(
    source: &dyn SourceCatalogReader,
    target: &VartaTargetSink,
) -> Result<ReconciliationReport, MigrateError> {
    let table_names = source.list_tables()?;
    let mut all_meta: BTreeMap<String, PgTableMetadata> = BTreeMap::new();
    for name in &table_names {
        all_meta.insert(name.clone(), source.table_metadata(name)?);
    }

    // Build parent key lookups required by foreign keys.
    let mut parent_key_sets: BTreeMap<String, BTreeMap<Vec<String>, HashSet<Vec<CellValue>>>> =
        BTreeMap::new();
    for meta in all_meta.values() {
        for fk in &meta.foreign_keys {
            let parent_rows = target
                .tables
                .get(&fk.referenced_table)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let keys: HashSet<Vec<CellValue>> = parent_rows
                .iter()
                .map(|r| {
                    fk.referenced_columns
                        .iter()
                        .map(|c| r.get(c).cloned().unwrap_or(CellValue::Null))
                        .collect()
                })
                .collect();
            parent_key_sets
                .entry(fk.referenced_table.clone())
                .or_default()
                .insert(fk.referenced_columns.clone(), keys);
        }
    }

    let mut tables = Vec::with_capacity(table_names.len());
    let mut all_ok = true;

    for name in table_names {
        let schema = source.describe_table(&name)?;
        let meta = all_meta.get(&name).cloned().unwrap_or_default();
        let src_count = source.count_rows(&name)?;
        let src_rows = source.fetch_batch(&name, 0, src_count.max(1))?;
        let tgt_rows = target.tables.get(&name).map(Vec::as_slice).unwrap_or(&[]);

        let src_sum = logical_rows_checksum(&src_rows);
        let tgt_sum = logical_rows_checksum(tgt_rows);
        let (src_sha, src_digests) = table_sha256(&src_rows);
        let (tgt_sha, tgt_digests) = table_sha256(tgt_rows);
        let (missing_rows, extra_rows, sample_missing_digests, sample_extra_digests) =
            diff_row_digests(&src_digests, &tgt_digests);

        let violations = validate_target_constraints(&schema, &meta, tgt_rows, &parent_key_sets);
        let matched = src_count == tgt_rows.len()
            && src_sha == tgt_sha
            && missing_rows == 0
            && extra_rows == 0
            && violations.is_empty();
        if !matched {
            all_ok = false;
        }

        tables.push(TableReconciliation {
            table: name,
            source_rows: src_count,
            target_rows: tgt_rows.len(),
            source_checksum: src_sum,
            target_checksum: tgt_sum,
            source_sha256: src_sha,
            target_sha256: tgt_sha,
            missing_rows,
            extra_rows,
            sample_missing_digests,
            sample_extra_digests,
            constraint_violations: violations,
            matched,
        });
    }

    Ok(ReconciliationReport {
        passed: all_ok,
        tables,
        sequences: Vec::new(),
    })
}
