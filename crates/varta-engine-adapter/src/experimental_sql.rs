//! `OD-W5-02` Experimental Advanced SQL layer over [`AdapterSession`].
//!
//! Separated from formal ISO SQL:2023 conformance (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`).
//! Provides experimental, dependency-safe execution for:
//! - Nested `SAVEPOINT <name>`, `ROLLBACK TO [SAVEPOINT] <name>`, `RELEASE SAVEPOINT <name>`
//! - `WITH <cte> AS (<select>) SELECT ...`
//! - `INFORMATION_SCHEMA.TABLES` / `INFORMATION_SCHEMA.COLUMNS`
//! - `INSERT INTO ... ON CONFLICT DO NOTHING` / `ON CONFLICT (...) DO UPDATE SET ...`
//! - `IN (SELECT ...)` / `NOT IN (SELECT ...)` subqueries

use crate::{
    AdapterError, AdapterQueryResult, AdapterSession, AdapterType, ColumnMeta, Params, TxState,
};
use std::collections::BTreeMap;
use varta_security::Permission;
use varta_types::Value;

fn format_sql_literal(val: &Value) -> String {
    match val {
        Value::String(s) => format!("'{}'", s.replace('\'', "''")),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.get().to_string(),
        Value::Bool(b) => {
            if *b {
                "TRUE".to_string()
            } else {
                "FALSE".to_string()
            }
        }
        Value::Null => "NULL".to_string(),
        other => format!("'{}'", format!("{other:?}").replace('\'', "''")),
    }
}

fn find_matching_paren(s: &str, open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_single_quote = false;
    let bytes = s.as_bytes();
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' {
            if in_single_quote && bytes.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            in_single_quote = !in_single_quote;
        } else if !in_single_quote {
            if b == b'(' {
                depth += 1;
            } else if b == b')' {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

fn split_csv_respecting_quotes(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            cur.push(c);
            if in_quote && chars.peek() == Some(&'\'') {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else {
                in_quote = !in_quote;
            }
        } else if c == ',' && !in_quote {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn replace_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    let h_upper = haystack.to_ascii_uppercase();
    let n_upper = needle.to_ascii_uppercase();
    let mut out = String::with_capacity(haystack.len());
    let mut last = 0usize;
    while let Some(rel) = h_upper[last..].find(&n_upper) {
        let idx = last + rel;
        out.push_str(&haystack[last..idx]);
        out.push_str(replacement);
        last = idx + needle.len();
    }
    out.push_str(&haystack[last..]);
    out
}

/// Executes an experimental Advanced SQL statement through [`AdapterSession`],
/// maintaining nested savepoints, CTE materialization, `INFORMATION_SCHEMA`,
/// `ON CONFLICT DO NOTHING` / `DO UPDATE`, and `IN (SELECT ...)` subqueries.
pub fn execute_experimental_sql<'a>(
    session: &'a mut AdapterSession,
    savepoints: &'a mut Vec<(String, Vec<String>)>,
    raw_sql: &'a str,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<AdapterQueryResult, AdapterError>> + Send + 'a>,
> {
    Box::pin(async move {
        let trimmed = raw_sql.trim().trim_end_matches(';').trim();
        let upper = trimmed.to_ascii_uppercase();

        // 1. INFORMATION_SCHEMA virtual catalog queries (with RBAC check)
        if upper.contains("FROM INFORMATION_SCHEMA.TABLES") {
            let is_admin = session.principal().has_permission(Permission::Admin, "*");
            let mut rows = Vec::new();
            if let Ok(cat) = session.engine().catalog_snapshot() {
                for tbl in cat.list_collections() {
                    if !is_admin && !session.principal().has_permission(Permission::Read, tbl) {
                        continue;
                    }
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

        if upper.contains("FROM INFORMATION_SCHEMA.COLUMNS") {
            let is_admin = session.principal().has_permission(Permission::Admin, "*");
            let table_filter = upper.find("TABLE_NAME =").and_then(|idx| {
                let rest = trimmed[idx + "TABLE_NAME =".len()..].trim();
                rest.strip_prefix('\'')
                    .and_then(|s| s.split('\'').next())
                    .map(str::to_string)
            });

            let mut rows = Vec::new();
            if let Ok(cat) = session.engine().catalog_snapshot() {
                for tbl in cat.list_collections() {
                    if let Some(ref f) = table_filter {
                        if tbl != f {
                            continue;
                        }
                    }
                    if !is_admin && !session.principal().has_permission(Permission::Read, tbl) {
                        continue;
                    }
                    let Ok(coll) = cat.get_collection(tbl) else {
                        continue;
                    };
                    let mut id_row = BTreeMap::new();
                    id_row.insert("table_schema".into(), Value::String("public".into()));
                    id_row.insert("table_name".into(), Value::String(coll.name.clone()));
                    id_row.insert("column_name".into(), Value::String("_id".into()));
                    id_row.insert("ordinal_position".into(), Value::Int(1));
                    id_row.insert("is_nullable".into(), Value::String("NO".into()));
                    id_row.insert("data_type".into(), Value::String("TEXT".into()));
                    rows.push(id_row);

                    if let Some(ref schema) = coll.schema {
                        for (ordinal, (field_name, def)) in (2i64..).zip(schema.fields.iter()) {
                            let mut col_row = BTreeMap::new();
                            col_row.insert("table_schema".into(), Value::String("public".into()));
                            col_row.insert("table_name".into(), Value::String(coll.name.clone()));
                            col_row.insert("column_name".into(), Value::String(field_name.clone()));
                            col_row.insert("ordinal_position".into(), Value::Int(ordinal));
                            col_row.insert(
                                "is_nullable".into(),
                                Value::String(if def.nullable { "YES" } else { "NO" }.to_string()),
                            );
                            col_row.insert(
                                "data_type".into(),
                                Value::String(format!("{:?}", def.field_type).to_ascii_uppercase()),
                            );
                            rows.push(col_row);
                        }
                    }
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
                        name: "column_name".into(),
                        data_type: AdapterType::Text,
                        nullable: false,
                    },
                    ColumnMeta {
                        name: "ordinal_position".into(),
                        data_type: AdapterType::Int64,
                        nullable: false,
                    },
                    ColumnMeta {
                        name: "is_nullable".into(),
                        data_type: AdapterType::Text,
                        nullable: false,
                    },
                    ColumnMeta {
                        name: "data_type".into(),
                        data_type: AdapterType::Text,
                        nullable: false,
                    },
                ],
                total_rows: rows.len(),
                rows,
            });
        }

        // 2. Nested SAVEPOINT / RELEASE SAVEPOINT / ROLLBACK TO (with real tx rollback + replay)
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
                .ok_or_else(|| {
                    AdapterError::BudgetExceeded(format!("unknown savepoint {sp_name}"))
                })?;
            let released: Vec<String> =
                savepoints.drain(pos..).flat_map(|(_, cmds)| cmds).collect();
            if let Some((_, parent_cmds)) = savepoints.last_mut() {
                parent_cmds.extend(released);
            }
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
                .ok_or_else(|| {
                    AdapterError::BudgetExceeded(format!("unknown savepoint {sp_name}"))
                })?;

            if session.tx_state() == TxState::InTransaction {
                session.rollback()?;
                session.begin(None)?;
                let replay_cmds: Vec<String> = savepoints[..pos]
                    .iter()
                    .flat_map(|(_, cmds)| cmds.iter().cloned())
                    .collect();
                for cmd in replay_cmds {
                    session.execute_sql(&cmd, Params::default()).await?;
                }
            }
            savepoints.truncate(pos + 1);
            if let Some((_, cmds)) = savepoints.last_mut() {
                cmds.clear();
            }
            return Ok(AdapterQueryResult::Mutated { affected: 0 });
        }

        // 3. INSERT ... ON CONFLICT DO NOTHING / DO UPDATE SET ...
        if upper.starts_with("INSERT INTO ") && upper.contains(" ON CONFLICT") {
            if upper.ends_with("ON CONFLICT DO NOTHING") {
                let idx = upper
                    .rfind("ON CONFLICT DO NOTHING")
                    .ok_or_else(|| AdapterError::BudgetExceeded("missing ON CONFLICT".into()))?;
                let base_insert = trimmed[..idx].trim();
                let res = match session.execute_sql(base_insert, Params::default()).await {
                    Ok(res) => {
                        if let Some((_, cmds)) = savepoints.last_mut() {
                            cmds.push(base_insert.to_string());
                        }
                        Ok(res)
                    }
                    Err(AdapterError::Engine { message, .. })
                        if message.to_ascii_lowercase().contains("duplicate")
                            || message.to_ascii_lowercase().contains("unique")
                            || message.to_ascii_lowercase().contains("already exists") =>
                    {
                        Ok(AdapterQueryResult::Mutated { affected: 0 })
                    }
                    Err(e) => Err(e),
                };
                return res;
            }

            if let Some(oc_idx) = upper.rfind(" ON CONFLICT") {
                if let Some(du_rel) = upper[oc_idx..].find("DO UPDATE SET ") {
                    let base_insert = trimmed[..oc_idx].trim();
                    let conflict_clause =
                        trimmed[oc_idx + " ON CONFLICT".len()..oc_idx + du_rel].trim();
                    let set_clause = trimmed[oc_idx + du_rel + "DO UPDATE SET ".len()..].trim();

                    return match session.execute_sql(base_insert, Params::default()).await {
                        Ok(res) => {
                            if let Some((_, cmds)) = savepoints.last_mut() {
                                cmds.push(base_insert.to_string());
                            }
                            Ok(res)
                        }
                        Err(AdapterError::Engine { message, .. })
                            if message.to_ascii_lowercase().contains("duplicate")
                                || message.to_ascii_lowercase().contains("unique")
                                || message.to_ascii_lowercase().contains("already exists") =>
                        {
                            // Parse INSERT INTO <table> (<cols>) VALUES (<vals>)
                            let ins_upper = base_insert.to_ascii_uppercase();
                            let vals_idx = ins_upper.find("VALUES").ok_or_else(|| {
                                AdapterError::BudgetExceeded("missing VALUES in ON CONFLICT".into())
                            })?;
                            let head = base_insert["INSERT INTO ".len()..vals_idx].trim();
                            let col_open = head.find('(').ok_or_else(|| {
                                AdapterError::BudgetExceeded(
                                    "missing column list in ON CONFLICT".into(),
                                )
                            })?;
                            let col_close = head.rfind(')').ok_or_else(|| {
                                AdapterError::BudgetExceeded("unclosed column list".into())
                            })?;
                            let table_name = head[..col_open].trim();
                            let cols = split_csv_respecting_quotes(&head[col_open + 1..col_close]);

                            let val_part = base_insert[vals_idx + "VALUES".len()..].trim();
                            let v_open = val_part.find('(').ok_or_else(|| {
                                AdapterError::BudgetExceeded("missing values paren".into())
                            })?;
                            let v_close = val_part.rfind(')').ok_or_else(|| {
                                AdapterError::BudgetExceeded("unclosed values paren".into())
                            })?;
                            let vals = split_csv_respecting_quotes(&val_part[v_open + 1..v_close]);

                            let conflict_col = conflict_clause
                                .trim_start_matches('(')
                                .trim_end_matches(')')
                                .trim();
                            let target_col = if conflict_col.is_empty() {
                                cols.first().map(String::as_str).unwrap_or("id")
                            } else {
                                conflict_col
                            };
                            let target_idx = cols
                                .iter()
                                .position(|c| c.eq_ignore_ascii_case(target_col))
                                .ok_or_else(|| {
                                    AdapterError::BudgetExceeded(format!(
                                        "conflict column {target_col} not in INSERT list"
                                    ))
                                })?;
                            let target_val = vals.get(target_idx).ok_or_else(|| {
                                AdapterError::BudgetExceeded("missing conflict value".into())
                            })?;

                            let mut resolved_set = set_clause.to_string();
                            for (c, v) in cols.iter().zip(vals.iter()) {
                                resolved_set = replace_case_insensitive(
                                    &resolved_set,
                                    &format!("EXCLUDED.{c}"),
                                    v,
                                );
                            }
                            let update_sql = format!(
                                "UPDATE {table_name} SET {resolved_set} WHERE {target_col} = {target_val};"
                            );
                            let res = session.execute_sql(&update_sql, Params::default()).await?;
                            if let Some((_, cmds)) = savepoints.last_mut() {
                                cmds.push(update_sql);
                            }
                            Ok(res)
                        }
                        Err(e) => Err(e),
                    };
                }
            }
        }

        // 4. IN (SELECT ...) / NOT IN (SELECT ...) subquery materialization
        if let Some(in_idx) = upper.find(" IN (SELECT ") {
            let open_paren = in_idx + 4; // points to '('
            if let Some(close_paren) = find_matching_paren(trimmed, open_paren) {
                let inner_sql = trimmed[open_paren + 1..close_paren].trim();
                let inner_res = execute_experimental_sql(session, savepoints, inner_sql).await?;
                if let AdapterQueryResult::Rows { columns, rows, .. } = inner_res {
                    let first_col = columns.first().map(|c| c.name.as_str()).unwrap_or("");
                    let lits: Vec<String> = rows
                        .iter()
                        .filter_map(|r| r.get(first_col).map(format_sql_literal))
                        .collect();

                    let is_not_in = upper[..in_idx].ends_with(" NOT");
                    let rewritten = if lits.is_empty() {
                        // Replace "<lhs> [NOT] IN (SELECT ...)" safely
                        let prefix = &trimmed[..in_idx];
                        let lhs_start = prefix
                            .rfind(" WHERE ")
                            .map(|i| i + 7)
                            .or_else(|| prefix.rfind(" AND ").map(|i| i + 5))
                            .or_else(|| prefix.rfind(" OR ").map(|i| i + 4))
                            .unwrap_or(0);
                        let fallback = if is_not_in { "1 = 1" } else { "1 = 0" };
                        format!(
                            "{}{}{}",
                            &trimmed[..lhs_start],
                            fallback,
                            &trimmed[close_paren + 1..]
                        )
                    } else {
                        format!(
                            "{}({}){}",
                            &trimmed[..open_paren],
                            lits.join(", "),
                            &trimmed[close_paren + 1..]
                        )
                    };
                    return execute_experimental_sql(session, savepoints, &rewritten).await;
                }
            }
        }

        // 5. Non-recursive WITH <cte> AS (<inner_select>) <outer_select>
        if upper.starts_with("WITH ") {
            if let Some(as_pos) = upper.find(" AS (") {
                let cte_name = trimmed[5..as_pos].trim().to_string();
                let open_paren = as_pos + 4;
                if let Some(close_pos) = find_matching_paren(trimmed, open_paren) {
                    let inner_sql = trimmed[open_paren + 1..close_pos].trim();
                    let outer_sql = trimmed[close_pos + 1..].trim();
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
                        let col_names: Vec<String> =
                            columns.iter().map(|c| c.name.clone()).collect();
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

        let res = session.execute_sql(raw_sql, Params::default()).await?;
        if let Some((_, cmds)) = savepoints.last_mut() {
            cmds.push(trimmed.to_string());
        }
        Ok(res)
    })
}
