//! Binder and logical/physical query planner with EXPLAIN support.

use std::collections::BTreeMap;
use std::ops::Bound;

use varta_catalog::{Catalog, CollectionSchema};
use varta_ir::{
    lower_vql, validate_ir_scope, IrOrderKey, IrProjection, IrQuery, IrStage, IrStatement,
    SemanticMode,
};
use varta_types::{Document, IndexKey, Limits, RecordId, Result, Value, VartaError};
use varta_vql::{AggSpec, Comparator, Expr, SortSpec, Statement, ValueExpr};

use crate::eval::BoundExpr;

/// Lightweight collection statistics for cost-based query planning (`M10-02`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectionStats {
    pub doc_count: usize,
    pub distinct_estimate: BTreeMap<String, usize>,
}

/// Estimated physical plan cost (`M10-02`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlanCost {
    pub estimated_rows: usize,
    pub estimated_cost: u64,
}
/// Parameter map supplied alongside a VQL statement.
pub type Params = BTreeMap<String, Value>;

/// Action kind checked by [`QueryAuthorizer`] before planning/execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryAction {
    Read,
    Write,
    Ddl,
}

/// Authorization hook checked during binding/planning.
pub trait QueryAuthorizer: Send + Sync {
    fn authorize(&self, action: QueryAction, collection: &str) -> Result<()>;
}

/// Permissive authorizer for internal/unit tests (embedded/server uses `varta-security` RBAC).
#[derive(Debug, Default)]
pub struct AllowAllAuthorizer;

impl QueryAuthorizer for AllowAllAuthorizer {
    fn authorize(&self, _action: QueryAction, _collection: &str) -> Result<()> {
        Ok(())
    }
}

/// Bound and planned physical execution tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhysicalPlan {
    CreateCollection {
        collection: String,
    },
    DropCollection {
        collection: String,
        if_exists: bool,
    },
    CreateTable {
        collection: String,
        schema: CollectionSchema,
    },
    CreateIndex {
        collection: String,
        field: String,
    },
    Insert {
        collection: String,
        doc: Document,
    },
    PrimaryKeyLookup {
        collection: String,
        id: RecordId,
    },
    IndexRangeScan {
        collection: String,
        field: String,
        lower: Bound<IndexKey>,
        upper: Bound<IndexKey>,
        residual_filter: Option<BoundExpr>,
        select: Option<Vec<String>>,
        sort: Option<SortSpec>,
        limit: Option<usize>,
    },
    CollectionScan {
        collection: String,
        filter: Option<BoundExpr>,
        select: Option<Vec<String>>,
        sort: Option<SortSpec>,
        limit: Option<usize>,
    },
    HashJoin {
        left: Box<PhysicalPlan>,
        right: Box<PhysicalPlan>,
        left_field: String,
        right_field: String,
        select: Option<Vec<String>>,
        sort: Option<SortSpec>,
        limit: Option<usize>,
    },
    GroupAggregate {
        input: Box<PhysicalPlan>,
        group_by: Vec<String>,
        agg: Vec<AggSpec>,
        select: Option<Vec<String>>,
        sort: Option<SortSpec>,
        limit: Option<usize>,
    },
    Union {
        left: Box<PhysicalPlan>,
        right: Box<PhysicalPlan>,
    },
    Pipeline {
        input: Box<PhysicalPlan>,
        stages: Vec<PhysicalStage>,
    },
    Update {
        collection: String,
        scan_plan: Box<PhysicalPlan>,
        patch: BTreeMap<String, Value>,
    },
    Delete {
        collection: String,
        scan_plan: Box<PhysicalPlan>,
    },
    Begin,
    Commit,
    Rollback,
    Explain(Box<PhysicalPlan>),
}

/// Ordered post-scan physical pipeline stage (`S04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhysicalStage {
    Filter(BoundExpr),
    Project(Vec<IrProjection>),
    Sort(Vec<IrOrderKey>),
    Limit(usize),
}

impl PhysicalPlan {
    /// Returns a human-readable EXPLAIN summary of the physical plan.
    pub fn explain_string(&self) -> String {
        match self {
            PhysicalPlan::CreateCollection { collection } => {
                format!("CreateCollection(collection={collection})")
            }
            PhysicalPlan::DropCollection {
                collection,
                if_exists,
            } => {
                format!("DropCollection(collection={collection}, if_exists={if_exists})")
            }
            PhysicalPlan::CreateTable { collection, .. } => {
                format!("CreateTable(collection={collection})")
            }
            PhysicalPlan::CreateIndex { collection, field } => {
                format!("CreateIndex(collection={collection}, field={field})")
            }
            PhysicalPlan::Insert { collection, doc } => {
                format!("Insert(collection={collection}, id={})", doc.id.as_str())
            }
            PhysicalPlan::PrimaryKeyLookup { collection, id } => {
                format!(
                    "PrimaryKeyLookup(collection={collection}, id={})",
                    id.as_str()
                )
            }
            PhysicalPlan::IndexRangeScan {
                collection,
                field,
                lower,
                upper,
                sort,
                limit,
                ..
            } => {
                format!(
                    "IndexRangeScan(collection={collection}, field={field}, lower={lower:?}, upper={upper:?}, sort={sort:?}, limit={limit:?})"
                )
            }
            PhysicalPlan::CollectionScan {
                collection,
                filter,
                sort,
                limit,
                ..
            } => {
                format!(
                    "CollectionScan(collection={collection}, has_filter={}, sort={sort:?}, limit={limit:?})",
                    filter.is_some()
                )
            }
            PhysicalPlan::HashJoin {
                left,
                right,
                left_field,
                right_field,
                ..
            } => {
                format!(
                    "HashJoin(left={}, right={}, on={left_field}=={right_field})",
                    left.explain_string(),
                    right.explain_string()
                )
            }
            PhysicalPlan::GroupAggregate {
                input,
                group_by,
                agg,
                ..
            } => {
                format!(
                    "GroupAggregate(input={}, group_by={group_by:?}, agg_count={})",
                    input.explain_string(),
                    agg.len()
                )
            }
            PhysicalPlan::Union { left, right } => {
                format!(
                    "Union(left={}, right={})",
                    left.explain_string(),
                    right.explain_string()
                )
            }
            PhysicalPlan::Pipeline { input, stages } => {
                format!(
                    "Pipeline(input={}, stages={})",
                    input.explain_string(),
                    stages.len()
                )
            }
            PhysicalPlan::Update {
                collection,
                scan_plan,
                ..
            } => {
                format!(
                    "Update(collection={collection}, input={})",
                    scan_plan.explain_string()
                )
            }
            PhysicalPlan::Delete {
                collection,
                scan_plan,
            } => {
                format!(
                    "Delete(collection={collection}, input={})",
                    scan_plan.explain_string()
                )
            }
            PhysicalPlan::Begin => "Begin".to_string(),
            PhysicalPlan::Commit => "Commit".to_string(),
            PhysicalPlan::Rollback => "Rollback".to_string(),
            PhysicalPlan::Explain(inner) => format!("Explain({})", inner.explain_string()),
        }
    }

    /// Estimates execution cost using [`CollectionStats`] (`M10-02`).
    pub fn estimate_cost(&self, stats: &BTreeMap<String, CollectionStats>) -> PlanCost {
        match self {
            PhysicalPlan::PrimaryKeyLookup { .. } => PlanCost {
                estimated_rows: 1,
                estimated_cost: 1,
            },
            PhysicalPlan::IndexRangeScan {
                collection, limit, ..
            } => {
                let total = stats.get(collection).map_or(100, |s| s.doc_count.max(1));
                let rows = limit.unwrap_or((total / 10).max(1)).min(total);
                PlanCost {
                    estimated_rows: rows,
                    estimated_cost: (rows as u64).saturating_mul(2),
                }
            }
            PhysicalPlan::CollectionScan {
                collection,
                filter,
                limit,
                ..
            } => {
                let total = stats.get(collection).map_or(100, |s| s.doc_count.max(1));
                let est = if filter.is_some() {
                    (total / 2).max(1)
                } else {
                    total
                };
                let rows = limit.map_or(est, |l| l.min(est));
                PlanCost {
                    estimated_rows: rows,
                    estimated_cost: (total as u64).saturating_mul(5),
                }
            }
            PhysicalPlan::HashJoin { left, right, .. } => {
                let lc = left.estimate_cost(stats);
                let rc = right.estimate_cost(stats);
                let rows = lc.estimated_rows.max(rc.estimated_rows);
                PlanCost {
                    estimated_rows: rows,
                    estimated_cost: lc
                        .estimated_cost
                        .saturating_add(rc.estimated_cost)
                        .saturating_add((rows as u64).saturating_mul(2)),
                }
            }
            PhysicalPlan::GroupAggregate { input, .. } => {
                let ic = input.estimate_cost(stats);
                let rows = (ic.estimated_rows / 4).max(1);
                PlanCost {
                    estimated_rows: rows,
                    estimated_cost: ic.estimated_cost.saturating_add(ic.estimated_rows as u64),
                }
            }
            PhysicalPlan::Union { left, right } => {
                let lc = left.estimate_cost(stats);
                let rc = right.estimate_cost(stats);
                PlanCost {
                    estimated_rows: lc.estimated_rows.saturating_add(rc.estimated_rows),
                    estimated_cost: lc.estimated_cost.saturating_add(rc.estimated_cost),
                }
            }
            PhysicalPlan::Pipeline { input, .. } => input.estimate_cost(stats),
            _ => PlanCost {
                estimated_rows: 1,
                estimated_cost: 1,
            },
        }
    }
}

/// Binds a parsed VartaQL [`Statement`] by lowering to [`IrStatement`] and planning.
pub fn plan_statement(
    stmt: &Statement,
    catalog: &Catalog,
    params: &Params,
    limits: &Limits,
    auth: &dyn QueryAuthorizer,
) -> Result<PhysicalPlan> {
    let ir = lower_vql(stmt);
    plan_ir_statement(&ir, catalog, params, limits, auth)
}

/// Binds a language-neutral [`IrStatement`] against `catalog`, `params`, `limits`, and `auth`.
pub fn plan_ir_statement(
    ir: &IrStatement,
    catalog: &Catalog,
    params: &Params,
    limits: &Limits,
    auth: &dyn QueryAuthorizer,
) -> Result<PhysicalPlan> {
    validate_ir_scope(ir)?;
    match ir {
        IrStatement::Begin => Ok(PhysicalPlan::Begin),
        IrStatement::Commit => Ok(PhysicalPlan::Commit),
        IrStatement::Rollback => Ok(PhysicalPlan::Rollback),
        IrStatement::Explain(inner) => {
            let inner_plan = plan_ir_statement(inner, catalog, params, limits, auth)?;
            Ok(PhysicalPlan::Explain(Box::new(inner_plan)))
        }
        IrStatement::CreateCollection { collection } => {
            Catalog::validate_identifier(collection, limits)?;
            auth.authorize(QueryAction::Ddl, collection)?;
            Ok(PhysicalPlan::CreateCollection {
                collection: collection.clone(),
            })
        }
        IrStatement::DropCollection {
            collection,
            if_exists,
        } => {
            Catalog::validate_identifier(collection, limits)?;
            auth.authorize(QueryAction::Ddl, collection)?;
            Ok(PhysicalPlan::DropCollection {
                collection: collection.clone(),
                if_exists: *if_exists,
            })
        }
        IrStatement::CreateTable { collection, schema } => {
            Catalog::validate_identifier(collection, limits)?;
            auth.authorize(QueryAction::Ddl, collection)?;
            for col in schema.fields.keys() {
                Catalog::validate_identifier(col, limits)?;
            }
            Ok(PhysicalPlan::CreateTable {
                collection: collection.clone(),
                schema: schema.clone(),
            })
        }
        IrStatement::CreateIndex { collection, field } => {
            Catalog::validate_identifier(collection, limits)?;
            Catalog::validate_identifier(field, limits)?;
            auth.authorize(QueryAction::Ddl, collection)?;
            let _ = catalog.get_collection(collection)?;
            Ok(PhysicalPlan::CreateIndex {
                collection: collection.clone(),
                field: field.clone(),
            })
        }
        IrStatement::Insert { collection, object } => {
            auth.authorize(QueryAction::Write, collection)?;
            let coll_def = catalog.get_collection(collection)?;
            let bound_map = bind_object(object, params)?;
            let doc = Document::from_object(bound_map, limits)?;
            coll_def.validate_document(&doc)?;
            Ok(PhysicalPlan::Insert {
                collection: collection.clone(),
                doc,
            })
        }
        IrStatement::Get { collection, id } => {
            auth.authorize(QueryAction::Read, collection)?;
            let _ = catalog.get_collection(collection)?;
            let val = bind_value_expr(id, params)?;
            let id_str = match val {
                Value::String(s) => s,
                _ => {
                    return Err(VartaError::type_error(
                        "get() _id argument must be a string",
                    ))
                }
            };
            let record_id = RecordId::new(id_str, limits)?;
            Ok(PhysicalPlan::PrimaryKeyLookup {
                collection: collection.clone(),
                id: record_id,
            })
        }
        IrStatement::Query(q) => {
            auth.authorize(QueryAction::Read, &q.collection)?;
            plan_ir_query(q, catalog, params, limits, auth)
        }
        IrStatement::Update {
            collection,
            filter,
            patch,
        } => {
            auth.authorize(QueryAction::Write, collection)?;
            let _ = catalog.get_collection(collection)?;
            let bound_patch = bind_object(patch, params)?;
            if bound_patch.contains_key("_id") {
                return Err(VartaError::invalid_query("_id is immutable"));
            }
            for k in bound_patch.keys() {
                if k.starts_with('_') {
                    return Err(VartaError::invalid_query(format!(
                        "field '{k}' uses reserved '_' prefix"
                    )));
                }
            }
            let scan_q = IrQuery {
                collection: collection.clone(),
                mode: SemanticMode::VartaQl,
                stages: vec![IrStage::Filter(filter.clone())],
            };
            let scan_plan = plan_ir_query(&scan_q, catalog, params, limits, auth)?;
            Ok(PhysicalPlan::Update {
                collection: collection.clone(),
                scan_plan: Box::new(scan_plan),
                patch: bound_patch,
            })
        }
        IrStatement::Delete { collection, filter } => {
            auth.authorize(QueryAction::Write, collection)?;
            let _ = catalog.get_collection(collection)?;
            let scan_q = IrQuery {
                collection: collection.clone(),
                mode: SemanticMode::VartaQl,
                stages: vec![IrStage::Filter(filter.clone())],
            };
            let scan_plan = plan_ir_query(&scan_q, catalog, params, limits, auth)?;
            Ok(PhysicalPlan::Delete {
                collection: collection.clone(),
                scan_plan: Box::new(scan_plan),
            })
        }
    }
}

fn validate_strict_sql_field(
    field: &str,
    coll_def: &varta_catalog::CollectionDef,
    mode: SemanticMode,
) -> Result<()> {
    if mode != SemanticMode::Sql {
        return Ok(());
    }
    let Some(ref schema) = coll_def.schema else {
        return Ok(());
    };
    if !schema.strict {
        return Ok(());
    }
    let root = field.split('.').next().unwrap_or(field);
    if root == "_id" || schema.fields.contains_key(root) {
        Ok(())
    } else {
        Err(VartaError::unknown_field(format!(
            "unknown column '{field}' on strict table '{}'",
            coll_def.name
        )))
    }
}

fn plan_ir_query(
    q: &IrQuery,
    catalog: &Catalog,
    params: &Params,
    limits: &Limits,
    auth: &dyn QueryAuthorizer,
) -> Result<PhysicalPlan> {
    let coll_def = catalog.get_collection(&q.collection)?;
    let mut stage_idx = 0usize;

    let initial_filter = match q.stages.first() {
        Some(IrStage::Filter(expr)) => {
            stage_idx = 1;
            Some(bind_expr(expr, params, limits)?)
        }
        _ => None,
    };

    let mut plan = if let Some(ref filter) = initial_filter {
        if let Some(id) = extract_primary_key_eq(filter, limits) {
            PhysicalPlan::PrimaryKeyLookup {
                collection: q.collection.clone(),
                id,
            }
        } else if let Some((field, lower, upper)) = extract_index_range(filter, coll_def) {
            PhysicalPlan::IndexRangeScan {
                collection: q.collection.clone(),
                field,
                lower,
                upper,
                residual_filter: initial_filter,
                select: None,
                sort: None,
                limit: None,
            }
        } else {
            PhysicalPlan::CollectionScan {
                collection: q.collection.clone(),
                filter: initial_filter,
                select: None,
                sort: None,
                limit: None,
            }
        }
    } else {
        PhysicalPlan::CollectionScan {
            collection: q.collection.clone(),
            filter: None,
            select: None,
            sort: None,
            limit: None,
        }
    };

    // Push down ordered `.sort(field asc[, _id asc]).take(N)` directly into `IndexRangeScan`
    // when `residual_filter` is already completely satisfied by the lower-bounded index range.
    if let PhysicalPlan::IndexRangeScan {
        field,
        lower,
        residual_filter,
        sort: None,
        limit,
        ..
    } = &mut plan
    {
        let lower_excludes_null = !matches!(lower, Bound::Unbounded);
        let exact_single_range_cmp = residual_filter
            .as_ref()
            .is_some_and(|expr| is_exact_index_bound_expr(expr, field));
        if lower_excludes_null && exact_single_range_cmp {
            if let (Some(IrStage::Sort(keys)), Some(IrStage::Limit(n))) =
                (q.stages.get(stage_idx), q.stages.get(stage_idx + 1))
            {
                if is_matching_index_asc_sort(keys, field) {
                    *residual_filter = None;
                    *limit = Some(*n);
                    stage_idx += 2;
                }
            }
        }
    }

    let mut pending_stages: Vec<PhysicalStage> = Vec::new();
    let mut has_joined = false;
    while stage_idx < q.stages.len() {
        match &q.stages[stage_idx] {
            IrStage::Filter(expr) => {
                pending_stages.push(PhysicalStage::Filter(bind_expr(expr, params, limits)?));
            }
            IrStage::Project(items) => {
                let mut proj = Vec::with_capacity(items.len());
                for item in items {
                    Catalog::validate_identifier(&item.output_name, limits)?;
                    for seg in item.path.split('.') {
                        Catalog::validate_identifier(seg, limits)?;
                    }
                    if !has_joined {
                        validate_strict_sql_field(&item.path, coll_def, q.mode)?;
                    }
                    proj.push(item.clone());
                }
                pending_stages.push(PhysicalStage::Project(proj));
            }
            IrStage::Sort(keys) => {
                for k in keys {
                    for seg in k.field.split('.') {
                        Catalog::validate_identifier(seg, limits)?;
                    }
                }
                pending_stages.push(PhysicalStage::Sort(keys.clone()));
            }
            IrStage::Limit(n) => {
                pending_stages.push(PhysicalStage::Limit(*n));
            }
            IrStage::Join(join_spec) => {
                if !pending_stages.is_empty() {
                    plan = PhysicalPlan::Pipeline {
                        input: Box::new(plan),
                        stages: std::mem::take(&mut pending_stages),
                    };
                }
                has_joined = true;
                auth.authorize(QueryAction::Read, &join_spec.right_collection)?;
                let _ = catalog.get_collection(&join_spec.right_collection)?;
                for seg in join_spec.left_field.split('.') {
                    Catalog::validate_identifier(seg, limits)?;
                }
                for seg in join_spec.right_field.split('.') {
                    Catalog::validate_identifier(seg, limits)?;
                }
                let right_plan = PhysicalPlan::CollectionScan {
                    collection: join_spec.right_collection.clone(),
                    filter: None,
                    select: None,
                    sort: None,
                    limit: None,
                };
                plan = PhysicalPlan::HashJoin {
                    left: Box::new(plan),
                    right: Box::new(right_plan),
                    left_field: join_spec.left_field.clone(),
                    right_field: join_spec.right_field.clone(),
                    select: None,
                    sort: None,
                    limit: None,
                };
            }
            IrStage::GroupBy(group_by) => {
                if !pending_stages.is_empty() {
                    plan = PhysicalPlan::Pipeline {
                        input: Box::new(plan),
                        stages: std::mem::take(&mut pending_stages),
                    };
                }
                for f in group_by {
                    for seg in f.split('.') {
                        Catalog::validate_identifier(seg, limits)?;
                    }
                }
                let agg = if let Some(IrStage::Aggregate(specs)) = q.stages.get(stage_idx + 1) {
                    stage_idx += 1;
                    for a in specs {
                        Catalog::validate_identifier(&a.alias, limits)?;
                        if let Some(ref target) = a.field {
                            for seg in target.split('.') {
                                Catalog::validate_identifier(seg, limits)?;
                            }
                        }
                    }
                    specs.clone()
                } else {
                    Vec::new()
                };
                plan = PhysicalPlan::GroupAggregate {
                    input: Box::new(plan),
                    group_by: group_by.clone(),
                    agg,
                    select: None,
                    sort: None,
                    limit: None,
                };
            }
            IrStage::Aggregate(specs) => {
                if !pending_stages.is_empty() {
                    plan = PhysicalPlan::Pipeline {
                        input: Box::new(plan),
                        stages: std::mem::take(&mut pending_stages),
                    };
                }
                for a in specs {
                    Catalog::validate_identifier(&a.alias, limits)?;
                    if let Some(ref target) = a.field {
                        for seg in target.split('.') {
                            Catalog::validate_identifier(seg, limits)?;
                        }
                    }
                }
                plan = PhysicalPlan::GroupAggregate {
                    input: Box::new(plan),
                    group_by: Vec::new(),
                    agg: specs.clone(),
                    select: None,
                    sort: None,
                    limit: None,
                };
            }
            IrStage::Union(union_q) => {
                if !pending_stages.is_empty() {
                    plan = PhysicalPlan::Pipeline {
                        input: Box::new(plan),
                        stages: std::mem::take(&mut pending_stages),
                    };
                }
                auth.authorize(QueryAction::Read, &union_q.collection)?;
                let right_plan = plan_ir_query(union_q, catalog, params, limits, auth)?;
                plan = PhysicalPlan::Union {
                    left: Box::new(plan),
                    right: Box::new(right_plan),
                };
            }
        }
        stage_idx += 1;
    }

    if !pending_stages.is_empty() {
        plan = PhysicalPlan::Pipeline {
            input: Box::new(plan),
            stages: pending_stages,
        };
    }

    Ok(plan)
}

fn extract_primary_key_eq(expr: &BoundExpr, limits: &Limits) -> Option<RecordId> {
    match expr {
        BoundExpr::Compare {
            field,
            op: Comparator::Eq,
            value: Value::String(s),
        } if field == "_id" => RecordId::new(s.clone(), limits).ok(),
        _ => None,
    }
}

fn is_exact_index_bound_expr(expr: &BoundExpr, index_field: &str) -> bool {
    matches!(
        expr,
        BoundExpr::Compare {
            field,
            op: Comparator::Eq | Comparator::Ge | Comparator::Gt,
            value,
        } if field == index_field && !matches!(value, Value::Null)
    )
}

fn is_matching_index_asc_sort(keys: &[IrOrderKey], index_field: &str) -> bool {
    match keys {
        [k1] => k1.field == index_field && !k1.descending,
        [k1, k2] => {
            k1.field == index_field && !k1.descending && k2.field == "_id" && !k2.descending
        }
        _ => false,
    }
}

fn extract_index_range(
    expr: &BoundExpr,
    coll_def: &varta_catalog::CollectionDef,
) -> Option<(String, Bound<IndexKey>, Bound<IndexKey>)> {
    match expr {
        BoundExpr::Compare { field, op, value } => {
            if !coll_def.indexes.contains_key(field) || matches!(value, Value::Null) {
                return None;
            }
            let key = value.to_index_key().ok()?;
            let (lower, upper) = match op {
                Comparator::Eq => (Bound::Included(key.clone()), Bound::Included(key)),
                Comparator::Ge => (Bound::Included(key), Bound::Unbounded),
                Comparator::Gt => (Bound::Excluded(key), Bound::Unbounded),
                Comparator::Le => (Bound::Unbounded, Bound::Included(key)),
                Comparator::Lt => (Bound::Unbounded, Bound::Excluded(key)),
                Comparator::Ne => return None,
            };
            Some((field.clone(), lower, upper))
        }
        BoundExpr::And(parts) => {
            for p in parts {
                if let Some(found) = extract_index_range(p, coll_def) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn bind_expr(expr: &Expr, params: &Params, limits: &Limits) -> Result<BoundExpr> {
    match expr {
        Expr::Or(parts) => Ok(BoundExpr::Or(
            parts
                .iter()
                .map(|p| bind_expr(p, params, limits))
                .collect::<Result<Vec<_>>>()?,
        )),
        Expr::And(parts) => Ok(BoundExpr::And(
            parts
                .iter()
                .map(|p| bind_expr(p, params, limits))
                .collect::<Result<Vec<_>>>()?,
        )),
        Expr::Not(inner) => Ok(BoundExpr::Not(Box::new(bind_expr(inner, params, limits)?))),
        Expr::IsNull(field) => {
            Catalog::validate_identifier(field, limits)?;
            Ok(BoundExpr::IsNull(field.clone()))
        }
        Expr::IsMissing(field) => {
            Catalog::validate_identifier(field, limits)?;
            Ok(BoundExpr::IsMissing(field.clone()))
        }
        Expr::Compare { field, op, value } => {
            Catalog::validate_identifier(field, limits)?;
            let bound_val = bind_value_expr(value, params)?;
            Ok(BoundExpr::Compare {
                field: field.clone(),
                op: *op,
                value: bound_val,
            })
        }
    }
}

fn bind_object(
    obj: &BTreeMap<String, ValueExpr>,
    params: &Params,
) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        out.insert(k.clone(), bind_value_expr(v, params)?);
    }
    Ok(out)
}

fn bind_value_expr(expr: &ValueExpr, params: &Params) -> Result<Value> {
    match expr {
        ValueExpr::Literal(v) => Ok(v.clone()),
        ValueExpr::Param(name) => params.get(name).cloned().ok_or_else(|| {
            VartaError::invalid_query(format!("missing required query parameter '${name}'"))
        }),
        ValueExpr::Array(items) => Ok(Value::Array(
            items
                .iter()
                .map(|i| bind_value_expr(i, params))
                .collect::<Result<Vec<_>>>()?,
        )),
        ValueExpr::Object(map) => Ok(Value::Object(bind_object(map, params)?)),
    }
}
