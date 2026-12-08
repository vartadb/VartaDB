//! Bounded query executor with deterministic sorting, streaming chunks, and cancellation.

use std::collections::{BTreeMap, HashMap};
use std::ops::Bound;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use varta_security::EncryptionKey;
use varta_txn::Transaction;
use varta_types::{Decimal, Document, FiniteF64, IndexKey, Limits, Result, Value, VartaError};
use varta_vql::{AggFunc, AggSpec, SortSpec};

use crate::eval::{eval_expr, BoundExpr};
use crate::planner::PhysicalPlan;
use crate::spill::EncryptedSpillSorter;

/// Execution bounds enforced during query evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionLimits {
    pub max_sort_memory_bytes: usize,
    pub max_affected_rows: usize,
    pub stream_chunk_size: usize,
    pub max_result_rows: usize,
    /// Optional directory for encrypted spill-to-disk during large sorts (`M10-03`).
    pub spill_dir: Option<PathBuf>,
}

impl Default for ExecutionLimits {
    fn default() -> Self {
        Self {
            max_sort_memory_bytes: 16 * 1024 * 1024, // 16 MiB
            max_affected_rows: 10_000,
            stream_chunk_size: 256,
            max_result_rows: 100_000,
            spill_dir: None,
        }
    }
}

/// Cooperative cancellation token checked during execution.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(VartaError::deadline_exceeded("query execution cancelled"));
        }
        Ok(())
    }
}

/// Result produced by executing a [`PhysicalPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryOutput {
    Rows {
        chunks: Vec<Vec<BTreeMap<String, Value>>>,
        total_rows: usize,
    },
    Mutated {
        affected: usize,
    },
    Explain {
        plan: String,
    },
}

/// Executes a read/write/explain [`PhysicalPlan`] inside an active [`Transaction`].
pub fn execute_in_txn(
    tx: &mut Transaction,
    plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
) -> Result<QueryOutput> {
    cancel.check()?;
    match plan {
        PhysicalPlan::Explain(inner) => Ok(QueryOutput::Explain {
            plan: inner.explain_string(),
        }),
        PhysicalPlan::Insert { collection, doc } => {
            tx.insert(collection, doc.clone())?;
            Ok(QueryOutput::Mutated { affected: 1 })
        }
        PhysicalPlan::PrimaryKeyLookup { collection, id } => {
            let chunks = match tx.get(collection, id)? {
                Some(doc) => vec![vec![doc.to_object()]],
                None => Vec::new(),
            };
            let total_rows = chunks.iter().map(Vec::len).sum();
            Ok(QueryOutput::Rows { chunks, total_rows })
        }
        PhysicalPlan::CollectionScan {
            collection,
            filter,
            select,
            sort,
            limit,
        } => {
            let docs = tx.scan(collection)?;
            finish_read_pipeline(
                docs,
                filter.as_ref(),
                select.as_deref(),
                sort.as_ref(),
                *limit,
                limits,
                cancel,
            )
        }
        PhysicalPlan::IndexRangeScan {
            collection,
            field,
            lower,
            upper,
            residual_filter,
            select,
            sort,
            limit,
        } => {
            let lower_ref = bound_as_ref(lower);
            let upper_ref = bound_as_ref(upper);
            let docs = tx.index_range_scan(collection, field, lower_ref, upper_ref)?;
            finish_read_pipeline(
                docs,
                residual_filter.as_ref(),
                select.as_deref(),
                sort.as_ref(),
                *limit,
                limits,
                cancel,
            )
        }
        PhysicalPlan::Update {
            collection,
            scan_plan,
            patch,
        } => {
            let matched = collect_docs_for_mutation(tx, scan_plan, limits, cancel)?;
            if matched.len() > limits.max_affected_rows {
                return Err(VartaError::resource_limit(format!(
                    "update affected row count {} exceeds max_affected_rows ({})",
                    matched.len(),
                    limits.max_affected_rows
                )));
            }
            for doc in &matched {
                cancel.check()?;
                tx.update(collection, &doc.id, patch.clone())?;
            }
            Ok(QueryOutput::Mutated {
                affected: matched.len(),
            })
        }
        PhysicalPlan::Delete {
            collection,
            scan_plan,
        } => {
            let matched = collect_docs_for_mutation(tx, scan_plan, limits, cancel)?;
            if matched.len() > limits.max_affected_rows {
                return Err(VartaError::resource_limit(format!(
                    "delete affected row count {} exceeds max_affected_rows ({})",
                    matched.len(),
                    limits.max_affected_rows
                )));
            }
            for doc in &matched {
                cancel.check()?;
                tx.delete(collection, &doc.id)?;
            }
            Ok(QueryOutput::Mutated {
                affected: matched.len(),
            })
        }
        PhysicalPlan::HashJoin { .. }
        | PhysicalPlan::GroupAggregate { .. }
        | PhysicalPlan::Union { .. } => {
            let rows = execute_plan_rows(tx, plan, limits, cancel)?;
            chunk_rows(rows, limits)
        }
        PhysicalPlan::CreateCollection { .. }
        | PhysicalPlan::CreateIndex { .. }
        | PhysicalPlan::Begin
        | PhysicalPlan::Commit
        | PhysicalPlan::Rollback => Err(VartaError::invalid_query(
            "DDL and transaction control statements must be executed via Session/TransactionManager",
        )),
    }
}

fn collect_docs_for_mutation(
    tx: &Transaction,
    scan_plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
) -> Result<Vec<Document>> {
    cancel.check()?;
    let (docs, filter) = match scan_plan {
        PhysicalPlan::CollectionScan {
            collection, filter, ..
        } => (tx.scan(collection)?, filter.as_ref()),
        PhysicalPlan::IndexRangeScan {
            collection,
            field,
            lower,
            upper,
            residual_filter,
            ..
        } => (
            tx.index_range_scan(collection, field, bound_as_ref(lower), bound_as_ref(upper))?,
            residual_filter.as_ref(),
        ),
        _ => {
            return Err(VartaError::internal("invalid mutation input plan"));
        }
    };

    let mut matched = Vec::new();
    for doc in docs {
        cancel.check()?;
        let keep = match filter {
            Some(f) => eval_expr(&doc, f)?,
            None => true,
        };
        if keep {
            if matched.len() >= limits.max_affected_rows {
                return Err(VartaError::resource_limit(format!(
                    "mutation exceeds max_affected_rows ({})",
                    limits.max_affected_rows
                )));
            }
            matched.push(doc);
        }
    }
    Ok(matched)
}

fn finish_read_pipeline(
    docs: Vec<Document>,
    filter: Option<&BoundExpr>,
    select: Option<&[String]>,
    sort: Option<&SortSpec>,
    limit: Option<usize>,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
) -> Result<QueryOutput> {
    let mut filtered = Vec::new();
    let mut sort_bytes = 0usize;

    for doc in docs {
        cancel.check()?;
        let keep = match filter {
            Some(expr) => eval_expr(&doc, expr)?,
            None => true,
        };
        if !keep {
            continue;
        }
        if sort.is_some() {
            sort_bytes = sort_bytes.saturating_add(estimate_doc_bytes(&doc));
            if sort_bytes > limits.max_sort_memory_bytes && limits.spill_dir.is_none() {
                return Err(VartaError::resource_limit(format!(
                    "sort materialization exceeds max_sort_memory_bytes ({})",
                    limits.max_sort_memory_bytes
                )));
            }
        }
        filtered.push(doc);
        if sort.is_none() {
            if let Some(lim) = limit {
                if filtered.len() >= lim {
                    break;
                }
            }
        }
        if filtered.len() > limits.max_result_rows {
            return Err(VartaError::resource_limit(format!(
                "result row count exceeds max_result_rows ({})",
                limits.max_result_rows
            )));
        }
    }

    if let Some(spec) = sort {
        cancel.check()?;
        if let Some(ref spill_dir) = limits.spill_dir {
            if sort_bytes > limits.max_sort_memory_bytes {
                let mut sorter = EncryptedSpillSorter::new(
                    spill_dir,
                    EncryptionKey::generate(),
                    spec.desc,
                    limits.max_sort_memory_bytes.max(1),
                    Limits::default(),
                )?;
                for doc in filtered {
                    cancel.check()?;
                    let key = match doc.get_field(&spec.field) {
                        None => IndexKey::Missing,
                        Some(v) => v.to_index_key()?,
                    };
                    let est = estimate_doc_bytes(&doc);
                    let tie_id = doc.id.as_str().to_string();
                    sorter.push(key, tie_id, doc.to_object(), est)?;
                }
                let sorted_rows = sorter.finish(&spec.field, limit)?;
                let projected: Vec<BTreeMap<String, Value>> = sorted_rows
                    .into_iter()
                    .map(|r| project_row(r, select))
                    .collect();
                return chunk_rows(projected, limits);
            }
        }
        sort_docs(&mut filtered, spec)?;
        if let Some(lim) = limit {
            filtered.truncate(lim);
        }
    } else if let Some(lim) = limit {
        filtered.truncate(lim);
    }

    let projected: Vec<BTreeMap<String, Value>> = filtered
        .into_iter()
        .map(|doc| project_doc(&doc, select))
        .collect();
    chunk_rows(projected, limits)
}

fn chunk_rows(rows: Vec<BTreeMap<String, Value>>, limits: &ExecutionLimits) -> Result<QueryOutput> {
    let chunk_size = limits.stream_chunk_size.max(1);
    let total_rows = rows.len();
    let chunks = rows
        .chunks(chunk_size)
        .map(<[BTreeMap<String, Value>]>::to_vec)
        .collect();
    Ok(QueryOutput::Rows { chunks, total_rows })
}

fn execute_plan_rows(
    tx: &mut Transaction,
    plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
) -> Result<Vec<BTreeMap<String, Value>>> {
    cancel.check()?;
    match plan {
        PhysicalPlan::HashJoin {
            left,
            right,
            left_field,
            right_field,
            select,
            sort,
            limit,
        } => {
            let left_rows = execute_plan_rows(tx, left, limits, cancel)?;
            let right_rows = execute_plan_rows(tx, right, limits, cancel)?;

            let mut right_map: HashMap<IndexKey, Vec<BTreeMap<String, Value>>> = HashMap::new();
            for r in right_rows {
                cancel.check()?;
                if let Some(val) = r.get(right_field) {
                    if !matches!(val, Value::Null) {
                        let key = val.to_index_key()?;
                        right_map.entry(key).or_default().push(r);
                    }
                }
            }

            let mut joined = Vec::new();
            for l in left_rows {
                cancel.check()?;
                let Some(val) = l.get(left_field) else {
                    continue;
                };
                if matches!(val, Value::Null) {
                    continue;
                }
                let key = val.to_index_key()?;
                if let Some(matches) = right_map.get(&key) {
                    for r in matches {
                        let mut merged = l.clone();
                        for (k, v) in r {
                            merged.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                        joined.push(merged);
                        if joined.len() > limits.max_result_rows {
                            return Err(VartaError::resource_limit(format!(
                                "join result count exceeds max_result_rows ({})",
                                limits.max_result_rows
                            )));
                        }
                    }
                }
            }

            finish_row_pipeline(joined, select.as_deref(), sort.as_ref(), *limit, limits)
        }
        PhysicalPlan::GroupAggregate {
            input,
            group_by,
            agg,
            select,
            sort,
            limit,
        } => {
            let rows = execute_plan_rows(tx, input, limits, cancel)?;
            let mut groups: BTreeMap<Vec<IndexKey>, Vec<BTreeMap<String, Value>>> = BTreeMap::new();
            for row in rows {
                cancel.check()?;
                let mut key_tuple = Vec::with_capacity(group_by.len());
                for f in group_by {
                    let k = match row.get(f) {
                        None => IndexKey::Missing,
                        Some(v) => v.to_index_key()?,
                    };
                    key_tuple.push(k);
                }
                groups.entry(key_tuple).or_default().push(row);
            }

            let mut out_rows = Vec::with_capacity(groups.len());
            for (_key_tuple, group_rows) in groups {
                cancel.check()?;
                let mut out = BTreeMap::new();
                if let Some(first) = group_rows.first() {
                    for f in group_by {
                        if let Some(v) = first.get(f) {
                            out.insert(f.clone(), v.clone());
                        }
                    }
                }
                for spec in agg {
                    let val = compute_agg(&group_rows, spec)?;
                    out.insert(spec.alias.clone(), val);
                }
                out_rows.push(out);
            }

            finish_row_pipeline(out_rows, select.as_deref(), sort.as_ref(), *limit, limits)
        }
        PhysicalPlan::Union { left, right } => {
            let mut rows = execute_plan_rows(tx, left, limits, cancel)?;
            let right_rows = execute_plan_rows(tx, right, limits, cancel)?;
            rows.extend(right_rows);
            if rows.len() > limits.max_result_rows {
                return Err(VartaError::resource_limit(format!(
                    "union result count exceeds max_result_rows ({})",
                    limits.max_result_rows
                )));
            }
            Ok(rows)
        }
        other => match execute_in_txn(tx, other, limits, cancel) {
            Ok(QueryOutput::Rows { chunks, .. }) => Ok(chunks.into_iter().flatten().collect()),
            Ok(_) => Err(VartaError::invalid_query("expected row-producing subplan")),
            Err(e) => Err(e),
        },
    }
}

fn finish_row_pipeline(
    mut rows: Vec<BTreeMap<String, Value>>,
    select: Option<&[String]>,
    sort: Option<&SortSpec>,
    limit: Option<usize>,
    limits: &ExecutionLimits,
) -> Result<Vec<BTreeMap<String, Value>>> {
    if let Some(spec) = sort {
        if let Some(ref spill_dir) = limits.spill_dir {
            let est_bytes: usize = rows
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|(k, v)| k.len() + estimate_val_bytes(v))
                        .sum::<usize>()
                })
                .sum();
            if est_bytes > limits.max_sort_memory_bytes {
                let mut sorter = EncryptedSpillSorter::new(
                    spill_dir,
                    EncryptionKey::generate(),
                    spec.desc,
                    limits.max_sort_memory_bytes.max(1),
                    Limits::default(),
                )?;
                for row in rows {
                    let key = match row.get(&spec.field) {
                        None => IndexKey::Missing,
                        Some(v) => v.to_index_key()?,
                    };
                    let tie_id = match row.get("_id") {
                        Some(Value::String(id)) => id.clone(),
                        _ => String::new(),
                    };
                    let row_bytes: usize = row
                        .iter()
                        .map(|(k, v)| k.len() + estimate_val_bytes(v))
                        .sum();
                    sorter.push(key, tie_id, row, row_bytes)?;
                }
                let sorted = sorter.finish(&spec.field, limit)?;
                return Ok(sorted.into_iter().map(|r| project_row(r, select)).collect());
            }
        }

        let mut keyed = Vec::with_capacity(rows.len());
        for row in rows {
            let key = match row.get(&spec.field) {
                None => IndexKey::Missing,
                Some(v) => v.to_index_key()?,
            };
            let tie_id = match row.get("_id") {
                Some(Value::String(id)) => id.clone(),
                _ => String::new(),
            };
            keyed.push((key, tie_id, row));
        }
        keyed.sort_by(|a, b| {
            let ord = if spec.desc {
                b.0.cmp(&a.0)
            } else {
                a.0.cmp(&b.0)
            };
            ord.then_with(|| a.1.cmp(&b.1))
        });
        rows = keyed.into_iter().map(|(_, _, r)| r).collect();
    }
    if let Some(lim) = limit {
        rows.truncate(lim);
    }
    Ok(rows.into_iter().map(|r| project_row(r, select)).collect())
}

fn project_row(row: BTreeMap<String, Value>, select: Option<&[String]>) -> BTreeMap<String, Value> {
    match select {
        None => row,
        Some(fields) => {
            let mut out = BTreeMap::new();
            for f in fields {
                if let Some(v) = row.get(f) {
                    out.insert(f.clone(), v.clone());
                }
            }
            out
        }
    }
}

fn compute_agg(rows: &[BTreeMap<String, Value>], spec: &AggSpec) -> Result<Value> {
    if spec.func == AggFunc::Count {
        let count = match &spec.field {
            None => rows.len(),
            Some(f) => rows
                .iter()
                .filter(|r| r.get(f).is_some_and(|v| !matches!(v, Value::Null)))
                .count(),
        };
        return Ok(Value::Int(i64::try_from(count).unwrap_or(i64::MAX)));
    }
    let field = spec
        .field
        .as_deref()
        .ok_or_else(|| VartaError::invalid_query("aggregate requires target field"))?;

    let mut vals = Vec::new();
    for r in rows {
        if let Some(v) = r.get(field) {
            if !matches!(v, Value::Null) {
                vals.push(v);
            }
        }
    }
    if vals.is_empty() {
        return Ok(Value::Null);
    }

    match spec.func {
        AggFunc::Count => unreachable!(),
        AggFunc::Min => {
            let mut best = vals[0];
            let mut best_k = best.to_index_key()?;
            for v in &vals[1..] {
                let k = v.to_index_key()?;
                if k < best_k {
                    best = v;
                    best_k = k;
                }
            }
            Ok(best.clone())
        }
        AggFunc::Max => {
            let mut best = vals[0];
            let mut best_k = best.to_index_key()?;
            for v in &vals[1..] {
                let k = v.to_index_key()?;
                if k > best_k {
                    best = v;
                    best_k = k;
                }
            }
            Ok(best.clone())
        }
        AggFunc::Sum | AggFunc::Avg => {
            let mut sum_int: i128 = 0;
            let mut sum_float: f64 = 0.0;
            let mut has_float = false;
            let mut sum_dec: Option<(i128, u8)> = None;
            let mut has_dec = false;

            for v in &vals {
                match v {
                    Value::Int(i) => {
                        sum_int += i128::from(*i);
                    }
                    Value::Float(f) => {
                        has_float = true;
                        sum_float += f.get();
                    }
                    Value::Decimal(d) => {
                        has_dec = true;
                        let (acc_m, acc_s) = sum_dec.unwrap_or((0, d.scale()));
                        let max_s = acc_s.max(d.scale());
                        let a_pow = 10i128.pow(u32::from(max_s - acc_s));
                        let b_pow = 10i128.pow(u32::from(max_s - d.scale()));
                        let new_m = acc_m
                            .saturating_mul(a_pow)
                            .saturating_add(d.mantissa().saturating_mul(b_pow));
                        sum_dec = Some((new_m, max_s));
                    }
                    _ => {
                        return Err(VartaError::type_error(format!(
                            "sum/avg requires numeric field '{field}'"
                        )));
                    }
                }
            }

            if has_float {
                let total = sum_float + (sum_int as f64);
                let out = if spec.func == AggFunc::Avg {
                    total / (vals.len() as f64)
                } else {
                    total
                };
                return Ok(Value::Float(FiniteF64::new(out)?));
            }
            if has_dec {
                let (m, s) = sum_dec.unwrap_or((0, 0));
                let int_scaled = sum_int.saturating_mul(10i128.pow(u32::from(s)));
                let total_m = m.saturating_add(int_scaled);
                if spec.func == AggFunc::Avg {
                    let avg = (total_m as f64) / 10f64.powi(i32::from(s)) / (vals.len() as f64);
                    return Ok(Value::Float(FiniteF64::new(avg)?));
                }
                return Ok(Value::Decimal(Decimal::new(total_m, s)?));
            }
            if spec.func == AggFunc::Avg {
                let avg = (sum_int as f64) / (vals.len() as f64);
                return Ok(Value::Float(FiniteF64::new(avg)?));
            }
            let total_i64 = i64::try_from(sum_int)
                .map_err(|_| VartaError::resource_limit("integer sum overflows i64"))?;
            Ok(Value::Int(total_i64))
        }
    }
}

fn sort_docs(docs: &mut [Document], spec: &SortSpec) -> Result<()> {
    // Pre-extract sort keys so type errors (e.g. sorting on array/object) fail cleanly.
    let mut keyed: Vec<(IndexKey, Document)> = Vec::with_capacity(docs.len());
    for doc in docs.iter() {
        let key = match doc.get_field(&spec.field) {
            None => IndexKey::Missing,
            Some(v) => v.to_index_key()?,
        };
        keyed.push((key, doc.clone()));
    }

    keyed.sort_by(|(ka, da), (kb, db)| {
        let ord = if spec.desc { kb.cmp(ka) } else { ka.cmp(kb) };
        ord.then_with(|| da.id.cmp(&db.id))
    });

    for (dst, (_, doc)) in docs.iter_mut().zip(keyed) {
        *dst = doc;
    }
    Ok(())
}

fn project_doc(doc: &Document, select: Option<&[String]>) -> BTreeMap<String, Value> {
    match select {
        None => doc.to_object(),
        Some(fields) => {
            let mut out = BTreeMap::new();
            for f in fields {
                if let Some(v) = doc.get_field(f) {
                    out.insert(f.clone(), v);
                }
            }
            out
        }
    }
}

fn estimate_doc_bytes(doc: &Document) -> usize {
    doc.id.as_str().len()
        + doc
            .fields
            .iter()
            .map(|(k, v)| k.len() + estimate_val_bytes(v))
            .sum::<usize>()
}

fn estimate_val_bytes(val: &Value) -> usize {
    match val {
        Value::Null | Value::Bool(_) => 1,
        Value::Int(_) | Value::Float(_) | Value::Timestamp(_) => 8,
        Value::Decimal(_) => 17,
        Value::String(s) => s.len(),
        Value::Bytes(b) => b.len(),
        Value::Array(items) => items.iter().map(estimate_val_bytes).sum(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| k.len() + estimate_val_bytes(v))
            .sum(),
    }
}

fn bound_as_ref(b: &Bound<IndexKey>) -> Bound<&IndexKey> {
    match b {
        Bound::Unbounded => Bound::Unbounded,
        Bound::Included(k) => Bound::Included(k),
        Bound::Excluded(k) => Bound::Excluded(k),
    }
}
