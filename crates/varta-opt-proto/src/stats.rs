use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned by the optimizer prototype.
#[derive(Debug, Error, Clone, PartialEq)]
pub enum OptError {
    #[error("unknown table: {0}")]
    UnknownTable(String),
    #[error("unknown column: {0}")]
    UnknownColumn(String),
    #[error("invalid statistics for {0}: {1}")]
    InvalidStats(String, String),
    #[error("expression depth {depth} exceeds bound {max_depth}")]
    ExprDepthExceeded { depth: usize, max_depth: usize },
    #[error("join relation count {count} exceeds bound {max_relations}")]
    JoinBoundExceeded { count: usize, max_relations: usize },
    #[error("optimizer search step budget {budget} exhausted")]
    SearchBudgetExhausted { budget: usize },
    #[error("type mismatch in execution: {0}")]
    TypeMismatch(String),
}

/// Statistics for a single column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnStats {
    pub ndv: f64,
    pub null_frac: f64,
    pub min_val: Option<i64>,
    pub max_val: Option<i64>,
}

impl ColumnStats {
    pub fn validate(&self, name: &str) -> Result<(), OptError> {
        if !self.ndv.is_finite() || self.ndv < 0.0 {
            return Err(OptError::InvalidStats(
                name.to_string(),
                "ndv must be finite and >= 0".to_string(),
            ));
        }
        if !self.null_frac.is_finite() || !(0.0..=1.0).contains(&self.null_frac) {
            return Err(OptError::InvalidStats(
                name.to_string(),
                "null_frac must be in [0.0, 1.0]".to_string(),
            ));
        }
        if let (Some(min), Some(max)) = (self.min_val, self.max_val) {
            if min > max {
                return Err(OptError::InvalidStats(
                    name.to_string(),
                    "min_val cannot exceed max_val".to_string(),
                ));
            }
        }
        Ok(())
    }
}

/// Index metadata for a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexStats {
    pub name: String,
    pub column: String,
    pub unique: bool,
}

/// Table-level statistics and available indexes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableStats {
    pub name: String,
    pub row_count: f64,
    pub page_count: f64,
    pub columns: BTreeMap<String, ColumnStats>,
    pub indexes: Vec<IndexStats>,
}

impl TableStats {
    pub fn validate(&self) -> Result<(), OptError> {
        if !self.row_count.is_finite() || self.row_count < 0.0 {
            return Err(OptError::InvalidStats(
                self.name.clone(),
                "row_count must be finite and >= 0".to_string(),
            ));
        }
        if !self.page_count.is_finite() || self.page_count < 0.0 {
            return Err(OptError::InvalidStats(
                self.name.clone(),
                "page_count must be finite and >= 0".to_string(),
            ));
        }
        for (col, stats) in &self.columns {
            stats.validate(col)?;
        }
        Ok(())
    }

    pub fn has_index_on(&self, col: &str) -> Option<&IndexStats> {
        self.indexes.iter().find(|idx| idx.column == col)
    }
}

/// Catalog holding table statistics and an epoch counter for plan invalidation.
#[derive(Debug, Clone, Default)]
pub struct StatsCatalog {
    pub epoch: u64,
    tables: HashMap<String, TableStats>,
}

impl StatsCatalog {
    pub fn new() -> Self {
        Self {
            epoch: 1,
            tables: HashMap::new(),
        }
    }

    pub fn register_table(&mut self, stats: TableStats) -> Result<(), OptError> {
        stats.validate()?;
        self.tables.insert(stats.name.clone(), stats);
        self.epoch = self.epoch.saturating_add(1);
        Ok(())
    }

    pub fn get_table(&self, name: &str) -> Result<&TableStats, OptError> {
        self.tables
            .get(name)
            .ok_or_else(|| OptError::UnknownTable(name.to_string()))
    }

    pub fn bump_epoch(&mut self) {
        self.epoch = self.epoch.saturating_add(1);
    }
}
