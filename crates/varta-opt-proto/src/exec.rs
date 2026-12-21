use std::collections::HashMap;
use std::time::Instant;

use crate::plan::{AggFunc, Expr, JoinKind, LogicalPlan, PhysicalPlan, Value};
use crate::stats::OptError;

/// A single row represented as column-name -> Value.
pub type Row = HashMap<String, Value>;

/// In-memory table data for reference evaluation & physical execution.
#[derive(Debug, Clone, Default)]
pub struct MemoryDatabase {
    pub tables: HashMap<String, Vec<Row>>,
}

impl MemoryDatabase {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_rows(&mut self, table: impl Into<String>, rows: Vec<Row>) {
        self.tables.insert(table.into(), rows);
    }
}

/// Output node from EXPLAIN ANALYZE.
#[derive(Debug, Clone)]
pub struct ExplainNode {
    pub operator: String,
    pub est_rows: f64,
    pub est_cost: f64,
    pub actual_rows: usize,
    pub elapsed_us: u128,
    pub children: Vec<ExplainNode>,
}

impl ExplainNode {
    pub fn format_tree(&self, indent: usize) -> String {
        let pad = "  ".repeat(indent);
        let mut out = format!(
            "{pad}{} (est_rows={:.1}, est_cost={:.2}, actual_rows={}, time={}us)\n",
            self.operator, self.est_rows, self.est_cost, self.actual_rows, self.elapsed_us
        );
        for child in &self.children {
            out.push_str(&child.format_tree(indent + 1));
        }
        out
    }
}

/// Reference brute-force / nested-loop evaluator for semantic equivalence testing.
pub fn eval_logical_reference(
    plan: &LogicalPlan,
    db: &MemoryDatabase,
) -> Result<Vec<Row>, OptError> {
    match plan {
        LogicalPlan::Scan { table, alias } => {
            let rows = db
                .tables
                .get(table)
                .ok_or_else(|| OptError::UnknownTable(table.clone()))?;
            let prefix = alias.as_deref().unwrap_or(table);
            Ok(prefix_rows(rows, prefix))
        }
        LogicalPlan::Filter { input, predicate } => {
            let rows = eval_logical_reference(input, db)?;
            Ok(rows
                .into_iter()
                .filter(|r| eval_predicate(predicate, r))
                .collect())
        }
        LogicalPlan::Join {
            left,
            right,
            kind,
            on,
        } => {
            let l_rows = eval_logical_reference(left, db)?;
            let r_rows = eval_logical_reference(right, db)?;
            let mut out = Vec::new();
            for lr in &l_rows {
                let mut matched = false;
                for rr in &r_rows {
                    let mut combined = lr.clone();
                    combined.extend(rr.clone());
                    let ok = on
                        .as_ref()
                        .map(|e| eval_predicate(e, &combined))
                        .unwrap_or(true);
                    if ok {
                        matched = true;
                        out.push(combined);
                    }
                }
                if !matched && *kind == JoinKind::Left {
                    let mut combined = lr.clone();
                    if let Some(sample_r) = r_rows.first() {
                        for k in sample_r.keys() {
                            combined.entry(k.clone()).or_insert(Value::Null);
                        }
                    }
                    out.push(combined);
                }
            }
            Ok(out)
        }
        LogicalPlan::Project { input, columns } => {
            let rows = eval_logical_reference(input, db)?;
            Ok(project_rows(&rows, columns))
        }
        LogicalPlan::Aggregate {
            input,
            group_by,
            aggs,
        } => {
            let rows = eval_logical_reference(input, db)?;
            Ok(aggregate_rows(&rows, group_by, aggs))
        }
        LogicalPlan::Limit { input, limit } => {
            let mut rows = eval_logical_reference(input, db)?;
            rows.truncate(*limit);
            Ok(rows)
        }
    }
}

/// Execute a physical plan and collect EXPLAIN ANALYZE metrics.
pub fn execute_with_explain(
    plan: &PhysicalPlan,
    db: &MemoryDatabase,
) -> Result<(Vec<Row>, ExplainNode), OptError> {
    let start = Instant::now();
    match plan {
        PhysicalPlan::SeqScan {
            table,
            alias,
            pushed_predicate,
            cost,
        } => {
            let rows = db
                .tables
                .get(table)
                .ok_or_else(|| OptError::UnknownTable(table.clone()))?;
            let prefix = alias.as_deref().unwrap_or(table);
            let mut out = prefix_rows(rows, prefix);
            if let Some(pred) = pushed_predicate {
                out.retain(|r| eval_predicate(pred, r));
            }
            let node = ExplainNode {
                operator: format!("SeqScan on {table}"),
                est_rows: cost.est_rows,
                est_cost: cost.total,
                actual_rows: out.len(),
                elapsed_us: start.elapsed().as_micros(),
                children: vec![],
            };
            Ok((out, node))
        }
        PhysicalPlan::IndexScan {
            table,
            alias,
            index_name,
            column,
            lookup_value,
            residual_predicate,
            cost,
        } => {
            let rows = db
                .tables
                .get(table)
                .ok_or_else(|| OptError::UnknownTable(table.clone()))?;
            let prefix = alias.as_deref().unwrap_or(table);
            let qualified_col = format!("{prefix}.{column}");
            let mut out: Vec<Row> = prefix_rows(rows, prefix)
                .into_iter()
                .filter(|r| r.get(&qualified_col) == Some(lookup_value))
                .collect();
            if let Some(pred) = residual_predicate {
                out.retain(|r| eval_predicate(pred, r));
            }
            let node = ExplainNode {
                operator: format!(
                    "IndexScan using {index_name} on {table} ({column}={lookup_value})"
                ),
                est_rows: cost.est_rows,
                est_cost: cost.total,
                actual_rows: out.len(),
                elapsed_us: start.elapsed().as_micros(),
                children: vec![],
            };
            Ok((out, node))
        }
        PhysicalPlan::Filter {
            input,
            predicate,
            cost,
        } => {
            let (mut rows, child_node) = execute_with_explain(input, db)?;
            rows.retain(|r| eval_predicate(predicate, r));
            let node = ExplainNode {
                operator: "Filter".to_string(),
                est_rows: cost.est_rows,
                est_cost: cost.total,
                actual_rows: rows.len(),
                elapsed_us: start.elapsed().as_micros(),
                children: vec![child_node],
            };
            Ok((rows, node))
        }
        PhysicalPlan::NestedLoopJoin {
            left,
            right,
            kind,
            on,
            cost,
        } => {
            let (l_rows, l_node) = execute_with_explain(left, db)?;
            let (r_rows, r_node) = execute_with_explain(right, db)?;
            let mut out = Vec::new();
            for lr in &l_rows {
                let mut matched = false;
                for rr in &r_rows {
                    let mut combined = lr.clone();
                    combined.extend(rr.clone());
                    let ok = on
                        .as_ref()
                        .map(|e| eval_predicate(e, &combined))
                        .unwrap_or(true);
                    if ok {
                        matched = true;
                        out.push(combined);
                    }
                }
                if !matched && *kind == JoinKind::Left {
                    let mut combined = lr.clone();
                    if let Some(sample_r) = r_rows.first() {
                        for k in sample_r.keys() {
                            combined.entry(k.clone()).or_insert(Value::Null);
                        }
                    }
                    out.push(combined);
                }
            }
            let node = ExplainNode {
                operator: format!("NestedLoopJoin ({kind:?})"),
                est_rows: cost.est_rows,
                est_cost: cost.total,
                actual_rows: out.len(),
                elapsed_us: start.elapsed().as_micros(),
                children: vec![l_node, r_node],
            };
            Ok((out, node))
        }
        PhysicalPlan::HashJoin {
            left,
            right,
            kind,
            left_key,
            right_key,
            residual_on,
            cost,
        } => {
            let (l_rows, l_node) = execute_with_explain(left, db)?;
            let (r_rows, r_node) = execute_with_explain(right, db)?;
            let mut table: HashMap<Value, Vec<&Row>> = HashMap::new();
            for rr in &r_rows {
                if let Some(k) = lookup_col(rr, right_key) {
                    if *k != Value::Null {
                        table.entry(k.clone()).or_default().push(rr);
                    }
                }
            }
            let mut out = Vec::new();
            for lr in &l_rows {
                let mut matched = false;
                if let Some(lk) = lookup_col(lr, left_key) {
                    if *lk != Value::Null {
                        if let Some(matches) = table.get(lk) {
                            for rr in matches {
                                let mut combined = lr.clone();
                                combined.extend((*rr).clone());
                                let ok = residual_on
                                    .as_ref()
                                    .map(|e| eval_predicate(e, &combined))
                                    .unwrap_or(true);
                                if ok {
                                    matched = true;
                                    out.push(combined);
                                }
                            }
                        }
                    }
                }
                if !matched && *kind == JoinKind::Left {
                    let mut combined = lr.clone();
                    if let Some(sample_r) = r_rows.first() {
                        for k in sample_r.keys() {
                            combined.entry(k.clone()).or_insert(Value::Null);
                        }
                    }
                    out.push(combined);
                }
            }
            let node = ExplainNode {
                operator: format!("HashJoin ({kind:?}, {left_key}={right_key})"),
                est_rows: cost.est_rows,
                est_cost: cost.total,
                actual_rows: out.len(),
                elapsed_us: start.elapsed().as_micros(),
                children: vec![l_node, r_node],
            };
            Ok((out, node))
        }
        PhysicalPlan::Project {
            input,
            columns,
            cost,
        } => {
            let (rows, child_node) = execute_with_explain(input, db)?;
            let out = project_rows(&rows, columns);
            let node = ExplainNode {
                operator: format!("Project ({})", columns.join(", ")),
                est_rows: cost.est_rows,
                est_cost: cost.total,
                actual_rows: out.len(),
                elapsed_us: start.elapsed().as_micros(),
                children: vec![child_node],
            };
            Ok((out, node))
        }
        PhysicalPlan::HashAggregate {
            input,
            group_by,
            aggs,
            cost,
        } => {
            let (rows, child_node) = execute_with_explain(input, db)?;
            let out = aggregate_rows(&rows, group_by, aggs);
            let node = ExplainNode {
                operator: "HashAggregate".to_string(),
                est_rows: cost.est_rows,
                est_cost: cost.total,
                actual_rows: out.len(),
                elapsed_us: start.elapsed().as_micros(),
                children: vec![child_node],
            };
            Ok((out, node))
        }
        PhysicalPlan::Limit { input, limit, cost } => {
            let (mut rows, child_node) = execute_with_explain(input, db)?;
            rows.truncate(*limit);
            let node = ExplainNode {
                operator: format!("Limit ({limit})"),
                est_rows: cost.est_rows,
                est_cost: cost.total,
                actual_rows: rows.len(),
                elapsed_us: start.elapsed().as_micros(),
                children: vec![child_node],
            };
            Ok((rows, node))
        }
    }
}

fn prefix_rows(rows: &[Row], prefix: &str) -> Vec<Row> {
    rows.iter()
        .map(|r| {
            r.iter()
                .map(|(k, v)| {
                    if k.contains('.') {
                        (k.clone(), v.clone())
                    } else {
                        (format!("{prefix}.{k}"), v.clone())
                    }
                })
                .collect()
        })
        .collect()
}

fn lookup_col<'a>(row: &'a Row, name: &str) -> Option<&'a Value> {
    if let Some(v) = row.get(name) {
        return Some(v);
    }
    let suffix = format!(".{name}");
    row.iter()
        .find(|(k, _)| k.ends_with(&suffix))
        .map(|(_, v)| v)
}

fn eval_expr(expr: &Expr, row: &Row) -> Value {
    match expr {
        Expr::Col(c) => lookup_col(row, c).cloned().unwrap_or(Value::Null),
        Expr::Lit(v) => v.clone(),
        Expr::Eq(l, r) => {
            let lv = eval_expr(l, row);
            let rv = eval_expr(r, row);
            if lv == Value::Null || rv == Value::Null {
                Value::Null
            } else {
                Value::Bool(lv == rv)
            }
        }
        Expr::Neq(l, r) => {
            let lv = eval_expr(l, row);
            let rv = eval_expr(r, row);
            if lv == Value::Null || rv == Value::Null {
                Value::Null
            } else {
                Value::Bool(lv != rv)
            }
        }
        Expr::Lt(l, r) => match (eval_expr(l, row), eval_expr(r, row)) {
            (Value::Int(a), Value::Int(b)) => Value::Bool(a < b),
            (Value::Text(a), Value::Text(b)) => Value::Bool(a < b),
            _ => Value::Null,
        },
        Expr::Gt(l, r) => match (eval_expr(l, row), eval_expr(r, row)) {
            (Value::Int(a), Value::Int(b)) => Value::Bool(a > b),
            (Value::Text(a), Value::Text(b)) => Value::Bool(a > b),
            _ => Value::Null,
        },
        Expr::And(l, r) => {
            let lb = matches!(eval_expr(l, row), Value::Bool(true));
            let rb = matches!(eval_expr(r, row), Value::Bool(true));
            Value::Bool(lb && rb)
        }
        Expr::Or(l, r) => {
            let lb = matches!(eval_expr(l, row), Value::Bool(true));
            let rb = matches!(eval_expr(r, row), Value::Bool(true));
            Value::Bool(lb || rb)
        }
        Expr::Not(inner) => match eval_expr(inner, row) {
            Value::Bool(b) => Value::Bool(!b),
            _ => Value::Null,
        },
    }
}

fn eval_predicate(expr: &Expr, row: &Row) -> bool {
    matches!(eval_expr(expr, row), Value::Bool(true))
}

fn project_rows(rows: &[Row], columns: &[String]) -> Vec<Row> {
    rows.iter()
        .map(|r| {
            let mut out = Row::new();
            for col in columns {
                let val = lookup_col(r, col).cloned().unwrap_or(Value::Null);
                out.insert(col.clone(), val);
            }
            out
        })
        .collect()
}

fn aggregate_rows(rows: &[Row], group_by: &[String], aggs: &[(String, AggFunc)]) -> Vec<Row> {
    let mut groups: HashMap<Vec<Value>, Vec<&Row>> = HashMap::new();
    for r in rows {
        let key: Vec<Value> = group_by
            .iter()
            .map(|c| lookup_col(r, c).cloned().unwrap_or(Value::Null))
            .collect();
        groups.entry(key).or_default().push(r);
    }
    if groups.is_empty() && group_by.is_empty() {
        groups.insert(vec![], vec![]);
    }

    let mut out = Vec::with_capacity(groups.len());
    for (key, group_rows) in groups {
        let mut row = Row::new();
        for (col, val) in group_by.iter().zip(key) {
            row.insert(col.clone(), val);
        }
        for (out_name, func) in aggs {
            let val = match func {
                AggFunc::CountAll => Value::Int(group_rows.len() as i64),
                AggFunc::Sum(col) => {
                    let mut sum = 0i64;
                    for gr in &group_rows {
                        if let Some(Value::Int(n)) = lookup_col(gr, col) {
                            sum = sum.saturating_add(*n);
                        }
                    }
                    Value::Int(sum)
                }
            };
            row.insert(out_name.clone(), val);
        }
        out.push(row);
    }
    out
}
