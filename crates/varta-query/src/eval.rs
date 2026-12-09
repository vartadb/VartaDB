//! Strict three-valued expression evaluation for VartaQL/SQL (`missing` vs `null`, `T/F/U`).

use std::collections::BTreeMap;

use varta_ir::TruthValue;
use varta_types::{Document, Result, Value, VartaError};
use varta_vql::Comparator;

/// Filter expression with all `$param` references bound to concrete [`Value`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundExpr {
    Or(Vec<BoundExpr>),
    And(Vec<BoundExpr>),
    Not(Box<BoundExpr>),
    Compare {
        field: String,
        op: Comparator,
        value: Value,
    },
    IsNull(String),
    IsMissing(String),
}

/// Evaluates a [`BoundExpr`] against a [`Document`] using Kleene three-valued logic (`T/F/U`).
pub fn eval_expr_3vl(doc: &Document, expr: &BoundExpr) -> Result<TruthValue> {
    eval_lookup_3vl(&|field| doc.get_field(field), expr)
}

/// Evaluates a [`BoundExpr`] against a row map using Kleene three-valued logic (`T/F/U`).
pub fn eval_row(row: &BTreeMap<String, Value>, expr: &BoundExpr) -> Result<bool> {
    Ok(eval_lookup_3vl(&|field| row_get_path(row, field).cloned(), expr)?.is_true())
}

/// Resolves a dotted field path against a row map (`address.city`).
pub fn row_get_path<'a>(row: &'a BTreeMap<String, Value>, path: &str) -> Option<&'a Value> {
    let mut parts = path.split('.');
    let first = parts.next()?;
    let mut cur = row.get(first)?;
    for seg in parts {
        match cur {
            Value::Object(map) => {
                cur = map.get(seg)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn eval_lookup_3vl(lookup: &dyn Fn(&str) -> Option<Value>, expr: &BoundExpr) -> Result<TruthValue> {
    match expr {
        BoundExpr::Or(parts) => {
            let mut acc = TruthValue::False;
            for p in parts {
                let v = eval_lookup_3vl(lookup, p)?;
                acc = acc.or(v);
                if acc == TruthValue::True {
                    return Ok(TruthValue::True);
                }
            }
            Ok(acc)
        }
        BoundExpr::And(parts) => {
            let mut acc = TruthValue::True;
            for p in parts {
                let v = eval_lookup_3vl(lookup, p)?;
                acc = acc.and(v);
                if acc == TruthValue::False {
                    return Ok(TruthValue::False);
                }
            }
            Ok(acc)
        }
        BoundExpr::Not(inner) => Ok(eval_lookup_3vl(lookup, inner)?.not()),
        BoundExpr::IsMissing(field) => Ok(if lookup(field).is_none() {
            TruthValue::True
        } else {
            TruthValue::False
        }),
        BoundExpr::IsNull(field) => Ok(if matches!(lookup(field), Some(Value::Null)) {
            TruthValue::True
        } else {
            TruthValue::False
        }),
        BoundExpr::Compare { field, op, value } => {
            let Some(doc_val) = lookup(field) else {
                return Ok(TruthValue::Unknown);
            };
            if matches!(doc_val, Value::Null) || matches!(value, Value::Null) {
                return Ok(TruthValue::Unknown);
            }

            if doc_val.field_type() != value.field_type() {
                return Err(VartaError::type_error(format!(
                    "cannot compare field '{field}' of type {:?} with {:?}",
                    doc_val.field_type(),
                    value.field_type()
                )));
            }

            let matched = match (&doc_val, value) {
                (Value::Array(_), Value::Array(_)) | (Value::Object(_), Value::Object(_)) => {
                    match op {
                        Comparator::Eq => &doc_val == value,
                        Comparator::Ne => &doc_val != value,
                        _ => {
                            return Err(VartaError::type_error(
                                "ordering comparisons (<, <=, >, >=) are not supported on array/object values",
                            ));
                        }
                    }
                }
                _ => {
                    let lk = doc_val.to_index_key()?;
                    let rk = value.to_index_key()?;
                    match op {
                        Comparator::Eq => lk == rk,
                        Comparator::Ne => lk != rk,
                        Comparator::Ge => lk >= rk,
                        Comparator::Le => lk <= rk,
                        Comparator::Gt => lk > rk,
                        Comparator::Lt => lk < rk,
                    }
                }
            };
            Ok(if matched {
                TruthValue::True
            } else {
                TruthValue::False
            })
        }
    }
}

/// Evaluates a [`BoundExpr`] for a `WHERE` filter (retains `TruthValue::True` only).
pub fn eval_expr(doc: &Document, expr: &BoundExpr) -> Result<bool> {
    Ok(eval_expr_3vl(doc, expr)?.is_true())
}
