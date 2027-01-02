//! Shared typed intermediate representation (IR), three-valued logic, and semantic scope binder
//! for VartaQL and SQL frontends (`S04`, `ADR-0008`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use varta_catalog::CollectionSchema;
use varta_types::{Result, VartaError};
use varta_vql::{AggSpec, Expr, JoinSpec, PipelineStage, QueryStmt, Statement, ValueExpr};
pub use varta_vql::{EnsureTarget, JoinType, LimitSpec, SetOpKind};

/// Typed relation state in the ordered VartaQL pipeline (`LS07`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationKind {
    Relation,
    OrderedRelation,
    GroupedRelation,
}

/// Language semantic profile governing null/missing and ordering edge cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticMode {
    VartaQl,
    Sql,
}

/// Kleene three-valued predicate truth (`T`, `F`, `U`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruthValue {
    True,
    False,
    Unknown,
}

impl TruthValue {
    /// Returns `true` only when the truth value is `TruthValue::True` (`WHERE` filter rule).
    #[must_use]
    pub const fn is_true(self) -> bool {
        matches!(self, Self::True)
    }

    /// Logical negation: `NOT True = False`, `NOT False = True`, `NOT Unknown = Unknown`.
    #[must_use]
    pub const fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Unknown => Self::Unknown,
        }
    }

    /// Logical conjunction: `False` dominates; `True AND True = True`; otherwise `Unknown`.
    #[must_use]
    pub const fn and(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::False, _) | (_, Self::False) => Self::False,
            (Self::True, Self::True) => Self::True,
            _ => Self::Unknown,
        }
    }

    /// Logical disjunction: `True` dominates; `False OR False = False`; otherwise `Unknown`.
    #[must_use]
    pub const fn or(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::True, _) | (_, Self::True) => Self::True,
            (Self::False, Self::False) => Self::False,
            _ => Self::Unknown,
        }
    }
}

/// Coarse-grained effect classification for a compiled IR statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrEffect {
    Read,
    Write,
    Catalog,
    Transaction,
    Explain,
}

/// Output projection item (`output_name = path` or `output_name = expr`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrProjection {
    pub output_name: String,
    pub path: String,
    pub expr: Option<ValueExpr>,
}

/// Sort key specification (`field [asc | desc] [NULLS FIRST | LAST]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrOrderKey {
    pub field: String,
    pub descending: bool,
    pub nulls_first: Option<bool>,
}

/// Temporal snapshot target (`M14-A`, `ADR-0019`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsOfSpec {
    Seq(u64),
    TimestampNs(u64),
}

/// Ordered logical pipeline stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrStage {
    Filter(Expr),
    Join(JoinSpec),
    GroupBy(Vec<String>),
    Aggregate(Vec<AggSpec>),
    Project(Vec<IrProjection>),
    Distinct,
    Sort(Vec<IrOrderKey>),
    Offset(LimitSpec),
    Limit(LimitSpec),
    AsOf(AsOfSpec),
    SetOp {
        op: SetOpKind,
        all: bool,
        right: Box<IrQuery>,
    },
    Union(Box<IrQuery>),
}

/// Ordered read pipeline in the shared IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrQuery {
    pub collection: String,
    pub alias: Option<String>,
    pub mode: SemanticMode,
    pub ctes: Vec<(String, IrQuery)>,
    pub subqueries: Vec<IrQuery>,
    pub derived_from: Option<Box<IrQuery>>,
    pub stages: Vec<IrStage>,
}

/// Returns `true` if `name` refers to a built-in `information_schema.*` or `pg_catalog.*`
/// (including standard unqualified `pg_*` catalog aliases) virtual metadata relation.
#[must_use]
pub fn is_virtual_catalog_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("information_schema.")
        || lower.starts_with("pg_catalog.")
        || matches!(
            lower.as_str(),
            "dual"
                | "sys.dual"
                | "sysibm.sysdummy1"
                | "user_tables"
                | "all_tables"
                | "sys.all_tables"
                | "user_tab_columns"
                | "all_tab_columns"
                | "sys.all_tab_columns"
                | "syscat.tables"
                | "syscat.columns"
                | "syscat.indexes"
                | "pg_type"
                | "pg_namespace"
                | "pg_class"
                | "pg_attribute"
                | "pg_constraint"
                | "pg_index"
                | "pg_database"
                | "pg_proc"
                | "pg_roles"
                | "pg_description"
        )
}

/// Operation kind for typed native SQL sequence evaluation statements (`SELECT nextval(...)`,
/// Oracle `seq.NEXTVAL`/`CURRVAL`, SQL Server/Db2 `NEXT`/`PREVIOUS VALUE FOR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceExprKind {
    NextVal,
    CurrVal,
}

/// Source row image for SQL Server `OUTPUT` clauses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputSource {
    /// Post-image row (`INSERTED.*` / `INSERTED.col`).
    Inserted,
    /// Pre-image row (`DELETED.*` / `DELETED.col`).
    Deleted,
}

/// A single projected item in a SQL Server `OUTPUT` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputItem {
    /// Which row image to read from.
    pub source: OutputSource,
    /// Column name, or `None` for wildcard `*`.
    pub column: Option<String>,
    /// Optional `AS alias` override for the output column name.
    pub alias: Option<String>,
}

/// Conflict-resolution policy for `INSERT ... ON CONFLICT` (`Wave 7`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnConflictPolicy {
    DoNothing {
        target_columns: Vec<String>,
    },
    DoUpdate {
        target_columns: Vec<String>,
        assignments: Vec<(String, ValueExpr)>,
    },
}

/// Source relation for a SQL `MERGE INTO ... USING ...` statement (`Wave 16`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeSource {
    Table {
        collection: String,
        alias: Option<String>,
    },
    Subquery {
        query: Box<IrQuery>,
        alias: Option<String>,
    },
}

/// Action executed for a `WHEN MATCHED` clause in [`IrMerge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeMatchedAction {
    Update {
        assignments: Vec<(String, ValueExpr)>,
    },
    Delete,
}

/// Action executed for a `WHEN NOT MATCHED` clause in [`IrMerge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeNotMatchedAction {
    Insert {
        columns: Vec<String>,
        values: Vec<ValueExpr>,
    },
}

/// Conditional branch in a SQL `MERGE` statement (`Wave 16`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeWhenClause {
    Matched {
        condition: Option<Expr>,
        action: MergeMatchedAction,
    },
    NotMatched {
        condition: Option<Expr>,
        action: MergeNotMatchedAction,
    },
}

/// Typed IR representation of a SQL `MERGE INTO ... USING ... ON ...` statement (`Wave 16`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrMerge {
    pub target_collection: String,
    pub target_alias: Option<String>,
    pub source: MergeSource,
    pub on_condition: Expr,
    pub when_clauses: Vec<MergeWhenClause>,
}

/// Language-independent compiled IR statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrStatement {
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
    CreateBranch {
        name: String,
        parent: Option<String>,
    },
    DropBranch {
        name: String,
    },
    ListBranches,
    CreateRule {
        name: String,
        assertion_sql: String,
    },
    DropRule {
        name: String,
        if_exists: bool,
    },
    ListRules,
    CreateSequence {
        name: String,
        start: Option<i64>,
        increment: i64,
        min_value: Option<i64>,
        max_value: Option<i64>,
        cycle: bool,
        if_not_exists: bool,
    },
    DropSequence {
        name: String,
        if_exists: bool,
    },
    SequenceExpr {
        name: String,
        kind: SequenceExprKind,
        alias: Option<String>,
    },
    Insert {
        collection: String,
        object: BTreeMap<String, ValueExpr>,
        on_conflict: Option<OnConflictPolicy>,
        output: Option<Vec<OutputItem>>,
    },
    Get {
        collection: String,
        id: ValueExpr,
    },
    Query(IrQuery),
    Update {
        collection: String,
        target_id: Option<ValueExpr>,
        filter: Option<Expr>,
        sort: Vec<IrOrderKey>,
        limit: Option<LimitSpec>,
        patch: BTreeMap<String, ValueExpr>,
        output: Option<Vec<OutputItem>>,
    },
    Delete {
        collection: String,
        target_id: Option<ValueExpr>,
        filter: Option<Expr>,
        sort: Vec<IrOrderKey>,
        limit: Option<LimitSpec>,
        output: Option<Vec<OutputItem>>,
    },
    Merge(IrMerge),
    Ensure {
        target: EnsureTarget,
        predicate: Expr,
    },
    TransactionBlock(Vec<IrStatement>),
    Begin,
    Commit,
    Rollback,
    Savepoint(String),
    ReleaseSavepoint(String),
    RollbackToSavepoint(String),
    Explain(Box<IrStatement>),
}

/// Lowers a parsed VartaQL [`Statement`] into the shared [`IrStatement`].
#[must_use]
pub fn lower_vql(stmt: &Statement) -> IrStatement {
    match stmt {
        Statement::CreateCollection { collection } => IrStatement::CreateCollection {
            collection: collection.clone(),
        },
        Statement::DropCollection {
            collection,
            if_exists,
        } => IrStatement::DropCollection {
            collection: collection.clone(),
            if_exists: *if_exists,
        },
        Statement::CreateIndex { collection, field } => IrStatement::CreateIndex {
            collection: collection.clone(),
            field: field.clone(),
            unique: false,
            if_not_exists: false,
        },
        Statement::Insert { collection, object } => IrStatement::Insert {
            collection: collection.clone(),
            object: object.clone(),
            on_conflict: None,
            output: None,
        },
        Statement::Get { collection, id } => IrStatement::Get {
            collection: collection.clone(),
            id: id.clone(),
        },
        Statement::Query(q) => IrStatement::Query(lower_vql_query(q)),
        Statement::Update {
            collection,
            target_id,
            filter,
            sort,
            limit,
            patch,
        } => IrStatement::Update {
            collection: collection.clone(),
            target_id: target_id.clone(),
            filter: filter.clone(),
            sort: sort
                .iter()
                .map(|k| IrOrderKey {
                    field: k.field.clone(),
                    descending: k.desc,
                    nulls_first: None,
                })
                .collect(),
            limit: limit.clone(),
            patch: patch.clone(),
            output: None,
        },
        Statement::Delete {
            collection,
            target_id,
            filter,
            sort,
            limit,
        } => IrStatement::Delete {
            collection: collection.clone(),
            target_id: target_id.clone(),
            filter: filter.clone(),
            sort: sort
                .iter()
                .map(|k| IrOrderKey {
                    field: k.field.clone(),
                    descending: k.desc,
                    nulls_first: None,
                })
                .collect(),
            limit: limit.clone(),
            output: None,
        },
        Statement::Ensure { target, predicate } => IrStatement::Ensure {
            target: target.clone(),
            predicate: predicate.clone(),
        },
        Statement::TransactionBlock(stmts) => {
            IrStatement::TransactionBlock(stmts.iter().map(lower_vql).collect())
        }
        Statement::Begin => IrStatement::Begin,
        Statement::Commit => IrStatement::Commit,
        Statement::Rollback => IrStatement::Rollback,
        Statement::Explain(inner) => IrStatement::Explain(Box::new(lower_vql(inner))),
    }
}

fn lower_vql_query(q: &QueryStmt) -> IrQuery {
    let stages = q
        .stages
        .iter()
        .map(|s| match s {
            PipelineStage::Where(expr) => IrStage::Filter(expr.clone()),
            PipelineStage::Join(spec) => IrStage::Join(spec.clone()),
            PipelineStage::GroupBy(fields) => IrStage::GroupBy(fields.clone()),
            PipelineStage::Agg(specs) => IrStage::Aggregate(specs.clone()),
            PipelineStage::Select(items) => IrStage::Project(
                items
                    .iter()
                    .map(|it| IrProjection {
                        output_name: it.output_name.clone(),
                        path: it.path.clone(),
                        expr: it.expr.clone(),
                    })
                    .collect(),
            ),
            PipelineStage::Sort(keys) => IrStage::Sort(
                keys.iter()
                    .map(|k| IrOrderKey {
                        field: k.field.clone(),
                        descending: k.desc,
                        nulls_first: None,
                    })
                    .collect(),
            ),
            PipelineStage::Limit(spec) => IrStage::Limit(spec.clone()),
            PipelineStage::Union(other) => IrStage::Union(Box::new(lower_vql_query(other))),
            PipelineStage::AsOf(seq) => IrStage::AsOf(AsOfSpec::Seq(*seq)),
        })
        .collect();

    IrQuery {
        collection: q.collection.clone(),
        alias: q.alias.clone(),
        mode: SemanticMode::VartaQl,
        ctes: Vec::new(),
        subqueries: Vec::new(),
        derived_from: None,
        stages,
    }
}

/// Returns the coarse-grained [`IrEffect`] of a compiled IR statement.
#[must_use]
pub fn statement_effect(stmt: &IrStatement) -> IrEffect {
    match stmt {
        IrStatement::CreateCollection { .. }
        | IrStatement::DropCollection { .. }
        | IrStatement::CreateTable { .. }
        | IrStatement::CreateIndex { .. }
        | IrStatement::CreateBranch { .. }
        | IrStatement::DropBranch { .. }
        | IrStatement::CreateRule { .. }
        | IrStatement::DropRule { .. }
        | IrStatement::CreateSequence { .. }
        | IrStatement::DropSequence { .. } => IrEffect::Catalog,
        IrStatement::ListBranches | IrStatement::ListRules => IrEffect::Read,
        IrStatement::SequenceExpr { kind, .. } => match kind {
            SequenceExprKind::NextVal => IrEffect::Write,
            SequenceExprKind::CurrVal => IrEffect::Read,
        },
        IrStatement::Insert { .. }
        | IrStatement::Update { .. }
        | IrStatement::Delete { .. }
        | IrStatement::Merge(_) => IrEffect::Write,
        IrStatement::Get { .. } | IrStatement::Query(_) | IrStatement::Ensure { .. } => {
            IrEffect::Read
        }
        IrStatement::TransactionBlock(stmts) => {
            if stmts.iter().any(|s| statement_effect(s) == IrEffect::Write) {
                IrEffect::Write
            } else {
                IrEffect::Read
            }
        }
        IrStatement::Begin
        | IrStatement::Commit
        | IrStatement::Rollback
        | IrStatement::Savepoint(_)
        | IrStatement::ReleaseSavepoint(_)
        | IrStatement::RollbackToSavepoint(_) => IrEffect::Transaction,
        IrStatement::Explain(_) => IrEffect::Explain,
    }
}

/// Validates ordered stage visibility rules (`Project` / `Aggregate` narrow visible fields).
///
/// Any reference to a field removed by an earlier `Project` or `Aggregate` returns
/// `ErrorCode::UnknownField` (`L05`).
pub fn validate_ir_scope(stmt: &IrStatement) -> Result<()> {
    match stmt {
        IrStatement::Query(q) => validate_query_scope(q),
        IrStatement::Merge(m) => match &m.source {
            MergeSource::Subquery { query, .. } => validate_query_scope(query),
            MergeSource::Table { .. } => Ok(()),
        },
        IrStatement::Explain(inner) => validate_ir_scope(inner),
        IrStatement::TransactionBlock(stmts) => {
            for s in stmts {
                validate_ir_scope(s)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_query_scope(q: &IrQuery) -> Result<()> {
    if let Some(ref derived) = q.derived_from {
        validate_query_scope(derived)?;
    }
    // `None` means open/unprojected document scope; `Some(set)` means narrowed output scope.
    let mut visible_fields: Option<BTreeSet<String>> = None;
    let mut group_keys: Option<Vec<String>> = None;
    let mut rel_kind = RelationKind::Relation;
    let left_name = q.alias.as_deref().unwrap_or(q.collection.as_str());

    for stage in &q.stages {
        if rel_kind == RelationKind::GroupedRelation && !matches!(stage, IrStage::Aggregate(_)) {
            return Err(VartaError::invalid_query(
                "grouped relation from .group(...) must be immediately followed by .aggregate(...)",
            ));
        }

        match stage {
            IrStage::Filter(expr) => {
                if let Some(scope) = &visible_fields {
                    check_expr_scope(expr, scope)?;
                }
            }
            IrStage::Join(spec) => {
                let right_name = spec
                    .right_alias
                    .as_deref()
                    .unwrap_or(spec.right_collection.as_str());
                if left_name == right_name {
                    return Err(VartaError::ambiguous_reference(format!(
                        "self-join on '{}' requires distinct aliases",
                        spec.right_collection
                    )));
                }
                if let Some(scope) = &visible_fields {
                    let root = spec.left_field.split('.').next().unwrap_or("");
                    if !scope.contains(root) && !scope.contains(&spec.left_field) {
                        return Err(VartaError::unknown_field(format!(
                            "join field '{}' is not visible after projection",
                            spec.left_field
                        )));
                    }
                }
                // After join, right collection fields become visible (open scope).
                visible_fields = None;
                rel_kind = RelationKind::Relation;
            }
            IrStage::GroupBy(fields) => {
                if let Some(scope) = &visible_fields {
                    for f in fields {
                        check_field_in_scope(f, scope)?;
                    }
                }
                group_keys = Some(fields.clone());
                rel_kind = RelationKind::GroupedRelation;
            }
            IrStage::Aggregate(specs) => {
                let mut next_scope = BTreeSet::new();
                if let Some(keys) = &group_keys {
                    for k in keys {
                        next_scope.insert(k.clone());
                    }
                }
                for spec in specs {
                    if let (Some(scope), Some(f)) = (&visible_fields, &spec.field) {
                        check_field_in_scope(f, scope)?;
                    }
                    next_scope.insert(spec.alias.clone());
                }
                visible_fields = Some(next_scope);
                group_keys = None;
                rel_kind = RelationKind::Relation;
            }
            IrStage::Project(items) => {
                let mut next_scope = BTreeSet::new();
                for item in items {
                    if let Some(scope) = &visible_fields {
                        if let Some(ref expr) = item.expr {
                            check_value_expr_scope(expr, scope)?;
                        } else {
                            check_field_in_scope(&item.path, scope)?;
                        }
                    }
                    if !next_scope.insert(item.output_name.clone())
                        && q.mode == SemanticMode::VartaQl
                    {
                        return Err(VartaError::invalid_query(format!(
                            "duplicate projection output name '{}'",
                            item.output_name
                        )));
                    }
                }
                visible_fields = Some(next_scope);
            }
            IrStage::Sort(keys) => {
                if let Some(scope) = &visible_fields {
                    for k in keys {
                        check_field_in_scope(&k.field, scope)?;
                    }
                }
                rel_kind = RelationKind::OrderedRelation;
            }
            IrStage::Limit(_) | IrStage::Offset(_) | IrStage::Distinct | IrStage::AsOf(_) => {}
            IrStage::Union(other) => {
                validate_query_scope(other)?;
                rel_kind = RelationKind::Relation;
            }
            IrStage::SetOp { right, .. } => {
                validate_query_scope(right)?;
                rel_kind = RelationKind::Relation;
            }
        }
    }

    if rel_kind == RelationKind::GroupedRelation {
        return Err(VartaError::invalid_query(
            "bare .group(...) without .aggregate(...) is not allowed",
        ));
    }

    Ok(())
}

fn check_field_in_scope(path: &str, scope: &BTreeSet<String>) -> Result<()> {
    let root = path.split('.').next().unwrap_or(path);
    if scope.contains(path) || scope.contains(root) {
        Ok(())
    } else {
        Err(VartaError::unknown_field(format!(
            "field '{path}' is not in scope (removed by earlier projection/aggregation)"
        )))
    }
}

fn check_value_expr_scope(val: &ValueExpr, scope: &BTreeSet<String>) -> Result<()> {
    match val {
        ValueExpr::Literal(_) | ValueExpr::Param(_) | ValueExpr::ScalarSubquery(_) => Ok(()),
        ValueExpr::Field(field) => check_field_in_scope(field, scope),
        ValueExpr::Array(items) | ValueExpr::Call { args: items, .. } => {
            for it in items {
                check_value_expr_scope(it, scope)?;
            }
            Ok(())
        }
        ValueExpr::Object(map) => {
            for v in map.values() {
                check_value_expr_scope(v, scope)?;
            }
            Ok(())
        }
        ValueExpr::UnaryNeg(inner) | ValueExpr::Cast { expr: inner, .. } => {
            check_value_expr_scope(inner, scope)
        }
        ValueExpr::Binary { lhs, rhs, .. } => {
            check_value_expr_scope(lhs, scope)?;
            check_value_expr_scope(rhs, scope)
        }
        ValueExpr::If {
            cond,
            then_expr,
            else_expr,
        } => {
            check_expr_scope(cond, scope)?;
            check_value_expr_scope(then_expr, scope)?;
            check_value_expr_scope(else_expr, scope)
        }
    }
}

fn check_expr_scope(expr: &Expr, scope: &BTreeSet<String>) -> Result<()> {
    match expr {
        Expr::BoolLiteral(_) | Expr::ExistsSubquery { .. } => Ok(()),
        Expr::InSubquery { expr, .. } => check_value_expr_scope(expr, scope),
        Expr::Or(parts) | Expr::And(parts) => {
            for p in parts {
                check_expr_scope(p, scope)?;
            }
            Ok(())
        }
        Expr::Not(inner) => check_expr_scope(inner, scope),
        Expr::Compare { field, .. } | Expr::IsNull(field) | Expr::IsMissing(field) => {
            check_field_in_scope(field, scope)
        }
        Expr::CompareExpr { lhs, rhs, .. } | Expr::IsDistinctFrom { lhs, rhs, .. } => {
            check_value_expr_scope(lhs, scope)?;
            check_value_expr_scope(rhs, scope)
        }
        Expr::Like {
            expr,
            pattern,
            escape,
            ..
        } => {
            check_value_expr_scope(expr, scope)?;
            check_value_expr_scope(pattern, scope)?;
            if let Some(esc) = escape {
                check_value_expr_scope(esc, scope)?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use varta_types::ErrorCode;
    use varta_vql::{parse_statement, VqlLimits};

    use super::*;

    #[test]
    fn kleene_three_valued_logic_truth_tables() {
        use TruthValue::{False as F, True as T, Unknown as U};
        assert_eq!(T.not(), F);
        assert_eq!(F.not(), T);
        assert_eq!(U.not(), U);

        assert_eq!(F.and(U), F);
        assert_eq!(U.and(F), F);
        assert_eq!(T.and(U), U);
        assert_eq!(T.and(T), T);

        assert_eq!(T.or(U), T);
        assert_eq!(U.or(T), T);
        assert_eq!(F.or(U), U);
        assert_eq!(F.or(F), F);

        assert!(T.is_true());
        assert!(!F.is_true());
        assert!(!U.is_true());
    }

    #[test]
    fn projection_removes_unselected_fields_from_subsequent_stages(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let stmt = parse_statement("users.select(name).sort(age desc)", &VqlLimits::default())?;
        let ir = lower_vql(&stmt);
        match validate_ir_scope(&ir) {
            Err(err) => assert_eq!(err.code, ErrorCode::UnknownField),
            Ok(()) => return Err("expected UnknownField for removed age".into()),
        }

        let valid = parse_statement(
            "users.select(name, age).sort(age desc)",
            &VqlLimits::default(),
        )?;
        validate_ir_scope(&lower_vql(&valid))?;
        Ok(())
    }

    #[test]
    fn vql06_typed_relation_transitions_reject_bare_group_and_invalid_followups(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let limits = VqlLimits::default();
        for invalid in [
            "users.group(age)",
            "users.group(age).sort(age asc)",
            "users.group(age).take(5)",
            "users.group(age).select(age)",
        ] {
            let stmt = parse_statement(invalid, &limits)?;
            let ir = lower_vql(&stmt);
            match validate_ir_scope(&ir) {
                Err(err) => assert_eq!(err.code, ErrorCode::InvalidQuery, "query: {invalid}"),
                Ok(()) => return Err(format!("expected InvalidQuery for: {invalid}").into()),
            }
        }

        for valid in [
            "users.group(age).aggregate(c = count()).sort(age asc)",
            "users.take(3).where(age >= 28)",
        ] {
            let stmt = parse_statement(valid, &limits)?;
            validate_ir_scope(&lower_vql(&stmt))?;
        }
        Ok(())
    }

    #[test]
    fn wave16_ir_merge_structure_and_clauses() {
        let merge = IrMerge {
            target_collection: "ledger".to_string(),
            target_alias: Some("t".to_string()),
            source: MergeSource::Table {
                collection: "staging".to_string(),
                alias: Some("s".to_string()),
            },
            on_condition: Expr::Compare {
                field: "t._id".to_string(),
                op: varta_vql::Comparator::Eq,
                value: ValueExpr::Field("s._id".to_string()),
            },
            when_clauses: vec![
                MergeWhenClause::Matched {
                    condition: None,
                    action: MergeMatchedAction::Update {
                        assignments: vec![(
                            "t.amount".to_string(),
                            ValueExpr::Field("s.amount".to_string()),
                        )],
                    },
                },
                MergeWhenClause::NotMatched {
                    condition: None,
                    action: MergeNotMatchedAction::Insert {
                        columns: vec!["_id".to_string(), "amount".to_string()],
                        values: vec![
                            ValueExpr::Field("s._id".to_string()),
                            ValueExpr::Field("s.amount".to_string()),
                        ],
                    },
                },
            ],
        };
        assert_eq!(merge.target_collection, "ledger");
        assert_eq!(merge.when_clauses.len(), 2);
    }
}
