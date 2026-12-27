use std::fmt;

use serde::{Deserialize, Serialize};

/// Scalar value supported by the optimizer prototype.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Value {
    Null,
    Int(i64),
    Text(String),
    Bool(bool),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => write!(f, "NULL"),
            Value::Int(v) => write!(f, "{v}"),
            Value::Text(s) => write!(f, "'{s}'"),
            Value::Bool(b) => write!(f, "{b}"),
        }
    }
}

/// Filter and join predicate expressions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Expr {
    Col(String),
    Lit(Value),
    Eq(Box<Expr>, Box<Expr>),
    Neq(Box<Expr>, Box<Expr>),
    Lt(Box<Expr>, Box<Expr>),
    Gt(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
}

impl Expr {
    pub fn col(name: impl Into<String>) -> Self {
        Self::Col(name.into())
    }

    pub fn lit(val: Value) -> Self {
        Self::Lit(val)
    }

    pub fn eq(a: Expr, b: Expr) -> Self {
        Self::Eq(Box::new(a), Box::new(b))
    }

    pub fn lt(a: Expr, b: Expr) -> Self {
        Self::Lt(Box::new(a), Box::new(b))
    }

    pub fn gt(a: Expr, b: Expr) -> Self {
        Self::Gt(Box::new(a), Box::new(b))
    }

    pub fn and(a: Expr, b: Expr) -> Self {
        Self::And(Box::new(a), Box::new(b))
    }

    pub fn or(a: Expr, b: Expr) -> Self {
        Self::Or(Box::new(a), Box::new(b))
    }

    pub fn depth(&self) -> usize {
        match self {
            Expr::Col(_) | Expr::Lit(_) => 1,
            Expr::Not(inner) => 1 + inner.depth(),
            Expr::Eq(l, r)
            | Expr::Neq(l, r)
            | Expr::Lt(l, r)
            | Expr::Gt(l, r)
            | Expr::And(l, r)
            | Expr::Or(l, r) => 1 + l.depth().max(r.depth()),
        }
    }

    pub fn referenced_columns(&self, out: &mut Vec<String>) {
        match self {
            Expr::Col(c) => {
                if !out.contains(c) {
                    out.push(c.clone());
                }
            }
            Expr::Lit(_) => {}
            Expr::Not(inner) => inner.referenced_columns(out),
            Expr::Eq(l, r)
            | Expr::Neq(l, r)
            | Expr::Lt(l, r)
            | Expr::Gt(l, r)
            | Expr::And(l, r)
            | Expr::Or(l, r) => {
                l.referenced_columns(out);
                r.referenced_columns(out);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JoinKind {
    Inner,
    Left,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AggFunc {
    CountAll,
    Sum(String),
}

/// Logical relational algebra plan.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LogicalPlan {
    Scan {
        table: String,
        alias: Option<String>,
    },
    Filter {
        input: Box<LogicalPlan>,
        predicate: Expr,
    },
    Join {
        left: Box<LogicalPlan>,
        right: Box<LogicalPlan>,
        kind: JoinKind,
        on: Option<Expr>,
    },
    Project {
        input: Box<LogicalPlan>,
        columns: Vec<String>,
    },
    Aggregate {
        input: Box<LogicalPlan>,
        group_by: Vec<String>,
        aggs: Vec<(String, AggFunc)>,
    },
    Limit {
        input: Box<LogicalPlan>,
        limit: usize,
    },
}

/// Estimated cost breakdown for a physical plan node.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EstimatedCost {
    pub cpu: f64,
    pub io: f64,
    pub total: f64,
    pub est_rows: f64,
}

/// Physical execution plan produced by the optimizer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PhysicalPlan {
    SeqScan {
        table: String,
        alias: Option<String>,
        pushed_predicate: Option<Expr>,
        cost: EstimatedCost,
    },
    IndexScan {
        table: String,
        alias: Option<String>,
        index_name: String,
        column: String,
        lookup_value: Value,
        residual_predicate: Option<Expr>,
        cost: EstimatedCost,
    },
    Filter {
        input: Box<PhysicalPlan>,
        predicate: Expr,
        cost: EstimatedCost,
    },
    NestedLoopJoin {
        left: Box<PhysicalPlan>,
        right: Box<PhysicalPlan>,
        kind: JoinKind,
        on: Option<Expr>,
        cost: EstimatedCost,
    },
    HashJoin {
        left: Box<PhysicalPlan>,
        right: Box<PhysicalPlan>,
        kind: JoinKind,
        left_key: String,
        right_key: String,
        residual_on: Option<Expr>,
        cost: EstimatedCost,
    },
    Project {
        input: Box<PhysicalPlan>,
        columns: Vec<String>,
        cost: EstimatedCost,
    },
    HashAggregate {
        input: Box<PhysicalPlan>,
        group_by: Vec<String>,
        aggs: Vec<(String, AggFunc)>,
        cost: EstimatedCost,
    },
    Limit {
        input: Box<PhysicalPlan>,
        limit: usize,
        cost: EstimatedCost,
    },
}

impl PhysicalPlan {
    pub fn cost(&self) -> EstimatedCost {
        match self {
            PhysicalPlan::SeqScan { cost, .. }
            | PhysicalPlan::IndexScan { cost, .. }
            | PhysicalPlan::Filter { cost, .. }
            | PhysicalPlan::NestedLoopJoin { cost, .. }
            | PhysicalPlan::HashJoin { cost, .. }
            | PhysicalPlan::Project { cost, .. }
            | PhysicalPlan::HashAggregate { cost, .. }
            | PhysicalPlan::Limit { cost, .. } => *cost,
        }
    }
}
