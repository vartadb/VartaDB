//! Combined JSON/Markdown migration reporting and synthetic staging cutover/rollback coordinator.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use varta_security::sha256_hex;

use crate::pipeline::{atomic_write_json_fsync, ReconciliationReport};
use crate::schema::{CompatibilityReport, MigrateError, SourceDialect};

/// End-to-end report emitted by a VartaMigrate run (JSON + Markdown).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FullMigrationReport {
    pub execution_mode: String,
    pub source_dialect: SourceDialect,
    pub schema_fingerprint_sha256: String,
    pub table_order: Vec<String>,
    pub compatibility: CompatibilityReport,
    pub executed_ddl: Vec<String>,
    pub reconciliation: Option<ReconciliationReport>,
    pub notes: Vec<String>,
}

impl FullMigrationReport {
    pub fn to_json_pretty(&self) -> Result<String, MigrateError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# VartaMigrate Execution Report\n\n");
        out.push_str(&format!(
            "- **Execution mode:** `{}`\n",
            self.execution_mode
        ));
        out.push_str(&format!(
            "- **Source dialect:** `{:?}`\n",
            self.source_dialect
        ));
        out.push_str(&format!(
            "- **Schema fingerprint (SHA-256):** `{}`\n",
            self.schema_fingerprint_sha256
        ));
        out.push_str(&format!(
            "- **Topological load order:** `{}`\n\n",
            self.table_order.join(" -> ")
        ));
        out.push_str(&self.compatibility.to_markdown());
        out.push('\n');
        if let Some(rec) = &self.reconciliation {
            out.push_str(&rec.to_markdown());
            out.push('\n');
        }
        if !self.executed_ddl.is_empty() {
            out.push_str("## Executed / Planned VartaDB DDL\n\n```sql\n");
            for stmt in &self.executed_ddl {
                out.push_str(stmt);
                out.push('\n');
            }
            out.push_str("```\n\n");
        }
        if !self.notes.is_empty() {
            out.push_str("## Honest Notes & Limitations\n\n");
            for n in &self.notes {
                out.push_str(&format!("- {n}\n"));
            }
        }
        out
    }

    /// Persists `migration_report.json` and `migration_report.md` into `dir`.
    pub fn write_to_dir(&self, dir: &Path) -> Result<(PathBuf, PathBuf), MigrateError> {
        std::fs::create_dir_all(dir)?;
        let json_path = dir.join("migration_report.json");
        let md_path = dir.join("migration_report.md");
        atomic_write_json_fsync(&json_path, self)?;
        std::fs::write(&md_path, self.to_markdown())?;
        Ok((json_path, md_path))
    }
}

/// Explicit state machine for staging cutover and rollback drills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CutoverState {
    Prepared,
    CutoverActive,
    RolledBack,
}

/// Immutable per-table digest snapshot captured prior to cutover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableDigestSnapshot {
    pub row_count: usize,
    pub sha256: String,
}

/// Persisted cutover & rollback manifest proving source preservation and pre-cutover state retention.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CutoverManifest {
    pub cutover_id: String,
    pub state: CutoverState,
    pub active_write_endpoint: String,
    pub source_endpoint: String,
    pub target_endpoint: String,
    pub checkpoint_path: String,
    pub checkpoint_sha256: String,
    pub pre_cutover_backup_dir: String,
    pub pre_cutover_source_tables: BTreeMap<String, TableDigestSnapshot>,
    pub pre_cutover_target_tables: BTreeMap<String, TableDigestSnapshot>,
    pub post_cutover_delta_tables: BTreeMap<String, isize>,
    pub rollback_reason: Option<String>,
    pub source_verified_untouched_on_rollback: bool,
}

/// Prepares a cutover manifest after validating full reconciliation and sequence checks.
///
/// Copies the checkpoint file into `pre_cutover_backup_dir` and records SHA-256 checksums of both
/// source and target snapshots so rollback can prove neither pre-cutover state was lost or mutated.
#[allow(clippy::too_many_arguments)]
pub fn prepare_cutover(
    cutover_id: &str,
    source_endpoint: &str,
    target_endpoint: &str,
    checkpoint_path: &Path,
    pre_cutover_backup_dir: &Path,
    manifest_path: &Path,
    reconciliation: &ReconciliationReport,
) -> Result<CutoverManifest, MigrateError> {
    if !reconciliation.passed {
        return Err(MigrateError::Cutover(
            "cannot prepare cutover: reconciliation failed".to_string(),
        ));
    }
    if reconciliation.sequences.iter().any(|s| !s.collision_free) {
        return Err(MigrateError::Cutover(
            "cannot prepare cutover: one or more sequences are not collision-free".to_string(),
        ));
    }
    if !checkpoint_path.exists() {
        return Err(MigrateError::Cutover(format!(
            "checkpoint '{}' not found",
            checkpoint_path.display()
        )));
    }
    let ckpt_bytes = std::fs::read(checkpoint_path)?;
    let ckpt_sha = sha256_hex(&ckpt_bytes);
    std::fs::create_dir_all(pre_cutover_backup_dir)?;
    let backup_ckpt = pre_cutover_backup_dir.join("checkpoint.pre_cutover.json");
    std::fs::write(&backup_ckpt, &ckpt_bytes)?;
    let backup_recon = pre_cutover_backup_dir.join("reconciliation.pre_cutover.json");
    atomic_write_json_fsync(&backup_recon, reconciliation)?;

    let mut pre_src = BTreeMap::new();
    let mut pre_tgt = BTreeMap::new();
    for t in &reconciliation.tables {
        pre_src.insert(
            t.table.clone(),
            TableDigestSnapshot {
                row_count: t.source_rows,
                sha256: t.source_sha256.clone(),
            },
        );
        pre_tgt.insert(
            t.table.clone(),
            TableDigestSnapshot {
                row_count: t.target_rows,
                sha256: t.target_sha256.clone(),
            },
        );
    }

    let manifest = CutoverManifest {
        cutover_id: cutover_id.to_string(),
        state: CutoverState::Prepared,
        active_write_endpoint: source_endpoint.to_string(),
        source_endpoint: source_endpoint.to_string(),
        target_endpoint: target_endpoint.to_string(),
        checkpoint_path: checkpoint_path.display().to_string(),
        checkpoint_sha256: ckpt_sha,
        pre_cutover_backup_dir: pre_cutover_backup_dir.display().to_string(),
        pre_cutover_source_tables: pre_src,
        pre_cutover_target_tables: pre_tgt,
        post_cutover_delta_tables: BTreeMap::new(),
        rollback_reason: None,
        source_verified_untouched_on_rollback: false,
    };
    atomic_write_json_fsync(manifest_path, &manifest)?;
    Ok(manifest)
}

/// Switches `active_write_endpoint` from source PostgreSQL to target VartaDB.
pub fn execute_cutover(manifest_path: &Path) -> Result<CutoverManifest, MigrateError> {
    let bytes = std::fs::read(manifest_path)?;
    let mut manifest: CutoverManifest = serde_json::from_slice(&bytes)?;
    if manifest.state != CutoverState::Prepared {
        return Err(MigrateError::Cutover(format!(
            "cannot execute cutover from state {:?}",
            manifest.state
        )));
    }
    manifest.state = CutoverState::CutoverActive;
    manifest.active_write_endpoint = manifest.target_endpoint.clone();
    atomic_write_json_fsync(manifest_path, &manifest)?;
    Ok(manifest)
}

/// Rolls routing back to the untouched source PostgreSQL endpoint while preserving pre-cutover
/// target snapshot metadata and recording any post-cutover row deltas on target.
pub fn execute_rollback(
    manifest_path: &Path,
    current_source_check: &ReconciliationReport,
    reason: &str,
) -> Result<CutoverManifest, MigrateError> {
    let bytes = std::fs::read(manifest_path)?;
    let mut manifest: CutoverManifest = serde_json::from_slice(&bytes)?;
    if !matches!(
        manifest.state,
        CutoverState::Prepared | CutoverState::CutoverActive
    ) {
        return Err(MigrateError::Cutover(format!(
            "cannot rollback from state {:?}",
            manifest.state
        )));
    }

    // Verify source snapshot is byte-for-byte identical to pre-cutover state.
    let mut source_untouched =
        current_source_check.tables.len() == manifest.pre_cutover_source_tables.len();
    let mut deltas = BTreeMap::new();
    for t in &current_source_check.tables {
        match manifest.pre_cutover_source_tables.get(&t.table) {
            Some(pre) if pre.row_count == t.source_rows && pre.sha256 == t.source_sha256 => {}
            _ => source_untouched = false,
        }
        if let Some(pre_tgt) = manifest.pre_cutover_target_tables.get(&t.table) {
            let delta = t.target_rows as isize - pre_tgt.row_count as isize;
            if delta != 0 || t.target_sha256 != pre_tgt.sha256 {
                deltas.insert(t.table.clone(), delta);
            }
        }
    }

    if !source_untouched {
        return Err(MigrateError::Cutover(
            "source database changed relative to pre-cutover snapshot; refusing blind rollback"
                .to_string(),
        ));
    }

    manifest.state = CutoverState::RolledBack;
    manifest.active_write_endpoint = manifest.source_endpoint.clone();
    manifest.post_cutover_delta_tables = deltas;
    manifest.rollback_reason = Some(reason.to_string());
    manifest.source_verified_untouched_on_rollback = true;
    atomic_write_json_fsync(manifest_path, &manifest)?;
    Ok(manifest)
}
