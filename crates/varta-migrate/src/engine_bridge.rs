//! Real-engine migration & reconciliation sink backed by `ExperimentalEngineAdapter`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use varta_engine_adapter::{
    restore_pitr_to_commit_seq, AdapterQueryResult, AdapterSession, EncryptionKey, Params, TxState,
    Value,
};
use varta_security::sha256_hex;
use varta_types::{
    from_jsonb_str, to_plain_json_string, Decimal, ErrorCode, FiniteF64, Limits, Timestamp,
};

use crate::pipeline::{
    atomic_write_json_fsync, compute_resume_sequence_start, diff_row_digests,
    logical_rows_checksum, table_sha256, validate_target_constraints, MigrationCheckpoint,
    MigrationPhase, ReconciliationReport, SequenceProgress, SequenceReconciliation, TableProgress,
    TableReconciliation,
};
use crate::report::{
    prepare_cutover, verify_source_untouched_and_compute_deltas, CutoverManifest, CutoverState,
    FullMigrationReport, PitrRestoreSource, PostCutoverTxnDisposition, PRODUCTION_MIGRATION_STATUS,
    SESSIONS_MANAGEMENT_STATUS,
};
use crate::schema::{
    assess_compatibility, format_create_sequence_sql, map_source_type_to_varta,
    schema_fingerprint_sha256, strip_outer_check_parens, topological_table_order,
    validate_safe_ident, CellValue, CompatibilityStatus, LogicalRow, MigrateError, PgColumn,
    PgIdentitySpec, PgTable, PgTableMetadata, SourceCatalogReader, SourceDialect,
    TypeMappingOutcome,
};

fn source_type_to_varta_sql(dialect: SourceDialect, raw_type: &str) -> &'static str {
    match map_source_type_to_varta(dialect, raw_type) {
        TypeMappingOutcome::Exact(t) | TypeMappingOutcome::WithWarning { varta_type: t, .. } => {
            match t.as_str() {
                "INT64" | "INT32" => "BIGINT",
                "BOOL" => "BOOLEAN",
                "FLOAT64" => "DOUBLE PRECISION",
                "TIMESTAMP" => "TIMESTAMP",
                "BYTES" => "BYTEA",
                "JSON" => "JSON",
                other
                    if other == "DECIMAL"
                        || other.starts_with("DECIMAL")
                        || other.starts_with("NUMERIC") =>
                {
                    "DECIMAL"
                }
                _ => "TEXT",
            }
        }
        TypeMappingOutcome::Unsupported { .. } => "TEXT",
    }
}

fn parse_temporal_to_timestamp(raw: &str) -> Result<Timestamp, MigrateError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MigrateError::Target(
            "timestamp string must not be empty".to_string(),
        ));
    }
    let normalized = if trimmed.len() == 10 && trimmed.as_bytes().get(4) == Some(&b'-') {
        format!("{trimmed}T00:00:00Z")
    } else if trimmed.len() >= 19 && trimmed.as_bytes().get(10) == Some(&b' ') {
        let rest = &trimmed[11..];
        let has_tz = rest.ends_with('Z')
            || rest.ends_with('z')
            || rest.contains('+')
            || (rest.len() > 8 && rest[8..].contains('-'));
        if has_tz {
            format!("{}T{rest}", &trimmed[..10])
        } else {
            format!("{}T{rest}Z", &trimmed[..10])
        }
    } else if trimmed.len() >= 19
        && (trimmed.as_bytes().get(10) == Some(&b'T') || trimmed.as_bytes().get(10) == Some(&b't'))
    {
        let rest = &trimmed[11..];
        let has_tz = rest.ends_with('Z')
            || rest.ends_with('z')
            || rest.contains('+')
            || (rest.len() > 8 && rest[8..].contains('-'));
        if has_tz {
            trimmed.to_string()
        } else {
            format!("{trimmed}Z")
        }
    } else if let Ok(nanos) = trimmed.parse::<i64>() {
        return Ok(Timestamp::from_nanos(nanos));
    } else {
        trimmed.to_string()
    };

    Timestamp::parse_rfc3339(&normalized).map_err(|e| MigrateError::Target(e.to_string()))
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

fn format_timestamp_rfc3339_utc(ts: Timestamp) -> String {
    let total_nanos = ts.as_nanos();
    let total_secs = total_nanos.div_euclid(1_000_000_000);
    let sub_nanos = total_nanos.rem_euclid(1_000_000_000) as u32;
    let days = total_secs.div_euclid(86_400);
    let sec_of_day = total_secs.rem_euclid(86_400) as u32;
    let hour = sec_of_day / 3600;
    let min = (sec_of_day % 3600) / 60;
    let sec = sec_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    if sub_nanos == 0 {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
    } else {
        let frac = format!("{sub_nanos:09}");
        let trimmed = frac.trim_end_matches('0');
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{trimmed}Z")
    }
}

fn cell_to_value_for_sql_type(cell: &CellValue, sql_type: &str) -> Result<Value, MigrateError> {
    if matches!(cell, CellValue::Null) {
        return Ok(Value::Null);
    }
    match sql_type {
        "BOOLEAN" => match cell {
            CellValue::Bool(b) => Ok(Value::Bool(*b)),
            CellValue::Int(i) => Ok(Value::Bool(*i != 0)),
            other => Err(MigrateError::Target(format!(
                "cannot convert {other:?} to BOOLEAN"
            ))),
        },
        "BIGINT" => match cell {
            CellValue::Int(i) => Ok(Value::Int(*i)),
            other => Err(MigrateError::Target(format!(
                "cannot convert {other:?} to BIGINT"
            ))),
        },
        "DOUBLE PRECISION" => match cell {
            CellValue::Int(i) => FiniteF64::new(*i as f64)
                .map(Value::Float)
                .map_err(|e| MigrateError::Target(e.to_string())),
            CellValue::Decimal(s) | CellValue::Text(s) => {
                let f: f64 = s
                    .trim()
                    .parse()
                    .map_err(|_| MigrateError::Target(format!("invalid float literal '{s}'")))?;
                FiniteF64::new(f)
                    .map(Value::Float)
                    .map_err(|e| MigrateError::Target(e.to_string()))
            }
            other => Err(MigrateError::Target(format!(
                "cannot convert {other:?} to DOUBLE PRECISION"
            ))),
        },
        "DECIMAL" => match cell {
            CellValue::Decimal(s) | CellValue::Text(s) => Decimal::parse(s.trim())
                .map(Value::Decimal)
                .map_err(|e| MigrateError::Target(e.to_string())),
            CellValue::Int(i) => Decimal::new(i128::from(*i), 0)
                .map(Value::Decimal)
                .map_err(|e| MigrateError::Target(e.to_string())),
            other => Err(MigrateError::Target(format!(
                "cannot convert {other:?} to DECIMAL"
            ))),
        },
        "TIMESTAMP" => match cell {
            CellValue::Timestamp(s) | CellValue::Text(s) => {
                parse_temporal_to_timestamp(s).map(Value::Timestamp)
            }
            CellValue::Int(nanos) => Ok(Value::Timestamp(Timestamp::from_nanos(*nanos))),
            other => Err(MigrateError::Target(format!(
                "cannot convert {other:?} to TIMESTAMP"
            ))),
        },
        "BYTEA" => match cell {
            CellValue::Bytes(b) => Ok(Value::Bytes(b.clone())),
            other => Err(MigrateError::Target(format!(
                "cannot convert {other:?} to BYTEA"
            ))),
        },
        "JSON" => match cell {
            CellValue::Text(s) => from_jsonb_str(s, &Limits::default())
                .map_err(|e| MigrateError::Target(e.to_string())),
            other => Err(MigrateError::Target(format!(
                "cannot convert {other:?} to JSON"
            ))),
        },
        _ => match cell {
            CellValue::Text(s) | CellValue::Decimal(s) | CellValue::Timestamp(s) => {
                Ok(Value::String(s.clone()))
            }
            CellValue::Int(i) => Ok(Value::String(i.to_string())),
            CellValue::Bool(b) => Ok(Value::String(b.to_string())),
            CellValue::Bytes(b) => Ok(Value::Bytes(b.clone())),
            CellValue::Null => Ok(Value::Null),
        },
    }
}

pub(crate) fn value_to_cell(v: &Value) -> CellValue {
    match v {
        Value::Null => CellValue::Null,
        Value::JsonNull => CellValue::Text("null".to_string()),
        Value::Bool(b) => CellValue::Bool(*b),
        Value::Int(i) => CellValue::Int(*i),
        Value::Float(f) => CellValue::Text(f.get().to_string()),
        Value::Decimal(d) => CellValue::Decimal(d.to_string()),
        Value::Timestamp(ts) => CellValue::Timestamp(format_timestamp_rfc3339_utc(*ts)),
        Value::String(s) => CellValue::Text(s.clone()),
        Value::Bytes(b) => CellValue::Bytes(b.clone()),
        Value::Array(_) | Value::Object(_) => to_plain_json_string(v)
            .map(CellValue::Text)
            .unwrap_or_else(|_| CellValue::Text(format!("{v:?}"))),
    }
}

fn fnv1a_64_seeded(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = seed;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn derive_deterministic_record_id(
    dialect: SourceDialect,
    tbl: &PgTable,
    row: &LogicalRow,
    fallback_row_index: usize,
) -> Result<String, MigrateError> {
    if let Some(existing_id) = row.get("_id") {
        match existing_id {
            CellValue::Text(s) if !s.is_empty() => return Ok(s.clone()),
            CellValue::Int(i) => return Ok(i.to_string()),
            _ => {}
        }
    }

    let pk_cols: Vec<&PgColumn> = tbl.columns.iter().filter(|c| c.is_primary_key).collect();
    if pk_cols.is_empty() {
        return Ok(format!("row:{}:{fallback_row_index}", tbl.name));
    }

    let mut key_buf = String::new();
    for pk_col in pk_cols {
        let Some(raw_cell) = row.get(&pk_col.name) else {
            return Err(MigrateError::Target(format!(
                "missing PRIMARY KEY column '{}' on table '{}'",
                pk_col.name, tbl.name
            )));
        };
        if matches!(raw_cell, CellValue::Null) {
            return Err(MigrateError::Target(format!(
                "NULL PRIMARY KEY column '{}' on table '{}'",
                pk_col.name, tbl.name
            )));
        }
        let sql_ty = source_type_to_varta_sql(dialect, &pk_col.pg_type);
        let canonical = value_to_cell(&cell_to_value_for_sql_type(raw_cell, sql_ty)?);
        let part = format!("{canonical:?}");
        key_buf.push_str(&format!("{}:{}|", part.len(), part));
    }

    let candidate = format!("pk:{}:{key_buf}", tbl.name);
    if candidate.len() <= 192 {
        Ok(candidate)
    } else {
        let h1 = fnv1a_64_seeded(0xcbf2_9ce4_8422_2325, candidate.as_bytes());
        let h2 = fnv1a_64_seeded(0x8422_2325_cbf2_9ce4, candidate.as_bytes());
        Ok(format!("pk:{}:{h1:016x}{h2:016x}", tbl.name))
    }
}

/// Builds VartaDB SQL S1/S2 `CREATE TABLE` DDL including `NOT NULL`, `GENERATED BY DEFAULT AS IDENTITY`,
/// `UNIQUE` (PK & secondary, deduplicated), `FOREIGN KEY`, and `CHECK` constraints.
pub fn build_varta_create_table_sql_with_metadata(
    dialect: SourceDialect,
    tbl: &PgTable,
    meta: &PgTableMetadata,
) -> Result<String, MigrateError> {
    validate_safe_ident(&tbl.name)?;
    let id_cols: BTreeSet<&str> = meta.identities.iter().map(|i| i.column.as_str()).collect();
    let mut cols = vec!["_id TEXT PRIMARY KEY".to_string()];
    let mut pk_cols = Vec::new();
    let mut emitted_unique_sets: BTreeSet<Vec<String>> = BTreeSet::new();

    for c in &tbl.columns {
        validate_safe_ident(&c.name)?;
        if c.is_primary_key && c.name != "_id" {
            pk_cols.push(c.name.clone());
        }
        if c.name == "_id" {
            continue;
        }
        let ty = source_type_to_varta_sql(dialect, &c.pg_type);
        let id_kw = if id_cols.contains(c.name.as_str()) {
            " GENERATED BY DEFAULT AS IDENTITY"
        } else {
            ""
        };
        let null_kw = if c.nullable { "" } else { " NOT NULL" };
        cols.push(format!("{} {}{}{}", c.name, ty, id_kw, null_kw));
    }

    if !pk_cols.is_empty() {
        cols.push(format!("UNIQUE ({})", pk_cols.join(", ")));
        emitted_unique_sets.insert(pk_cols);
    }

    for uq in &meta.unique_constraints {
        for c in &uq.columns {
            validate_safe_ident(c)?;
        }
        if emitted_unique_sets.insert(uq.columns.clone()) {
            cols.push(format!("UNIQUE ({})", uq.columns.join(", ")));
        }
    }

    for fk in &meta.foreign_keys {
        validate_safe_ident(&fk.referenced_table)?;
        for c in &fk.columns {
            validate_safe_ident(c)?;
        }
        for rc in &fk.referenced_columns {
            validate_safe_ident(rc)?;
        }
        cols.push(format!(
            "FOREIGN KEY ({}) REFERENCES {} ({})",
            fk.columns.join(", "),
            fk.referenced_table,
            fk.referenced_columns.join(", ")
        ));
    }

    for chk in &meta.check_constraints {
        let expr = strip_outer_check_parens(&chk.expression);
        cols.push(format!("CHECK ({expr})"));
    }

    Ok(format!("CREATE TABLE {} ({});", tbl.name, cols.join(", ")))
}

async fn ensure_target_table_exists(
    dialect: SourceDialect,
    tbl: &PgTable,
    meta: &PgTableMetadata,
    session: &mut AdapterSession,
    executed_ddl: &mut Vec<String>,
) -> Result<(), MigrateError> {
    let ddl = build_varta_create_table_sql_with_metadata(dialect, tbl, meta)?;
    match session.execute_sql(&ddl, Params::new()).await {
        Ok(_) => {
            executed_ddl.push(ddl);
            Ok(())
        }
        Err(err) if err.error_code() == ErrorCode::AlreadyExists => Ok(()),
        Err(err) => Err(MigrateError::Target(format!(
            "DDL failed for table '{}': {err}",
            tbl.name
        ))),
    }
}

async fn build_post_load_indexes(
    tbl: &PgTable,
    meta: &PgTableMetadata,
    session: &mut AdapterSession,
    executed_ddl: &mut Vec<String>,
) -> Result<(), MigrateError> {
    for idx in &meta.indexes {
        validate_safe_ident(&idx.name)?;
        validate_safe_ident(&tbl.name)?;
        if idx.columns.len() != 1 {
            return Err(MigrateError::Incompatible(format!(
                "index '{}' on '{}' has {} columns; VartaDB SQL S1 CREATE INDEX supports single column only",
                idx.name,
                tbl.name,
                idx.columns.len()
            )));
        }
        let col = validate_safe_ident(&idx.columns[0])?;
        let uniq = if idx.unique { "UNIQUE " } else { "" };
        let ddl = format!("CREATE {uniq}INDEX {} ON {} ({col});", idx.name, tbl.name);
        match session.execute_sql(&ddl, Params::new()).await {
            Ok(_) => executed_ddl.push(ddl),
            Err(err) if err.error_code() == ErrorCode::AlreadyExists => {}
            Err(err) => {
                return Err(MigrateError::Target(format!(
                    "CREATE INDEX '{}' failed on '{}': {err}",
                    idx.name, tbl.name
                )));
            }
        }
    }
    Ok(())
}

async fn fetch_target_rows_for_table(
    tbl: &PgTable,
    session: &mut AdapterSession,
) -> Result<Vec<LogicalRow>, MigrateError> {
    let select_cols: Vec<String> = tbl.columns.iter().map(|c| c.name.clone()).collect();
    let select_sql = format!("SELECT {} FROM {};", select_cols.join(", "), tbl.name);
    let res = session
        .execute_sql(&select_sql, Params::new())
        .await
        .map_err(|e| MigrateError::Target(e.to_string()))?;

    let target_rows: Vec<LogicalRow> = match res {
        AdapterQueryResult::Rows { rows, .. } => rows
            .into_iter()
            .map(|r| {
                let mut lr: LogicalRow = BTreeMap::new();
                for col in &tbl.columns {
                    let val = r
                        .get(&col.name)
                        .map(value_to_cell)
                        .unwrap_or(CellValue::Null);
                    lr.insert(col.name.clone(), val);
                }
                lr
            })
            .collect(),
        _ => Vec::new(),
    };
    Ok(target_rows)
}

fn target_column_extreme(rows: &[LogicalRow], col: &str, ascending: bool) -> Option<i64> {
    let iter = rows.iter().filter_map(|r| match r.get(col) {
        Some(CellValue::Int(i)) => Some(*i),
        _ => None,
    });
    if ascending {
        iter.max()
    } else {
        iter.min()
    }
}

struct SequenceReplaceSpec<'a> {
    name: &'a str,
    start_value: i64,
    increment_by: i64,
    min_value: Option<i64>,
    max_value: Option<i64>,
    cycle: bool,
}

async fn replace_target_sequence(
    session: &mut AdapterSession,
    spec: SequenceReplaceSpec<'_>,
    executed_ddl: &mut Vec<String>,
) -> Result<(), MigrateError> {
    validate_safe_ident(spec.name)?;
    let drop_sql = format!("DROP SEQUENCE IF EXISTS {};", spec.name);
    session
        .execute_sql(&drop_sql, Params::new())
        .await
        .map_err(|e| MigrateError::Sequence(format!("failed to drop '{}': {e}", spec.name)))?;
    let create_sql = format_create_sequence_sql(
        spec.name,
        spec.start_value,
        spec.increment_by,
        spec.min_value,
        spec.max_value,
        spec.cycle,
    )?;
    session
        .execute_sql(&create_sql, Params::new())
        .await
        .map_err(|e| MigrateError::Sequence(format!("failed to create '{}': {e}", spec.name)))?;
    executed_ddl.push(drop_sql);
    executed_ddl.push(create_sql);
    Ok(())
}

async fn migrate_table_identity_sequences(
    tbl: &PgTable,
    identities: &[PgIdentitySpec],
    session: &mut AdapterSession,
    ckpt: &mut MigrationCheckpoint,
    executed_ddl: &mut Vec<String>,
) -> Result<(), MigrateError> {
    if identities.is_empty() {
        return Ok(());
    }
    let rows = fetch_target_rows_for_table(tbl, session).await?;
    for id_spec in identities {
        // VartaDB RC5 SQL S1 names identity backing sequences `{table}_{col}_seq`.
        let target_seq_name = format!("{}_{}_seq", tbl.name, id_spec.column);
        if ckpt
            .sequences
            .get(&target_seq_name)
            .is_some_and(|p| p.migrated)
        {
            continue;
        }
        let target_ext = target_column_extreme(&rows, &id_spec.column, id_spec.increment_by > 0);
        let default_start =
            id_spec
                .start_value
                .unwrap_or(if id_spec.increment_by > 0 { 1 } else { -1 });
        let resumed_start = compute_resume_sequence_start(
            &target_seq_name,
            id_spec.increment_by,
            id_spec.min_value,
            id_spec.max_value,
            id_spec.cycle,
            default_start,
            id_spec.last_value,
            id_spec.is_called,
            target_ext,
        )?;
        replace_target_sequence(
            session,
            SequenceReplaceSpec {
                name: &target_seq_name,
                start_value: resumed_start,
                increment_by: id_spec.increment_by,
                min_value: id_spec.min_value,
                max_value: id_spec.max_value,
                cycle: id_spec.cycle,
            },
            executed_ddl,
        )
        .await?;
        ckpt.sequences.insert(
            target_seq_name,
            SequenceProgress {
                resumed_start,
                increment_by: id_spec.increment_by,
                migrated: true,
            },
        );
    }
    Ok(())
}

async fn migrate_standalone_sequences(
    source: &dyn SourceCatalogReader,
    session: &mut AdapterSession,
    ckpt: &mut MigrationCheckpoint,
    executed_ddl: &mut Vec<String>,
) -> Result<(), MigrateError> {
    for seq in source.sequences()? {
        if ckpt.sequences.get(&seq.name).is_some_and(|p| p.migrated) {
            continue;
        }
        let resumed_start = compute_resume_sequence_start(
            &seq.name,
            seq.increment_by,
            seq.min_value,
            seq.max_value,
            seq.cycle,
            seq.start_value,
            seq.last_value,
            seq.is_called,
            None,
        )?;
        replace_target_sequence(
            session,
            SequenceReplaceSpec {
                name: &seq.name,
                start_value: resumed_start,
                increment_by: seq.increment_by,
                min_value: seq.min_value,
                max_value: seq.max_value,
                cycle: seq.cycle,
            },
            executed_ddl,
        )
        .await?;
        ckpt.sequences.insert(
            seq.name,
            SequenceProgress {
                resumed_start,
                increment_by: seq.increment_by,
                migrated: true,
            },
        );
    }
    Ok(())
}

async fn insert_batch_into_engine(
    dialect: SourceDialect,
    tbl: &PgTable,
    session: &mut AdapterSession,
    offset: usize,
    batch: &[LogicalRow],
    idempotent_on_conflict: bool,
) -> Result<(), MigrateError> {
    session
        .begin(None)
        .map_err(|e| MigrateError::Target(e.to_string()))?;

    for (idx, row) in batch.iter().enumerate() {
        let row_id = match derive_deterministic_record_id(dialect, tbl, row, offset + idx) {
            Ok(id) => id,
            Err(err) => {
                if session.tx_state() != TxState::Idle {
                    let _ = session.rollback();
                }
                return Err(err);
            }
        };

        let mut col_names = vec!["_id".to_string()];
        let mut placeholders = vec!["$1".to_string()];
        let mut params = Params::new();
        params.insert("1".to_string(), Value::String(row_id));

        let mut param_num = 2usize;
        for col in &tbl.columns {
            if col.name == "_id" {
                continue;
            }
            let sql_ty = source_type_to_varta_sql(dialect, &col.pg_type);
            let cell = row.get(&col.name).cloned().unwrap_or(CellValue::Null);
            let val = match cell_to_value_for_sql_type(&cell, sql_ty) {
                Ok(v) => v,
                Err(err) => {
                    if session.tx_state() != TxState::Idle {
                        let _ = session.rollback();
                    }
                    return Err(err);
                }
            };
            col_names.push(col.name.clone());
            placeholders.push(format!("${param_num}"));
            params.insert(param_num.to_string(), val);
            param_num += 1;
        }

        let conflict_clause = if idempotent_on_conflict {
            " ON CONFLICT (_id) DO NOTHING"
        } else {
            ""
        };
        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({}){};",
            tbl.name,
            col_names.join(", "),
            placeholders.join(", "),
            conflict_clause
        );
        if let Err(err) = session.execute_sql(&sql, params).await {
            if session.tx_state() != TxState::Idle {
                let _ = session.rollback();
            }
            return Err(MigrateError::Target(err.to_string()));
        }
    }

    session
        .commit()
        .await
        .map_err(|e| MigrateError::Target(e.to_string()))?;
    Ok(())
}

fn normalize_source_row(
    dialect: SourceDialect,
    tbl: &PgTable,
    row: &LogicalRow,
) -> Result<LogicalRow, MigrateError> {
    let mut normalized = BTreeMap::new();
    for col in &tbl.columns {
        let sql_ty = source_type_to_varta_sql(dialect, &col.pg_type);
        let raw_cell = row.get(&col.name).cloned().unwrap_or(CellValue::Null);
        let val = cell_to_value_for_sql_type(&raw_cell, sql_ty)?;
        normalized.insert(col.name.clone(), value_to_cell(&val));
    }
    Ok(normalized)
}

/// Reconciles every table and sequence in `source` against the committed state of `session`
/// (`varta-core`), verifying row counts, `NOT NULL`, `PRIMARY KEY`, `UNIQUE`, `FOREIGN KEY`
/// integrity, canonical SHA-256 per-row multiset diff, and table-level SHA-256 parity.
pub async fn reconcile_source_against_engine(
    source: &dyn SourceCatalogReader,
    session: &mut AdapterSession,
) -> Result<ReconciliationReport, MigrateError> {
    let dialect = source.dialect();
    let tables = source.list_tables()?;
    let mut all_meta: BTreeMap<String, PgTableMetadata> = BTreeMap::new();
    let mut target_rows_by_table: BTreeMap<String, Vec<LogicalRow>> = BTreeMap::new();
    let mut table_defs: BTreeMap<String, PgTable> = BTreeMap::new();

    for tbl_name in &tables {
        let tbl = source.describe_table(tbl_name)?;
        let meta = source.table_metadata(tbl_name)?;
        let tgt_rows = fetch_target_rows_for_table(&tbl, session).await?;
        target_rows_by_table.insert(tbl_name.clone(), tgt_rows);
        all_meta.insert(tbl_name.clone(), meta);
        table_defs.insert(tbl_name.clone(), tbl);
    }

    let mut parent_key_sets: BTreeMap<String, BTreeMap<Vec<String>, HashSet<Vec<CellValue>>>> =
        BTreeMap::new();
    for meta in all_meta.values() {
        for fk in &meta.foreign_keys {
            let parent_rows = target_rows_by_table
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

    let mut recon_tables = Vec::with_capacity(tables.len());
    let mut seq_checks = Vec::new();
    let mut all_matched = true;

    for tbl_name in &tables {
        let Some(tbl) = table_defs.get(tbl_name) else {
            continue;
        };
        let meta = all_meta.get(tbl_name).cloned().unwrap_or_default();
        let total = source.count_rows(tbl_name)?;
        let raw_src_rows = source.fetch_batch(tbl_name, 0, total.max(1))?;
        let mut normalized_src_rows = Vec::with_capacity(raw_src_rows.len());
        for r in &raw_src_rows {
            normalized_src_rows.push(normalize_source_row(dialect, tbl, r)?);
        }

        let target_rows = target_rows_by_table
            .get(tbl_name)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let violations = validate_target_constraints(tbl, &meta, target_rows, &parent_key_sets);
        let src_sum = logical_rows_checksum(&normalized_src_rows);
        let tgt_sum = logical_rows_checksum(target_rows);
        let (src_sha, src_digests) = table_sha256(&normalized_src_rows);
        let (tgt_sha, tgt_digests) = table_sha256(target_rows);
        let (missing_rows, extra_rows, sample_missing_digests, sample_extra_digests) =
            diff_row_digests(&src_digests, &tgt_digests);

        let matched = normalized_src_rows.len() == target_rows.len()
            && src_sha == tgt_sha
            && missing_rows == 0
            && extra_rows == 0
            && violations.is_empty();
        if !matched {
            all_matched = false;
        }
        recon_tables.push(TableReconciliation {
            table: tbl.name.clone(),
            source_rows: normalized_src_rows.len(),
            target_rows: target_rows.len(),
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

        for id_spec in &meta.identities {
            let target_seq_name = format!("{}_{}_seq", tbl.name, id_spec.column);
            let target_max =
                target_column_extreme(target_rows, &id_spec.column, id_spec.increment_by > 0);
            let default_start =
                id_spec
                    .start_value
                    .unwrap_or(if id_spec.increment_by > 0 { 1 } else { -1 });
            let expected_next = compute_resume_sequence_start(
                &target_seq_name,
                id_spec.increment_by,
                id_spec.min_value,
                id_spec.max_value,
                id_spec.cycle,
                default_start,
                id_spec.last_value,
                id_spec.is_called,
                target_max,
            )?;
            let collision_free = match target_max {
                Some(m) if id_spec.increment_by > 0 => expected_next > m,
                Some(m) => expected_next < m,
                None => true,
            };
            if !collision_free {
                all_matched = false;
            }
            seq_checks.push(SequenceReconciliation {
                sequence_name: target_seq_name,
                table: Some(tbl.name.clone()),
                column: Some(id_spec.column.clone()),
                expected_next,
                increment_by: id_spec.increment_by,
                target_max_value: target_max,
                migrated: true,
                collision_free,
            });
        }
    }

    for seq in source.sequences()? {
        let expected_next = compute_resume_sequence_start(
            &seq.name,
            seq.increment_by,
            seq.min_value,
            seq.max_value,
            seq.cycle,
            seq.start_value,
            seq.last_value,
            seq.is_called,
            None,
        )?;
        seq_checks.push(SequenceReconciliation {
            sequence_name: seq.name,
            table: None,
            column: None,
            expected_next,
            increment_by: seq.increment_by,
            target_max_value: None,
            migrated: true,
            collision_free: true,
        });
    }

    Ok(ReconciliationReport {
        passed: all_matched,
        tables: recon_tables,
        sequences: seq_checks,
    })
}

/// Resumable full-fidelity migration returning [`FullMigrationReport`] (compatibility report,
/// dependency-ordered DDL, post-load indexes, resumed identity & standalone sequences, and
/// canonical SHA-256 reconciliation).
pub async fn migrate_source_to_engine_full(
    source: &dyn SourceCatalogReader,
    session: &mut AdapterSession,
    checkpoint_path: &Path,
    batch_size: usize,
    fail_on_batch: Option<(&str, usize)>,
    execution_mode: &str,
) -> Result<FullMigrationReport, MigrateError> {
    let compat = assess_compatibility(source)?;
    if compat.overall == CompatibilityStatus::Incompatible {
        let blockers: Vec<String> = compat
            .tables
            .iter()
            .flat_map(|t| t.blockers.iter().cloned())
            .collect();
        return Err(MigrateError::Incompatible(format!(
            "source schema contains incompatible definitions: {}",
            blockers.join("; ")
        )));
    }

    let dialect = source.dialect();
    let fingerprint = schema_fingerprint_sha256(source)?;
    let table_order = topological_table_order(source)?;

    let mut ckpt = MigrationCheckpoint::load_or_new(checkpoint_path)?;
    ckpt.verify_or_bind_schema_fingerprint(&fingerprint, dialect)?;
    ckpt.phase = MigrationPhase::DataLoading;
    ckpt.save(checkpoint_path)?;

    let step = batch_size.max(1);
    let mut executed_ddl = Vec::new();

    for tbl_name in &table_order {
        let tbl = source.describe_table(tbl_name)?;
        let meta = source.table_metadata(tbl_name)?;
        ensure_target_table_exists(dialect, &tbl, &meta, session, &mut executed_ddl).await?;

        let progress = ckpt.tables.entry(tbl_name.clone()).or_default().clone();
        if !progress.completed {
            let mut offset = progress.next_offset;
            let mut batch_idx = progress.batches_done;
            let mut rows_committed = progress.rows_committed;

            loop {
                if let Some((ftbl, fbatch)) = fail_on_batch {
                    if ftbl == tbl_name && fbatch == batch_idx {
                        return Err(MigrateError::SimulatedFault {
                            table: tbl_name.clone(),
                            batch_index: batch_idx,
                        });
                    }
                }

                let batch = source.fetch_batch(tbl_name, offset, step)?;
                if batch.is_empty() {
                    if let Some(entry) = ckpt.tables.get_mut(tbl_name) {
                        entry.completed = true;
                    }
                    ckpt.save(checkpoint_path)?;
                    break;
                }

                let count = batch.len();
                let (batch_sha, _) = table_sha256(&batch);
                insert_batch_into_engine(dialect, &tbl, session, offset, &batch, true).await?;
                offset += count;
                batch_idx += 1;
                rows_committed += count;

                ckpt.tables.insert(
                    tbl_name.clone(),
                    TableProgress {
                        next_offset: offset,
                        batches_done: batch_idx,
                        rows_committed,
                        completed: false,
                        indexes_built: false,
                        sequences_migrated: false,
                        last_batch_sha256: Some(batch_sha),
                    },
                );
                ckpt.save(checkpoint_path)?;
            }
        }
    }

    // Post-load phase: build secondary indexes & resume identity/standalone sequences.
    ckpt.phase = MigrationPhase::PostLoadIndexesAndSequences;
    ckpt.save(checkpoint_path)?;

    for tbl_name in &table_order {
        let tbl = source.describe_table(tbl_name)?;
        let meta = source.table_metadata(tbl_name)?;

        let idx_done = ckpt.tables.get(tbl_name).is_some_and(|p| p.indexes_built);
        if !idx_done {
            build_post_load_indexes(&tbl, &meta, session, &mut executed_ddl).await?;
            if let Some(entry) = ckpt.tables.get_mut(tbl_name) {
                entry.indexes_built = true;
            }
            ckpt.save(checkpoint_path)?;
        }

        let seq_done = ckpt
            .tables
            .get(tbl_name)
            .is_some_and(|p| p.sequences_migrated);
        if !seq_done {
            migrate_table_identity_sequences(
                &tbl,
                &meta.identities,
                session,
                &mut ckpt,
                &mut executed_ddl,
            )
            .await?;
            if let Some(entry) = ckpt.tables.get_mut(tbl_name) {
                entry.sequences_migrated = true;
            }
            ckpt.save(checkpoint_path)?;
        }
    }

    migrate_standalone_sequences(source, session, &mut ckpt, &mut executed_ddl).await?;
    ckpt.save(checkpoint_path)?;

    let recon = reconcile_source_against_engine(source, session).await?;
    if recon.passed {
        ckpt.phase = MigrationPhase::Reconciled;
        ckpt.save(checkpoint_path)?;
    }

    let notes = vec![
        "On frozen RC5 (9e0d268418), PostgreSQL uuid maps to TEXT, json/jsonb map to JSON, and timestamptz normalizes to UTC TIMESTAMP (native UUID/JSONB/TIMESTAMPTZ OIDs live on Wave 65 Track E).".to_string(),
        "VartaDB SQL S1 supports single-column btree CREATE INDEX / CREATE UNIQUE INDEX; composite uniqueness is enforced via table-level UNIQUE (...). Composite/partial/expression/GIN CREATE INDEX statements are blocked fail-closed.".to_string(),
        "FOREIGN KEY referential actions other than NO ACTION/RESTRICT and DEFERRABLE FKs are blocked fail-closed.".to_string(),
        "Identity columns with GENERATED ALWAYS are lowered to GENERATED BY DEFAULT in RC5 to allow explicit bulk loading; target sequence `{table}_{col}_seq` is recreated after load starting strictly past MAX(col).".to_string(),
        "Reconciliation computes duplicate-sensitive SHA-256 multiset checksums over canonicalized type-tagged row encodings; read-only source access is enforced by the SourceCatalogReader trait.".to_string(),
    ];

    Ok(FullMigrationReport {
        execution_mode: execution_mode.to_string(),
        source_dialect: dialect,
        schema_fingerprint_sha256: fingerprint,
        table_order,
        compatibility: compat,
        executed_ddl,
        reconciliation: Some(recon),
        notes,
    })
}

/// Resumable real-engine migration backed by [`AdapterSession`] (`varta-core`) and on-disk
/// [`MigrationCheckpoint`].
pub async fn migrate_source_to_engine_resumable(
    source: &dyn SourceCatalogReader,
    session: &mut AdapterSession,
    checkpoint_path: &Path,
    batch_size: usize,
    fail_on_batch: Option<(&str, usize)>,
) -> Result<ReconciliationReport, MigrateError> {
    let full = migrate_source_to_engine_full(
        source,
        session,
        checkpoint_path,
        batch_size,
        fail_on_batch,
        "engine_resumable",
    )
    .await?;
    full.reconciliation
        .ok_or_else(|| MigrateError::ReconciliationMismatch("missing reconciliation report".into()))
}

/// Migrates all tables from `source` into the real `varta-core` engine via [`AdapterSession`]
/// in topological FK order, builds post-load indexes, resumes identity & standalone sequences,
/// and reconciles row counts & canonical SHA-256 checksums against the engine's committed state.
pub async fn migrate_source_to_engine(
    source: &dyn SourceCatalogReader,
    session: &mut AdapterSession,
    batch_size: usize,
) -> Result<ReconciliationReport, MigrateError> {
    let compat = assess_compatibility(source)?;
    if compat.overall == CompatibilityStatus::Incompatible {
        return Err(MigrateError::Incompatible(
            "source schema contains incompatible types".to_string(),
        ));
    }

    let dialect = source.dialect();
    let table_order = topological_table_order(source)?;
    let step = batch_size.max(1);
    let mut executed_ddl = Vec::new();
    let mut scratch_ckpt = MigrationCheckpoint::default();

    for tbl_name in &table_order {
        let tbl = source.describe_table(tbl_name)?;
        let meta = source.table_metadata(tbl_name)?;
        let ddl = build_varta_create_table_sql_with_metadata(dialect, &tbl, &meta)?;
        session
            .execute_sql(&ddl, Params::new())
            .await
            .map_err(|e| MigrateError::Target(e.to_string()))?;
        executed_ddl.push(ddl);

        let total = source.count_rows(tbl_name)?;
        let mut offset = 0usize;

        while offset < total {
            let batch = source.fetch_batch(tbl_name, offset, step)?;
            if batch.is_empty() {
                break;
            }
            let count = batch.len();
            insert_batch_into_engine(dialect, &tbl, session, offset, &batch, false).await?;
            offset += count;
        }
    }

    for tbl_name in &table_order {
        let tbl = source.describe_table(tbl_name)?;
        let meta = source.table_metadata(tbl_name)?;
        build_post_load_indexes(&tbl, &meta, session, &mut executed_ddl).await?;
        migrate_table_identity_sequences(
            &tbl,
            &meta.identities,
            session,
            &mut scratch_ckpt,
            &mut executed_ddl,
        )
        .await?;
    }
    migrate_standalone_sequences(source, session, &mut scratch_ckpt, &mut executed_ddl).await?;

    reconcile_source_against_engine(source, session).await
}

/// Configuration for preparing a cutover backed by a real encrypted `VDBK v2` snapshot.
pub struct PitrCutoverConfig<'a> {
    pub cutover_id: &'a str,
    pub source_endpoint: &'a str,
    pub target_endpoint: &'a str,
    pub checkpoint_path: &'a Path,
    pub pre_cutover_backup_dir: &'a Path,
    pub manifest_path: &'a Path,
    pub backup_key: &'a EncryptionKey,
}

impl std::fmt::Debug for PitrCutoverConfig<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PitrCutoverConfig")
            .field("cutover_id", &self.cutover_id)
            .field("source_endpoint", &self.source_endpoint)
            .field("target_endpoint", &self.target_endpoint)
            .field("checkpoint_path", &self.checkpoint_path)
            .field("pre_cutover_backup_dir", &self.pre_cutover_backup_dir)
            .field("manifest_path", &self.manifest_path)
            .field("backup_key", &"[REDACTED]")
            .finish()
    }
}

/// Configuration for rollback using `restore_pitr_to_commit_seq` with explicit post-cutover
/// transaction disposition.
pub struct PitrRollbackConfig<'a> {
    pub manifest_path: &'a Path,
    pub target_db_dir: &'a Path,
    pub forensic_backup_dir: Option<&'a Path>,
    pub pitr_restore_dir: &'a Path,
    pub pitr_restore_source: PitrRestoreSource,
    pub backup_key: &'a EncryptionKey,
    pub restore_key: &'a EncryptionKey,
    pub reason: &'a str,
}

impl std::fmt::Debug for PitrRollbackConfig<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PitrRollbackConfig")
            .field("manifest_path", &self.manifest_path)
            .field("target_db_dir", &self.target_db_dir)
            .field("forensic_backup_dir", &self.forensic_backup_dir)
            .field("pitr_restore_dir", &self.pitr_restore_dir)
            .field("pitr_restore_source", &self.pitr_restore_source)
            .field("backup_key", &"[REDACTED]")
            .field("restore_key", &"[REDACTED]")
            .field("reason", &self.reason)
            .finish()
    }
}

/// Verified outcome of [`execute_rollback_with_pitr`].
#[derive(Debug, Clone)]
pub struct PitrRollbackResult {
    pub manifest: CutoverManifest,
    pub restored_commit_seq: u64,
    pub pitr_source_dir: String,
}

fn read_and_hash_vdbk_manifest(backup_dir: &Path) -> Result<String, MigrateError> {
    let manifest_path = backup_dir.join("manifest.vdb");
    let bytes = std::fs::read(&manifest_path).map_err(|e| {
        MigrateError::Cutover(format!(
            "failed to read VDBK v2 manifest '{}': {e}",
            manifest_path.display()
        ))
    })?;
    if bytes.is_empty() {
        return Err(MigrateError::Cutover(format!(
            "VDBK v2 manifest '{}' is empty",
            manifest_path.display()
        )));
    }
    Ok(sha256_hex(&bytes))
}

/// Prepares a cutover manifest after creating and verifying a real encrypted `VDBK v2` snapshot
/// on the live `varta-core` engine (replacing JSON-only `prepare_cutover`).
pub async fn prepare_cutover_with_vdbk_backup(
    session: &AdapterSession,
    cfg: PitrCutoverConfig<'_>,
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

    let vdbk_dir = cfg.pre_cutover_backup_dir.join("vdbk_v2");
    if vdbk_dir.join("manifest.vdb").exists() {
        return Err(MigrateError::Cutover(format!(
            "VDBK v2 backup destination '{}' already contains manifest.vdb",
            vdbk_dir.display()
        )));
    }

    let observed_seq = session.metrics().latest_commit_seq;
    let backup_outcome = session
        .backup_outcome(&vdbk_dir, Some(cfg.backup_key.clone()), false)
        .await
        .map_err(|e| MigrateError::Cutover(format!("encrypted VDBK v2 backup failed: {e}")))?;
    if !backup_outcome.commit_seq_verified {
        return Err(MigrateError::Cutover(
            "VDBK v2 pre-cutover backup lacks verified checkpoint_commit_seq metadata (commit_seq_verified=false); failing closed".to_string(),
        ));
    }
    let backup_commit_seq = backup_outcome.commit_seq;
    if backup_commit_seq < observed_seq {
        return Err(MigrateError::Cutover(format!(
            "VDBK v2 backup commit_seq {backup_commit_seq} regressed behind observed {observed_seq}"
        )));
    }
    let manifest_sha = read_and_hash_vdbk_manifest(&vdbk_dir)?;

    let mut manifest = prepare_cutover(
        cfg.cutover_id,
        cfg.source_endpoint,
        cfg.target_endpoint,
        cfg.checkpoint_path,
        cfg.pre_cutover_backup_dir,
        cfg.manifest_path,
        reconciliation,
    )?;
    manifest.pre_cutover_seq = Some(backup_commit_seq);
    manifest.pre_cutover_checkpoint_commit_seq = backup_outcome.checkpoint_commit_seq;
    manifest.pre_cutover_wal_seq = Some(backup_outcome.wal_seq);
    manifest.pre_cutover_commit_seq_verified = Some(backup_outcome.commit_seq_verified);
    manifest.pre_cutover_frames_copied = Some(backup_outcome.frames_copied);
    manifest.rollback_target_commit_seq = Some(backup_commit_seq);
    manifest.vdbk_v2_backup_dir = Some(vdbk_dir.display().to_string());
    manifest.vdbk_v2_manifest_sha256 = Some(manifest_sha);
    manifest.vdbk_v2_backup_verified = true;
    manifest.production_migration_authorization = PRODUCTION_MIGRATION_STATUS.to_string();
    manifest.sessions_management_status = SESSIONS_MANAGEMENT_STATUS.to_string();
    atomic_write_json_fsync(cfg.manifest_path, &manifest)?;
    Ok(manifest)
}

/// Rolls routing back to the untouched source after verifying the pre-cutover `VDBK v2` manifest,
/// recording explicit post-cutover transaction disposition, and restoring an encrypted target
/// directory to exact `pre_cutover_seq` via `restore_pitr_to_commit_seq`.
pub async fn execute_rollback_with_pitr(
    session: &AdapterSession,
    cfg: PitrRollbackConfig<'_>,
    current_source_check: &ReconciliationReport,
) -> Result<PitrRollbackResult, MigrateError> {
    let bytes = std::fs::read(cfg.manifest_path)?;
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
    if !manifest.vdbk_v2_backup_verified {
        return Err(MigrateError::Cutover(
            "cannot execute PITR rollback: pre-cutover VDBK v2 backup was not verified".to_string(),
        ));
    }
    let pre_cutover_seq = manifest.pre_cutover_seq.ok_or_else(|| {
        MigrateError::Cutover(
            "cannot execute PITR rollback: manifest missing pre_cutover_seq".to_string(),
        )
    })?;
    let pre_vdbk_dir_str = manifest.vdbk_v2_backup_dir.clone().ok_or_else(|| {
        MigrateError::Cutover(
            "cannot execute PITR rollback: manifest missing vdbk_v2_backup_dir".to_string(),
        )
    })?;
    let expected_manifest_sha = manifest.vdbk_v2_manifest_sha256.clone().ok_or_else(|| {
        MigrateError::Cutover(
            "cannot execute PITR rollback: manifest missing vdbk_v2_manifest_sha256".to_string(),
        )
    })?;
    let pre_vdbk_dir = std::path::PathBuf::from(&pre_vdbk_dir_str);
    let actual_manifest_sha = read_and_hash_vdbk_manifest(&pre_vdbk_dir)?;
    if actual_manifest_sha != expected_manifest_sha {
        return Err(MigrateError::Cutover(format!(
            "pre-cutover VDBK v2 manifest tampered: expected={expected_manifest_sha}, actual={actual_manifest_sha}"
        )));
    }

    // Fail closed if source changed relative to pre-cutover snapshot before touching target/backups.
    let deltas = verify_source_untouched_and_compute_deltas(&manifest, current_source_check)?;

    let post_cutover_commit_seq = session.metrics().latest_commit_seq;
    if post_cutover_commit_seq < pre_cutover_seq {
        return Err(MigrateError::Cutover(format!(
            "post-cutover commit_seq {post_cutover_commit_seq} regressed behind pre_cutover_seq {pre_cutover_seq}"
        )));
    }

    let mut forensic_meta: Option<(u64, bool, u64)> = None;
    let disposition = if post_cutover_commit_seq == pre_cutover_seq && deltas.is_empty() {
        PostCutoverTxnDisposition::NoneCommitted
    } else if let Some(forensic_dir) = cfg.forensic_backup_dir {
        if forensic_dir.join("manifest.vdb").exists() {
            return Err(MigrateError::Cutover(format!(
                "forensic VDBK v2 destination '{}' already contains manifest.vdb",
                forensic_dir.display()
            )));
        }
        let forensic_outcome = session
            .backup_outcome(forensic_dir, Some(cfg.backup_key.clone()), false)
            .await
            .map_err(|e| MigrateError::Cutover(format!("forensic VDBK v2 backup failed: {e}")))?;
        if !forensic_outcome.commit_seq_verified {
            return Err(MigrateError::Cutover(
                "forensic VDBK v2 backup lacks verified checkpoint_commit_seq metadata (commit_seq_verified=false); failing closed".to_string(),
            ));
        }
        if forensic_outcome.commit_seq < pre_cutover_seq {
            return Err(MigrateError::Cutover(format!(
                "forensic VDBK v2 backup commit_seq {} regressed behind pre_cutover_seq {pre_cutover_seq}",
                forensic_outcome.commit_seq
            )));
        }
        let forensic_seq = forensic_outcome.commit_seq;
        forensic_meta = Some((
            forensic_outcome.wal_seq,
            forensic_outcome.commit_seq_verified,
            forensic_outcome.frames_copied,
        ));
        let forensic_sha = read_and_hash_vdbk_manifest(forensic_dir)?;
        PostCutoverTxnDisposition::IsolatedToForensicVdbkBackup {
            forensic_backup_dir: forensic_dir.display().to_string(),
            forensic_backup_commit_seq: forensic_seq,
            forensic_manifest_sha256: forensic_sha,
        }
    } else {
        PostCutoverTxnDisposition::QuarantinedInTargetDir {
            target_dir: cfg.target_db_dir.display().to_string(),
            observed_post_cutover_seq: post_cutover_commit_seq,
            delta_rows_by_table: deltas.clone(),
        }
    };

    let pitr_source_dir = match cfg.pitr_restore_source {
        PitrRestoreSource::PreCutoverVdbkBackup => pre_vdbk_dir,
        PitrRestoreSource::ForensicVdbkBackup => match &disposition {
            PostCutoverTxnDisposition::IsolatedToForensicVdbkBackup {
                forensic_backup_dir,
                ..
            } => std::path::PathBuf::from(forensic_backup_dir),
            _ => {
                return Err(MigrateError::Cutover(
                    "ForensicVdbkBackup PITR restore requested without a forensic VDBK v2 backup"
                        .to_string(),
                ));
            }
        },
    };

    let restored_seq = restore_pitr_to_commit_seq(
        &pitr_source_dir,
        cfg.pitr_restore_dir,
        Some(cfg.backup_key),
        Some(cfg.restore_key),
        pre_cutover_seq,
        false,
    )
    .map_err(|e| MigrateError::Cutover(format!("restore_pitr_to_commit_seq failed: {e}")))?;
    if restored_seq != pre_cutover_seq {
        return Err(MigrateError::Cutover(format!(
            "PITR restore returned commit_seq {restored_seq}, expected pre_cutover_seq {pre_cutover_seq}"
        )));
    }

    manifest.state = CutoverState::RolledBack;
    manifest.active_write_endpoint = manifest.source_endpoint.clone();
    manifest.post_cutover_delta_tables = deltas;
    manifest.rollback_reason = Some(cfg.reason.to_string());
    manifest.source_verified_untouched_on_rollback = true;
    manifest.post_cutover_commit_seq = Some(post_cutover_commit_seq);
    manifest.rollback_target_commit_seq = Some(pre_cutover_seq);
    if let Some((f_ws, f_ver, f_frames)) = forensic_meta {
        manifest.forensic_wal_seq = Some(f_ws);
        manifest.forensic_commit_seq_verified = Some(f_ver);
        manifest.forensic_frames_copied = Some(f_frames);
    }
    manifest.post_cutover_txns_preserved_or_isolated = Some(disposition);
    manifest.pitr_restore_verified = true;
    manifest.pitr_restored_commit_seq = Some(restored_seq);
    manifest.pitr_restore_dir = Some(cfg.pitr_restore_dir.display().to_string());
    manifest.production_migration_authorization = PRODUCTION_MIGRATION_STATUS.to_string();
    manifest.sessions_management_status = SESSIONS_MANAGEMENT_STATUS.to_string();
    atomic_write_json_fsync(cfg.manifest_path, &manifest)?;

    Ok(PitrRollbackResult {
        manifest,
        restored_commit_seq: restored_seq,
        pitr_source_dir: pitr_source_dir.display().to_string(),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use varta_engine_adapter::{
        Credentials, EncryptionKey, ExperimentalEngineAdapter, SecretString,
    };

    use super::*;
    use crate::pipeline::SyntheticPgSource;
    use crate::schema::PgColumn;

    #[tokio::test]
    async fn migrate_and_reconcile_against_real_varta_core_engine() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x42; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("mig-pass".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");
        let mut sess = adapter
            .open_session(
                Credentials {
                    username: "owner".to_string(),
                    password: pass,
                },
                None,
                None,
            )
            .await
            .expect("session");

        let mut src = SyntheticPgSource::new();
        let tbl = PgTable {
            schema: "public".to_string(),
            name: "customers".to_string(),
            has_triggers: false,
            columns: vec![
                PgColumn {
                    name: "id".to_string(),
                    pg_type: "int8".to_string(),
                    nullable: false,
                    is_primary_key: true,
                },
                PgColumn {
                    name: "email".to_string(),
                    pg_type: "varchar(128)".to_string(),
                    nullable: false,
                    is_primary_key: false,
                },
            ],
        };
        let rows = (1..=6)
            .map(|i| {
                let mut r = LogicalRow::new();
                r.insert("id".to_string(), CellValue::Int(i));
                r.insert(
                    "email".to_string(),
                    CellValue::Text(format!("c{i}@varta.db")),
                );
                r
            })
            .collect();
        src.add_table(tbl, rows);

        let report = migrate_source_to_engine(&src, &mut sess, 2)
            .await
            .expect("migrate");
        assert!(report.passed);
        assert_eq!(report.tables[0].source_rows, 6);
        assert_eq!(report.tables[0].target_rows, 6);
        assert_eq!(
            report.tables[0].source_sha256,
            report.tables[0].target_sha256
        );
        assert_eq!(report.tables[0].source_sha256.len(), 64);
    }
}
