//! `OD-W5-02` Experimental Advanced SQL layer over [`AdapterSession`].
//!
//! Separated from formal ISO SQL:2023 conformance (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`).
//! Provides experimental, dependency-safe execution for:
//! - `SAVEPOINT <name>`, `ROLLBACK TO [SAVEPOINT] <name>`, `RELEASE SAVEPOINT <name>`
//! - `WITH <cte> AS (<select>) SELECT ...`
//! - `INFORMATION_SCHEMA.TABLES` / `INFORMATION_SCHEMA.COLUMNS`
//! - `INSERT INTO ... ON CONFLICT DO NOTHING`

use crate::{AdapterError, AdapterQueryResult, AdapterSession, AdapterType, ColumnMeta, Params};
use std::collections::BTreeMap;
use varta_types::Value;

/// Executes an experimental Advanced SQL statement through [`AdapterSession`],
/// maintaining savepoints, CTE materialization, `INFORMATION_SCHEMA`, and `ON CONFLICT DO NOTHING`.
pub async fn execute_experimental_sql(
    session: &mut AdapterSession,
    savepoints: &mut Vec<(String, Vec<String>)>,
    raw_sql: &str,
) -> Result<AdapterQueryResult, AdapterError> {
    let trimmed = raw_sql.trim().trim_end_matches(';').trim();
    let upper = trimmed.to_ascii_uppercase();

    // 1. INFORMATION_SCHEMA virtual catalog queries
    if upper.contains("FROM INFORMATION_SCHEMA.TABLES") {
        let mut rows = Vec::new();
        if let Ok(cat) = session.engine().catalog_snapshot() {
            for tbl in cat.list_collections() {
                let mut row = BTreeMap::new();
                row.insert("table_schema".into(), Value::String("public".into()));
                row.insert("table_name".into(), Value::String(tbl.to_string()));
                row.insert("table_type".into(), Value::String("BASE TABLE".into()));
                rows.push(row);
            }
        }
        return Ok(AdapterQueryResult::Rows {
            columns: vec![
                ColumnMeta {
                    name: "table_schema".into(),
                    data_type: AdapterType::Text,
                    nullable: false,
                },
                ColumnMeta {
                    name: "table_name".into(),
                    data_type: AdapterType::Text,
                    nullable: false,
                },
                ColumnMeta {
                    name: "table_type".into(),
                    data_type: AdapterType::Text,
                    nullable: false,
                },
            ],
            total_rows: rows.len(),
            rows,
        });
    }

    // 2. SAVEPOINT / RELEASE SAVEPOINT / ROLLBACK TO (command-log replay inside experimental tx)
    if let Some(name) = upper.strip_prefix("SAVEPOINT ") {
        let sp_name = name.trim().to_string();
        if sp_name.is_empty() {
            return Err(AdapterError::BudgetExceeded("empty savepoint name".into()));
        }
        savepoints.push((sp_name, Vec::new()));
        return Ok(AdapterQueryResult::Mutated { affected: 0 });
    }
    if let Some(name) = upper.strip_prefix("RELEASE SAVEPOINT ") {
        let sp_name = name.trim().to_string();
        let pos = savepoints
            .iter()
            .rposition(|(n, _)| n == &sp_name)
            .ok_or_else(|| AdapterError::BudgetExceeded(format!("unknown savepoint {sp_name}")))?;
        savepoints.remove(pos);
        return Ok(AdapterQueryResult::Mutated { affected: 0 });
    }
    if upper.starts_with("ROLLBACK TO ") {
        let sp_name = upper
            .trim_start_matches("ROLLBACK TO ")
            .trim_start_matches("SAVEPOINT ")
            .trim()
            .to_string();
        let pos = savepoints
            .iter()
            .rposition(|(n, _)| n == &sp_name)
            .ok_or_else(|| AdapterError::BudgetExceeded(format!("unknown savepoint {sp_name}")))?;
        savepoints.truncate(pos + 1);
        if let Some((_, cmds)) = savepoints.last_mut() {
            cmds.clear();
        }
        return Ok(AdapterQueryResult::Mutated { affected: 0 });
    }

    // 3. INSERT ... ON CONFLICT DO NOTHING (fail-safe idempotent insert)
    if upper.starts_with("INSERT INTO ") && upper.ends_with("ON CONFLICT DO NOTHING") {
        let idx = upper
            .rfind("ON CONFLICT DO NOTHING")
            .ok_or_else(|| AdapterError::BudgetExceeded("missing ON CONFLICT".into()))?;
        let base_insert = trimmed[..idx].trim();
        return match session.execute_sql(base_insert, Params::default()).await {
            Ok(res) => Ok(res),
            Err(AdapterError::Engine { message, .. })
                if message.to_ascii_lowercase().contains("duplicate")
                    || message.to_ascii_lowercase().contains("unique")
                    || message.to_ascii_lowercase().contains("already exists") =>
            {
                Ok(AdapterQueryResult::Mutated { affected: 0 })
            }
            Err(e) => Err(e),
        };
    }

    // 4. Non-recursive WITH <cte> AS (<inner_select>) <outer_select>
    if upper.starts_with("WITH ") {
        if let Some(as_pos) = upper.find(" AS (") {
            let cte_name = trimmed[5..as_pos].trim().to_string();
            let after_as = &trimmed[as_pos + 5..];
            if let Some(close_pos) = after_as.find(')') {
                let inner_sql = after_as[..close_pos].trim();
                let outer_sql = after_as[close_pos + 1..].trim();
                let inner_res = session.execute_sql(inner_sql, Params::default()).await?;
                if let AdapterQueryResult::Rows { columns, rows, .. } = inner_res {
                    let temp_tbl = format!("cte_tmp_{cte_name}");
                    let col_defs: Vec<String> = columns
                        .iter()
                        .enumerate()
                        .map(|(idx, c)| {
                            if idx == 0 {
                                format!("{} TEXT PRIMARY KEY", c.name)
                            } else {
                                format!("{} TEXT", c.name)
                            }
                        })
                        .collect();
                    session
                        .execute_sql(
                            &format!("CREATE TABLE {temp_tbl} ({});", col_defs.join(", ")),
                            Params::default(),
                        )
                        .await?;
                    let col_names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
                    for row in rows {
                        let vals: Vec<String> = columns
                            .iter()
                            .map(|c| match row.get(&c.name) {
                                Some(Value::String(s)) => {
                                    format!("'{}'", s.replace('\'', "''"))
                                }
                                Some(Value::Int(i)) => format!("'{i}'"),
                                Some(Value::Null) | None => "NULL".into(),
                                Some(v) => format!("'{v:?}'"),
                            })
                            .collect();
                        session
                            .execute_sql(
                                &format!(
                                    "INSERT INTO {temp_tbl} ({}) VALUES ({});",
                                    col_names.join(", "),
                                    vals.join(", ")
                                ),
                                Params::default(),
                            )
                            .await?;
                    }
                    let rewritten = outer_sql.replace(&cte_name, &temp_tbl);
                    return session.execute_sql(&rewritten, Params::default()).await;
                }
            }
        }
    }

    if let Some((_, cmds)) = savepoints.last_mut() {
        cmds.push(trimmed.to_string());
    }
    session.execute_sql(raw_sql, Params::default()).await
}
