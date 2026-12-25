#![forbid(unsafe_code)]
//! VARTA BRIDGE Universal Compatibility Framework PoC (`OD-P3-W7-UCF-001` / `OD-P3-W8-001`).
//!
//! Provides isolated, clean-room proof-of-concept abstractions for:
//! - Dialect selection (`NativeSql`, `Postgres`, `Oracle19c`, `SqlServer`, `Db2Luw`, `MySql`)
//! - Vendor logical type metadata & temporal preservation (`OD-EP03C-01-A1`)
//! - Compatibility Maturity Model (`C0..C6`) & differential test registry
//! - Catalog projection & dialect lowering routed through `ExperimentalEngineAdapter` (`varta-core`)
//!
//! Preserves a single authoritative storage, transaction, security, and consensus engine.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use varta_engine_adapter::{AdapterError, AdapterQueryResult, AdapterSession, Params, SqlDialect};
use varta_types::{Decimal, ErrorCode, Timestamp, Value};

/// Supported SQL compatibility dialects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BridgeDialect {
    NativeSql,
    Postgres,
    Oracle19c,
    SqlServer,
    Db2Luw,
    MySql,
}

/// Compatibility Maturity Level (`UCF-PRD-001` Section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MaturityLevel {
    C0Architecture,
    C1Syntax,
    C2Semantic,
    C3Driver,
    C4Application,
    C5Operational,
    C6Transparent,
}

/// Vendor-specific logical type metadata mapped onto VartaDB physical representations
/// without silent truncation (`OD-EP03C-01-A1`) or binary float approximation of decimals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VendorLogicalType {
    /// Native SQL calendar date (YYYY-MM-DD, no silent time component).
    NativeCalendarDate,
    /// Oracle `DATE` preserving year-month-day-hour-minute-second (`OD-EP03C-01-A1`).
    OracleDateSeconds,
    /// Oracle `NUMBER(p, s)` backed by exact decimal (`varta_types::Decimal`), never `f64`.
    OracleNumber {
        precision: Option<u8>,
        scale: Option<i8>,
    },
    /// Oracle `VARCHAR2(n)` / `NVARCHAR2(n)` with empty-string-as-NULL semantics.
    OracleVarchar2 { max_len: u32, char_semantics: bool },
    /// SQL Server `IDENTITY(seed, increment)`.
    SqlServerIdentity { seed: i64, increment: i64 },
    /// SQL Server `DECIMAL(p, s)`.
    SqlServerDecimal { precision: u8, scale: u8 },
    /// SQL Server `DATETIME2(scale)`.
    SqlServerDatetime2 { scale: u8 },
    /// SQL Server `NVARCHAR(max_len)`.
    SqlServerNvarchar { max_len: Option<u32> },
    /// IBM Db2 LUW `DECFLOAT(16 | 34)` — exact decimal, never binary float.
    Db2Decfloat { precision: u8 },
    /// IBM Db2 LUW `GRAPHIC(n)` / `VARGRAPHIC(n)`.
    Db2Graphic { max_len: u32, variable: bool },
    /// IBM Db2 LUW `GENERATED ALWAYS AS IDENTITY`.
    Db2Identity { start: i64, increment: i64 },
}

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("unsupported dialect feature for {dialect:?}: {reason}")]
    UnsupportedFeature {
        dialect: BridgeDialect,
        reason: String,
    },
    #[error("invalid vendor literal for {logical_type}: {detail}")]
    InvalidLiteral {
        logical_type: &'static str,
        detail: String,
    },
    #[error("engine adapter error: {0}")]
    Adapter(#[from] varta_engine_adapter::AdapterError),
}

/// Normalizes a string input under the dialect's empty-string policy.
///
/// Oracle `VARCHAR2` treats `""` as `NULL`, whereas Native SQL, PostgreSQL,
/// SQL Server, and Db2 LUW preserve `""` as a non-null empty string.
#[must_use]
pub fn normalize_string_for_dialect(dialect: BridgeDialect, s: &str) -> Value {
    if dialect == BridgeDialect::Oracle19c && s.is_empty() {
        Value::Null
    } else {
        Value::String(s.to_string())
    }
}

/// Parses an Oracle `DATE` literal (`YYYY-MM-DD HH:MM:SS` or RFC3339) preserving
/// full second-level precision (`OD-EP03C-01-A1`) into `Value::Timestamp`.
pub fn parse_oracle_date_seconds(literal: &str) -> Result<Value, BridgeError> {
    let trimmed = literal.trim();
    let rfc = if trimmed.len() == 19 && trimmed.as_bytes().get(10) == Some(&b' ') {
        format!("{}T{}Z", &trimmed[..10], &trimmed[11..])
    } else if trimmed.len() == 10 {
        format!("{trimmed}T00:00:00Z")
    } else {
        trimmed.to_string()
    };
    Timestamp::parse_rfc3339(&rfc)
        .map(Value::Timestamp)
        .map_err(|e| BridgeError::InvalidLiteral {
            logical_type: "OracleDateSeconds",
            detail: e.to_string(),
        })
}

/// Validates and parses an IBM Db2 `DECFLOAT(16|34)` or Oracle `NUMBER` literal
/// into exact `Value::Decimal` — never approximating with `f64`.
pub fn parse_exact_vendor_decimal(
    logical_type: &'static str,
    literal: &str,
) -> Result<Value, BridgeError> {
    Decimal::parse(literal.trim())
        .map(Value::Decimal)
        .map_err(|e| BridgeError::InvalidLiteral {
            logical_type,
            detail: e.to_string(),
        })
}

/// Validates Db2 `DECFLOAT(16 | 34)` precision and special-value rules (`OD-P3-W9-001` §15).
///
/// Rejects `NaN` / `Infinity` / `-Infinity` fail-closed in strict relational ledger mode
/// and validates exact decimal precision without binary float approximation.
pub fn validate_db2_decfloat(precision: u8, literal: &str) -> Result<Value, BridgeError> {
    if precision != 16 && precision != 34 {
        return Err(BridgeError::InvalidLiteral {
            logical_type: "Db2Decfloat",
            detail: format!("DECFLOAT precision must be 16 or 34, got {precision}"),
        });
    }
    let trimmed = literal.trim();
    let upper = trimmed.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "NAN" | "SNAN" | "INF" | "+INF" | "-INF" | "INFINITY" | "+INFINITY" | "-INFINITY"
    ) {
        return Err(BridgeError::UnsupportedFeature {
            dialect: BridgeDialect::Db2Luw,
            reason: format!("DECFLOAT special value '{trimmed}' rejected in strict ledger mode"),
        });
    }
    let digit_count = trimmed.chars().filter(|c| c.is_ascii_digit()).count();
    if digit_count > usize::from(precision) {
        return Err(BridgeError::InvalidLiteral {
            logical_type: "Db2Decfloat",
            detail: format!("significant digits ({digit_count}) exceed DECFLOAT({precision})"),
        });
    }
    parse_exact_vendor_decimal("Db2Decfloat", trimmed)
}

/// Monotonic sequence / identity generator for Oracle `SEQUENCE`, SQL Server `IDENTITY`,
/// and Db2 `GENERATED ALWAYS AS IDENTITY` (`OD-P3-W9-001` §13-15).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorSequence {
    pub name: String,
    pub start: i64,
    pub increment: i64,
    pub min_value: Option<i64>,
    pub max_value: Option<i64>,
    pub cycle: bool,
    current: Option<i64>,
}

impl VendorSequence {
    #[must_use]
    pub fn new(name: impl Into<String>, start: i64, increment: i64) -> Self {
        Self {
            name: name.into(),
            start,
            increment,
            min_value: None,
            max_value: None,
            cycle: false,
            current: None,
        }
    }

    /// Creates a bounded sequence supporting optional `MINVALUE`, `MAXVALUE`, and `CYCLE`.
    pub fn with_bounds(
        name: impl Into<String>,
        start: i64,
        increment: i64,
        min_value: Option<i64>,
        max_value: Option<i64>,
        cycle: bool,
    ) -> Result<Self, BridgeError> {
        let name = name.into();
        validate_sequence_bounds(&name, start, increment, min_value, max_value)?;
        Ok(Self {
            name,
            start,
            increment,
            min_value,
            max_value,
            cycle,
            current: None,
        })
    }

    pub fn nextval(&mut self) -> Result<i64, BridgeError> {
        if self.increment == 0 {
            return Err(BridgeError::InvalidLiteral {
                logical_type: "VendorSequence",
                detail: format!("sequence '{}' increment must not be zero", self.name),
            });
        }
        let next = match self.current {
            None => self.start,
            Some(c) => advance_sequence_value(
                &self.name,
                c,
                self.increment,
                self.min_value,
                self.max_value,
                self.cycle,
            )?,
        };
        self.current = Some(next);
        Ok(next)
    }

    pub fn currval(&self) -> Result<i64, BridgeError> {
        self.current.ok_or_else(|| BridgeError::InvalidLiteral {
            logical_type: "VendorSequence",
            detail: format!("sequence '{}' currval called before nextval", self.name),
        })
    }
}

fn validate_sequence_bounds(
    seq_name: &str,
    start: i64,
    increment: i64,
    min_value: Option<i64>,
    max_value: Option<i64>,
) -> Result<(), BridgeError> {
    if increment == 0 {
        return Err(BridgeError::InvalidLiteral {
            logical_type: "VendorSequence",
            detail: format!("sequence '{seq_name}' increment must not be zero"),
        });
    }
    if let (Some(min_v), Some(max_v)) = (min_value, max_value) {
        if min_v > max_v {
            return Err(BridgeError::InvalidLiteral {
                logical_type: "VendorSequence",
                detail: format!("sequence '{seq_name}' min_value ({min_v}) > max_value ({max_v})"),
            });
        }
    }
    if let Some(min_v) = min_value {
        if start < min_v {
            return Err(BridgeError::InvalidLiteral {
                logical_type: "VendorSequence",
                detail: format!("sequence '{seq_name}' start ({start}) < min_value ({min_v})"),
            });
        }
    }
    if let Some(max_v) = max_value {
        if start > max_v {
            return Err(BridgeError::InvalidLiteral {
                logical_type: "VendorSequence",
                detail: format!("sequence '{seq_name}' start ({start}) > max_value ({max_v})"),
            });
        }
    }
    Ok(())
}

fn advance_sequence_value(
    seq_name: &str,
    current: i64,
    increment: i64,
    min_value: Option<i64>,
    max_value: Option<i64>,
    cycle: bool,
) -> Result<i64, BridgeError> {
    let candidate = current.checked_add(increment);
    let out_of_bounds = match candidate {
        None => true,
        Some(v) => {
            (increment > 0 && max_value.is_some_and(|m| v > m))
                || (increment < 0 && min_value.is_some_and(|m| v < m))
        }
    };
    if !out_of_bounds {
        return Ok(candidate.unwrap_or(current));
    }
    if !cycle {
        return Err(BridgeError::InvalidLiteral {
            logical_type: "DurableVendorSequence",
            detail: format!("sequence '{seq_name}' exceeded bounds / overflowed"),
        });
    }
    if increment > 0 {
        Ok(min_value.unwrap_or(1))
    } else {
        Ok(max_value.unwrap_or(i64::MAX))
    }
}

/// Dialect-specific sequence allocation semantics (`OD-P3-W10-001` §18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceDialectPolicy {
    pub dialect: BridgeDialect,
    /// Sequences do NOT roll back when an enclosing transaction aborts (true for Oracle/PG/MSSQL/Db2).
    pub non_transactional_allocation: bool,
    pub requires_currval_session_nextval: bool,
}

impl SequenceDialectPolicy {
    #[must_use]
    pub const fn for_dialect(dialect: BridgeDialect) -> Self {
        let requires_currval_session_nextval =
            !matches!(dialect, BridgeDialect::SqlServer | BridgeDialect::MySql);
        Self {
            dialect,
            non_transactional_allocation: true,
            requires_currval_session_nextval,
        }
    }

    /// Whether the dialect supports `CYCLE` sequence wrap-around.
    #[must_use]
    pub const fn supports_cycle(&self) -> bool {
        !matches!(self.dialect, BridgeDialect::MySql)
    }

    /// Whether `CURRVAL` / `PREVIOUS VALUE` requires a prior `NEXTVAL` in the same session.
    #[must_use]
    pub const fn currval_requires_nextval(&self) -> bool {
        self.requires_currval_session_nextval
    }
}

/// Options for [`allocate_durable_sequence_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceOptions {
    pub min_value: Option<i64>,
    pub max_value: Option<i64>,
    pub cycle: bool,
    pub policy: SequenceDialectPolicy,
}

impl Default for SequenceOptions {
    fn default() -> Self {
        Self {
            min_value: None,
            max_value: None,
            cycle: false,
            policy: SequenceDialectPolicy::for_dialect(BridgeDialect::NativeSql),
        }
    }
}

/// Per-process sequence mutex map (`SEQ_LOCKS`).
///
/// Provides single-process atomicity only; cross-process / distributed sequence
/// allocation is out of scope for M16-A / single-node deployments.
static SEQ_LOCKS: LazyLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

static SESSION_CURRVALS: LazyLock<std::sync::Mutex<HashMap<(usize, String), i64>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn parse_oracle_dual_sequence_query(trimmed: &str) -> Option<(String, bool, String)> {
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() < 4 || !tokens[0].eq_ignore_ascii_case("SELECT") {
        return None;
    }
    let from_idx = tokens.iter().position(|t| t.eq_ignore_ascii_case("FROM"))?;
    if from_idx + 2 != tokens.len() || !tokens[from_idx + 1].eq_ignore_ascii_case("DUAL") {
        return None;
    }
    let expr = tokens[1];
    let (seq_name, prop) = expr.split_once('.')?;
    if seq_name.is_empty() {
        return None;
    }
    let is_nextval = if prop.eq_ignore_ascii_case("NEXTVAL") {
        true
    } else if prop.eq_ignore_ascii_case("CURRVAL") {
        false
    } else {
        return None;
    };
    let col_name = match from_idx {
        2 => expr.to_string(),
        3 => tokens[2].to_string(),
        4 if tokens[2].eq_ignore_ascii_case("AS") => tokens[3].to_string(),
        _ => return None,
    };
    Some((seq_name.to_string(), is_nextval, col_name))
}

fn sequence_mutex(seq_name: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut guard = SEQ_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .entry(seq_name.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Durable sequence helper backed by `varta_sequences` in `varta-core` (`OD-P3-W10-001` §18).
///
/// Survives encrypted reopen, serializes concurrent callers per sequence, enforces
/// `varta-core` authorization, and maintains non-transactional monotonic allocation
/// even when an enclosing transaction rolls back.
///
/// Note: uses a per-process mutex (`SEQ_LOCKS`), so atomicity is single-process
/// only; cross-process / distributed sequence allocation is out of scope for
/// M16-A / single-node deployments.
pub async fn allocate_durable_sequence(
    session: &mut AdapterSession,
    seq_name: &str,
    start: i64,
    increment: i64,
) -> Result<i64, BridgeError> {
    allocate_durable_sequence_with_options(
        session,
        seq_name,
        start,
        increment,
        SequenceOptions::default(),
    )
    .await
}

/// Durable sequence helper with explicit bounds, `CYCLE` behavior, and [`SequenceDialectPolicy`].
///
/// Uses a per-process mutex (`SEQ_LOCKS`) for single-process atomicity only;
/// cross-process / distributed sequence allocation is out of scope for M16-A /
/// single-node deployments.
pub async fn allocate_durable_sequence_with_options(
    session: &mut AdapterSession,
    seq_name: &str,
    start: i64,
    increment: i64,
    options: SequenceOptions,
) -> Result<i64, BridgeError> {
    validate_sequence_bounds(
        seq_name,
        start,
        increment,
        options.min_value,
        options.max_value,
    )?;
    if options.cycle && !options.policy.supports_cycle() {
        return Err(BridgeError::UnsupportedFeature {
            dialect: options.policy.dialect,
            reason: "sequence CYCLE is not supported for this dialect".to_string(),
        });
    }

    let seq_lock = sequence_mutex(seq_name);
    let _seq_guard = seq_lock.lock().await;

    let mut p = Params::new();
    p.insert("1".to_string(), Value::String(seq_name.to_string()));
    let res = match session
        .execute_sql_non_transactional(
            "SELECT cur_val, inc_by FROM varta_sequences WHERE _id = $1;",
            p.clone(),
        )
        .await
    {
        Ok(r) => r,
        Err(AdapterError::Engine {
            code: ErrorCode::NotFound | ErrorCode::InvalidQuery,
            ..
        }) => {
            match session
                .execute_sql_non_transactional(
                    "CREATE TABLE varta_sequences (_id TEXT PRIMARY KEY, cur_val BIGINT NOT NULL, inc_by BIGINT NOT NULL);",
                    Params::new(),
                )
                .await
            {
                Ok(_) => {}
                Err(AdapterError::Engine {
                    code: ErrorCode::AlreadyExists,
                    ..
                }) => {}
                Err(err) => return Err(err.into()),
            }
            session
                .execute_sql_non_transactional(
                    "SELECT cur_val, inc_by FROM varta_sequences WHERE _id = $1;",
                    p,
                )
                .await?
        }
        Err(err) => return Err(err.into()),
    };

    let next = match res {
        AdapterQueryResult::Rows { rows, .. } if !rows.is_empty() => {
            let cur = match rows[0].get("cur_val") {
                Some(Value::Int(v)) => *v,
                _ => start,
            };
            let inc = match rows[0].get("inc_by") {
                Some(Value::Int(v)) => *v,
                _ => increment,
            };
            let next_val = advance_sequence_value(
                seq_name,
                cur,
                inc,
                options.min_value,
                options.max_value,
                options.cycle,
            )?;
            let mut up = Params::new();
            up.insert("1".to_string(), Value::Int(next_val));
            up.insert("2".to_string(), Value::String(seq_name.to_string()));
            session
                .execute_sql_non_transactional(
                    "UPDATE varta_sequences SET cur_val = $1 WHERE _id = $2;",
                    up,
                )
                .await?;
            next_val
        }
        _ => {
            let mut ins = Params::new();
            ins.insert("1".to_string(), Value::String(seq_name.to_string()));
            ins.insert("2".to_string(), Value::Int(start));
            ins.insert("3".to_string(), Value::Int(increment));
            session
                .execute_sql_non_transactional(
                    "INSERT INTO varta_sequences (_id, cur_val, inc_by) VALUES ($1, $2, $3);",
                    ins,
                )
                .await?;
            start
        }
    };
    Ok(next)
}

/// Distinguishes native execution, specification-derived, and live vendor differential evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QualificationKind {
    NativeExecution,
    SpecificationDerived,
    VendorDifferential,
}

/// Compatibility registry entry classifying verified maturity (`C0..C6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityRegistryEntry {
    pub dialect: BridgeDialect,
    pub feature_id: &'static str,
    pub reference_version: &'static str,
    pub maturity: MaturityLevel,
    pub qualification_kind: QualificationKind,
    pub status: &'static str,
}

/// Returns the Wave 9 compatibility registry without inflating maturity levels.
#[must_use]
pub fn wave8_compatibility_registry() -> Vec<CompatibilityRegistryEntry> {
    vec![
        CompatibilityRegistryEntry {
            dialect: BridgeDialect::Oracle19c,
            feature_id: "ORA-DUAL-01",
            reference_version: "Oracle Database 19c",
            maturity: MaturityLevel::C2Semantic,
            qualification_kind: QualificationKind::SpecificationDerived,
            status: "POC_VERIFIED",
        },
        CompatibilityRegistryEntry {
            dialect: BridgeDialect::Oracle19c,
            feature_id: "ORA-TYPE-NUMBER-DATE-VARCHAR2",
            reference_version: "Oracle Database 19c",
            maturity: MaturityLevel::C2Semantic,
            qualification_kind: QualificationKind::NativeExecution,
            status: "POC_VERIFIED",
        },
        CompatibilityRegistryEntry {
            dialect: BridgeDialect::SqlServer,
            feature_id: "MSSQL-TOP-ISNULL-TYPES",
            reference_version: "SQL Server 2022",
            maturity: MaturityLevel::C2Semantic,
            qualification_kind: QualificationKind::NativeExecution,
            status: "POC_VERIFIED",
        },
        CompatibilityRegistryEntry {
            dialect: BridgeDialect::Db2Luw,
            feature_id: "DB2-LUW-SYSDUMMY1-DECFLOAT",
            reference_version: "IBM Db2 LUW 11.5",
            maturity: MaturityLevel::C2Semantic,
            qualification_kind: QualificationKind::NativeExecution,
            status: "POC_VERIFIED",
        },
    ]
}

const fn to_sql_dialect(dialect: BridgeDialect) -> SqlDialect {
    match dialect {
        BridgeDialect::NativeSql => SqlDialect::Native,
        BridgeDialect::Postgres => SqlDialect::Postgres,
        BridgeDialect::Oracle19c => SqlDialect::Oracle19c,
        BridgeDialect::SqlServer => SqlDialect::SqlServer,
        BridgeDialect::Db2Luw => SqlDialect::Db2Luw,
        BridgeDialect::MySql => SqlDialect::MySql,
    }
}

/// Evaluates a scoped PoC dialect query over [`AdapterSession`], returning native
/// engine results for `DUAL`, `SYSIBM.SYSDUMMY1`, `TOP N`, `ROWNUM <= N`, `sys.*`,
/// `USER_TABLES`, and `SYSCAT.*` while routing all data queries through `varta-core`.
pub async fn execute_bridge_poc_query(
    session: &mut AdapterSession,
    dialect: BridgeDialect,
    sql: &str,
) -> Result<AdapterQueryResult, BridgeError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let upper = trimmed.to_ascii_uppercase();

    // Virtual single-row dummy tables (Oracle DUAL / Db2 SYSIBM.SYSDUMMY1)
    if dialect == BridgeDialect::Oracle19c {
        if let Some((seq_name, is_nextval, col_name)) = parse_oracle_dual_sequence_query(trimmed) {
            let session_key = (
                std::ptr::from_ref(session) as usize,
                seq_name.to_ascii_uppercase(),
            );
            let val = if is_nextval {
                let next_val = allocate_durable_sequence_with_options(
                    session,
                    &seq_name,
                    1,
                    1,
                    SequenceOptions {
                        policy: SequenceDialectPolicy::for_dialect(dialect),
                        ..Default::default()
                    },
                )
                .await?;
                if let Ok(mut guard) = SESSION_CURRVALS.lock() {
                    guard.insert(session_key, next_val);
                }
                next_val
            } else {
                let cur = SESSION_CURRVALS
                    .lock()
                    .ok()
                    .and_then(|guard| guard.get(&session_key).copied());
                match cur {
                    Some(v) => v,
                    None => {
                        return Err(BridgeError::InvalidLiteral {
                            logical_type: "VendorSequence",
                            detail: format!(
                                "sequence '{seq_name}' CURRVAL called before NEXTVAL in session"
                            ),
                        });
                    }
                }
            };
            return Ok(AdapterQueryResult::Rows {
                columns: vec![varta_engine_adapter::ColumnMeta {
                    name: col_name.clone(),
                    data_type: varta_engine_adapter::AdapterType::Int64,
                    nullable: false,
                }],
                rows: vec![[(col_name, Value::Int(val))].into_iter().collect()],
                total_rows: 1,
            });
        }
    }
    if dialect == BridgeDialect::Oracle19c && upper == "SELECT 1 FROM DUAL" {
        return Ok(AdapterQueryResult::Rows {
            columns: vec![varta_engine_adapter::ColumnMeta {
                name: "1".to_string(),
                data_type: varta_engine_adapter::AdapterType::Int64,
                nullable: false,
            }],
            rows: vec![[("1".to_string(), Value::Int(1))].into_iter().collect()],
            total_rows: 1,
        });
    }
    if dialect == BridgeDialect::Db2Luw && upper == "SELECT 1 FROM SYSIBM.SYSDUMMY1" {
        return Ok(AdapterQueryResult::Rows {
            columns: vec![varta_engine_adapter::ColumnMeta {
                name: "1".to_string(),
                data_type: varta_engine_adapter::AdapterType::Int64,
                nullable: false,
            }],
            rows: vec![[("1".to_string(), Value::Int(1))].into_iter().collect()],
            total_rows: 1,
        });
    }

    // Db2 LUW SYSCAT projections backed by real information_schema
    if dialect == BridgeDialect::Db2Luw && upper.contains("FROM SYSCAT.TABLES") {
        return Ok(session
            .execute_sql(
                "SELECT table_schema AS tabschema, table_name AS tabname FROM information_schema.tables;",
                Params::new(),
            )
            .await?);
    }
    if dialect == BridgeDialect::Db2Luw && upper.contains("FROM SYSCAT.COLUMNS") {
        return Ok(session
            .execute_sql(
                "SELECT table_schema AS tabschema, table_name AS tabname, column_name AS colname, data_type AS typename FROM information_schema.columns;",
                Params::new(),
            )
            .await?);
    }
    if dialect == BridgeDialect::Db2Luw && upper.contains("FROM SYSCAT.SCHEMATA") {
        return Ok(session
            .execute_sql(
                "SELECT schema_name AS schemaname FROM information_schema.schemata;",
                Params::new(),
            )
            .await?);
    }
    if dialect == BridgeDialect::Db2Luw && upper.contains("FROM SYSCAT.TABCONST") {
        return Ok(session
            .execute_sql(
                "SELECT constraint_schema AS tabschema, table_name AS tabname, constraint_name AS constname, constraint_type AS type FROM information_schema.table_constraints;",
                Params::new(),
            )
            .await?);
    }

    // Oracle USER_TABLES / USER_TAB_COLUMNS projections backed by real information_schema
    if dialect == BridgeDialect::Oracle19c && upper.contains("FROM USER_TABLES") {
        return Ok(session
            .execute_sql(
                "SELECT table_name FROM information_schema.tables;",
                Params::new(),
            )
            .await?);
    }
    if dialect == BridgeDialect::Oracle19c && upper.contains("FROM USER_TAB_COLUMNS") {
        return Ok(session
            .execute_sql(
                "SELECT table_name, column_name, data_type FROM information_schema.columns;",
                Params::new(),
            )
            .await?);
    }

    // SQL Server sys.* catalog projections backed by real information_schema
    if dialect == BridgeDialect::SqlServer && upper.contains("FROM SYS.TABLES") {
        return Ok(session
            .execute_sql(
                "SELECT table_name AS name, table_schema AS schema_name FROM information_schema.tables;",
                Params::new(),
            )
            .await?);
    }
    if dialect == BridgeDialect::SqlServer && upper.contains("FROM SYS.COLUMNS") {
        return Ok(session
            .execute_sql(
                "SELECT table_name, column_name AS name, data_type FROM information_schema.columns;",
                Params::new(),
            )
            .await?);
    }
    if dialect == BridgeDialect::SqlServer && upper.contains("FROM SYS.SCHEMAS") {
        return Ok(session
            .execute_sql(
                "SELECT schema_name AS name FROM information_schema.schemata;",
                Params::new(),
            )
            .await?);
    }

    // All data queries (including Oracle `ROWNUM <= N`, SQL Server `SELECT TOP N`, and Db2
    // `FETCH FIRST N ROWS ONLY`) route natively through
    // `varta-sql -> varta-ir -> varta-query -> varta-txn -> varta-storage`
    // with zero SQL string rewriting (`OD-P3-W8B-001` Section 10).
    Ok(session
        .execute_sql_with_dialect(sql, Params::new(), to_sql_dialect(dialect))
        .await?)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use varta_engine_adapter::{
        Credentials, EncryptionKey, ExperimentalEngineAdapter, SecretString,
    };

    #[test]
    fn oracle_empty_string_is_null_while_native_preserves_empty() {
        assert_eq!(
            normalize_string_for_dialect(BridgeDialect::Oracle19c, ""),
            Value::Null
        );
        assert_eq!(
            normalize_string_for_dialect(BridgeDialect::NativeSql, ""),
            Value::String(String::new())
        );
        assert_eq!(
            normalize_string_for_dialect(BridgeDialect::SqlServer, ""),
            Value::String(String::new())
        );
        assert_eq!(
            normalize_string_for_dialect(BridgeDialect::Db2Luw, ""),
            Value::String(String::new())
        );
    }

    #[test]
    fn oracle_date_preserves_seconds_and_db2_decfloat_preserves_exact_decimal() {
        let ora_dt = parse_oracle_date_seconds("2026-12-18 15:45:33").unwrap();
        let expected = Value::Timestamp(Timestamp::parse_rfc3339("2026-12-18T15:45:33Z").unwrap());
        assert_eq!(ora_dt, expected);

        let dec = validate_db2_decfloat(34, "98765432109876543.123456").unwrap();
        assert_eq!(
            dec,
            Value::Decimal(Decimal::parse("98765432109876543.123456").unwrap())
        );
        assert!(validate_db2_decfloat(34, "NaN").is_err());
        assert!(validate_db2_decfloat(34, "Infinity").is_err());
        assert!(validate_db2_decfloat(16, "12345678901234567").is_err());
    }

    #[test]
    fn vendor_sequence_and_identity_are_monotonic_and_fail_before_nextval() {
        let mut seq = VendorSequence::new("ORD_SEQ", 100, 5);
        assert!(seq.currval().is_err());
        assert_eq!(seq.nextval().unwrap(), 100);
        assert_eq!(seq.currval().unwrap(), 100);
        assert_eq!(seq.nextval().unwrap(), 105);
        let pol = SequenceDialectPolicy::for_dialect(BridgeDialect::Oracle19c);
        assert!(pol.non_transactional_allocation);
    }

    #[tokio::test]
    async fn durable_sequence_survives_encrypted_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("admin-pass-123".to_string()),
        };
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            dir.path().to_path_buf(),
            EncryptionKey::from_bytes([0x99u8; 32]),
        )
        .await
        .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter
            .open_session(creds.clone(), None, None)
            .await
            .unwrap();
        assert_eq!(
            allocate_durable_sequence(&mut sess, "ORA_ORD_SEQ", 1000, 10)
                .await
                .unwrap(),
            1000
        );
        assert_eq!(
            allocate_durable_sequence(&mut sess, "ORA_ORD_SEQ", 1000, 10)
                .await
                .unwrap(),
            1010
        );
        drop(sess);
        drop(adapter);

        let adapter2 = ExperimentalEngineAdapter::open_on_disk(
            dir.path().to_path_buf(),
            EncryptionKey::from_bytes([0x99u8; 32]),
        )
        .await
        .unwrap();
        adapter2
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess2 = adapter2.open_session(creds, None, None).await.unwrap();
        assert_eq!(
            allocate_durable_sequence(&mut sess2, "ORA_ORD_SEQ", 1000, 10)
                .await
                .unwrap(),
            1020
        );
    }

    /// Simulates a crash-before-ack during durable sequence allocation:
    /// an in-flight `allocate_durable_sequence` call is aborted before the caller
    /// receives an acknowledgment and the encrypted engine is abruptly dropped.
    ///
    /// Note: `allocate_durable_sequence` uses a per-process mutex (`SEQ_LOCKS`) for
    /// single-process atomicity only; cross-process / distributed sequence allocation
    /// is out of scope for M16-A / single-node deployments.
    #[tokio::test]
    async fn durable_sequence_crash_before_ack_is_monotonic_gap_or_commit_on_encrypted_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let key = EncryptionKey::from_bytes([0x9au8; 32]);
        let creds = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("admin-pass-123".to_string()),
        };

        let adapter =
            ExperimentalEngineAdapter::open_on_disk(dir.path().to_path_buf(), key.clone())
                .await
                .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter
            .open_session(creds.clone(), None, None)
            .await
            .unwrap();

        let s1 = allocate_durable_sequence(&mut sess, "CRASH_BEFORE_ACK_SEQ", 100, 1)
            .await
            .unwrap();
        let s2 = allocate_durable_sequence(&mut sess, "CRASH_BEFORE_ACK_SEQ", 100, 1)
            .await
            .unwrap();
        assert_eq!((s1, s2), (100, 101));

        // Simulate crash-before-ack: spawn allocation and abort the task before ack.
        let handle = tokio::spawn(async move {
            allocate_durable_sequence(&mut sess, "CRASH_BEFORE_ACK_SEQ", 100, 1).await
        });
        tokio::task::yield_now().await;
        handle.abort();
        let _ = handle.await;

        // Deterministically wait for any aborted in-flight blocking worker to release
        // its `Arc<EngineInner>` (and directory lock) before dropping the adapter and
        // immediately reopening from encrypted storage (zero sleep).
        adapter.shutdown_and_wait().await;
        drop(adapter);

        let adapter2 =
            ExperimentalEngineAdapter::open_on_disk(dir.path().to_path_buf(), key.clone())
                .await
                .unwrap();
        adapter2
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess2 = adapter2.open_session(creds, None, None).await.unwrap();

        let after_crash = allocate_durable_sequence(&mut sess2, "CRASH_BEFORE_ACK_SEQ", 100, 1)
            .await
            .unwrap();
        // Gap-or-commit safety: either the aborted call did not commit (102) or
        // committed before the caller received the ack (103); never duplicates <= 101.
        assert!(
            after_crash == 102 || after_crash == 103,
            "expected monotonic gap-or-commit value 102 or 103, got {after_crash}"
        );
        let next_after = allocate_durable_sequence(&mut sess2, "CRASH_BEFORE_ACK_SEQ", 100, 1)
            .await
            .unwrap();
        assert_eq!(next_after, after_crash + 1);
    }

    /// Simulates a crash-after-ack across multiple abrupt encrypted reopens:
    /// once `allocate_durable_sequence` returns an acked value, subsequent
    /// allocations after encrypted recovery must remain strictly monotonic and
    /// never return a previously committed/acked sequence value.
    ///
    /// Note: `allocate_durable_sequence` uses a per-process mutex (`SEQ_LOCKS`) for
    /// single-process atomicity only; cross-process / distributed sequence allocation
    /// is out of scope for M16-A / single-node deployments.
    #[tokio::test]
    async fn durable_sequence_crash_after_ack_never_duplicates_on_encrypted_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let key = EncryptionKey::from_bytes([0x9bu8; 32]);
        let creds = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("admin-pass-123".to_string()),
        };

        let adapter1 =
            ExperimentalEngineAdapter::open_on_disk(dir.path().to_path_buf(), key.clone())
                .await
                .unwrap();
        adapter1
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess1 = adapter1
            .open_session(creds.clone(), None, None)
            .await
            .unwrap();
        let v1 = allocate_durable_sequence(&mut sess1, "CRASH_AFTER_ACK_SEQ", 1000, 10)
            .await
            .unwrap();
        let v2 = allocate_durable_sequence(&mut sess1, "CRASH_AFTER_ACK_SEQ", 1000, 10)
            .await
            .unwrap();
        assert_eq!((v1, v2), (1000, 1010));
        // Crash immediately after ack (deterministic shutdown completion; zero arbitrary sleep).
        drop(sess1);
        adapter1.shutdown_and_wait().await;
        drop(adapter1);

        let adapter2 =
            ExperimentalEngineAdapter::open_on_disk(dir.path().to_path_buf(), key.clone())
                .await
                .unwrap();
        adapter2
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess2 = adapter2
            .open_session(creds.clone(), None, None)
            .await
            .unwrap();
        let v3 = allocate_durable_sequence(&mut sess2, "CRASH_AFTER_ACK_SEQ", 1000, 10)
            .await
            .unwrap();
        assert_eq!(v3, 1020);
        // Second crash immediately after ack (deterministic shutdown completion; zero arbitrary sleep).
        drop(sess2);
        adapter2.shutdown_and_wait().await;
        drop(adapter2);

        let adapter3 = ExperimentalEngineAdapter::open_on_disk(dir.path().to_path_buf(), key)
            .await
            .unwrap();
        adapter3
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess3 = adapter3.open_session(creds, None, None).await.unwrap();
        let v4 = allocate_durable_sequence(&mut sess3, "CRASH_AFTER_ACK_SEQ", 1000, 10)
            .await
            .unwrap();
        assert_eq!(v4, 1030);
    }

    #[tokio::test]
    async fn bridge_poc_executes_oracle_mssql_and_db2_queries_against_varta_core() {
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("admin-pass-123".to_string()),
        };
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            dir.path().to_path_buf(),
            EncryptionKey::from_bytes([0x88u8; 32]),
        )
        .await
        .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter.open_session(creds, None, None).await.unwrap();

        sess.execute_sql(
            "CREATE TABLE ledger (_id TEXT PRIMARY KEY, amount NUMERIC NOT NULL);",
            Params::new(),
        )
        .await
        .unwrap();
        sess.execute_sql(
            "INSERT INTO ledger (_id, amount) VALUES ('1', DECIMAL '100.00');",
            Params::new(),
        )
        .await
        .unwrap();
        sess.execute_sql(
            "INSERT INTO ledger (_id, amount) VALUES ('2', DECIMAL '200.00');",
            Params::new(),
        )
        .await
        .unwrap();

        let dual =
            execute_bridge_poc_query(&mut sess, BridgeDialect::Oracle19c, "SELECT 1 FROM DUAL;")
                .await
                .unwrap();
        assert!(matches!(
            dual,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));

        let ora_cat = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "SELECT table_name FROM USER_TABLES;",
        )
        .await
        .unwrap();
        assert!(matches!(
            ora_cat,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));

        let mssql_top = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "SELECT TOP 1 _id, amount FROM ledger;",
        )
        .await
        .unwrap();
        assert!(matches!(
            mssql_top,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));

        let db2_dummy = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT 1 FROM SYSIBM.SYSDUMMY1;",
        )
        .await
        .unwrap();
        assert!(matches!(
            db2_dummy,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));

        let db2_fetch = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT _id, amount FROM ledger FETCH FIRST 1 ROWS ONLY;",
        )
        .await
        .unwrap();
        assert!(matches!(
            db2_fetch,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));

        let db2_cat = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT tabschema, tabname FROM SYSCAT.TABLES;",
        )
        .await
        .unwrap();
        assert!(matches!(
            db2_cat,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));

        // Encrypted disk reopen persistence check for exact decimal + OracleDateSeconds
        sess.execute_sql(
            "CREATE TABLE vendor_types (_id TEXT PRIMARY KEY, ora_dt TIMESTAMP NOT NULL, dec_val NUMERIC NOT NULL);",
            Params::new(),
        )
        .await
        .unwrap();
        let ora_val = parse_oracle_date_seconds("2026-12-18 15:45:33").unwrap();
        let dec_val = parse_exact_vendor_decimal("Db2Decfloat", "1234567890.123456").unwrap();
        let mut p = Params::new();
        p.insert("1".to_string(), ora_val.clone());
        p.insert("2".to_string(), dec_val.clone());
        sess.execute_sql(
            "INSERT INTO vendor_types (_id, ora_dt, dec_val) VALUES ('v1', $1, $2);",
            p,
        )
        .await
        .unwrap();

        drop(sess);
        drop(adapter);

        let adapter2 = ExperimentalEngineAdapter::open_on_disk(
            dir.path().to_path_buf(),
            EncryptionKey::from_bytes([0x88u8; 32]),
        )
        .await
        .unwrap();
        let creds2 = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("admin-pass-123".to_string()),
        };
        adapter2
            .bootstrap_owner(&creds2.username, &creds2.password)
            .unwrap();
        let mut sess2 = adapter2.open_session(creds2, None, None).await.unwrap();
        let reopened = sess2
            .execute_sql(
                "SELECT ora_dt, dec_val FROM vendor_types WHERE _id = 'v1';",
                Params::new(),
            )
            .await
            .unwrap();
        match reopened {
            AdapterQueryResult::Rows { rows, .. } => {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].get("ora_dt"), Some(&ora_val));
                assert_eq!(rows[0].get("dec_val"), Some(&dec_val));
            }
            other => panic!("expected rows, got {other:?}"),
        }
    }

    #[test]
    fn sequence_dialect_policy_captures_dialect_specific_behavior() {
        for dialect in [
            BridgeDialect::Oracle19c,
            BridgeDialect::Postgres,
            BridgeDialect::Db2Luw,
            BridgeDialect::NativeSql,
        ] {
            let pol = SequenceDialectPolicy::for_dialect(dialect);
            assert!(pol.non_transactional_allocation);
            assert!(pol.currval_requires_nextval());
            assert!(pol.supports_cycle());
        }

        let mssql = SequenceDialectPolicy::for_dialect(BridgeDialect::SqlServer);
        assert!(mssql.non_transactional_allocation);
        assert!(!mssql.currval_requires_nextval());
        assert!(mssql.supports_cycle());

        let mysql = SequenceDialectPolicy::for_dialect(BridgeDialect::MySql);
        assert!(mysql.non_transactional_allocation);
        assert!(!mysql.currval_requires_nextval());
        assert!(!mysql.supports_cycle());
    }

    #[tokio::test]
    async fn durable_sequence_concurrent_allocation_produces_unique_monotonic_values() {
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("admin-pass-123".to_string()),
        };
        let adapter = std::sync::Arc::new(
            ExperimentalEngineAdapter::open_on_disk(
                dir.path().to_path_buf(),
                EncryptionKey::from_bytes([0x51u8; 32]),
            )
            .await
            .unwrap(),
        );
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();

        let mut handles = Vec::new();
        for _ in 0..8 {
            let ad = std::sync::Arc::clone(&adapter);
            let cr = creds.clone();
            handles.push(tokio::spawn(async move {
                let mut sess = ad.open_session(cr, None, None).await.unwrap();
                let mut vals = Vec::new();
                for _ in 0..5 {
                    vals.push(
                        allocate_durable_sequence(&mut sess, "CONC_SEQ", 100, 1)
                            .await
                            .unwrap(),
                    );
                }
                vals
            }));
        }

        let mut all_vals = Vec::new();
        for h in handles {
            all_vals.extend(h.await.unwrap());
        }
        all_vals.sort_unstable();
        let expected: Vec<i64> = (100..140).collect();
        assert_eq!(all_vals, expected);
    }

    #[tokio::test]
    async fn durable_sequence_non_transactional_survives_enclosing_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("admin-pass-123".to_string()),
        };
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            dir.path().to_path_buf(),
            EncryptionKey::from_bytes([0x52u8; 32]),
        )
        .await
        .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter.open_session(creds, None, None).await.unwrap();
        sess.execute_sql(
            "CREATE TABLE seq_orders (_id TEXT PRIMARY KEY, seq_no BIGINT NOT NULL);",
            Params::new(),
        )
        .await
        .unwrap();
        // Ensure sequence table exists prior to opening the managed transaction (DDL requires quiescent txns).
        let s0 = allocate_durable_sequence(&mut sess, "NON_TX_SEQ", 1, 1)
            .await
            .unwrap();
        assert_eq!(s0, 1);

        sess.begin(None).unwrap();
        let s1 = allocate_durable_sequence(&mut sess, "NON_TX_SEQ", 1, 1)
            .await
            .unwrap();
        let s2 = allocate_durable_sequence(&mut sess, "NON_TX_SEQ", 1, 1)
            .await
            .unwrap();
        assert_eq!((s1, s2), (2, 3));
        let mut p = Params::new();
        p.insert("1".to_string(), Value::Int(s2));
        sess.execute_sql("INSERT INTO seq_orders (_id, seq_no) VALUES ('o1', $1);", p)
            .await
            .unwrap();
        sess.rollback().unwrap();

        // Data insert rolled back, but sequence did NOT roll back
        let rows = sess
            .execute_sql("SELECT _id FROM seq_orders;", Params::new())
            .await
            .unwrap();
        assert!(matches!(
            rows,
            AdapterQueryResult::Rows { total_rows: 0, .. }
        ));

        let s3 = allocate_durable_sequence(&mut sess, "NON_TX_SEQ", 1, 1)
            .await
            .unwrap();
        assert_eq!(s3, 4);
    }

    #[tokio::test]
    async fn durable_sequence_overflow_and_cycle_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("admin-pass-123".to_string()),
        };
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            dir.path().to_path_buf(),
            EncryptionKey::from_bytes([0x53u8; 32]),
        )
        .await
        .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter.open_session(creds, None, None).await.unwrap();

        // Bounded NOCYCLE sequence overflows cleanly without mutating state
        let nocycle = SequenceOptions {
            min_value: Some(1),
            max_value: Some(3),
            cycle: false,
            policy: SequenceDialectPolicy::for_dialect(BridgeDialect::Oracle19c),
        };
        assert_eq!(
            allocate_durable_sequence_with_options(&mut sess, "BOUND_SEQ", 1, 1, nocycle)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            allocate_durable_sequence_with_options(&mut sess, "BOUND_SEQ", 1, 1, nocycle)
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            allocate_durable_sequence_with_options(&mut sess, "BOUND_SEQ", 1, 1, nocycle)
                .await
                .unwrap(),
            3
        );
        assert!(
            allocate_durable_sequence_with_options(&mut sess, "BOUND_SEQ", 1, 1, nocycle)
                .await
                .is_err()
        );

        // Bounded CYCLE sequence wraps back to min_value
        let cycle_opts = SequenceOptions {
            min_value: Some(10),
            max_value: Some(12),
            cycle: true,
            policy: SequenceDialectPolicy::for_dialect(BridgeDialect::Db2Luw),
        };
        assert_eq!(
            allocate_durable_sequence_with_options(&mut sess, "CYC_SEQ", 10, 1, cycle_opts)
                .await
                .unwrap(),
            10
        );
        assert_eq!(
            allocate_durable_sequence_with_options(&mut sess, "CYC_SEQ", 10, 1, cycle_opts)
                .await
                .unwrap(),
            11
        );
        assert_eq!(
            allocate_durable_sequence_with_options(&mut sess, "CYC_SEQ", 10, 1, cycle_opts)
                .await
                .unwrap(),
            12
        );
        assert_eq!(
            allocate_durable_sequence_with_options(&mut sess, "CYC_SEQ", 10, 1, cycle_opts)
                .await
                .unwrap(),
            10
        );

        // MySQL dialect rejects CYCLE
        let mysql_cycle = SequenceOptions {
            min_value: Some(1),
            max_value: Some(5),
            cycle: true,
            policy: SequenceDialectPolicy::for_dialect(BridgeDialect::MySql),
        };
        assert!(
            allocate_durable_sequence_with_options(&mut sess, "MYSQL_SEQ", 1, 1, mysql_cycle)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn durable_sequence_enforces_authorization_and_rejects_unauthorized_user() {
        use std::collections::{BTreeMap, BTreeSet};
        use varta_engine_adapter::Permission;

        let dir = tempfile::tempdir().unwrap();
        let admin_creds = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("admin-pass-123".to_string()),
        };
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            dir.path().to_path_buf(),
            EncryptionKey::from_bytes([0x54u8; 32]),
        )
        .await
        .unwrap();
        adapter
            .bootstrap_owner(&admin_creds.username, &admin_creds.password)
            .unwrap();
        let mut admin_sess = adapter.open_session(admin_creds, None, None).await.unwrap();

        // Ensure varta_sequences table exists and has an initial sequence
        assert_eq!(
            allocate_durable_sequence(&mut admin_sess, "AUTH_SEQ", 1, 1)
                .await
                .unwrap(),
            1
        );

        // Create a read-only user with only Read permission on varta_sequences
        let mut grants = BTreeMap::new();
        let mut perms = BTreeSet::new();
        perms.insert(Permission::Read);
        grants.insert("varta_sequences".to_string(), perms);
        let reader_pass = SecretString::new("reader-pass-123".to_string());
        admin_sess
            .create_user("reader", &reader_pass, grants)
            .unwrap();

        let mut reader_sess = adapter
            .open_session(
                Credentials {
                    username: "reader".to_string(),
                    password: reader_pass,
                },
                None,
                None,
            )
            .await
            .unwrap();

        let err = allocate_durable_sequence(&mut reader_sess, "AUTH_SEQ", 1, 1)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                BridgeError::Adapter(AdapterError::Engine {
                    code: ErrorCode::Forbidden,
                    ..
                })
            ),
            "expected Forbidden error for read-only user, got {err:?}"
        );
    }

    #[tokio::test]
    async fn oracle_mssql_db2_dialects_and_native_sql_preservations() {
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("admin-pass-123".to_string()),
        };
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            dir.path().to_path_buf(),
            EncryptionKey::from_bytes([0x55u8; 32]),
        )
        .await
        .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter.open_session(creds, None, None).await.unwrap();

        // Oracle 19c: NUMBER, VARCHAR2/NVARCHAR2, DATE, TIMESTAMP, ROWNUM <= N, USER_TAB_COLUMNS
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "CREATE TABLE ora_items (_id VARCHAR2(32 CHAR) PRIMARY KEY, title NVARCHAR2(64), price NUMBER(12, 2), created_dt DATE, updated_ts TIMESTAMP);",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "INSERT INTO ora_items (_id, title, price, created_dt, updated_ts) VALUES ('o1', 'Item A', DECIMAL '10.50', DATE '2026-12-18', TIMESTAMP '2026-12-18T10:00:00Z');",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "INSERT INTO ora_items (_id, title, price, created_dt, updated_ts) VALUES ('o2', 'Item B', DECIMAL '20.50', DATE '2026-12-19', TIMESTAMP '2026-12-19T10:00:00Z');",
        )
        .await
        .unwrap();
        let ora_rownum = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "SELECT _id, price FROM ora_items WHERE ROWNUM <= 1;",
        )
        .await
        .unwrap();
        assert!(matches!(
            ora_rownum,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));
        let ora_cols = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "SELECT table_name, column_name, data_type FROM USER_TAB_COLUMNS;",
        )
        .await
        .unwrap();
        assert!(matches!(
            ora_cols,
            AdapterQueryResult::Rows { total_rows, .. } if total_rows >= 5
        ));

        // SQL Server: IDENTITY, NVARCHAR, DECIMAL, DATETIME2, TOP, sys.tables/columns/schemas
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "CREATE TABLE mssql_items (_id TEXT PRIMARY KEY, seq_id BIGINT IDENTITY(1, 1), name NVARCHAR(100), amt DECIMAL(10, 2), created DATETIME2(6));",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "INSERT INTO mssql_items (_id, seq_id, name, amt, created) VALUES ('m1', 1, 'M1', DECIMAL '99.95', TIMESTAMP '2026-12-18T12:00:00Z');",
        )
        .await
        .unwrap();
        let sys_tables = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "SELECT name, schema_name FROM sys.tables;",
        )
        .await
        .unwrap();
        assert!(matches!(
            sys_tables,
            AdapterQueryResult::Rows { total_rows, .. } if total_rows >= 2
        ));
        let sys_schemas = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "SELECT name FROM sys.schemas;",
        )
        .await
        .unwrap();
        assert!(matches!(
            sys_schemas,
            AdapterQueryResult::Rows { total_rows, .. } if total_rows >= 1
        ));

        // IBM Db2 LUW: DECFLOAT(16/34), FETCH NEXT, SYSCAT.COLUMNS
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "CREATE TABLE db2_items (_id TEXT PRIMARY KEY, df16 DECFLOAT(16), df34 DECFLOAT(34));",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "INSERT INTO db2_items (_id, df16, df34) VALUES ('d1', DECIMAL '12.34', DECIMAL '12345678901234567890.1234');",
        )
        .await
        .unwrap();
        let db2_next = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT _id, df34 FROM db2_items FETCH NEXT 1 ROW ONLY;",
        )
        .await
        .unwrap();
        assert!(matches!(
            db2_next,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));
        let syscat_cols = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT tabschema, tabname, colname, typename FROM SYSCAT.COLUMNS;",
        )
        .await
        .unwrap();
        assert!(matches!(
            syscat_cols,
            AdapterQueryResult::Rows { total_rows, .. } if total_rows >= 3
        ));

        // Native SQL rejects vendor-only types/ROWNUM and preserves native SQL semantics
        assert!(execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::NativeSql,
            "CREATE TABLE bad_ora (_id VARCHAR2(10) PRIMARY KEY);",
        )
        .await
        .is_err());
        assert!(execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::NativeSql,
            "SELECT _id FROM ora_items WHERE ROWNUM <= 1;",
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn wave12_executable_bridge_oracle_mssql_db2_coverage() {
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials {
            username: "bridge_w12".to_string(),
            password: SecretString::new("Wave12Bridge#2026!".to_string()),
        };
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            dir.path().to_path_buf(),
            EncryptionKey::from_bytes([0x66u8; 32]),
        )
        .await
        .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter.open_session(creds, None, None).await.unwrap();

        // 1. Oracle 19c: NUMBER(p, s) exact decimal, DATE preserving time through seconds,
        //    empty-string/NULL semantics, DUAL, and ROWNUM <= N / ROWNUM < N.
        let dual =
            execute_bridge_poc_query(&mut sess, BridgeDialect::Oracle19c, "SELECT 1 FROM DUAL;")
                .await
                .unwrap();
        assert!(matches!(
            dual,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));

        assert_eq!(
            normalize_string_for_dialect(BridgeDialect::Oracle19c, ""),
            varta_types::Value::Null,
            "Oracle 19c must treat empty string as NULL"
        );
        let parsed_ora_dt = parse_oracle_date_seconds("2026-12-19 14:35:49").unwrap();
        let parsed_ora_dt_next_sec = parse_oracle_date_seconds("2026-12-19 14:35:50").unwrap();
        assert_eq!(
            parsed_ora_dt,
            parse_oracle_date_seconds("2026-12-19T14:35:49Z").unwrap()
        );
        assert_ne!(
            parsed_ora_dt, parsed_ora_dt_next_sec,
            "Oracle DATE must preserve time through seconds"
        );

        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "CREATE TABLE ora_ledger (_id VARCHAR2(32) PRIMARY KEY, amount NUMBER(18, 4), tx_date DATE, memo NVARCHAR2(64));",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "INSERT INTO ora_ledger (_id, amount, tx_date, memo) VALUES ('o1', DECIMAL '123456.7890', TIMESTAMP '2026-12-19T14:35:49Z', 'first');",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "INSERT INTO ora_ledger (_id, amount, tx_date, memo) VALUES ('o2', DECIMAL '987654.3210', TIMESTAMP '2026-12-19T15:00:01Z', NULL);",
        )
        .await
        .unwrap();
        let ora_rows = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "SELECT _id, amount, tx_date FROM ora_ledger WHERE ROWNUM < 2;",
        )
        .await
        .unwrap();
        match ora_rows {
            AdapterQueryResult::Rows {
                rows, total_rows, ..
            } => {
                assert_eq!(total_rows, 1);
                assert_eq!(rows.len(), 1);
            }
            other => panic!("expected Rows, got {other:?}"),
        }
        // Negative: negative ROWNUM bound rejected
        assert!(execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "SELECT _id FROM ora_ledger WHERE ROWNUM <= -1;",
        )
        .await
        .is_err());

        // 2. SQL Server: TOP N, IDENTITY, NVARCHAR, DECIMAL, DATETIME2
        assert_eq!(
            normalize_string_for_dialect(BridgeDialect::SqlServer, ""),
            varta_types::Value::String(String::new()),
            "SQL Server must preserve empty string as non-NULL"
        );
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "CREATE TABLE mssql_ledger (_id TEXT PRIMARY KEY, seq_id BIGINT IDENTITY(10, 5), label NVARCHAR(128), total DECIMAL(14, 4), created_at DATETIME2(6));",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "INSERT INTO mssql_ledger (_id, seq_id, label, total, created_at) VALUES ('m1', 10, '', DECIMAL '1000.2500', TIMESTAMP '2026-12-19T08:00:00Z');",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "INSERT INTO mssql_ledger (_id, seq_id, label, total, created_at) VALUES ('m2', 15, 'second', DECIMAL '2000.5000', TIMESTAMP '2026-12-19T09:00:00Z');",
        )
        .await
        .unwrap();
        let top_one = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "SELECT TOP 1 _id, label, total FROM mssql_ledger ORDER BY _id ASC;",
        )
        .await
        .unwrap();
        match top_one {
            AdapterQueryResult::Rows {
                rows, total_rows, ..
            } => {
                assert_eq!(total_rows, 1);
                assert_eq!(
                    rows[0].get("_id"),
                    Some(&varta_types::Value::String("m1".to_string()))
                );
                assert_eq!(
                    rows[0].get("label"),
                    Some(&varta_types::Value::String(String::new()))
                );
            }
            other => panic!("expected Rows, got {other:?}"),
        }
        // Negative: NativeSql rejects SQL Server DATETIME2; SqlServer rejects negative TOP bound
        assert!(execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::NativeSql,
            "CREATE TABLE bad_mssql (_id TEXT PRIMARY KEY, created DATETIME2(6));",
        )
        .await
        .is_err());
        assert!(execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "SELECT TOP -1 _id FROM mssql_ledger;",
        )
        .await
        .is_err());

        // 3. IBM Db2 LUW: DECFLOAT(16/34) exact decimal, FETCH FIRST/NEXT, explicit NaN/Infinity unsupported assertion
        let df16 = validate_db2_decfloat(16, "1234567890.123456").unwrap();
        let df34 = validate_db2_decfloat(34, "1234567890123456789012345678.123456").unwrap();
        assert!(matches!(df16, varta_types::Value::Decimal(_)));
        assert!(matches!(df34, varta_types::Value::Decimal(_)));

        for special in ["NaN", "sNaN", "Infinity", "-Infinity", "+INF"] {
            let err = validate_db2_decfloat(16, special).unwrap_err();
            assert!(
                matches!(err, BridgeError::UnsupportedFeature { .. }),
                "expected UnsupportedFeature for {special}, got {err:?}"
            );
        }
        assert!(validate_db2_decfloat(17, "1.0").is_err());

        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "CREATE TABLE db2_ledger (_id TEXT PRIMARY KEY, d16 DECFLOAT(16), d34 DECFLOAT(34));",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "INSERT INTO db2_ledger (_id, d16, d34) VALUES ('d1', DECIMAL '1234567890.123456', DECIMAL '12345678901234567890.123456');",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "INSERT INTO db2_ledger (_id, d16, d34) VALUES ('d2', DECIMAL '42.50', DECIMAL '99.75');",
        )
        .await
        .unwrap();
        let fetch_first = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT _id, d16, d34 FROM db2_ledger ORDER BY _id ASC FETCH FIRST 1 ROW ONLY;",
        )
        .await
        .unwrap();
        assert!(matches!(
            fetch_first,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));
        let fetch_next = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT _id, d16 FROM db2_ledger ORDER BY _id ASC FETCH NEXT 2 ROWS ONLY;",
        )
        .await
        .unwrap();
        assert!(matches!(
            fetch_next,
            AdapterQueryResult::Rows { total_rows: 2, .. }
        ));
    }

    #[tokio::test]
    async fn wave13_bridge_oracle_merge_and_vendor_dialect_matrix() {
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials {
            username: "bridge_w13".to_string(),
            password: SecretString::new("Wave13Bridge#2026!".to_string()),
        };
        let key = EncryptionKey::from_bytes([0x77u8; 32]);
        let adapter =
            ExperimentalEngineAdapter::open_on_disk(dir.path().to_path_buf(), key.clone())
                .await
                .unwrap();
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter
            .open_session(creds.clone(), None, None)
            .await
            .unwrap();

        // 1. Oracle 19c: native MERGE checks missing target table (NotFound / 42P01), NUMBER(p, s) precision/scale, DATE through seconds.
        let merge_err = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "MERGE INTO ora_target t USING ora_src s ON (t._id = s._id) WHEN MATCHED THEN UPDATE SET t.amt = s.amt;",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                merge_err,
                BridgeError::Adapter(AdapterError::Engine {
                    code: ErrorCode::NotFound,
                    sqlstate: "42P01",
                    ..
                })
            ),
            "expected NotFound (42P01) for missing Oracle MERGE target table, got {merge_err:?}"
        );

        let ora_num_type = VendorLogicalType::OracleNumber {
            precision: Some(18),
            scale: Some(4),
        };
        assert!(matches!(
            ora_num_type,
            VendorLogicalType::OracleNumber {
                precision: Some(18),
                scale: Some(4)
            }
        ));
        let exact_ora_num =
            parse_exact_vendor_decimal("OracleNumber", "98765432109876.5432").unwrap();
        assert_eq!(
            exact_ora_num,
            Value::Decimal(Decimal::parse("98765432109876.5432").unwrap())
        );
        assert!(parse_exact_vendor_decimal("OracleNumber", "not_a_number").is_err());

        let ora_sec_1 = parse_oracle_date_seconds("2026-12-19 23:59:58").unwrap();
        let ora_sec_2 = parse_oracle_date_seconds("2026-12-19 23:59:59").unwrap();
        assert_ne!(ora_sec_1, ora_sec_2);

        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "CREATE TABLE ora_w13 (_id VARCHAR2(32) PRIMARY KEY, amt NUMBER(18, 4), dt DATE);",
        )
        .await
        .unwrap();
        let mut ora_params = Params::new();
        ora_params.insert("1".to_string(), exact_ora_num.clone());
        ora_params.insert("2".to_string(), ora_sec_2.clone());
        sess.execute_sql_with_dialect(
            "INSERT INTO ora_w13 (_id, amt, dt) VALUES ('o1', $1, $2);",
            ora_params,
            SqlDialect::Oracle19c,
        )
        .await
        .unwrap();

        // 2. SQL Server: TOP, IDENTITY, DECIMAL, DATETIME2, sys.tables.
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "CREATE TABLE mssql_w13 (_id TEXT PRIMARY KEY, id_col BIGINT IDENTITY(100, 10), amt DECIMAL(12, 4), ts DATETIME2(6));",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "INSERT INTO mssql_w13 (_id, id_col, amt, ts) VALUES ('m1', 100, DECIMAL '55.1234', TIMESTAMP '2026-12-19T10:20:30Z');",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "INSERT INTO mssql_w13 (_id, id_col, amt, ts) VALUES ('m2', 110, DECIMAL '66.5678', TIMESTAMP '2026-12-19T10:20:31Z');",
        )
        .await
        .unwrap();
        let top_res = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "SELECT TOP 1 _id, amt FROM mssql_w13 ORDER BY _id ASC;",
        )
        .await
        .unwrap();
        assert!(matches!(
            top_res,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));
        let sys_tables = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "SELECT name, schema_name FROM sys.tables;",
        )
        .await
        .unwrap();
        match sys_tables {
            AdapterQueryResult::Rows { rows, .. } => {
                assert!(
                    rows.iter()
                        .any(|r| r.get("name") == Some(&Value::String("mssql_w13".to_string()))),
                    "sys.tables must include mssql_w13"
                );
            }
            other => panic!("expected Rows, got {other:?}"),
        }

        // 3. IBM Db2 LUW: DECFLOAT(16/34), FETCH FIRST/NEXT, SYSIBM.SYSDUMMY1, SYSCAT.TABLES, NaN/Infinity rejection.
        let dummy = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT 1 FROM SYSIBM.SYSDUMMY1;",
        )
        .await
        .unwrap();
        assert!(matches!(
            dummy,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));
        for special in ["NaN", "Infinity", "-Infinity", "sNaN"] {
            let err = validate_db2_decfloat(34, special).unwrap_err();
            assert!(matches!(
                err,
                BridgeError::UnsupportedFeature {
                    dialect: BridgeDialect::Db2Luw,
                    ..
                }
            ));
        }
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "CREATE TABLE db2_w13 (_id TEXT PRIMARY KEY, df16 DECFLOAT(16), df34 DECFLOAT(34));",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "INSERT INTO db2_w13 (_id, df16, df34) VALUES ('d1', DECIMAL '12.3456', DECIMAL '12345678901234567890.1234');",
        )
        .await
        .unwrap();
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "INSERT INTO db2_w13 (_id, df16, df34) VALUES ('d2', DECIMAL '78.9012', DECIMAL '99.9999');",
        )
        .await
        .unwrap();
        let db2_first = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT _id, df16, df34 FROM db2_w13 ORDER BY _id ASC FETCH FIRST 1 ROW ONLY;",
        )
        .await
        .unwrap();
        assert!(matches!(
            db2_first,
            AdapterQueryResult::Rows { total_rows: 1, .. }
        ));
        let db2_next = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT _id, df16 FROM db2_w13 ORDER BY _id ASC FETCH NEXT 2 ROWS ONLY;",
        )
        .await
        .unwrap();
        assert!(matches!(
            db2_next,
            AdapterQueryResult::Rows { total_rows: 2, .. }
        ));
        let syscat_tables = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT tabschema, tabname FROM SYSCAT.TABLES;",
        )
        .await
        .unwrap();
        match syscat_tables {
            AdapterQueryResult::Rows { rows, .. } => {
                assert!(
                    rows.iter()
                        .any(|r| r.get("tabname") == Some(&Value::String("db2_w13".to_string()))),
                    "SYSCAT.TABLES must include db2_w13"
                );
            }
            other => panic!("expected Rows, got {other:?}"),
        }

        // Verify encrypted reopen preserves Oracle NUMBER(18, 4) and DATE seconds.
        drop(sess);
        drop(adapter);
        let adapter2 = ExperimentalEngineAdapter::open_on_disk(dir.path().to_path_buf(), key)
            .await
            .unwrap();
        adapter2
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess2 = adapter2.open_session(creds, None, None).await.unwrap();
        let reopened = sess2
            .execute_sql_with_dialect(
                "SELECT amt, dt FROM ora_w13 WHERE _id = 'o1';",
                Params::new(),
                SqlDialect::Oracle19c,
            )
            .await
            .unwrap();
        match reopened {
            AdapterQueryResult::Rows { rows, .. } => {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].get("amt"), Some(&exact_ora_num));
                assert_eq!(rows[0].get("dt"), Some(&ora_sec_2));
            }
            other => panic!("expected Rows, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn wave16_program_g_oracle_mssql_db2_and_merge_compatibility() {
        let dir = tempfile::tempdir().unwrap();
        let key = EncryptionKey::from_bytes([0x66u8; 32]);
        let adapter = ExperimentalEngineAdapter::open_on_disk(dir.path().to_path_buf(), key)
            .await
            .unwrap();
        let creds = Credentials {
            username: "admin".to_string(),
            password: SecretString::new("strong-admin-password-123".to_string()),
        };
        adapter
            .bootstrap_owner(&creds.username, &creds.password)
            .unwrap();
        let mut sess = adapter.open_session(creds, None, None).await.unwrap();

        // 1. Oracle 19c: NVL, DECODE (including NULL match), seq.NEXTVAL/CURRVAL, OFFSET/FETCH
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "CREATE TABLE ora_w16 (_id TEXT PRIMARY KEY, code TEXT, note TEXT, amt NUMBER(10, 2));",
        )
        .await
        .unwrap();
        for (id, code, note, amt) in [
            ("o1", "A", "present", "10.50"),
            ("o2", "B", "", "20.50"),
            ("o3", "C", "third", "30.50"),
            ("o4", "D", "fourth", "40.50"),
        ] {
            let note_val = normalize_string_for_dialect(BridgeDialect::Oracle19c, note);
            let code_val = if id == "o2" {
                Value::Null
            } else {
                Value::String(code.to_string())
            };
            let mut p = Params::new();
            p.insert("1".to_string(), Value::String(id.to_string()));
            p.insert("2".to_string(), code_val);
            p.insert("3".to_string(), note_val);
            p.insert(
                "4".to_string(),
                Value::Decimal(Decimal::parse(amt).unwrap()),
            );
            sess.execute_sql_with_dialect(
                "INSERT INTO ora_w16 (_id, code, note, amt) VALUES ($1, $2, $3, $4);",
                p,
                SqlDialect::Oracle19c,
            )
            .await
            .unwrap();
        }

        let ora_res = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "SELECT _id, NVL(note, 'fallback') AS n, DECODE(code, 'A', 'alpha', NULL, 'was_null', 'other') AS d \
             FROM ora_w16 ORDER BY _id ASC OFFSET 1 ROWS FETCH NEXT 2 ROWS ONLY;",
        )
        .await
        .unwrap();
        match ora_res {
            AdapterQueryResult::Rows { rows, .. } => {
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0].get("_id"), Some(&Value::String("o2".to_string())));
                assert_eq!(
                    rows[0].get("n"),
                    Some(&Value::String("fallback".to_string()))
                );
                assert_eq!(
                    rows[0].get("d"),
                    Some(&Value::String("was_null".to_string()))
                );
                assert_eq!(rows[1].get("_id"), Some(&Value::String("o3".to_string())));
                assert_eq!(rows[1].get("d"), Some(&Value::String("other".to_string())));
            }
            other => panic!("expected Rows, got {other:?}"),
        }

        // Oracle sequence CURRVAL before NEXTVAL fails; NEXTVAL -> CURRVAL succeeds
        assert!(execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "SELECT ora_w16_seq.CURRVAL FROM DUAL;",
        )
        .await
        .is_err());
        let next1 = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "SELECT ora_w16_seq.NEXTVAL AS v FROM DUAL;",
        )
        .await
        .unwrap();
        let next2 = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "SELECT ora_w16_seq.NEXTVAL AS v FROM DUAL;",
        )
        .await
        .unwrap();
        let cur2 = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Oracle19c,
            "SELECT ora_w16_seq.CURRVAL AS v FROM DUAL;",
        )
        .await
        .unwrap();
        for (res, expected) in [(next1, 1), (next2, 2), (cur2, 2)] {
            match res {
                AdapterQueryResult::Rows { rows, .. } => {
                    assert_eq!(rows[0].get("v"), Some(&Value::Int(expected)));
                }
                other => panic!("expected Rows, got {other:?}"),
            }
        }

        // 2. SQL Server: OFFSET/FETCH pagination + OUTPUT INSERTED.* explicit UnsupportedFeature
        let mssql_paged = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "SELECT _id FROM ora_w16 ORDER BY _id ASC OFFSET 1 ROWS FETCH NEXT 2 ROWS ONLY;",
        )
        .await
        .unwrap();
        match mssql_paged {
            AdapterQueryResult::Rows { rows, .. } => {
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0].get("_id"), Some(&Value::String("o2".to_string())));
                assert_eq!(rows[1].get("_id"), Some(&Value::String("o3".to_string())));
            }
            other => panic!("expected Rows, got {other:?}"),
        }
        // SQL Server OUTPUT INSERTED.* is implemented since Wave 27:
        // unbound parameter fails closed with InvalidQuery, bound execution returns the inserted row.
        let output_err = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "INSERT INTO ora_w16 (_id, code, note, amt) OUTPUT INSERTED.* VALUES ('o5', 'E', 'five', $1);",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                output_err,
                BridgeError::Adapter(AdapterError::Engine {
                    code: ErrorCode::InvalidQuery,
                    ..
                })
            ),
            "expected InvalidQuery for unbound parameter in SQL Server OUTPUT, got {output_err:?}"
        );
        let mut out_params = Params::new();
        out_params.insert(
            "1".to_string(),
            Value::Decimal(Decimal::parse("50.00").unwrap()),
        );
        let output_res = sess
            .execute_sql_with_dialect(
                "INSERT INTO ora_w16 (_id, code, note, amt) OUTPUT INSERTED.* VALUES ('o5', 'E', 'five', $1);",
                out_params,
                SqlDialect::SqlServer,
            )
            .await
            .unwrap();
        match output_res {
            AdapterQueryResult::Rows { rows, .. } => {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].get("_id"), Some(&Value::String("o5".to_string())));
                assert_eq!(rows[0].get("code"), Some(&Value::String("E".to_string())));
            }
            other => panic!("expected Rows from SQL Server OUTPUT INSERTED.*, got {other:?}"),
        }

        // 3. IBM Db2 LUW: DECFLOAT(16/34) CAST + SYSCAT.SCHEMATA & SYSCAT.TABCONST
        execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "CREATE TABLE db2_w16 (_id TEXT PRIMARY KEY, d16 DECFLOAT(16), d34 DECFLOAT(34));",
        )
        .await
        .unwrap();
        let mut db2_p = Params::new();
        db2_p.insert(
            "1".to_string(),
            Value::Decimal(Decimal::parse("123.45").unwrap()),
        );
        db2_p.insert(
            "2".to_string(),
            Value::Decimal(Decimal::parse("9876543210.123456").unwrap()),
        );
        sess.execute_sql_with_dialect(
            "INSERT INTO db2_w16 (_id, d16, d34) VALUES ('d1', $1, $2);",
            db2_p,
            SqlDialect::Db2Luw,
        )
        .await
        .unwrap();
        let db2_cast = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT CAST(d16 AS DECFLOAT(34)) AS c34 FROM db2_w16;",
        )
        .await
        .unwrap();
        match db2_cast {
            AdapterQueryResult::Rows { rows, .. } => {
                assert_eq!(
                    rows[0].get("c34"),
                    Some(&Value::Decimal(Decimal::parse("123.45").unwrap()))
                );
            }
            other => panic!("expected Rows, got {other:?}"),
        }
        let schemata = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT schemaname FROM SYSCAT.SCHEMATA;",
        )
        .await
        .unwrap();
        assert!(matches!(schemata, AdapterQueryResult::Rows { rows, .. } if !rows.is_empty()));
        let tabconst = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::Db2Luw,
            "SELECT tabname, constname FROM SYSCAT.TABCONST;",
        )
        .await
        .unwrap();
        assert!(matches!(tabconst, AdapterQueryResult::Rows { .. }));

        // 4. Shared Native MERGE execution + explicit UnsupportedFeature for unsupported variants
        let merge_res = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::NativeSql,
            "MERGE INTO ora_w16 t USING db2_w16 s ON (t._id = s._id) \
             WHEN MATCHED THEN UPDATE SET t.amt = s.d16 \
             WHEN NOT MATCHED THEN INSERT (_id, code, note, amt) VALUES (s._id, 'M', 'merged', s.d16);",
        )
        .await
        .unwrap();
        assert_eq!(merge_res, AdapterQueryResult::Mutated { affected: 1 });

        let merge_err = execute_bridge_poc_query(
            &mut sess,
            BridgeDialect::SqlServer,
            "MERGE INTO ora_w16 t USING db2_w16 s ON (t._id = s._id) \
             WHEN NOT MATCHED BY SOURCE THEN DELETE;",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                merge_err,
                BridgeError::Adapter(AdapterError::Engine {
                    code: ErrorCode::UnsupportedFeature,
                    ..
                })
            ),
            "expected UnsupportedFeature for WHEN NOT MATCHED BY SOURCE, got {merge_err:?}"
        );
    }
}
