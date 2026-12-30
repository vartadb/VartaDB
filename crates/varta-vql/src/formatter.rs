//! Canonical VartaQL v0.4 AST formatter (`LS03`, deterministic roundtrip).

use std::collections::BTreeMap;

use varta_types::Value;

use crate::ast::{
    AggFunc, AggSpec, BinaryOp, CastType, Comparator, EnsureTarget, Expr, JoinSpec, JoinType,
    LimitSpec, PipelineStage, ProjectionItem, QueryStmt, ScalarFunc, SortSpec, Statement,
    ValueExpr,
};

const HARD_RESERVED_KEYWORDS: &[&str] = &[
    "create",
    "collection",
    "index",
    "begin",
    "commit",
    "rollback",
    "explain",
    "drop",
    "or",
    "and",
    "not",
    "is_null",
    "is_missing",
    "asc",
    "desc",
    "true",
    "false",
    "null",
];

/// Formats a parsed [`Statement`] into canonical VartaQL v0.4 syntax.
///
/// Always emits canonical stage names (`.take`, `.group`, `.aggregate`) and
/// backtick-escapes identifiers only when required.
pub fn format_statement(stmt: &Statement) -> String {
    match stmt {
        Statement::CreateCollection { collection } => {
            format!("create collection {}", format_ident(collection))
        }
        Statement::DropCollection {
            collection,
            if_exists,
        } => {
            if *if_exists {
                format!("drop collection if exists {}", format_ident(collection))
            } else {
                format!("drop collection {}", format_ident(collection))
            }
        }
        Statement::CreateIndex { collection, field } => {
            format!(
                "create index {}.{}",
                format_ident(collection),
                format_ident(field)
            )
        }
        Statement::Insert { collection, object } => {
            format!(
                "{}.insert({})",
                format_ident(collection),
                format_object(object)
            )
        }
        Statement::Get { collection, id } => {
            format!(
                "{}.get({})",
                format_ident(collection),
                format_value_expr(id)
            )
        }
        Statement::Query(query) => format_query(query),
        Statement::Update {
            collection,
            target_id,
            filter,
            sort,
            limit,
            patch,
        } => {
            let mut out = format_ident(collection);
            if let Some(ref id_expr) = target_id {
                out.push_str(&format!(".get({})", format_value_expr(id_expr)));
            } else {
                if let Some(ref expr) = filter {
                    out.push_str(&format!(".where({})", format_expr(expr)));
                }
                if !sort.is_empty() {
                    let s: Vec<String> = sort
                        .iter()
                        .map(|k| {
                            format!(
                                "{} {}",
                                format_path(&k.field),
                                if k.desc { "desc" } else { "asc" }
                            )
                        })
                        .collect();
                    out.push_str(&format!(".sort({})", s.join(", ")));
                }
                if let Some(ref lim) = limit {
                    out.push_str(&match lim {
                        LimitSpec::Literal(n) => format!(".take({n})"),
                        LimitSpec::Param(p) => format!(".take(${p})"),
                    });
                }
            }
            out.push_str(&format!(".update({})", format_object(patch)));
            out
        }
        Statement::Delete {
            collection,
            target_id,
            filter,
            sort,
            limit,
        } => {
            let mut out = format_ident(collection);
            if let Some(ref id_expr) = target_id {
                out.push_str(&format!(".get({})", format_value_expr(id_expr)));
            } else {
                if let Some(ref expr) = filter {
                    out.push_str(&format!(".where({})", format_expr(expr)));
                }
                if !sort.is_empty() {
                    let s: Vec<String> = sort
                        .iter()
                        .map(|k| {
                            format!(
                                "{} {}",
                                format_path(&k.field),
                                if k.desc { "desc" } else { "asc" }
                            )
                        })
                        .collect();
                    out.push_str(&format!(".sort({})", s.join(", ")));
                }
                if let Some(ref lim) = limit {
                    out.push_str(&match lim {
                        LimitSpec::Literal(n) => format!(".take({n})"),
                        LimitSpec::Param(p) => format!(".take(${p})"),
                    });
                }
            }
            out.push_str(".delete()");
            out
        }
        Statement::Ensure { target, predicate } => match target {
            EnsureTarget::Get { collection, id } => format!(
                "ensure {}.get({}).({})",
                format_ident(collection),
                format_value_expr(id),
                format_expr(predicate)
            ),
            EnsureTarget::ImplicitCurrent => format!("ensure {}", format_expr(predicate)),
        },
        Statement::TransactionBlock(stmts) => {
            let mut out = String::from("transaction:\n");
            for s in stmts {
                out.push_str("    ");
                out.push_str(&format_statement(s));
                out.push('\n');
            }
            out.trim_end().to_string()
        }
        Statement::Begin => "begin".to_string(),
        Statement::Commit => "commit".to_string(),
        Statement::Rollback => "rollback".to_string(),
        Statement::Explain(inner) => format!("explain {}", format_statement(inner)),
    }
}

/// Formats a [`QueryStmt`] into canonical VartaQL v0.4 pipeline syntax.
pub fn format_query(query: &QueryStmt) -> String {
    let mut out = format_ident(&query.collection);
    if let Some(ref alias) = query.alias {
        out.push_str(" as ");
        out.push_str(&format_ident(alias));
    }
    for stage in &query.stages {
        out.push('.');
        match stage {
            PipelineStage::Where(expr) => {
                out.push_str("where(");
                out.push_str(&format_expr(expr));
                out.push(')');
            }
            PipelineStage::Join(JoinSpec {
                right_collection,
                right_alias,
                left_field,
                right_field,
                join_type,
                ..
            }) => {
                out.push_str("join(");
                out.push_str(&format_ident(right_collection));
                if let Some(ref ra) = right_alias {
                    out.push_str(" as ");
                    out.push_str(&format_ident(ra));
                }
                out.push_str(", ");
                out.push_str(&format_path(left_field));
                out.push_str(" == ");
                out.push_str(&format_path(right_field));
                match join_type {
                    JoinType::Inner => {}
                    JoinType::Left => out.push_str(", type = \"left\""),
                    JoinType::Right => out.push_str(", type = \"right\""),
                    JoinType::Full => out.push_str(", type = \"full\""),
                    JoinType::Cross => out.push_str(", type = \"cross\""),
                }
                out.push(')');
            }
            PipelineStage::GroupBy(fields) => {
                out.push_str("group(");
                let formatted: Vec<String> = fields.iter().map(|f| format_path(f)).collect();
                out.push_str(&formatted.join(", "));
                out.push(')');
            }
            PipelineStage::Agg(specs) => {
                out.push_str("aggregate(");
                let formatted: Vec<String> = specs.iter().map(format_agg_spec).collect();
                out.push_str(&formatted.join(", "));
                out.push(')');
            }
            PipelineStage::Select(items) => {
                out.push_str("select(");
                let formatted: Vec<String> = items.iter().map(format_projection_item).collect();
                out.push_str(&formatted.join(", "));
                out.push(')');
            }
            PipelineStage::Sort(specs) => {
                out.push_str("sort(");
                let formatted: Vec<String> = specs.iter().map(format_sort_spec).collect();
                out.push_str(&formatted.join(", "));
                out.push(')');
            }
            PipelineStage::Limit(LimitSpec::Literal(count)) => {
                out.push_str(&format!("take({count})"));
            }
            PipelineStage::Limit(LimitSpec::Param(name)) => {
                out.push_str(&format!("take(${name})"));
            }
            PipelineStage::Union(other) => {
                out.push_str("union(");
                out.push_str(&format_query(other));
                out.push(')');
            }
            PipelineStage::AsOf(seq) => {
                out.push_str(&format!("as_of({seq})"));
            }
        }
    }
    out
}

fn format_agg_spec(spec: &AggSpec) -> String {
    let func_name = match spec.func {
        AggFunc::Count => "count",
        AggFunc::Sum => "sum",
        AggFunc::Min => "min",
        AggFunc::Max => "max",
        AggFunc::Avg => "avg",
    };
    let arg = spec.field.as_deref().map(format_path).unwrap_or_default();
    format!("{} = {func_name}({arg})", format_ident(&spec.alias))
}

fn format_projection_item(item: &ProjectionItem) -> String {
    if let Some(ref expr) = item.expr {
        return format!(
            "{} = {}",
            format_ident(&item.output_name),
            format_value_expr(expr)
        );
    }
    if item.path == item.output_name && item.path.contains('.') {
        // Single quoted identifier containing dots (e.g., `a.b`)
        format_ident(&item.path)
    } else if item.path.rsplit('.').next() == Some(item.output_name.as_str()) {
        format_path(&item.path)
    } else {
        format!(
            "{} = {}",
            format_ident(&item.output_name),
            format_path(&item.path)
        )
    }
}

fn format_sort_spec(spec: &SortSpec) -> String {
    let dir = if spec.desc { "desc" } else { "asc" };
    format!("{} {dir}", format_path(&spec.field))
}

/// Formats a boolean predicate [`Expr`].
pub fn format_expr(expr: &Expr) -> String {
    match expr {
        Expr::BoolLiteral(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Expr::Or(parts) => parts
            .iter()
            .map(|p| match p {
                Expr::Or(_) => format!("({})", format_expr(p)),
                _ => format_expr(p),
            })
            .collect::<Vec<_>>()
            .join(" or "),
        Expr::And(parts) => parts
            .iter()
            .map(|p| match p {
                Expr::Or(_) | Expr::And(_) => format!("({})", format_expr(p)),
                _ => format_expr(p),
            })
            .collect::<Vec<_>>()
            .join(" and "),
        Expr::Not(inner) => match inner.as_ref() {
            Expr::Or(_) | Expr::And(_) => format!("not ({})", format_expr(inner)),
            _ => format!("not {}", format_expr(inner)),
        },
        Expr::Compare { field, op, value } => {
            format!(
                "{} {} {}",
                format_path(field),
                format_cmp(*op),
                format_value_expr(value)
            )
        }
        Expr::CompareExpr { lhs, op, rhs } => {
            format!(
                "{} {} {}",
                format_value_expr(lhs),
                format_cmp(*op),
                format_value_expr(rhs)
            )
        }
        Expr::Like {
            expr,
            pattern,
            escape,
            case_insensitive,
            negated,
        } => {
            let neg = if *negated { "not " } else { "" };
            let kw = if *case_insensitive { "ilike" } else { "like" };
            match escape {
                Some(esc) => format!(
                    "{} {neg}{kw} {} escape {}",
                    format_value_expr(expr),
                    format_value_expr(pattern),
                    format_value_expr(esc)
                ),
                None => format!(
                    "{} {neg}{kw} {}",
                    format_value_expr(expr),
                    format_value_expr(pattern)
                ),
            }
        }
        Expr::IsDistinctFrom { lhs, rhs, negated } => {
            let neg = if *negated { "not " } else { "" };
            format!(
                "{} is {neg}distinct from {}",
                format_value_expr(lhs),
                format_value_expr(rhs)
            )
        }
        Expr::ExistsSubquery {
            subquery_idx,
            negated,
        } => {
            let neg = if *negated { "not " } else { "" };
            format!("{neg}exists(<subquery#{subquery_idx}>)")
        }
        Expr::InSubquery {
            expr,
            subquery_idx,
            negated,
        } => {
            let neg = if *negated { "not " } else { "" };
            format!(
                "{} {neg}in (<subquery#{subquery_idx}>)",
                format_value_expr(expr)
            )
        }
        Expr::IsNull(field) => format!("is_null({})", format_path(field)),
        Expr::IsMissing(field) => format!("is_missing({})", format_path(field)),
    }
}

fn format_cmp(op: Comparator) -> &'static str {
    match op {
        Comparator::Eq => "==",
        Comparator::Ne => "!=",
        Comparator::Ge => ">=",
        Comparator::Le => "<=",
        Comparator::Gt => ">",
        Comparator::Lt => "<",
    }
}

fn value_expr_prec(val: &ValueExpr) -> u8 {
    match val {
        ValueExpr::Binary {
            op: BinaryOp::JsonContains | BinaryOp::JsonKeyExists,
            ..
        } => 0,
        ValueExpr::Binary {
            op: BinaryOp::Add | BinaryOp::Sub,
            ..
        } => 1,
        ValueExpr::Binary {
            op: BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem,
            ..
        }
        | ValueExpr::UnaryNeg(_) => 2,
        ValueExpr::Binary {
            op: BinaryOp::JsonGet | BinaryOp::JsonGetText,
            ..
        } => 3,
        _ => 4,
    }
}

/// Formats a [`ValueExpr`] literal, parameter, field, arithmetic, cast, conditional, or call.
pub fn format_value_expr(val: &ValueExpr) -> String {
    match val {
        ValueExpr::Literal(v) => format_value(v),
        ValueExpr::Param(name) => format!("${name}"),
        ValueExpr::Field(path) => format_path(path),
        ValueExpr::Array(items) => {
            let inner: Vec<String> = items.iter().map(format_value_expr).collect();
            format!("[{}]", inner.join(", "))
        }
        ValueExpr::Object(map) => format_object(map),
        ValueExpr::UnaryNeg(inner) => match inner.as_ref() {
            ValueExpr::UnaryNeg(_) | ValueExpr::Binary { .. } => {
                format!("-({})", format_value_expr(inner))
            }
            _ => format!("-{}", format_value_expr(inner)),
        },
        ValueExpr::Binary { op, lhs, rhs } => {
            let parent_prec = value_expr_prec(val);
            let lhs_s = if value_expr_prec(lhs) < parent_prec {
                format!("({})", format_value_expr(lhs))
            } else {
                format_value_expr(lhs)
            };
            let need_rhs_parens = value_expr_prec(rhs) < parent_prec
                || (value_expr_prec(rhs) == parent_prec
                    && matches!(
                        op,
                        BinaryOp::Sub
                            | BinaryOp::Div
                            | BinaryOp::Rem
                            | BinaryOp::JsonGet
                            | BinaryOp::JsonGetText
                            | BinaryOp::JsonContains
                            | BinaryOp::JsonKeyExists
                    ));
            let rhs_s = if need_rhs_parens {
                format!("({})", format_value_expr(rhs))
            } else {
                format_value_expr(rhs)
            };
            let op_s = match op {
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::Rem => "%",
                BinaryOp::JsonGet => "->",
                BinaryOp::JsonGetText => "->>",
                BinaryOp::JsonContains => "@>",
                BinaryOp::JsonKeyExists => "?",
            };
            format!("{lhs_s} {op_s} {rhs_s}")
        }
        ValueExpr::Cast { expr, target } => {
            let t = match target {
                CastType::Int => "int",
                CastType::Float => "float",
                CastType::Bool => "bool",
                CastType::String => "string",
                CastType::Decimal => "decimal",
                CastType::Date => "date",
                CastType::Timestamp => "timestamp",
                CastType::Bytes => "bytes",
                CastType::Jsonb => "jsonb",
                CastType::Uuid => "uuid",
            };
            format!("cast({} as {t})", format_value_expr(expr))
        }
        ValueExpr::If {
            cond,
            then_expr,
            else_expr,
        } => format!(
            "if({}, {}, {})",
            format_expr(cond),
            format_value_expr(then_expr),
            format_value_expr(else_expr)
        ),
        ValueExpr::Call { func, args } => {
            let fname = match func {
                ScalarFunc::Lower => "lower",
                ScalarFunc::Upper => "upper",
                ScalarFunc::Len => "len",
                ScalarFunc::Abs => "abs",
                ScalarFunc::Round => "round",
                ScalarFunc::Decimal => "decimal",
                ScalarFunc::Coalesce => "coalesce",
                ScalarFunc::NullIf => "nullif",
                ScalarFunc::Date => "date",
                ScalarFunc::Timestamp => "timestamp",
                ScalarFunc::FormatType => "format_type",
                ScalarFunc::JsonbSet => "jsonb_set",
                ScalarFunc::GenRandomUuid => "gen_random_uuid",
            };
            let rendered: Vec<String> = args.iter().map(format_value_expr).collect();
            format!("{fname}({})", rendered.join(", "))
        }
        ValueExpr::ScalarSubquery(idx) => format!("(<subquery#{idx}>)"),
    }
}

fn format_object(map: &BTreeMap<String, ValueExpr>) -> String {
    if map.is_empty() {
        return "{}".to_string();
    }
    let entries: Vec<String> = map
        .iter()
        .map(|(k, v)| format!("{}: {}", format_string(k), format_value_expr(v)))
        .collect();
    format!("{{ {} }}", entries.join(", "))
}

fn format_value(v: &Value) -> String {
    match v {
        Value::Null | Value::JsonNull => "null".to_string(),
        Value::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Value::Int(i) => i.to_string(),
        Value::Float(f) => {
            let s = f.get().to_string();
            if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                format!("{s}.0")
            } else {
                s
            }
        }
        Value::Decimal(d) => format!("{{ \"$decimal\": {} }}", format_string(&d.to_string())),
        Value::Timestamp(ts) => format!("{{ \"$timestamp\": {} }}", ts.as_nanos()),
        Value::String(s) => format_string(s),
        Value::Bytes(bytes) => {
            let mut hex = String::with_capacity(bytes.len() * 2 + 4);
            hex.push_str("hex:");
            for b in bytes {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{b:02x}");
            }
            format!("{{ \"$bytes\": {} }}", format_string(&hex))
        }
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(format_value).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            if map.is_empty() {
                return "{}".to_string();
            }
            let entries: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", format_string(k), format_value(v)))
                .collect();
            format!("{{ {} }}", entries.join(", "))
        }
    }
}

fn format_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Formats an identifier: emits it bare when valid and non-reserved, or wraps it in backticks.
pub fn format_ident(name: &str) -> String {
    let mut bytes = name.as_bytes().iter().copied();
    let is_simple_ascii = bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !HARD_RESERVED_KEYWORDS.contains(&name);

    if is_simple_ascii {
        name.to_string()
    } else {
        let escaped = name.replace('`', "``");
        format!("`{escaped}`")
    }
}

/// Formats a dotted field path (`a.b.c`) formatting each segment via [`format_ident`].
pub fn format_path(path: &str) -> String {
    path.split('.')
        .map(format_ident)
        .collect::<Vec<_>>()
        .join(".")
}
