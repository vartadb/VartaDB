//! Strict expression evaluation for VQL P1 (`missing` vs `null`, no implicit int/float mixing).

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

/// Evaluates a [`BoundExpr`] against a [`Document`].
pub fn eval_expr(doc: &Document, expr: &BoundExpr) -> Result<bool> {
    match expr {
        BoundExpr::Or(parts) => {
            for p in parts {
                if eval_expr(doc, p)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        BoundExpr::And(parts) => {
            for p in parts {
                if !eval_expr(doc, p)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        BoundExpr::Not(inner) => Ok(!eval_expr(doc, inner)?),
        BoundExpr::IsMissing(field) => Ok(doc.get_field(field).is_none()),
        BoundExpr::IsNull(field) => Ok(matches!(doc.get_field(field), Some(Value::Null))),
        BoundExpr::Compare { field, op, value } => {
            let Some(doc_val) = doc.get_field(field) else {
                // Missing field comparisons always return false in P1.
                return Ok(false);
            };
            if matches!(doc_val, Value::Null) || matches!(value, Value::Null) {
                // Null comparisons always return false in P1; use is_null().
                return Ok(false);
            }

            if doc_val.field_type() != value.field_type() {
                return Err(VartaError::type_error(format!(
                    "cannot compare field '{field}' of type {:?} with {:?}",
                    doc_val.field_type(),
                    value.field_type()
                )));
            }

            match (&doc_val, value) {
                (Value::Array(_), Value::Array(_)) | (Value::Object(_), Value::Object(_)) => {
                    match op {
                        Comparator::Eq => Ok(doc_val == *value),
                        Comparator::Ne => Ok(doc_val != *value),
                        _ => Err(VartaError::type_error(
                            "ordering comparisons (<, <=, >, >=) are not supported on array/object values",
                        )),
                    }
                }
                _ => {
                    let lk = doc_val.to_index_key()?;
                    let rk = value.to_index_key()?;
                    Ok(match op {
                        Comparator::Eq => lk == rk,
                        Comparator::Ne => lk != rk,
                        Comparator::Ge => lk >= rk,
                        Comparator::Le => lk <= rk,
                        Comparator::Gt => lk > rk,
                        Comparator::Lt => lk < rk,
                    })
                }
            }
        }
    }
}
