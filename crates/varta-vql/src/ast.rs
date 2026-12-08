//! Abstract Syntax Tree definitions for VQL P1.

use std::collections::BTreeMap;

use varta_types::Value;

/// Top-level VQL P1 statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    CreateCollection {
        collection: String,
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
    Query(QueryStmt),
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
    Explain(Box<Statement>),
}

/// Read pipeline query (`collection[.where(...)][.join(...)][.group_by(...)][.agg(...)][.select(...)][.sort(...)][.limit(...)][.union(...)]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryStmt {
    pub collection: String,
    pub filter: Option<Expr>,
    pub join: Option<JoinSpec>,
    pub group_by: Option<Vec<String>>,
    pub agg: Option<Vec<AggSpec>>,
    pub select: Option<Vec<String>>,
    pub sort: Option<SortSpec>,
    pub limit: Option<usize>,
    pub union_with: Option<Box<QueryStmt>>,
}

/// Inner equality join specification (`join(right_collection, left_field == right_field)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinSpec {
    pub right_collection: String,
    pub left_field: String,
    pub right_field: String,
}

/// Supported aggregate functions (`M10-01`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggFunc {
    Count,
    Sum,
    Min,
    Max,
    Avg,
}

/// Aggregate expression (`alias = func(field)` or `alias = count()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggSpec {
    pub alias: String,
    pub func: AggFunc,
    pub field: Option<String>,
}

/// Sort specification (`field [asc | desc]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortSpec {
    pub field: String,
    pub desc: bool,
}

/// Boolean filter expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    Or(Vec<Expr>),
    And(Vec<Expr>),
    Not(Box<Expr>),
    Compare {
        field: String,
        op: Comparator,
        value: ValueExpr,
    },
    IsNull(String),
    IsMissing(String),
}

/// Comparison operators supported in P1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparator {
    Eq,
    Ne,
    Ge,
    Le,
    Gt,
    Lt,
}

/// Literal or parameterized value expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueExpr {
    Literal(Value),
    Param(String),
    Array(Vec<ValueExpr>),
    Object(BTreeMap<String, ValueExpr>),
}
