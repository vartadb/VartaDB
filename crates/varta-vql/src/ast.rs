//! Abstract Syntax Tree definitions for VartaQL (`V0_4` & opt-in `V0_2Legacy` dialect).

use std::collections::BTreeMap;

use varta_types::Value;

/// Negotiated VartaQL language dialect (`LS03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VartaqlDialect {
    /// Canonical VartaQL v0.4 (`.take`, `.group`, `.aggregate`; legacy aliases rejected with migration error).
    #[default]
    V0_4,
    /// Opt-in legacy v0.2 alias dialect (`.limit`, `.group_by`, `.agg` accepted alongside canonical names).
    V0_2Legacy,
}

/// Target selector for a record-local `ensure` assertion (`LS15`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnsureTarget {
    /// Explicit record target via `collection.get(id)`.
    Get { collection: String, id: ValueExpr },
    /// Implicit single mutated record inside a `transaction:` block.
    ImplicitCurrent,
}

/// Top-level VQL statement (`P1` + `P2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    CreateCollection {
        collection: String,
    },
    DropCollection {
        collection: String,
        if_exists: bool,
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
        target_id: Option<ValueExpr>,
        filter: Option<Expr>,
        sort: Vec<SortSpec>,
        limit: Option<LimitSpec>,
        patch: BTreeMap<String, ValueExpr>,
    },
    Delete {
        collection: String,
        target_id: Option<ValueExpr>,
        filter: Option<Expr>,
        sort: Vec<SortSpec>,
        limit: Option<LimitSpec>,
    },
    Ensure {
        target: EnsureTarget,
        predicate: Expr,
    },
    TransactionBlock(Vec<Statement>),
    Begin,
    Commit,
    Rollback,
    Explain(Box<Statement>),
}

/// Projection item in `.select(...)`: either `path`, `alias = path`, or `alias = expr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionItem {
    pub output_name: String,
    pub path: String,
    pub expr: Option<ValueExpr>,
}

/// Row-limit specification in `.take(...)` (`LS07`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitSpec {
    Literal(usize),
    Param(String),
}

/// Ordered pipeline stage for VartaQL queries (`S04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineStage {
    Where(Expr),
    Join(JoinSpec),
    GroupBy(Vec<String>),
    Agg(Vec<AggSpec>),
    Select(Vec<ProjectionItem>),
    Sort(Vec<SortSpec>),
    Limit(LimitSpec),
    Union(Box<QueryStmt>),
    /// Temporal snapshot read at commit sequence (`M14-D`).
    AsOf(u64),
}

/// Read pipeline query (`collection [as alias][.where(...) | .join(...) | .select(...) | ...]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryStmt {
    pub collection: String,
    pub alias: Option<String>,
    pub stages: Vec<PipelineStage>,
}

/// Supported join kinds (`LS09`, `SQLC04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JoinType {
    #[default]
    Inner,
    Left,
    Right,
    Full,
    Cross,
}

/// Set operation kind for `UNION`, `INTERSECT`, and `EXCEPT` (`SQLC04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOpKind {
    Union,
    Intersect,
    Except,
}

/// Equality join specification (`join(right [as alias], [on =] left == right[, type = "inner"|"left"])`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinSpec {
    pub right_collection: String,
    pub right_alias: Option<String>,
    pub left_field: String,
    pub right_field: String,
    pub join_type: JoinType,
    pub extra_on: Option<Expr>,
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
    BoolLiteral(bool),
    Or(Vec<Expr>),
    And(Vec<Expr>),
    Not(Box<Expr>),
    Compare {
        field: String,
        op: Comparator,
        value: ValueExpr,
    },
    CompareExpr {
        lhs: ValueExpr,
        op: Comparator,
        rhs: ValueExpr,
    },
    Like {
        expr: ValueExpr,
        pattern: ValueExpr,
        escape: Option<ValueExpr>,
        case_insensitive: bool,
        negated: bool,
    },
    IsDistinctFrom {
        lhs: ValueExpr,
        rhs: ValueExpr,
        negated: bool,
    },
    ExistsSubquery {
        subquery_idx: usize,
        negated: bool,
    },
    InSubquery {
        expr: ValueExpr,
        subquery_idx: usize,
        negated: bool,
    },
    IsNull(String),
    IsMissing(String),
}

/// Binary operators (`LS10`, Wave 64 native PostgreSQL JSONB operators).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    JsonGet,
    JsonGetText,
    JsonContains,
    JsonKeyExists,
}

/// Target scalar/document types for explicit `cast(<expr> as <type>)` (`LS10`, `SQLC03`, Wave 64/65).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastType {
    Int,
    Float,
    Bool,
    String,
    Decimal,
    Date,
    Timestamp,
    Bytes,
    Jsonb,
    Uuid,
}

/// Built-in P2/SQLC03 scalar functions (`LS10`, `SQLC03`, Wave 65).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarFunc {
    Lower,
    Upper,
    Len,
    Abs,
    Round,
    Decimal,
    Coalesce,
    NullIf,
    Date,
    Timestamp,
    FormatType,
    JsonbSet,
    GenRandomUuid,
}

/// Comparison operators supported in P1/P2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparator {
    Eq,
    Ne,
    Ge,
    Le,
    Gt,
    Lt,
}

/// Literal, parameter, or P2 computed value expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueExpr {
    Literal(Value),
    Param(String),
    Field(String),
    Array(Vec<ValueExpr>),
    Object(BTreeMap<String, ValueExpr>),
    UnaryNeg(Box<ValueExpr>),
    Binary {
        op: BinaryOp,
        lhs: Box<ValueExpr>,
        rhs: Box<ValueExpr>,
    },
    Cast {
        expr: Box<ValueExpr>,
        target: CastType,
    },
    If {
        cond: Box<Expr>,
        then_expr: Box<ValueExpr>,
        else_expr: Box<ValueExpr>,
    },
    Call {
        func: ScalarFunc,
        args: Vec<ValueExpr>,
    },
    ScalarSubquery(usize),
}

impl ValueExpr {
    /// Returns `true` when this value expression contains only literals, `$params`,
    /// arrays, or objects (no fields, arithmetic, casts, conditionals, or calls).
    #[must_use]
    pub fn is_simple_value(&self) -> bool {
        match self {
            ValueExpr::Literal(_) | ValueExpr::Param(_) => true,
            ValueExpr::Array(items) => items.iter().all(Self::is_simple_value),
            ValueExpr::Object(map) => map.values().all(Self::is_simple_value),
            ValueExpr::Field(_)
            | ValueExpr::UnaryNeg(_)
            | ValueExpr::Binary { .. }
            | ValueExpr::Cast { .. }
            | ValueExpr::If { .. }
            | ValueExpr::Call { .. }
            | ValueExpr::ScalarSubquery(_) => false,
        }
    }
}
