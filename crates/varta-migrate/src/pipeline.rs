use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::schema::{
    assess_compatibility, CellValue, CompatibilityStatus, LogicalRow, MigrateError, PgTable,
    SourceCatalogReader,
};

/// In-memory synthetic PostgreSQL fixture implementing strictly read-only SourceCatalogReader.
#[derive(Debug, Default)]
pub struct SyntheticPgSource {
    schemas: BTreeMap<String, PgTable>,
    rows: HashMap<String, Vec<LogicalRow>>,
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
}

impl SourceCatalogReader for SyntheticPgSource {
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
}

/// Target VartaDB sink for prototype migration & reconciliation.
#[derive(Debug, Default)]
pub struct VartaTargetSink {
    pub tables: HashMap<String, Vec<LogicalRow>>,
    applied_offsets: std::collections::HashSet<(String, usize)>,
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
            let mut seen_pks: std::collections::HashSet<Vec<String>> =
                std::collections::HashSet::new();
            let pk_cols: Vec<&str> = tbl
                .columns
                .iter()
                .filter(|c| c.is_primary_key)
                .map(|c| c.name.as_str())
                .collect();

            if !pk_cols.is_empty() {
                for row in existing {
                    let pk_key: Vec<String> = pk_cols
                        .iter()
                        .map(|c| format!("{:?}", row.get(*c)))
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
                    let pk_key: Vec<String> = pk_cols
                        .iter()
                        .map(|c| format!("{:?}", row.get(*c)))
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TableProgress {
    pub next_offset: usize,
    pub batches_done: usize,
    pub completed: bool,
}

/// Resumable migration checkpoint persisted as JSON.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MigrationCheckpoint {
    pub tables: BTreeMap<String, TableProgress>,
}

impl MigrationCheckpoint {
    pub fn load_or_new(path: &Path) -> Result<Self, MigrateError> {
        if path.exists() {
            let bytes = std::fs::read(path)?;
            Ok(serde_json::from_slice(&bytes)?)
        } else {
            Ok(Self::default())
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), MigrateError> {
        let bytes = serde_json::to_vec_pretty(self)?;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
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

    let mut ckpt = MigrationCheckpoint::load_or_new(checkpoint_path)?;
    let tables = source.list_tables()?;

    for table in tables {
        let table_schema = source.describe_table(&table)?;
        let progress = ckpt.tables.entry(table.clone()).or_default().clone();
        if progress.completed {
            continue;
        }
        let mut offset = progress.next_offset;
        let mut batch_idx = progress.batches_done;

        loop {
            if let Some((ftbl, fbatch)) = fail_on_batch {
                if ftbl == table && fbatch == batch_idx {
                    return Err(MigrateError::SimulatedFault {
                        table: table.clone(),
                        batch_index: batch_idx,
                    });
                }
            }

            let batch = source.fetch_batch(&table, offset, batch_size)?;
            if batch.is_empty() {
                if let Some(entry) = ckpt.tables.get_mut(&table) {
                    entry.completed = true;
                }
                ckpt.save(checkpoint_path)?;
                break;
            }

            let count = batch.len();
            target.append_batch_idempotent(&table, offset, batch, Some(&table_schema))?;
            offset += count;
            batch_idx += 1;

            ckpt.tables.insert(
                table.clone(),
                TableProgress {
                    next_offset: offset,
                    batches_done: batch_idx,
                    completed: false,
                },
            );
            ckpt.save(checkpoint_path)?;
        }
    }

    Ok(ckpt)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableReconciliation {
    pub table: String,
    pub source_rows: usize,
    pub target_rows: usize,
    pub source_checksum: u64,
    pub target_checksum: u64,
    pub constraint_violations: Vec<String>,
    pub matched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconciliationReport {
    pub passed: bool,
    pub tables: Vec<TableReconciliation>,
}

/// Deterministic FNV-1a 64-bit logical row-set checksum (order-independent via XOR).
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

/// Verify row counts, logical checksums, and NOT NULL / PRIMARY KEY constraints.
pub fn reconcile_migration(
    source: &dyn SourceCatalogReader,
    target: &VartaTargetSink,
) -> Result<ReconciliationReport, MigrateError> {
    let table_names = source.list_tables()?;
    let mut tables = Vec::with_capacity(table_names.len());
    let mut all_ok = true;

    for name in table_names {
        let schema = source.describe_table(&name)?;
        let src_count = source.count_rows(&name)?;
        let src_rows = source.fetch_batch(&name, 0, src_count.max(1))?;
        let tgt_rows = target.tables.get(&name).map(Vec::as_slice).unwrap_or(&[]);

        let src_sum = logical_rows_checksum(&src_rows);
        let tgt_sum = logical_rows_checksum(tgt_rows);

        let mut violations = Vec::new();
        let pk_cols: Vec<&str> = schema
            .columns
            .iter()
            .filter(|c| c.is_primary_key)
            .map(|c| c.name.as_str())
            .collect();
        let mut seen_pks: HashSet<Vec<CellValue>> = HashSet::new();

        for (idx, row) in tgt_rows.iter().enumerate() {
            for col in &schema.columns {
                if !col.nullable {
                    match row.get(&col.name) {
                        None | Some(CellValue::Null) => {
                            violations.push(format!(
                                "row {idx}: NOT NULL violation on column '{}'",
                                col.name
                            ));
                        }
                        _ => {}
                    }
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
        }

        let matched = src_count == tgt_rows.len() && src_sum == tgt_sum && violations.is_empty();
        if !matched {
            all_ok = false;
        }

        tables.push(TableReconciliation {
            table: name,
            source_rows: src_count,
            target_rows: tgt_rows.len(),
            source_checksum: src_sum,
            target_checksum: tgt_sum,
            constraint_violations: violations,
            matched,
        });
    }

    Ok(ReconciliationReport {
        passed: all_ok,
        tables,
    })
}
