//! Strict three-valued expression evaluation for VartaQL/SQL (`missing` vs `null`, `T/F/U`).

use std::cmp::Ordering;
use std::collections::BTreeMap;

use varta_ir::TruthValue;
use varta_types::{
    cmp_numeric, from_jsonb_str, generate_uuid_v4, normalize_uuid, parse_prefixed_bytes,
    to_plain_json_string, Date, Decimal, Document, FieldMap, FiniteF64, Limits, Result,
    RoundingMode, Timestamp, Value, VartaError,
};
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
    Like {
        expr: BoundValueExpr,
        pattern: BoundValueExpr,
        escape: Option<BoundValueExpr>,
        case_insensitive: bool,
        negated: bool,
    },
    IsDistinctFrom {
        lhs: BoundValueExpr,
        rhs: BoundValueExpr,
        negated: bool,
    },
    ExistsSubquery {
        subquery_idx: usize,
        negated: bool,
    },
    InSubquery {
        expr: BoundValueExpr,
        subquery_idx: usize,
        negated: bool,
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
    ScalarSubquery(usize),
}

/// Callback used by `eval_*_with_ctx` to execute nested subqueries (`SQLC04`).
pub type SubqueryRunner<'a> = &'a mut dyn FnMut(
    usize,
    Option<&BTreeMap<String, Value>>,
) -> Result<Vec<BTreeMap<String, Value>>>;

fn no_subqueries(
    _idx: usize,
    _outer: Option<&BTreeMap<String, Value>>,
) -> Result<Vec<BTreeMap<String, Value>>> {
    Err(VartaError::internal(
        "subquery executed outside WithSubqueries context",
    ))
}

/// Resolves a dotted field path against a [`Document`].
pub fn doc_get_path(doc: &Document, path: &str) -> Option<Value> {
    if path == "_id" {
        return Some(Value::String(doc.id.as_str().to_string()));
    }
    field_map_get_path(&doc.fields, path).cloned()
}

/// Evaluates a [`BoundExpr`] against a [`Document`] using Kleene three-valued logic (`T/F/U`).
pub fn eval_expr_3vl(doc: &Document, expr: &BoundExpr) -> Result<TruthValue> {
    let mut noop = no_subqueries;
    eval_lookup_3vl(&|field| doc_get_path(doc, field), None, expr, &mut noop)
}

/// Evaluates a [`BoundExpr`] against a row map using Kleene three-valued logic (`T/F/U`).
pub fn eval_row(row: &BTreeMap<String, Value>, expr: &BoundExpr) -> Result<bool> {
    let mut noop = no_subqueries;
    Ok(eval_lookup_3vl(
        &|field| row_get_path(row, field).cloned(),
        Some(row),
        expr,
        &mut noop,
    )?
    .is_true())
}

/// Evaluates a SQL `CHECK` constraint expression under 3-valued logic (`OD-34`):
/// returns `false` ONLY when the expression evaluates to `FALSE` (`UNKNOWN`/`NULL` passes).
pub fn eval_row_check(row: &BTreeMap<String, Value>, expr: &BoundExpr) -> Result<bool> {
    let mut noop = no_subqueries;
    let tv = eval_lookup_3vl(
        &|field| row_get_path(row, field).cloned(),
        Some(row),
        expr,
        &mut noop,
    )?;
    Ok(!matches!(tv, TruthValue::False))
}

/// Evaluates a [`BoundExpr`] with correlated outer-row fallback and subquery execution (`SQLC04`).
pub fn eval_row_with_ctx(
    row: &BTreeMap<String, Value>,
    outer_row: Option<&BTreeMap<String, Value>>,
    expr: &BoundExpr,
    run_subquery: SubqueryRunner<'_>,
) -> Result<bool> {
    Ok(eval_lookup_3vl(
        &|field| {
            row_get_path(row, field)
                .cloned()
                .or_else(|| outer_row.and_then(|o| row_get_path(o, field).cloned()))
        },
        Some(row),
        expr,
        run_subquery,
    )?
    .is_true())
}

/// Evaluates a [`BoundValueExpr`] against a row map, returning `None` when a referenced field is `Missing`.
pub fn eval_value_expr(
    row: &BTreeMap<String, Value>,
    expr: &BoundValueExpr,
) -> Result<Option<Value>> {
    let mut noop = no_subqueries;
    eval_value_lookup(
        &|field| row_get_path(row, field).cloned(),
        Some(row),
        expr,
        &mut noop,
    )
}

/// Evaluates a [`BoundValueExpr`] with correlated outer-row fallback and subquery execution (`SQLC04`).
pub fn eval_value_expr_with_ctx(
    row: &BTreeMap<String, Value>,
    outer_row: Option<&BTreeMap<String, Value>>,
    expr: &BoundValueExpr,
    run_subquery: SubqueryRunner<'_>,
) -> Result<Option<Value>> {
    eval_value_lookup(
        &|field| {
            row_get_path(row, field)
                .cloned()
                .or_else(|| outer_row.and_then(|o| row_get_path(o, field).cloned()))
        },
        Some(row),
        expr,
        run_subquery,
    )
}

/// Resolves a dotted field path against a compact [`FieldMap`] (`address.city`).
pub fn field_map_get_path<'a>(row: &'a FieldMap, path: &str) -> Option<&'a Value> {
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

fn eval_lookup_3vl(
    lookup: &dyn Fn(&str) -> Option<Value>,
    cur_row: Option<&BTreeMap<String, Value>>,
    expr: &BoundExpr,
    run_subquery: SubqueryRunner<'_>,
) -> Result<TruthValue> {
    match expr {
        BoundExpr::BoolLiteral(b) => Ok(if *b {
            TruthValue::True
        } else {
            TruthValue::False
        }),
        BoundExpr::Or(parts) => {
            let mut acc = TruthValue::False;
            for p in parts {
                let v = eval_lookup_3vl(lookup, cur_row, p, run_subquery)?;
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
                let v = eval_lookup_3vl(lookup, cur_row, p, run_subquery)?;
                acc = acc.and(v);
                if acc == TruthValue::False {
                    return Ok(TruthValue::False);
                }
            }
            Ok(acc)
        }
        BoundExpr::Not(inner) => Ok(eval_lookup_3vl(lookup, cur_row, inner, run_subquery)?.not()),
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
            let lhs_opt = eval_value_lookup(lookup, cur_row, lhs, run_subquery)?;
            let rhs_opt = eval_value_lookup(lookup, cur_row, rhs, run_subquery)?;
            let (Some(lhs_val), Some(rhs_val)) = (lhs_opt, rhs_opt) else {
                return Ok(TruthValue::Unknown);
            };
            if matches!(lhs_val, Value::Null) || matches!(rhs_val, Value::Null) {
                return Ok(TruthValue::Unknown);
            }
            compare_values(&lhs_val, *op, &rhs_val, "expression")
        }
        BoundExpr::Like {
            expr,
            pattern,
            escape,
            case_insensitive,
            negated,
        } => {
            let val_opt = eval_value_lookup(lookup, cur_row, expr, run_subquery)?;
            let pat_opt = eval_value_lookup(lookup, cur_row, pattern, run_subquery)?;
            let esc_opt = match escape {
                Some(e) => match eval_value_lookup(lookup, cur_row, e, run_subquery)? {
                    None | Some(Value::Null) => return Ok(TruthValue::Unknown),
                    Some(Value::String(s)) => {
                        let mut chars = s.chars();
                        let ch = chars.next().ok_or_else(|| {
                            VartaError::invalid_query("LIKE ESCAPE string cannot be empty")
                        })?;
                        if chars.next().is_some() {
                            return Err(VartaError::invalid_query(
                                "LIKE ESCAPE must be a single character",
                            ));
                        }
                        Some(ch)
                    }
                    Some(other) => {
                        return Err(VartaError::type_error(format!(
                            "LIKE ESCAPE expects String, got {:?}",
                            other.field_type()
                        )));
                    }
                },
                None => None,
            };
            let (Some(v), Some(p)) = (val_opt, pat_opt) else {
                return Ok(TruthValue::Unknown);
            };
            if matches!(v, Value::Null) || matches!(p, Value::Null) {
                return Ok(TruthValue::Unknown);
            }
            let (Value::String(text), Value::String(pat)) = (v, p) else {
                return Err(VartaError::type_error(
                    "LIKE / ILIKE operands must be String",
                ));
            };
            let matched = like_match(&text, &pat, esc_opt, *case_insensitive);
            let out = if *negated { !matched } else { matched };
            Ok(if out {
                TruthValue::True
            } else {
                TruthValue::False
            })
        }
        BoundExpr::IsDistinctFrom { lhs, rhs, negated } => {
            let l_opt = eval_value_lookup(lookup, cur_row, lhs, run_subquery)?;
            let r_opt = eval_value_lookup(lookup, cur_row, rhs, run_subquery)?;
            let l_is_null = l_opt.as_ref().is_none_or(|v| matches!(v, Value::Null));
            let r_is_null = r_opt.as_ref().is_none_or(|v| matches!(v, Value::Null));
            let distinct = match (l_is_null, r_is_null) {
                (true, true) => false,
                (true, false) | (false, true) => true,
                (false, false) => {
                    let lv = l_opt.unwrap_or(Value::Null);
                    let rv = r_opt.unwrap_or(Value::Null);
                    compare_values(&lv, Comparator::Ne, &rv, "IS DISTINCT FROM")?.is_true()
                }
            };
            let out = if *negated { !distinct } else { distinct };
            Ok(if out {
                TruthValue::True
            } else {
                TruthValue::False
            })
        }
        BoundExpr::ExistsSubquery {
            subquery_idx,
            negated,
        } => {
            let rows = run_subquery(*subquery_idx, cur_row)?;
            let exists = !rows.is_empty();
            let out = if *negated { !exists } else { exists };
            Ok(if out {
                TruthValue::True
            } else {
                TruthValue::False
            })
        }
        BoundExpr::InSubquery {
            expr,
            subquery_idx,
            negated,
        } => {
            let lhs_opt = eval_value_lookup(lookup, cur_row, expr, run_subquery)?;
            let rows = run_subquery(*subquery_idx, cur_row)?;
            let mut acc = TruthValue::False;
            for r in rows {
                if r.len() != 1 {
                    return Err(VartaError::invalid_query(
                        "IN subquery must return exactly 1 column",
                    ));
                }
                let rhs_opt = r.values().next().cloned();
                let item_truth = match (&lhs_opt, &rhs_opt) {
                    (None, _) | (_, None) => TruthValue::Unknown,
                    (Some(Value::Null), _) | (_, Some(Value::Null)) => TruthValue::Unknown,
                    (Some(lv), Some(rv)) => compare_values(lv, Comparator::Eq, rv, "IN subquery")?,
                };
                acc = acc.or(item_truth);
                if acc == TruthValue::True {
                    break;
                }
            }
            Ok(if *negated { acc.not() } else { acc })
        }
    }
}

fn like_match(text: &str, pattern: &str, escape: Option<char>, case_insensitive: bool) -> bool {
    let t: Vec<char> = if case_insensitive {
        text.to_lowercase().chars().collect()
    } else {
        text.chars().collect()
    };
    let p_raw: Vec<char> = if case_insensitive {
        pattern.to_lowercase().chars().collect()
    } else {
        pattern.chars().collect()
    };

    #[derive(Clone, Copy)]
    enum PatTok {
        Literal(char),
        AnyOne,
        AnyMany,
    }
    let mut toks = Vec::with_capacity(p_raw.len());
    let mut i = 0;
    while i < p_raw.len() {
        let c = p_raw[i];
        if Some(c) == escape && i + 1 < p_raw.len() {
            toks.push(PatTok::Literal(p_raw[i + 1]));
            i += 2;
            continue;
        }
        match c {
            '%' => {
                if !matches!(toks.last(), Some(PatTok::AnyMany)) {
                    toks.push(PatTok::AnyMany);
                }
            }
            '_' => toks.push(PatTok::AnyOne),
            other => toks.push(PatTok::Literal(other)),
        }
        i += 1;
    }

    let mut dp = vec![false; t.len() + 1];
    dp[0] = true;
    for tok in toks {
        let mut next = vec![false; t.len() + 1];
        match tok {
            PatTok::AnyMany => {
                let mut seen = false;
                for j in 0..=t.len() {
                    if dp[j] {
                        seen = true;
                    }
                    next[j] = seen;
                }
            }
            PatTok::AnyOne => {
                next[1..=t.len()].copy_from_slice(&dp[..t.len()]);
            }
            PatTok::Literal(ch) => {
                for j in 1..=t.len() {
                    if dp[j - 1] && t[j - 1] == ch {
                        next[j] = true;
                    }
                }
            }
        }
        dp = next;
    }
    dp[t.len()]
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
        (Value::JsonNull, Value::JsonNull) => match op {
            Comparator::Eq => true,
            Comparator::Ne => false,
            _ => {
                return Err(VartaError::type_error(
                    "ordering comparisons (<, <=, >, >=) are not supported on JSON null values",
                ));
            }
        },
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
    cur_row: Option<&BTreeMap<String, Value>>,
    expr: &BoundValueExpr,
    run_subquery: SubqueryRunner<'_>,
) -> Result<Option<Value>> {
    match expr {
        BoundValueExpr::Literal(v) => Ok(Some(v.clone())),
        BoundValueExpr::Field(path) => Ok(lookup(path)),
        BoundValueExpr::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let val =
                    eval_value_lookup(lookup, cur_row, item, run_subquery)?.unwrap_or(Value::Null);
                out.push(val);
            }
            Ok(Some(Value::Array(out)))
        }
        BoundValueExpr::Object(map) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                if let Some(val) = eval_value_lookup(lookup, cur_row, v, run_subquery)? {
                    out.insert(k.clone(), val);
                }
            }
            Ok(Some(Value::Object(out)))
        }
        BoundValueExpr::UnaryNeg(inner) => {
            match eval_value_lookup(lookup, cur_row, inner, run_subquery)? {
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
            }
        }
        BoundValueExpr::Binary { op, lhs, rhs } => {
            let l_opt = eval_value_lookup(lookup, cur_row, lhs, run_subquery)?;
            let r_opt = eval_value_lookup(lookup, cur_row, rhs, run_subquery)?;
            let (Some(lv), Some(rv)) = (l_opt, r_opt) else {
                return Ok(None);
            };
            if matches!(lv, Value::Null) || matches!(rv, Value::Null) {
                return Ok(Some(Value::Null));
            }
            eval_binary(*op, lv, rv).map(Some)
        }
        BoundValueExpr::Cast { expr, target } => {
            match eval_value_lookup(lookup, cur_row, expr, run_subquery)? {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(Value::Null)),
                Some(val) => eval_cast(val, *target).map(Some),
            }
        }
        BoundValueExpr::If {
            cond,
            then_expr,
            else_expr,
        } => {
            if eval_lookup_3vl(lookup, cur_row, cond, run_subquery)?.is_true() {
                eval_value_lookup(lookup, cur_row, then_expr, run_subquery)
            } else {
                eval_value_lookup(lookup, cur_row, else_expr, run_subquery)
            }
        }
        BoundValueExpr::Call { func, args } => {
            eval_scalar_call(*func, args, lookup, cur_row, run_subquery)
        }
        BoundValueExpr::ScalarSubquery(subquery_idx) => {
            let rows = run_subquery(*subquery_idx, cur_row)?;
            if rows.is_empty() {
                return Ok(Some(Value::Null));
            }
            if rows.len() > 1 {
                return Err(VartaError::invalid_query(
                    "scalar subquery returned more than one row",
                ));
            }
            if rows[0].len() != 1 {
                return Err(VartaError::invalid_query(
                    "scalar subquery must return exactly one column",
                ));
            }
            Ok(rows[0].values().next().cloned())
        }
    }
}

fn eval_binary(op: BinaryOp, lhs: Value, rhs: Value) -> Result<Value> {
    match op {
        BinaryOp::JsonGet => return eval_json_get(lhs, rhs),
        BinaryOp::JsonGetText => return eval_json_get_text(lhs, rhs),
        BinaryOp::JsonContains => return Ok(Value::Bool(jsonb_contains(&lhs, &rhs))),
        BinaryOp::JsonKeyExists => return eval_json_key_exists(lhs, rhs),
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {}
    }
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
                BinaryOp::JsonGet
                | BinaryOp::JsonGetText
                | BinaryOp::JsonContains
                | BinaryOp::JsonKeyExists => Err(VartaError::internal(
                    "JSON operator unreachable in int math",
                )),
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
                BinaryOp::JsonGet
                | BinaryOp::JsonGetText
                | BinaryOp::JsonContains
                | BinaryOp::JsonKeyExists => {
                    return Err(VartaError::internal(
                        "JSON operator unreachable in float math",
                    ));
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
                BinaryOp::JsonGet
                | BinaryOp::JsonGetText
                | BinaryOp::JsonContains
                | BinaryOp::JsonKeyExists => {
                    return Err(VartaError::internal(
                        "JSON operator unreachable in decimal math",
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

fn eval_json_get(lhs: Value, rhs: Value) -> Result<Value> {
    match rhs {
        Value::String(key) => match lhs {
            Value::Object(mut map) => Ok(map.remove(&key).unwrap_or(Value::Null)),
            _ => Ok(Value::Null),
        },
        Value::Int(idx) => match lhs {
            Value::Array(mut items) => {
                let resolved = if idx >= 0 {
                    usize::try_from(idx).ok()
                } else {
                    usize::try_from(idx.unsigned_abs())
                        .ok()
                        .and_then(|offset| items.len().checked_sub(offset))
                };
                match resolved {
                    Some(i) if i < items.len() => Ok(items.swap_remove(i)),
                    _ => Ok(Value::Null),
                }
            }
            _ => Ok(Value::Null),
        },
        other => Err(VartaError::type_error(format!(
            "JSONB -> / ->> right operand must be text or integer, got {:?}",
            other.field_type()
        ))),
    }
}

fn eval_json_get_text(lhs: Value, rhs: Value) -> Result<Value> {
    match eval_json_get(lhs, rhs)? {
        Value::Null | Value::JsonNull => Ok(Value::Null),
        Value::String(s) => Ok(Value::String(s)),
        Value::Bool(b) => Ok(Value::String(if b { "true" } else { "false" }.to_string())),
        Value::Int(i) => Ok(Value::String(i.to_string())),
        Value::Float(f) => Ok(Value::String(f.get().to_string())),
        Value::Decimal(d) => Ok(Value::String(d.to_string())),
        Value::Timestamp(t) => Ok(Value::String(t.to_string())),
        other @ (Value::Array(_) | Value::Object(_) | Value::Bytes(_)) => {
            to_plain_json_string(&other).map(Value::String)
        }
    }
}

fn jsonb_contains(lhs: &Value, rhs: &Value) -> bool {
    match (lhs, rhs) {
        (Value::Object(l), Value::Object(r)) => r
            .iter()
            .all(|(k, rv)| l.get(k).is_some_and(|lv| jsonb_contains(lv, rv))),
        (Value::Array(l), Value::Array(r)) => {
            r.iter().all(|rv| l.iter().any(|lv| jsonb_contains(lv, rv)))
        }
        (Value::Array(l), rv)
            if matches!(
                rv,
                Value::Null
                    | Value::JsonNull
                    | Value::Bool(_)
                    | Value::Int(_)
                    | Value::Float(_)
                    | Value::String(_)
            ) =>
        {
            l.iter().any(|lv| jsonb_contains(lv, rv))
        }
        (
            Value::Int(_) | Value::Float(_) | Value::Decimal(_),
            Value::Int(_) | Value::Float(_) | Value::Decimal(_),
        ) => cmp_numeric(lhs, rhs).is_ok_and(|ord| ord == Ordering::Equal),
        (l, r) => l == r,
    }
}

fn eval_json_key_exists(lhs: Value, rhs: Value) -> Result<Value> {
    let Value::String(key) = rhs else {
        return Err(VartaError::type_error(format!(
            "JSONB ? right operand must be text, got {:?}",
            rhs.field_type()
        )));
    };
    let exists = match lhs {
        Value::Object(map) => map.contains_key(&key),
        Value::Array(items) => items
            .iter()
            .any(|it| matches!(it, Value::String(s) if s == &key)),
        Value::String(s) => s == key,
        _ => false,
    };
    Ok(Value::Bool(exists))
}

/// Parses a PostgreSQL text-array literal (`'{a,"b,c"}'`) or `Value::Array` of strings into path segments.
fn parse_jsonb_path(path_val: &Value) -> Result<Vec<String>> {
    match path_val {
        Value::Array(items) => items
            .iter()
            .map(|it| match it {
                Value::String(s) => Ok(s.clone()),
                other => Err(VartaError::type_error(format!(
                    "jsonb_set() path array elements must be text, got {:?}",
                    other.field_type()
                ))),
            })
            .collect(),
        Value::String(raw) => {
            let trimmed = raw.trim();
            let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
                return Err(VartaError::invalid_query(format!(
                    "malformed array literal '{raw}' in jsonb_set()"
                )));
            };
            if inner.trim().is_empty() {
                return Ok(Vec::new());
            }
            let mut out = Vec::new();
            let mut chars = inner.chars().peekable();
            loop {
                while matches!(chars.peek(), Some(c) if c.is_ascii_whitespace()) {
                    chars.next();
                }
                if chars.peek() == Some(&'"') {
                    chars.next();
                    let mut seg = String::new();
                    let mut closed = false;
                    while let Some(c) = chars.next() {
                        match c {
                            '\\' => {
                                let Some(esc) = chars.next() else {
                                    return Err(VartaError::invalid_query(
                                        "unterminated escape in jsonb_set() path literal",
                                    ));
                                };
                                seg.push(esc);
                            }
                            '"' => {
                                closed = true;
                                break;
                            }
                            _ => seg.push(c),
                        }
                    }
                    if !closed {
                        return Err(VartaError::invalid_query(
                            "unterminated quoted segment in jsonb_set() path literal",
                        ));
                    }
                    while matches!(chars.peek(), Some(c) if c.is_ascii_whitespace()) {
                        chars.next();
                    }
                    out.push(seg);
                } else {
                    let mut seg = String::new();
                    while let Some(&c) = chars.peek() {
                        if c == ',' {
                            break;
                        }
                        if c == '"' {
                            return Err(VartaError::invalid_query(
                                "unexpected quote in unquoted jsonb_set() path segment",
                            ));
                        }
                        seg.push(c);
                        chars.next();
                    }
                    let cleaned = seg.trim();
                    if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("NULL") {
                        return Err(VartaError::invalid_query(
                            "empty or NULL element in jsonb_set() path literal",
                        ));
                    }
                    out.push(cleaned.to_string());
                }
                match chars.next() {
                    None => break,
                    Some(',') => continue,
                    Some(other) => {
                        return Err(VartaError::invalid_query(format!(
                            "unexpected character '{other}' in jsonb_set() path literal"
                        )));
                    }
                }
            }
            Ok(out)
        }
        other => Err(VartaError::type_error(format!(
            "jsonb_set() path argument must be a text array or PG array literal, got {:?}",
            other.field_type()
        ))),
    }
}

fn jsonb_set_at(node: &mut Value, path: &[String], new_value: Value, create_if_missing: bool) {
    let Some((seg, rest)) = path.split_first() else {
        return;
    };
    let is_last = rest.is_empty();
    match node {
        Value::Object(map) => {
            if is_last {
                if map.contains_key(seg) || create_if_missing {
                    map.insert(seg.clone(), new_value);
                }
            } else if let Some(child) = map.get_mut(seg) {
                jsonb_set_at(child, rest, new_value, create_if_missing);
            }
        }
        Value::Array(items) => {
            let Ok(idx) = seg.parse::<i64>() else {
                return;
            };
            let len_i64 = items.len() as i64;
            let resolved = if idx >= 0 { idx } else { len_i64 + idx };
            if is_last {
                if resolved >= 0 && (resolved as usize) < items.len() {
                    items[resolved as usize] = new_value;
                } else if create_if_missing {
                    if resolved < 0 {
                        items.insert(0, new_value);
                    } else {
                        items.push(new_value);
                    }
                }
            } else if resolved >= 0 && (resolved as usize) < items.len() {
                jsonb_set_at(
                    &mut items[resolved as usize],
                    rest,
                    new_value,
                    create_if_missing,
                );
            }
        }
        _ => {}
    }
}

/// Evaluates PostgreSQL `jsonb_set(target, path, new_value [, create_if_missing])` under `limits`.
pub fn eval_jsonb_set_with_limits(
    mut target: Value,
    path_val: Value,
    new_value: Value,
    create_if_missing: bool,
    limits: &Limits,
) -> Result<Value> {
    let path = parse_jsonb_path(&path_val)?;
    if !path.is_empty() {
        jsonb_set_at(&mut target, &path, new_value, create_if_missing);
    }
    target.validate(limits)?;
    Ok(target)
}

fn eval_cast(val: Value, target: CastType) -> Result<Value> {
    eval_cast_with_limits(val, target, &Limits::default())
}

/// Evaluates an explicit cast under caller-supplied structural [`Limits`].
pub fn eval_cast_with_limits(val: Value, target: CastType, limits: &Limits) -> Result<Value> {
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
            Value::Bytes(b) => {
                let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
                Ok(Value::String(format!("hex:{hex}")))
            }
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
        CastType::Date => match val {
            Value::String(s) => {
                let d = Date::parse_iso(&s)?;
                Timestamp::parse_rfc3339(&format!("{d}T00:00:00Z")).map(Value::Timestamp)
            }
            Value::Timestamp(ts) => {
                let s = ts.to_string();
                let date_part = s.get(..10).unwrap_or(&s);
                let d = Date::parse_iso(date_part)?;
                Timestamp::parse_rfc3339(&format!("{d}T00:00:00Z")).map(Value::Timestamp)
            }
            other => Err(VartaError::type_error(format!(
                "cannot cast {:?} to date",
                other.field_type()
            ))),
        },
        CastType::Timestamp => match val {
            Value::Timestamp(t) => Ok(Value::Timestamp(t)),
            Value::String(s) => Timestamp::parse_pg_timestamp(&s).map(Value::Timestamp),
            other => Err(VartaError::type_error(format!(
                "cannot cast {:?} to timestamp",
                other.field_type()
            ))),
        },
        CastType::Bytes => match val {
            Value::Bytes(b) => Ok(Value::Bytes(b)),
            Value::String(s) => parse_prefixed_bytes(&s).map(Value::Bytes),
            other => Err(VartaError::type_error(format!(
                "cannot cast {:?} to bytes",
                other.field_type()
            ))),
        },
        CastType::Jsonb => match val {
            Value::String(s) => from_jsonb_str(&s, limits),
            Value::Null
            | Value::JsonNull
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Float(_)
            | Value::Array(_)
            | Value::Object(_) => {
                val.validate(limits)?;
                Ok(val)
            }
            other => Err(VartaError::type_error(format!(
                "cannot cast {:?} to jsonb",
                other.field_type()
            ))),
        },
        CastType::Uuid => match val {
            Value::String(s) => normalize_uuid(&s).map(Value::String),
            other => Err(VartaError::type_error(format!(
                "cannot cast {:?} to uuid",
                other.field_type()
            ))),
        },
    }
}

fn eval_scalar_call(
    func: ScalarFunc,
    args: &[BoundValueExpr],
    lookup: &dyn Fn(&str) -> Option<Value>,
    cur_row: Option<&BTreeMap<String, Value>>,
    run_subquery: SubqueryRunner<'_>,
) -> Result<Option<Value>> {
    if func == ScalarFunc::Coalesce {
        if args.is_empty() {
            return Err(VartaError::invalid_query(
                "COALESCE expects at least 1 argument",
            ));
        }
        let mut saw_null = false;
        for a in args {
            match eval_value_lookup(lookup, cur_row, a, run_subquery)? {
                None => {}
                Some(Value::Null) => saw_null = true,
                Some(non_null) => return Ok(Some(non_null)),
            }
        }
        return Ok(if saw_null { Some(Value::Null) } else { None });
    }
    let mut evaluated = Vec::with_capacity(args.len());
    for a in args {
        evaluated.push(eval_value_lookup(lookup, cur_row, a, run_subquery)?);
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
            let (val_arg, scale_arg, mode_opt) = match evaluated.as_slice() {
                [v] => (v, Some(Value::Int(0)), None),
                [v, s] => (v, s.clone(), None),
                [v, s, m] => (v, s.clone(), m.clone()),
                _ => {
                    return Err(VartaError::invalid_query(
                        "round() expects 1 to 3 arguments",
                    ))
                }
            };
            let mode = match mode_opt {
                None => RoundingMode::HalfEven,
                Some(Value::Null) => return Ok(Some(Value::Null)),
                Some(Value::String(ref m)) => RoundingMode::parse(m)?,
                Some(_) => {
                    return Err(VartaError::type_error(
                        "round() rounding mode must be String",
                    ))
                }
            };
            match (val_arg, scale_arg) {
                (None, _) | (_, None) => Ok(None),
                (Some(Value::Null), _) | (_, Some(Value::Null)) => Ok(Some(Value::Null)),
                (Some(Value::Decimal(d)), Some(Value::Int(scale_i64))) => {
                    let scale = u8::try_from(scale_i64).map_err(|_| {
                        VartaError::numeric_overflow("round() scale must be between 0 and 38")
                    })?;
                    d.round(scale, mode).map(|r| Some(Value::Decimal(r)))
                }
                (Some(Value::Float(f)), Some(Value::Int(scale_i64))) => {
                    let s_u8 = u32::try_from(scale_i64).map_err(|_| {
                        VartaError::numeric_overflow("round() scale must be non-negative")
                    })?;
                    let factor = 10f64.powi(s_u8.min(15) as i32);
                    FiniteF64::new((f.get() * factor).round() / factor)
                        .map(|v| Some(Value::Float(v)))
                }
                (Some(Value::Int(i)), Some(Value::Int(_))) => Ok(Some(Value::Int(*i))),
                _ => Err(VartaError::type_error(
                    "round() expects numeric value and integer scale",
                )),
            }
        }
        ScalarFunc::Coalesce => unreachable!("handled above"),
        ScalarFunc::NullIf => {
            let [a, b] = evaluated.as_slice() else {
                return Err(VartaError::invalid_query("nullif() expects 2 arguments"));
            };
            match (a, b) {
                (None, _) => Ok(None),
                (Some(Value::Null), _) => Ok(Some(Value::Null)),
                (Some(av), None) | (Some(av), Some(Value::Null)) => Ok(Some(av.clone())),
                (Some(av), Some(bv)) => {
                    if compare_values(av, Comparator::Eq, bv, "nullif")?.is_true() {
                        Ok(Some(Value::Null))
                    } else {
                        Ok(Some(av.clone()))
                    }
                }
            }
        }
        ScalarFunc::Date => {
            let [arg] = evaluated.as_slice() else {
                return Err(VartaError::invalid_query("date() expects 1 argument"));
            };
            match arg {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(Value::Null)),
                Some(Value::String(s)) => {
                    let d = Date::parse_iso(s)?;
                    Timestamp::parse_rfc3339(&format!("{d}T00:00:00Z"))
                        .map(|t| Some(Value::Timestamp(t)))
                }
                Some(other) => Err(VartaError::type_error(format!(
                    "date() expects String, got {:?}",
                    other.field_type()
                ))),
            }
        }
        ScalarFunc::Timestamp => {
            let [arg] = evaluated.as_slice() else {
                return Err(VartaError::invalid_query("timestamp() expects 1 argument"));
            };
            match arg {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(Value::Null)),
                Some(Value::Timestamp(t)) => Ok(Some(Value::Timestamp(*t))),
                Some(Value::String(s)) => {
                    Timestamp::parse_pg_timestamp(s).map(|t| Some(Value::Timestamp(t)))
                }
                Some(other) => Err(VartaError::type_error(format!(
                    "timestamp() expects String or Timestamp, got {:?}",
                    other.field_type()
                ))),
            }
        }
        ScalarFunc::GenRandomUuid => {
            if !evaluated.is_empty() {
                return Err(VartaError::invalid_query(
                    "gen_random_uuid() expects 0 arguments",
                ));
            }
            Ok(Some(Value::String(generate_uuid_v4())))
        }
        ScalarFunc::JsonbSet => {
            if evaluated.len() != 3 && evaluated.len() != 4 {
                return Err(VartaError::invalid_query(
                    "jsonb_set() expects 3 or 4 arguments",
                ));
            }
            if evaluated.iter().any(Option::is_none) {
                return Ok(None);
            }
            if evaluated.iter().any(|v| matches!(v, Some(Value::Null))) {
                return Ok(Some(Value::Null));
            }
            let create_if_missing = match evaluated.get(3) {
                None => true,
                Some(Some(Value::Bool(b))) => *b,
                Some(Some(other)) => {
                    return Err(VartaError::type_error(format!(
                        "jsonb_set() create_if_missing argument must be boolean, got {:?}",
                        other.field_type()
                    )));
                }
                Some(None) => return Ok(None),
            };
            let target = evaluated[0].clone().unwrap_or(Value::Null);
            let path = evaluated[1].clone().unwrap_or(Value::Null);
            let new_val = evaluated[2].clone().unwrap_or(Value::Null);
            eval_jsonb_set_with_limits(target, path, new_val, create_if_missing, &Limits::default())
                .map(Some)
        }
        ScalarFunc::FormatType => {
            let [oid_arg, typmod_arg] = evaluated.as_slice() else {
                return Err(VartaError::invalid_query(
                    "format_type() expects 2 arguments",
                ));
            };
            let oid = match oid_arg {
                None | Some(Value::Null) => return Ok(Some(Value::Null)),
                Some(Value::Int(n)) => *n,
                Some(other) => {
                    return Err(VartaError::type_error(format!(
                        "format_type() expects integer OID as argument 1, got {:?}",
                        other.field_type()
                    )));
                }
            };
            let typmod = match typmod_arg {
                None | Some(Value::Null) => -1,
                Some(Value::Int(n)) => *n,
                Some(other) => {
                    return Err(VartaError::type_error(format!(
                        "format_type() expects integer typmod as argument 2, got {:?}",
                        other.field_type()
                    )));
                }
            };
            let formatted = match oid {
                16 => "boolean".to_string(),
                17 => "bytea".to_string(),
                20 => "bigint".to_string(),
                21 => "smallint".to_string(),
                23 => "integer".to_string(),
                25 => "text".to_string(),
                700 => "real".to_string(),
                701 => "double precision".to_string(),
                1009 => "text[]".to_string(),
                1042 => {
                    if typmod >= 4 {
                        format!("character({})", typmod - 4)
                    } else {
                        "character".to_string()
                    }
                }
                1043 => {
                    if typmod >= 4 {
                        format!("character varying({})", typmod - 4)
                    } else {
                        "character varying".to_string()
                    }
                }
                1082 => "date".to_string(),
                1114 => "timestamp without time zone".to_string(),
                1184 => "timestamp with time zone".to_string(),
                1700 => "numeric".to_string(),
                2950 => "uuid".to_string(),
                3802 => "jsonb".to_string(),
                _ => "???".to_string(),
            };
            Ok(Some(Value::String(formatted)))
        }
    }
}

/// Evaluates a [`BoundExpr`] for a `WHERE` filter (retains `TruthValue::True` only).
pub fn eval_expr(doc: &Document, expr: &BoundExpr) -> Result<bool> {
    Ok(eval_expr_3vl(doc, expr)?.is_true())
}
