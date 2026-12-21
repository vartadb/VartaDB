use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MigrateError {
    #[error("source error: {0}")]
    Source(String),
    #[error("target error: {0}")]
    Target(String),
    #[error("migration blocked: {0}")]
    Incompatible(String),
    #[error("checkpoint io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("checkpoint serde error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("simulated fault at batch {batch_index} of table {table}")]
    SimulatedFault { table: String, batch_index: usize },
}

/// Strictly read-only trait for source database inspection and streaming.
/// Notice: zero write/DDL/DML methods exist on this trait, enforcing read-only source access by construction.
pub trait SourceCatalogReader {
    fn list_tables(&self) -> Result<Vec<String>, MigrateError>;
    fn describe_table(&self, table: &str) -> Result<PgTable, MigrateError>;
    fn fetch_batch(
        &self,
        table: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<LogicalRow>, MigrateError>;
    fn count_rows(&self, table: &str) -> Result<usize, MigrateError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgColumn {
    pub name: String,
    pub pg_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgTable {
    pub schema: String,
    pub name: String,
    pub columns: Vec<PgColumn>,
    pub has_triggers: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CellValue {
    Null,
    Int(i64),
    Text(String),
    Bool(bool),
    Bytes(Vec<u8>),
}

pub type LogicalRow = BTreeMap<String, CellValue>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeMappingOutcome {
    Exact(String),
    WithWarning { varta_type: String, warning: String },
    Unsupported { reason: String },
}

pub fn map_pg_type_to_varta(pg_type: &str) -> TypeMappingOutcome {
    let norm = pg_type.trim().to_ascii_lowercase();
    if norm == "int4" || norm == "integer" || norm == "serial" {
        TypeMappingOutcome::Exact("INT32".to_string())
    } else if norm == "int8" || norm == "bigint" || norm == "bigserial" {
        TypeMappingOutcome::Exact("INT64".to_string())
    } else if norm == "bool" || norm == "boolean" {
        TypeMappingOutcome::Exact("BOOL".to_string())
    } else if norm == "text" {
        TypeMappingOutcome::Exact("TEXT".to_string())
    } else if norm.starts_with("varchar") || norm.starts_with("character varying") {
        TypeMappingOutcome::WithWarning {
            varta_type: "TEXT".to_string(),
            warning: format!(
                "{pg_type} mapped to unbounded TEXT; enforce length via CHECK if needed"
            ),
        }
    } else if norm.starts_with("numeric") || norm.starts_with("decimal") {
        TypeMappingOutcome::Exact(norm.to_ascii_uppercase())
    } else if norm == "timestamp" || norm == "timestamp without time zone" {
        TypeMappingOutcome::Exact("TIMESTAMP".to_string())
    } else if norm == "timestamptz" || norm == "timestamp with time zone" {
        TypeMappingOutcome::WithWarning {
            varta_type: "TIMESTAMP".to_string(),
            warning: "timestamptz normalized to UTC TIMESTAMP".to_string(),
        }
    } else if norm == "uuid" {
        TypeMappingOutcome::Exact("UUID".to_string())
    } else if norm == "bytea" {
        TypeMappingOutcome::Exact("BYTES".to_string())
    } else if norm == "json" || norm == "jsonb" {
        TypeMappingOutcome::Exact("JSON".to_string())
    } else {
        TypeMappingOutcome::Unsupported {
            reason: format!("PostgreSQL type '{pg_type}' has no VartaDB equivalent in MVP"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompatibilityStatus {
    Compatible,
    CompatibleWithWarnings,
    Incompatible,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableCompatibility {
    pub table: String,
    pub status: CompatibilityStatus,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
    pub mapped_columns: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatibilityReport {
    pub overall: CompatibilityStatus,
    pub tables: Vec<TableCompatibility>,
}

pub fn assess_compatibility(
    source: &dyn SourceCatalogReader,
) -> Result<CompatibilityReport, MigrateError> {
    let table_names = source.list_tables()?;
    let mut tables = Vec::with_capacity(table_names.len());
    let mut overall = CompatibilityStatus::Compatible;

    for name in table_names {
        let tbl = source.describe_table(&name)?;
        let mut warnings = Vec::new();
        let mut blockers = Vec::new();
        let mut mapped_columns = Vec::new();

        if tbl.has_triggers {
            warnings.push(format!(
                "table '{}' has PG triggers; migrate manually to VartaRules",
                tbl.name
            ));
        }

        for col in &tbl.columns {
            match map_pg_type_to_varta(&col.pg_type) {
                TypeMappingOutcome::Exact(vt) => mapped_columns.push((col.name.clone(), vt)),
                TypeMappingOutcome::WithWarning {
                    varta_type,
                    warning,
                } => {
                    warnings.push(format!("column '{}': {warning}", col.name));
                    mapped_columns.push((col.name.clone(), varta_type));
                }
                TypeMappingOutcome::Unsupported { reason } => {
                    blockers.push(format!("column '{}': {reason}", col.name));
                }
            }
        }

        let status = if !blockers.is_empty() {
            overall = CompatibilityStatus::Incompatible;
            CompatibilityStatus::Incompatible
        } else if !warnings.is_empty() {
            if overall == CompatibilityStatus::Compatible {
                overall = CompatibilityStatus::CompatibleWithWarnings;
            }
            CompatibilityStatus::CompatibleWithWarnings
        } else {
            CompatibilityStatus::Compatible
        };

        tables.push(TableCompatibility {
            table: tbl.name,
            status,
            warnings,
            blockers,
            mapped_columns,
        });
    }

    Ok(CompatibilityReport { overall, tables })
}

/// Dry-run DDL conversion to VartaDB SQL without mutating any target.
pub fn dry_run_convert(source: &dyn SourceCatalogReader) -> Result<Vec<String>, MigrateError> {
    let report = assess_compatibility(source)?;
    if report.overall == CompatibilityStatus::Incompatible {
        return Err(MigrateError::Incompatible(
            "cannot generate DDL for incompatible schema".to_string(),
        ));
    }

    let mut ddls = Vec::with_capacity(report.tables.len());
    for tc in report.tables {
        let tbl = source.describe_table(&tc.table)?;
        let mut col_defs = Vec::new();
        let mut pks = Vec::new();
        for (col_meta, (_, varta_type)) in tbl.columns.iter().zip(tc.mapped_columns.iter()) {
            let null_kw = if col_meta.nullable { "" } else { " NOT NULL" };
            col_defs.push(format!("  {} {}{}", col_meta.name, varta_type, null_kw));
            if col_meta.is_primary_key {
                pks.push(col_meta.name.clone());
            }
        }
        if !pks.is_empty() {
            col_defs.push(format!("  PRIMARY KEY ({})", pks.join(", ")));
        }
        ddls.push(format!(
            "CREATE TABLE {} (\n{}\n);",
            tbl.name,
            col_defs.join(",\n")
        ));
    }
    Ok(ddls)
}
