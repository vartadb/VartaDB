//! Strict three-valued expression evaluation for VartaQL/SQL (`missing` vs `null`, `T/F/U`).

use std::collections::BTreeMap;

use varta_ir::TruthValue;
use varta_types::{Decimal, Document, FiniteF64, Result, RoundingMode, Value, VartaError};
use varta_vql::{BinaryOp, CastType, Comparator, ScalarFunc};

/// Filter expression with all `$param` references bound to concrete [`Value`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundExpr {
    BoolLiteral(bool),
    Or(Vec<BoundExpr>),
    And(Vec<BoundExpr>),
    Not(Box<BoundExpr>),
    Compare {
        field: String,
        op: Comparator,
        value: Value,
    },
    CompareExpr {
        lhs: BoundValueExpr,
        op: Comparator,
        rhs: BoundValueExpr,
    },
    IsNull(String),
    IsMissing(String),
}

/// Bound P2 value expression (`$param` already substituted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundValueExpr {
    Literal(Value),
    Field(String),
    Array(Vec<BoundValueExpr>),
    Object(BTreeMap<String, BoundValueExpr>),
    UnaryNeg(Box<BoundValueExpr>),
    Binary {
        op: BinaryOp,
        lhs: Box<BoundValueExpr>,
        rhs: Box<BoundValueExpr>,
    },
    Cast {
        expr: Box<BoundValueExpr>,
        target: CastType,
    },
    If {
        cond: Box<BoundExpr>,
        then_expr: Box<BoundValueExpr>,
        else_expr: Box<BoundValueExpr>,
    },
    Call {
        func: ScalarFunc,
        args: Vec<BoundValueExpr>,
    },
}

/// Resolves a dotted field path against a [`Document`].
pub fn doc_get_path(doc: &Document, path: &str) -> Option<Value> {
    if path == "_id" {
        return Some(Value::String(doc.id.as_str().to_string()));
    }
    row_get_path(&doc.fields, path).cloned()
}

/// Evaluates a [`BoundExpr`] against a [`Document`] using Kleene three-valued logic (`T/F/U`).
pub fn eval_expr_3vl(doc: &Document, expr: &BoundExpr) -> Result<TruthValue> {
    eval_lookup_3vl(&|field| doc_get_path(doc, field), expr)
}

/// Evaluates a [`BoundExpr`] against a row map using Kleene three-valued logic (`T/F/U`).
pub fn eval_row(row: &BTreeMap<String, Value>, expr: &BoundExpr) -> Result<bool> {
    Ok(eval_lookup_3vl(&|field| row_get_path(row, field).cloned(), expr)?.is_true())
}

/// Evaluates a [`BoundValueExpr`] against a row map, returning `None` when a referenced field is `Missing`.
pub fn eval_value_expr(
    row: &BTreeMap<String, Value>,
    expr: &BoundValueExpr,
) -> Result<Option<Value>> {
    eval_value_lookup(&|field| row_get_path(row, field).cloned(), expr)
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
        BoundExpr::BoolLiteral(b) => Ok(if *b {
            TruthValue::True
        } else {
            TruthValue::False
        }),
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
            compare_values(&doc_val, *op, value, field)
        }
        BoundExpr::CompareExpr { lhs, op, rhs } => {
            let lhs_opt = eval_value_lookup(lookup, lhs)?;
            let rhs_opt = eval_value_lookup(lookup, rhs)?;
            let (Some(lhs_val), Some(rhs_val)) = (lhs_opt, rhs_opt) else {
                return Ok(TruthValue::Unknown);
            };
            if matches!(lhs_val, Value::Null) || matches!(rhs_val, Value::Null) {
                return Ok(TruthValue::Unknown);
            }
            compare_values(&lhs_val, *op, &rhs_val, "expression")
        }
    }
}

fn compare_values(lhs: &Value, op: Comparator, rhs: &Value, context: &str) -> Result<TruthValue> {
    if lhs.field_type() != rhs.field_type() {
        return Err(VartaError::type_error(format!(
            "cannot compare '{context}' of type {:?} with {:?}",
            lhs.field_type(),
            rhs.field_type()
        )));
    }

    let matched = match (lhs, rhs) {
        (Value::Array(_), Value::Array(_)) | (Value::Object(_), Value::Object(_)) => match op {
            Comparator::Eq => lhs == rhs,
            Comparator::Ne => lhs != rhs,
            _ => {
                return Err(VartaError::type_error(
                    "ordering comparisons (<, <=, >, >=) are not supported on array/object values",
                ));
            }
        },
        _ => {
            let lk = lhs.to_index_key()?;
            let rk = rhs.to_index_key()?;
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

fn eval_value_lookup(
    lookup: &dyn Fn(&str) -> Option<Value>,
    expr: &BoundValueExpr,
) -> Result<Option<Value>> {
    match expr {
        BoundValueExpr::Literal(v) => Ok(Some(v.clone())),
        BoundValueExpr::Field(path) => Ok(lookup(path)),
        BoundValueExpr::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let val = eval_value_lookup(lookup, item)?.unwrap_or(Value::Null);
                out.push(val);
            }
            Ok(Some(Value::Array(out)))
        }
        BoundValueExpr::Object(map) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                if let Some(val) = eval_value_lookup(lookup, v)? {
                    out.insert(k.clone(), val);
                }
            }
            Ok(Some(Value::Object(out)))
        }
        BoundValueExpr::UnaryNeg(inner) => match eval_value_lookup(lookup, inner)? {
            None => Ok(None),
            Some(Value::Null) => Ok(Some(Value::Null)),
            Some(Value::Int(i)) => i
                .checked_neg()
                .map(|v| Some(Value::Int(v)))
                .ok_or_else(|| VartaError::numeric_overflow("integer negation overflow")),
            Some(Value::Float(f)) => FiniteF64::new(-f.get())
                .map(|v| Some(Value::Float(v)))
                .map_err(|_| VartaError::numeric_overflow("float negation overflow")),
            Some(Value::Decimal(d)) => {
                let neg_m = d
                    .mantissa()
                    .checked_neg()
                    .ok_or_else(|| VartaError::numeric_overflow("decimal negation overflow"))?;
                Ok(Some(Value::Decimal(Decimal::new(neg_m, d.scale())?)))
            }
            Some(other) => Err(VartaError::type_error(format!(
                "unary '-' not supported for {:?}",
                other.field_type()
            ))),
        },
        BoundValueExpr::Binary { op, lhs, rhs } => {
            let l_opt = eval_value_lookup(lookup, lhs)?;
            let r_opt = eval_value_lookup(lookup, rhs)?;
            let (Some(lv), Some(rv)) = (l_opt, r_opt) else {
                return Ok(None);
            };
            if matches!(lv, Value::Null) || matches!(rv, Value::Null) {
                return Ok(Some(Value::Null));
            }
            eval_binary(*op, lv, rv).map(Some)
        }
        BoundValueExpr::Cast { expr, target } => match eval_value_lookup(lookup, expr)? {
            None => Ok(None),
            Some(Value::Null) => Ok(Some(Value::Null)),
            Some(val) => eval_cast(val, *target).map(Some),
        },
        BoundValueExpr::If {
            cond,
            then_expr,
            else_expr,
        } => {
            if eval_lookup_3vl(lookup, cond)?.is_true() {
                eval_value_lookup(lookup, then_expr)
            } else {
                eval_value_lookup(lookup, else_expr)
            }
        }
        BoundValueExpr::Call { func, args } => eval_scalar_call(*func, args, lookup),
    }
}

fn eval_binary(op: BinaryOp, lhs: Value, rhs: Value) -> Result<Value> {
    if lhs.field_type() != rhs.field_type() {
        return Err(VartaError::type_error(format!(
            "implicit mixed arithmetic between {:?} and {:?} is forbidden; use explicit cast(...)",
            lhs.field_type(),
            rhs.field_type()
        )));
    }
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => {
            let res = match op {
                BinaryOp::Add => a
                    .checked_add(b)
                    .ok_or_else(|| VartaError::numeric_overflow("integer addition overflow")),
                BinaryOp::Sub => a
                    .checked_sub(b)
                    .ok_or_else(|| VartaError::numeric_overflow("integer subtraction overflow")),
                BinaryOp::Mul => a
                    .checked_mul(b)
                    .ok_or_else(|| VartaError::numeric_overflow("integer multiplication overflow")),
                BinaryOp::Div => a.checked_div(b).ok_or_else(|| {
                    VartaError::numeric_overflow("integer division by zero or overflow")
                }),
                BinaryOp::Rem => a.checked_rem(b).ok_or_else(|| {
                    VartaError::numeric_overflow("integer remainder by zero or overflow")
                }),
            }?;
            Ok(Value::Int(res))
        }
        (Value::Float(a), Value::Float(b)) => {
            let af = a.get();
            let bf = b.get();
            let raw = match op {
                BinaryOp::Add => af + bf,
                BinaryOp::Sub => af - bf,
                BinaryOp::Mul => af * bf,
                BinaryOp::Div => {
                    if bf == 0.0 {
                        return Err(VartaError::numeric_overflow("float division by zero"));
                    }
                    af / bf
                }
                BinaryOp::Rem => {
                    if bf == 0.0 {
                        return Err(VartaError::numeric_overflow("float remainder by zero"));
                    }
                    af % bf
                }
            };
            FiniteF64::new(raw)
                .map(Value::Float)
                .map_err(|_| VartaError::numeric_overflow("float arithmetic overflow"))
        }
        (Value::Decimal(a), Value::Decimal(b)) => {
            let res = match op {
                BinaryOp::Add => a.checked_add(b)?,
                BinaryOp::Sub => a.checked_sub(b)?,
                BinaryOp::Mul => a.checked_mul(b)?,
                BinaryOp::Div | BinaryOp::Rem => {
                    return Err(VartaError::type_error(
                        "decimal division requires explicit scale/rounding mode",
                    ));
                }
            };
            Ok(Value::Decimal(res))
        }
        (l, _) => Err(VartaError::type_error(format!(
            "arithmetic operator is not supported for type {:?}",
            l.field_type()
        ))),
    }
}

fn eval_cast(val: Value, target: CastType) -> Result<Value> {
    match target {
        CastType::Int => match val {
            Value::Int(i) => Ok(Value::Int(i)),
            Value::Float(f) => {
                let fv = f.get();
                if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&fv) {
                    return Err(VartaError::numeric_overflow(
                        "float value out of 64-bit signed integer range",
                    ));
                }
                Ok(Value::Int(fv.trunc() as i64))
            }
            Value::Bool(b) => Ok(Value::Int(i64::from(b))),
            Value::String(s) => s
                .trim()
                .parse::<i64>()
                .map(Value::Int)
                .map_err(|_| VartaError::type_error(format!("cannot cast '{s}' to int"))),
            Value::Decimal(d) => {
                let rounded = d.round(0, RoundingMode::Floor)?;
                i64::try_from(rounded.mantissa())
                    .map(Value::Int)
                    .map_err(|_| VartaError::numeric_overflow("decimal overflows int range"))
            }
            other => Err(VartaError::type_error(format!(
                "cannot cast {:?} to int",
                other.field_type()
            ))),
        },
        CastType::Float => match val {
            Value::Float(f) => Ok(Value::Float(f)),
            Value::Int(i) => FiniteF64::new(i as f64).map(Value::Float),
            Value::Bool(b) => FiniteF64::new(if b { 1.0 } else { 0.0 }).map(Value::Float),
            Value::String(s) => {
                let parsed: f64 = s
                    .trim()
                    .parse()
                    .map_err(|_| VartaError::type_error(format!("cannot cast '{s}' to float")))?;
                FiniteF64::new(parsed).map(Value::Float)
            }
            Value::Decimal(d) => {
                let parsed: f64 = d
                    .to_string()
                    .parse()
                    .map_err(|_| VartaError::type_error("cannot cast decimal to float"))?;
                FiniteF64::new(parsed).map(Value::Float)
            }
            other => Err(VartaError::type_error(format!(
                "cannot cast {:?} to float",
                other.field_type()
            ))),
        },
        CastType::Bool => match val {
            Value::Bool(b) => Ok(Value::Bool(b)),
            Value::Int(i) => Ok(Value::Bool(i != 0)),
            Value::String(s) => match s.as_str() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                _ => Err(VartaError::type_error(format!("cannot cast '{s}' to bool"))),
            },
            other => Err(VartaError::type_error(format!(
                "cannot cast {:?} to bool",
                other.field_type()
            ))),
        },
        CastType::String => match val {
            Value::String(s) => Ok(Value::String(s)),
            Value::Int(i) => Ok(Value::String(i.to_string())),
            Value::Float(f) => Ok(Value::String(f.get().to_string())),
            Value::Bool(b) => Ok(Value::String(b.to_string())),
            Value::Decimal(d) => Ok(Value::String(d.to_string())),
            Value::Timestamp(t) => Ok(Value::String(t.to_string())),
            other => Err(VartaError::type_error(format!(
                "cannot cast {:?} to string",
                other.field_type()
            ))),
        },
        CastType::Decimal => match val {
            Value::Decimal(d) => Ok(Value::Decimal(d)),
            Value::Int(i) => Decimal::new(i128::from(i), 0).map(Value::Decimal),
            Value::String(s) => Decimal::parse(&s).map(Value::Decimal),
            Value::Float(f) => Decimal::parse(&f.get().to_string()).map(Value::Decimal),
            other => Err(VartaError::type_error(format!(
                "cannot cast {:?} to decimal",
                other.field_type()
            ))),
        },
    }
}

fn eval_scalar_call(
    func: ScalarFunc,
    args: &[BoundValueExpr],
    lookup: &dyn Fn(&str) -> Option<Value>,
) -> Result<Option<Value>> {
    let mut evaluated = Vec::with_capacity(args.len());
    for a in args {
        evaluated.push(eval_value_lookup(lookup, a)?);
    }
    match func {
        ScalarFunc::Lower | ScalarFunc::Upper => {
            let [arg] = evaluated.as_slice() else {
                return Err(VartaError::invalid_query("expected 1 argument"));
            };
            match arg {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(Value::Null)),
                Some(Value::String(s)) => Ok(Some(Value::String(if func == ScalarFunc::Lower {
                    s.to_lowercase()
                } else {
                    s.to_uppercase()
                }))),
                Some(other) => Err(VartaError::type_error(format!(
                    "string case function expects String, got {:?}",
                    other.field_type()
                ))),
            }
        }
        ScalarFunc::Len => {
            let [arg] = evaluated.as_slice() else {
                return Err(VartaError::invalid_query("expected 1 argument"));
            };
            match arg {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(Value::Null)),
                Some(Value::String(s)) => i64::try_from(s.chars().count())
                    .map(|n| Some(Value::Int(n)))
                    .map_err(|_| VartaError::numeric_overflow("length overflows i64")),
                Some(Value::Array(items)) => i64::try_from(items.len())
                    .map(|n| Some(Value::Int(n)))
                    .map_err(|_| VartaError::numeric_overflow("length overflows i64")),
                Some(Value::Bytes(bytes)) => i64::try_from(bytes.len())
                    .map(|n| Some(Value::Int(n)))
                    .map_err(|_| VartaError::numeric_overflow("length overflows i64")),
                Some(other) => Err(VartaError::type_error(format!(
                    "len() expects String, Array, or Bytes, got {:?}",
                    other.field_type()
                ))),
            }
        }
        ScalarFunc::Abs => {
            let [arg] = evaluated.as_slice() else {
                return Err(VartaError::invalid_query("expected 1 argument"));
            };
            match arg {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(Value::Null)),
                Some(Value::Int(i)) => i
                    .checked_abs()
                    .map(|n| Some(Value::Int(n)))
                    .ok_or_else(|| VartaError::numeric_overflow("abs(i64::MIN) overflow")),
                Some(Value::Float(f)) => {
                    FiniteF64::new(f.get().abs()).map(|v| Some(Value::Float(v)))
                }
                Some(Value::Decimal(d)) => {
                    let abs_m = d
                        .mantissa()
                        .checked_abs()
                        .ok_or_else(|| VartaError::numeric_overflow("decimal abs overflow"))?;
                    Ok(Some(Value::Decimal(Decimal::new(abs_m, d.scale())?)))
                }
                Some(other) => Err(VartaError::type_error(format!(
                    "abs() expects numeric type, got {:?}",
                    other.field_type()
                ))),
            }
        }
        ScalarFunc::Decimal => {
            let [arg] = evaluated.as_slice() else {
                return Err(VartaError::invalid_query("expected 1 argument"));
            };
            match arg {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(Value::Null)),
                Some(Value::String(s)) => Decimal::parse(s).map(|d| Some(Value::Decimal(d))),
                Some(Value::Int(i)) => {
                    Decimal::new(i128::from(*i), 0).map(|d| Some(Value::Decimal(d)))
                }
                Some(other) => Err(VartaError::type_error(format!(
                    "decimal() expects String or Int, got {:?}",
                    other.field_type()
                ))),
            }
        }
        ScalarFunc::Round => {
            let [val_arg, scale_arg, mode_arg] = evaluated.as_slice() else {
                return Err(VartaError::invalid_query("round() expects 3 arguments"));
            };
            match (val_arg, scale_arg, mode_arg) {
                (None, _, _) | (_, None, _) | (_, _, None) => Ok(None),
                (Some(Value::Null), _, _)
                | (_, Some(Value::Null), _)
                | (_, _, Some(Value::Null)) => Ok(Some(Value::Null)),
                (Some(Value::Decimal(d)), Some(Value::Int(scale_i64)), Some(Value::String(m))) => {
                    let scale = u8::try_from(*scale_i64).map_err(|_| {
                        VartaError::numeric_overflow("round() scale must be between 0 and 38")
                    })?;
                    let mode = RoundingMode::parse(m)?;
                    d.round(scale, mode).map(|r| Some(Value::Decimal(r)))
                }
                _ => Err(VartaError::type_error(
                    "round() expects (Decimal, Int, String)",
                )),
            }
        }
    }
}

/// Evaluates a [`BoundExpr`] for a `WHERE` filter (retains `TruthValue::True` only).
pub fn eval_expr(doc: &Document, expr: &BoundExpr) -> Result<bool> {
    Ok(eval_expr_3vl(doc, expr)?.is_true())
}
