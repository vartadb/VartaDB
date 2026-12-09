//! Shared typed intermediate representation (IR), three-valued logic, and semantic scope binder
//! for VartaQL and SQL frontends (`S04`, `ADR-0008`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use varta_catalog::CollectionSchema;
use varta_types::{Result, VartaError};
use varta_vql::{AggSpec, Expr, JoinSpec, PipelineStage, QueryStmt, Statement, ValueExpr};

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

/// Output projection item (`output_name = path`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrProjection {
    pub output_name: String,
    pub path: String,
}

/// Sort key specification (`field [asc | desc]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrOrderKey {
    pub field: String,
    pub descending: bool,
}

/// Ordered logical pipeline stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrStage {
    Filter(Expr),
    Join(JoinSpec),
    GroupBy(Vec<String>),
    Aggregate(Vec<AggSpec>),
    Project(Vec<IrProjection>),
    Sort(Vec<IrOrderKey>),
    Limit(usize),
    Union(Box<IrQuery>),
}

/// Ordered read pipeline in the shared IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrQuery {
    pub collection: String,
    pub mode: SemanticMode,
    pub stages: Vec<IrStage>,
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
    },
    CreateIndex {
        collection: String,
        field: String,
    },
    Insert {
        collection: String,
        object: BTreeMap<String, ValueExpr>,
    },
    Get {
        collection: String,
        id: ValueExpr,
    },
    Query(IrQuery),
    Update {
        collection: String,
        filter: Expr,
        patch: BTreeMap<String, ValueExpr>,
    },
    Delete {
        collection: String,
        filter: Expr,
    },
    Begin,
    Commit,
    Rollback,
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
        },
        Statement::Insert { collection, object } => IrStatement::Insert {
            collection: collection.clone(),
            object: object.clone(),
        },
        Statement::Get { collection, id } => IrStatement::Get {
            collection: collection.clone(),
            id: id.clone(),
        },
        Statement::Query(q) => IrStatement::Query(lower_vql_query(q)),
        Statement::Update {
            collection,
            filter,
            patch,
        } => IrStatement::Update {
            collection: collection.clone(),
            filter: filter.clone(),
            patch: patch.clone(),
        },
        Statement::Delete { collection, filter } => IrStatement::Delete {
            collection: collection.clone(),
            filter: filter.clone(),
        },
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
                    })
                    .collect(),
            ),
            PipelineStage::Sort(keys) => IrStage::Sort(
                keys.iter()
                    .map(|k| IrOrderKey {
                        field: k.field.clone(),
                        descending: k.desc,
                    })
                    .collect(),
            ),
            PipelineStage::Limit(n) => IrStage::Limit(*n),
            PipelineStage::Union(other) => IrStage::Union(Box::new(lower_vql_query(other))),
        })
        .collect();

    IrQuery {
        collection: q.collection.clone(),
        mode: SemanticMode::VartaQl,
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
        | IrStatement::CreateIndex { .. } => IrEffect::Catalog,
        IrStatement::Insert { .. } | IrStatement::Update { .. } | IrStatement::Delete { .. } => {
            IrEffect::Write
        }
        IrStatement::Get { .. } | IrStatement::Query(_) => IrEffect::Read,
        IrStatement::Begin | IrStatement::Commit | IrStatement::Rollback => IrEffect::Transaction,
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
        IrStatement::Explain(inner) => validate_ir_scope(inner),
        _ => Ok(()),
    }
}

fn validate_query_scope(q: &IrQuery) -> Result<()> {
    // `None` means open/unprojected document scope; `Some(set)` means narrowed output scope.
    let mut visible_fields: Option<BTreeSet<String>> = None;
    let mut group_keys: Option<Vec<String>> = None;

    for stage in &q.stages {
        match stage {
            IrStage::Filter(expr) => {
                if let Some(scope) = &visible_fields {
                    check_expr_scope(expr, scope)?;
                }
            }
            IrStage::Join(spec) => {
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
            }
            IrStage::GroupBy(fields) => {
                if let Some(scope) = &visible_fields {
                    for f in fields {
                        check_field_in_scope(f, scope)?;
                    }
                }
                group_keys = Some(fields.clone());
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
            }
            IrStage::Project(items) => {
                let mut next_scope = BTreeSet::new();
                for item in items {
                    if let Some(scope) = &visible_fields {
                        check_field_in_scope(&item.path, scope)?;
                    }
                    if !next_scope.insert(item.output_name.clone()) {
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
            }
            IrStage::Limit(_) => {}
            IrStage::Union(other) => {
                validate_query_scope(other)?;
            }
        }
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

fn check_expr_scope(expr: &Expr, scope: &BTreeSet<String>) -> Result<()> {
    match expr {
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
}
