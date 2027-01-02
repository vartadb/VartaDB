//! Binder and logical/physical query planner with EXPLAIN support.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use varta_catalog::{Catalog, CollectionSchema};
use varta_ir::{
    is_virtual_catalog_name, lower_vql, validate_ir_scope, EnsureTarget, IrMerge, IrOrderKey,
    IrQuery, IrStage, IrStatement, JoinType, LimitSpec, MergeMatchedAction, MergeNotMatchedAction,
    MergeSource, MergeWhenClause, OnConflictPolicy, SemanticMode, SetOpKind,
};
use varta_types::{
    from_jsonb_str, generate_uuid_v4, Decimal, Document, FieldType, FiniteF64, IndexKey, Limits,
    RecordId, Result, Timestamp, Value, VartaError,
};
use varta_vql::{
    AggSpec, BinaryOp, CastType, Comparator, Expr, ScalarFunc, SortSpec, Statement, ValueExpr,
};

use crate::eval::{BoundExpr, BoundValueExpr};

/// Bound keyset pagination cursor (`LS08`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeysetCursor {
    pub snapshot_seq: u64,
    pub query_fingerprint: String,
    pub policy_epoch: u64,
    pub sort_keys: Vec<IndexKey>,
    pub last_row_identity: String,
    pub expires_at_unix_ms: u64,
}

impl KeysetCursor {
    /// Validates cursor binding against snapshot sequence, query fingerprint,
    /// security policy epoch, non-empty logical identity, and expiration (`LS08`).
    pub fn validate(
        &self,
        snapshot_seq: u64,
        query_fingerprint: &str,
        policy_epoch: u64,
        now_unix_ms: u64,
    ) -> Result<()> {
        if now_unix_ms > self.expires_at_unix_ms {
            return Err(VartaError::snapshot_expired(
                "keyset cursor expired; restart query on a fresh snapshot",
            ));
        }
        if self.last_row_identity.is_empty()
            || self.snapshot_seq != snapshot_seq
            || self.query_fingerprint != query_fingerprint
            || self.policy_epoch != policy_epoch
        {
            return Err(VartaError::invalid_cursor(
                "keyset cursor does not match snapshot, query fingerprint, or policy epoch",
            ));
        }
        Ok(())
    }
}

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

/// Bound conflict-resolution plan for `INSERT ... ON CONFLICT` (`Wave 7`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnConflictPlan {
    DoNothing {
        target_columns: Vec<String>,
    },
    DoUpdate {
        target_columns: Vec<String>,
        patch: BTreeMap<String, Value>,
    },
}

/// Bound source relation for [`PhysicalPlan::Merge`] (`Wave 22`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundMergeSource {
    Table {
        collection: String,
        alias: Option<String>,
    },
    Subquery {
        plan: Box<PhysicalPlan>,
        alias: Option<String>,
    },
}

/// Bound `WHEN MATCHED` action in [`PhysicalPlan::Merge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundMergeMatchedAction {
    Update {
        assignments: Vec<(String, BoundValueExpr)>,
    },
    Delete,
}

/// Bound `WHEN NOT MATCHED` action in [`PhysicalPlan::Merge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundMergeNotMatchedAction {
    Insert {
        columns: Vec<String>,
        values: Vec<BoundValueExpr>,
    },
}

/// Bound conditional branch in [`PhysicalPlan::Merge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundMergeWhenClause {
    Matched {
        condition: Option<BoundExpr>,
        action: BoundMergeMatchedAction,
    },
    NotMatched {
        condition: Option<BoundExpr>,
        action: BoundMergeNotMatchedAction,
    },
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
        unique_indexes: Vec<(String, Vec<String>)>,
    },
    CreateIndex {
        collection: String,
        field: String,
        unique: bool,
        if_not_exists: bool,
    },
    Insert {
        collection: String,
        doc: Document,
        on_conflict: Option<OnConflictPlan>,
        output: Option<Vec<varta_ir::OutputItem>>,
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
    CompositeIndexLookup {
        collection: String,
        index_name: String,
        fields: Vec<String>,
        keys: Vec<IndexKey>,
        residual_filter: Option<BoundExpr>,
        select: Option<Vec<String>>,
        sort: Option<Vec<SortSpec>>,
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
        left_alias: String,
        right_alias: String,
        left_field: String,
        right_field: String,
        join_type: JoinType,
        extra_on: Option<BoundExpr>,
        mode: SemanticMode,
        right_schema_fields: Vec<String>,
        select: Option<Vec<String>>,
        sort: Option<SortSpec>,
        limit: Option<usize>,
    },
    GroupAggregate {
        input: Box<PhysicalPlan>,
        group_by: Vec<String>,
        agg: Vec<AggSpec>,
        mode: SemanticMode,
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
        mode: SemanticMode,
    },
    Update {
        collection: String,
        scan_plan: Box<PhysicalPlan>,
        require_target: bool,
        patch: BTreeMap<String, BoundValueExpr>,
        check_exprs: Vec<BoundExpr>,
        output: Option<Vec<varta_ir::OutputItem>>,
    },
    Delete {
        collection: String,
        scan_plan: Box<PhysicalPlan>,
        require_target: bool,
        output: Option<Vec<varta_ir::OutputItem>>,
    },
    Merge {
        target_collection: String,
        target_alias: Option<String>,
        source: BoundMergeSource,
        on_condition: BoundExpr,
        when_clauses: Vec<BoundMergeWhenClause>,
        check_exprs: Vec<BoundExpr>,
    },
    Ensure {
        target: BoundEnsureTarget,
        predicate: BoundExpr,
    },
    TransactionBlock(Vec<PhysicalPlan>),
    Begin,
    Commit,
    Rollback,
    Explain(Box<PhysicalPlan>),
    SetOp {
        left: Box<PhysicalPlan>,
        op: SetOpKind,
        all: bool,
        right: Box<PhysicalPlan>,
    },
    WithCtes {
        ctes: Vec<(String, PhysicalPlan)>,
        body: Box<PhysicalPlan>,
    },
    CteScan {
        name: String,
        alias: Option<String>,
        mode: SemanticMode,
    },
    InfoSchemaScan {
        view: String,
        alias: Option<String>,
    },
    DerivedScan {
        inner: Box<PhysicalPlan>,
        alias: Option<String>,
    },
    WithSubqueries {
        subqueries: Vec<(PhysicalPlan, Option<String>)>,
        inner: Box<PhysicalPlan>,
    },
}

/// Bound target selector for a record-local `ensure` assertion (`VQL10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundEnsureTarget {
    Get { collection: String, id: RecordId },
    ImplicitCurrent,
}

/// Bound projection item for `PhysicalStage::Project`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundProjection {
    pub output_name: String,
    pub path: String,
    pub expr: Option<BoundValueExpr>,
}

/// Ordered post-scan physical pipeline stage (`S04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhysicalStage {
    Filter(BoundExpr),
    Project(Vec<BoundProjection>),
    Distinct,
    Sort(Vec<IrOrderKey>),
    Offset(usize),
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
            PhysicalPlan::CreateIndex {
                collection,
                field,
                unique,
                ..
            } => {
                format!("CreateIndex(collection={collection}, field={field}, unique={unique})")
            }
            PhysicalPlan::Insert {
                collection, doc, ..
            } => {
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
            PhysicalPlan::CompositeIndexLookup {
                collection,
                index_name,
                fields,
                keys,
                ..
            } => {
                format!(
                    "CompositeIndexLookup(collection={collection}, index={index_name}, fields={fields:?}, keys={keys:?})"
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
                left_alias,
                right_alias,
                left_field,
                right_field,
                join_type,
                ..
            } => {
                format!(
                    "HashJoin(left={}, right={}, aliases={left_alias}/{right_alias}, type={join_type:?}, on={left_field}=={right_field})",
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
            PhysicalPlan::Pipeline { input, stages, .. } => {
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
                ..
            } => {
                format!(
                    "Delete(collection={collection}, input={})",
                    scan_plan.explain_string()
                )
            }
            PhysicalPlan::Merge {
                target_collection,
                when_clauses,
                ..
            } => {
                format!(
                    "Merge(target={target_collection}, clauses={})",
                    when_clauses.len()
                )
            }
            PhysicalPlan::Ensure { .. } => "Ensure(record_local)".to_string(),
            PhysicalPlan::TransactionBlock(steps) => {
                format!("TransactionBlock(steps={})", steps.len())
            }
            PhysicalPlan::Begin => "Begin".to_string(),
            PhysicalPlan::Commit => "Commit".to_string(),
            PhysicalPlan::Rollback => "Rollback".to_string(),
            PhysicalPlan::Explain(inner) => format!("Explain({})", inner.explain_string()),
            PhysicalPlan::SetOp {
                left,
                op,
                all,
                right,
            } => format!(
                "SetOp({:?}, all={all}, {}, {})",
                op,
                left.explain_string(),
                right.explain_string()
            ),
            PhysicalPlan::WithCtes { ctes, body } => {
                format!("WithCtes(count={}, {})", ctes.len(), body.explain_string())
            }
            PhysicalPlan::CteScan { name, .. } => format!("CteScan(name={name})"),
            PhysicalPlan::InfoSchemaScan { view, .. } => {
                format!("InfoSchemaScan(view={view})")
            }
            PhysicalPlan::DerivedScan { inner, .. } => {
                format!("DerivedScan({})", inner.explain_string())
            }
            PhysicalPlan::WithSubqueries { subqueries, inner } => format!(
                "WithSubqueries(count={}, {})",
                subqueries.len(),
                inner.explain_string()
            ),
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
            PhysicalPlan::CompositeIndexLookup { .. } => PlanCost {
                estimated_rows: 1,
                estimated_cost: 2,
            },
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
    plan_ir_statement_with_options(ir, catalog, params, limits, auth, false)
}

/// Binds and plans an [`IrStatement`] with optional PostgreSQL-dialect contextual coercion of
/// quoted scalar literals (`INSERT` values and `UPDATE SET` RHS) against the target column's
/// strict schema type. Native SQL S1/S2 and VartaQL keep `pg_quoted_literal_coercion = false`.
pub fn plan_ir_statement_with_options(
    ir: &IrStatement,
    catalog: &Catalog,
    params: &Params,
    limits: &Limits,
    auth: &dyn QueryAuthorizer,
    pg_quoted_literal_coercion: bool,
) -> Result<PhysicalPlan> {
    validate_ir_scope(ir)?;
    match ir {
        IrStatement::Begin => Ok(PhysicalPlan::Begin),
        IrStatement::Commit => Ok(PhysicalPlan::Commit),
        IrStatement::Rollback => Ok(PhysicalPlan::Rollback),
        IrStatement::Explain(inner) => {
            let inner_plan = plan_ir_statement_with_options(
                inner,
                catalog,
                params,
                limits,
                auth,
                pg_quoted_literal_coercion,
            )?;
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
        IrStatement::CreateTable {
            collection,
            schema,
            unique_indexes,
        } => {
            Catalog::validate_identifier(collection, limits)?;
            auth.authorize(QueryAction::Ddl, collection)?;
            for col in schema.fields.keys() {
                Catalog::validate_identifier(col, limits)?;
            }
            for (idx_name, cols) in unique_indexes {
                Catalog::validate_identifier(idx_name, limits)?;
                for col in cols {
                    Catalog::validate_identifier(col, limits)?;
                }
            }
            Ok(PhysicalPlan::CreateTable {
                collection: collection.clone(),
                schema: schema.clone(),
                unique_indexes: unique_indexes.clone(),
            })
        }
        IrStatement::CreateIndex {
            collection,
            field,
            unique,
            if_not_exists,
        } => {
            Catalog::validate_identifier(collection, limits)?;
            Catalog::validate_identifier(field, limits)?;
            auth.authorize(QueryAction::Ddl, collection)?;
            let _ = catalog.get_collection(collection)?;
            Ok(PhysicalPlan::CreateIndex {
                collection: collection.clone(),
                field: field.clone(),
                unique: *unique,
                if_not_exists: *if_not_exists,
            })
        }
        IrStatement::Insert {
            collection,
            object,
            on_conflict,
            output,
        } => {
            auth.authorize(QueryAction::Write, collection)?;
            let coll_def = catalog.get_collection(collection)?;
            let bound_map = bind_insert_object(
                object,
                coll_def.schema.as_ref(),
                params,
                limits,
                pg_quoted_literal_coercion,
            )?;
            let doc = Document::from_object(bound_map, limits)?;
            // Defer requiredness of identity and DEFAULT gen_random_uuid() columns until allocation
            // runs in `varta-core`; `varta-txn` still enforces full schema at commit time.
            if let Some(schema) = &coll_def.schema {
                if schema
                    .fields
                    .values()
                    .any(|f| f.identity.is_some() || f.default_gen_uuid)
                {
                    let mut pre_schema = schema.clone();
                    for f in pre_schema.fields.values_mut() {
                        if f.identity.is_some() || f.default_gen_uuid {
                            f.required = false;
                        }
                    }
                    pre_schema.validate_document(&doc)?;
                } else {
                    schema.validate_document(&doc)?;
                }
            }
            let conflict_plan = match on_conflict {
                None => None,
                Some(OnConflictPolicy::DoNothing { target_columns }) => {
                    Some(OnConflictPlan::DoNothing {
                        target_columns: target_columns.clone(),
                    })
                }
                Some(OnConflictPolicy::DoUpdate {
                    target_columns,
                    assignments,
                }) => {
                    let mut patch = BTreeMap::new();
                    for (col, vexpr) in assignments {
                        if col == "_id" {
                            return Err(VartaError::invalid_query("_id is immutable"));
                        }
                        let val = if let ValueExpr::Field(path) = vexpr {
                            if let Some((prefix, field)) = path.split_once('.') {
                                if prefix.eq_ignore_ascii_case("EXCLUDED") {
                                    if field == "_id" {
                                        Value::String(doc.id.as_str().to_string())
                                    } else {
                                        doc.fields.get(field).cloned().unwrap_or(Value::Null)
                                    }
                                } else {
                                    bind_value_expr(vexpr, params, limits)?
                                }
                            } else {
                                bind_value_expr(vexpr, params, limits)?
                            }
                        } else {
                            bind_value_expr(vexpr, params, limits)?
                        };
                        patch.insert(col.clone(), val);
                    }
                    Some(OnConflictPlan::DoUpdate {
                        target_columns: target_columns.clone(),
                        patch,
                    })
                }
            };
            if let Some(items) = output {
                for item in items {
                    if item.source == varta_ir::OutputSource::Deleted {
                        return Err(VartaError::invalid_query(
                            "INSERT OUTPUT cannot reference DELETED row image",
                        ));
                    }
                    if let Some(col) = &item.column {
                        validate_strict_schema_field(
                            col,
                            coll_def,
                            collection,
                            None,
                            &BTreeSet::new(),
                        )?;
                    }
                }
            }
            Ok(PhysicalPlan::Insert {
                collection: collection.clone(),
                doc,
                on_conflict: conflict_plan,
                output: output.clone(),
            })
        }
        IrStatement::Get { collection, id } => {
            auth.authorize(QueryAction::Read, collection)?;
            let _ = catalog.get_collection(collection)?;
            let val = bind_value_expr(id, params, limits)?;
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
            target_id,
            filter,
            sort,
            limit,
            patch,
            output,
        } => {
            auth.authorize(QueryAction::Write, collection)?;
            let coll_def = catalog.get_collection(collection)?;
            let mut bound_patch = BTreeMap::new();
            for (k, v) in patch {
                if k == "_id" {
                    return Err(VartaError::invalid_query("_id is immutable"));
                }
                if k.starts_with('_') {
                    return Err(VartaError::invalid_query(format!(
                        "field '{k}' uses reserved '_' prefix"
                    )));
                }
                validate_strict_schema_field(k, coll_def, collection, None, &BTreeSet::new())?;
                validate_strict_value_expr(v, coll_def, collection, None, &BTreeSet::new())?;
                let bound_rhs = bind_update_value_expr(
                    v,
                    k,
                    coll_def.schema.as_ref(),
                    params,
                    limits,
                    pg_quoted_literal_coercion,
                )?;
                bound_patch.insert(k.clone(), bound_rhs);
            }
            let (scan_plan, require_target) = if let Some(id_expr) = target_id {
                let val = bind_value_expr(id_expr, params, limits)?;
                let id_str = match val {
                    Value::String(s) => s,
                    _ => {
                        return Err(VartaError::type_error(
                            "get() _id argument must be a string",
                        ))
                    }
                };
                let record_id = RecordId::new(id_str, limits)?;
                (
                    PhysicalPlan::PrimaryKeyLookup {
                        collection: collection.clone(),
                        id: record_id,
                    },
                    true,
                )
            } else {
                let mut stages = Vec::new();
                if let Some(f) = filter {
                    stages.push(IrStage::Filter(f.clone()));
                }
                if !sort.is_empty() {
                    stages.push(IrStage::Sort(sort.clone()));
                }
                if let Some(lim) = limit {
                    stages.push(IrStage::Limit(lim.clone()));
                }
                let scan_q = IrQuery {
                    ctes: Vec::new(),
                    collection: collection.clone(),
                    alias: None,
                    mode: SemanticMode::VartaQl,
                    stages,
                    subqueries: Vec::new(),
                    derived_from: None,
                };
                (
                    plan_ir_query(&scan_q, catalog, params, limits, auth)?,
                    false,
                )
            };
            if let Some(items) = output {
                for item in items {
                    if let Some(col) = &item.column {
                        validate_strict_schema_field(
                            col,
                            coll_def,
                            collection,
                            None,
                            &BTreeSet::new(),
                        )?;
                    }
                }
            }
            Ok(PhysicalPlan::Update {
                collection: collection.clone(),
                scan_plan: Box::new(scan_plan),
                require_target,
                patch: bound_patch,
                check_exprs: Vec::new(),
                output: output.clone(),
            })
        }
        IrStatement::Delete {
            collection,
            target_id,
            filter,
            sort,
            limit,
            output,
        } => {
            auth.authorize(QueryAction::Write, collection)?;
            let coll_def = catalog.get_collection(collection)?;
            let (scan_plan, require_target) = if let Some(id_expr) = target_id {
                let val = bind_value_expr(id_expr, params, limits)?;
                let id_str = match val {
                    Value::String(s) => s,
                    _ => {
                        return Err(VartaError::type_error(
                            "get() _id argument must be a string",
                        ))
                    }
                };
                let record_id = RecordId::new(id_str, limits)?;
                (
                    PhysicalPlan::PrimaryKeyLookup {
                        collection: collection.clone(),
                        id: record_id,
                    },
                    true,
                )
            } else {
                let mut stages = Vec::new();
                if let Some(f) = filter {
                    stages.push(IrStage::Filter(f.clone()));
                }
                if !sort.is_empty() {
                    stages.push(IrStage::Sort(sort.clone()));
                }
                if let Some(lim) = limit {
                    stages.push(IrStage::Limit(lim.clone()));
                }
                let scan_q = IrQuery {
                    ctes: Vec::new(),
                    collection: collection.clone(),
                    alias: None,
                    mode: SemanticMode::VartaQl,
                    stages,
                    subqueries: Vec::new(),
                    derived_from: None,
                };
                (
                    plan_ir_query(&scan_q, catalog, params, limits, auth)?,
                    false,
                )
            };
            if let Some(items) = output {
                for item in items {
                    if item.source == varta_ir::OutputSource::Inserted {
                        return Err(VartaError::invalid_query(
                            "DELETE OUTPUT cannot reference INSERTED row image",
                        ));
                    }
                    if let Some(col) = &item.column {
                        validate_strict_schema_field(
                            col,
                            coll_def,
                            collection,
                            None,
                            &BTreeSet::new(),
                        )?;
                    }
                }
            }
            Ok(PhysicalPlan::Delete {
                collection: collection.clone(),
                scan_plan: Box::new(scan_plan),
                require_target,
                output: output.clone(),
            })
        }
        IrStatement::Merge(merge) => plan_ir_merge(merge, catalog, params, limits, auth),
        IrStatement::Ensure { target, predicate } => {
            let bound_target = match target {
                EnsureTarget::Get { collection, id } => {
                    auth.authorize(QueryAction::Read, collection)?;
                    let coll_def = catalog.get_collection(collection)?;
                    validate_strict_expr(predicate, coll_def, collection, None, &BTreeSet::new())?;
                    let val = bind_value_expr(id, params, limits)?;
                    let id_str = match val {
                        Value::String(s) => s,
                        _ => {
                            return Err(VartaError::type_error(
                                "get() _id argument must be a string",
                            ))
                        }
                    };
                    let record_id = RecordId::new(id_str, limits)?;
                    BoundEnsureTarget::Get {
                        collection: collection.clone(),
                        id: record_id,
                    }
                }
                EnsureTarget::ImplicitCurrent => BoundEnsureTarget::ImplicitCurrent,
            };
            let bound_pred = bind_expr(predicate, params, limits)?;
            Ok(PhysicalPlan::Ensure {
                target: bound_target,
                predicate: bound_pred,
            })
        }
        IrStatement::CreateBranch { .. }
        | IrStatement::DropBranch { .. }
        | IrStatement::ListBranches
        | IrStatement::CreateRule { .. }
        | IrStatement::DropRule { .. }
        | IrStatement::CreateSequence { .. }
        | IrStatement::DropSequence { .. }
        | IrStatement::SequenceExpr { .. }
        | IrStatement::ListRules
        | IrStatement::Savepoint(_)
        | IrStatement::ReleaseSavepoint(_)
        | IrStatement::RollbackToSavepoint(_) => Err(VartaError::invalid_query(
            "branch, rule, and savepoint statements must be executed via Session",
        )),
        IrStatement::TransactionBlock(stmts) => {
            let mut planned = Vec::with_capacity(stmts.len());
            for s in stmts {
                planned.push(plan_ir_statement_with_options(
                    s,
                    catalog,
                    params,
                    limits,
                    auth,
                    pg_quoted_literal_coercion,
                )?);
            }
            Ok(PhysicalPlan::TransactionBlock(planned))
        }
    }
}

fn strip_self_prefix<'a>(field: &'a str, collection: &str, alias: Option<&str>) -> &'a str {
    if let Some((prefix, rest)) = field.split_once('.') {
        if alias.is_some_and(|a| a == prefix) || prefix == collection {
            return rest;
        }
    }
    field
}

fn check_merge_unqualified_ambiguity_expr(
    expr: &Expr,
    overlap_cols: &BTreeSet<String>,
) -> Result<()> {
    match expr {
        Expr::BoolLiteral(_) | Expr::ExistsSubquery { .. } => Ok(()),
        Expr::InSubquery { expr, .. } => check_merge_unqualified_ambiguity_val(expr, overlap_cols),
        Expr::Or(parts) | Expr::And(parts) => {
            for p in parts {
                check_merge_unqualified_ambiguity_expr(p, overlap_cols)?;
            }
            Ok(())
        }
        Expr::Not(inner) => check_merge_unqualified_ambiguity_expr(inner, overlap_cols),
        Expr::Compare { field, value, .. } => {
            if !field.contains('.') && overlap_cols.contains(field) {
                return Err(VartaError::ambiguous_reference(format!(
                    "ambiguous unqualified column '{field}' in MERGE condition"
                )));
            }
            check_merge_unqualified_ambiguity_val(value, overlap_cols)
        }
        Expr::IsNull(field) | Expr::IsMissing(field) => {
            if !field.contains('.') && overlap_cols.contains(field) {
                return Err(VartaError::ambiguous_reference(format!(
                    "ambiguous unqualified column '{field}' in MERGE condition"
                )));
            }
            Ok(())
        }
        Expr::CompareExpr { lhs, rhs, .. } | Expr::IsDistinctFrom { lhs, rhs, .. } => {
            check_merge_unqualified_ambiguity_val(lhs, overlap_cols)?;
            check_merge_unqualified_ambiguity_val(rhs, overlap_cols)
        }
        Expr::Like {
            expr,
            pattern,
            escape,
            ..
        } => {
            check_merge_unqualified_ambiguity_val(expr, overlap_cols)?;
            check_merge_unqualified_ambiguity_val(pattern, overlap_cols)?;
            if let Some(esc) = escape {
                check_merge_unqualified_ambiguity_val(esc, overlap_cols)?;
            }
            Ok(())
        }
    }
}

fn check_merge_unqualified_ambiguity_val(
    val: &ValueExpr,
    overlap_cols: &BTreeSet<String>,
) -> Result<()> {
    match val {
        ValueExpr::Literal(_) | ValueExpr::Param(_) | ValueExpr::ScalarSubquery(_) => Ok(()),
        ValueExpr::Field(field) => {
            if !field.contains('.') && overlap_cols.contains(field) {
                return Err(VartaError::ambiguous_reference(format!(
                    "ambiguous unqualified column '{field}' in MERGE expression"
                )));
            }
            Ok(())
        }
        ValueExpr::Array(items) | ValueExpr::Call { args: items, .. } => {
            for it in items {
                check_merge_unqualified_ambiguity_val(it, overlap_cols)?;
            }
            Ok(())
        }
        ValueExpr::Object(map) => {
            for v in map.values() {
                check_merge_unqualified_ambiguity_val(v, overlap_cols)?;
            }
            Ok(())
        }
        ValueExpr::UnaryNeg(inner) | ValueExpr::Cast { expr: inner, .. } => {
            check_merge_unqualified_ambiguity_val(inner, overlap_cols)
        }
        ValueExpr::Binary { lhs, rhs, .. } => {
            check_merge_unqualified_ambiguity_val(lhs, overlap_cols)?;
            check_merge_unqualified_ambiguity_val(rhs, overlap_cols)
        }
        ValueExpr::If {
            cond,
            then_expr,
            else_expr,
        } => {
            check_merge_unqualified_ambiguity_expr(cond, overlap_cols)?;
            check_merge_unqualified_ambiguity_val(then_expr, overlap_cols)?;
            check_merge_unqualified_ambiguity_val(else_expr, overlap_cols)
        }
    }
}

fn plan_ir_merge(
    merge: &IrMerge,
    catalog: &Catalog,
    params: &Params,
    limits: &Limits,
    auth: &dyn QueryAuthorizer,
) -> Result<PhysicalPlan> {
    auth.authorize(QueryAction::Write, &merge.target_collection)?;
    let target_def = catalog.get_collection(&merge.target_collection)?;

    let mut overlap_cols = BTreeSet::new();
    let bound_source = match &merge.source {
        MergeSource::Table { collection, alias } => {
            if is_virtual_catalog_name(collection) && catalog.get_collection(collection).is_err() {
                BoundMergeSource::Subquery {
                    plan: Box::new(PhysicalPlan::InfoSchemaScan {
                        view: collection.clone(),
                        alias: alias.clone(),
                    }),
                    alias: alias.clone(),
                }
            } else {
                auth.authorize(QueryAction::Read, collection)?;
                let src_def = catalog.get_collection(collection)?;
                if merge.target_alias.is_none()
                    && alias.is_none()
                    && collection == &merge.target_collection
                {
                    return Err(VartaError::ambiguous_reference(format!(
                        "self-MERGE on '{}' requires distinct table/source aliases",
                        merge.target_collection
                    )));
                }
                overlap_cols.insert("_id".to_string());
                if let (Some(ts), Some(ss)) = (&target_def.schema, &src_def.schema) {
                    for f in ts.fields.keys() {
                        if ss.fields.contains_key(f) {
                            overlap_cols.insert(f.clone());
                        }
                    }
                }
                BoundMergeSource::Table {
                    collection: collection.clone(),
                    alias: alias.clone(),
                }
            }
        }
        MergeSource::Subquery { query, alias } => {
            if !is_virtual_catalog_name(&query.collection) {
                auth.authorize(QueryAction::Read, &query.collection)?;
            }
            let sub_plan = plan_ir_query(query, catalog, params, limits, auth)?;
            BoundMergeSource::Subquery {
                plan: Box::new(sub_plan),
                alias: alias.clone(),
            }
        }
    };

    if !overlap_cols.is_empty() {
        check_merge_unqualified_ambiguity_expr(&merge.on_condition, &overlap_cols)?;
    }
    let bound_on = bind_expr(&merge.on_condition, params, limits)?;

    let mut bound_clauses = Vec::with_capacity(merge.when_clauses.len());
    for clause in &merge.when_clauses {
        match clause {
            MergeWhenClause::Matched { condition, action } => {
                if let Some(cond) = condition {
                    if !overlap_cols.is_empty() {
                        check_merge_unqualified_ambiguity_expr(cond, &overlap_cols)?;
                    }
                }
                let bound_cond = condition
                    .as_ref()
                    .map(|c| bind_expr(c, params, limits))
                    .transpose()?;
                let bound_action = match action {
                    MergeMatchedAction::Delete => BoundMergeMatchedAction::Delete,
                    MergeMatchedAction::Update { assignments } => {
                        let mut bound_assigns = Vec::with_capacity(assignments.len());
                        let mut seen = BTreeSet::new();
                        for (raw_col, vexpr) in assignments {
                            if !overlap_cols.is_empty() {
                                check_merge_unqualified_ambiguity_val(vexpr, &overlap_cols)?;
                            }
                            let norm_col = if let Some((prefix, rest)) = raw_col.split_once('.') {
                                let valid_prefix =
                                    merge.target_alias.as_deref().is_some_and(|a| a == prefix)
                                        || prefix == merge.target_collection;
                                if !valid_prefix {
                                    return Err(VartaError::invalid_query(format!(
                                        "MERGE UPDATE column '{raw_col}' must qualify target table"
                                    )));
                                }
                                rest
                            } else {
                                raw_col.as_str()
                            };
                            if norm_col == "_id" {
                                return Err(VartaError::invalid_query("_id is immutable"));
                            }
                            if norm_col.starts_with('_') {
                                return Err(VartaError::invalid_query(format!(
                                    "field '{norm_col}' uses reserved '_' prefix"
                                )));
                            }
                            if !seen.insert(norm_col.to_string()) {
                                return Err(VartaError::invalid_query(format!(
                                    "duplicate column '{norm_col}' in MERGE UPDATE SET"
                                )));
                            }
                            validate_strict_schema_field(
                                norm_col,
                                target_def,
                                &merge.target_collection,
                                None,
                                &BTreeSet::new(),
                            )?;
                            bound_assigns.push((
                                norm_col.to_string(),
                                bind_value_expr_to_bound(vexpr, params, limits)?,
                            ));
                        }
                        BoundMergeMatchedAction::Update {
                            assignments: bound_assigns,
                        }
                    }
                };
                bound_clauses.push(BoundMergeWhenClause::Matched {
                    condition: bound_cond,
                    action: bound_action,
                });
            }
            MergeWhenClause::NotMatched { condition, action } => {
                let bound_cond = condition
                    .as_ref()
                    .map(|c| bind_expr(c, params, limits))
                    .transpose()?;
                let MergeNotMatchedAction::Insert { columns, values } = action;
                if columns.is_empty() {
                    return Err(VartaError::invalid_query(
                        "MERGE INSERT requires an explicit column list",
                    ));
                }
                if columns.len() != values.len() {
                    return Err(VartaError::invalid_query(format!(
                        "MERGE INSERT column count ({}) does not match VALUES count ({})",
                        columns.len(),
                        values.len()
                    )));
                }
                let mut seen = BTreeSet::new();
                for col in columns {
                    if !seen.insert(col.clone()) {
                        return Err(VartaError::invalid_query(format!(
                            "duplicate column '{col}' in MERGE INSERT"
                        )));
                    }
                    if col != "_id" {
                        validate_strict_schema_field(
                            col,
                            target_def,
                            &merge.target_collection,
                            None,
                            &BTreeSet::new(),
                        )?;
                    }
                }
                let mut bound_vals = Vec::with_capacity(values.len());
                for v in values {
                    bound_vals.push(bind_value_expr_to_bound(v, params, limits)?);
                }
                bound_clauses.push(BoundMergeWhenClause::NotMatched {
                    condition: bound_cond,
                    action: BoundMergeNotMatchedAction::Insert {
                        columns: columns.clone(),
                        values: bound_vals,
                    },
                });
            }
        }
    }

    Ok(PhysicalPlan::Merge {
        target_collection: merge.target_collection.clone(),
        target_alias: merge.target_alias.clone(),
        source: bound_source,
        on_condition: bound_on,
        when_clauses: bound_clauses,
        check_exprs: Vec::new(),
    })
}

fn validate_strict_schema_field(
    field: &str,
    coll_def: &varta_catalog::CollectionDef,
    collection: &str,
    alias: Option<&str>,
    outer_aliases: &BTreeSet<String>,
) -> Result<()> {
    let Some(ref schema) = coll_def.schema else {
        return Ok(());
    };
    if let Some((prefix, _)) = field.split_once('.') {
        if alias != Some(prefix) && collection != prefix && outer_aliases.contains(prefix) {
            return Ok(());
        }
    }
    let normalized = strip_self_prefix(field, collection, alias);
    schema.validate_field_path(normalized)
}

fn validate_strict_value_expr(
    val: &ValueExpr,
    coll_def: &varta_catalog::CollectionDef,
    collection: &str,
    alias: Option<&str>,
    outer_aliases: &BTreeSet<String>,
) -> Result<()> {
    match val {
        ValueExpr::Literal(_) | ValueExpr::Param(_) => Ok(()),
        ValueExpr::Field(field) => {
            validate_strict_schema_field(field, coll_def, collection, alias, outer_aliases)
        }
        ValueExpr::Array(items) | ValueExpr::Call { args: items, .. } => {
            for it in items {
                validate_strict_value_expr(it, coll_def, collection, alias, outer_aliases)?;
            }
            Ok(())
        }
        ValueExpr::Object(map) => {
            for v in map.values() {
                validate_strict_value_expr(v, coll_def, collection, alias, outer_aliases)?;
            }
            Ok(())
        }
        ValueExpr::UnaryNeg(inner) | ValueExpr::Cast { expr: inner, .. } => {
            validate_strict_value_expr(inner, coll_def, collection, alias, outer_aliases)
        }
        ValueExpr::Binary { lhs, rhs, .. } => {
            validate_strict_value_expr(lhs, coll_def, collection, alias, outer_aliases)?;
            validate_strict_value_expr(rhs, coll_def, collection, alias, outer_aliases)
        }
        ValueExpr::If {
            cond,
            then_expr,
            else_expr,
        } => {
            validate_strict_expr(cond, coll_def, collection, alias, outer_aliases)?;
            validate_strict_value_expr(then_expr, coll_def, collection, alias, outer_aliases)?;
            validate_strict_value_expr(else_expr, coll_def, collection, alias, outer_aliases)
        }
        ValueExpr::ScalarSubquery(_) => Ok(()),
    }
}

fn validate_strict_expr(
    expr: &Expr,
    coll_def: &varta_catalog::CollectionDef,
    collection: &str,
    alias: Option<&str>,
    outer_aliases: &BTreeSet<String>,
) -> Result<()> {
    match expr {
        Expr::BoolLiteral(_) => Ok(()),
        Expr::Or(parts) | Expr::And(parts) => {
            for p in parts {
                validate_strict_expr(p, coll_def, collection, alias, outer_aliases)?;
            }
            Ok(())
        }
        Expr::Not(inner) => validate_strict_expr(inner, coll_def, collection, alias, outer_aliases),
        Expr::Compare { field, .. } | Expr::IsNull(field) | Expr::IsMissing(field) => {
            validate_strict_schema_field(field, coll_def, collection, alias, outer_aliases)
        }
        Expr::CompareExpr { lhs, rhs, .. } | Expr::IsDistinctFrom { lhs, rhs, .. } => {
            validate_strict_value_expr(lhs, coll_def, collection, alias, outer_aliases)?;
            validate_strict_value_expr(rhs, coll_def, collection, alias, outer_aliases)
        }
        Expr::Like {
            expr,
            pattern,
            escape,
            ..
        } => {
            validate_strict_value_expr(expr, coll_def, collection, alias, outer_aliases)?;
            validate_strict_value_expr(pattern, coll_def, collection, alias, outer_aliases)?;
            if let Some(esc) = escape {
                validate_strict_value_expr(esc, coll_def, collection, alias, outer_aliases)?;
            }
            Ok(())
        }
        Expr::ExistsSubquery { .. } => Ok(()),
        Expr::InSubquery { expr, .. } => {
            validate_strict_value_expr(expr, coll_def, collection, alias, outer_aliases)
        }
    }
}

fn strip_self_bound_val(val: &mut BoundValueExpr, collection: &str, alias: Option<&str>) {
    match val {
        BoundValueExpr::Literal(_) | BoundValueExpr::ScalarSubquery(_) => {}
        BoundValueExpr::Field(f) => {
            let stripped = strip_self_prefix(f, collection, alias).to_string();
            *f = stripped;
        }
        BoundValueExpr::Array(items) | BoundValueExpr::Call { args: items, .. } => {
            for it in items {
                strip_self_bound_val(it, collection, alias);
            }
        }
        BoundValueExpr::Object(map) => {
            for v in map.values_mut() {
                strip_self_bound_val(v, collection, alias);
            }
        }
        BoundValueExpr::UnaryNeg(inner) | BoundValueExpr::Cast { expr: inner, .. } => {
            strip_self_bound_val(inner, collection, alias);
        }
        BoundValueExpr::Binary { lhs, rhs, .. } => {
            strip_self_bound_val(lhs, collection, alias);
            strip_self_bound_val(rhs, collection, alias);
        }
        BoundValueExpr::If {
            cond,
            then_expr,
            else_expr,
        } => {
            strip_self_bound_expr(cond, collection, alias);
            strip_self_bound_val(then_expr, collection, alias);
            strip_self_bound_val(else_expr, collection, alias);
        }
    }
}

fn strip_self_bound_expr(expr: &mut BoundExpr, collection: &str, alias: Option<&str>) {
    match expr {
        BoundExpr::BoolLiteral(_) | BoundExpr::ExistsSubquery { .. } => {}
        BoundExpr::Or(parts) | BoundExpr::And(parts) => {
            for p in parts {
                strip_self_bound_expr(p, collection, alias);
            }
        }
        BoundExpr::Not(inner) => strip_self_bound_expr(inner, collection, alias),
        BoundExpr::Compare { field, .. } => {
            *field = strip_self_prefix(field, collection, alias).to_string();
        }
        BoundExpr::CompareExpr { lhs, rhs, .. } | BoundExpr::IsDistinctFrom { lhs, rhs, .. } => {
            strip_self_bound_val(lhs, collection, alias);
            strip_self_bound_val(rhs, collection, alias);
        }
        BoundExpr::IsNull(field) | BoundExpr::IsMissing(field) => {
            *field = strip_self_prefix(field, collection, alias).to_string();
        }
        BoundExpr::Like {
            expr,
            pattern,
            escape,
            ..
        } => {
            strip_self_bound_val(expr, collection, alias);
            strip_self_bound_val(pattern, collection, alias);
            if let Some(esc) = escape {
                strip_self_bound_val(esc, collection, alias);
            }
        }
        BoundExpr::InSubquery { expr, .. } => strip_self_bound_val(expr, collection, alias),
    }
}

fn plan_ir_query(
    q: &IrQuery,
    catalog: &Catalog,
    params: &Params,
    limits: &Limits,
    auth: &dyn QueryAuthorizer,
) -> Result<PhysicalPlan> {
    let cte_names = BTreeSet::new();
    let outer_aliases = BTreeSet::new();
    plan_ir_query_with_ctes(q, catalog, params, limits, auth, &cte_names, &outer_aliases)
}

fn plan_ir_query_with_ctes(
    q: &IrQuery,
    catalog: &Catalog,
    params: &Params,
    limits: &Limits,
    auth: &dyn QueryAuthorizer,
    outer_ctes: &BTreeSet<String>,
    outer_aliases: &BTreeSet<String>,
) -> Result<PhysicalPlan> {
    let mut visible_ctes = outer_ctes.clone();
    let mut planned_ctes = Vec::with_capacity(q.ctes.len());
    for (cte_name, cte_q) in &q.ctes {
        Catalog::validate_identifier(cte_name, limits)?;
        let cte_plan = plan_ir_query_with_ctes(
            cte_q,
            catalog,
            params,
            limits,
            auth,
            &visible_ctes,
            outer_aliases,
        )?;
        visible_ctes.insert(cte_name.clone());
        planned_ctes.push((cte_name.clone(), cte_plan));
    }

    let is_cte_scan = visible_ctes.contains(&q.collection);
    let is_info_schema = !is_cte_scan
        && is_virtual_catalog_name(&q.collection)
        && catalog.get_collection(&q.collection).is_err();
    let is_derived = q.derived_from.is_some();
    let coll_def_opt = if is_cte_scan || is_info_schema || is_derived {
        None
    } else {
        Some(catalog.get_collection(&q.collection)?)
    };
    let mut stage_idx = 0usize;

    let mut plan = if let Some(ref derived_q) = q.derived_from {
        let inner_plan = plan_ir_query_with_ctes(
            derived_q,
            catalog,
            params,
            limits,
            auth,
            &visible_ctes,
            outer_aliases,
        )?;
        PhysicalPlan::DerivedScan {
            inner: Box::new(inner_plan),
            alias: q.alias.clone(),
        }
    } else if is_cte_scan {
        PhysicalPlan::CteScan {
            name: q.collection.clone(),
            alias: q.alias.clone(),
            mode: q.mode,
        }
    } else if is_info_schema {
        PhysicalPlan::InfoSchemaScan {
            view: q.collection.clone(),
            alias: q.alias.clone(),
        }
    } else {
        let coll_def = coll_def_opt.ok_or_else(|| {
            VartaError::internal("missing collection definition for non-CTE scan")
        })?;
        let initial_filter = match q.stages.first() {
            Some(IrStage::Filter(expr)) => {
                validate_strict_expr(
                    expr,
                    coll_def,
                    &q.collection,
                    q.alias.as_deref(),
                    outer_aliases,
                )?;
                stage_idx = 1;
                let mut bound = bind_expr(expr, params, limits)?;
                strip_self_bound_expr(&mut bound, &q.collection, q.alias.as_deref());
                Some(bound)
            }
            _ => None,
        };

        if let Some(ref filter) = initial_filter {
            if let Some(id) = extract_primary_key_eq(filter, limits) {
                PhysicalPlan::PrimaryKeyLookup {
                    collection: q.collection.clone(),
                    id,
                }
            } else if !bound_expr_may_error(filter) {
                if let Some((index_name, fields, keys)) =
                    extract_composite_index_eq(filter, coll_def)
                {
                    PhysicalPlan::CompositeIndexLookup {
                        collection: q.collection.clone(),
                        index_name,
                        fields,
                        keys,
                        residual_filter: initial_filter,
                        select: None,
                        sort: None,
                        limit: None,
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
        }
    };

    // Push down ordered `.sort(field asc[, _id asc]).take(N)` (VartaQL: `[Sort, Limit]`) and
    // SQL `SELECT <cols> ... WHERE field > x ORDER BY field ASC LIMIT N` (`[Sort, Project, Limit]`)
    // directly into `IndexRangeScan` when `residual_filter` is satisfied by the lower-bounded range.
    let mut skip_limit_at: Option<usize> = None;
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
            if let (Some(IrStage::Sort(keys)), Some(IrStage::Limit(spec))) =
                (q.stages.get(stage_idx), q.stages.get(stage_idx + 1))
            {
                if is_matching_index_asc_sort(keys, field) {
                    let bound_n = bind_limit_spec(spec, params)?;
                    *residual_filter = None;
                    *limit = Some(bound_n);
                    stage_idx += 2;
                }
            } else if let (
                Some(IrStage::Sort(keys)),
                Some(IrStage::Project(_)),
                Some(IrStage::Limit(spec)),
            ) = (
                q.stages.get(stage_idx),
                q.stages.get(stage_idx + 1),
                q.stages.get(stage_idx + 2),
            ) {
                if is_matching_index_asc_sort(keys, field) {
                    let bound_n = bind_limit_spec(spec, params)?;
                    *residual_filter = None;
                    *limit = Some(bound_n);
                    skip_limit_at = Some(stage_idx + 2);
                    stage_idx += 1;
                }
            }
        }
    }

    let mut pending_stages: Vec<PhysicalStage> = Vec::new();
    let mut has_joined = false;
    let mut has_projected_or_grouped = false;
    while stage_idx < q.stages.len() {
        if skip_limit_at == Some(stage_idx) {
            stage_idx += 1;
            continue;
        }
        match &q.stages[stage_idx] {
            IrStage::Filter(expr) => {
                if !has_joined && !has_projected_or_grouped {
                    if let Some(coll_def) = coll_def_opt {
                        validate_strict_expr(
                            expr,
                            coll_def,
                            &q.collection,
                            q.alias.as_deref(),
                            outer_aliases,
                        )?;
                    }
                }
                let mut bound = bind_expr(expr, params, limits)?;
                if !has_joined && !has_projected_or_grouped {
                    strip_self_bound_expr(&mut bound, &q.collection, q.alias.as_deref());
                }
                pending_stages.push(PhysicalStage::Filter(bound));
            }
            IrStage::Project(items) => {
                let mut proj = Vec::with_capacity(items.len());
                for item in items {
                    Catalog::validate_identifier(&item.output_name, limits)?;
                    if let Some(ref expr) = item.expr {
                        if !has_joined && !has_projected_or_grouped {
                            if let Some(coll_def) = coll_def_opt {
                                validate_strict_value_expr(
                                    expr,
                                    coll_def,
                                    &q.collection,
                                    q.alias.as_deref(),
                                    outer_aliases,
                                )?;
                            }
                        }
                        let mut bound = bind_value_expr_to_bound(expr, params, limits)?;
                        if !has_joined && !has_projected_or_grouped {
                            strip_self_bound_val(&mut bound, &q.collection, q.alias.as_deref());
                        }
                        proj.push(BoundProjection {
                            output_name: item.output_name.clone(),
                            path: String::new(),
                            expr: Some(bound),
                        });
                    } else {
                        validate_path_segments(&item.path, limits)?;
                        if !has_joined && !has_projected_or_grouped {
                            if let Some(coll_def) = coll_def_opt {
                                validate_strict_schema_field(
                                    &item.path,
                                    coll_def,
                                    &q.collection,
                                    q.alias.as_deref(),
                                    outer_aliases,
                                )?;
                            }
                        }
                        let path = if !has_joined && !has_projected_or_grouped {
                            strip_self_prefix(&item.path, &q.collection, q.alias.as_deref())
                                .to_string()
                        } else {
                            item.path.clone()
                        };
                        proj.push(BoundProjection {
                            output_name: item.output_name.clone(),
                            path,
                            expr: None,
                        });
                    }
                }
                has_projected_or_grouped = true;
                pending_stages.push(PhysicalStage::Project(proj));
            }
            IrStage::Distinct => {
                pending_stages.push(PhysicalStage::Distinct);
            }
            IrStage::Sort(keys) => {
                let mut norm_keys = keys.clone();
                for k in &mut norm_keys {
                    for seg in k.field.split('.') {
                        Catalog::validate_identifier(seg, limits)?;
                    }
                    if !has_joined && !has_projected_or_grouped {
                        if let Some(coll_def) = coll_def_opt {
                            validate_strict_schema_field(
                                &k.field,
                                coll_def,
                                &q.collection,
                                q.alias.as_deref(),
                                outer_aliases,
                            )?;
                        }
                        k.field = strip_self_prefix(&k.field, &q.collection, q.alias.as_deref())
                            .to_string();
                    }
                }
                pending_stages.push(PhysicalStage::Sort(norm_keys));
            }
            IrStage::AsOf(_) => {}
            IrStage::Offset(spec) => {
                let bound_n = bind_limit_spec(spec, params)?;
                pending_stages.push(PhysicalStage::Offset(bound_n));
            }
            IrStage::Limit(spec) => {
                let bound_n = bind_limit_spec(spec, params)?;
                pending_stages.push(PhysicalStage::Limit(bound_n));
            }
            IrStage::SetOp { op, all, right } => {
                if !pending_stages.is_empty() {
                    plan = PhysicalPlan::Pipeline {
                        input: Box::new(plan),
                        stages: std::mem::take(&mut pending_stages),
                        mode: q.mode,
                    };
                }
                let right_plan = plan_ir_query_with_ctes(
                    right,
                    catalog,
                    params,
                    limits,
                    auth,
                    &visible_ctes,
                    outer_aliases,
                )?;
                plan = PhysicalPlan::SetOp {
                    left: Box::new(plan),
                    op: *op,
                    all: *all,
                    right: Box::new(right_plan),
                };
                has_projected_or_grouped = true;
            }
            IrStage::Join(join_spec) => {
                if !pending_stages.is_empty() {
                    plan = PhysicalPlan::Pipeline {
                        input: Box::new(plan),
                        stages: std::mem::take(&mut pending_stages),
                        mode: q.mode,
                    };
                }
                has_joined = true;
                auth.authorize(QueryAction::Read, &join_spec.right_collection)?;
                let is_right_virtual = is_virtual_catalog_name(&join_spec.right_collection)
                    && catalog.get_collection(&join_spec.right_collection).is_err();
                let mut right_schema_fields = Vec::new();
                if !is_right_virtual {
                    let right_def = catalog.get_collection(&join_spec.right_collection)?;
                    if let Some(ref schema) = right_def.schema {
                        right_schema_fields.extend(schema.fields.keys().cloned());
                    }
                }
                if join_spec.join_type != JoinType::Cross {
                    for seg in join_spec.left_field.split('.') {
                        Catalog::validate_identifier(seg, limits)?;
                    }
                    for seg in join_spec.right_field.split('.') {
                        Catalog::validate_identifier(seg, limits)?;
                    }
                }
                let left_alias = q.alias.clone().unwrap_or_else(|| q.collection.clone());
                let right_alias = join_spec
                    .right_alias
                    .clone()
                    .unwrap_or_else(|| join_spec.right_collection.clone());
                let right_plan = if is_right_virtual {
                    PhysicalPlan::InfoSchemaScan {
                        view: join_spec.right_collection.clone(),
                        alias: join_spec.right_alias.clone(),
                    }
                } else {
                    PhysicalPlan::CollectionScan {
                        collection: join_spec.right_collection.clone(),
                        filter: None,
                        select: None,
                        sort: None,
                        limit: None,
                    }
                };
                let bound_extra_on = join_spec
                    .extra_on
                    .as_ref()
                    .map(|e| bind_expr(e, params, limits))
                    .transpose()?;
                plan = PhysicalPlan::HashJoin {
                    left: Box::new(plan),
                    right: Box::new(right_plan),
                    left_alias,
                    right_alias,
                    left_field: join_spec.left_field.clone(),
                    right_field: join_spec.right_field.clone(),
                    join_type: join_spec.join_type,
                    extra_on: bound_extra_on,
                    mode: q.mode,
                    right_schema_fields,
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
                        mode: q.mode,
                    };
                }
                for f in group_by {
                    for seg in f.split('.') {
                        Catalog::validate_identifier(seg, limits)?;
                    }
                    if !has_joined && !has_projected_or_grouped {
                        if let Some(coll_def) = coll_def_opt {
                            validate_strict_schema_field(
                                f,
                                coll_def,
                                &q.collection,
                                q.alias.as_deref(),
                                outer_aliases,
                            )?;
                        }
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
                            if !has_joined && !has_projected_or_grouped {
                                if let Some(coll_def) = coll_def_opt {
                                    validate_strict_schema_field(
                                        target,
                                        coll_def,
                                        &q.collection,
                                        q.alias.as_deref(),
                                        outer_aliases,
                                    )?;
                                }
                            }
                        }
                    }
                    specs.clone()
                } else {
                    Vec::new()
                };
                has_projected_or_grouped = true;
                plan = PhysicalPlan::GroupAggregate {
                    input: Box::new(plan),
                    group_by: group_by.clone(),
                    agg,
                    mode: q.mode,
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
                        mode: q.mode,
                    };
                }
                for a in specs {
                    Catalog::validate_identifier(&a.alias, limits)?;
                    if let Some(ref target) = a.field {
                        for seg in target.split('.') {
                            Catalog::validate_identifier(seg, limits)?;
                        }
                        if !has_joined && !has_projected_or_grouped {
                            if let Some(coll_def) = coll_def_opt {
                                validate_strict_schema_field(
                                    target,
                                    coll_def,
                                    &q.collection,
                                    q.alias.as_deref(),
                                    outer_aliases,
                                )?;
                            }
                        }
                    }
                }
                has_projected_or_grouped = true;
                plan = PhysicalPlan::GroupAggregate {
                    input: Box::new(plan),
                    group_by: Vec::new(),
                    agg: specs.clone(),
                    mode: q.mode,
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
                        mode: q.mode,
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
            mode: q.mode,
        };
    }

    if !q.subqueries.is_empty() {
        let mut sub_outer_aliases = outer_aliases.clone();
        sub_outer_aliases.insert(q.collection.clone());
        if let Some(ref al) = q.alias {
            sub_outer_aliases.insert(al.clone());
        }
        let mut planned_subs = Vec::with_capacity(q.subqueries.len());
        for sub_q in &q.subqueries {
            let sub_plan = plan_ir_query_with_ctes(
                sub_q,
                catalog,
                params,
                limits,
                auth,
                &visible_ctes,
                &sub_outer_aliases,
            )?;
            planned_subs.push((
                sub_plan,
                q.alias.clone().or_else(|| Some(q.collection.clone())),
            ));
        }
        plan = PhysicalPlan::WithSubqueries {
            subqueries: planned_subs,
            inner: Box::new(plan),
        };
    }

    if !planned_ctes.is_empty() {
        plan = PhysicalPlan::WithCtes {
            ctes: planned_ctes,
            body: Box::new(plan),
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

fn bound_expr_may_error(expr: &BoundExpr) -> bool {
    match expr {
        BoundExpr::BoolLiteral(_) | BoundExpr::IsNull(_) | BoundExpr::IsMissing(_) => false,
        BoundExpr::Compare { .. } => false,
        BoundExpr::CompareExpr { .. }
        | BoundExpr::Like { .. }
        | BoundExpr::IsDistinctFrom { .. } => true,
        BoundExpr::Not(inner) => bound_expr_may_error(inner),
        BoundExpr::Or(parts) | BoundExpr::And(parts) => parts.iter().any(bound_expr_may_error),
        BoundExpr::ExistsSubquery { .. } | BoundExpr::InSubquery { .. } => true,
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

fn has_ready_single_index(coll_def: &varta_catalog::CollectionDef, field: &str) -> bool {
    coll_def
        .indexes
        .values()
        .any(|idx| idx.online_ready && idx.fields.len() == 1 && idx.fields[0] == field)
}

fn extract_composite_index_eq(
    expr: &BoundExpr,
    coll_def: &varta_catalog::CollectionDef,
) -> Option<(String, Vec<String>, Vec<IndexKey>)> {
    let BoundExpr::And(parts) = expr else {
        return None;
    };
    let mut eq_map = BTreeMap::<String, IndexKey>::new();
    for p in parts {
        if let BoundExpr::Compare {
            field,
            op: Comparator::Eq,
            value,
        } = p
        {
            if !matches!(value, Value::Null) {
                if let Ok(k) = value.to_index_key() {
                    eq_map.insert(field.clone(), k);
                }
            }
        }
    }
    if parts.len() != eq_map.len() {
        return None;
    }
    for (idx_name, idx) in &coll_def.indexes {
        if idx.online_ready && idx.fields.len() > 1 {
            let mut keys = Vec::with_capacity(idx.fields.len());
            let mut all_present = true;
            for f in &idx.fields {
                if let Some(k) = eq_map.get(f) {
                    keys.push(k.clone());
                } else {
                    all_present = false;
                    break;
                }
            }
            if all_present {
                return Some((idx_name.clone(), idx.fields.clone(), keys));
            }
        }
    }
    None
}

fn extract_index_range(
    expr: &BoundExpr,
    coll_def: &varta_catalog::CollectionDef,
) -> Option<(String, Bound<IndexKey>, Bound<IndexKey>)> {
    match expr {
        BoundExpr::Compare { field, op, value } => {
            if !has_ready_single_index(coll_def, field) || matches!(value, Value::Null) {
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
        BoundExpr::And(parts) => parts.first().and_then(|p| extract_index_range(p, coll_def)),
        _ => None,
    }
}

fn bind_limit_spec(spec: &LimitSpec, params: &Params) -> Result<usize> {
    match spec {
        LimitSpec::Literal(n) => Ok(*n),
        LimitSpec::Param(name) => {
            let val = params.get(name).ok_or_else(|| {
                VartaError::invalid_query(format!(
                    "missing required parameter '${name}' for .take()"
                ))
            })?;
            let Value::Int(n) = val else {
                return Err(VartaError::type_error(format!(
                    ".take(${name}) requires Int parameter, got {:?}",
                    val.field_type()
                )));
            };
            if *n < 0 {
                return Err(VartaError::invalid_query(format!(
                    ".take(${name}) must be non-negative, got {n}"
                )));
            }
            usize::try_from(*n).map_err(|_| {
                VartaError::resource_limit(format!(".take(${name}) exceeds platform usize"))
            })
        }
    }
}

fn validate_path_segments(path: &str, limits: &Limits) -> Result<()> {
    for seg in path.split('.') {
        Catalog::validate_identifier(seg, limits)?;
    }
    Ok(())
}

pub fn bind_expr(expr: &Expr, params: &Params, limits: &Limits) -> Result<BoundExpr> {
    match expr {
        Expr::BoolLiteral(b) => Ok(BoundExpr::BoolLiteral(*b)),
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
            validate_path_segments(field, limits)?;
            Ok(BoundExpr::IsNull(field.clone()))
        }
        Expr::IsMissing(field) => {
            validate_path_segments(field, limits)?;
            Ok(BoundExpr::IsMissing(field.clone()))
        }
        Expr::Compare { field, op, value } => {
            validate_path_segments(field, limits)?;
            let bound_val = bind_value_expr(value, params, limits)?;
            Ok(BoundExpr::Compare {
                field: field.clone(),
                op: *op,
                value: bound_val,
            })
        }
        Expr::CompareExpr { lhs, op, rhs } => Ok(BoundExpr::CompareExpr {
            lhs: bind_value_expr_to_bound(lhs, params, limits)?,
            op: *op,
            rhs: bind_value_expr_to_bound(rhs, params, limits)?,
        }),
        Expr::Like {
            expr,
            pattern,
            escape,
            case_insensitive,
            negated,
        } => Ok(BoundExpr::Like {
            expr: bind_value_expr_to_bound(expr, params, limits)?,
            pattern: bind_value_expr_to_bound(pattern, params, limits)?,
            escape: escape
                .as_ref()
                .map(|e| bind_value_expr_to_bound(e, params, limits))
                .transpose()?,
            case_insensitive: *case_insensitive,
            negated: *negated,
        }),
        Expr::IsDistinctFrom { lhs, rhs, negated } => Ok(BoundExpr::IsDistinctFrom {
            lhs: bind_value_expr_to_bound(lhs, params, limits)?,
            rhs: bind_value_expr_to_bound(rhs, params, limits)?,
            negated: *negated,
        }),
        Expr::ExistsSubquery {
            subquery_idx,
            negated,
        } => Ok(BoundExpr::ExistsSubquery {
            subquery_idx: *subquery_idx,
            negated: *negated,
        }),
        Expr::InSubquery {
            expr,
            subquery_idx,
            negated,
        } => Ok(BoundExpr::InSubquery {
            expr: bind_value_expr_to_bound(expr, params, limits)?,
            subquery_idx: *subquery_idx,
            negated: *negated,
        }),
    }
}

fn bind_value_expr_to_bound(
    expr: &ValueExpr,
    params: &Params,
    limits: &Limits,
) -> Result<BoundValueExpr> {
    match expr {
        ValueExpr::Literal(v) => Ok(BoundValueExpr::Literal(v.clone())),
        ValueExpr::Param(name) => params
            .get(name)
            .cloned()
            .map(BoundValueExpr::Literal)
            .ok_or_else(|| {
                VartaError::invalid_query(format!("missing required query parameter '${name}'"))
            }),
        ValueExpr::Field(path) => {
            validate_path_segments(path, limits)?;
            Ok(BoundValueExpr::Field(path.clone()))
        }
        ValueExpr::Array(items) => Ok(BoundValueExpr::Array(
            items
                .iter()
                .map(|i| bind_value_expr_to_bound(i, params, limits))
                .collect::<Result<Vec<_>>>()?,
        )),
        ValueExpr::Object(map) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                out.insert(k.clone(), bind_value_expr_to_bound(v, params, limits)?);
            }
            Ok(BoundValueExpr::Object(out))
        }
        ValueExpr::UnaryNeg(inner) => Ok(BoundValueExpr::UnaryNeg(Box::new(
            bind_value_expr_to_bound(inner, params, limits)?,
        ))),
        ValueExpr::Binary { op, lhs, rhs } => Ok(BoundValueExpr::Binary {
            op: *op,
            lhs: Box::new(bind_value_expr_to_bound(lhs, params, limits)?),
            rhs: Box::new(bind_value_expr_to_bound(rhs, params, limits)?),
        }),
        ValueExpr::Cast { expr, target } => Ok(BoundValueExpr::Cast {
            expr: Box::new(bind_value_expr_to_bound(expr, params, limits)?),
            target: *target,
        }),
        ValueExpr::If {
            cond,
            then_expr,
            else_expr,
        } => Ok(BoundValueExpr::If {
            cond: Box::new(bind_expr(cond, params, limits)?),
            then_expr: Box::new(bind_value_expr_to_bound(then_expr, params, limits)?),
            else_expr: Box::new(bind_value_expr_to_bound(else_expr, params, limits)?),
        }),
        ValueExpr::Call { func, args } => Ok(BoundValueExpr::Call {
            func: *func,
            args: args
                .iter()
                .map(|a| bind_value_expr_to_bound(a, params, limits))
                .collect::<Result<Vec<_>>>()?,
        }),
        ValueExpr::ScalarSubquery(id) => Ok(BoundValueExpr::ScalarSubquery(*id)),
    }
}

fn bind_object(
    obj: &BTreeMap<String, ValueExpr>,
    params: &Params,
    limits: &Limits,
) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        out.insert(k.clone(), bind_value_expr(v, params, limits)?);
    }
    Ok(out)
}

fn bind_insert_object(
    obj: &BTreeMap<String, ValueExpr>,
    schema: Option<&CollectionSchema>,
    params: &Params,
    limits: &Limits,
    pg_quoted_literal_coercion: bool,
) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let val = bind_value_expr(v, params, limits)?;
        let fdef = schema.and_then(|s| s.fields.get(k));
        let final_val = match (fdef, &val, v) {
            (Some(fd), Value::String(s), ValueExpr::Literal(Value::String(_))) if fd.is_jsonb => {
                if pg_quoted_literal_coercion {
                    from_jsonb_str(s, limits)?
                } else {
                    return Err(VartaError::type_error(
                        "JSONB column requires explicit CAST(... AS JSONB) or typed parameter in Native SQL",
                    ));
                }
            }
            (Some(fd), Value::String(s), ValueExpr::Literal(Value::String(_)))
                if pg_quoted_literal_coercion =>
            {
                coerce_pg_quoted_literal(s, fd.field_type)?
            }
            _ => val,
        };
        out.insert(k.clone(), final_val);
    }
    Ok(out)
}

fn bind_update_value_expr(
    expr: &ValueExpr,
    target_col: &str,
    schema: Option<&CollectionSchema>,
    params: &Params,
    limits: &Limits,
    pg_quoted_literal_coercion: bool,
) -> Result<BoundValueExpr> {
    let Some(schema) = schema else {
        return bind_value_expr_to_bound(expr, params, limits);
    };
    match expr {
        ValueExpr::Literal(Value::String(s)) => {
            if let Some(fdef) = schema.fields.get(target_col) {
                if fdef.is_jsonb {
                    return if pg_quoted_literal_coercion {
                        Ok(BoundValueExpr::Literal(from_jsonb_str(s, limits)?))
                    } else {
                        Err(VartaError::type_error(
                            "JSONB column requires explicit CAST(... AS JSONB) or typed parameter in Native SQL",
                        ))
                    };
                }
                if pg_quoted_literal_coercion {
                    return Ok(BoundValueExpr::Literal(coerce_pg_quoted_literal(
                        s,
                        fdef.field_type,
                    )?));
                }
            }
            Ok(BoundValueExpr::Literal(Value::String(s.clone())))
        }
        ValueExpr::Binary { op, lhs, rhs }
            if pg_quoted_literal_coercion
                && matches!(
                    op,
                    BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem
                ) =>
        {
            // Only coerce a quoted scalar literal when paired with an explicitly typed column.
            // Never coerce `'4' + '5'` (ambiguous string vs numeric literal).
            let bound_lhs = match (lhs.as_ref(), rhs.as_ref()) {
                (ValueExpr::Literal(Value::String(s)), ValueExpr::Field(rf)) => {
                    let f_ty = schema.fields.get(rf.as_str()).map(|f| f.field_type);
                    match f_ty {
                        Some(ty @ (FieldType::Int | FieldType::Float | FieldType::Decimal)) => {
                            BoundValueExpr::Literal(coerce_pg_quoted_literal(s, ty)?)
                        }
                        _ => bind_value_expr_to_bound(lhs, params, limits)?,
                    }
                }
                _ => bind_value_expr_to_bound(lhs, params, limits)?,
            };
            let bound_rhs = match (lhs.as_ref(), rhs.as_ref()) {
                (ValueExpr::Field(lf), ValueExpr::Literal(Value::String(s))) => {
                    let f_ty = schema.fields.get(lf.as_str()).map(|f| f.field_type);
                    match f_ty {
                        Some(ty @ (FieldType::Int | FieldType::Float | FieldType::Decimal)) => {
                            BoundValueExpr::Literal(coerce_pg_quoted_literal(s, ty)?)
                        }
                        _ => bind_value_expr_to_bound(rhs, params, limits)?,
                    }
                }
                _ => bind_value_expr_to_bound(rhs, params, limits)?,
            };
            Ok(BoundValueExpr::Binary {
                op: *op,
                lhs: Box::new(bound_lhs),
                rhs: Box::new(bound_rhs),
            })
        }
        _ => bind_value_expr_to_bound(expr, params, limits),
    }
}

/// Strictly coerces a PostgreSQL-dialect quoted scalar literal into `target` (`Track A`).
///
/// Rejects malformed values, overflows, NaN/Inf, ambiguous tokens, and invalid calendar dates.
fn coerce_pg_quoted_literal(raw: &str, target: FieldType) -> Result<Value> {
    let trimmed = raw.trim_ascii();
    match target {
        FieldType::String => Ok(Value::String(raw.to_string())),
        FieldType::Int => {
            if trimmed.is_empty() {
                return Err(VartaError::type_error(
                    "invalid input syntax for type bigint: \"\"",
                ));
            }
            match trimmed.parse::<i64>() {
                Ok(n) => Ok(Value::Int(n)),
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("too large") || msg.contains("too small") {
                        Err(VartaError::numeric_overflow(format!(
                            "value \"{raw}\" is out of range for type bigint"
                        )))
                    } else {
                        Err(VartaError::type_error(format!(
                            "invalid input syntax for type bigint: \"{raw}\""
                        )))
                    }
                }
            }
        }
        FieldType::Float => {
            if trimmed.is_empty() {
                return Err(VartaError::type_error(
                    "invalid input syntax for type double precision: \"\"",
                ));
            }
            let f = trimmed.parse::<f64>().map_err(|_| {
                VartaError::type_error(format!(
                    "invalid input syntax for type double precision: \"{raw}\""
                ))
            })?;
            let ff = FiniteF64::new(f)?;
            Ok(Value::Float(ff))
        }
        FieldType::Decimal => Ok(Value::Decimal(Decimal::parse(trimmed)?)),
        FieldType::Bool => match trimmed.to_ascii_lowercase().as_str() {
            "true" | "t" | "yes" | "y" | "on" | "1" => Ok(Value::Bool(true)),
            "false" | "f" | "no" | "n" | "off" | "0" => Ok(Value::Bool(false)),
            _ => Err(VartaError::type_error(format!(
                "invalid input syntax for type boolean: \"{raw}\""
            ))),
        },
        FieldType::Timestamp => {
            let ts = Timestamp::parse_pg_timestamp(trimmed)?;
            Ok(Value::Timestamp(ts))
        }
        FieldType::Bytes
        | FieldType::Array
        | FieldType::Object
        | FieldType::JsonNull
        | FieldType::Null => Ok(Value::String(raw.to_string())),
    }
}

fn bind_value_expr(expr: &ValueExpr, params: &Params, limits: &Limits) -> Result<Value> {
    match expr {
        ValueExpr::Literal(v) => Ok(v.clone()),
        ValueExpr::Param(name) => params.get(name).cloned().ok_or_else(|| {
            VartaError::invalid_query(format!("missing required query parameter '${name}'"))
        }),
        ValueExpr::Array(items) => Ok(Value::Array(
            items
                .iter()
                .map(|i| bind_value_expr(i, params, limits))
                .collect::<Result<Vec<_>>>()?,
        )),
        ValueExpr::Object(map) => Ok(Value::Object(bind_object(map, params, limits)?)),
        ValueExpr::UnaryNeg(inner) => match bind_value_expr(inner, params, limits)? {
            Value::Null => Ok(Value::Null),
            Value::Int(i) => i
                .checked_neg()
                .map(Value::Int)
                .ok_or_else(|| VartaError::numeric_overflow("integer negation overflow")),
            Value::Float(f) => FiniteF64::new(-f.get())
                .map(Value::Float)
                .map_err(|_| VartaError::numeric_overflow("float negation overflow")),
            Value::Decimal(d) => {
                let neg_m = d
                    .mantissa()
                    .checked_neg()
                    .ok_or_else(|| VartaError::numeric_overflow("decimal negation overflow"))?;
                Ok(Value::Decimal(Decimal::new(neg_m, d.scale())?))
            }
            other => Err(VartaError::type_error(format!(
                "unary '-' not supported for {:?}",
                other.field_type()
            ))),
        },
        ValueExpr::Cast {
            expr,
            target: target @ (CastType::Jsonb | CastType::Uuid | CastType::Timestamp),
        } => {
            let inner = bind_value_expr(expr, params, limits)?;
            if matches!(inner, Value::Null) {
                Ok(Value::Null)
            } else {
                crate::eval::eval_cast_with_limits(inner, *target, limits)
            }
        }
        ValueExpr::Call {
            func: ScalarFunc::GenRandomUuid,
            args,
        } => {
            if !args.is_empty() {
                return Err(VartaError::invalid_query(
                    "gen_random_uuid() expects 0 arguments",
                ));
            }
            Ok(Value::String(generate_uuid_v4()))
        }
        ValueExpr::Call {
            func: ScalarFunc::JsonbSet,
            args,
        } => {
            if args.len() != 3 && args.len() != 4 {
                return Err(VartaError::invalid_query(
                    "jsonb_set() expects 3 or 4 arguments",
                ));
            }
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(bind_value_expr(a, params, limits)?);
            }
            if vals.iter().any(|v| matches!(v, Value::Null)) {
                return Ok(Value::Null);
            }
            let create_if_missing = match vals.get(3) {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(other) => {
                    return Err(VartaError::type_error(format!(
                        "jsonb_set() create_if_missing argument must be boolean, got {:?}",
                        other.field_type()
                    )));
                }
            };
            crate::eval::eval_jsonb_set_with_limits(
                vals[0].clone(),
                vals[1].clone(),
                vals[2].clone(),
                create_if_missing,
                limits,
            )
        }
        ValueExpr::Field(_)
        | ValueExpr::Binary { .. }
        | ValueExpr::Cast { .. }
        | ValueExpr::If { .. }
        | ValueExpr::Call { .. }
        | ValueExpr::ScalarSubquery(_) => Err(VartaError::invalid_query(
            "computed expressions are not supported in literal/parameter value position",
        )),
    }
}
