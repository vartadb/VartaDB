//! Bounded query executor with deterministic sorting, streaming chunks, and cancellation.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use varta_ir::{JoinType, SemanticMode, SetOpKind};
use varta_security::EncryptionKey;
use varta_txn::Transaction;
use varta_types::{
    Decimal, Document, ErrorCode, FiniteF64, IndexKey, Limits, RecordId, Result, Value, VartaError,
};
use varta_vql::{AggFunc, AggSpec, SortSpec};

use crate::eval::{
    doc_get_path, eval_expr, eval_expr_3vl, eval_row, eval_row_check, eval_row_with_ctx,
    eval_value_expr, eval_value_expr_with_ctx, field_map_get_path, row_get_path, BoundExpr,
};
use crate::planner::{
    BoundEnsureTarget, BoundMergeMatchedAction, BoundMergeNotMatchedAction, BoundMergeSource,
    BoundMergeWhenClause, OnConflictPlan, PhysicalPlan, PhysicalStage,
};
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
    /// Optional cap on total scanned rows across operators (`S06`).
    pub max_scanned_rows: Option<usize>,
    /// Optional cap on estimated working-set memory in bytes (`S06`).
    pub max_memory_bytes: Option<usize>,
}

/// Execution resource counters collected during query evaluation (`S06`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecutionStats {
    pub scanned_rows: usize,
    pub returned_rows: usize,
    pub estimated_memory_bytes: usize,
}

impl Default for ExecutionLimits {
    fn default() -> Self {
        Self {
            max_sort_memory_bytes: 16 * 1024 * 1024, // 16 MiB
            max_affected_rows: 10_000,
            stream_chunk_size: 256,
            max_result_rows: 100_000,
            spill_dir: None,
            max_scanned_rows: None,
            max_memory_bytes: None,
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

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(VartaError::deadline_exceeded("query execution cancelled"));
        }
        Ok(())
    }
}

/// Positional query result preserving duplicate output column names in source order (`W64_03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionalRows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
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
    let (out, _) = execute_in_txn_with_stats(tx, plan, limits, cancel)?;
    Ok(out)
}

/// Executes a [`PhysicalPlan`] with pre-built `INFORMATION_SCHEMA` row sets (`SQLC05`).
pub fn execute_in_txn_with_info_schema(
    tx: &mut Transaction,
    plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    info_schema: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
) -> Result<(QueryOutput, ExecutionStats)> {
    let mut stats = ExecutionStats::default();
    let mut ctx = MutationContext::default();
    let out = execute_in_txn_with_ctx(tx, plan, limits, cancel, &mut stats, &mut ctx, info_schema)?;
    if let QueryOutput::Rows { total_rows, .. } = &out {
        stats.returned_rows = *total_rows;
        if let Some(max_mem) = limits.max_memory_bytes {
            if stats.estimated_memory_bytes > max_mem {
                return Err(VartaError::resource_limit(format!(
                    "query memory {} exceeds max_memory_bytes ({max_mem})",
                    stats.estimated_memory_bytes
                )));
            }
        }
    }
    Ok((out, stats))
}

/// Executes a [`PhysicalPlan`] with pre-built `INFORMATION_SCHEMA` row sets and captures
/// positional output rows when a `Project` stage executes, preserving duplicate SQL `SELECT`
/// output column names (`W64_03`).
pub fn execute_in_txn_positional(
    tx: &mut Transaction,
    plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    info_schema: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
) -> Result<(QueryOutput, Option<PositionalRows>, ExecutionStats)> {
    let mut stats = ExecutionStats::default();
    let mut ctx = MutationContext::default();
    let mut pos_out = None;
    let out = execute_in_txn_with_ctx_pos(
        tx,
        plan,
        limits,
        cancel,
        &mut stats,
        &mut ctx,
        info_schema,
        Some(&mut pos_out),
    )?;
    if let QueryOutput::Rows { total_rows, .. } = &out {
        stats.returned_rows = *total_rows;
        if let Some(max_mem) = limits.max_memory_bytes {
            if stats.estimated_memory_bytes > max_mem {
                return Err(VartaError::resource_limit(format!(
                    "query memory {} exceeds max_memory_bytes ({max_mem})",
                    stats.estimated_memory_bytes
                )));
            }
        }
    }
    Ok((out, pos_out, stats))
}

/// Executes a [`PhysicalPlan`] inside an active [`Transaction`] and returns [`ExecutionStats`] (`S06`).
pub fn execute_in_txn_with_stats(
    tx: &mut Transaction,
    plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
) -> Result<(QueryOutput, ExecutionStats)> {
    let mut stats = ExecutionStats::default();
    let out = execute_in_txn_inner(tx, plan, limits, cancel, &mut stats)?;
    if let QueryOutput::Rows { total_rows, .. } = &out {
        stats.returned_rows = *total_rows;
        if let Some(max_mem) = limits.max_memory_bytes {
            if stats.estimated_memory_bytes > max_mem {
                return Err(VartaError::resource_limit(format!(
                    "query memory {} exceeds max_memory_bytes ({max_mem})",
                    stats.estimated_memory_bytes
                )));
            }
        }
    }
    Ok((out, stats))
}

fn record_scanned_row(stats: &mut ExecutionStats, limits: &ExecutionLimits) -> Result<()> {
    stats.scanned_rows = stats.scanned_rows.saturating_add(1);
    if let Some(max_scanned) = limits.max_scanned_rows {
        if stats.scanned_rows > max_scanned {
            return Err(VartaError::resource_limit(format!(
                "scanned row count {} exceeds max_scanned_rows ({max_scanned})",
                stats.scanned_rows
            )));
        }
    }
    Ok(())
}

fn record_memory_bytes(
    stats: &mut ExecutionStats,
    bytes: usize,
    limits: &ExecutionLimits,
) -> Result<()> {
    stats.estimated_memory_bytes = stats.estimated_memory_bytes.saturating_add(bytes);
    if let Some(max_mem) = limits.max_memory_bytes {
        if stats.estimated_memory_bytes > max_mem {
            return Err(VartaError::resource_limit(format!(
                "query memory {} exceeds max_memory_bytes ({max_mem})",
                stats.estimated_memory_bytes
            )));
        }
    }
    Ok(())
}

#[derive(Default)]
struct MutationContext {
    last_target: Option<(String, RecordId)>,
    distinct_count: usize,
    multi_record: bool,
}

impl MutationContext {
    fn record_single(&mut self, collection: &str, id: &RecordId) {
        if let Some((ref prev_coll, ref prev_id)) = self.last_target {
            if prev_coll != collection || prev_id != id {
                self.distinct_count = self.distinct_count.saturating_add(1);
            }
        } else {
            self.distinct_count = 1;
        }
        self.last_target = Some((collection.to_string(), id.clone()));
    }

    fn record_docs(&mut self, collection: &str, docs: &[Document]) {
        if docs.len() > 1 {
            self.multi_record = true;
            self.distinct_count = self.distinct_count.saturating_add(docs.len());
        } else if let [only] = docs {
            self.record_single(collection, &only.id);
        }
    }
}

fn project_output_row(
    items: &[varta_ir::OutputItem],
    inserted: Option<&BTreeMap<String, Value>>,
    deleted: Option<&BTreeMap<String, Value>>,
) -> BTreeMap<String, Value> {
    let mut row = BTreeMap::new();
    for item in items {
        let img = match item.source {
            varta_ir::OutputSource::Inserted => inserted,
            varta_ir::OutputSource::Deleted => deleted,
        };
        let Some(src_map) = img else {
            continue;
        };
        match &item.column {
            None => {
                for (k, v) in src_map {
                    row.insert(k.clone(), v.clone());
                }
            }
            Some(col) => {
                let out_key = item.alias.clone().unwrap_or_else(|| {
                    if row.contains_key(col) {
                        let prefix = match item.source {
                            varta_ir::OutputSource::Inserted => "inserted",
                            varta_ir::OutputSource::Deleted => "deleted",
                        };
                        format!("{prefix}_{col}")
                    } else {
                        col.clone()
                    }
                });
                let val = src_map.get(col).cloned().unwrap_or(Value::Null);
                row.insert(out_key, val);
            }
        }
    }
    row
}

fn execute_in_txn_inner(
    tx: &mut Transaction,
    plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    stats: &mut ExecutionStats,
) -> Result<QueryOutput> {
    let mut ctx = MutationContext::default();
    let empty_info = BTreeMap::new();
    execute_in_txn_with_ctx(tx, plan, limits, cancel, stats, &mut ctx, &empty_info)
}

fn execute_in_txn_with_ctx(
    tx: &mut Transaction,
    plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    stats: &mut ExecutionStats,
    mctx: &mut MutationContext,
    info_schema: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
) -> Result<QueryOutput> {
    execute_in_txn_with_ctx_pos(tx, plan, limits, cancel, stats, mctx, info_schema, None)
}

#[allow(clippy::too_many_arguments)]
fn execute_in_txn_with_ctx_pos(
    tx: &mut Transaction,
    plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    stats: &mut ExecutionStats,
    mctx: &mut MutationContext,
    info_schema: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    pos_out: Option<&mut Option<PositionalRows>>,
) -> Result<QueryOutput> {
    cancel.check()?;
    match plan {
        PhysicalPlan::Explain(inner) => Ok(QueryOutput::Explain {
            plan: inner.explain_string(),
        }),
        PhysicalPlan::Insert {
            collection,
            doc,
            on_conflict,
            output,
        } => {
            if let Some(conflict_plan) = on_conflict {
                let target_cols: &[String] = match conflict_plan {
                    OnConflictPlan::DoNothing { target_columns }
                    | OnConflictPlan::DoUpdate { target_columns, .. } => target_columns,
                };
                let existing_id = if target_cols.is_empty()
                    || (target_cols.len() == 1 && target_cols[0] == "_id")
                {
                    if tx.get(collection, &doc.id)?.is_some() {
                        Some(doc.id.clone())
                    } else {
                        None
                    }
                } else {
                    let docs = tx.scan(collection)?;
                    docs.into_iter()
                        .find(|cand| {
                            target_cols.iter().all(|col| {
                                if col == "_id" {
                                    cand.id == doc.id
                                } else {
                                    cand.fields.get(col) == doc.fields.get(col)
                                        && doc
                                            .fields
                                            .get(col)
                                            .is_some_and(|v| !matches!(v, Value::Null))
                                }
                            })
                        })
                        .map(|d| d.id)
                };
                if let Some(conflict_id) = existing_id {
                    match conflict_plan {
                        OnConflictPlan::DoNothing { .. } => {
                            return Ok(QueryOutput::Mutated { affected: 0 });
                        }
                        OnConflictPlan::DoUpdate { patch, .. } => {
                            tx.update(collection, &conflict_id, patch.clone())?;
                            mctx.record_single(collection, &conflict_id);
                            return Ok(QueryOutput::Mutated { affected: 1 });
                        }
                    }
                }
            }
            tx.insert(collection, doc.clone())?;
            mctx.record_single(collection, &doc.id);
            if let Some(items) = output {
                let row = project_output_row(items, Some(&doc.to_object()), None);
                Ok(QueryOutput::Rows {
                    chunks: vec![vec![row]],
                    total_rows: 1,
                })
            } else {
                Ok(QueryOutput::Mutated { affected: 1 })
            }
        }
        PhysicalPlan::PrimaryKeyLookup { collection, id } => {
            let chunks = match tx.get(collection, id)? {
                Some(doc) => {
                    record_scanned_row(stats, limits)?;
                    record_memory_bytes(stats, estimate_doc_bytes(&doc), limits)?;
                    vec![vec![doc.to_object()]]
                }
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
                stats,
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
            let docs = if residual_filter.is_none()
                && sort.as_ref().is_none_or(|s| !s.desc && &s.field == field)
            {
                // `Transaction::index_range_scan_limit` yields exact `(IndexKey ASC, doc.id ASC)`
                // order across main, branch, and RYOW staged paths, matching `sort_docs`.
                tx.index_range_scan_limit(collection, field, lower_ref, upper_ref, *limit)?
            } else {
                tx.index_range_scan(collection, field, lower_ref, upper_ref)?
            };
            finish_read_pipeline(
                docs,
                residual_filter.as_ref(),
                select.as_deref(),
                sort.as_ref(),
                *limit,
                limits,
                cancel,
                stats,
            )
        }
        PhysicalPlan::CompositeIndexLookup {
            collection,
            index_name,
            fields,
            keys,
            residual_filter,
            select,
            limit,
            ..
        } => {
            let docs = tx.composite_index_point_lookup(collection, index_name, fields, keys)?;
            finish_read_pipeline(
                docs,
                residual_filter.as_ref(),
                select.as_deref(),
                None,
                *limit,
                limits,
                cancel,
                stats,
            )
        }
        PhysicalPlan::Update {
            collection,
            scan_plan,
            require_target,
            patch,
            check_exprs,
            output,
        } => {
            let matched = collect_docs_for_mutation(tx, collection, scan_plan, limits, cancel, stats)?;
            if *require_target && matched.is_empty() {
                return Err(VartaError::not_found(format!(
                    "target record not found in '{collection}'"
                )));
            }
            if matched.len() > limits.max_affected_rows {
                return Err(VartaError::resource_limit(format!(
                    "update affected row count {} exceeds max_affected_rows ({})",
                    matched.len(),
                    limits.max_affected_rows
                )));
            }
            mctx.record_docs(collection, &matched);
            let mut out_rows = Vec::new();
            for doc in &matched {
                cancel.check()?;
                let row_obj = doc.to_object();
                let mut resolved_patch = BTreeMap::new();
                for (k, vexpr) in patch {
                    let val = eval_value_expr(&row_obj, vexpr)?.ok_or_else(|| {
                        VartaError::type_error(format!(
                            "update expression for field '{k}' evaluated to missing"
                        ))
                    })?;
                    resolved_patch.insert(k.clone(), val);
                }
                let mut candidate = row_obj.clone();
                if !check_exprs.is_empty() || output.is_some() {
                    for (k, v) in &resolved_patch {
                        candidate.insert(k.clone(), v.clone());
                    }
                }
                if !check_exprs.is_empty() {
                    for chk in check_exprs {
                        if !eval_row_check(&candidate, chk)? {
                            return Err(VartaError::check_violation(
                                ErrorCode::ConstraintViolation,
                                "CHECK constraint violated on UPDATE",
                            ));
                        }
                    }
                }
                tx.update(collection, &doc.id, resolved_patch)?;
                if let Some(items) = output {
                    out_rows.push(project_output_row(items, Some(&candidate), Some(&row_obj)));
                }
            }
            if output.is_some() {
                let total_rows = out_rows.len();
                let chunks = if total_rows == 0 {
                    Vec::new()
                } else {
                    vec![out_rows]
                };
                Ok(QueryOutput::Rows { chunks, total_rows })
            } else {
                Ok(QueryOutput::Mutated {
                    affected: matched.len(),
                })
            }
        }
        PhysicalPlan::Delete {
            collection,
            scan_plan,
            require_target,
            output,
        } => {
            let matched = collect_docs_for_mutation(tx, collection, scan_plan, limits, cancel, stats)?;
            if *require_target && matched.is_empty() {
                return Err(VartaError::not_found(format!(
                    "target record not found in '{collection}'"
                )));
            }
            if matched.len() > limits.max_affected_rows {
                return Err(VartaError::resource_limit(format!(
                    "delete affected row count {} exceeds max_affected_rows ({})",
                    matched.len(),
                    limits.max_affected_rows
                )));
            }
            mctx.record_docs(collection, &matched);
            let mut out_rows = Vec::new();
            for doc in &matched {
                cancel.check()?;
                if let Some(items) = output {
                    out_rows.push(project_output_row(items, None, Some(&doc.to_object())));
                }
                tx.delete(collection, &doc.id)?;
            }
            if output.is_some() {
                let total_rows = out_rows.len();
                let chunks = if total_rows == 0 {
                    Vec::new()
                } else {
                    vec![out_rows]
                };
                Ok(QueryOutput::Rows { chunks, total_rows })
            } else {
                Ok(QueryOutput::Mutated {
                    affected: matched.len(),
                })
            }
        }
        PhysicalPlan::Merge {
            target_collection,
            target_alias,
            source,
            on_condition,
            when_clauses,
            check_exprs,
        } => {
            let (source_rows, source_alias, source_name) = match source {
                BoundMergeSource::Table { collection, alias } => {
                    let docs = tx.scan(collection)?;
                    let mut rows = Vec::with_capacity(docs.len());
                    for d in docs {
                        record_scanned_row(stats, limits)?;
                        rows.push(d.to_object());
                    }
                    (rows, alias.as_deref(), Some(collection.as_str()))
                }
                BoundMergeSource::Subquery { plan, alias } => {
                    let rows = execute_plan_rows_ctx(
                        tx,
                        plan,
                        limits,
                        cancel,
                        stats,
                        &BTreeMap::new(),
                        &[],
                        None,
                        info_schema,
                    )?;
                    (rows, alias.as_deref(), None)
                }
            };

            let target_docs = tx.scan(target_collection)?;
            let mut matched_target_ids: BTreeSet<RecordId> = BTreeSet::new();
            let mut affected = 0usize;

            for src_row in &source_rows {
                cancel.check()?;
                let mut matched_for_source: Vec<&Document> = Vec::new();
                for tdoc in &target_docs {
                    record_scanned_row(stats, limits)?;
                    let t_obj = tdoc.to_object();
                    let pair_ctx = build_merge_pair_ctx(
                        &t_obj,
                        target_collection,
                        target_alias.as_deref(),
                        src_row,
                        source_name,
                        source_alias,
                    );
                    if eval_row(&pair_ctx, on_condition)? {
                        matched_for_source.push(tdoc);
                    }
                }

                if !matched_for_source.is_empty() {
                    for tdoc in matched_for_source {
                        if !matched_target_ids.insert(tdoc.id.clone()) {
                            return Err(VartaError::constraint_violation(format!(
                                "MERGE cardinality violation: multiple source rows matched target record '{}'",
                                tdoc.id.as_str()
                            )));
                        }
                        let t_obj = tdoc.to_object();
                        let pair_ctx = build_merge_pair_ctx(
                            &t_obj,
                            target_collection,
                            target_alias.as_deref(),
                            src_row,
                            source_name,
                            source_alias,
                        );
                        for clause in when_clauses {
                            let BoundMergeWhenClause::Matched { condition, action } = clause else {
                                continue;
                            };
                            let cond_ok = match condition {
                                Some(cond) => eval_row(&pair_ctx, cond)?,
                                None => true,
                            };
                            if !cond_ok {
                                continue;
                            }
                            if affected.saturating_add(1) > limits.max_affected_rows {
                                return Err(VartaError::resource_limit(format!(
                                    "MERGE affected row count exceeds max_affected_rows ({})",
                                    limits.max_affected_rows
                                )));
                            }
                            match action {
                                BoundMergeMatchedAction::Delete => {
                                    tx.delete(target_collection, &tdoc.id)?;
                                    mctx.record_single(target_collection, &tdoc.id);
                                    affected = affected.saturating_add(1);
                                }
                                BoundMergeMatchedAction::Update { assignments } => {
                                    let mut resolved_patch = BTreeMap::new();
                                    for (col, vexpr) in assignments {
                                        let val =
                                            eval_value_expr(&pair_ctx, vexpr)?.unwrap_or(Value::Null);
                                        resolved_patch.insert(col.clone(), val);
                                    }
                                    if !check_exprs.is_empty() {
                                        let mut candidate = t_obj.clone();
                                        for (k, v) in &resolved_patch {
                                            candidate.insert(k.clone(), v.clone());
                                        }
                                        for chk in check_exprs {
                                            if !eval_row_check(&candidate, chk)? {
                                                return Err(VartaError::check_violation(
                                                    ErrorCode::ConstraintViolation,
                                                    "CHECK constraint violated on MERGE UPDATE",
                                                ));
                                            }
                                        }
                                    }
                                    tx.update(target_collection, &tdoc.id, resolved_patch)?;
                                    mctx.record_single(target_collection, &tdoc.id);
                                    affected = affected.saturating_add(1);
                                }
                            }
                            break;
                        }
                    }
                } else {
                    let src_ctx = build_merge_source_only_ctx(src_row, source_name, source_alias);
                    for clause in when_clauses {
                        let BoundMergeWhenClause::NotMatched { condition, action } = clause else {
                            continue;
                        };
                        let cond_ok = match condition {
                            Some(cond) => eval_row(&src_ctx, cond)?,
                            None => true,
                        };
                        if !cond_ok {
                            continue;
                        }
                        if affected.saturating_add(1) > limits.max_affected_rows {
                            return Err(VartaError::resource_limit(format!(
                                "MERGE affected row count exceeds max_affected_rows ({})",
                                limits.max_affected_rows
                            )));
                        }
                        let BoundMergeNotMatchedAction::Insert { columns, values } = action;
                        let mut obj = BTreeMap::new();
                        for (col, vexpr) in columns.iter().zip(values.iter()) {
                            let val = eval_value_expr(&src_ctx, vexpr)?.unwrap_or(Value::Null);
                            obj.insert(col.clone(), val);
                        }
                        obj.entry("_id".to_string()).or_insert_with(|| {
                            Value::String(RecordId::generate().as_str().to_string())
                        });
                        if !check_exprs.is_empty() {
                            for chk in check_exprs {
                                if !eval_row_check(&obj, chk)? {
                                    return Err(VartaError::check_violation(
                                        ErrorCode::ConstraintViolation,
                                        "CHECK constraint violated on MERGE INSERT",
                                    ));
                                }
                            }
                        }
                        let doc = Document::from_object(obj, &Limits::default())?;
                        let inserted_id = tx.insert(target_collection, doc)?;
                        mctx.record_single(target_collection, &inserted_id);
                        affected = affected.saturating_add(1);
                        break;
                    }
                }
            }
            if affected > 1 {
                mctx.multi_record = true;
            }
            Ok(QueryOutput::Mutated { affected })
        }
        PhysicalPlan::Ensure { target, predicate } => {
            let (coll, rec_id) = match target {
                BoundEnsureTarget::Get { collection, id } => (collection.as_str(), id.clone()),
                BoundEnsureTarget::ImplicitCurrent => {
                    if mctx.multi_record || mctx.distinct_count > 1 {
                        return Err(VartaError::unsupported_feature(
                            "cross-record ensure assertions are not supported under Snapshot Isolation (requires P3 serializability M15)",
                        ));
                    }
                    let (coll, id) = mctx.last_target.as_ref().ok_or_else(|| {
                        VartaError::invalid_query(
                            "unqualified ensure requires a preceding single-record mutation or collection.get(id)",
                        )
                    })?;
                    (coll.as_str(), id.clone())
                }
            };
            let doc = tx.get(coll, &rec_id)?.ok_or_else(|| {
                VartaError::assertion_failed(format!(
                    "record '{coll}/{}' not found during ensure assertion",
                    rec_id.as_str()
                ))
            })?;
            if !eval_expr(&doc, predicate)? {
                return Err(VartaError::assertion_failed(format!(
                    "record-local ensure assertion failed on '{coll}/{}'",
                    rec_id.as_str()
                )));
            }
            Ok(QueryOutput::Mutated { affected: 0 })
        }
        PhysicalPlan::TransactionBlock(plans) => {
            let mut total_affected = 0usize;
            let mut rows_chunks: Vec<Vec<BTreeMap<String, Value>>> = Vec::new();
            let mut total_rows = 0usize;
            for step in plans {
                match execute_in_txn_with_ctx(tx, step, limits, cancel, stats, mctx, info_schema)? {
                    QueryOutput::Mutated { affected } => {
                        total_affected = total_affected.saturating_add(affected);
                    }
                    QueryOutput::Rows {
                        chunks,
                        total_rows: n,
                    } => {
                        total_rows = total_rows.saturating_add(n);
                        if total_rows > limits.max_result_rows {
                            return Err(VartaError::resource_limit(format!(
                                "result row count exceeds max_result_rows ({})",
                                limits.max_result_rows
                            )));
                        }
                        rows_chunks.extend(chunks);
                    }
                    QueryOutput::Explain { .. } => {}
                }
            }
            if total_rows > 0 {
                Ok(QueryOutput::Rows {
                    chunks: rows_chunks,
                    total_rows,
                })
            } else {
                Ok(QueryOutput::Mutated {
                    affected: total_affected,
                })
            }
        }
        PhysicalPlan::HashJoin { .. }
        | PhysicalPlan::GroupAggregate { .. }
        | PhysicalPlan::Union { .. }
        | PhysicalPlan::Pipeline { .. }
        | PhysicalPlan::SetOp { .. }
        | PhysicalPlan::WithCtes { .. }
        | PhysicalPlan::CteScan { .. }
        | PhysicalPlan::InfoSchemaScan { .. }
        | PhysicalPlan::DerivedScan { .. }
        | PhysicalPlan::WithSubqueries { .. } => {
            let empty_ctes = BTreeMap::new();
            let rows = execute_plan_rows_ctx_pos(
                tx,
                plan,
                limits,
                cancel,
                stats,
                &empty_ctes,
                &[],
                None,
                info_schema,
                pos_out,
            )?;
            if rows.len() > limits.max_result_rows {
                return Err(VartaError::resource_limit(format!(
                    "result row count exceeds max_result_rows ({})",
                    limits.max_result_rows
                )));
            }
            chunk_rows(rows, limits)
        }
        PhysicalPlan::CreateCollection { .. }
        | PhysicalPlan::DropCollection { .. }
        | PhysicalPlan::CreateTable { .. }
        | PhysicalPlan::CreateIndex { .. }
        | PhysicalPlan::Begin
        | PhysicalPlan::Commit
        | PhysicalPlan::Rollback => Err(VartaError::invalid_query(
            "DDL and transaction control statements must be executed via Session/TransactionManager",
        )),
    }
}

fn build_merge_pair_ctx(
    target_row: &BTreeMap<String, Value>,
    target_collection: &str,
    target_alias: Option<&str>,
    src_row: &BTreeMap<String, Value>,
    source_name: Option<&str>,
    source_alias: Option<&str>,
) -> BTreeMap<String, Value> {
    let mut ctx = BTreeMap::new();
    for (k, v) in target_row {
        if !src_row.contains_key(k) {
            ctx.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in src_row {
        if !target_row.contains_key(k) {
            ctx.insert(k.clone(), v.clone());
        }
    }
    let t_obj = Value::Object(target_row.clone());
    ctx.insert(target_collection.to_string(), t_obj.clone());
    if let Some(ta) = target_alias {
        ctx.insert(ta.to_string(), t_obj);
    }
    let s_obj = Value::Object(src_row.clone());
    if let Some(sn) = source_name {
        if sn != target_collection || source_alias.is_none() {
            ctx.insert(sn.to_string(), s_obj.clone());
        }
    }
    if let Some(sa) = source_alias {
        ctx.insert(sa.to_string(), s_obj);
    }
    ctx
}

fn build_merge_source_only_ctx(
    src_row: &BTreeMap<String, Value>,
    source_name: Option<&str>,
    source_alias: Option<&str>,
) -> BTreeMap<String, Value> {
    let mut ctx = src_row.clone();
    let s_obj = Value::Object(src_row.clone());
    if let Some(sn) = source_name {
        ctx.insert(sn.to_string(), s_obj.clone());
    }
    if let Some(sa) = source_alias {
        ctx.insert(sa.to_string(), s_obj);
    }
    ctx
}

fn collect_docs_for_mutation(
    tx: &mut Transaction,
    collection: &str,
    scan_plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    stats: &mut ExecutionStats,
) -> Result<Vec<Document>> {
    cancel.check()?;
    let (docs, filter) = match scan_plan {
        PhysicalPlan::PrimaryKeyLookup { collection, id } => {
            record_scanned_row(stats, limits)?;
            return Ok(match tx.get(collection, id)? {
                Some(doc) => vec![doc],
                None => Vec::new(),
            });
        }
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
        PhysicalPlan::CompositeIndexLookup {
            collection,
            index_name,
            fields,
            keys,
            residual_filter,
            ..
        } => (
            tx.composite_index_point_lookup(collection, index_name, fields, keys)?,
            residual_filter.as_ref(),
        ),
        PhysicalPlan::Pipeline { .. } => {
            let rows = execute_plan_rows(tx, scan_plan, limits, cancel, stats)?;
            let mut docs = Vec::with_capacity(rows.len());
            for row in rows {
                cancel.check()?;
                if let Some(Value::String(id_str)) = row.get("_id") {
                    let rec_id = RecordId::new(id_str.clone(), &Limits::default())?;
                    if let Some(doc) = tx.get(collection, &rec_id)? {
                        if docs.len() >= limits.max_affected_rows {
                            return Err(VartaError::resource_limit(format!(
                                "mutation exceeds max_affected_rows ({})",
                                limits.max_affected_rows
                            )));
                        }
                        docs.push(doc);
                    }
                }
            }
            return Ok(docs);
        }
        _ => {
            return Err(VartaError::internal("invalid mutation input plan"));
        }
    };

    let mut matched = Vec::new();
    for doc in docs {
        cancel.check()?;
        record_scanned_row(stats, limits)?;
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

#[allow(clippy::too_many_arguments)]
fn finish_read_pipeline(
    docs: Vec<Document>,
    filter: Option<&BoundExpr>,
    select: Option<&[String]>,
    sort: Option<&SortSpec>,
    limit: Option<usize>,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    stats: &mut ExecutionStats,
) -> Result<QueryOutput> {
    let mut filtered = Vec::new();
    let mut sort_bytes = 0usize;

    for doc in docs {
        cancel.check()?;
        record_scanned_row(stats, limits)?;
        let keep = match filter {
            Some(expr) => eval_expr(&doc, expr)?,
            None => true,
        };
        if !keep {
            continue;
        }
        let doc_bytes = estimate_doc_bytes(&doc);
        record_memory_bytes(stats, doc_bytes, limits)?;
        if sort.is_some() {
            sort_bytes = sort_bytes.saturating_add(doc_bytes);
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
        if (sort.is_none() || limit.is_none()) && filtered.len() > limits.max_result_rows {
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
                if sorted_rows.len() > limits.max_result_rows {
                    return Err(VartaError::resource_limit(format!(
                        "result row count exceeds max_result_rows ({})",
                        limits.max_result_rows
                    )));
                }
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
        if filtered.len() > limits.max_result_rows {
            return Err(VartaError::resource_limit(format!(
                "result row count exceeds max_result_rows ({})",
                limits.max_result_rows
            )));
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
    stats: &mut ExecutionStats,
) -> Result<Vec<BTreeMap<String, Value>>> {
    let empty_ctes = BTreeMap::new();
    let empty_info = BTreeMap::new();
    execute_plan_rows_ctx(
        tx,
        plan,
        limits,
        cancel,
        stats,
        &empty_ctes,
        &[],
        None,
        &empty_info,
    )
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn execute_plan_rows_ctx(
    tx: &mut Transaction,
    plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    stats: &mut ExecutionStats,
    ctes: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    subqueries: &[(PhysicalPlan, Option<String>)],
    outer_row: Option<&BTreeMap<String, Value>>,
    info_schema: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
) -> Result<Vec<BTreeMap<String, Value>>> {
    execute_plan_rows_ctx_pos(
        tx,
        plan,
        limits,
        cancel,
        stats,
        ctes,
        subqueries,
        outer_row,
        info_schema,
        None,
    )
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn execute_plan_rows_ctx_pos(
    tx: &mut Transaction,
    plan: &PhysicalPlan,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    stats: &mut ExecutionStats,
    ctes: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    subqueries: &[(PhysicalPlan, Option<String>)],
    outer_row: Option<&BTreeMap<String, Value>>,
    info_schema: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    pos_out: Option<&mut Option<PositionalRows>>,
) -> Result<Vec<BTreeMap<String, Value>>> {
    cancel.check()?;
    match plan {
        PhysicalPlan::CollectionScan {
            collection,
            filter,
            select,
            sort,
            limit,
        } if outer_row.is_some() || !subqueries.is_empty() => {
            let docs = tx.scan(collection)?;
            let mut rows = Vec::new();
            for doc in docs {
                cancel.check()?;
                record_scanned_row(stats, limits)?;
                let obj = doc.to_object();
                let keep = if let Some(ref f) = filter {
                    let mut run_sub =
                        |sub_idx: usize, cur_outer: Option<&BTreeMap<String, Value>>| {
                            let (sub_plan, outer_alias) =
                                subqueries.get(sub_idx).ok_or_else(|| {
                                    VartaError::invalid_query(format!(
                                        "missing subquery at index {sub_idx}"
                                    ))
                                })?;
                            let eff_outer = cur_outer.or(outer_row).map(|r| {
                                let mut m = r.clone();
                                if let Some(al) = outer_alias {
                                    m.entry(al.clone())
                                        .or_insert_with(|| Value::Object(r.clone()));
                                }
                                m
                            });
                            execute_plan_rows_ctx(
                                tx,
                                sub_plan,
                                limits,
                                cancel,
                                stats,
                                ctes,
                                subqueries,
                                eff_outer.as_ref(),
                                info_schema,
                            )
                        };
                    eval_row_with_ctx(&obj, outer_row, f, &mut run_sub)?
                } else {
                    true
                };
                if keep {
                    record_memory_bytes(stats, estimate_doc_bytes(&doc), limits)?;
                    rows.push(obj);
                }
            }
            finish_row_pipeline(rows, select.as_deref(), sort.as_ref(), *limit, limits)
        }
        PhysicalPlan::HashJoin {
            left,
            right,
            left_alias,
            right_alias,
            left_field,
            right_field,
            join_type,
            extra_on,
            mode,
            right_schema_fields,
            select,
            sort,
            limit,
        } => {
            let left_rows = execute_plan_rows_ctx(
                tx,
                left,
                limits,
                cancel,
                stats,
                ctes,
                subqueries,
                outer_row,
                info_schema,
            )?;
            let right_rows = execute_plan_rows_ctx(
                tx,
                right,
                limits,
                cancel,
                stats,
                ctes,
                subqueries,
                outer_row,
                info_schema,
            )?;

            if *join_type == JoinType::Cross {
                let mut joined = Vec::new();
                for l in &left_rows {
                    cancel.check()?;
                    for r in &right_rows {
                        let mut merged = l.clone();
                        merged
                            .entry(left_alias.clone())
                            .or_insert_with(|| Value::Object(l.clone()));
                        merged.insert(right_alias.clone(), Value::Object(r.clone()));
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
                return Ok(joined);
            }

            let (eff_left_field, eff_right_field) = orient_join_fields(
                left_field,
                right_field,
                left_alias,
                right_alias,
                &left_rows,
                &right_rows,
            );
            let mut left_cols: BTreeSet<String> = BTreeSet::new();
            for l in &left_rows {
                for k in l.keys() {
                    left_cols.insert(k.clone());
                }
            }
            let mut right_cols: BTreeSet<String> = right_schema_fields.iter().cloned().collect();
            let mut right_map: HashMap<IndexKey, Vec<(usize, BTreeMap<String, Value>)>> =
                HashMap::new();
            for (idx, r) in right_rows.iter().enumerate() {
                cancel.check()?;
                for k in r.keys() {
                    right_cols.insert(k.clone());
                }
                if let Some(val) = resolve_join_key(r, eff_right_field, right_alias) {
                    if !matches!(val, Value::Null) {
                        let key = val.to_index_key()?;
                        right_map.entry(key).or_default().push((idx, r.clone()));
                    }
                }
            }

            let mut right_matched = vec![false; right_rows.len()];
            let mut joined = Vec::new();
            for l in &left_rows {
                cancel.check()?;
                let matched_rows = resolve_join_key(l, eff_left_field, left_alias)
                    .filter(|val| !matches!(val, Value::Null))
                    .map(|val| val.to_index_key())
                    .transpose()?
                    .and_then(|key| right_map.get(&key));

                let mut matched_any = false;
                if let Some(matches) = matched_rows {
                    for (idx, r) in matches {
                        let mut merged = l.clone();
                        merged
                            .entry(left_alias.clone())
                            .or_insert_with(|| Value::Object(l.clone()));
                        merged.insert(right_alias.clone(), Value::Object(r.clone()));
                        for (k, v) in r {
                            merged.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                        if let Some(ref pred) = extra_on {
                            let mut run_sub =
                                |sub_idx: usize, cur_outer: Option<&BTreeMap<String, Value>>| {
                                    let (sub_plan, outer_alias) =
                                        subqueries.get(sub_idx).ok_or_else(|| {
                                            VartaError::invalid_query(format!(
                                                "missing subquery at index {sub_idx}"
                                            ))
                                        })?;
                                    let eff_outer = cur_outer.or(outer_row).map(|row| {
                                        let mut m = row.clone();
                                        if let Some(al) = outer_alias {
                                            m.entry(al.clone())
                                                .or_insert_with(|| Value::Object(row.clone()));
                                        }
                                        m
                                    });
                                    execute_plan_rows_ctx(
                                        tx,
                                        sub_plan,
                                        limits,
                                        cancel,
                                        stats,
                                        ctes,
                                        subqueries,
                                        eff_outer.as_ref(),
                                        info_schema,
                                    )
                                };
                            if !eval_row_with_ctx(&merged, outer_row, pred, &mut run_sub)? {
                                continue;
                            }
                        }
                        matched_any = true;
                        right_matched[*idx] = true;
                        joined.push(merged);
                        if joined.len() > limits.max_result_rows {
                            return Err(VartaError::resource_limit(format!(
                                "join result count exceeds max_result_rows ({})",
                                limits.max_result_rows
                            )));
                        }
                    }
                }
                if !matched_any && matches!(*join_type, JoinType::Left | JoinType::Full) {
                    let mut merged = l.clone();
                    merged
                        .entry(left_alias.clone())
                        .or_insert_with(|| Value::Object(l.clone()));
                    if *mode == SemanticMode::Sql {
                        let mut right_nulls = BTreeMap::new();
                        for col in &right_cols {
                            right_nulls.insert(col.clone(), Value::Null);
                            merged.entry(col.clone()).or_insert(Value::Null);
                        }
                        merged.insert(right_alias.clone(), Value::Object(right_nulls));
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
            if matches!(*join_type, JoinType::Right | JoinType::Full) {
                for (idx, r) in right_rows.iter().enumerate() {
                    if !right_matched[idx] {
                        let mut merged = r.clone();
                        if *mode == SemanticMode::Sql {
                            let mut left_nulls = BTreeMap::new();
                            for col in &left_cols {
                                left_nulls.insert(col.clone(), Value::Null);
                                merged.entry(col.clone()).or_insert(Value::Null);
                            }
                            merged.insert(left_alias.clone(), Value::Object(left_nulls));
                        }
                        merged.insert(right_alias.clone(), Value::Object(r.clone()));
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
            mode,
            select,
            sort,
            limit,
        } => {
            let out_rows = if outer_row.is_none() && subqueries.is_empty() {
                if let PhysicalPlan::CollectionScan {
                    collection,
                    filter,
                    select: None,
                    sort: None,
                    limit: None,
                } = input.as_ref()
                {
                    execute_streaming_group_agg(
                        tx,
                        collection,
                        filter.as_ref(),
                        group_by,
                        agg,
                        *mode,
                        limits,
                        cancel,
                        stats,
                    )?
                } else {
                    execute_materialized_group_agg(
                        tx,
                        input,
                        group_by,
                        agg,
                        *mode,
                        limits,
                        cancel,
                        stats,
                        ctes,
                        subqueries,
                        outer_row,
                        info_schema,
                    )?
                }
            } else {
                execute_materialized_group_agg(
                    tx,
                    input,
                    group_by,
                    agg,
                    *mode,
                    limits,
                    cancel,
                    stats,
                    ctes,
                    subqueries,
                    outer_row,
                    info_schema,
                )?
            };

            finish_row_pipeline(out_rows, select.as_deref(), sort.as_ref(), *limit, limits)
        }
        PhysicalPlan::Union { left, right } => {
            let mut rows = execute_plan_rows_ctx(
                tx,
                left,
                limits,
                cancel,
                stats,
                ctes,
                subqueries,
                outer_row,
                info_schema,
            )?;
            let right_rows = execute_plan_rows_ctx(
                tx,
                right,
                limits,
                cancel,
                stats,
                ctes,
                subqueries,
                outer_row,
                info_schema,
            )?;
            rows.extend(right_rows);
            if rows.len() > limits.max_result_rows {
                return Err(VartaError::resource_limit(format!(
                    "union result count exceeds max_result_rows ({})",
                    limits.max_result_rows
                )));
            }
            Ok(rows)
        }
        PhysicalPlan::SetOp {
            left,
            op,
            all,
            right,
        } => {
            let left_rows = execute_plan_rows_ctx(
                tx,
                left,
                limits,
                cancel,
                stats,
                ctes,
                subqueries,
                outer_row,
                info_schema,
            )?;
            let right_rows = execute_plan_rows_ctx(
                tx,
                right,
                limits,
                cancel,
                stats,
                ctes,
                subqueries,
                outer_row,
                info_schema,
            )?;
            let out = execute_set_op(left_rows, right_rows, *op, *all)?;
            if out.len() > limits.max_result_rows {
                return Err(VartaError::resource_limit(format!(
                    "set operation result count exceeds max_result_rows ({})",
                    limits.max_result_rows
                )));
            }
            Ok(out)
        }
        PhysicalPlan::WithCtes {
            ctes: cte_plans,
            body,
        } => {
            let mut next_ctes = ctes.clone();
            for (name, cte_plan) in cte_plans {
                let rows = execute_plan_rows_ctx(
                    tx,
                    cte_plan,
                    limits,
                    cancel,
                    stats,
                    &next_ctes,
                    subqueries,
                    outer_row,
                    info_schema,
                )?;
                next_ctes.insert(name.clone(), rows);
            }
            execute_plan_rows_ctx_pos(
                tx,
                body,
                limits,
                cancel,
                stats,
                &next_ctes,
                subqueries,
                outer_row,
                info_schema,
                pos_out,
            )
        }
        PhysicalPlan::CteScan { name, alias, .. } => {
            let base_rows = ctes.get(name).ok_or_else(|| {
                VartaError::invalid_query(format!("unknown CTE '{name}' during execution"))
            })?;
            let qual = alias.as_deref().unwrap_or(name.as_str());
            let mut out = Vec::with_capacity(base_rows.len());
            for row in base_rows {
                let mut cloned = row.clone();
                cloned
                    .entry(qual.to_string())
                    .or_insert_with(|| Value::Object(row.clone()));
                out.push(cloned);
            }
            Ok(out)
        }
        PhysicalPlan::InfoSchemaScan { view, alias } => {
            let view_lower = view.to_ascii_lowercase();
            let base_rows = info_schema
                .get(&view_lower)
                .or_else(|| info_schema.get(view))
                .ok_or_else(|| {
                    VartaError::unsupported_feature(format!(
                        "INFORMATION_SCHEMA/pg_catalog view '{view}' is not populated in this context"
                    ))
                })?;
            if let Some(al) = alias {
                let mut out = Vec::with_capacity(base_rows.len());
                for row in base_rows {
                    let mut cloned = row.clone();
                    cloned
                        .entry(al.clone())
                        .or_insert_with(|| Value::Object(row.clone()));
                    out.push(cloned);
                }
                Ok(out)
            } else {
                Ok(base_rows.clone())
            }
        }
        PhysicalPlan::DerivedScan { inner, alias } => {
            let base_rows = execute_plan_rows_ctx(
                tx,
                inner,
                limits,
                cancel,
                stats,
                ctes,
                subqueries,
                outer_row,
                info_schema,
            )?;
            if let Some(al) = alias {
                let mut out = Vec::with_capacity(base_rows.len());
                for row in base_rows {
                    let mut cloned = row.clone();
                    cloned
                        .entry(al.clone())
                        .or_insert_with(|| Value::Object(row.clone()));
                    out.push(cloned);
                }
                Ok(out)
            } else {
                Ok(base_rows)
            }
        }
        PhysicalPlan::WithSubqueries {
            subqueries: local_subs,
            inner,
        } => execute_plan_rows_ctx_pos(
            tx,
            inner,
            limits,
            cancel,
            stats,
            ctes,
            local_subs,
            outer_row,
            info_schema,
            pos_out,
        ),
        PhysicalPlan::Pipeline {
            input,
            stages,
            mode,
        } => {
            let base_rows = execute_plan_rows_ctx(
                tx,
                input,
                limits,
                cancel,
                stats,
                ctes,
                subqueries,
                outer_row,
                info_schema,
            )?;
            let mut items: Vec<(String, BTreeMap<String, Value>)> = base_rows
                .into_iter()
                .map(|r| {
                    let tie = match r.get("_id") {
                        Some(Value::String(id)) => id.clone(),
                        _ => String::new(),
                    };
                    (tie, r)
                })
                .collect();
            let collect_pos = pos_out.is_some();
            let mut pos_cols: Option<Vec<String>> = None;
            let mut pos_rows: Option<Vec<Vec<Value>>> = None;

            for stage in stages {
                cancel.check()?;
                match stage {
                    PhysicalStage::Filter(expr) => {
                        let mut kept = Vec::with_capacity(items.len());
                        let mut keep_flags = if pos_rows.is_some() {
                            Vec::with_capacity(items.len())
                        } else {
                            Vec::new()
                        };
                        for (tie, row) in items {
                            let matched = if !subqueries.is_empty() || outer_row.is_some() {
                                let mut run_sub =
                                    |sub_idx: usize, cur_outer: Option<&BTreeMap<String, Value>>| {
                                        let (sub_plan, outer_alias) =
                                            subqueries.get(sub_idx).ok_or_else(|| {
                                                VartaError::invalid_query(format!(
                                                    "missing subquery at index {sub_idx}"
                                                ))
                                            })?;
                                        let eff_outer = cur_outer.or(outer_row).map(|r| {
                                            let mut m = r.clone();
                                            if let Some(al) = outer_alias {
                                                m.entry(al.clone())
                                                    .or_insert_with(|| Value::Object(r.clone()));
                                            }
                                            m
                                        });
                                        execute_plan_rows_ctx(
                                            tx,
                                            sub_plan,
                                            limits,
                                            cancel,
                                            stats,
                                            ctes,
                                            subqueries,
                                            eff_outer.as_ref(),
                                            info_schema,
                                        )
                                    };
                                eval_row_with_ctx(&row, outer_row, expr, &mut run_sub)?
                            } else {
                                eval_row(&row, expr)?
                            };
                            if pos_rows.is_some() {
                                keep_flags.push(matched);
                            }
                            if matched {
                                kept.push((tie, row));
                            }
                        }
                        items = kept;
                        if let Some(prev_pos) = pos_rows.take() {
                            pos_rows = Some(
                                prev_pos
                                    .into_iter()
                                    .zip(keep_flags)
                                    .filter_map(|(r, keep)| if keep { Some(r) } else { None })
                                    .collect(),
                            );
                        }
                    }
                    PhysicalStage::Project(proj_items) => {
                        let mut projected = Vec::with_capacity(items.len());
                        let mut next_pos = if collect_pos {
                            Vec::with_capacity(items.len())
                        } else {
                            Vec::new()
                        };
                        for (tie, row) in items {
                            let mut out = BTreeMap::new();
                            let mut pvals = if collect_pos {
                                Vec::with_capacity(proj_items.len())
                            } else {
                                Vec::new()
                            };
                            for p in proj_items {
                                if let Some(ref expr) = p.expr {
                                    let val_opt = if !subqueries.is_empty() || outer_row.is_some() {
                                        let mut run_sub = |sub_idx: usize,
                                                           cur_outer: Option<
                                            &BTreeMap<String, Value>,
                                        >| {
                                            let (sub_plan, outer_alias) =
                                                subqueries.get(sub_idx).ok_or_else(|| {
                                                    VartaError::invalid_query(format!(
                                                        "missing subquery at index {sub_idx}"
                                                    ))
                                                })?;
                                            let eff_outer = cur_outer.or(outer_row).map(|r| {
                                                let mut m = r.clone();
                                                if let Some(al) = outer_alias {
                                                    m.entry(al.clone())
                                                        .or_insert_with(|| Value::Object(r.clone()));
                                                }
                                                m
                                            });
                                            execute_plan_rows_ctx(
                                                tx,
                                                sub_plan,
                                                limits,
                                                cancel,
                                                stats,
                                                ctes,
                                                subqueries,
                                                eff_outer.as_ref(),
                                                info_schema,
                                            )
                                        };
                                        eval_value_expr_with_ctx(
                                            &row,
                                            outer_row,
                                            expr,
                                            &mut run_sub,
                                        )?
                                    } else {
                                        eval_value_expr(&row, expr)?
                                    };
                                    if let Some(val) = val_opt {
                                        if collect_pos {
                                            pvals.push(val.clone());
                                        }
                                        out.insert(p.output_name.clone(), val);
                                    } else {
                                        if collect_pos {
                                            pvals.push(Value::Null);
                                        }
                                        if *mode == SemanticMode::Sql {
                                            out.insert(p.output_name.clone(), Value::Null);
                                        }
                                    }
                                } else if let Some(v) = row_get_path(&row, &p.path) {
                                    if collect_pos {
                                        pvals.push(v.clone());
                                    }
                                    out.insert(p.output_name.clone(), v.clone());
                                } else {
                                    if collect_pos {
                                        pvals.push(Value::Null);
                                    }
                                    if *mode == SemanticMode::Sql {
                                        out.insert(p.output_name.clone(), Value::Null);
                                    }
                                }
                            }
                            projected.push((tie, out));
                            if collect_pos {
                                next_pos.push(pvals);
                            }
                        }
                        items = projected;
                        if collect_pos {
                            pos_cols =
                                Some(proj_items.iter().map(|p| p.output_name.clone()).collect());
                            pos_rows = Some(next_pos);
                        }
                    }
                    PhysicalStage::Distinct => {
                        let mut deduped = Vec::with_capacity(items.len());
                        if let Some(prev_pos) = pos_rows.take() {
                            let mut seen_pos = BTreeSet::new();
                            let mut deduped_pos = Vec::with_capacity(prev_pos.len());
                            for ((tie, row), pr) in items.into_iter().zip(prev_pos) {
                                if seen_pos.insert(row_values_dedup_key(&pr)?) {
                                    deduped.push((tie, row));
                                    deduped_pos.push(pr);
                                }
                            }
                            pos_rows = Some(deduped_pos);
                        } else {
                            let mut seen_named = BTreeSet::new();
                            for (tie, row) in items {
                                if seen_named.insert(row_dedup_key(&row)?) {
                                    deduped.push((tie, row));
                                }
                            }
                        }
                        items = deduped;
                    }
                    PhysicalStage::Sort(keys) => {
                        let est_bytes: usize =
                            items.iter().map(|(_, r)| estimate_row_bytes(r)).sum();
                        if est_bytes > limits.max_sort_memory_bytes {
                            if pos_rows.is_none() {
                                if let (Some(ref spill_dir), [single]) =
                                    (&limits.spill_dir, keys.as_slice())
                                {
                                    let mut sorter = EncryptedSpillSorter::new(
                                        spill_dir,
                                        EncryptionKey::generate(),
                                        single.descending,
                                        limits.max_sort_memory_bytes.max(1),
                                        Limits::default(),
                                    )?;
                                    for (tie, row) in items {
                                        let key = match row_get_path(&row, &single.field) {
                                            None => IndexKey::Missing,
                                            Some(v) => v.to_index_key()?,
                                        };
                                        let row_bytes = estimate_row_bytes(&row);
                                        sorter.push(key, tie, row, row_bytes)?;
                                    }
                                    let sorted = sorter.finish(&single.field, None)?;
                                    items = sorted
                                        .into_iter()
                                        .map(|r| {
                                            let tie = match r.get("_id") {
                                                Some(Value::String(id)) => id.clone(),
                                                _ => String::new(),
                                            };
                                            (tie, r)
                                        })
                                        .collect();
                                    continue;
                                }
                            }
                            return Err(VartaError::resource_limit(format!(
                                "sort memory {est_bytes} exceeds max_sort_memory_bytes ({})",
                                limits.max_sort_memory_bytes
                            )));
                        }

                        // Validate sort key types are compatible across present non-null values.
                        for k in keys {
                            let mut expected_ty = None;
                            for (_, row) in &items {
                                if let Some(val) = row_get_path(row, &k.field) {
                                    if !matches!(val, Value::Null) {
                                        let ty = val.field_type();
                                        if let Some(prev) = expected_ty {
                                            if prev != ty {
                                                return Err(VartaError::type_error(format!(
                                                    "incompatible types in sort key '{}': {:?} vs {:?}",
                                                    k.field, prev, ty
                                                )));
                                            }
                                        } else {
                                            expected_ty = Some(ty);
                                        }
                                    }
                                }
                            }
                        }

                        if let Some(prev_pos) = pos_rows.take() {
                            let mut order: Vec<usize> = (0..items.len()).collect();
                            order.sort_by(|&a, &b| {
                                let (tie_a, row_a) = &items[a];
                                let (tie_b, row_b) = &items[b];
                                for k in keys {
                                    let ord = cmp_sort_values(
                                        row_get_path(row_a, &k.field),
                                        row_get_path(row_b, &k.field),
                                        k.descending,
                                        k.nulls_first,
                                        *mode,
                                    );
                                    if ord != std::cmp::Ordering::Equal {
                                        return ord;
                                    }
                                }
                                tie_a.cmp(tie_b)
                            });
                            let mut old_items: Vec<Option<(String, BTreeMap<String, Value>)>> =
                                items.into_iter().map(Some).collect();
                            items = order
                                .iter()
                                .filter_map(|&idx| old_items[idx].take())
                                .collect();
                            let mut old_pos: Vec<Option<Vec<Value>>> =
                                prev_pos.into_iter().map(Some).collect();
                            pos_rows = Some(
                                order
                                    .iter()
                                    .filter_map(|&idx| old_pos[idx].take())
                                    .collect(),
                            );
                        } else {
                            items.sort_by(|(tie_a, row_a), (tie_b, row_b)| {
                                for k in keys {
                                    let ord = cmp_sort_values(
                                        row_get_path(row_a, &k.field),
                                        row_get_path(row_b, &k.field),
                                        k.descending,
                                        k.nulls_first,
                                        *mode,
                                    );
                                    if ord != std::cmp::Ordering::Equal {
                                        return ord;
                                    }
                                }
                                tie_a.cmp(tie_b)
                            });
                        }
                    }
                    PhysicalStage::Offset(n) => {
                        if *n >= items.len() {
                            items.clear();
                            if let Some(ref mut pr) = pos_rows {
                                pr.clear();
                            }
                        } else if *n > 0 {
                            items.drain(..*n);
                            if let Some(ref mut pr) = pos_rows {
                                pr.drain(..*n);
                            }
                        }
                    }
                    PhysicalStage::Limit(n) => {
                        items.truncate(*n);
                        if let Some(ref mut pr) = pos_rows {
                            pr.truncate(*n);
                        }
                    }
                }
            }

            if let (Some(target), Some(columns), Some(rows)) = (pos_out, pos_cols, pos_rows) {
                *target = Some(PositionalRows { columns, rows });
            }

            Ok(items.into_iter().map(|(_, r)| r).collect())
        }
        other => match execute_in_txn_inner(tx, other, limits, cancel, stats) {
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

fn orient_join_fields<'a>(
    left_field: &'a str,
    right_field: &'a str,
    left_alias: &str,
    right_alias: &str,
    left_rows: &[BTreeMap<String, Value>],
    right_rows: &[BTreeMap<String, Value>],
) -> (&'a str, &'a str) {
    let lf_matches_left = field_has_alias_prefix(left_field, left_alias);
    let rf_matches_right = field_has_alias_prefix(right_field, right_alias);
    let lf_matches_right = field_has_alias_prefix(left_field, right_alias);
    let rf_matches_left = field_has_alias_prefix(right_field, left_alias);

    if (lf_matches_right || rf_matches_left) && !(lf_matches_left || rf_matches_right) {
        return (right_field, left_field);
    }
    if lf_matches_left || rf_matches_right {
        return (left_field, right_field);
    }
    if let (Some(l0), Some(r0)) = (left_rows.first(), right_rows.first()) {
        let lf_on_l = resolve_join_key(l0, left_field, left_alias).is_some();
        let rf_on_r = resolve_join_key(r0, right_field, right_alias).is_some();
        let lf_on_r = resolve_join_key(r0, left_field, right_alias).is_some();
        let rf_on_l = resolve_join_key(l0, right_field, left_alias).is_some();
        if (!lf_on_l && !rf_on_r) && (lf_on_r && rf_on_l) {
            return (right_field, left_field);
        }
    }
    (left_field, right_field)
}

fn field_has_alias_prefix(field: &str, alias: &str) -> bool {
    field
        .split_once('.')
        .is_some_and(|(prefix, _)| prefix == alias)
}

fn resolve_join_key<'a>(
    row: &'a BTreeMap<String, Value>,
    field: &str,
    alias: &str,
) -> Option<&'a Value> {
    if let Some(rest) = field.strip_prefix(alias).and_then(|s| s.strip_prefix('.')) {
        if let Some(v) = row_get_path(row, rest) {
            return Some(v);
        }
    }
    row_get_path(row, field)
}

enum StreamingAggState {
    Count(usize),
    Min(Option<(IndexKey, Value)>),
    Max(Option<(IndexKey, Value)>),
    SumOrAvg {
        is_avg: bool,
        count: usize,
        sum_int: i128,
        sum_float: f64,
        has_float: bool,
        sum_dec: Option<Decimal>,
    },
}

impl StreamingAggState {
    fn new(func: AggFunc) -> Self {
        match func {
            AggFunc::Count => Self::Count(0),
            AggFunc::Min => Self::Min(None),
            AggFunc::Max => Self::Max(None),
            AggFunc::Sum => Self::SumOrAvg {
                is_avg: false,
                count: 0,
                sum_int: 0,
                sum_float: 0.0,
                has_float: false,
                sum_dec: None,
            },
            AggFunc::Avg => Self::SumOrAvg {
                is_avg: true,
                count: 0,
                sum_int: 0,
                sum_float: 0.0,
                has_float: false,
                sum_dec: None,
            },
        }
    }

    fn update(&mut self, doc: &Document, spec: &AggSpec) -> Result<()> {
        match self {
            Self::Count(cnt) => {
                let hit = match &spec.field {
                    None => true,
                    Some(f) => doc_has_non_null_path(doc, f),
                };
                if hit {
                    *cnt = cnt.saturating_add(1);
                }
                Ok(())
            }
            Self::Min(best) => {
                let field = spec
                    .field
                    .as_deref()
                    .ok_or_else(|| VartaError::invalid_query("aggregate requires target field"))?;
                if let Some(v) = doc_get_path_borrowed(doc, field) {
                    if !matches!(v, Value::Null) {
                        let k = v.to_index_key()?;
                        if best.as_ref().is_none_or(|(bk, _)| k < *bk) {
                            *best = Some((k, v.clone()));
                        }
                    }
                }
                Ok(())
            }
            Self::Max(best) => {
                let field = spec
                    .field
                    .as_deref()
                    .ok_or_else(|| VartaError::invalid_query("aggregate requires target field"))?;
                if let Some(v) = doc_get_path_borrowed(doc, field) {
                    if !matches!(v, Value::Null) {
                        let k = v.to_index_key()?;
                        if best.as_ref().is_none_or(|(bk, _)| k > *bk) {
                            *best = Some((k, v.clone()));
                        }
                    }
                }
                Ok(())
            }
            Self::SumOrAvg {
                count,
                sum_int,
                sum_float,
                has_float,
                sum_dec,
                ..
            } => {
                let field = spec
                    .field
                    .as_deref()
                    .ok_or_else(|| VartaError::invalid_query("aggregate requires target field"))?;
                let val_opt = doc_get_path_borrowed(doc, field);
                let Some(v) = val_opt else {
                    return Ok(());
                };
                if matches!(v, Value::Null) {
                    return Ok(());
                }
                *count = count.saturating_add(1);
                match v {
                    Value::Int(i) => {
                        *sum_int = sum_int
                            .checked_add(i128::from(*i))
                            .ok_or_else(|| VartaError::numeric_overflow("integer sum overflow"))?;
                    }
                    Value::Float(f) => {
                        *has_float = true;
                        *sum_float += f.get();
                    }
                    Value::Decimal(d) => {
                        *sum_dec = Some(match *sum_dec {
                            None => *d,
                            Some(acc) => acc.checked_add(*d)?,
                        });
                    }
                    _ => {
                        return Err(VartaError::type_error(format!(
                            "sum/avg requires numeric field '{field}'"
                        )));
                    }
                }
                Ok(())
            }
        }
    }

    fn finish(self) -> Result<Value> {
        match self {
            Self::Count(cnt) => Ok(Value::Int(i64::try_from(cnt).unwrap_or(i64::MAX))),
            Self::Min(best) | Self::Max(best) => Ok(best.map_or(Value::Null, |(_, v)| v)),
            Self::SumOrAvg {
                is_avg,
                count,
                sum_int,
                sum_float,
                has_float,
                sum_dec,
            } => {
                if count == 0 {
                    return Ok(Value::Null);
                }
                if has_float && sum_dec.is_some() {
                    return Err(VartaError::type_error(
                        "implicit mixed aggregate between Decimal and Float is forbidden; use explicit cast(...)",
                    ));
                }
                if has_float {
                    let total = sum_float + (sum_int as f64);
                    let out = if is_avg {
                        total / (count as f64)
                    } else {
                        total
                    };
                    return FiniteF64::new(out)
                        .map(Value::Float)
                        .map_err(|_| VartaError::numeric_overflow("float sum/avg overflow"));
                }
                if let Some(dec) = sum_dec {
                    let int_dec = Decimal::new(sum_int, 0)?;
                    let total_dec = dec.checked_add(int_dec)?;
                    if is_avg {
                        let avg = (total_dec.mantissa() as f64)
                            / 10f64.powi(i32::from(total_dec.scale()))
                            / (count as f64);
                        return FiniteF64::new(avg)
                            .map(Value::Float)
                            .map_err(|_| VartaError::numeric_overflow("decimal avg overflow"));
                    }
                    return Ok(Value::Decimal(total_dec));
                }
                if is_avg {
                    let avg = (sum_int as f64) / (count as f64);
                    return FiniteF64::new(avg)
                        .map(Value::Float)
                        .map_err(|_| VartaError::numeric_overflow("integer avg overflow"));
                }
                let total_i64 = i64::try_from(sum_int)
                    .map_err(|_| VartaError::numeric_overflow("integer sum overflows i64"))?;
                Ok(Value::Int(total_i64))
            }
        }
    }
}

struct StreamingGroupEntry {
    first_group_vals: Vec<Option<Value>>,
    aggs: Vec<StreamingAggState>,
}

fn doc_get_path_borrowed<'a>(doc: &'a Document, path: &str) -> Option<&'a Value> {
    if path == "_id" {
        return None;
    }
    field_map_get_path(&doc.fields, path)
}

fn doc_has_non_null_path(doc: &Document, path: &str) -> bool {
    if path == "_id" {
        return true;
    }
    field_map_get_path(&doc.fields, path).is_some_and(|v| !matches!(v, Value::Null))
}

#[allow(clippy::too_many_arguments)]
fn execute_streaming_group_agg(
    tx: &mut Transaction,
    collection: &str,
    filter: Option<&BoundExpr>,
    group_by: &[String],
    agg: &[AggSpec],
    mode: SemanticMode,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    stats: &mut ExecutionStats,
) -> Result<Vec<BTreeMap<String, Value>>> {
    let mut groups: BTreeMap<Vec<IndexKey>, StreamingGroupEntry> = BTreeMap::new();
    let mut ungrouped: Option<StreamingGroupEntry> = if group_by.is_empty() {
        Some(StreamingGroupEntry {
            first_group_vals: Vec::new(),
            aggs: agg.iter().map(|s| StreamingAggState::new(s.func)).collect(),
        })
    } else {
        None
    };

    tx.visit_collection_docs(collection, |doc| {
        cancel.check()?;
        record_scanned_row(stats, limits)?;
        if let Some(f) = filter {
            if !eval_expr_3vl(doc, f)?.is_true() {
                return Ok(());
            }
        }
        if let Some(ref mut entry) = ungrouped {
            for (state, spec) in entry.aggs.iter_mut().zip(agg.iter()) {
                if spec.field.as_deref() == Some("_id") && !matches!(spec.func, AggFunc::Count) {
                    let mut tmp = StreamingAggState::new(spec.func);
                    let id_val = Value::String(doc.id.as_str().to_string());
                    match (&mut tmp, &mut *state) {
                        (StreamingAggState::Min(_), StreamingAggState::Min(best)) => {
                            let k = id_val.to_index_key()?;
                            if best.as_ref().is_none_or(|(bk, _)| k < *bk) {
                                *best = Some((k, id_val));
                            }
                        }
                        (StreamingAggState::Max(_), StreamingAggState::Max(best)) => {
                            let k = id_val.to_index_key()?;
                            if best.as_ref().is_none_or(|(bk, _)| k > *bk) {
                                *best = Some((k, id_val));
                            }
                        }
                        _ => {
                            return Err(VartaError::type_error(
                                "sum/avg requires numeric field '_id'",
                            ));
                        }
                    }
                } else {
                    state.update(doc, spec)?;
                }
            }
            return Ok(());
        }

        let mut key_tuple = Vec::with_capacity(group_by.len());
        for f in group_by {
            let k = match doc_get_path(doc, f) {
                None => match mode {
                    SemanticMode::VartaQl => IndexKey::Missing,
                    SemanticMode::Sql => IndexKey::Null,
                },
                Some(v) => v.to_index_key()?,
            };
            key_tuple.push(k);
        }
        let entry = groups.entry(key_tuple).or_insert_with(|| {
            let first_vals = group_by.iter().map(|f| doc_get_path(doc, f)).collect();
            StreamingGroupEntry {
                first_group_vals: first_vals,
                aggs: agg.iter().map(|s| StreamingAggState::new(s.func)).collect(),
            }
        });
        for (state, spec) in entry.aggs.iter_mut().zip(agg.iter()) {
            if spec.field.as_deref() == Some("_id") && !matches!(spec.func, AggFunc::Count) {
                let id_val = Value::String(doc.id.as_str().to_string());
                match state {
                    StreamingAggState::Min(best) => {
                        let k = id_val.to_index_key()?;
                        if best.as_ref().is_none_or(|(bk, _)| k < *bk) {
                            *best = Some((k, id_val));
                        }
                    }
                    StreamingAggState::Max(best) => {
                        let k = id_val.to_index_key()?;
                        if best.as_ref().is_none_or(|(bk, _)| k > *bk) {
                            *best = Some((k, id_val));
                        }
                    }
                    _ => {
                        return Err(VartaError::type_error(
                            "sum/avg requires numeric field '_id'",
                        ));
                    }
                }
            } else {
                state.update(doc, spec)?;
            }
        }
        Ok(())
    })?;

    if let Some(entry) = ungrouped {
        let mut out = BTreeMap::new();
        for (state, spec) in entry.aggs.into_iter().zip(agg.iter()) {
            out.insert(spec.alias.clone(), state.finish()?);
        }
        return Ok(vec![out]);
    }

    let mut out_rows = Vec::with_capacity(groups.len());
    for (_key_tuple, entry) in groups {
        cancel.check()?;
        let mut out = BTreeMap::new();
        for (f, val_opt) in group_by.iter().zip(entry.first_group_vals) {
            match val_opt {
                Some(v) => {
                    out.insert(f.clone(), v);
                }
                None if mode == SemanticMode::Sql => {
                    out.insert(f.clone(), Value::Null);
                }
                None => {}
            }
        }
        for (state, spec) in entry.aggs.into_iter().zip(agg.iter()) {
            out.insert(spec.alias.clone(), state.finish()?);
        }
        out_rows.push(out);
    }
    Ok(out_rows)
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn execute_materialized_group_agg(
    tx: &mut Transaction,
    input: &PhysicalPlan,
    group_by: &[String],
    agg: &[AggSpec],
    mode: SemanticMode,
    limits: &ExecutionLimits,
    cancel: &CancelToken,
    stats: &mut ExecutionStats,
    ctes: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    subqueries: &[(PhysicalPlan, Option<String>)],
    outer_row: Option<&BTreeMap<String, Value>>,
    info_schema: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
) -> Result<Vec<BTreeMap<String, Value>>> {
    let rows = execute_plan_rows_ctx(
        tx,
        input,
        limits,
        cancel,
        stats,
        ctes,
        subqueries,
        outer_row,
        info_schema,
    )?;
    let mut groups: BTreeMap<Vec<IndexKey>, Vec<BTreeMap<String, Value>>> = BTreeMap::new();
    for row in rows {
        cancel.check()?;
        let mut key_tuple = Vec::with_capacity(group_by.len());
        for f in group_by {
            let k = match row_get_path(&row, f) {
                None => match mode {
                    SemanticMode::VartaQl => IndexKey::Missing,
                    SemanticMode::Sql => IndexKey::Null,
                },
                Some(v) => v.to_index_key()?,
            };
            key_tuple.push(k);
        }
        groups.entry(key_tuple).or_default().push(row);
    }
    if groups.is_empty() && group_by.is_empty() {
        groups.insert(Vec::new(), Vec::new());
    }

    let mut out_rows = Vec::with_capacity(groups.len());
    for (_key_tuple, group_rows) in groups {
        cancel.check()?;
        let mut out = BTreeMap::new();
        if let Some(first) = group_rows.first() {
            for f in group_by {
                match row_get_path(first, f) {
                    Some(v) => {
                        out.insert(f.clone(), v.clone());
                    }
                    None if mode == SemanticMode::Sql => {
                        out.insert(f.clone(), Value::Null);
                    }
                    None => {}
                }
            }
        }
        for spec in agg {
            let val = compute_agg(&group_rows, spec)?;
            out.insert(spec.alias.clone(), val);
        }
        out_rows.push(out);
    }
    Ok(out_rows)
}

fn compute_agg(rows: &[BTreeMap<String, Value>], spec: &AggSpec) -> Result<Value> {
    if spec.func == AggFunc::Count {
        let count = match &spec.field {
            None => rows.len(),
            Some(f) => rows
                .iter()
                .filter(|r| row_get_path(r, f).is_some_and(|v| !matches!(v, Value::Null)))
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
        if let Some(v) = row_get_path(r, field) {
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
            let mut sum_dec: Option<Decimal> = None;

            for v in &vals {
                match v {
                    Value::Int(i) => {
                        sum_int = sum_int
                            .checked_add(i128::from(*i))
                            .ok_or_else(|| VartaError::numeric_overflow("integer sum overflow"))?;
                    }
                    Value::Float(f) => {
                        has_float = true;
                        sum_float += f.get();
                    }
                    Value::Decimal(d) => {
                        sum_dec = Some(match sum_dec {
                            None => *d,
                            Some(acc) => acc.checked_add(*d)?,
                        });
                    }
                    _ => {
                        return Err(VartaError::type_error(format!(
                            "sum/avg requires numeric field '{field}'"
                        )));
                    }
                }
            }

            if has_float && sum_dec.is_some() {
                return Err(VartaError::type_error(
                    "implicit mixed aggregate between Decimal and Float is forbidden; use explicit cast(...)",
                ));
            }
            if has_float {
                let total = sum_float + (sum_int as f64);
                let out = if spec.func == AggFunc::Avg {
                    total / (vals.len() as f64)
                } else {
                    total
                };
                return FiniteF64::new(out)
                    .map(Value::Float)
                    .map_err(|_| VartaError::numeric_overflow("float sum/avg overflow"));
            }
            if let Some(dec) = sum_dec {
                let int_dec = Decimal::new(sum_int, 0)?;
                let total_dec = dec.checked_add(int_dec)?;
                if spec.func == AggFunc::Avg {
                    let avg = (total_dec.mantissa() as f64)
                        / 10f64.powi(i32::from(total_dec.scale()))
                        / (vals.len() as f64);
                    return FiniteF64::new(avg)
                        .map(Value::Float)
                        .map_err(|_| VartaError::numeric_overflow("decimal avg overflow"));
                }
                return Ok(Value::Decimal(total_dec));
            }
            if spec.func == AggFunc::Avg {
                let avg = (sum_int as f64) / (vals.len() as f64);
                return FiniteF64::new(avg)
                    .map(Value::Float)
                    .map_err(|_| VartaError::numeric_overflow("integer avg overflow"));
            }
            let total_i64 = i64::try_from(sum_int)
                .map_err(|_| VartaError::numeric_overflow("integer sum overflows i64"))?;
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

fn estimate_row_bytes(row: &BTreeMap<String, Value>) -> usize {
    row.iter()
        .map(|(k, v)| k.len() + estimate_val_bytes(v))
        .sum()
}

fn estimate_val_bytes(val: &Value) -> usize {
    match val {
        Value::Null | Value::JsonNull | Value::Bool(_) => 1,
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

/// Compares two optional values for sorting under the active `SemanticMode`.
///
/// - `VartaQl`: places `Null` then `Missing` LAST in both ascending and descending directions.
/// - `Sql`: treats `Missing` and `Null` identically (`NULLS LAST` for `ASC`, `NULLS FIRST` for `DESC`).
fn row_dedup_key(row: &BTreeMap<String, Value>) -> Result<Vec<(String, IndexKey)>> {
    let mut out = Vec::with_capacity(row.len());
    for (k, v) in row {
        out.push((k.clone(), v.to_index_key()?));
    }
    Ok(out)
}

fn row_values_dedup_key(vals: &[Value]) -> Result<Vec<IndexKey>> {
    let mut out = Vec::with_capacity(vals.len());
    for v in vals {
        out.push(v.to_index_key()?);
    }
    Ok(out)
}

fn execute_set_op(
    left: Vec<BTreeMap<String, Value>>,
    right: Vec<BTreeMap<String, Value>>,
    op: SetOpKind,
    all: bool,
) -> Result<Vec<BTreeMap<String, Value>>> {
    match op {
        SetOpKind::Union => {
            if all {
                let mut out = left;
                out.extend(right);
                Ok(out)
            } else {
                let mut seen = BTreeSet::new();
                let mut out = Vec::with_capacity(left.len() + right.len());
                for r in left.into_iter().chain(right) {
                    if seen.insert(row_dedup_key(&r)?) {
                        out.push(r);
                    }
                }
                Ok(out)
            }
        }
        SetOpKind::Intersect => {
            let mut right_counts: BTreeMap<Vec<(String, IndexKey)>, usize> = BTreeMap::new();
            for r in right {
                *right_counts.entry(row_dedup_key(&r)?).or_insert(0) += 1;
            }
            let mut seen = BTreeSet::new();
            let mut out = Vec::new();
            for r in left {
                let key = row_dedup_key(&r)?;
                if all {
                    if let Some(cnt) = right_counts.get_mut(&key) {
                        if *cnt > 0 {
                            *cnt -= 1;
                            out.push(r);
                        }
                    }
                } else if right_counts.contains_key(&key) && seen.insert(key) {
                    out.push(r);
                }
            }
            Ok(out)
        }
        SetOpKind::Except => {
            let mut right_counts: BTreeMap<Vec<(String, IndexKey)>, usize> = BTreeMap::new();
            for r in right {
                *right_counts.entry(row_dedup_key(&r)?).or_insert(0) += 1;
            }
            let mut seen = BTreeSet::new();
            let mut out = Vec::new();
            for r in left {
                let key = row_dedup_key(&r)?;
                if all {
                    if let Some(cnt) = right_counts.get_mut(&key) {
                        if *cnt > 0 {
                            *cnt -= 1;
                            continue;
                        }
                    }
                    out.push(r);
                } else if !right_counts.contains_key(&key) && seen.insert(key) {
                    out.push(r);
                }
            }
            Ok(out)
        }
    }
}

fn cmp_sort_values(
    a: Option<&Value>,
    b: Option<&Value>,
    descending: bool,
    nulls_first: Option<bool>,
    mode: SemanticMode,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if let Some(nf) = nulls_first {
        match (a, b) {
            (None | Some(Value::Null), None | Some(Value::Null)) => return Ordering::Equal,
            (None | Some(Value::Null), Some(_)) => {
                return if nf {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            (Some(_), None | Some(Value::Null)) => {
                return if nf {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
            }
            (Some(_), Some(_)) => {}
        }
    }
    match mode {
        SemanticMode::VartaQl => match (a, b) {
            (None, None) => Ordering::Equal,
            (None, Some(Value::Null)) => Ordering::Greater,
            (Some(Value::Null), None) => Ordering::Less,
            (Some(Value::Null), Some(Value::Null)) => Ordering::Equal,
            (None | Some(Value::Null), Some(_)) => Ordering::Greater,
            (Some(_), None | Some(Value::Null)) => Ordering::Less,
            (Some(va), Some(vb)) => {
                let ord = match (va.to_index_key(), vb.to_index_key()) {
                    (Ok(ka), Ok(kb)) => ka.cmp(&kb),
                    _ => Ordering::Equal,
                };
                if descending {
                    ord.reverse()
                } else {
                    ord
                }
            }
        },
        SemanticMode::Sql => match (a, b) {
            (None | Some(Value::Null), None | Some(Value::Null)) => Ordering::Equal,
            (None | Some(Value::Null), Some(_)) => {
                if descending {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (Some(_), None | Some(Value::Null)) => {
                if descending {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (Some(va), Some(vb)) => {
                let ord = match (va.to_index_key(), vb.to_index_key()) {
                    (Ok(ka), Ok(kb)) => ka.cmp(&kb),
                    _ => Ordering::Equal,
                };
                if descending {
                    ord.reverse()
                } else {
                    ord
                }
            }
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use varta_txn::{TransactionManager, TxnConfig};

    fn insert_row(tx: &mut Transaction, coll: &str, id: &str, fields: Vec<(&str, Value)>) {
        let mut map = BTreeMap::new();
        map.insert("_id".to_string(), Value::String(id.to_string()));
        for (k, v) in fields {
            map.insert(k.to_string(), v);
        }
        let doc = Document::from_object(map, &Limits::default()).unwrap();
        tx.insert(coll, doc).unwrap();
    }

    #[test]
    fn streaming_group_agg_matches_semantics_edge_cases_and_limits() {
        let mgr = TransactionManager::new(TxnConfig::default());
        mgr.create_collection("items", None).unwrap();

        // Empty collection ungrouped aggregate: COUNT(*) = 0, SUM/AVG/MIN/MAX = NULL.
        let mut tx_empty = mgr.begin().unwrap();
        let aggs = vec![
            AggSpec {
                func: AggFunc::Count,
                field: None,
                alias: "cnt".to_string(),
            },
            AggSpec {
                func: AggFunc::Sum,
                field: Some("amount".to_string()),
                alias: "s".to_string(),
            },
            AggSpec {
                func: AggFunc::Avg,
                field: Some("amount".to_string()),
                alias: "a".to_string(),
            },
            AggSpec {
                func: AggFunc::Min,
                field: Some("amount".to_string()),
                alias: "mn".to_string(),
            },
            AggSpec {
                func: AggFunc::Max,
                field: Some("_id".to_string()),
                alias: "mx_id".to_string(),
            },
        ];
        let mut stats = ExecutionStats::default();
        let empty_rows = execute_streaming_group_agg(
            &mut tx_empty,
            "items",
            None,
            &[],
            &aggs,
            SemanticMode::Sql,
            &ExecutionLimits::default(),
            &CancelToken::new(),
            &mut stats,
        )
        .unwrap();
        assert_eq!(empty_rows.len(), 1);
        assert_eq!(empty_rows[0].get("cnt"), Some(&Value::Int(0)));
        assert_eq!(empty_rows[0].get("s"), Some(&Value::Null));
        assert_eq!(empty_rows[0].get("a"), Some(&Value::Null));
        assert_eq!(empty_rows[0].get("mn"), Some(&Value::Null));
        assert_eq!(empty_rows[0].get("mx_id"), Some(&Value::Null));
        tx_empty.rollback();

        // Populate rows with ints, nulls, missing field, and group key.
        let mut tx_w = mgr.begin().unwrap();
        insert_row(
            &mut tx_w,
            "items",
            "d1",
            vec![("bucket", Value::Int(0)), ("amount", Value::Int(10))],
        );
        insert_row(
            &mut tx_w,
            "items",
            "d2",
            vec![("bucket", Value::Int(0)), ("amount", Value::Null)],
        );
        insert_row(
            &mut tx_w,
            "items",
            "d3",
            vec![("bucket", Value::Int(1)), ("amount", Value::Int(25))],
        );
        insert_row(&mut tx_w, "items", "d4", vec![("bucket", Value::Int(1))]);
        tx_w.commit().unwrap();

        // Ungrouped + staged write (exercises fallback inside visit_collection_docs).
        let mut tx_r = mgr.begin().unwrap();
        insert_row(
            &mut tx_r,
            "items",
            "d5",
            vec![("bucket", Value::Int(0)), ("amount", Value::Int(5))],
        );
        let aggs_cnt_col = vec![
            AggSpec {
                func: AggFunc::Count,
                field: None,
                alias: "cnt_all".to_string(),
            },
            AggSpec {
                func: AggFunc::Count,
                field: Some("amount".to_string()),
                alias: "cnt_amt".to_string(),
            },
            AggSpec {
                func: AggFunc::Sum,
                field: Some("amount".to_string()),
                alias: "sum_amt".to_string(),
            },
            AggSpec {
                func: AggFunc::Avg,
                field: Some("amount".to_string()),
                alias: "avg_amt".to_string(),
            },
            AggSpec {
                func: AggFunc::Min,
                field: Some("amount".to_string()),
                alias: "min_amt".to_string(),
            },
            AggSpec {
                func: AggFunc::Max,
                field: Some("_id".to_string()),
                alias: "max_id".to_string(),
            },
        ];
        let mut s2 = ExecutionStats::default();
        let rows_u = execute_streaming_group_agg(
            &mut tx_r,
            "items",
            None,
            &[],
            &aggs_cnt_col,
            SemanticMode::Sql,
            &ExecutionLimits::default(),
            &CancelToken::new(),
            &mut s2,
        )
        .unwrap();
        assert_eq!(s2.scanned_rows, 5);
        assert_eq!(rows_u[0].get("cnt_all"), Some(&Value::Int(5)));
        assert_eq!(rows_u[0].get("cnt_amt"), Some(&Value::Int(3)));
        assert_eq!(rows_u[0].get("sum_amt"), Some(&Value::Int(40)));
        assert_eq!(rows_u[0].get("min_amt"), Some(&Value::Int(5)));
        assert_eq!(
            rows_u[0].get("max_id"),
            Some(&Value::String("d5".to_string()))
        );
        tx_r.rollback();

        // Grouped query with WHERE filter + max_scanned_rows enforcement.
        let mut tx_g = mgr.begin().unwrap();
        let mut sg = ExecutionStats::default();
        let rows_g = execute_streaming_group_agg(
            &mut tx_g,
            "items",
            Some(&BoundExpr::Compare {
                field: "bucket".to_string(),
                op: varta_vql::Comparator::Eq,
                value: Value::Int(1),
            }),
            &["bucket".to_string()],
            &aggs_cnt_col[..3],
            SemanticMode::Sql,
            &ExecutionLimits::default(),
            &CancelToken::new(),
            &mut sg,
        )
        .unwrap();
        assert_eq!(rows_g.len(), 1);
        assert_eq!(rows_g[0].get("bucket"), Some(&Value::Int(1)));
        assert_eq!(rows_g[0].get("cnt_all"), Some(&Value::Int(2)));
        assert_eq!(rows_g[0].get("cnt_amt"), Some(&Value::Int(1)));
        assert_eq!(rows_g[0].get("sum_amt"), Some(&Value::Int(25)));

        let err = execute_streaming_group_agg(
            &mut tx_g,
            "items",
            None,
            &[],
            &aggs_cnt_col[..1],
            SemanticMode::Sql,
            &ExecutionLimits {
                max_scanned_rows: Some(2),
                ..ExecutionLimits::default()
            },
            &CancelToken::new(),
            &mut ExecutionStats::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, varta_types::ErrorCode::ResourceLimit);

        // Negative: SUM on string _id returns TypeError.
        let err_type = execute_streaming_group_agg(
            &mut tx_g,
            "items",
            None,
            &[],
            &[AggSpec {
                func: AggFunc::Sum,
                field: Some("_id".to_string()),
                alias: "bad".to_string(),
            }],
            SemanticMode::Sql,
            &ExecutionLimits::default(),
            &CancelToken::new(),
            &mut ExecutionStats::default(),
        )
        .unwrap_err();
        assert_eq!(err_type.code, varta_types::ErrorCode::TypeError);
        tx_g.rollback();
    }

    fn run_streaming_and_materialized_parity(
        tx: &mut Transaction,
        collection: &str,
        filter: Option<&BoundExpr>,
        group_by: &[String],
        agg: &[AggSpec],
        mode: SemanticMode,
    ) -> Result<Vec<BTreeMap<String, Value>>> {
        let empty_ctes = BTreeMap::new();
        let empty_info = BTreeMap::new();
        let streaming = execute_streaming_group_agg(
            tx,
            collection,
            filter,
            group_by,
            agg,
            mode,
            &ExecutionLimits::default(),
            &CancelToken::new(),
            &mut ExecutionStats::default(),
        );
        let plan = PhysicalPlan::CollectionScan {
            collection: collection.to_string(),
            filter: filter.cloned(),
            select: None,
            sort: None,
            limit: None,
        };
        let materialized = execute_materialized_group_agg(
            tx,
            &plan,
            group_by,
            agg,
            mode,
            &ExecutionLimits::default(),
            &CancelToken::new(),
            &mut ExecutionStats::default(),
            &empty_ctes,
            &[],
            None,
            &empty_info,
        );
        assert_eq!(
            streaming.is_ok(),
            materialized.is_ok(),
            "streaming vs materialized result kind mismatch on '{collection}': {streaming:?} vs {materialized:?}"
        );
        match (streaming, materialized) {
            (Ok(s_rows), Ok(m_rows)) => {
                assert_eq!(
                    s_rows, m_rows,
                    "streaming vs materialized aggregate mismatch on '{collection}'"
                );
                Ok(s_rows)
            }
            (Err(s_err), Err(m_err)) => {
                assert_eq!(
                    s_err.code, m_err.code,
                    "streaming vs materialized error code mismatch on '{collection}': {s_err:?} vs {m_err:?}"
                );
                assert_eq!(s_err.message, m_err.message);
                Err(s_err)
            }
            (Ok(s_rows), Err(_)) => Ok(s_rows),
            (Err(s_err), Ok(_)) => Err(s_err),
        }
    }

    #[test]
    fn streaming_group_agg_matches_materialized_across_edge_cases() {
        let mgr = TransactionManager::new(TxnConfig::default());
        for coll in [
            "empty_t", "t1", "mix_if", "mix_id", "mix_df", "ovf_t", "grp_t",
        ] {
            mgr.create_collection(coll, None).unwrap();
        }

        let mut tx = mgr.begin().unwrap();

        // 1. Empty collection: ungrouped returns 1 NULL/0 row; grouped returns 0 rows.
        let base_aggs = vec![
            AggSpec {
                func: AggFunc::Count,
                field: None,
                alias: "cnt_all".to_string(),
            },
            AggSpec {
                func: AggFunc::Count,
                field: Some("x".to_string()),
                alias: "cnt_x".to_string(),
            },
            AggSpec {
                func: AggFunc::Sum,
                field: Some("x".to_string()),
                alias: "sum_x".to_string(),
            },
            AggSpec {
                func: AggFunc::Avg,
                field: Some("x".to_string()),
                alias: "avg_x".to_string(),
            },
            AggSpec {
                func: AggFunc::Min,
                field: Some("x".to_string()),
                alias: "min_x".to_string(),
            },
            AggSpec {
                func: AggFunc::Max,
                field: Some("x".to_string()),
                alias: "max_x".to_string(),
            },
        ];
        let empty_u = run_streaming_and_materialized_parity(
            &mut tx,
            "empty_t",
            None,
            &[],
            &base_aggs,
            SemanticMode::Sql,
        )
        .unwrap();
        assert_eq!(empty_u.len(), 1);
        assert_eq!(empty_u[0].get("cnt_all"), Some(&Value::Int(0)));
        assert_eq!(empty_u[0].get("cnt_x"), Some(&Value::Int(0)));
        assert_eq!(empty_u[0].get("sum_x"), Some(&Value::Null));
        assert_eq!(empty_u[0].get("avg_x"), Some(&Value::Null));
        assert_eq!(empty_u[0].get("min_x"), Some(&Value::Null));
        assert_eq!(empty_u[0].get("max_x"), Some(&Value::Null));
        let empty_g = run_streaming_and_materialized_parity(
            &mut tx,
            "empty_t",
            None,
            &["y".to_string()],
            &base_aggs,
            SemanticMode::Sql,
        )
        .unwrap();
        assert!(empty_g.is_empty());

        // 2. SQLLogicTest external_evidence_aggfunc.test rows (1,'true'),(0,'false'),(NULL,'NULL'),(2,'true'),(2,'true'),(-1,'true').
        insert_row(
            &mut tx,
            "t1",
            "r1",
            vec![("x", Value::Int(1)), ("y", Value::String("true".into()))],
        );
        insert_row(
            &mut tx,
            "t1",
            "r2",
            vec![("x", Value::Int(0)), ("y", Value::String("false".into()))],
        );
        insert_row(
            &mut tx,
            "t1",
            "r3",
            vec![("x", Value::Null), ("y", Value::String("NULL".into()))],
        );
        insert_row(
            &mut tx,
            "t1",
            "r4",
            vec![("x", Value::Int(2)), ("y", Value::String("true".into()))],
        );
        insert_row(
            &mut tx,
            "t1",
            "r5",
            vec![("x", Value::Int(2)), ("y", Value::String("true".into()))],
        );
        insert_row(
            &mut tx,
            "t1",
            "r6",
            vec![("x", Value::Int(-1)), ("y", Value::String("true".into()))],
        );
        tx.commit().unwrap();

        let mut tx = mgr.begin().unwrap();
        let rows_t1 = run_streaming_and_materialized_parity(
            &mut tx,
            "t1",
            None,
            &[],
            &base_aggs,
            SemanticMode::Sql,
        )
        .unwrap();
        assert_eq!(rows_t1[0].get("cnt_all"), Some(&Value::Int(6)));
        assert_eq!(rows_t1[0].get("cnt_x"), Some(&Value::Int(5)));
        assert_eq!(rows_t1[0].get("sum_x"), Some(&Value::Int(4)));
        assert_eq!(
            rows_t1[0].get("avg_x"),
            Some(&Value::Float(FiniteF64::new(0.8).unwrap()))
        );
        assert_eq!(rows_t1[0].get("min_x"), Some(&Value::Int(-1)));
        assert_eq!(rows_t1[0].get("max_x"), Some(&Value::Int(2)));

        // Filter matching 0 rows (case-sensitive 'null' vs 'NULL').
        let rows_miss = run_streaming_and_materialized_parity(
            &mut tx,
            "t1",
            Some(&BoundExpr::Compare {
                field: "y".to_string(),
                op: varta_vql::Comparator::Eq,
                value: Value::String("null".into()),
            }),
            &[],
            &base_aggs,
            SemanticMode::Sql,
        )
        .unwrap();
        assert_eq!(rows_miss[0].get("cnt_all"), Some(&Value::Int(0)));
        assert_eq!(rows_miss[0].get("sum_x"), Some(&Value::Null));

        // Text MIN/MAX follow ASCII lexicographic ordering ('NULL' < 'false' < 'true'); SUM/AVG reject with 42804.
        let y_minmax = run_streaming_and_materialized_parity(
            &mut tx,
            "t1",
            None,
            &[],
            &[
                AggSpec {
                    func: AggFunc::Count,
                    field: Some("y".to_string()),
                    alias: "cnt_y".to_string(),
                },
                AggSpec {
                    func: AggFunc::Min,
                    field: Some("y".to_string()),
                    alias: "min_y".to_string(),
                },
                AggSpec {
                    func: AggFunc::Max,
                    field: Some("y".to_string()),
                    alias: "max_y".to_string(),
                },
            ],
            SemanticMode::Sql,
        )
        .unwrap();
        assert_eq!(y_minmax[0].get("cnt_y"), Some(&Value::Int(6)));
        assert_eq!(
            y_minmax[0].get("min_y"),
            Some(&Value::String("NULL".into()))
        );
        assert_eq!(
            y_minmax[0].get("max_y"),
            Some(&Value::String("true".into()))
        );
        for func in [AggFunc::Sum, AggFunc::Avg] {
            let err = run_streaming_and_materialized_parity(
                &mut tx,
                "t1",
                None,
                &[],
                &[AggSpec {
                    func,
                    field: Some("y".to_string()),
                    alias: "bad".to_string(),
                }],
                SemanticMode::Sql,
            )
            .unwrap_err();
            assert_eq!(err.code, varta_types::ErrorCode::TypeError);
            assert_eq!(err.code.sqlstate(), "42804");
        }

        // 3. Mixed Int + Float and Int + Decimal (exact decimal precision), plus mixed Decimal + Float rejection.
        insert_row(&mut tx, "mix_if", "a", vec![("x", Value::Int(2))]);
        insert_row(
            &mut tx,
            "mix_if",
            "b",
            vec![("x", Value::Float(FiniteF64::new(3.5).unwrap()))],
        );
        insert_row(
            &mut tx,
            "mix_id",
            "a",
            vec![("x", Value::Decimal(Decimal::parse("10.50").unwrap()))],
        );
        insert_row(
            &mut tx,
            "mix_id",
            "b",
            vec![("x", Value::Decimal(Decimal::parse("0.25").unwrap()))],
        );
        insert_row(&mut tx, "mix_id", "c", vec![("x", Value::Int(2))]);
        insert_row(
            &mut tx,
            "mix_df",
            "a",
            vec![("x", Value::Decimal(Decimal::parse("1.50").unwrap()))],
        );
        insert_row(
            &mut tx,
            "mix_df",
            "b",
            vec![("x", Value::Float(FiniteF64::new(2.5).unwrap()))],
        );
        insert_row(&mut tx, "ovf_t", "a", vec![("x", Value::Int(i64::MAX))]);
        insert_row(&mut tx, "ovf_t", "b", vec![("x", Value::Int(1))]);
        insert_row(
            &mut tx,
            "grp_t",
            "g1",
            vec![("k", Value::Null), ("x", Value::Int(3))],
        );
        insert_row(&mut tx, "grp_t", "g2", vec![("x", Value::Int(7))]);
        insert_row(
            &mut tx,
            "grp_t",
            "g3",
            vec![("k", Value::String("a".into())), ("x", Value::Null)],
        );
        tx.commit().unwrap();

        let mut tx = mgr.begin().unwrap();
        let rows_if = run_streaming_and_materialized_parity(
            &mut tx,
            "mix_if",
            None,
            &[],
            &base_aggs[2..4],
            SemanticMode::Sql,
        )
        .unwrap();
        assert_eq!(
            rows_if[0].get("sum_x"),
            Some(&Value::Float(FiniteF64::new(5.5).unwrap()))
        );
        assert_eq!(
            rows_if[0].get("avg_x"),
            Some(&Value::Float(FiniteF64::new(2.75).unwrap()))
        );

        let rows_id = run_streaming_and_materialized_parity(
            &mut tx,
            "mix_id",
            None,
            &[],
            &base_aggs[2..4],
            SemanticMode::Sql,
        )
        .unwrap();
        assert_eq!(
            rows_id[0].get("sum_x"),
            Some(&Value::Decimal(Decimal::parse("12.75").unwrap()))
        );
        assert_eq!(
            rows_id[0].get("avg_x"),
            Some(&Value::Float(FiniteF64::new(4.25).unwrap()))
        );

        // Regression: mixed Decimal + Float must fail closed with TypeError (42804), never drop Decimal.
        for func in [AggFunc::Sum, AggFunc::Avg] {
            let err_df = run_streaming_and_materialized_parity(
                &mut tx,
                "mix_df",
                None,
                &[],
                &[AggSpec {
                    func,
                    field: Some("x".to_string()),
                    alias: "mixed".to_string(),
                }],
                SemanticMode::Sql,
            )
            .unwrap_err();
            assert_eq!(err_df.code, varta_types::ErrorCode::TypeError);
            assert_eq!(err_df.code.sqlstate(), "42804");
        }

        // Integer SUM overflow returns NumericOverflow (22003).
        let err_ovf = run_streaming_and_materialized_parity(
            &mut tx,
            "ovf_t",
            None,
            &[],
            &[AggSpec {
                func: AggFunc::Sum,
                field: Some("x".to_string()),
                alias: "s".to_string(),
            }],
            SemanticMode::Sql,
        )
        .unwrap_err();
        assert_eq!(err_ovf.code, varta_types::ErrorCode::NumericOverflow);
        assert_eq!(err_ovf.code.sqlstate(), "22003");

        // Grouped NULL vs missing parity: SQL coalesces them (2 groups), VartaQL keeps them distinct (3 groups).
        let grp_sql = run_streaming_and_materialized_parity(
            &mut tx,
            "grp_t",
            None,
            &["k".to_string()],
            &base_aggs[..3],
            SemanticMode::Sql,
        )
        .unwrap();
        assert_eq!(grp_sql.len(), 2);
        let grp_vql = run_streaming_and_materialized_parity(
            &mut tx,
            "grp_t",
            None,
            &["k".to_string()],
            &base_aggs[..3],
            SemanticMode::VartaQl,
        )
        .unwrap();
        assert_eq!(grp_vql.len(), 3);

        // `_id` aggregates: COUNT/MIN/MAX succeed; SUM/AVG fail with 42804.
        let id_rows = run_streaming_and_materialized_parity(
            &mut tx,
            "t1",
            None,
            &[],
            &[
                AggSpec {
                    func: AggFunc::Count,
                    field: Some("_id".to_string()),
                    alias: "c".to_string(),
                },
                AggSpec {
                    func: AggFunc::Min,
                    field: Some("_id".to_string()),
                    alias: "mn".to_string(),
                },
                AggSpec {
                    func: AggFunc::Max,
                    field: Some("_id".to_string()),
                    alias: "mx".to_string(),
                },
            ],
            SemanticMode::Sql,
        )
        .unwrap();
        assert_eq!(id_rows[0].get("c"), Some(&Value::Int(6)));
        assert_eq!(id_rows[0].get("mn"), Some(&Value::String("r1".into())));
        assert_eq!(id_rows[0].get("mx"), Some(&Value::String("r6".into())));
        let err_id = run_streaming_and_materialized_parity(
            &mut tx,
            "t1",
            None,
            &[],
            &[AggSpec {
                func: AggFunc::Avg,
                field: Some("_id".to_string()),
                alias: "bad".to_string(),
            }],
            SemanticMode::Sql,
        )
        .unwrap_err();
        assert_eq!(err_id.code, varta_types::ErrorCode::TypeError);
        assert_eq!(err_id.code.sqlstate(), "42804");
        tx.rollback();
    }
}
