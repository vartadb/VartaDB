use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use varta_security::sha256_hex;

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
    #[error("checkpoint integrity error: {0}")]
    CheckpointIntegrity(String),
    #[error("sequence migration error: {0}")]
    Sequence(String),
    #[error("reconciliation mismatch: {0}")]
    ReconciliationMismatch(String),
    #[error("cutover error: {0}")]
    Cutover(String),
}

/// Source database dialect for schema discovery and type mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SourceDialect {
    #[default]
    Postgres,
    MySql,
}

/// Referential action on a PostgreSQL `FOREIGN KEY` constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PgFkAction {
    #[default]
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

impl PgFkAction {
    pub fn from_pg_code(code: &str) -> Self {
        match code.trim().to_ascii_lowercase().as_str() {
            "a" | "no action" | "" => Self::NoAction,
            "r" | "restrict" => Self::Restrict,
            "c" | "cascade" => Self::Cascade,
            "n" | "set null" => Self::SetNull,
            "d" | "set default" => Self::SetDefault,
            _ => Self::NoAction,
        }
    }

    pub fn is_supported_in_varta(self) -> bool {
        matches!(self, Self::NoAction | Self::Restrict)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoAction => "NO ACTION",
            Self::Restrict => "RESTRICT",
            Self::Cascade => "CASCADE",
            Self::SetNull => "SET NULL",
            Self::SetDefault => "SET DEFAULT",
        }
    }
}

/// PostgreSQL `UNIQUE` constraint descriptor (single-column or composite).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgUniqueConstraint {
    pub name: String,
    pub columns: Vec<String>,
}

/// PostgreSQL `FOREIGN KEY` constraint descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
    #[serde(default)]
    pub on_delete: PgFkAction,
    #[serde(default)]
    pub on_update: PgFkAction,
    #[serde(default)]
    pub deferrable: bool,
}

/// PostgreSQL `CHECK` constraint descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgCheckConstraint {
    pub name: String,
    /// Raw boolean expression inside `CHECK (...)` (outer parentheses optional).
    pub expression: String,
}

/// PostgreSQL secondary index descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgIndex {
    pub name: String,
    pub columns: Vec<String>,
    #[serde(default)]
    pub unique: bool,
    #[serde(default = "default_btree_method")]
    pub method: String,
    #[serde(default)]
    pub where_clause: Option<String>,
    #[serde(default)]
    pub is_expression: bool,
}

fn default_btree_method() -> String {
    "btree".to_string()
}

/// PostgreSQL identity or `SERIAL`/`BIGSERIAL` column specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgIdentitySpec {
    pub column: String,
    pub sequence_name: String,
    #[serde(default)]
    pub always: bool,
    #[serde(default = "default_increment")]
    pub increment_by: i64,
    #[serde(default)]
    pub start_value: Option<i64>,
    #[serde(default)]
    pub min_value: Option<i64>,
    #[serde(default)]
    pub max_value: Option<i64>,
    #[serde(default)]
    pub cycle: bool,
    #[serde(default)]
    pub last_value: Option<i64>,
    #[serde(default)]
    pub is_called: bool,
}

fn default_increment() -> i64 {
    1
}

/// Standalone PostgreSQL sequence descriptor (`pg_sequences`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgSequence {
    pub schema: String,
    pub name: String,
    #[serde(default = "default_increment")]
    pub start_value: i64,
    #[serde(default = "default_increment")]
    pub increment_by: i64,
    #[serde(default)]
    pub min_value: Option<i64>,
    #[serde(default)]
    pub max_value: Option<i64>,
    #[serde(default)]
    pub cycle: bool,
    #[serde(default)]
    pub last_value: Option<i64>,
    #[serde(default)]
    pub is_called: bool,
}

/// Extended per-table PostgreSQL metadata (constraints, indexes, identities, generated columns).
///
/// Kept separate from [`PgTable`] so existing callers remain source-compatible while live and
/// synthetic migrations carry full relational fidelity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgTableMetadata {
    #[serde(default)]
    pub unique_constraints: Vec<PgUniqueConstraint>,
    #[serde(default)]
    pub foreign_keys: Vec<PgForeignKey>,
    #[serde(default)]
    pub check_constraints: Vec<PgCheckConstraint>,
    #[serde(default)]
    pub indexes: Vec<PgIndex>,
    #[serde(default)]
    pub identities: Vec<PgIdentitySpec>,
    /// Columns defined as `GENERATED ALWAYS AS (<expr>) STORED` (unsupported in RC5).
    #[serde(default)]
    pub generated_expressions: BTreeMap<String, String>,
    /// Arbitrary unsupported table features discovered during live catalog inspection (e.g. RLS).
    #[serde(default)]
    pub unsupported_features: Vec<String>,
}

/// Strictly read-only trait for source database inspection and streaming.
/// Notice: zero write/DDL/DML methods exist on this trait, enforcing read-only source access by construction.
pub trait SourceCatalogReader {
    fn dialect(&self) -> SourceDialect {
        SourceDialect::Postgres
    }
    fn list_tables(&self) -> Result<Vec<String>, MigrateError>;
    fn describe_table(&self, table: &str) -> Result<PgTable, MigrateError>;
    fn fetch_batch(
        &self,
        table: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<LogicalRow>, MigrateError>;
    fn count_rows(&self, table: &str) -> Result<usize, MigrateError>;

    /// Optional extended metadata (constraints, indexes, identities, unsupported features).
    fn table_metadata(&self, _table: &str) -> Result<PgTableMetadata, MigrateError> {
        Ok(PgTableMetadata::default())
    }

    /// Optional standalone sequences present in the source schema.
    fn sequences(&self) -> Result<Vec<PgSequence>, MigrateError> {
        Ok(Vec::new())
    }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MySqlColumn {
    pub name: String,
    pub mysql_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MySqlTable {
    pub database: String,
    pub name: String,
    pub columns: Vec<MySqlColumn>,
    pub has_triggers: bool,
}

impl MySqlTable {
    /// Converts a MySQL table descriptor into the unified [`PgTable`] catalog representation.
    pub fn to_source_table(&self) -> PgTable {
        PgTable {
            schema: self.database.clone(),
            name: self.name.clone(),
            columns: self
                .columns
                .iter()
                .map(|c| PgColumn {
                    name: c.name.clone(),
                    pg_type: c.mysql_type.clone(),
                    nullable: c.nullable,
                    is_primary_key: c.is_primary_key,
                })
                .collect(),
            has_triggers: self.has_triggers,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CellValue {
    Null,
    Int(i64),
    Text(String),
    Bool(bool),
    Bytes(Vec<u8>),
    Decimal(String),
    Timestamp(String),
}

pub type LogicalRow = BTreeMap<String, CellValue>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeMappingOutcome {
    Exact(String),
    WithWarning { varta_type: String, warning: String },
    Unsupported { reason: String },
}

/// Validates that an identifier is safe to emit unquoted in VartaDB SQL DDL/DML.
pub fn validate_safe_ident(ident: &str) -> Result<&str, MigrateError> {
    if ident.is_empty() || ident.len() > 128 {
        return Err(MigrateError::Incompatible(format!(
            "invalid SQL identifier length for '{ident}'"
        )));
    }
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return Err(MigrateError::Incompatible(
            "empty SQL identifier".to_string(),
        ));
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return Err(MigrateError::Incompatible(format!(
            "identifier '{ident}' must start with ASCII letter or '_'"
        )));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(MigrateError::Incompatible(format!(
            "identifier '{ident}' contains unsupported characters for VartaDB SQL S1"
        )));
    }
    Ok(ident)
}

/// Double-quote a PostgreSQL identifier safely (`"` escaped as `""`).
pub fn quote_pg_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Single-quote a PostgreSQL string literal safely (`'` escaped as `''`).
pub fn quote_pg_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn validate_decimal_precision_scale(spec: &str) -> Result<(), String> {
    let Some(open) = spec.find('(') else {
        return Ok(());
    };
    let Some(close) = spec.rfind(')') else {
        return Err(format!("malformed decimal type modifier '{spec}'"));
    };
    if close <= open + 1 {
        return Err(format!("empty decimal type modifier '{spec}'"));
    }
    let inner = &spec[open + 1..close];
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    match parts.as_slice() {
        [p_str] => {
            let p: u8 = p_str
                .parse()
                .map_err(|_| format!("invalid decimal precision in '{spec}'"))?;
            if p == 0 || p > 38 {
                return Err(format!(
                    "decimal precision {p} in '{spec}' exceeds VartaDB 1..=38 range"
                ));
            }
            Ok(())
        }
        [p_str, s_str] => {
            let p: u8 = p_str
                .parse()
                .map_err(|_| format!("invalid decimal precision in '{spec}'"))?;
            let s: u8 = s_str
                .parse()
                .map_err(|_| format!("invalid decimal scale in '{spec}'"))?;
            if p == 0 || p > 38 || s > p {
                return Err(format!(
                    "decimal({p},{s}) in '{spec}' outside VartaDB precision<=38 / scale<=precision bounds"
                ));
            }
            Ok(())
        }
        _ => Err(format!("invalid decimal modifier arity in '{spec}'")),
    }
}

pub fn map_pg_type_to_varta(pg_type: &str) -> TypeMappingOutcome {
    let norm = pg_type.trim().to_ascii_lowercase();
    if norm.ends_with("[]") {
        return TypeMappingOutcome::Unsupported {
            reason: format!("PostgreSQL array type '{pg_type}' has no VartaDB scalar equivalent"),
        };
    }
    if norm == "int2"
        || norm == "smallint"
        || norm == "smallserial"
        || norm == "int4"
        || norm == "int"
        || norm == "integer"
        || norm == "serial"
    {
        TypeMappingOutcome::Exact("INT32".to_string())
    } else if norm == "int8" || norm == "bigint" || norm == "bigserial" {
        TypeMappingOutcome::Exact("INT64".to_string())
    } else if norm == "bool" || norm == "boolean" {
        TypeMappingOutcome::Exact("BOOL".to_string())
    } else if norm == "float8" || norm == "double precision" {
        TypeMappingOutcome::Exact("FLOAT64".to_string())
    } else if norm == "float4" || norm == "real" {
        TypeMappingOutcome::WithWarning {
            varta_type: "FLOAT64".to_string(),
            warning: format!(
                "{pg_type} widened to IEEE-754 FLOAT64; binary32 rounding precision may differ"
            ),
        }
    } else if norm == "text" {
        TypeMappingOutcome::Exact("TEXT".to_string())
    } else if norm.starts_with("varchar")
        || norm.starts_with("character varying")
        || norm.starts_with("char(")
        || norm == "char"
        || norm == "bpchar"
        || norm.starts_with("character(")
    {
        TypeMappingOutcome::WithWarning {
            varta_type: "TEXT".to_string(),
            warning: format!(
                "{pg_type} mapped to unbounded TEXT; enforce length via CHECK if needed"
            ),
        }
    } else if norm.starts_with("numeric") || norm.starts_with("decimal") {
        match validate_decimal_precision_scale(&norm) {
            Ok(()) => TypeMappingOutcome::Exact(norm.to_ascii_uppercase()),
            Err(reason) => TypeMappingOutcome::Unsupported { reason },
        }
    } else if norm == "timestamp"
        || norm.starts_with("timestamp(")
        || norm == "timestamp without time zone"
    {
        TypeMappingOutcome::Exact("TIMESTAMP".to_string())
    } else if norm == "timestamptz"
        || norm.starts_with("timestamptz(")
        || norm == "timestamp with time zone"
    {
        TypeMappingOutcome::WithWarning {
            varta_type: "TIMESTAMP".to_string(),
            warning: "timestamptz normalized to UTC TIMESTAMP".to_string(),
        }
    } else if norm == "date" {
        TypeMappingOutcome::WithWarning {
            varta_type: "TIMESTAMP".to_string(),
            warning: "date normalized to UTC midnight TIMESTAMP".to_string(),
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

/// Maps a MySQL column type specification into a VartaDB [`TypeMappingOutcome`].
///
/// Fails closed with [`TypeMappingOutcome::Unsupported`] for spatial types (`geometry`, `point`,
/// etc.), `enum(...)`, `set(...)`, `bit(...)`, `unsigned` modifiers, and unknown types.
pub fn map_mysql_type_to_varta(mysql_type: &str) -> TypeMappingOutcome {
    let norm = mysql_type.trim().to_ascii_lowercase();
    if norm.contains("unsigned") {
        return TypeMappingOutcome::Unsupported {
            reason: format!(
                "MySQL unsigned type '{mysql_type}' is rejected fail-closed to prevent signed INT64/DECIMAL range mismatch"
            ),
        };
    }

    let base = match norm.find('(') {
        Some(idx) => norm[..idx].trim(),
        None => norm.as_str(),
    };

    if matches!(
        base,
        "geometry"
            | "point"
            | "linestring"
            | "polygon"
            | "multipoint"
            | "multilinestring"
            | "multipolygon"
            | "geometrycollection"
            | "enum"
            | "set"
            | "bit"
            | "year"
    ) {
        return TypeMappingOutcome::Unsupported {
            reason: format!(
                "MySQL type '{mysql_type}' is unsupported and blocked fail-closed in VartaMigrate"
            ),
        };
    }

    if norm == "tinyint(1)" || base == "bool" || base == "boolean" {
        TypeMappingOutcome::Exact("BOOL".to_string())
    } else if base == "bigint" {
        TypeMappingOutcome::Exact("INT64".to_string())
    } else if matches!(
        base,
        "int" | "integer" | "smallint" | "mediumint" | "tinyint"
    ) {
        TypeMappingOutcome::Exact("INT32".to_string())
    } else if base == "double" || norm == "double precision" || base == "real" {
        TypeMappingOutcome::Exact("FLOAT64".to_string())
    } else if base == "float" {
        TypeMappingOutcome::WithWarning {
            varta_type: "FLOAT64".to_string(),
            warning: format!(
                "{mysql_type} widened to IEEE-754 FLOAT64; binary32 rounding precision may differ"
            ),
        }
    } else if base == "decimal" || base == "numeric" || base == "dec" {
        match validate_decimal_precision_scale(&norm) {
            Ok(()) => TypeMappingOutcome::Exact("DECIMAL".to_string()),
            Err(reason) => TypeMappingOutcome::Unsupported { reason },
        }
    } else if matches!(base, "text" | "tinytext" | "mediumtext" | "longtext") {
        TypeMappingOutcome::Exact("STRING".to_string())
    } else if matches!(base, "varchar" | "char")
        || norm.starts_with("character varying")
        || norm.starts_with("character(")
    {
        TypeMappingOutcome::WithWarning {
            varta_type: "STRING".to_string(),
            warning: format!(
                "{mysql_type} mapped to unbounded STRING; enforce length via CHECK if needed"
            ),
        }
    } else if base == "timestamp" {
        TypeMappingOutcome::Exact("TIMESTAMP".to_string())
    } else if base == "datetime" || base == "date" {
        TypeMappingOutcome::WithWarning {
            varta_type: "TIMESTAMP".to_string(),
            warning: format!("MySQL {mysql_type} normalized to UTC TIMESTAMP"),
        }
    } else if matches!(
        base,
        "blob" | "tinyblob" | "mediumblob" | "longblob" | "varbinary" | "binary"
    ) {
        TypeMappingOutcome::Exact("BYTES".to_string())
    } else if base == "json" {
        TypeMappingOutcome::Exact("JSON".to_string())
    } else {
        TypeMappingOutcome::Unsupported {
            reason: format!("MySQL type '{mysql_type}' has no VartaDB equivalent"),
        }
    }
}

/// Dialect-aware type mapper dispatching between PostgreSQL and MySQL source catalogs.
pub fn map_source_type_to_varta(dialect: SourceDialect, raw_type: &str) -> TypeMappingOutcome {
    match dialect {
        SourceDialect::Postgres => map_pg_type_to_varta(raw_type),
        SourceDialect::MySql => map_mysql_type_to_varta(raw_type),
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

impl CompatibilityReport {
    pub fn to_json_pretty(&self) -> Result<String, MigrateError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# VartaMigrate Compatibility Report\n\n");
        out.push_str(&format!("- **Overall status:** `{:?}`\n\n", self.overall));
        out.push_str("| Table | Status | Columns Mapped | Warnings | Blockers |\n");
        out.push_str("| :--- | :---: | :---: | :---: | :---: |\n");
        for t in &self.tables {
            out.push_str(&format!(
                "| `{}` | `{:?}` | {} | {} | {} |\n",
                t.table,
                t.status,
                t.mapped_columns.len(),
                t.warnings.len(),
                t.blockers.len()
            ));
        }
        for t in &self.tables {
            if !t.warnings.is_empty() || !t.blockers.is_empty() {
                out.push_str(&format!("\n## Table `{}`\n", t.table));
                for b in &t.blockers {
                    out.push_str(&format!("- **BLOCKER:** {b}\n"));
                }
                for w in &t.warnings {
                    out.push_str(&format!("- **WARNING:** {w}\n"));
                }
            }
        }
        out
    }
}

/// Strip outer matching parentheses around a CHECK expression (PostgreSQL `pg_get_constraintdef`).
pub fn strip_outer_check_parens(expr: &str) -> String {
    let mut s = expr.trim();
    while s.starts_with('(') && s.ends_with(')') {
        let bytes = s.as_bytes();
        let mut depth = 0i32;
        let mut wraps_all = true;
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'(' {
                depth += 1;
            } else if b == b')' {
                depth -= 1;
                if depth == 0 && i + 1 < bytes.len() {
                    wraps_all = false;
                    break;
                }
            }
        }
        if wraps_all && depth == 0 {
            s = s[1..s.len() - 1].trim();
        } else {
            break;
        }
    }
    s.to_string()
}

fn validate_check_expression_honest(expr: &str) -> Result<(), String> {
    let trimmed = strip_outer_check_parens(expr);
    if trimmed.is_empty() {
        return Err("empty CHECK expression".to_string());
    }
    let upper = trimmed.to_ascii_uppercase();
    for forbidden in ["SELECT ", "EXISTS(", "EXISTS (", "SIMILAR TO", "ILIKE "] {
        if upper.contains(forbidden) {
            return Err(format!(
                "CHECK expression '{trimmed}' uses unsupported construct '{forbidden}'"
            ));
        }
    }
    if trimmed.contains('~') || trimmed.contains("::") {
        return Err(format!(
            "CHECK expression '{trimmed}' uses PostgreSQL operator/cast syntax unsupported in VartaDB SQL S1"
        ));
    }
    if trimmed.contains(';') || trimmed.contains("--") || trimmed.contains("/*") {
        return Err(format!(
            "CHECK expression '{trimmed}' contains unsafe SQL delimiter/comment"
        ));
    }
    Ok(())
}

pub fn assess_compatibility(
    source: &dyn SourceCatalogReader,
) -> Result<CompatibilityReport, MigrateError> {
    let dialect = source.dialect();
    let table_names = source.list_tables()?;
    let known_tables: BTreeSet<String> = table_names.iter().cloned().collect();
    let mut table_cols_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut table_descs = Vec::with_capacity(table_names.len());
    for name in &table_names {
        let tbl = source.describe_table(name)?;
        table_cols_map.insert(
            tbl.name.clone(),
            tbl.columns.iter().map(|c| c.name.clone()).collect(),
        );
        table_descs.push(tbl);
    }

    let mut tables = Vec::with_capacity(table_descs.len());
    let mut overall = CompatibilityStatus::Compatible;

    for tbl in table_descs {
        let meta = source.table_metadata(&tbl.name)?;
        let mut warnings = Vec::new();
        let mut blockers = Vec::new();
        let mut mapped_columns = Vec::new();

        if let Err(e) = validate_safe_ident(&tbl.name) {
            blockers.push(format!("table '{}': {e}", tbl.name));
        }

        if tbl.has_triggers {
            let src_label = match dialect {
                SourceDialect::Postgres => "PG",
                SourceDialect::MySql => "MySQL",
            };
            warnings.push(format!(
                "table '{}' has {src_label} triggers; migrate manually to VartaRules",
                tbl.name
            ));
        }

        for feat in &meta.unsupported_features {
            blockers.push(format!("table '{}': unsupported feature: {feat}", tbl.name));
        }

        let col_set: BTreeSet<&str> = tbl.columns.iter().map(|c| c.name.as_str()).collect();
        for col in &tbl.columns {
            if let Err(e) = validate_safe_ident(&col.name) {
                blockers.push(format!("column '{}': {e}", col.name));
            }
            if meta.generated_expressions.contains_key(&col.name) {
                blockers.push(format!(
                    "column '{}': GENERATED expression column is unsupported in VartaDB RC5 (refusing to drop)",
                    col.name
                ));
            }
            match map_source_type_to_varta(dialect, &col.pg_type) {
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

        for gen_col in meta.generated_expressions.keys() {
            if !col_set.contains(gen_col.as_str()) {
                blockers.push(format!(
                    "generated expression references unknown column '{gen_col}'"
                ));
            }
        }

        for uq in &meta.unique_constraints {
            if uq.columns.is_empty() {
                blockers.push(format!("UNIQUE constraint '{}' has no columns", uq.name));
            }
            for c in &uq.columns {
                if !col_set.contains(c.as_str()) {
                    blockers.push(format!(
                        "UNIQUE constraint '{}' references unknown column '{c}'",
                        uq.name
                    ));
                }
            }
        }

        for fk in &meta.foreign_keys {
            if fk.columns.is_empty() || fk.columns.len() != fk.referenced_columns.len() {
                blockers.push(format!(
                    "FOREIGN KEY '{}' has mismatched column arity",
                    fk.name
                ));
            }
            for c in &fk.columns {
                if !col_set.contains(c.as_str()) {
                    blockers.push(format!(
                        "FOREIGN KEY '{}' references unknown local column '{c}'",
                        fk.name
                    ));
                }
            }
            if !known_tables.contains(&fk.referenced_table) {
                blockers.push(format!(
                    "FOREIGN KEY '{}' references missing table '{}'",
                    fk.name, fk.referenced_table
                ));
            } else if let Some(ref_cols) = table_cols_map.get(&fk.referenced_table) {
                for rc in &fk.referenced_columns {
                    if !ref_cols.contains(rc) {
                        blockers.push(format!(
                            "FOREIGN KEY '{}' references unknown column '{}.{}'",
                            fk.name, fk.referenced_table, rc
                        ));
                    }
                }
            }
            if !fk.on_delete.is_supported_in_varta() {
                blockers.push(format!(
                    "FOREIGN KEY '{}': ON DELETE {} is unsupported in VartaDB RC5 (only NO ACTION/RESTRICT enforced)",
                    fk.name,
                    fk.on_delete.as_str()
                ));
            }
            if !fk.on_update.is_supported_in_varta() {
                blockers.push(format!(
                    "FOREIGN KEY '{}': ON UPDATE {} is unsupported in VartaDB RC5 (only NO ACTION/RESTRICT enforced)",
                    fk.name,
                    fk.on_update.as_str()
                ));
            }
            if fk.deferrable {
                blockers.push(format!(
                    "FOREIGN KEY '{}': DEFERRABLE constraint is unsupported in VartaDB RC5",
                    fk.name
                ));
            }
        }

        for chk in &meta.check_constraints {
            if let Err(reason) = validate_check_expression_honest(&chk.expression) {
                blockers.push(format!("CHECK '{}': {reason}", chk.name));
            }
        }

        for idx in &meta.indexes {
            if let Err(e) = validate_safe_ident(&idx.name) {
                blockers.push(format!("index '{}': {e}", idx.name));
            }
            let method = idx.method.trim().to_ascii_lowercase();
            if method != "btree" {
                blockers.push(format!(
                    "index '{}': access method '{method}' is unsupported in VartaDB RC5 (btree only)",
                    idx.name
                ));
            }
            if idx.is_expression {
                blockers.push(format!(
                    "index '{}': expression index is unsupported in VartaDB RC5",
                    idx.name
                ));
            }
            if idx.where_clause.is_some() {
                blockers.push(format!(
                    "index '{}': partial index (WHERE ...) is unsupported in VartaDB RC5",
                    idx.name
                ));
            }
            if idx.columns.is_empty() {
                blockers.push(format!("index '{}' has no columns", idx.name));
            } else if idx.columns.len() > 1 {
                blockers.push(format!(
                    "index '{}': composite CREATE INDEX ({}) is unsupported in VartaDB SQL S1 (use UNIQUE table constraint for composite uniqueness)",
                    idx.name,
                    idx.columns.join(", ")
                ));
            }
            for c in &idx.columns {
                if !col_set.contains(c.as_str()) {
                    blockers.push(format!(
                        "index '{}' references unknown column '{c}'",
                        idx.name
                    ));
                }
            }
        }

        for id_spec in &meta.identities {
            if !col_set.contains(id_spec.column.as_str()) {
                blockers.push(format!(
                    "identity spec references unknown column '{}'",
                    id_spec.column
                ));
            }
            if id_spec.increment_by == 0 {
                blockers.push(format!(
                    "identity column '{}' has invalid INCREMENT BY 0",
                    id_spec.column
                ));
            }
            if id_spec.always {
                warnings.push(format!(
                    "identity column '{}': GENERATED ALWAYS lowered to GENERATED BY DEFAULT in VartaDB RC5 to permit explicit bulk load (no OVERRIDING SYSTEM VALUE)",
                    id_spec.column
                ));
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

    // Validate standalone sequence definitions too.
    for seq in source.sequences()? {
        if let Err(e) = validate_safe_ident(&seq.name) {
            overall = CompatibilityStatus::Incompatible;
            tables.push(TableCompatibility {
                table: format!("sequence:{}", seq.name),
                status: CompatibilityStatus::Incompatible,
                warnings: Vec::new(),
                blockers: vec![format!("sequence '{}': {e}", seq.name)],
                mapped_columns: Vec::new(),
            });
        } else if seq.increment_by == 0 {
            overall = CompatibilityStatus::Incompatible;
            tables.push(TableCompatibility {
                table: format!("sequence:{}", seq.name),
                status: CompatibilityStatus::Incompatible,
                warnings: Vec::new(),
                blockers: vec![format!(
                    "sequence '{}' has invalid INCREMENT BY 0",
                    seq.name
                )],
                mapped_columns: Vec::new(),
            });
        }
    }

    Ok(CompatibilityReport { overall, tables })
}

/// Computes a deterministic topological table creation/load order based on `FOREIGN KEY` edges.
///
/// Self-referencing foreign keys are permitted; cycles across distinct tables fail closed with
/// [`MigrateError::Incompatible`].
pub fn topological_table_order(
    source: &dyn SourceCatalogReader,
) -> Result<Vec<String>, MigrateError> {
    let tables = source.list_tables()?;
    let known: BTreeSet<&str> = tables.iter().map(String::as_str).collect();
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for t in &tables {
        in_degree.entry(t.clone()).or_insert(0);
    }

    for t in &tables {
        let meta = source.table_metadata(t)?;
        let mut seen_parents = BTreeSet::new();
        for fk in &meta.foreign_keys {
            if fk.referenced_table == *t {
                continue;
            }
            if known.contains(fk.referenced_table.as_str())
                && seen_parents.insert(fk.referenced_table.clone())
            {
                *in_degree.entry(t.clone()).or_insert(0) += 1;
                dependents
                    .entry(fk.referenced_table.clone())
                    .or_default()
                    .push(t.clone());
            }
        }
    }

    let mut ready: BTreeSet<String> = in_degree
        .iter()
        .filter(|(_, &deg)| deg == 0)
        .map(|(name, _)| name.clone())
        .collect();
    let mut order = Vec::with_capacity(tables.len());
    let mut queue = VecDeque::new();
    while let Some(first) = ready.pop_first() {
        queue.push_back(first);
    }

    while let Some(node) = queue.pop_front() {
        order.push(node.clone());
        if let Some(children) = dependents.get(&node) {
            let mut newly_ready = Vec::new();
            for child in children {
                if let Some(deg) = in_degree.get_mut(child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        newly_ready.push(child.clone());
                    }
                }
            }
            newly_ready.sort();
            for c in newly_ready {
                queue.push_back(c);
            }
        }
    }

    if order.len() != tables.len() {
        let remaining: Vec<String> = in_degree
            .into_iter()
            .filter(|(_, deg)| *deg > 0)
            .map(|(name, _)| name)
            .collect();
        return Err(MigrateError::Incompatible(format!(
            "cyclic FOREIGN KEY dependency detected among tables: {}",
            remaining.join(", ")
        )));
    }
    Ok(order)
}

/// Deterministic SHA-256 fingerprint over the entire discovered source schema (dialect, tables,
/// columns, metadata, and sequences). Used to detect schema drift across interrupted resumes.
pub fn schema_fingerprint_sha256(source: &dyn SourceCatalogReader) -> Result<String, MigrateError> {
    let tables = source.list_tables()?;
    let mut table_entries = Vec::with_capacity(tables.len());
    for name in &tables {
        let tbl = source.describe_table(name)?;
        let meta = source.table_metadata(name)?;
        table_entries.push((tbl, meta));
    }
    let sequences = source.sequences()?;
    let payload = serde_json::to_vec(&serde_json::json!({
        "dialect": source.dialect(),
        "tables": table_entries,
        "sequences": sequences,
    }))?;
    Ok(sha256_hex(&payload))
}

/// Planned DDL statements for a single table in VartaDB SQL S1/S2.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedTableDdl {
    pub table: String,
    pub create_table_sql: String,
    pub post_load_index_sqls: Vec<String>,
}

/// Planned DDL statements for standalone or identity sequences.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedSequenceDdl {
    pub sequence_name: String,
    pub table: Option<String>,
    pub column: Option<String>,
    pub start_value: i64,
    pub increment_by: i64,
    pub min_value: Option<i64>,
    pub max_value: Option<i64>,
    pub cycle: bool,
    pub ddl_sql: String,
}

/// Full migration DDL plan (dependency-ordered tables, indexes, and sequences).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationDdlPlan {
    pub table_order: Vec<String>,
    pub tables: Vec<PlannedTableDdl>,
    pub standalone_sequences: Vec<PlannedSequenceDdl>,
}

/// Formats `CREATE SEQUENCE` SQL compatible with VartaDB RC5 `varta-sql`.
pub fn format_create_sequence_sql(
    name: &str,
    start_value: i64,
    increment_by: i64,
    min_value: Option<i64>,
    max_value: Option<i64>,
    cycle: bool,
) -> Result<String, MigrateError> {
    validate_safe_ident(name)?;
    if increment_by == 0 {
        return Err(MigrateError::Sequence(format!(
            "sequence '{name}' has invalid INCREMENT BY 0"
        )));
    }
    let mut parts = vec![
        format!("CREATE SEQUENCE {name}"),
        format!("START WITH {start_value}"),
        format!("INCREMENT BY {increment_by}"),
    ];
    if let Some(min_v) = min_value {
        parts.push(format!("MINVALUE {min_v}"));
    }
    if let Some(max_v) = max_value {
        parts.push(format!("MAXVALUE {max_v}"));
    }
    parts.push(if cycle {
        "CYCLE".to_string()
    } else {
        "NO CYCLE".to_string()
    });
    Ok(format!("{};", parts.join(" ")))
}

/// Dry-run DDL conversion to VartaDB SQL without mutating any target.
pub fn dry_run_convert(source: &dyn SourceCatalogReader) -> Result<Vec<String>, MigrateError> {
    let report = assess_compatibility(source)?;
    if report.overall == CompatibilityStatus::Incompatible {
        return Err(MigrateError::Incompatible(
            "cannot generate DDL for incompatible schema".to_string(),
        ));
    }

    let order = topological_table_order(source)?;
    let report_by_table: BTreeMap<String, TableCompatibility> = report
        .tables
        .into_iter()
        .map(|t| (t.table.clone(), t))
        .collect();

    let mut ddls = Vec::with_capacity(order.len());
    for tbl_name in order {
        let Some(tc) = report_by_table.get(&tbl_name) else {
            continue;
        };
        let tbl = source.describe_table(&tbl_name)?;
        let meta = source.table_metadata(&tbl_name)?;
        let id_cols: BTreeSet<&str> = meta.identities.iter().map(|i| i.column.as_str()).collect();
        let mut col_defs = Vec::new();
        let mut pks = Vec::new();
        for (col_meta, (_, varta_type)) in tbl.columns.iter().zip(tc.mapped_columns.iter()) {
            let null_kw = if col_meta.nullable { "" } else { " NOT NULL" };
            let id_kw = if id_cols.contains(col_meta.name.as_str()) {
                " GENERATED BY DEFAULT AS IDENTITY"
            } else {
                ""
            };
            col_defs.push(format!(
                "  {} {}{}{}",
                col_meta.name, varta_type, id_kw, null_kw
            ));
            if col_meta.is_primary_key {
                pks.push(col_meta.name.clone());
            }
        }
        if !pks.is_empty() {
            col_defs.push(format!("  PRIMARY KEY ({})", pks.join(", ")));
        }
        for uq in &meta.unique_constraints {
            col_defs.push(format!("  UNIQUE ({})", uq.columns.join(", ")));
        }
        for fk in &meta.foreign_keys {
            col_defs.push(format!(
                "  FOREIGN KEY ({}) REFERENCES {} ({})",
                fk.columns.join(", "),
                fk.referenced_table,
                fk.referenced_columns.join(", ")
            ));
        }
        for chk in &meta.check_constraints {
            col_defs.push(format!(
                "  CHECK ({})",
                strip_outer_check_parens(&chk.expression)
            ));
        }
        ddls.push(format!(
            "CREATE TABLE {} (\n{}\n);",
            tbl.name,
            col_defs.join(",\n")
        ));
    }
    Ok(ddls)
}
