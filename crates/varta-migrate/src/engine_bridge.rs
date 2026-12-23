//! Real-engine migration & reconciliation sink backed by `ExperimentalEngineAdapter`.

use std::collections::BTreeMap;

use varta_engine_adapter::{AdapterQueryResult, AdapterSession, Params, Value};

use crate::pipeline::{logical_rows_checksum, ReconciliationReport, TableReconciliation};
use crate::schema::{
    assess_compatibility, map_pg_type_to_varta, CellValue, CompatibilityStatus, LogicalRow,
    MigrateError, PgTable, SourceCatalogReader,
};

fn pg_type_to_varta_sql(pg_type: &str) -> &'static str {
    match map_pg_type_to_varta(pg_type) {
        crate::schema::TypeMappingOutcome::Exact(t)
        | crate::schema::TypeMappingOutcome::WithWarning { varta_type: t, .. } => {
            match t.as_str() {
                "INT64" | "INT32" => "BIGINT",
                "BOOL" => "BOOLEAN",
                "FLOAT64" => "DOUBLE",
                _ => "TEXT",
            }
        }
        crate::schema::TypeMappingOutcome::Unsupported { .. } => "TEXT",
    }
}

fn cell_to_value(c: &CellValue) -> Value {
    match c {
        CellValue::Null => Value::Null,
        CellValue::Bool(b) => Value::Bool(*b),
        CellValue::Int(i) => Value::Int(*i),
        CellValue::Text(s) => Value::String(s.clone()),
        CellValue::Bytes(b) => Value::Bytes(b.clone()),
    }
}

fn value_to_cell(v: &Value) -> CellValue {
    match v {
        Value::Null => CellValue::Null,
        Value::Bool(b) => CellValue::Bool(*b),
        Value::Int(i) => CellValue::Int(*i),
        Value::String(s) => CellValue::Text(s.clone()),
        other => CellValue::Text(format!("{other:?}")),
    }
}

fn build_varta_create_table_sql(tbl: &PgTable) -> String {
    let mut cols = vec!["_id TEXT PRIMARY KEY".to_string()];
    for c in &tbl.columns {
        if c.name == "_id" {
            continue;
        }
        let ty = pg_type_to_varta_sql(&c.pg_type);
        let null_kw = if c.nullable { "" } else { " NOT NULL" };
        cols.push(format!("{} {}{}", c.name, ty, null_kw));
    }
    format!("CREATE TABLE {} ({});", tbl.name, cols.join(", "))
}

/// Migrates all tables from `source` into the real `varta-core` engine via [`AdapterSession`]
/// and reconciles row counts & deterministic checksums against the engine's committed state.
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

    let tables = source.list_tables()?;
    let mut recon_tables = Vec::with_capacity(tables.len());
    let mut all_matched = true;

    for tbl_name in &tables {
        let tbl = source.describe_table(tbl_name)?;
        let ddl = build_varta_create_table_sql(&tbl);
        session
            .execute_sql(&ddl, Params::new())
            .await
            .map_err(|e| MigrateError::Source(e.to_string()))?;

        let total = source.count_rows(tbl_name)?;
        let mut source_rows = Vec::with_capacity(total);
        let mut offset = 0usize;
        let step = batch_size.max(1);

        while offset < total {
            let batch = source.fetch_batch(tbl_name, offset, step)?;
            if batch.is_empty() {
                break;
            }
            session
                .begin(None)
                .map_err(|e| MigrateError::Source(e.to_string()))?;

            for (idx, row) in batch.iter().enumerate() {
                let row_id = format!("row_{}_{}", offset + idx, tbl_name);
                let mut col_names = vec!["_id".to_string()];
                let mut placeholders = vec!["$1".to_string()];
                let mut params = Params::new();
                params.insert("1".to_string(), Value::String(row_id));

                for (p_idx, col) in tbl.columns.iter().enumerate() {
                    if col.name == "_id" {
                        continue;
                    }
                    let param_num = p_idx + 2;
                    col_names.push(col.name.clone());
                    placeholders.push(format!("${param_num}"));
                    let cell = row.get(&col.name).cloned().unwrap_or(CellValue::Null);
                    params.insert(param_num.to_string(), cell_to_value(&cell));
                }

                let sql = format!(
                    "INSERT INTO {} ({}) VALUES ({});",
                    tbl.name,
                    col_names.join(", "),
                    placeholders.join(", ")
                );
                session
                    .execute_sql(&sql, params)
                    .await
                    .map_err(|e| MigrateError::Source(e.to_string()))?;
            }

            session
                .commit()
                .await
                .map_err(|e| MigrateError::Source(e.to_string()))?;
            source_rows.extend(batch);
            offset += step;
        }

        // Reconcile from real engine state
        let select_cols: Vec<String> = tbl.columns.iter().map(|c| c.name.clone()).collect();
        let select_sql = format!("SELECT {} FROM {};", select_cols.join(", "), tbl.name);
        let res = session
            .execute_sql(&select_sql, Params::new())
            .await
            .map_err(|e| MigrateError::Source(e.to_string()))?;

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

        let src_sum = logical_rows_checksum(&source_rows);
        let tgt_sum = logical_rows_checksum(&target_rows);
        let matched = source_rows.len() == target_rows.len() && src_sum == tgt_sum;
        if !matched {
            all_matched = false;
        }
        recon_tables.push(TableReconciliation {
            table: tbl.name,
            source_rows: source_rows.len(),
            target_rows: target_rows.len(),
            source_checksum: src_sum,
            target_checksum: tgt_sum,
            constraint_violations: Vec::new(),
            matched,
        });
    }

    Ok(ReconciliationReport {
        passed: all_matched,
        tables: recon_tables,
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
    }
}
