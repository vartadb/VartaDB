//! SQL S1 and scoped S2 dialect frontend lowering into `varta-ir` (`S03`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use varta_catalog::{
    CollectionSchema, CompositeForeignKey, FieldConstraint, FieldDef, IdentityDialect, IdentitySpec,
};
use varta_ir::{
    IrMerge, IrOrderKey, IrProjection, IrQuery, IrStage, IrStatement, JoinType, LimitSpec,
    MergeMatchedAction, MergeNotMatchedAction, MergeSource, MergeWhenClause, OnConflictPolicy,
    SemanticMode, SequenceExprKind, SetOpKind,
};
use varta_types::{
    normalize_uuid, parse_prefixed_bytes, Date, Decimal, FieldType, FiniteF64, Result, Timestamp,
    Value, VartaError,
};
use varta_vql::{
    AggFunc, AggSpec, BinaryOp, CastType, Comparator, Expr, JoinSpec, ScalarFunc, ValueExpr,
    VqlLimits,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum SqlTokenKind {
    Ident(String),
    String(String),
    Int(i64),
    Float(FiniteF64),
    Param(String),
    Comma,
    Dot,
    Star,
    Plus,
    Minus,
    Slash,
    Percent,
    LParen,
    RParen,
    Semicolon,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Arrow,
    ArrowText,
    AtGt,
    Question,
}

#[derive(Debug, Clone)]
struct SqlToken {
    kind: SqlTokenKind,
    offset: usize,
}

/// SQL dialect profile for frontend lowering into `varta-ir`.
///
/// `Native` preserves strict native SQL S1/S2 semantics (`DATE` calendar semantics,
/// `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`). Vendor dialects enable scoped compatibility
/// constructs through the same single `varta-sql -> varta-ir -> varta-core` pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SqlDialect {
    #[default]
    Native,
    Postgres,
    Oracle19c,
    SqlServer,
    Db2Luw,
    MySql,
}

/// Parses a single SQL S1/S2 statement and lowers it directly into [`IrStatement`].
///
/// Rejects stacked statements, unsupported clauses (`UnsupportedFeature`), and malformed
/// syntax (`InvalidQuery`). Never silently ignores unsupported SQL clauses.
pub fn parse_sql_to_ir(input: &str, limits: &VqlLimits) -> Result<IrStatement> {
    parse_sql_to_ir_with_dialect(input, limits, SqlDialect::Native)
}

/// Parses a single SQL statement under an explicit [`SqlDialect`] and lowers it into [`IrStatement`].
pub fn parse_sql_to_ir_with_dialect(
    input: &str,
    limits: &VqlLimits,
    dialect: SqlDialect,
) -> Result<IrStatement> {
    let tokens = tokenize_sql(input, limits)?;
    if tokens.is_empty() {
        return Err(VartaError::invalid_query("empty SQL statement"));
    }
    let mut parser = SqlParser {
        raw_input: input,
        tokens,
        pos: 0,
        limits,
        dialect,
        subqueries: Vec::new(),
        in_having: false,
        having_aggs: Vec::new(),
    };
    let stmt = parser.parse_statement(0)?;
    if parser.peek_kind() == Some(&SqlTokenKind::Semicolon) {
        parser.next();
    }
    if let Some(tok) = parser.peek() {
        return Err(VartaError::invalid_query(format!(
            "unexpected trailing token {:?} at byte {} (only one SQL statement per request)",
            tok.kind, tok.offset
        )));
    }
    Ok(stmt)
}

/// Parses a SQL `MERGE INTO ... USING ... ON ...` statement into [`IrMerge`].
pub fn parse_sql_merge_to_ir(
    input: &str,
    limits: &VqlLimits,
    dialect: SqlDialect,
) -> Result<IrMerge> {
    let tokens = tokenize_sql(input, limits)?;
    if tokens.is_empty() {
        return Err(VartaError::invalid_query("empty SQL statement"));
    }
    let mut parser = SqlParser {
        raw_input: input,
        tokens,
        pos: 0,
        limits,
        dialect,
        subqueries: Vec::new(),
        in_having: false,
        having_aggs: Vec::new(),
    };
    parser.expect_kw("MERGE")?;
    let merge = parser.parse_merge(0)?;
    if parser.peek_kind() == Some(&SqlTokenKind::Semicolon) {
        parser.next();
    }
    if let Some(tok) = parser.peek() {
        return Err(VartaError::invalid_query(format!(
            "unexpected trailing token {:?} at byte {} (only one SQL statement per request)",
            tok.kind, tok.offset
        )));
    }
    Ok(merge)
}

fn tokenize_sql(input: &str, limits: &VqlLimits) -> Result<Vec<SqlToken>> {
    if input.len() > limits.max_query_bytes {
        return Err(VartaError::resource_limit(format!(
            "SQL input exceeds max_query_bytes ({})",
            limits.max_query_bytes
        )));
    }
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut tokens = Vec::new();

    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_whitespace() {
            pos += 1;
            continue;
        }
        // `--` single-line SQL comment
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        if tokens.len() >= limits.max_tokens {
            return Err(VartaError::resource_limit(format!(
                "SQL token count exceeds max_tokens ({})",
                limits.max_tokens
            )));
        }

        let start = pos;
        let kind = match b {
            b',' => {
                pos += 1;
                SqlTokenKind::Comma
            }
            b'.' => {
                pos += 1;
                SqlTokenKind::Dot
            }
            b'*' => {
                pos += 1;
                SqlTokenKind::Star
            }
            b'+' => {
                pos += 1;
                SqlTokenKind::Plus
            }
            b'-' => {
                if bytes.get(pos + 1) == Some(&b'>') {
                    if bytes.get(pos + 2) == Some(&b'>') {
                        pos += 3;
                        SqlTokenKind::ArrowText
                    } else {
                        pos += 2;
                        SqlTokenKind::Arrow
                    }
                } else {
                    pos += 1;
                    SqlTokenKind::Minus
                }
            }
            b'@' if bytes.get(pos + 1) == Some(&b'>') => {
                pos += 2;
                SqlTokenKind::AtGt
            }
            b'?' => {
                pos += 1;
                SqlTokenKind::Question
            }
            b'/' => {
                pos += 1;
                SqlTokenKind::Slash
            }
            b'%' => {
                pos += 1;
                SqlTokenKind::Percent
            }
            b'(' => {
                pos += 1;
                SqlTokenKind::LParen
            }
            b')' => {
                pos += 1;
                SqlTokenKind::RParen
            }
            b';' => {
                pos += 1;
                SqlTokenKind::Semicolon
            }
            b'=' => {
                pos += 1;
                SqlTokenKind::Eq
            }
            b'!' if bytes.get(pos + 1) == Some(&b'=') => {
                pos += 2;
                SqlTokenKind::NotEq
            }
            b'<' => {
                if bytes.get(pos + 1) == Some(&b'>') {
                    pos += 2;
                    SqlTokenKind::NotEq
                } else if bytes.get(pos + 1) == Some(&b'=') {
                    pos += 2;
                    SqlTokenKind::LtEq
                } else {
                    pos += 1;
                    SqlTokenKind::Lt
                }
            }
            b'>' => {
                if bytes.get(pos + 1) == Some(&b'=') {
                    pos += 2;
                    SqlTokenKind::GtEq
                } else {
                    pos += 1;
                    SqlTokenKind::Gt
                }
            }
            b'$' => {
                pos += 1;
                let num_start = pos;
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
                if pos == num_start {
                    return Err(VartaError::invalid_query(format!(
                        "expected positional parameter index after '$' at byte {start}"
                    )));
                }
                SqlTokenKind::Param(input[num_start..pos].to_string())
            }
            b'\'' => {
                pos += 1;
                let mut s = String::new();
                let mut closed = false;
                while pos < input.len() {
                    let rest = &input[pos..];
                    let Some(ch) = rest.chars().next() else {
                        break;
                    };
                    pos += ch.len_utf8();
                    if ch == '\'' {
                        if input.as_bytes().get(pos) == Some(&b'\'') {
                            pos += 1;
                            s.push('\'');
                        } else {
                            closed = true;
                            break;
                        }
                    } else {
                        s.push(ch);
                    }
                }
                if !closed {
                    return Err(VartaError::invalid_query(format!(
                        "unterminated SQL string literal at byte {start}"
                    )));
                }
                SqlTokenKind::String(s)
            }
            b'"' => {
                pos += 1;
                let mut s = String::new();
                let mut closed = false;
                while pos < input.len() {
                    let rest = &input[pos..];
                    let Some(ch) = rest.chars().next() else {
                        break;
                    };
                    pos += ch.len_utf8();
                    if ch == '"' {
                        if input.as_bytes().get(pos) == Some(&b'"') {
                            pos += 1;
                            s.push('"');
                        } else {
                            closed = true;
                            break;
                        }
                    } else {
                        s.push(ch);
                    }
                }
                if !closed || s.is_empty() {
                    return Err(VartaError::invalid_query(format!(
                        "invalid or unterminated double-quoted identifier at byte {start}"
                    )));
                }
                SqlTokenKind::Ident(s)
            }
            b'0'..=b'9' => {
                let mut end = pos;
                let mut has_digit = false;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    has_digit = true;
                    end += 1;
                }
                if !has_digit {
                    return Err(VartaError::invalid_query(format!(
                        "invalid integer literal at byte {start}"
                    )));
                }
                let mut is_float = false;
                if bytes.get(end) == Some(&b'.') {
                    is_float = true;
                    end += 1;
                    while end < bytes.len() && bytes[end].is_ascii_digit() {
                        end += 1;
                    }
                }
                let raw = &input[start..end];
                pos = end;
                if is_float {
                    let f: f64 = raw.parse().map_err(|_| {
                        VartaError::invalid_query(format!("invalid float '{raw}' at byte {start}"))
                    })?;
                    SqlTokenKind::Float(FiniteF64::new(f)?)
                } else {
                    let i: i64 = raw.parse().map_err(|_| {
                        VartaError::invalid_query(format!(
                            "integer '{raw}' out of i64 range at byte {start}"
                        ))
                    })?;
                    SqlTokenKind::Int(i)
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let id_start = pos;
                pos += 1;
                while pos < bytes.len()
                    && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_')
                {
                    pos += 1;
                }
                SqlTokenKind::Ident(input[id_start..pos].to_string())
            }
            _ => {
                return Err(VartaError::invalid_query(format!(
                    "unexpected byte 0x{b:02x} in SQL at offset {start}"
                )));
            }
        };
        tokens.push(SqlToken {
            kind,
            offset: start,
        });
    }
    Ok(tokens)
}

/// Parses a standalone SQL `CHECK` boolean expression (`OD-34`).
pub fn parse_sql_check_expr(input: &str, limits: &VqlLimits) -> Result<Expr> {
    let tokens = tokenize_sql(input, limits)?;
    if tokens.is_empty() {
        return Err(VartaError::invalid_query("empty SQL CHECK expression"));
    }
    let mut parser = SqlParser {
        raw_input: input,
        tokens,
        pos: 0,
        limits,
        dialect: SqlDialect::Native,
        subqueries: Vec::new(),
        in_having: false,
        having_aggs: Vec::new(),
    };
    let expr = parser.parse_or_expr(0)?;
    if parser.peek().is_some() {
        return Err(VartaError::invalid_query(
            "unexpected trailing tokens in CHECK expression",
        ));
    }
    if expr_contains_subquery(&expr) {
        return Err(VartaError::unsupported_feature(
            "subqueries are not supported in CHECK constraints",
        ));
    }
    Ok(expr)
}

fn expr_contains_subquery(expr: &Expr) -> bool {
    match expr {
        Expr::ExistsSubquery { .. } | Expr::InSubquery { .. } => true,
        Expr::Or(parts) | Expr::And(parts) => parts.iter().any(expr_contains_subquery),
        Expr::Not(inner) => expr_contains_subquery(inner),
        Expr::Compare { value, .. } => val_contains_subquery(value),
        Expr::CompareExpr { lhs, rhs, .. } | Expr::IsDistinctFrom { lhs, rhs, .. } => {
            val_contains_subquery(lhs) || val_contains_subquery(rhs)
        }
        Expr::Like {
            expr,
            pattern,
            escape,
            ..
        } => {
            val_contains_subquery(expr)
                || val_contains_subquery(pattern)
                || escape.as_ref().is_some_and(val_contains_subquery)
        }
        Expr::BoolLiteral(_) | Expr::IsNull(_) | Expr::IsMissing(_) => false,
    }
}

fn val_contains_subquery(val: &ValueExpr) -> bool {
    match val {
        ValueExpr::ScalarSubquery(_) => true,
        ValueExpr::Array(items) | ValueExpr::Call { args: items, .. } => {
            items.iter().any(val_contains_subquery)
        }
        ValueExpr::Object(map) => map.values().any(val_contains_subquery),
        ValueExpr::UnaryNeg(inner) | ValueExpr::Cast { expr: inner, .. } => {
            val_contains_subquery(inner)
        }
        ValueExpr::Binary { lhs, rhs, .. } => {
            val_contains_subquery(lhs) || val_contains_subquery(rhs)
        }
        ValueExpr::If {
            cond,
            then_expr,
            else_expr,
        } => {
            expr_contains_subquery(cond)
                || val_contains_subquery(then_expr)
                || val_contains_subquery(else_expr)
        }
        ValueExpr::Literal(_) | ValueExpr::Param(_) | ValueExpr::Field(_) => false,
    }
}

fn contains_rownum_ref(expr: &Expr) -> bool {
    match expr {
        Expr::Compare { field, .. } => field.eq_ignore_ascii_case("ROWNUM"),
        Expr::And(parts) | Expr::Or(parts) => parts.iter().any(contains_rownum_ref),
        Expr::Not(inner) => contains_rownum_ref(inner),
        _ => false,
    }
}

/// Extracts top-level Oracle `ROWNUM <= N` / `ROWNUM < N` / `ROWNUM = 1` predicates from a `WHERE`
/// expression AST into an explicit `LIMIT` bound without string rewriting.
/// Unsupported `ROWNUM` predicates (e.g., `OR`, `>`, `>=`, `= N` for `N != 1`) fail closed.
fn extract_oracle_rownum_limit(expr: Expr) -> Result<(Option<Expr>, Option<usize>)> {
    match expr {
        Expr::Compare {
            ref field,
            op: Comparator::Le,
            value: ValueExpr::Literal(Value::Int(n)),
        } if field.eq_ignore_ascii_case("ROWNUM") => {
            if n < 0 {
                return Err(VartaError::invalid_query(
                    "ROWNUM bound must be non-negative",
                ));
            }
            let bound = usize::try_from(n)
                .map_err(|_| VartaError::resource_limit("ROWNUM bound exceeds usize"))?;
            Ok((None, Some(bound)))
        }
        Expr::Compare {
            ref field,
            op: Comparator::Lt,
            value: ValueExpr::Literal(Value::Int(n)),
        } if field.eq_ignore_ascii_case("ROWNUM") => {
            if n <= 0 {
                Ok((None, Some(0)))
            } else {
                let bound = usize::try_from(n - 1)
                    .map_err(|_| VartaError::resource_limit("ROWNUM bound exceeds usize"))?;
                Ok((None, Some(bound)))
            }
        }
        Expr::Compare {
            ref field,
            op: Comparator::Eq,
            value: ValueExpr::Literal(Value::Int(1)),
        } if field.eq_ignore_ascii_case("ROWNUM") => Ok((None, Some(1))),
        Expr::Compare { ref field, .. } if field.eq_ignore_ascii_case("ROWNUM") => {
            Err(VartaError::unsupported_feature(
                "unsupported Oracle ROWNUM predicate; only top-level ROWNUM <= N, ROWNUM < N, and ROWNUM = 1 are supported",
            ))
        }
        Expr::And(parts) => {
            let mut rest = Vec::with_capacity(parts.len());
            let mut min_limit: Option<usize> = None;
            for part in parts {
                let (rem, lim) = extract_oracle_rownum_limit(part)?;
                if let Some(l) = lim {
                    min_limit = Some(min_limit.map_or(l, |cur| cur.min(l)));
                }
                if let Some(r) = rem {
                    rest.push(r);
                }
            }
            let remaining = match rest.len() {
                0 => None,
                1 => Some(rest.remove(0)),
                _ => Some(Expr::And(rest)),
            };
            Ok((remaining, min_limit))
        }
        other if contains_rownum_ref(&other) => Err(VartaError::unsupported_feature(
            "unsupported Oracle ROWNUM predicate inside OR/NOT or nested expression",
        )),
        other => Ok((Some(other), None)),
    }
}

struct SqlParser<'a> {
    raw_input: &'a str,
    tokens: Vec<SqlToken>,
    pos: usize,
    limits: &'a VqlLimits,
    dialect: SqlDialect,
    subqueries: Vec<IrQuery>,
    in_having: bool,
    having_aggs: Vec<AggSpec>,
}

impl<'a> SqlParser<'a> {
    fn peek(&self) -> Option<&SqlToken> {
        self.tokens.get(self.pos)
    }

    fn peek_kind(&self) -> Option<&SqlTokenKind> {
        self.peek().map(|t| &t.kind)
    }

    fn next(&mut self) -> Option<&SqlToken> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn peek_kw(&self, kw: &str) -> bool {
        matches!(self.peek_kind(), Some(SqlTokenKind::Ident(s)) if s.eq_ignore_ascii_case(kw))
    }

    fn consume_kw(&mut self, kw: &str) -> bool {
        if self.peek_kw(kw) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, kw: &str) -> Result<()> {
        if self.consume_kw(kw) {
            Ok(())
        } else {
            Err(VartaError::invalid_query(format!(
                "expected SQL keyword '{kw}'"
            )))
        }
    }

    fn expect_ident(&mut self, ctx: &str) -> Result<String> {
        match self.next().cloned() {
            Some(SqlToken {
                kind: SqlTokenKind::Ident(s),
                ..
            }) => Ok(s),
            Some(tok) => Err(VartaError::invalid_query(format!(
                "expected {ctx}, found {:?} at byte {}",
                tok.kind, tok.offset
            ))),
            None => Err(VartaError::invalid_query(format!("expected {ctx}"))),
        }
    }

    fn expect_kind(&mut self, expected: &SqlTokenKind, label: &str) -> Result<()> {
        match self.next() {
            Some(tok) if &tok.kind == expected => Ok(()),
            Some(tok) => Err(VartaError::invalid_query(format!(
                "expected {label}, found {:?} at byte {}",
                tok.kind, tok.offset
            ))),
            None => Err(VartaError::invalid_query(format!("expected {label}"))),
        }
    }

    fn check_depth(&self, depth: usize) -> Result<()> {
        if depth > self.limits.max_expr_depth {
            return Err(VartaError::resource_limit(format!(
                "SQL expression depth exceeds max_expr_depth ({})",
                self.limits.max_expr_depth
            )));
        }
        Ok(())
    }

    fn parse_statement(&mut self, depth: usize) -> Result<IrStatement> {
        self.check_depth(depth)?;
        if self.consume_kw("EXPLAIN") {
            let inner = self.parse_statement(depth + 1)?;
            return Ok(IrStatement::Explain(Box::new(inner)));
        }
        if self.consume_kw("BEGIN") {
            let _ = self.consume_kw("TRANSACTION");
            return Ok(IrStatement::Begin);
        }
        if self.consume_kw("SAVEPOINT") {
            let name = self.expect_ident("savepoint name")?;
            return Ok(IrStatement::Savepoint(name));
        }
        if self.consume_kw("RELEASE") {
            let _ = self.consume_kw("SAVEPOINT");
            let name = self.expect_ident("savepoint name")?;
            return Ok(IrStatement::ReleaseSavepoint(name));
        }
        if self.consume_kw("COMMIT") {
            let _ = self.consume_kw("TRANSACTION");
            return Ok(IrStatement::Commit);
        }
        if self.consume_kw("ROLLBACK") {
            let _ = self.consume_kw("TRANSACTION");
            let _ = self.consume_kw("WORK");
            if self.consume_kw("TO") {
                let _ = self.consume_kw("SAVEPOINT");
                let name = self.expect_ident("savepoint name")?;
                return Ok(IrStatement::RollbackToSavepoint(name));
            }
            return Ok(IrStatement::Rollback);
        }
        if self.consume_kw("CREATE") {
            return self.parse_create();
        }
        if self.consume_kw("DROP") {
            return self.parse_drop();
        }
        if self.consume_kw("SHOW") {
            if self.consume_kw("BRANCHES") {
                return Ok(IrStatement::ListBranches);
            }
            if self.consume_kw("RULES") {
                return Ok(IrStatement::ListRules);
            }
            return Err(VartaError::unsupported_feature(
                "only SHOW BRANCHES and SHOW RULES are supported",
            ));
        }
        if self.consume_kw("INSERT") {
            return self.parse_insert();
        }
        if self.consume_kw("UPDATE") {
            return self.parse_update(depth);
        }
        if self.consume_kw("DELETE") {
            return self.parse_delete(depth);
        }
        if self.consume_kw("MERGE") {
            let merge = self.parse_merge(depth)?;
            return Ok(IrStatement::Merge(merge));
        }
        if self.consume_kw("WITH") {
            return self.parse_with_query(depth).map(IrStatement::Query);
        }
        if self.consume_kw("SELECT") {
            if let Some(seq_stmt) = self.try_parse_sequence_select()? {
                return Ok(seq_stmt);
            }
            return self.parse_select_setop(depth).map(IrStatement::Query);
        }
        if let Some(SqlToken {
            kind: SqlTokenKind::Ident(kw),
            ..
        }) = self.peek()
        {
            return Err(VartaError::unsupported_feature(format!(
                "unsupported SQL statement '{kw}' in S1/S2"
            )));
        }
        Err(VartaError::invalid_query("expected SQL statement"))
    }

    /// Attempts to parse a standalone sequence expression SELECT statement:
    /// - PostgreSQL: `SELECT nextval('seq')` / `SELECT currval('seq')`
    /// - Oracle 19c: `SELECT seq.NEXTVAL [FROM DUAL]` / `SELECT seq.CURRVAL [FROM DUAL]`
    /// - SQL Server / Db2 LUW: `SELECT NEXT VALUE FOR seq` / `SELECT PREVIOUS VALUE FOR seq [FROM SYSIBM.SYSDUMMY1]`
    ///
    /// Restores `self.pos` and returns `Ok(None)` if the SELECT is not a standalone sequence call.
    fn try_parse_sequence_select(&mut self) -> Result<Option<IrStatement>> {
        let saved = self.pos;

        // 1. PostgreSQL: nextval('<name>') / currval('<name>')
        let pg_kind = if self.consume_kw("NEXTVAL") {
            Some(SequenceExprKind::NextVal)
        } else if self.consume_kw("CURRVAL") {
            Some(SequenceExprKind::CurrVal)
        } else {
            None
        };
        if let Some(kind) = pg_kind {
            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                self.next();
                let raw_name = match self.next().cloned() {
                    Some(SqlToken {
                        kind: SqlTokenKind::String(s),
                        ..
                    }) => s,
                    Some(SqlToken {
                        kind: SqlTokenKind::Ident(s),
                        ..
                    }) => s,
                    Some(tok) => {
                        return Err(VartaError::invalid_query(format!(
                            "expected sequence name string literal in nextval/currval, found {:?} at byte {}",
                            tok.kind, tok.offset
                        )));
                    }
                    None => {
                        return Err(VartaError::invalid_query(
                            "expected sequence name in nextval/currval",
                        ));
                    }
                };
                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                let name = Self::strip_default_schema_prefix(&raw_name);
                let alias = self.parse_optional_seq_alias();
                self.consume_optional_dual_or_sysdummy1();
                if self.at_seq_stmt_end() {
                    return Ok(Some(IrStatement::SequenceExpr { name, kind, alias }));
                }
            }
            self.pos = saved;
            return Ok(None);
        }

        // 2. SQL Server / Db2 LUW: NEXT VALUE FOR <seq> / PREVIOUS VALUE FOR <seq>
        let for_kind = if self.peek_kw("NEXT")
            && matches!(
                self.tokens.get(self.pos + 1).map(|t| &t.kind),
                Some(SqlTokenKind::Ident(s)) if s.eq_ignore_ascii_case("VALUE")
            )
            && matches!(
                self.tokens.get(self.pos + 2).map(|t| &t.kind),
                Some(SqlTokenKind::Ident(s)) if s.eq_ignore_ascii_case("FOR")
            ) {
            Some(SequenceExprKind::NextVal)
        } else if self.peek_kw("PREVIOUS")
            && matches!(
                self.tokens.get(self.pos + 1).map(|t| &t.kind),
                Some(SqlTokenKind::Ident(s)) if s.eq_ignore_ascii_case("VALUE")
            )
            && matches!(
                self.tokens.get(self.pos + 2).map(|t| &t.kind),
                Some(SqlTokenKind::Ident(s)) if s.eq_ignore_ascii_case("FOR")
            )
        {
            Some(SequenceExprKind::CurrVal)
        } else {
            None
        };
        if let Some(kind) = for_kind {
            if kind == SequenceExprKind::CurrVal && self.dialect != SqlDialect::Db2Luw {
                return Err(VartaError::unsupported_feature(
                    "PREVIOUS VALUE FOR sequence expression is only supported in Db2Luw dialect",
                ));
            }
            self.pos += 3;
            let mut name = self.expect_ident("sequence name")?;
            if self.peek_kind() == Some(&SqlTokenKind::Dot) {
                self.next();
                let seq = self.expect_ident("sequence name")?;
                name = format!("{name}.{seq}");
            }
            let name = Self::strip_default_schema_prefix(&name);
            let alias = self.parse_optional_seq_alias();
            self.consume_optional_dual_or_sysdummy1();
            if self.at_seq_stmt_end() {
                return Ok(Some(IrStatement::SequenceExpr { name, kind, alias }));
            }
            self.pos = saved;
            return Ok(None);
        }

        // 3. Oracle 19c: <seq>.NEXTVAL / <seq>.CURRVAL [FROM DUAL]
        if let Some(SqlToken {
            kind: SqlTokenKind::Ident(first),
            ..
        }) = self.peek().cloned()
        {
            let after_first = self.pos + 1;
            if matches!(
                self.tokens.get(after_first).map(|t| &t.kind),
                Some(SqlTokenKind::Dot)
            ) {
                let mut name = first;
                let mut idx = after_first + 1;
                // Allow schema.seq.NEXTVAL as well as seq.NEXTVAL
                if matches!(
                    self.tokens.get(idx + 1).map(|t| &t.kind),
                    Some(SqlTokenKind::Dot)
                ) {
                    if let Some(SqlToken {
                        kind: SqlTokenKind::Ident(second),
                        ..
                    }) = self.tokens.get(idx).cloned()
                    {
                        name = format!("{name}.{second}");
                        idx += 2;
                    }
                }
                if let Some(SqlToken {
                    kind: SqlTokenKind::Ident(member),
                    ..
                }) = self.tokens.get(idx)
                {
                    let oracle_kind = if member.eq_ignore_ascii_case("NEXTVAL") {
                        Some(SequenceExprKind::NextVal)
                    } else if member.eq_ignore_ascii_case("CURRVAL") {
                        Some(SequenceExprKind::CurrVal)
                    } else {
                        None
                    };
                    if let Some(kind) = oracle_kind {
                        self.pos = idx + 1;
                        let name = Self::strip_default_schema_prefix(&name);
                        let alias = self.parse_optional_seq_alias();
                        self.consume_optional_dual_or_sysdummy1();
                        if self.at_seq_stmt_end() {
                            return Ok(Some(IrStatement::SequenceExpr { name, kind, alias }));
                        }
                    }
                }
            }
        }

        self.pos = saved;
        Ok(None)
    }

    fn strip_default_schema_prefix(raw: &str) -> String {
        if let Some((schema, seq)) = raw.split_once('.') {
            if schema.eq_ignore_ascii_case("public") {
                return seq.to_string();
            }
        }
        raw.to_string()
    }

    fn parse_optional_seq_alias(&mut self) -> Option<String> {
        if self.consume_kw("AS") {
            return match self.next().cloned() {
                Some(SqlToken {
                    kind: SqlTokenKind::Ident(a),
                    ..
                }) => Some(a),
                _ => None,
            };
        }
        if let Some(SqlToken {
            kind: SqlTokenKind::Ident(next_kw),
            ..
        }) = self.peek()
        {
            if !next_kw.eq_ignore_ascii_case("FROM") {
                let alias = next_kw.clone();
                self.pos += 1;
                return Some(alias);
            }
        }
        None
    }

    fn consume_optional_dual_or_sysdummy1(&mut self) {
        let saved = self.pos;
        if self.consume_kw("FROM") {
            if self.consume_kw("DUAL") {
                return;
            }
            if self.consume_kw("SYSIBM") && self.peek_kind() == Some(&SqlTokenKind::Dot) && {
                self.next();
                self.consume_kw("SYSDUMMY1")
            } {
                return;
            }
            self.pos = saved;
        }
    }

    fn at_seq_stmt_end(&self) -> bool {
        matches!(self.peek_kind(), None | Some(SqlTokenKind::Semicolon))
    }

    fn parse_create(&mut self) -> Result<IrStatement> {
        if self.consume_kw("TABLE") {
            let table = self.expect_ident("table name")?;
            self.expect_kind(&SqlTokenKind::LParen, "'('")?;
            let mut fields: BTreeMap<String, FieldDef> = BTreeMap::new();
            let mut constraints: BTreeMap<String, Vec<FieldConstraint>> = BTreeMap::new();
            let mut composite_foreign_keys: Vec<CompositeForeignKey> = Vec::new();
            let mut check_expressions: Vec<String> = Vec::new();
            let mut unique_indexes: Vec<(String, Vec<String>)> = Vec::new();
            let mut has_pk = false;
            loop {
                if self.consume_kw("CONSTRAINT") {
                    let _cname = self.expect_ident("constraint name")?;
                }
                if self.consume_kw("PRIMARY") {
                    self.expect_kw("KEY")?;
                    let pk_cols = self.parse_paren_ident_list("PRIMARY KEY column")?;
                    if pk_cols.is_empty() {
                        return Err(VartaError::invalid_query("PRIMARY KEY requires columns"));
                    }
                    for c in &pk_cols {
                        if c != "_id" {
                            if let Some(def) = fields.get_mut(c) {
                                def.required = true;
                                def.nullable = false;
                            }
                        }
                    }
                    if pk_cols.as_slice() != ["_id"] {
                        unique_indexes.push((format!("pk_{table}"), pk_cols));
                    }
                    has_pk = true;
                } else if self.consume_kw("UNIQUE") {
                    let uq_cols = self.parse_paren_ident_list("UNIQUE column")?;
                    if uq_cols.is_empty() {
                        return Err(VartaError::invalid_query("UNIQUE requires columns"));
                    }
                    let idx_name = format!("uq_{table}_{}", uq_cols.join("_"));
                    unique_indexes.push((idx_name, uq_cols));
                } else if self.consume_kw("FOREIGN") {
                    self.expect_kw("KEY")?;
                    let fk_cols = self.parse_paren_ident_list("FOREIGN KEY column")?;
                    self.expect_kw("REFERENCES")?;
                    let ref_table = self.expect_ident("referenced table")?;
                    let ref_cols = self.parse_paren_ident_list("referenced column")?;
                    if fk_cols.is_empty() || fk_cols.len() != ref_cols.len() {
                        return Err(VartaError::invalid_query(
                            "FOREIGN KEY column count must match REFERENCES column count",
                        ));
                    }
                    if fk_cols.len() == 1 {
                        constraints.entry(fk_cols[0].clone()).or_default().push(
                            FieldConstraint::ForeignKey {
                                target_collection: ref_table,
                                target_field: ref_cols[0].clone(),
                            },
                        );
                    } else {
                        composite_foreign_keys.push(CompositeForeignKey {
                            columns: fk_cols,
                            target_collection: ref_table,
                            target_fields: ref_cols,
                        });
                    }
                } else if self.consume_kw("CHECK") {
                    self.parse_table_or_col_check(
                        &mut constraints,
                        &mut check_expressions,
                        &fields,
                    )?;
                } else {
                    let col = self.expect_ident("column name")?;
                    let ty_kw = self.expect_ident("column type")?;
                    let mut nullable = true;
                    let mut col_identity: Option<IdentitySpec> = None;
                    let mut is_jsonb = false;
                    let mut is_uuid = false;
                    let mut default_gen_uuid = false;
                    let field_type = match ty_kw.to_ascii_uppercase().as_str() {
                        "SERIAL" | "BIGSERIAL" => {
                            nullable = false;
                            col_identity = Some(IdentitySpec {
                                dialect: IdentityDialect::Postgres,
                                always: false,
                                sequence_name: format!("{table}_{col}_seq"),
                            });
                            FieldType::Int
                        }
                        "TEXT" => FieldType::String,
                        "VARCHAR" => {
                            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                self.next();
                                let _len = self.next();
                                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                            }
                            FieldType::String
                        }
                        "VARCHAR2" | "NVARCHAR2" if self.dialect == SqlDialect::Oracle19c => {
                            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                self.next();
                                let _len = self.next();
                                let _ = self.consume_kw("BYTE") || self.consume_kw("CHAR");
                                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                            }
                            FieldType::String
                        }
                        "NVARCHAR" if self.dialect == SqlDialect::SqlServer => {
                            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                self.next();
                                let _len = self.next();
                                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                            }
                            FieldType::String
                        }
                        "BIGINT" | "INT" | "INTEGER" => FieldType::Int,
                        "DOUBLE" => {
                            let _ = self.consume_kw("PRECISION");
                            FieldType::Float
                        }
                        "FLOAT" => FieldType::Float,
                        "BOOLEAN" | "BOOL" => FieldType::Bool,
                        "BYTEA" => FieldType::Bytes,
                        "DECIMAL" | "NUMERIC" => {
                            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                self.next();
                                let _p = self.next();
                                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                                    self.next();
                                    let _s = self.next();
                                }
                                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                            }
                            FieldType::Decimal
                        }
                        "NUMBER" if self.dialect == SqlDialect::Oracle19c => {
                            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                self.next();
                                let _p = self.next();
                                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                                    self.next();
                                    let _s = self.next();
                                }
                                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                            }
                            FieldType::Decimal
                        }
                        "DECFLOAT" if self.dialect == SqlDialect::Db2Luw => {
                            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                self.next();
                                match self.next().cloned() {
                                    Some(SqlToken {
                                        kind: SqlTokenKind::Int(16 | 34),
                                        ..
                                    }) => {}
                                    _ => {
                                        return Err(VartaError::invalid_query(
                                            "DECFLOAT precision must be 16 or 34",
                                        ));
                                    }
                                }
                                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                            }
                            FieldType::Decimal
                        }
                        "DATE" | "TIMESTAMPTZ" => FieldType::Timestamp,
                        "TIMESTAMP" => {
                            if self.consume_kw("WITH") || self.consume_kw("WITHOUT") {
                                self.expect_kw("TIME")?;
                                self.expect_kw("ZONE")?;
                            }
                            FieldType::Timestamp
                        }
                        "UUID" => {
                            is_uuid = true;
                            FieldType::String
                        }
                        "DATETIME2" if self.dialect == SqlDialect::SqlServer => {
                            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                self.next();
                                let _scale = self.next();
                                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                            }
                            FieldType::Timestamp
                        }
                        "JSON" => FieldType::Object,
                        "JSONB" => {
                            is_jsonb = true;
                            FieldType::Object
                        }
                        other => {
                            return Err(VartaError::unsupported_feature(format!(
                                "unsupported SQL column type '{other}' in CREATE TABLE"
                            )));
                        }
                    };
                    loop {
                        if self.consume_kw("PRIMARY") {
                            self.expect_kw("KEY")?;
                            if col != "_id" {
                                unique_indexes
                                    .push((format!("pk_{table}_{col}"), vec![col.clone()]));
                            }
                            has_pk = true;
                            nullable = false;
                        } else if self.consume_kw("NOT") {
                            self.expect_kw("NULL")?;
                            nullable = false;
                        } else if self.consume_kw("NULL") {
                            nullable = true;
                        } else if self.consume_kw("GENERATED") {
                            if col_identity.is_some() {
                                return Err(VartaError::invalid_query(format!(
                                    "column '{col}' already has an identity/SERIAL specification"
                                )));
                            }
                            let always = if self.consume_kw("ALWAYS") {
                                true
                            } else if self.consume_kw("BY") {
                                self.expect_kw("DEFAULT")?;
                                false
                            } else {
                                return Err(VartaError::invalid_query(
                                    "expected ALWAYS or BY DEFAULT after GENERATED",
                                ));
                            };
                            self.expect_kw("AS")?;
                            self.expect_kw("IDENTITY")?;
                            // Consume optional parenthesized sequence options.
                            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                self.next();
                                while self.peek_kind() != Some(&SqlTokenKind::RParen)
                                    && self.peek_kind().is_some()
                                {
                                    self.next();
                                }
                                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                            }
                            col_identity = Some(IdentitySpec {
                                dialect: IdentityDialect::Postgres,
                                always,
                                sequence_name: format!("{table}_{col}_seq"),
                            });
                            nullable = false;
                        } else if self.dialect == SqlDialect::SqlServer
                            && self.consume_kw("IDENTITY")
                        {
                            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                self.next();
                                let _seed = self.next();
                                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                                    self.next();
                                    let _inc = self.next();
                                }
                                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                            }
                            nullable = false;
                        } else if self.consume_kw("UNIQUE") {
                            unique_indexes.push((format!("uq_{table}_{col}"), vec![col.clone()]));
                        } else if self.consume_kw("REFERENCES") {
                            let ref_table = self.expect_ident("referenced table")?;
                            let ref_cols = self.parse_paren_ident_list("referenced column")?;
                            if ref_cols.len() != 1 {
                                return Err(VartaError::unsupported_feature(
                                    "composite REFERENCES target is not supported",
                                ));
                            }
                            constraints.entry(col.clone()).or_default().push(
                                FieldConstraint::ForeignKey {
                                    target_collection: ref_table,
                                    target_field: ref_cols[0].clone(),
                                },
                            );
                        } else if self.consume_kw("DEFAULT") {
                            if self.consume_kw("GEN_RANDOM_UUID") {
                                self.expect_kind(&SqlTokenKind::LParen, "'('")?;
                                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                                if !is_uuid && field_type != FieldType::String {
                                    return Err(VartaError::type_error(format!(
                                        "DEFAULT gen_random_uuid() requires a UUID or TEXT column, got '{col}'"
                                    )));
                                }
                                default_gen_uuid = true;
                            } else {
                                return Err(VartaError::unsupported_feature(format!(
                                    "unsupported column DEFAULT expression on '{col}' (only DEFAULT gen_random_uuid() is supported)"
                                )));
                            }
                        } else if self.consume_kw("CHECK") {
                            let mut tmp_fields = fields.clone();
                            tmp_fields.insert(
                                col.clone(),
                                FieldDef::scalar(field_type, !nullable, nullable),
                            );
                            self.parse_table_or_col_check(
                                &mut constraints,
                                &mut check_expressions,
                                &tmp_fields,
                            )?;
                        } else {
                            break;
                        }
                    }
                    if col != "_id" {
                        if fields.contains_key(&col) {
                            return Err(VartaError::invalid_query(format!(
                                "duplicate column '{col}' in CREATE TABLE"
                            )));
                        }
                        let mut fd = FieldDef::scalar(field_type, !nullable, nullable);
                        if is_jsonb {
                            fd = fd.with_jsonb();
                        }
                        if is_uuid {
                            fd = fd.with_uuid();
                        }
                        if default_gen_uuid {
                            fd = fd.with_default_gen_uuid();
                        }
                        if let Some(id_spec) = col_identity {
                            fd = fd.with_identity(id_spec);
                        }
                        fields.insert(col, fd);
                    }
                }
                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                    self.next();
                } else {
                    break;
                }
            }
            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            if !has_pk {
                return Err(VartaError::invalid_query(
                    "CREATE TABLE requires a PRIMARY KEY",
                ));
            }
            return Ok(IrStatement::CreateTable {
                collection: table,
                schema: CollectionSchema {
                    version: 1,
                    fields,
                    strict: true,
                    constraints,
                    composite_foreign_keys,
                    check_expressions,
                },
                unique_indexes,
            });
        }
        let unique_index = if self.consume_kw("UNIQUE") {
            self.expect_kw("INDEX")?;
            Some(true)
        } else if self.consume_kw("INDEX") {
            Some(false)
        } else {
            None
        };
        if let Some(unique) = unique_index {
            let if_not_exists = if self.consume_kw("IF") {
                self.expect_kw("NOT")?;
                self.expect_kw("EXISTS")?;
                true
            } else {
                false
            };
            let _idx_name = self.expect_ident("index name")?;
            self.expect_kw("ON")?;
            let table = self.expect_ident("table name")?;
            self.expect_kind(&SqlTokenKind::LParen, "'('")?;
            let col = self.expect_ident("indexed column")?;
            if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                return Err(VartaError::unsupported_feature(
                    "composite CREATE INDEX is not supported in SQL S1",
                ));
            }
            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            return Ok(IrStatement::CreateIndex {
                collection: table,
                field: col,
                unique,
                if_not_exists,
            });
        }
        if self.consume_kw("BRANCH") {
            let name = self.expect_ident("branch name")?;
            let parent = if self.consume_kw("FROM") {
                Some(self.expect_ident("parent branch")?)
            } else {
                None
            };
            return Ok(IrStatement::CreateBranch { name, parent });
        }
        if self.consume_kw("RULE") {
            let name = self.expect_ident("rule name")?;
            self.expect_kw("AS")?;
            let start_tok = self.peek().ok_or_else(|| {
                VartaError::invalid_query("expected SELECT assertion after CREATE RULE ... AS")
            })?;
            let offset = start_tok.offset;
            let raw_sql = self.raw_input[offset..].trim().trim_end_matches(';').trim();
            if raw_sql.is_empty() {
                return Err(VartaError::invalid_query(
                    "expected SELECT assertion after CREATE RULE ... AS",
                ));
            }
            self.pos = self.tokens.len();
            return Ok(IrStatement::CreateRule {
                name,
                assertion_sql: raw_sql.to_string(),
            });
        }
        if self.consume_kw("SEQUENCE") {
            let if_not_exists = if self.consume_kw("IF") {
                self.expect_kw("NOT")?;
                self.expect_kw("EXISTS")?;
                true
            } else {
                false
            };
            let name = self.expect_ident("sequence name")?;
            let mut start = None;
            let mut increment: i64 = 1;
            let mut min_value = None;
            let mut max_value = None;
            let mut cycle = false;
            loop {
                if self.consume_kw("START") {
                    let _ = self.consume_kw("WITH");
                    start = Some(self.expect_signed_int("sequence START value")?);
                } else if self.consume_kw("INCREMENT") {
                    let _ = self.consume_kw("BY");
                    increment = self.expect_signed_int("sequence INCREMENT value")?;
                } else if self.consume_kw("MINVALUE") {
                    min_value = Some(self.expect_signed_int("sequence MINVALUE")?);
                } else if self.consume_kw("MAXVALUE") {
                    max_value = Some(self.expect_signed_int("sequence MAXVALUE")?);
                } else if self.consume_kw("CYCLE") {
                    cycle = true;
                } else if self.consume_kw("NOCYCLE") {
                    cycle = false;
                } else if self.consume_kw("NO") {
                    if self.consume_kw("CYCLE") {
                        cycle = false;
                    } else if self.consume_kw("MINVALUE") {
                        min_value = None;
                    } else if self.consume_kw("MAXVALUE") {
                        max_value = None;
                    } else {
                        return Err(VartaError::invalid_query(
                            "expected CYCLE, MINVALUE, or MAXVALUE after NO in CREATE SEQUENCE",
                        ));
                    }
                } else {
                    break;
                }
            }
            return Ok(IrStatement::CreateSequence {
                name,
                start,
                increment,
                min_value,
                max_value,
                cycle,
                if_not_exists,
            });
        }
        Err(VartaError::unsupported_feature(
            "only CREATE TABLE, CREATE INDEX, CREATE BRANCH, CREATE RULE, and CREATE SEQUENCE are supported in SQL S1/S2",
        ))
    }

    fn expect_signed_int(&mut self, label: &str) -> Result<i64> {
        let neg = self.peek_kind() == Some(&SqlTokenKind::Minus);
        if neg {
            self.next();
        }
        match self.next().cloned() {
            Some(SqlToken {
                kind: SqlTokenKind::Int(n),
                ..
            }) => {
                if neg {
                    n.checked_neg()
                        .ok_or_else(|| VartaError::invalid_query(format!("{label} overflows i64")))
                } else {
                    Ok(n)
                }
            }
            _ => Err(VartaError::invalid_query(format!(
                "expected integer for {label}"
            ))),
        }
    }

    fn parse_drop(&mut self) -> Result<IrStatement> {
        if self.consume_kw("TABLE") {
            let if_exists = if self.consume_kw("IF") {
                self.expect_kw("EXISTS")?;
                true
            } else {
                false
            };
            let table = self.expect_ident("table name")?;
            return Ok(IrStatement::DropCollection {
                collection: table,
                if_exists,
            });
        }
        if self.consume_kw("BRANCH") {
            let name = self.expect_ident("branch name")?;
            return Ok(IrStatement::DropBranch { name });
        }
        if self.consume_kw("RULE") {
            let if_exists = if self.consume_kw("IF") {
                self.expect_kw("EXISTS")?;
                true
            } else {
                false
            };
            let name = self.expect_ident("rule name")?;
            return Ok(IrStatement::DropRule { name, if_exists });
        }
        if self.consume_kw("SEQUENCE") {
            let if_exists = if self.consume_kw("IF") {
                self.expect_kw("EXISTS")?;
                true
            } else {
                false
            };
            let name = self.expect_ident("sequence name")?;
            return Ok(IrStatement::DropSequence { name, if_exists });
        }
        Err(VartaError::unsupported_feature(
            "only DROP TABLE [IF EXISTS] and DROP SEQUENCE [IF EXISTS] are supported in SQL",
        ))
    }

    fn parse_insert(&mut self) -> Result<IrStatement> {
        self.expect_kw("INTO")?;
        let table = self.expect_ident("table name")?;
        self.expect_kind(&SqlTokenKind::LParen, "'('")?;
        let mut cols = Vec::new();
        let mut seen_cols = BTreeSet::new();
        loop {
            let col = self.expect_ident("column name")?;
            if !seen_cols.insert(col.clone()) {
                return Err(VartaError::invalid_query(format!(
                    "duplicate column '{col}' in INSERT"
                )));
            }
            cols.push(col);
            if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        self.expect_kind(&SqlTokenKind::RParen, "')'")?;
        let output = if self.dialect == SqlDialect::SqlServer && self.consume_kw("OUTPUT") {
            let items = self.parse_sql_server_output_clause()?;
            for item in &items {
                if item.source == varta_ir::OutputSource::Deleted {
                    return Err(VartaError::invalid_query(
                        "INSERT OUTPUT cannot reference DELETED row image",
                    ));
                }
            }
            Some(items)
        } else {
            None
        };
        self.expect_kw("VALUES")?;
        let mut objects = Vec::new();
        loop {
            self.expect_kind(&SqlTokenKind::LParen, "'('")?;
            let mut vals = Vec::new();
            loop {
                vals.push(self.parse_value_expr()?);
                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                    self.next();
                } else {
                    break;
                }
            }
            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            if cols.len() != vals.len() {
                return Err(VartaError::invalid_query(format!(
                    "INSERT column count ({}) does not match VALUES count ({})",
                    cols.len(),
                    vals.len()
                )));
            }
            let mut object = BTreeMap::new();
            for (c, v) in cols.iter().cloned().zip(vals) {
                object.insert(c, v);
            }
            object.entry("_id".to_string()).or_insert_with(|| {
                ValueExpr::Literal(Value::String(uuid::Uuid::new_v4().to_string()))
            });
            objects.push(object);
            if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        let on_conflict = if self.consume_kw("ON") {
            self.expect_kw("CONFLICT")?;
            let mut target_columns = Vec::new();
            if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                self.next();
                loop {
                    target_columns.push(self.expect_ident("conflict target column")?);
                    if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                        self.next();
                    } else {
                        break;
                    }
                }
                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            }
            self.expect_kw("DO")?;
            if self.consume_kw("NOTHING") {
                Some(OnConflictPolicy::DoNothing { target_columns })
            } else if self.consume_kw("UPDATE") {
                self.expect_kw("SET")?;
                let mut assignments = Vec::new();
                loop {
                    let col = self.expect_ident("column name")?;
                    self.expect_kind(&SqlTokenKind::Eq, "'='")?;
                    let val = self.parse_sql_value_expr(0, true)?;
                    assignments.push((col, val));
                    if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                        self.next();
                    } else {
                        break;
                    }
                }
                Some(OnConflictPolicy::DoUpdate {
                    target_columns,
                    assignments,
                })
            } else {
                return Err(VartaError::invalid_query(
                    "expected NOTHING or UPDATE after ON CONFLICT ... DO",
                ));
            }
        } else {
            None
        };
        let output = if self.consume_kw("RETURNING") {
            if output.is_some() {
                return Err(VartaError::invalid_query(
                    "cannot combine OUTPUT and RETURNING in the same INSERT statement",
                ));
            }
            Some(self.parse_pg_returning_clause(varta_ir::OutputSource::Inserted)?)
        } else {
            output
        };
        let mut stmts = Vec::with_capacity(objects.len());
        for object in objects {
            stmts.push(IrStatement::Insert {
                collection: table.clone(),
                object,
                on_conflict: on_conflict.clone(),
                output: output.clone(),
            });
        }
        if stmts.len() == 1 {
            Ok(stmts.remove(0))
        } else {
            Ok(IrStatement::TransactionBlock(stmts))
        }
    }

    fn parse_update(&mut self, depth: usize) -> Result<IrStatement> {
        let table = self.expect_ident("table name")?;
        self.expect_kw("SET")?;
        let mut patch = BTreeMap::new();
        loop {
            let col = self.expect_ident("column name")?;
            self.expect_kind(&SqlTokenKind::Eq, "'='")?;
            let val = self.parse_sql_value_expr(0, true)?;
            if patch.insert(col.clone(), val).is_some() {
                return Err(VartaError::invalid_query(format!(
                    "duplicate column '{col}' in UPDATE SET"
                )));
            }
            if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        let output = if self.dialect == SqlDialect::SqlServer && self.consume_kw("OUTPUT") {
            Some(self.parse_sql_server_output_clause()?)
        } else {
            None
        };
        if !self.consume_kw("WHERE") {
            return Err(VartaError::invalid_query(
                "UPDATE requires a WHERE clause in SQL S1",
            ));
        }
        let filter = self.parse_or_expr(depth + 1)?;
        let output = if self.consume_kw("RETURNING") {
            if output.is_some() {
                return Err(VartaError::invalid_query(
                    "cannot combine OUTPUT and RETURNING in the same UPDATE statement",
                ));
            }
            Some(self.parse_pg_returning_clause(varta_ir::OutputSource::Inserted)?)
        } else {
            output
        };
        Ok(IrStatement::Update {
            collection: table,
            target_id: None,
            filter: Some(filter),
            sort: Vec::new(),
            limit: None,
            patch,
            output,
        })
    }

    fn parse_delete(&mut self, depth: usize) -> Result<IrStatement> {
        self.expect_kw("FROM")?;
        let table = self.expect_ident("table name")?;
        let output = if self.dialect == SqlDialect::SqlServer && self.consume_kw("OUTPUT") {
            let items = self.parse_sql_server_output_clause()?;
            for item in &items {
                if item.source == varta_ir::OutputSource::Inserted {
                    return Err(VartaError::invalid_query(
                        "DELETE OUTPUT cannot reference INSERTED row image",
                    ));
                }
            }
            Some(items)
        } else {
            None
        };
        if !self.consume_kw("WHERE") {
            return Err(VartaError::invalid_query(
                "DELETE requires a WHERE clause in SQL S1",
            ));
        }
        let filter = self.parse_or_expr(depth + 1)?;
        let output = if self.consume_kw("RETURNING") {
            if output.is_some() {
                return Err(VartaError::invalid_query(
                    "cannot combine OUTPUT and RETURNING in the same DELETE statement",
                ));
            }
            Some(self.parse_pg_returning_clause(varta_ir::OutputSource::Deleted)?)
        } else {
            output
        };
        Ok(IrStatement::Delete {
            collection: table,
            target_id: None,
            filter: Some(filter),
            sort: Vec::new(),
            limit: None,
            output,
        })
    }

    fn parse_pg_returning_clause(
        &mut self,
        source: varta_ir::OutputSource,
    ) -> Result<Vec<varta_ir::OutputItem>> {
        let mut items = Vec::new();
        loop {
            let column = if self.peek_kind() == Some(&SqlTokenKind::Star) {
                self.next();
                None
            } else {
                let first = self.expect_ident("RETURNING column name")?;
                // Support optional table-qualified column (e.g. tbl.id)
                let col_name = if self.peek_kind() == Some(&SqlTokenKind::Dot) {
                    self.next();
                    if self.peek_kind() == Some(&SqlTokenKind::Star) {
                        self.next();
                        None
                    } else {
                        Some(self.expect_ident("RETURNING column name")?)
                    }
                } else {
                    Some(first)
                };
                col_name
            };
            let alias = if self.consume_kw("AS") {
                Some(self.expect_ident("RETURNING column alias")?)
            } else {
                None
            };
            if self.peek_kind() == Some(&SqlTokenKind::Plus)
                || self.peek_kind() == Some(&SqlTokenKind::Minus)
                || self.peek_kind() == Some(&SqlTokenKind::Star)
                || self.peek_kind() == Some(&SqlTokenKind::Slash)
            {
                return Err(VartaError::unsupported_feature(
                    "RETURNING arbitrary expressions are not supported; use column names or *",
                ));
            }
            items.push(varta_ir::OutputItem {
                source,
                column,
                alias,
            });
            if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        Ok(items)
    }

    fn parse_sql_server_output_clause(&mut self) -> Result<Vec<varta_ir::OutputItem>> {
        let mut items = Vec::new();
        loop {
            let prefix = self.expect_ident("INSERTED or DELETED")?;
            let upper = prefix.to_ascii_uppercase();
            let source = match upper.as_str() {
                "INSERTED" => varta_ir::OutputSource::Inserted,
                "DELETED" => varta_ir::OutputSource::Deleted,
                _ => {
                    return Err(VartaError::invalid_query(format!(
                        "expected INSERTED or DELETED in OUTPUT clause, found '{prefix}'"
                    )));
                }
            };
            self.expect_kind(&SqlTokenKind::Dot, "'.'")?;
            let column = if self.peek_kind() == Some(&SqlTokenKind::Star) {
                self.next();
                None
            } else {
                Some(self.expect_ident("OUTPUT column name")?)
            };
            let alias = if self.consume_kw("AS") {
                Some(self.expect_ident("OUTPUT column alias")?)
            } else {
                None
            };
            if self.peek_kind() == Some(&SqlTokenKind::Plus)
                || self.peek_kind() == Some(&SqlTokenKind::Minus)
                || self.peek_kind() == Some(&SqlTokenKind::Star)
                || self.peek_kind() == Some(&SqlTokenKind::Slash)
            {
                return Err(VartaError::unsupported_feature(
                    "SQL Server OUTPUT arbitrary expressions are not supported; use INSERTED/DELETED column or *",
                ));
            }
            items.push(varta_ir::OutputItem {
                source,
                column,
                alias,
            });
            if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        if self.consume_kw("INTO") {
            return Err(VartaError::unsupported_feature(
                "SQL Server OUTPUT ... INTO target table/variable is not supported",
            ));
        }
        Ok(items)
    }

    fn parse_merge(&mut self, depth: usize) -> Result<IrMerge> {
        self.check_depth(depth)?;
        if self.consume_kw("TOP") {
            return Err(VartaError::unsupported_feature(
                "SQL Server MERGE TOP clause is not supported in native MERGE",
            ));
        }
        let _ = self.consume_kw("INTO");
        let target_collection = self.expect_ident("MERGE target table")?;
        let target_alias = if self.consume_kw("AS") {
            Some(self.expect_ident("MERGE target alias")?)
        } else if !self.peek_any_kw(&["USING"]) {
            self.parse_optional_table_alias()?
        } else {
            None
        };
        self.expect_kw("USING")?;
        let source = if self.peek_kind() == Some(&SqlTokenKind::LParen) {
            self.next();
            let query = self.parse_subquery(depth + 1)?;
            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            let alias = if self.consume_kw("AS") {
                Some(self.expect_ident("MERGE source alias")?)
            } else if !self.peek_any_kw(&["ON"]) {
                self.parse_optional_table_alias()?
            } else {
                None
            };
            MergeSource::Subquery {
                query: Box::new(query),
                alias,
            }
        } else {
            let mut collection = self.expect_ident("MERGE source table")?;
            if self.peek_kind() == Some(&SqlTokenKind::Dot) {
                self.next();
                let sub = self.expect_ident("MERGE source view")?;
                collection = format!(
                    "{}.{}",
                    collection.to_ascii_lowercase(),
                    sub.to_ascii_lowercase()
                );
            }
            let alias = if self.consume_kw("AS") {
                Some(self.expect_ident("MERGE source alias")?)
            } else if !self.peek_any_kw(&["ON"]) {
                self.parse_optional_table_alias()?
            } else {
                None
            };
            MergeSource::Table { collection, alias }
        };
        self.expect_kw("ON")?;
        let on_condition = self.parse_or_expr(depth + 1)?;
        let mut when_clauses = Vec::new();
        while self.consume_kw("WHEN") {
            let is_not_matched = self.consume_kw("NOT");
            self.expect_kw("MATCHED")?;
            if is_not_matched && self.consume_kw("BY") {
                if self.consume_kw("SOURCE") {
                    return Err(VartaError::unsupported_feature(
                        "WHEN NOT MATCHED BY SOURCE is not supported in native MERGE",
                    ));
                }
                self.expect_kw("TARGET")?;
            }
            let condition = if self.consume_kw("AND") {
                Some(self.parse_or_expr(depth + 1)?)
            } else {
                None
            };
            self.expect_kw("THEN")?;
            if !is_not_matched {
                let action = if self.consume_kw("UPDATE") {
                    self.expect_kw("SET")?;
                    let mut assignments = Vec::new();
                    loop {
                        let col = self.parse_dotted_name("MERGE UPDATE column")?;
                        self.expect_kind(&SqlTokenKind::Eq, "'='")?;
                        let val = self.parse_sql_value_expr(depth + 1, true)?;
                        assignments.push((col, val));
                        if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                            self.next();
                        } else {
                            break;
                        }
                    }
                    if self.consume_kw("DELETE") {
                        return Err(VartaError::unsupported_feature(
                            "Oracle MERGE UPDATE ... DELETE WHERE clause is not supported",
                        ));
                    }
                    MergeMatchedAction::Update { assignments }
                } else if self.consume_kw("DELETE") {
                    MergeMatchedAction::Delete
                } else {
                    return Err(VartaError::invalid_query(
                        "expected UPDATE SET or DELETE after WHEN MATCHED THEN",
                    ));
                };
                when_clauses.push(MergeWhenClause::Matched { condition, action });
            } else {
                self.expect_kw("INSERT")?;
                let columns = if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                    self.parse_paren_ident_list("MERGE INSERT column")?
                } else {
                    Vec::new()
                };
                self.expect_kw("VALUES")?;
                self.expect_kind(&SqlTokenKind::LParen, "'('")?;
                let mut values = Vec::new();
                loop {
                    values.push(self.parse_sql_value_expr(depth + 1, true)?);
                    if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                        self.next();
                    } else {
                        break;
                    }
                }
                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                if !columns.is_empty() && columns.len() != values.len() {
                    return Err(VartaError::invalid_query(format!(
                        "MERGE INSERT column count ({}) does not match VALUES count ({})",
                        columns.len(),
                        values.len()
                    )));
                }
                when_clauses.push(MergeWhenClause::NotMatched {
                    condition,
                    action: MergeNotMatchedAction::Insert { columns, values },
                });
            }
        }
        if when_clauses.is_empty() {
            return Err(VartaError::invalid_query(
                "MERGE requires at least one WHEN MATCHED or WHEN NOT MATCHED clause",
            ));
        }
        if self.consume_kw("OUTPUT") || self.consume_kw("RETURNING") {
            return Err(VartaError::unsupported_feature(
                "MERGE with OUTPUT or RETURNING clause is not supported",
            ));
        }
        Ok(IrMerge {
            target_collection,
            target_alias,
            source,
            on_condition,
            when_clauses,
        })
    }

    fn parse_with_query(&mut self, depth: usize) -> Result<IrQuery> {
        self.check_depth(depth)?;
        if self.consume_kw("RECURSIVE") {
            return Err(VartaError::unsupported_feature(
                "WITH RECURSIVE CTEs are not supported",
            ));
        }
        let mut ctes = Vec::new();
        loop {
            let cte_name = self.expect_ident("CTE name")?;
            self.expect_kw("AS")?;
            self.expect_kind(&SqlTokenKind::LParen, "'('")?;
            let cte_query = self.parse_subquery(depth + 1)?;
            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            ctes.push((cte_name, cte_query));
            if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        let mut body = if self.consume_kw("SELECT") {
            self.parse_select_setop(depth + 1)?
        } else {
            return Err(VartaError::invalid_query("expected SELECT after WITH CTEs"));
        };
        ctes.extend(body.ctes);
        body.ctes = ctes;
        Ok(body)
    }

    fn parse_subquery(&mut self, depth: usize) -> Result<IrQuery> {
        self.check_depth(depth)?;
        if self.consume_kw("WITH") {
            self.parse_with_query(depth + 1)
        } else if self.consume_kw("SELECT") {
            self.parse_select_setop(depth + 1)
        } else {
            Err(VartaError::invalid_query(
                "expected SELECT or WITH in subquery",
            ))
        }
    }

    fn parse_select_setop(&mut self, depth: usize) -> Result<IrQuery> {
        let mut left = self.parse_select_intersect(depth)?;
        loop {
            let op = if self.consume_kw("UNION") {
                SetOpKind::Union
            } else if self.consume_kw("EXCEPT") {
                SetOpKind::Except
            } else {
                break;
            };
            let all = if self.consume_kw("ALL") {
                true
            } else {
                let _ = self.consume_kw("DISTINCT");
                false
            };
            self.expect_kw("SELECT")?;
            let right = self.parse_select_intersect(depth + 1)?;
            left.stages.push(IrStage::SetOp {
                op,
                all,
                right: Box::new(right),
            });
        }
        Ok(left)
    }

    fn parse_select_intersect(&mut self, depth: usize) -> Result<IrQuery> {
        let mut left = self.parse_select(depth)?;
        while self.consume_kw("INTERSECT") {
            let all = if self.consume_kw("ALL") {
                true
            } else {
                let _ = self.consume_kw("DISTINCT");
                false
            };
            self.expect_kw("SELECT")?;
            let right = self.parse_select(depth + 1)?;
            left.stages.push(IrStage::SetOp {
                op: SetOpKind::Intersect,
                all,
                right: Box::new(right),
            });
        }
        Ok(left)
    }

    fn parse_select(&mut self, depth: usize) -> Result<IrQuery> {
        let saved_subqueries = std::mem::take(&mut self.subqueries);
        let saved_having_aggs = std::mem::take(&mut self.having_aggs);
        let saved_in_having = self.in_having;
        self.in_having = false;
        let res = self.parse_select_inner(depth);
        self.in_having = saved_in_having;
        let local_subqueries = std::mem::replace(&mut self.subqueries, saved_subqueries);
        self.having_aggs = saved_having_aggs;
        let mut q = res?;
        q.subqueries = local_subqueries;
        Ok(q)
    }

    fn parse_select_inner(&mut self, depth: usize) -> Result<IrQuery> {
        let distinct = self.consume_kw("DISTINCT");
        let top_limit_spec = if self.consume_kw("TOP") {
            match self.next().cloned() {
                Some(SqlToken {
                    kind: SqlTokenKind::Int(n),
                    ..
                }) if n >= 0 => Some(LimitSpec::Literal(n as usize)),
                _ => {
                    return Err(VartaError::invalid_query(
                        "TOP requires a non-negative integer literal",
                    ));
                }
            }
        } else {
            None
        };

        let mut select_all = false;
        let mut projections = Vec::new();
        let mut aggs = Vec::new();

        if self.peek_kind() == Some(&SqlTokenKind::Star) {
            self.next();
            select_all = true;
        } else {
            let mut auto_idx = 0usize;
            loop {
                let is_agg = matches!(
                    self.peek_kind(),
                    Some(SqlTokenKind::Ident(name))
                        if matches!(
                            name.to_ascii_uppercase().as_str(),
                            "COUNT" | "SUM" | "MIN" | "MAX" | "AVG"
                        )
                ) && matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(SqlTokenKind::LParen)
                );
                if is_agg {
                    let ident = self.expect_ident("aggregate function")?;
                    let func = match ident.to_ascii_uppercase().as_str() {
                        "COUNT" => AggFunc::Count,
                        "SUM" => AggFunc::Sum,
                        "MIN" => AggFunc::Min,
                        "MAX" => AggFunc::Max,
                        "AVG" => AggFunc::Avg,
                        _ => unreachable!(),
                    };
                    self.next(); // '('
                    let field = if self.peek_kind() == Some(&SqlTokenKind::Star) {
                        if func != AggFunc::Count {
                            return Err(VartaError::invalid_query("only COUNT(*) accepts '*'"));
                        }
                        self.next();
                        None
                    } else {
                        Some(self.parse_dotted_name("aggregate field")?)
                    };
                    self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                    let alias = if self.consume_kw("AS") {
                        self.expect_ident("aggregate alias")?
                    } else {
                        ident.to_ascii_lowercase()
                    };
                    projections.push(IrProjection {
                        output_name: alias.clone(),
                        path: alias.clone(),
                        expr: None,
                    });
                    aggs.push(AggSpec { alias, func, field });
                } else {
                    auto_idx += 1;
                    let lhs_val = self.parse_sql_value_expr(depth + 1, true)?;
                    let val_expr = match self.peek_kind() {
                        Some(SqlTokenKind::Eq) | Some(SqlTokenKind::NotEq) => {
                            let op = if matches!(self.peek_kind(), Some(SqlTokenKind::Eq)) {
                                Comparator::Eq
                            } else {
                                Comparator::Ne
                            };
                            self.next();
                            let rhs_val = self.parse_sql_value_expr(depth + 1, true)?;
                            ValueExpr::If {
                                cond: Box::new(Expr::CompareExpr {
                                    lhs: lhs_val,
                                    op,
                                    rhs: rhs_val,
                                }),
                                then_expr: Box::new(ValueExpr::Literal(Value::Bool(true))),
                                else_expr: Box::new(ValueExpr::Literal(Value::Bool(false))),
                            }
                        }
                        _ => lhs_val,
                    };
                    let (path, expr, default_name) = match val_expr {
                        ValueExpr::Field(p) => {
                            let def = p.rsplit('.').next().unwrap_or(&p).to_string();
                            (p, None, def)
                        }
                        other => (String::new(), Some(other), format!("expr_{auto_idx}")),
                    };
                    let output_name = if self.consume_kw("AS") {
                        self.expect_ident("column alias")?
                    } else {
                        default_name
                    };
                    projections.push(IrProjection {
                        output_name,
                        path,
                        expr,
                    });
                }

                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                    self.next();
                } else {
                    break;
                }
            }
        }

        self.expect_kw("FROM")?;
        let mut as_of_seq: Option<u64> = None;
        let (table, derived_from, alias) = if self.peek_kind() == Some(&SqlTokenKind::LParen) {
            self.next();
            let sub_q = self.parse_subquery(depth + 1)?;
            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            let al = self.parse_optional_table_alias()?;
            let name = al.clone().unwrap_or_else(|| "_derived".to_string());
            (name, Some(Box::new(sub_q)), al)
        } else {
            let mut table = self.expect_ident("table name")?;
            if self.peek_kind() == Some(&SqlTokenKind::Dot) {
                self.next();
                let view = self.expect_ident("catalog view name")?;
                if table.eq_ignore_ascii_case("INFORMATION_SCHEMA") {
                    let full_view = format!("information_schema.{}", view.to_ascii_lowercase());
                    if !matches!(
                        full_view.as_str(),
                        "information_schema.schemata"
                            | "information_schema.tables"
                            | "information_schema.columns"
                            | "information_schema.table_constraints"
                            | "information_schema.key_column_usage"
                            | "information_schema.constraint_column_usage"
                            | "information_schema.referential_constraints"
                            | "information_schema.table_privileges"
                            | "information_schema.sql_features"
                    ) {
                        return Err(VartaError::unsupported_feature(format!(
                            "unsupported INFORMATION_SCHEMA view '{full_view}'"
                        )));
                    }
                    table = full_view;
                } else if table.eq_ignore_ascii_case("PG_CATALOG") {
                    let full_view = format!("pg_catalog.{}", view.to_ascii_lowercase());
                    if !matches!(
                        full_view.as_str(),
                        "pg_catalog.pg_type"
                            | "pg_catalog.pg_namespace"
                            | "pg_catalog.pg_class"
                            | "pg_catalog.pg_attribute"
                            | "pg_catalog.pg_constraint"
                            | "pg_catalog.pg_index"
                            | "pg_catalog.pg_database"
                            | "pg_catalog.pg_proc"
                            | "pg_catalog.pg_roles"
                            | "pg_catalog.pg_description"
                    ) {
                        return Err(VartaError::unsupported_feature(format!(
                            "unsupported pg_catalog view '{full_view}'"
                        )));
                    }
                    table = full_view;
                } else if table.eq_ignore_ascii_case("SYS") && view.eq_ignore_ascii_case("DUAL") {
                    table = "sys.dual".to_string();
                } else if table.eq_ignore_ascii_case("SYS")
                    && view.eq_ignore_ascii_case("ALL_TABLES")
                {
                    table = "sys.all_tables".to_string();
                } else if table.eq_ignore_ascii_case("SYS")
                    && view.eq_ignore_ascii_case("ALL_TAB_COLUMNS")
                {
                    table = "sys.all_tab_columns".to_string();
                } else if table.eq_ignore_ascii_case("SYSCAT") {
                    let full_view = format!("syscat.{}", view.to_ascii_lowercase());
                    if !matches!(
                        full_view.as_str(),
                        "syscat.tables" | "syscat.columns" | "syscat.indexes"
                    ) {
                        return Err(VartaError::unsupported_feature(format!(
                            "unsupported SYSCAT view '{full_view}'"
                        )));
                    }
                    table = full_view;
                } else if table.eq_ignore_ascii_case("SYSIBM")
                    && view.eq_ignore_ascii_case("SYSDUMMY1")
                {
                    table = "sysibm.sysdummy1".to_string();
                } else {
                    return Err(VartaError::unsupported_feature(format!(
                        "schema-qualified table '{table}.{view}' is only supported for allowlisted catalog views"
                    )));
                }
            }
            let mut al = None;
            let is_as_of = matches!(
                (self.tokens.get(self.pos).map(|t| &t.kind), self.tokens.get(self.pos + 1).map(|t| &t.kind)),
                (Some(SqlTokenKind::Ident(a)), Some(SqlTokenKind::Ident(b)))
                    if a.eq_ignore_ascii_case("AS") && b.eq_ignore_ascii_case("OF")
            );
            if is_as_of {
                self.pos += 2;
                self.expect_kw("SYSTEM")?;
                self.expect_kw("TIME")?;
                match self.next() {
                    Some(SqlToken {
                        kind: SqlTokenKind::Int(n),
                        ..
                    }) if *n >= 0 => as_of_seq = Some(*n as u64),
                    _ => {
                        return Err(VartaError::invalid_query(
                            "expected non-negative commit sequence after AS OF SYSTEM TIME",
                        ));
                    }
                }
            } else {
                al = self.parse_optional_table_alias()?;
            }
            if al.is_none() && as_of_seq.is_some() {
                al = self.parse_optional_table_alias()?;
            }
            (table, None, al)
        };

        let mut stages = Vec::new();
        if let Some(seq) = as_of_seq {
            stages.push(IrStage::AsOf(varta_ir::AsOfSpec::Seq(seq)));
        }
        let mut prev_join_qual = alias.clone().unwrap_or_else(|| table.clone());

        // Optional S2 / SQLC04 JOIN chain (supports single or multiple JOINs natively).
        loop {
            let join_kind = if self.consume_kw("CROSS") {
                self.expect_kw("JOIN")?;
                Some(JoinType::Cross)
            } else if self.consume_kw("RIGHT") {
                let _ = self.consume_kw("OUTER");
                self.expect_kw("JOIN")?;
                Some(JoinType::Right)
            } else if self.consume_kw("FULL") {
                let _ = self.consume_kw("OUTER");
                self.expect_kw("JOIN")?;
                Some(JoinType::Full)
            } else if self.consume_kw("LEFT") {
                let _ = self.consume_kw("OUTER");
                self.expect_kw("JOIN")?;
                Some(JoinType::Left)
            } else if self.consume_kw("INNER") {
                self.expect_kw("JOIN")?;
                Some(JoinType::Inner)
            } else if self.consume_kw("JOIN") {
                Some(JoinType::Inner)
            } else {
                None
            };
            let Some(join_type) = join_kind else {
                break;
            };
            let mut right_collection = self.expect_ident("joined table")?;
            if self.peek_kind() == Some(&SqlTokenKind::Dot) {
                self.next();
                let view = self.expect_ident("catalog view name")?;
                if right_collection.eq_ignore_ascii_case("PG_CATALOG")
                    || right_collection.eq_ignore_ascii_case("INFORMATION_SCHEMA")
                {
                    right_collection = format!(
                        "{}.{}",
                        right_collection.to_ascii_lowercase(),
                        view.to_ascii_lowercase()
                    );
                } else {
                    return Err(VartaError::unsupported_feature(format!(
                        "schema-qualified joined table '{right_collection}.{view}' is only supported for INFORMATION_SCHEMA and pg_catalog"
                    )));
                }
            }
            let right_alias = self.parse_optional_table_alias()?;
            let right_qual = right_alias
                .clone()
                .unwrap_or_else(|| right_collection.clone());
            let (left_field, right_field, extra_on) = if join_type == JoinType::Cross {
                (String::new(), String::new(), None)
            } else if self.consume_kw("USING") {
                self.expect_kind(&SqlTokenKind::LParen, "'('")?;
                let mut cols = Vec::new();
                if self.peek_kind() == Some(&SqlTokenKind::RParen) {
                    return Err(VartaError::invalid_query(
                        "JOIN USING (...) requires at least one column name",
                    ));
                }
                loop {
                    cols.push(self.expect_ident("USING join column")?);
                    if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                        self.next();
                    } else {
                        break;
                    }
                }
                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                let first = cols.remove(0);
                let lf = format!("{prev_join_qual}.{first}");
                let rf = format!("{right_qual}.{first}");
                let extra = if cols.is_empty() {
                    None
                } else {
                    let cmps: Vec<Expr> = cols
                        .into_iter()
                        .map(|col| Expr::CompareExpr {
                            lhs: ValueExpr::Field(format!("{prev_join_qual}.{col}")),
                            op: Comparator::Eq,
                            rhs: ValueExpr::Field(format!("{right_qual}.{col}")),
                        })
                        .collect();
                    if cmps.len() == 1 {
                        cmps.into_iter().next()
                    } else {
                        Some(Expr::And(cmps))
                    }
                };
                (lf, rf, extra)
            } else {
                self.expect_kw("ON")?;
                let lf = self.parse_dotted_name("left join column")?;
                self.expect_kind(&SqlTokenKind::Eq, "'='")?;
                let rf = self.parse_dotted_name("right join column")?;
                let extra = if self.consume_kw("AND") {
                    Some(self.parse_and_expr(depth + 1)?)
                } else {
                    None
                };
                (lf, rf, extra)
            };
            prev_join_qual = right_qual;
            stages.push(IrStage::Join(JoinSpec {
                right_collection,
                right_alias,
                left_field,
                right_field,
                join_type,
                extra_on,
            }));
        }

        let mut rownum_limit_spec = None;
        if self.consume_kw("WHERE") {
            let filter = self.parse_or_expr(depth + 1)?;
            if self.dialect == SqlDialect::Oracle19c {
                let (remaining, limit) = extract_oracle_rownum_limit(filter)?;
                rownum_limit_spec = limit.map(LimitSpec::Literal);
                if let Some(rem) = remaining {
                    stages.push(IrStage::Filter(rem));
                }
            } else {
                stages.push(IrStage::Filter(filter));
            }
        }

        if self.consume_kw("GROUP") {
            self.expect_kw("BY")?;
            let mut group_cols = Vec::new();
            loop {
                group_cols.push(self.parse_dotted_name("GROUP BY column")?);
                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                    self.next();
                } else {
                    break;
                }
            }
            stages.push(IrStage::GroupBy(group_cols));
        }

        let having_expr = if self.consume_kw("HAVING") {
            self.in_having = true;
            let res = self.parse_or_expr(depth + 1);
            self.in_having = false;
            Some(res?)
        } else {
            None
        };

        let mut order_keys = None;
        if self.consume_kw("ORDER") {
            self.expect_kw("BY")?;
            let mut keys = Vec::new();
            loop {
                let field = self.parse_dotted_name("ORDER BY column")?;
                let descending = if self.consume_kw("DESC") {
                    true
                } else {
                    let _ = self.consume_kw("ASC");
                    false
                };
                let nulls_first = if self.consume_kw("NULLS") {
                    if self.consume_kw("FIRST") {
                        Some(true)
                    } else if self.consume_kw("LAST") {
                        Some(false)
                    } else {
                        return Err(VartaError::invalid_query(
                            "expected FIRST or LAST after NULLS",
                        ));
                    }
                } else {
                    None
                };
                keys.push(IrOrderKey {
                    field,
                    descending,
                    nulls_first,
                });
                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                    self.next();
                } else {
                    break;
                }
            }
            order_keys = Some(keys);
        }

        let mut limit_spec = match (top_limit_spec, rownum_limit_spec) {
            (Some(LimitSpec::Literal(a)), Some(LimitSpec::Literal(b))) => {
                Some(LimitSpec::Literal(a.min(b)))
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (a, _) => a,
        };
        let mut offset_spec = None;
        for _ in 0..2 {
            if limit_spec.is_none() && self.consume_kw("FETCH") {
                if !(self.consume_kw("FIRST") || self.consume_kw("NEXT")) {
                    return Err(VartaError::invalid_query(
                        "expected FIRST or NEXT after FETCH",
                    ));
                }
                let spec = match self.next().cloned() {
                    Some(SqlToken {
                        kind: SqlTokenKind::Int(n),
                        ..
                    }) if n >= 0 => LimitSpec::Literal(
                        usize::try_from(n)
                            .map_err(|_| VartaError::resource_limit("FETCH exceeds usize"))?,
                    ),
                    Some(SqlToken {
                        kind: SqlTokenKind::Param(p),
                        ..
                    }) => LimitSpec::Param(p),
                    _ => {
                        return Err(VartaError::invalid_query(
                            "FETCH FIRST/NEXT requires a non-negative integer literal or parameter",
                        ));
                    }
                };
                if !(self.consume_kw("ROWS") || self.consume_kw("ROW")) {
                    return Err(VartaError::invalid_query(
                        "expected ROW or ROWS in FETCH clause",
                    ));
                }
                self.expect_kw("ONLY")?;
                limit_spec = Some(spec);
                continue;
            }
            if limit_spec.is_none() && self.consume_kw("LIMIT") {
                let spec = match self.next().cloned() {
                    Some(SqlToken {
                        kind: SqlTokenKind::Int(n),
                        ..
                    }) if n >= 0 => LimitSpec::Literal(
                        usize::try_from(n)
                            .map_err(|_| VartaError::resource_limit("LIMIT exceeds usize"))?,
                    ),
                    Some(SqlToken {
                        kind: SqlTokenKind::String(ref s),
                        ..
                    }) if self.dialect == SqlDialect::Postgres => {
                        let trimmed = s.trim();
                        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                            return Err(VartaError::invalid_query(
                                "expected non-negative integer LIMIT",
                            ));
                        }
                        let n = trimmed
                            .parse::<usize>()
                            .map_err(|_| VartaError::resource_limit("LIMIT exceeds usize"))?;
                        LimitSpec::Literal(n)
                    }
                    Some(SqlToken {
                        kind: SqlTokenKind::Param(p),
                        ..
                    }) => LimitSpec::Param(p),
                    _ => {
                        return Err(VartaError::invalid_query(
                            "expected non-negative integer LIMIT",
                        ))
                    }
                };
                limit_spec = Some(spec);
            } else if offset_spec.is_none() && self.consume_kw("OFFSET") {
                let spec = match self.next().cloned() {
                    Some(SqlToken {
                        kind: SqlTokenKind::Int(n),
                        ..
                    }) if n >= 0 => LimitSpec::Literal(
                        usize::try_from(n)
                            .map_err(|_| VartaError::resource_limit("OFFSET exceeds usize"))?,
                    ),
                    Some(SqlToken {
                        kind: SqlTokenKind::String(ref s),
                        ..
                    }) if self.dialect == SqlDialect::Postgres => {
                        let trimmed = s.trim();
                        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                            return Err(VartaError::invalid_query(
                                "expected non-negative integer OFFSET",
                            ));
                        }
                        let n = trimmed
                            .parse::<usize>()
                            .map_err(|_| VartaError::resource_limit("OFFSET exceeds usize"))?;
                        LimitSpec::Literal(n)
                    }
                    Some(SqlToken {
                        kind: SqlTokenKind::Param(p),
                        ..
                    }) => LimitSpec::Param(p),
                    _ => {
                        return Err(VartaError::invalid_query(
                            "expected non-negative integer OFFSET",
                        ))
                    }
                };
                offset_spec = Some(spec);
                let _ = self.consume_kw("ROWS") || self.consume_kw("ROW");
            } else {
                break;
            }
        }

        if self.consume_kw("FOR") {
            let lock_mode = if self.consume_kw("UPDATE") {
                "FOR UPDATE"
            } else if self.consume_kw("SHARE") {
                "FOR SHARE"
            } else if self.consume_kw("NO") {
                self.expect_kw("KEY")?;
                self.expect_kw("UPDATE")?;
                "FOR NO KEY UPDATE"
            } else if self.consume_kw("KEY") {
                self.expect_kw("SHARE")?;
                "FOR KEY SHARE"
            } else {
                "FOR"
            };
            let wait_mode = if self.consume_kw("NOWAIT") {
                " NOWAIT"
            } else if self.consume_kw("SKIP") {
                self.expect_kw("LOCKED")?;
                " SKIP LOCKED"
            } else {
                ""
            };
            return Err(VartaError::unsupported_feature(format!(
                "row-level locking clause '{lock_mode}{wait_mode}' is not supported (see ADR-0035)"
            )));
        }
        if self.consume_kw("WINDOW") || self.consume_kw("RETURNING") {
            return Err(VartaError::unsupported_feature(
                "WINDOW and RETURNING clauses are not supported",
            ));
        }

        // Standard SQL evaluation order:
        //   Aggregate -> HAVING -> (Sort / Project) -> Distinct -> Offset -> Limit
        aggs.extend(std::mem::take(&mut self.having_aggs));
        if !aggs.is_empty() {
            stages.push(IrStage::Aggregate(aggs));
            if let Some(h) = having_expr {
                stages.push(IrStage::Filter(h));
            }
            if !select_all && !projections.is_empty() {
                stages.push(IrStage::Project(projections));
            }
            if distinct {
                stages.push(IrStage::Distinct);
            }
            if let Some(keys) = order_keys {
                stages.push(IrStage::Sort(keys));
            }
        } else {
            if let Some(h) = having_expr {
                stages.push(IrStage::Filter(h));
            }
            if !select_all && !projections.is_empty() {
                if let Some(mut keys) = order_keys {
                    for key in &mut keys {
                        if !key.field.contains('.') {
                            if let Some(proj) = projections
                                .iter()
                                .find(|p| p.output_name == key.field && !p.path.is_empty())
                            {
                                key.field = proj.path.clone();
                            }
                        }
                    }
                    stages.push(IrStage::Sort(keys));
                    stages.push(IrStage::Project(projections));
                    if distinct {
                        stages.push(IrStage::Distinct);
                    }
                } else {
                    stages.push(IrStage::Project(projections));
                    if distinct {
                        stages.push(IrStage::Distinct);
                    }
                }
            } else {
                if distinct {
                    stages.push(IrStage::Distinct);
                }
                if let Some(keys) = order_keys {
                    stages.push(IrStage::Sort(keys));
                }
            }
        }

        if let Some(spec) = offset_spec {
            stages.push(IrStage::Offset(spec));
        }
        if let Some(spec) = limit_spec {
            stages.push(IrStage::Limit(spec));
        }

        Ok(IrQuery {
            ctes: Vec::new(),
            collection: table,
            alias,
            mode: SemanticMode::Sql,
            stages,
            subqueries: Vec::new(),
            derived_from,
        })
    }

    fn parse_optional_table_alias(&mut self) -> Result<Option<String>> {
        if self.consume_kw("AS") {
            return Ok(Some(self.expect_ident("table alias")?));
        }
        if let Some(SqlToken {
            kind: SqlTokenKind::Ident(s),
            ..
        }) = self.peek().cloned()
        {
            const CLAUSE_KWS: &[&str] = &[
                "INNER",
                "LEFT",
                "RIGHT",
                "FULL",
                "CROSS",
                "JOIN",
                "ON",
                "WHERE",
                "GROUP",
                "HAVING",
                "ORDER",
                "LIMIT",
                "OFFSET",
                "FETCH",
                "UNION",
                "INTERSECT",
                "EXCEPT",
                "FOR",
                "WINDOW",
                "RETURNING",
            ];
            if !CLAUSE_KWS.iter().any(|kw| s.eq_ignore_ascii_case(kw)) {
                self.next();
                return Ok(Some(s));
            }
        }
        Ok(None)
    }

    fn parse_paren_ident_list(&mut self, ctx: &str) -> Result<Vec<String>> {
        self.expect_kind(&SqlTokenKind::LParen, "'('")?;
        let mut cols = Vec::new();
        loop {
            cols.push(self.expect_ident(ctx)?);
            if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        self.expect_kind(&SqlTokenKind::RParen, "')'")?;
        Ok(cols)
    }

    fn parse_table_or_col_check(
        &mut self,
        constraints: &mut BTreeMap<String, Vec<FieldConstraint>>,
        check_expressions: &mut Vec<String>,
        fields: &BTreeMap<String, FieldDef>,
    ) -> Result<()> {
        self.expect_kind(&SqlTokenKind::LParen, "'('")?;
        let start_off = self.peek().map_or(self.raw_input.len(), |t| t.offset);
        let expr = self.parse_or_expr(0)?;
        let end_off = self.peek().map_or(self.raw_input.len(), |t| t.offset);
        self.expect_kind(&SqlTokenKind::RParen, "')'")?;
        if expr_contains_subquery(&expr) {
            return Err(VartaError::unsupported_feature(
                "subqueries are not supported in CHECK constraints",
            ));
        }
        match self.lower_simple_check(&expr, constraints, fields) {
            Ok(()) => Ok(()),
            Err(e) if e.code == varta_types::ErrorCode::UnsupportedFeature => {
                let raw_expr = self
                    .raw_input
                    .get(start_off..end_off)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if raw_expr.is_empty() {
                    return Err(VartaError::invalid_query("empty CHECK expression"));
                }
                check_expressions.push(raw_expr);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn lower_simple_check(
        &self,
        expr: &Expr,
        constraints: &mut BTreeMap<String, Vec<FieldConstraint>>,
        fields: &BTreeMap<String, FieldDef>,
    ) -> Result<()> {
        match expr {
            Expr::And(parts) => {
                for p in parts {
                    self.lower_simple_check(p, constraints, fields)?;
                }
                Ok(())
            }
            Expr::Compare { field, op, value } => {
                let Some(def) = fields.get(field) else {
                    return Err(VartaError::invalid_query(format!(
                        "CHECK references unknown column '{field}'"
                    )));
                };
                let ValueExpr::Literal(val) = value else {
                    return Err(VartaError::unsupported_feature(
                        "CHECK constraint only supports literal bounds",
                    ));
                };
                match (def.field_type, val, op) {
                    (FieldType::Int, Value::Int(n), Comparator::Ge) => {
                        constraints.entry(field.clone()).or_default().push(
                            FieldConstraint::IntRange {
                                min: Some(*n),
                                max: None,
                            },
                        );
                        Ok(())
                    }
                    (FieldType::Int, Value::Int(n), Comparator::Gt) => {
                        let min = n.checked_add(1).ok_or_else(|| {
                            VartaError::invalid_query("CHECK lower bound overflows i64")
                        })?;
                        constraints.entry(field.clone()).or_default().push(
                            FieldConstraint::IntRange {
                                min: Some(min),
                                max: None,
                            },
                        );
                        Ok(())
                    }
                    (FieldType::Int, Value::Int(n), Comparator::Le) => {
                        constraints.entry(field.clone()).or_default().push(
                            FieldConstraint::IntRange {
                                min: None,
                                max: Some(*n),
                            },
                        );
                        Ok(())
                    }
                    (FieldType::Int, Value::Int(n), Comparator::Lt) => {
                        let max = n.checked_sub(1).ok_or_else(|| {
                            VartaError::invalid_query("CHECK upper bound underflows i64")
                        })?;
                        constraints.entry(field.clone()).or_default().push(
                            FieldConstraint::IntRange {
                                min: None,
                                max: Some(max),
                            },
                        );
                        Ok(())
                    }
                    (FieldType::Decimal, Value::Decimal(d), Comparator::Ge) => {
                        constraints.entry(field.clone()).or_default().push(
                            FieldConstraint::DecimalRange {
                                min: Some(*d),
                                max: None,
                            },
                        );
                        Ok(())
                    }
                    (FieldType::Decimal, Value::Decimal(d), Comparator::Le) => {
                        constraints.entry(field.clone()).or_default().push(
                            FieldConstraint::DecimalRange {
                                min: None,
                                max: Some(*d),
                            },
                        );
                        Ok(())
                    }
                    _ => Err(VartaError::unsupported_feature(
                        "unsupported CHECK constraint expression",
                    )),
                }
            }
            Expr::CompareExpr {
                lhs:
                    ValueExpr::Call {
                        func: ScalarFunc::Len,
                        args,
                    },
                op: Comparator::Gt,
                rhs: ValueExpr::Literal(Value::Int(0)),
            } if args.len() == 1 => {
                if let ValueExpr::Field(col) = &args[0] {
                    constraints
                        .entry(col.clone())
                        .or_default()
                        .push(FieldConstraint::NonEmptyString);
                    Ok(())
                } else {
                    Err(VartaError::unsupported_feature(
                        "unsupported CHECK constraint expression",
                    ))
                }
            }
            _ => Err(VartaError::unsupported_feature(
                "unsupported CHECK constraint expression",
            )),
        }
    }

    fn parse_dotted_name(&mut self, ctx: &str) -> Result<String> {
        let mut name = self.expect_ident(ctx)?;
        while self.peek_kind() == Some(&SqlTokenKind::Dot) {
            self.next();
            let seg = self.expect_ident("column name")?;
            name.push('.');
            name.push_str(&seg);
        }
        Ok(name)
    }

    fn parse_or_expr(&mut self, depth: usize) -> Result<Expr> {
        self.check_depth(depth)?;
        let mut parts = vec![self.parse_and_expr(depth + 1)?];
        while self.consume_kw("OR") {
            parts.push(self.parse_and_expr(depth + 1)?);
        }
        if parts.len() == 1 {
            Ok(parts.remove(0))
        } else {
            Ok(Expr::Or(parts))
        }
    }

    fn parse_and_expr(&mut self, depth: usize) -> Result<Expr> {
        self.check_depth(depth)?;
        let mut parts = vec![self.parse_atom(depth + 1)?];
        while self.consume_kw("AND") {
            parts.push(self.parse_atom(depth + 1)?);
        }
        if parts.len() == 1 {
            Ok(parts.remove(0))
        } else {
            Ok(Expr::And(parts))
        }
    }

    fn parse_atom(&mut self, depth: usize) -> Result<Expr> {
        self.check_depth(depth)?;
        if self.consume_kw("NOT") {
            let inner = self.parse_atom(depth + 1)?;
            return Ok(Expr::Not(Box::new(inner)));
        }
        if self.consume_kw("EXISTS") {
            self.expect_kind(&SqlTokenKind::LParen, "'('")?;
            let sub_q = self.parse_subquery(depth + 1)?;
            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            let idx = self.subqueries.len();
            self.subqueries.push(sub_q);
            return Ok(Expr::ExistsSubquery {
                subquery_idx: idx,
                negated: false,
            });
        }
        if self.peek_kind() == Some(&SqlTokenKind::LParen) {
            let saved = self.pos;
            self.next();
            if let Ok(inner) = self.parse_or_expr(depth + 1) {
                if self.peek_kind() == Some(&SqlTokenKind::RParen) {
                    self.next();
                    // Check if followed by arithmetic/comparison/predicate; if not, it's a boolean paren expr.
                    if !matches!(
                        self.peek_kind(),
                        Some(
                            SqlTokenKind::Eq
                                | SqlTokenKind::NotEq
                                | SqlTokenKind::Lt
                                | SqlTokenKind::LtEq
                                | SqlTokenKind::Gt
                                | SqlTokenKind::GtEq
                                | SqlTokenKind::Plus
                                | SqlTokenKind::Minus
                                | SqlTokenKind::Star
                                | SqlTokenKind::Slash
                                | SqlTokenKind::Percent
                                | SqlTokenKind::Arrow
                                | SqlTokenKind::ArrowText
                                | SqlTokenKind::AtGt
                                | SqlTokenKind::Question
                        )
                    ) && !self.peek_any_kw(&["IS", "LIKE", "ILIKE", "BETWEEN", "IN", "NOT"])
                    {
                        return Ok(inner);
                    }
                }
            }
            self.pos = saved;
        }

        let lhs = self.parse_sql_value_expr(depth + 1, true)?;
        if self.consume_kw("IS") {
            let negated = self.consume_kw("NOT");
            if self.consume_kw("DISTINCT") {
                self.expect_kw("FROM")?;
                let rhs = self.parse_sql_value_expr(depth + 1, true)?;
                return Ok(Expr::IsDistinctFrom { lhs, rhs, negated });
            }
            self.expect_kw("NULL")?;
            return match lhs {
                ValueExpr::Field(field) => {
                    // SQL IS NULL matches both present null and missing field.
                    let is_null_or_missing =
                        Expr::Or(vec![Expr::IsNull(field.clone()), Expr::IsMissing(field)]);
                    Ok(if negated {
                        Expr::Not(Box::new(is_null_or_missing))
                    } else {
                        is_null_or_missing
                    })
                }
                other => Ok(Expr::IsDistinctFrom {
                    lhs: other,
                    rhs: ValueExpr::Literal(Value::Null),
                    negated: !negated,
                }),
            };
        }

        let pred_negated = self.consume_kw("NOT");
        if self.consume_kw("LIKE") || self.consume_kw("ILIKE") {
            let case_insensitive = matches!(
                self.tokens.get(self.pos.saturating_sub(1)).map(|t| &t.kind),
                Some(SqlTokenKind::Ident(s)) if s.eq_ignore_ascii_case("ILIKE")
            );
            let pattern = self.parse_sql_value_expr(depth + 1, true)?;
            let escape = if self.consume_kw("ESCAPE") {
                Some(self.parse_sql_value_expr(depth + 1, true)?)
            } else {
                None
            };
            return Ok(Expr::Like {
                expr: lhs,
                pattern,
                escape,
                case_insensitive,
                negated: pred_negated,
            });
        }
        if self.consume_kw("BETWEEN") {
            let low = self.parse_sql_value_expr(depth + 1, true)?;
            self.expect_kw("AND")?;
            let high = self.parse_sql_value_expr(depth + 1, true)?;
            let range = Expr::And(vec![
                Self::make_compare_expr(lhs.clone(), Comparator::Ge, low),
                Self::make_compare_expr(lhs, Comparator::Le, high),
            ]);
            return Ok(if pred_negated {
                Expr::Not(Box::new(range))
            } else {
                range
            });
        }
        if self.consume_kw("IN") {
            self.expect_kind(&SqlTokenKind::LParen, "'('")?;
            if self.peek_any_kw(&["SELECT", "WITH"]) {
                let sub_q = self.parse_subquery(depth + 1)?;
                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                let idx = self.subqueries.len();
                self.subqueries.push(sub_q);
                return Ok(Expr::InSubquery {
                    expr: lhs,
                    subquery_idx: idx,
                    negated: pred_negated,
                });
            }
            let mut items = Vec::new();
            loop {
                items.push(self.parse_sql_value_expr(depth + 1, true)?);
                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                    self.next();
                } else {
                    break;
                }
            }
            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            let disj = Expr::Or(
                items
                    .into_iter()
                    .map(|rhs| Self::make_compare_expr(lhs.clone(), Comparator::Eq, rhs))
                    .collect(),
            );
            return Ok(if pred_negated {
                Expr::Not(Box::new(disj))
            } else {
                disj
            });
        }
        if pred_negated {
            return Err(VartaError::invalid_query(
                "unexpected 'NOT' before SQL operator (expected LIKE, ILIKE, BETWEEN, or IN)",
            ));
        }

        if !pred_negated {
            let is_pred_end = matches!(
                self.peek_kind(),
                None | Some(SqlTokenKind::RParen | SqlTokenKind::Semicolon)
            ) || matches!(
                self.peek_kind(),
                Some(SqlTokenKind::Ident(s))
                    if matches!(
                        s.to_ascii_uppercase().as_str(),
                        "AND"
                            | "OR"
                            | "ORDER"
                            | "GROUP"
                            | "HAVING"
                            | "LIMIT"
                            | "OFFSET"
                            | "FETCH"
                            | "UNION"
                            | "INTERSECT"
                            | "EXCEPT"
                            | "WHEN"
                            | "THEN"
                            | "ELSE"
                            | "END"
                            | "RETURNING"
                    )
            );
            if is_pred_end {
                if let ValueExpr::Field(field) = lhs {
                    return Ok(Expr::Compare {
                        field,
                        op: Comparator::Eq,
                        value: ValueExpr::Literal(Value::Bool(true)),
                    });
                }
                if matches!(
                    lhs,
                    ValueExpr::Binary {
                        op: BinaryOp::JsonContains | BinaryOp::JsonKeyExists,
                        ..
                    }
                ) {
                    return Ok(Expr::CompareExpr {
                        lhs,
                        op: Comparator::Eq,
                        rhs: ValueExpr::Literal(Value::Bool(true)),
                    });
                }
            }
        }

        let op = match self.next().cloned() {
            Some(SqlToken {
                kind: SqlTokenKind::Eq,
                ..
            }) => Comparator::Eq,
            Some(SqlToken {
                kind: SqlTokenKind::NotEq,
                ..
            }) => Comparator::Ne,
            Some(SqlToken {
                kind: SqlTokenKind::GtEq,
                ..
            }) => Comparator::Ge,
            Some(SqlToken {
                kind: SqlTokenKind::LtEq,
                ..
            }) => Comparator::Le,
            Some(SqlToken {
                kind: SqlTokenKind::Gt,
                ..
            }) => Comparator::Gt,
            Some(SqlToken {
                kind: SqlTokenKind::Lt,
                ..
            }) => Comparator::Lt,
            Some(tok) => {
                return Err(VartaError::invalid_query(format!(
                    "expected SQL comparison operator, found {:?} at byte {}",
                    tok.kind, tok.offset
                )));
            }
            None => {
                return Err(VartaError::invalid_query(
                    "expected SQL comparison operator",
                ))
            }
        };
        let rhs = self.parse_sql_value_expr(depth + 1, true)?;
        Ok(Self::make_compare_expr(lhs, op, rhs))
    }

    fn make_compare_expr(lhs: ValueExpr, op: Comparator, rhs: ValueExpr) -> Expr {
        if let ValueExpr::Field(field) = &lhs {
            if rhs.is_simple_value() {
                return Expr::Compare {
                    field: field.clone(),
                    op,
                    value: rhs,
                };
            }
        }
        Expr::CompareExpr { lhs, op, rhs }
    }

    fn peek_any_kw(&self, kws: &[&str]) -> bool {
        matches!(
            self.peek_kind(),
            Some(SqlTokenKind::Ident(s)) if kws.iter().any(|k| s.eq_ignore_ascii_case(k))
        )
    }

    fn parse_value_expr(&mut self) -> Result<ValueExpr> {
        self.parse_sql_value_expr(0, false)
    }

    fn parse_sql_value_expr(&mut self, depth: usize, allow_fields: bool) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        let mut expr = self.parse_sql_add_expr(depth + 1, allow_fields)?;
        loop {
            let op = match self.peek_kind() {
                Some(SqlTokenKind::AtGt) => BinaryOp::JsonContains,
                Some(SqlTokenKind::Question) => BinaryOp::JsonKeyExists,
                _ => break,
            };
            self.next();
            let rhs = self.parse_sql_add_expr(depth + 1, allow_fields)?;
            expr = ValueExpr::Binary {
                op,
                lhs: Box::new(expr),
                rhs: Box::new(rhs),
            };
        }
        Ok(expr)
    }

    fn parse_sql_add_expr(&mut self, depth: usize, allow_fields: bool) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        let mut expr = self.parse_sql_mul_expr(depth + 1, allow_fields)?;
        loop {
            let op = match self.peek_kind() {
                Some(SqlTokenKind::Plus) => BinaryOp::Add,
                Some(SqlTokenKind::Minus) => BinaryOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_sql_mul_expr(depth + 1, allow_fields)?;
            expr = ValueExpr::Binary {
                op,
                lhs: Box::new(expr),
                rhs: Box::new(rhs),
            };
        }
        Ok(expr)
    }

    fn parse_sql_mul_expr(&mut self, depth: usize, allow_fields: bool) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        let mut expr = self.parse_sql_unary_expr(depth + 1, allow_fields)?;
        loop {
            let op = match self.peek_kind() {
                Some(SqlTokenKind::Star) => BinaryOp::Mul,
                Some(SqlTokenKind::Slash) => BinaryOp::Div,
                Some(SqlTokenKind::Percent) => BinaryOp::Rem,
                _ => break,
            };
            self.next();
            let rhs = self.parse_sql_unary_expr(depth + 1, allow_fields)?;
            expr = ValueExpr::Binary {
                op,
                lhs: Box::new(expr),
                rhs: Box::new(rhs),
            };
        }
        Ok(expr)
    }

    fn parse_sql_unary_expr(&mut self, depth: usize, allow_fields: bool) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        if self.peek_kind() == Some(&SqlTokenKind::Minus) {
            self.next();
            let inner = self.parse_sql_unary_expr(depth + 1, allow_fields)?;
            return Ok(ValueExpr::UnaryNeg(Box::new(inner)));
        }
        if self.peek_kind() == Some(&SqlTokenKind::Plus) {
            self.next();
            return self.parse_sql_unary_expr(depth + 1, allow_fields);
        }
        self.parse_sql_json_access_expr(depth + 1, allow_fields)
    }

    fn parse_sql_json_access_expr(
        &mut self,
        depth: usize,
        allow_fields: bool,
    ) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        let mut expr = self.parse_sql_primary_expr(depth + 1, allow_fields)?;
        loop {
            let op = match self.peek_kind() {
                Some(SqlTokenKind::Arrow) => BinaryOp::JsonGet,
                Some(SqlTokenKind::ArrowText) => BinaryOp::JsonGetText,
                _ => break,
            };
            self.next();
            let rhs = if self.peek_kind() == Some(&SqlTokenKind::Minus) {
                self.next();
                ValueExpr::UnaryNeg(Box::new(
                    self.parse_sql_primary_expr(depth + 1, allow_fields)?,
                ))
            } else if self.peek_kind() == Some(&SqlTokenKind::Plus) {
                self.next();
                self.parse_sql_primary_expr(depth + 1, allow_fields)?
            } else {
                self.parse_sql_primary_expr(depth + 1, allow_fields)?
            };
            expr = ValueExpr::Binary {
                op,
                lhs: Box::new(expr),
                rhs: Box::new(rhs),
            };
        }
        Ok(expr)
    }

    fn parse_sql_primary_expr(&mut self, depth: usize, allow_fields: bool) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        if self.peek_kind() == Some(&SqlTokenKind::LParen) {
            self.next();
            if self.peek_any_kw(&["SELECT", "WITH"]) {
                let sub_q = self.parse_subquery(depth + 1)?;
                self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                let idx = self.subqueries.len();
                self.subqueries.push(sub_q);
                return Ok(ValueExpr::ScalarSubquery(idx));
            }
            let inner = self.parse_sql_value_expr(depth + 1, allow_fields)?;
            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            return Ok(inner);
        }
        match self.next().cloned() {
            Some(SqlToken {
                kind: SqlTokenKind::Param(p),
                ..
            }) => Ok(ValueExpr::Param(p)),
            Some(SqlToken {
                kind: SqlTokenKind::String(s),
                ..
            }) => Ok(ValueExpr::Literal(Value::String(s))),
            Some(SqlToken {
                kind: SqlTokenKind::Int(i),
                ..
            }) => Ok(ValueExpr::Literal(Value::Int(i))),
            Some(SqlToken {
                kind: SqlTokenKind::Float(f),
                ..
            }) => Ok(ValueExpr::Literal(Value::Float(f))),
            Some(SqlToken {
                kind: SqlTokenKind::Ident(s),
                offset,
            }) => {
                let upper = s.to_ascii_uppercase();
                match upper.as_str() {
                    "TRUE" => Ok(ValueExpr::Literal(Value::Bool(true))),
                    "FALSE" => Ok(ValueExpr::Literal(Value::Bool(false))),
                    "NULL" => Ok(ValueExpr::Literal(Value::Null)),
                    "DECIMAL" | "NUMERIC"
                        if matches!(self.peek_kind(), Some(SqlTokenKind::String(_))) =>
                    {
                        let Some(SqlToken {
                            kind: SqlTokenKind::String(lit),
                            ..
                        }) = self.next().cloned()
                        else {
                            unreachable!()
                        };
                        Ok(ValueExpr::Literal(Value::Decimal(Decimal::parse(&lit)?)))
                    }
                    "DATE" if matches!(self.peek_kind(), Some(SqlTokenKind::String(_))) => {
                        let Some(SqlToken {
                            kind: SqlTokenKind::String(lit),
                            ..
                        }) = self.next().cloned()
                        else {
                            unreachable!()
                        };
                        let d = Date::parse_iso(&lit)?;
                        let ts = Timestamp::parse_rfc3339(&format!("{d}T00:00:00Z"))?;
                        Ok(ValueExpr::Literal(Value::Timestamp(ts)))
                    }
                    "TIMESTAMP" | "TIMESTAMPTZ"
                        if matches!(self.peek_kind(), Some(SqlTokenKind::String(_))) =>
                    {
                        let Some(SqlToken {
                            kind: SqlTokenKind::String(lit),
                            ..
                        }) = self.next().cloned()
                        else {
                            unreachable!()
                        };
                        Ok(ValueExpr::Literal(Value::Timestamp(
                            Timestamp::parse_pg_timestamp(&lit)?,
                        )))
                    }
                    "UUID" if matches!(self.peek_kind(), Some(SqlTokenKind::String(_))) => {
                        let Some(SqlToken {
                            kind: SqlTokenKind::String(lit),
                            ..
                        }) = self.next().cloned()
                        else {
                            unreachable!()
                        };
                        Ok(ValueExpr::Literal(Value::String(normalize_uuid(&lit)?)))
                    }
                    "BYTEA" if matches!(self.peek_kind(), Some(SqlTokenKind::String(_))) => {
                        let Some(SqlToken {
                            kind: SqlTokenKind::String(lit),
                            ..
                        }) = self.next().cloned()
                        else {
                            unreachable!()
                        };
                        Ok(ValueExpr::Literal(Value::Bytes(parse_prefixed_bytes(
                            &lit,
                        )?)))
                    }
                    "CAST" if self.peek_kind() == Some(&SqlTokenKind::LParen) => {
                        self.next(); // '('
                        let inner = self.parse_sql_value_expr(depth + 1, allow_fields)?;
                        self.expect_kw("AS")?;
                        let ty_name = self.expect_ident("CAST target type")?;
                        let target = match ty_name.to_ascii_uppercase().as_str() {
                            "BIGINT" | "INT" | "INTEGER" => CastType::Int,
                            "DOUBLE" => {
                                let _ = self.consume_kw("PRECISION");
                                CastType::Float
                            }
                            "FLOAT" => CastType::Float,
                            "BOOLEAN" | "BOOL" => CastType::Bool,
                            "TEXT" | "VARCHAR" => CastType::String,
                            "DECIMAL" | "NUMERIC" => {
                                if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                    self.next();
                                    let _p = self.next();
                                    if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                                        self.next();
                                        let _s = self.next();
                                    }
                                    self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                                }
                                CastType::Decimal
                            }
                            "NUMBER" if self.dialect == SqlDialect::Oracle19c => {
                                if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                    self.next();
                                    match self.next().cloned() {
                                        Some(SqlToken {
                                            kind: SqlTokenKind::Int(p),
                                            ..
                                        }) if (1..=38).contains(&p) => {}
                                        _ => {
                                            return Err(VartaError::invalid_query(
                                                "Oracle NUMBER precision must be an integer between 1 and 38",
                                            ));
                                        }
                                    }
                                    if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                                        self.next();
                                        match self.next().cloned() {
                                            Some(SqlToken {
                                                kind: SqlTokenKind::Int(s),
                                                ..
                                            }) if (-84..=127).contains(&s) => {}
                                            _ => {
                                                return Err(VartaError::invalid_query(
                                                    "Oracle NUMBER scale must be an integer between -84 and 127",
                                                ));
                                            }
                                        }
                                    }
                                    self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                                }
                                CastType::Decimal
                            }
                            "DECFLOAT" if self.dialect == SqlDialect::Db2Luw => {
                                if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                                    self.next();
                                    match self.next().cloned() {
                                        Some(SqlToken {
                                            kind: SqlTokenKind::Int(16 | 34),
                                            ..
                                        }) => {}
                                        _ => {
                                            return Err(VartaError::invalid_query(
                                                "DECFLOAT precision must be 16 or 34",
                                            ));
                                        }
                                    }
                                    self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                                }
                                CastType::Decimal
                            }
                            "DATE" => CastType::Date,
                            "TIMESTAMPTZ" => CastType::Timestamp,
                            "TIMESTAMP" => {
                                if self.consume_kw("WITH") || self.consume_kw("WITHOUT") {
                                    self.expect_kw("TIME")?;
                                    self.expect_kw("ZONE")?;
                                }
                                CastType::Timestamp
                            }
                            "BYTEA" => CastType::Bytes,
                            "JSONB" => CastType::Jsonb,
                            "UUID" => CastType::Uuid,
                            other => {
                                return Err(VartaError::unsupported_feature(format!(
                                    "unsupported SQL CAST target '{other}'"
                                )));
                            }
                        };
                        self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                        Ok(ValueExpr::Cast {
                            expr: Box::new(inner),
                            target,
                        })
                    }
                    "CASE" => self.parse_sql_case(depth + 1, allow_fields),
                    "COUNT" | "SUM" | "AVG" | "MIN" | "MAX"
                        if self.in_having && self.peek_kind() == Some(&SqlTokenKind::LParen) =>
                    {
                        let agg_func = match upper.as_str() {
                            "COUNT" => AggFunc::Count,
                            "SUM" => AggFunc::Sum,
                            "AVG" => AggFunc::Avg,
                            "MIN" => AggFunc::Min,
                            "MAX" => AggFunc::Max,
                            _ => unreachable!(),
                        };
                        self.next(); // '('
                        let field = if self.peek_kind() == Some(&SqlTokenKind::Star) {
                            self.next();
                            if agg_func != AggFunc::Count {
                                return Err(VartaError::invalid_query(
                                    "only COUNT(*) supports '*' argument",
                                ));
                            }
                            None
                        } else {
                            Some(self.parse_dotted_name("aggregate column")?)
                        };
                        self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                        let alias = format!("_having_agg_{}", self.having_aggs.len());
                        self.having_aggs.push(AggSpec {
                            alias: alias.clone(),
                            func: agg_func,
                            field,
                        });
                        Ok(ValueExpr::Field(alias))
                    }
                    "NVL"
                        if self.dialect == SqlDialect::Oracle19c
                            && self.peek_kind() == Some(&SqlTokenKind::LParen) =>
                    {
                        let args = self.parse_paren_value_expr_list(depth + 1, allow_fields)?;
                        if args.len() != 2 {
                            return Err(VartaError::invalid_query(
                                "NVL requires exactly 2 arguments",
                            ));
                        }
                        Ok(ValueExpr::Call {
                            func: ScalarFunc::Coalesce,
                            args,
                        })
                    }
                    "DECODE"
                        if self.dialect == SqlDialect::Oracle19c
                            && self.peek_kind() == Some(&SqlTokenKind::LParen) =>
                    {
                        let args = self.parse_paren_value_expr_list(depth + 1, allow_fields)?;
                        if args.len() < 3 {
                            return Err(VartaError::invalid_query(
                                "DECODE requires at least 3 arguments (expr, search, result)",
                            ));
                        }
                        let mut iter = args.into_iter();
                        let base = iter.next().ok_or_else(|| {
                            VartaError::invalid_query("DECODE requires a base expression")
                        })?;
                        let rest: Vec<ValueExpr> = iter.collect();
                        let pair_count = rest.len() / 2;
                        let mut acc = if rest.len() % 2 == 1 {
                            rest.last()
                                .cloned()
                                .unwrap_or(ValueExpr::Literal(Value::Null))
                        } else {
                            ValueExpr::Literal(Value::Null)
                        };
                        for i in (0..pair_count).rev() {
                            let search = rest[i * 2].clone();
                            let result = rest[i * 2 + 1].clone();
                            let cond = Expr::IsDistinctFrom {
                                lhs: base.clone(),
                                rhs: search,
                                negated: true,
                            };
                            acc = ValueExpr::If {
                                cond: Box::new(cond),
                                then_expr: Box::new(result),
                                else_expr: Box::new(acc),
                            };
                        }
                        Ok(acc)
                    }
                    _ if self.peek_kind() == Some(&SqlTokenKind::LParen) => {
                        if upper == "CURRENT_SCHEMA" {
                            self.next();
                            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
                            return Ok(ValueExpr::Literal(Value::String("public".to_string())));
                        }
                        let func = match upper.as_str() {
                            "COALESCE" => ScalarFunc::Coalesce,
                            "NULLIF" => ScalarFunc::NullIf,
                            "LOWER" => ScalarFunc::Lower,
                            "UPPER" => ScalarFunc::Upper,
                            "LENGTH" | "CHAR_LENGTH" | "LEN" => ScalarFunc::Len,
                            "ABS" => ScalarFunc::Abs,
                            "ROUND" => ScalarFunc::Round,
                            "DECIMAL" => ScalarFunc::Decimal,
                            "DATE" => ScalarFunc::Date,
                            "TIMESTAMP" => ScalarFunc::Timestamp,
                            "JSONB_SET" => ScalarFunc::JsonbSet,
                            "GEN_RANDOM_UUID" => ScalarFunc::GenRandomUuid,
                            "FORMAT_TYPE" if self.dialect == SqlDialect::Postgres => {
                                ScalarFunc::FormatType
                            }
                            other => {
                                return Err(VartaError::unsupported_feature(format!(
                                    "unsupported SQL scalar function '{other}'"
                                )));
                            }
                        };
                        let args = self.parse_paren_value_expr_list(depth + 1, allow_fields)?;
                        Ok(ValueExpr::Call { func, args })
                    }
                    _ if allow_fields => {
                        let mut path = s;
                        while self.peek_kind() == Some(&SqlTokenKind::Dot) {
                            self.next();
                            let seg = self.expect_ident("column name")?;
                            path.push('.');
                            path.push_str(&seg);
                        }
                        Ok(ValueExpr::Field(path))
                    }
                    _ => Err(VartaError::invalid_query(format!(
                        "unexpected identifier '{s}' in SQL value position at byte {offset}"
                    ))),
                }
            }
            Some(tok) => Err(VartaError::invalid_query(format!(
                "expected SQL value or expression, found {:?} at byte {}",
                tok.kind, tok.offset
            ))),
            None => Err(VartaError::invalid_query("expected SQL value")),
        }
    }

    fn parse_paren_value_expr_list(
        &mut self,
        depth: usize,
        allow_fields: bool,
    ) -> Result<Vec<ValueExpr>> {
        self.expect_kind(&SqlTokenKind::LParen, "'('")?;
        let mut args = Vec::new();
        if self.peek_kind() != Some(&SqlTokenKind::RParen) {
            loop {
                args.push(self.parse_sql_value_expr(depth, allow_fields)?);
                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                    self.next();
                } else {
                    break;
                }
            }
        }
        self.expect_kind(&SqlTokenKind::RParen, "')'")?;
        Ok(args)
    }

    fn parse_sql_case(&mut self, depth: usize, allow_fields: bool) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        let base_expr = if !self.peek_any_kw(&["WHEN"]) {
            Some(self.parse_sql_value_expr(depth + 1, allow_fields)?)
        } else {
            None
        };
        let mut branches = Vec::new();
        while self.consume_kw("WHEN") {
            let cond = match &base_expr {
                Some(base) => {
                    let cmp_val = self.parse_sql_value_expr(depth + 1, allow_fields)?;
                    Self::make_compare_expr(base.clone(), Comparator::Eq, cmp_val)
                }
                None => self.parse_or_expr(depth + 1)?,
            };
            self.expect_kw("THEN")?;
            let then_expr = self.parse_sql_value_expr(depth + 1, allow_fields)?;
            branches.push((cond, then_expr));
        }
        if branches.is_empty() {
            return Err(VartaError::invalid_query(
                "CASE requires at least one WHEN branch",
            ));
        }
        let mut acc = if self.consume_kw("ELSE") {
            self.parse_sql_value_expr(depth + 1, allow_fields)?
        } else {
            ValueExpr::Literal(Value::Null)
        };
        self.expect_kw("END")?;
        for (cond, then_expr) in branches.into_iter().rev() {
            acc = ValueExpr::If {
                cond: Box::new(cond),
                then_expr: Box::new(then_expr),
                else_expr: Box::new(acc),
            };
        }
        Ok(acc)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use proptest::prelude::*;
    use varta_types::ErrorCode;

    use super::*;

    #[test]
    fn parses_sql_s1_and_s2_statements() {
        let limits = VqlLimits::default();
        assert!(matches!(
            parse_sql_to_ir(
                "CREATE TABLE users (_id TEXT PRIMARY KEY, name TEXT NOT NULL, age BIGINT);",
                &limits
            )
            .unwrap(),
            IrStatement::CreateTable { .. }
        ));
        assert!(matches!(
            parse_sql_to_ir("CREATE INDEX users_age ON users (age);", &limits).unwrap(),
            IrStatement::CreateIndex {
                unique: false,
                if_not_exists: false,
                ..
            }
        ));
        assert!(matches!(
            parse_sql_to_ir(
                "CREATE INDEX IF NOT EXISTS users_age ON users (age);",
                &limits
            )
            .unwrap(),
            IrStatement::CreateIndex {
                unique: false,
                if_not_exists: true,
                ..
            }
        ));
        assert!(matches!(
            parse_sql_to_ir(
                "CREATE UNIQUE INDEX IF NOT EXISTS users_email ON users (email);",
                &limits
            )
            .unwrap(),
            IrStatement::CreateIndex {
                unique: true,
                if_not_exists: true,
                ..
            }
        ));
        assert!(parse_sql_to_ir("CREATE INDEX IF users_age ON users (age);", &limits).is_err());
        assert!(parse_sql_to_ir("CREATE INDEX IF NOT users_age ON users (age);", &limits).is_err());
        assert!(matches!(
            parse_sql_to_ir(
                "INSERT INTO users (_id, name, age) VALUES ('u1', 'Ayu', 28);",
                &limits
            )
            .unwrap(),
            IrStatement::Insert { .. }
        ));
        assert!(matches!(
            parse_sql_to_ir(
                "SELECT _id, name, age FROM users WHERE age >= $1 ORDER BY age DESC LIMIT 20;",
                &limits
            )
            .unwrap(),
            IrStatement::Query(_)
        ));
        assert!(matches!(
            parse_sql_to_ir("UPDATE users SET age = $1 WHERE _id = $2;", &limits).unwrap(),
            IrStatement::Update { .. }
        ));
        assert!(matches!(
            parse_sql_to_ir("DELETE FROM users WHERE _id = $1;", &limits).unwrap(),
            IrStatement::Delete { .. }
        ));
        assert_eq!(
            parse_sql_to_ir("BEGIN;", &limits).unwrap(),
            IrStatement::Begin
        );
        assert_eq!(
            parse_sql_to_ir("COMMIT;", &limits).unwrap(),
            IrStatement::Commit
        );
        assert_eq!(
            parse_sql_to_ir("ROLLBACK;", &limits).unwrap(),
            IrStatement::Rollback
        );
    }

    #[test]
    fn rejects_stacked_unfiltered_and_unsupported_sql() {
        let limits = VqlLimits::default();
        assert_eq!(
            parse_sql_to_ir(
                "SELECT * FROM users; DELETE FROM users WHERE _id = 'u1';",
                &limits
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            parse_sql_to_ir("DELETE FROM users;", &limits)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            parse_sql_to_ir("UPDATE users SET age = 1;", &limits)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
        for unsupported in [
            "WITH RECURSIVE t AS (SELECT _id FROM users) SELECT * FROM t;",
            "SELECT * FROM users FOR UPDATE;",
            "SELECT * FROM users WINDOW w AS (ORDER BY age);",
        ] {
            assert_eq!(
                parse_sql_to_ir(unsupported, &limits).unwrap_err().code,
                ErrorCode::UnsupportedFeature,
                "expected UnsupportedFeature for `{unsupported}`"
            );
        }
    }

    #[test]
    fn vql14_vl26_029_sql_parser_lexer_fuzz_and_exhaustion() {
        let small_bytes = VqlLimits {
            max_query_bytes: 32,
            ..VqlLimits::default()
        };
        assert_eq!(
            parse_sql_to_ir(
                "SELECT _id, name, age FROM users WHERE age >= 10",
                &small_bytes
            )
            .unwrap_err()
            .code,
            ErrorCode::ResourceLimit
        );

        let small_tokens = VqlLimits {
            max_tokens: 6,
            ..VqlLimits::default()
        };
        assert_eq!(
            parse_sql_to_ir("SELECT _id, name, age FROM users", &small_tokens)
                .unwrap_err()
                .code,
            ErrorCode::ResourceLimit
        );

        let shallow = VqlLimits {
            max_expr_depth: 4,
            ..VqlLimits::default()
        };
        let deep_parens = format!(
            "SELECT _id FROM users WHERE {}a = 1{}",
            "(".repeat(20),
            ")".repeat(20)
        );
        let deep_not = format!("SELECT _id FROM users WHERE {}a = 1", "NOT ".repeat(20));
        for q in [deep_parens, deep_not] {
            let err = parse_sql_to_ir(&q, &shallow).unwrap_err();
            assert_eq!(
                err.code,
                ErrorCode::ResourceLimit,
                "expected ResourceLimit for `{q}`, got {err:?}"
            );
        }

        for raw in [
            "",
            "\0\0",
            "SELECT 'unclosed",
            "SELECT /* unterminated",
            "SELECT * FROM t WHERE 999999999999999999999999999999999 > 0",
            "SELECT _id FROM users WHERE (((((",
        ] {
            if let Err(err) = parse_sql_to_ir(raw, &VqlLimits::default()) {
                assert!(matches!(
                    err.code,
                    ErrorCode::InvalidQuery
                        | ErrorCode::ResourceLimit
                        | ErrorCode::UnsupportedFeature
                ));
            }
        }
    }

    #[test]
    fn wave12_dialect_parser_oracle_mssql_db2_positive_and_negative() {
        let limits = VqlLimits::default();

        // Oracle 19c: NUMBER(p, s), VARCHAR2/NVARCHAR2, DATE, ROWNUM <= N / < N
        assert!(matches!(
            parse_sql_to_ir_with_dialect(
                "CREATE TABLE ora_t (_id VARCHAR2(32 CHAR) PRIMARY KEY, amt NUMBER(18, 4), dt DATE, memo NVARCHAR2(64));",
                &limits,
                SqlDialect::Oracle19c,
            )
            .unwrap(),
            IrStatement::CreateTable { .. }
        ));
        assert!(matches!(
            parse_sql_to_ir_with_dialect(
                "SELECT _id, amt FROM ora_t WHERE ROWNUM <= 5;",
                &limits,
                SqlDialect::Oracle19c,
            )
            .unwrap(),
            IrStatement::Query(_)
        ));
        assert!(parse_sql_to_ir_with_dialect(
            "CREATE TABLE ora_bad (_id VARCHAR2(16) PRIMARY KEY);",
            &limits,
            SqlDialect::Native,
        )
        .is_err());

        // SQL Server: IDENTITY, NVARCHAR, DECIMAL, DATETIME2, TOP N
        assert!(matches!(
            parse_sql_to_ir_with_dialect(
                "CREATE TABLE mssql_t (_id TEXT PRIMARY KEY, seq BIGINT IDENTITY(1, 1), name NVARCHAR(100), amt DECIMAL(10, 2), ts DATETIME2(6));",
                &limits,
                SqlDialect::SqlServer,
            )
            .unwrap(),
            IrStatement::CreateTable { .. }
        ));
        assert!(matches!(
            parse_sql_to_ir_with_dialect(
                "SELECT TOP 10 _id, amt FROM mssql_t ORDER BY _id ASC;",
                &limits,
                SqlDialect::SqlServer,
            )
            .unwrap(),
            IrStatement::Query(_)
        ));
        assert!(parse_sql_to_ir_with_dialect(
            "SELECT TOP -1 _id FROM mssql_t;",
            &limits,
            SqlDialect::SqlServer,
        )
        .is_err());

        // IBM Db2 LUW: DECFLOAT(16/34), FETCH FIRST/NEXT, rejects DECFLOAT(17)
        assert!(matches!(
            parse_sql_to_ir_with_dialect(
                "CREATE TABLE db2_t (_id TEXT PRIMARY KEY, f16 DECFLOAT(16), f34 DECFLOAT(34));",
                &limits,
                SqlDialect::Db2Luw,
            )
            .unwrap(),
            IrStatement::CreateTable { .. }
        ));
        assert!(matches!(
            parse_sql_to_ir_with_dialect(
                "SELECT _id, f34 FROM db2_t FETCH FIRST 3 ROWS ONLY;",
                &limits,
                SqlDialect::Db2Luw,
            )
            .unwrap(),
            IrStatement::Query(_)
        ));
        assert!(matches!(
            parse_sql_to_ir_with_dialect(
                "SELECT _id, f16 FROM db2_t FETCH NEXT 1 ROW ONLY;",
                &limits,
                SqlDialect::Db2Luw,
            )
            .unwrap(),
            IrStatement::Query(_)
        ));
        assert!(parse_sql_to_ir_with_dialect(
            "CREATE TABLE db2_bad (_id TEXT PRIMARY KEY, f17 DECFLOAT(17));",
            &limits,
            SqlDialect::Db2Luw,
        )
        .is_err());
    }

    #[test]
    #[allow(clippy::panic)]
    fn wave16_oracle_nvl_decode_pagination_mssql_output_db2_decfloat() {
        let limits = VqlLimits::default();

        // Oracle NVL -> Coalesce
        let nvl_ir = parse_sql_to_ir_with_dialect(
            "SELECT NVL(note, 'missing') AS n FROM ora_t;",
            &limits,
            SqlDialect::Oracle19c,
        )
        .unwrap();
        match nvl_ir {
            IrStatement::Query(q) => {
                let has_coalesce = q.stages.iter().any(|s| {
                    matches!(
                        s,
                        IrStage::Project(items)
                            if matches!(
                                items.first().and_then(|p| p.expr.as_ref()),
                                Some(ValueExpr::Call {
                                    func: ScalarFunc::Coalesce,
                                    args
                                }) if args.len() == 2
                            )
                    )
                });
                assert!(has_coalesce, "expected NVL lowered to Coalesce");
            }
            other => panic!("expected Query, got {other:?}"),
        }
        assert_eq!(
            parse_sql_to_ir_with_dialect(
                "SELECT NVL(note) FROM ora_t;",
                &limits,
                SqlDialect::Oracle19c,
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );

        // Oracle DECODE -> nested If with IsDistinctFrom (NULL matches NULL)
        let decode_ir = parse_sql_to_ir_with_dialect(
            "SELECT DECODE(code, 'A', 1, NULL, 9, 0) AS d FROM ora_t;",
            &limits,
            SqlDialect::Oracle19c,
        )
        .unwrap();
        match decode_ir {
            IrStatement::Query(q) => {
                let has_if = q.stages.iter().any(|s| {
                    matches!(
                        s,
                        IrStage::Project(items)
                            if matches!(
                                items.first().and_then(|p| p.expr.as_ref()),
                                Some(ValueExpr::If { cond, .. })
                                    if matches!(cond.as_ref(), Expr::IsDistinctFrom { negated: true, .. })
                            )
                    )
                });
                assert!(has_if, "expected DECODE lowered to ValueExpr::If");
            }
            other => panic!("expected Query, got {other:?}"),
        }
        assert_eq!(
            parse_sql_to_ir_with_dialect(
                "SELECT DECODE(code, 'A') FROM ora_t;",
                &limits,
                SqlDialect::Oracle19c,
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );

        // Oracle & SQL Server OFFSET m ROWS FETCH NEXT n ROWS ONLY
        for dialect in [SqlDialect::Oracle19c, SqlDialect::SqlServer] {
            let paged = parse_sql_to_ir_with_dialect(
                "SELECT _id FROM items ORDER BY _id ASC OFFSET 2 ROWS FETCH NEXT 3 ROWS ONLY;",
                &limits,
                dialect,
            )
            .unwrap();
            match paged {
                IrStatement::Query(q) => {
                    assert!(q
                        .stages
                        .iter()
                        .any(|s| matches!(s, IrStage::Offset(LimitSpec::Literal(2)))));
                    assert!(q
                        .stages
                        .iter()
                        .any(|s| matches!(s, IrStage::Limit(LimitSpec::Literal(3)))));
                }
                other => panic!("expected Query, got {other:?}"),
            }
        }

        // Wave 27: SQL Server OUTPUT INSERTED.* / DELETED.* now lowers natively to IR; invalid prefix -> InvalidQuery.
        for output_sql in [
            "INSERT INTO ms_t (_id, v) OUTPUT INSERTED.* VALUES ('1', 10);",
            "UPDATE ms_t SET v = 20 OUTPUT INSERTED.v WHERE _id = '1';",
            "DELETE FROM ms_t OUTPUT DELETED.* WHERE _id = '1';",
        ] {
            let ir = parse_sql_to_ir_with_dialect(output_sql, &limits, SqlDialect::SqlServer)
                .unwrap_or_else(|e| {
                    panic!("expected native OUTPUT IR for `{output_sql}`, got {e:?}")
                });
            assert!(
                matches!(
                    ir,
                    IrStatement::Insert {
                        output: Some(_),
                        ..
                    } | IrStatement::Update {
                        output: Some(_),
                        ..
                    } | IrStatement::Delete {
                        output: Some(_),
                        ..
                    }
                ),
                "expected OUTPUT clause lowered to IR for `{output_sql}`"
            );
        }
        assert_eq!(
            parse_sql_to_ir_with_dialect(
                "INSERT INTO ms_t (_id, v) OUTPUT BOGUS.* VALUES ('1', 10);",
                &limits,
                SqlDialect::SqlServer,
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );

        // Db2 CAST(... AS DECFLOAT(16|34))
        assert!(matches!(
            parse_sql_to_ir_with_dialect(
                "SELECT CAST(amt AS DECFLOAT(34)) AS d FROM db2_t;",
                &limits,
                SqlDialect::Db2Luw,
            )
            .unwrap(),
            IrStatement::Query(_)
        ));
        assert_eq!(
            parse_sql_to_ir_with_dialect(
                "SELECT CAST(amt AS DECFLOAT(17)) AS d FROM db2_t;",
                &limits,
                SqlDialect::Db2Luw,
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );
    }

    #[test]
    fn wave16_merge_parser_and_diagnostic_boundary() {
        let limits = VqlLimits::default();
        let merge_sql = "MERGE INTO target_tbl t \
            USING source_tbl s ON (t._id = s._id) \
            WHEN MATCHED AND s.active = 1 THEN UPDATE SET t.amt = s.amt \
            WHEN MATCHED THEN DELETE \
            WHEN NOT MATCHED THEN INSERT (_id, amt) VALUES (s._id, s.amt);";

        let ir_merge = parse_sql_merge_to_ir(merge_sql, &limits, SqlDialect::Native).unwrap();
        assert_eq!(ir_merge.target_collection, "target_tbl");
        assert_eq!(ir_merge.target_alias.as_deref(), Some("t"));
        assert_eq!(ir_merge.when_clauses.len(), 3);

        let subq_merge = parse_sql_merge_to_ir(
            "MERGE INTO target_tbl USING (SELECT _id, amt FROM source_tbl) s ON (target_tbl._id = s._id) \
             WHEN NOT MATCHED THEN INSERT (_id, amt) VALUES (s._id, s.amt);",
            &limits,
            SqlDialect::Oracle19c,
        )
        .unwrap();
        assert!(matches!(
            subq_merge.source,
            varta_ir::MergeSource::Subquery { .. }
        ));

        // Execution path lowers to IrStatement::Merge; unsupported variants return UnsupportedFeature
        assert!(matches!(
            parse_sql_to_ir_with_dialect(merge_sql, &limits, SqlDialect::Native).unwrap(),
            IrStatement::Merge(_)
        ));
        for unsupported_merge in [
            "MERGE INTO target_tbl t USING source_tbl s ON (t._id = s._id) WHEN NOT MATCHED BY SOURCE THEN DELETE;",
            "MERGE TOP (5) INTO target_tbl t USING source_tbl s ON (t._id = s._id) WHEN MATCHED THEN DELETE;",
            "MERGE INTO target_tbl t USING source_tbl s ON (t._id = s._id) WHEN MATCHED THEN UPDATE SET t.amt = s.amt DELETE WHERE t.amt = 0;",
            "MERGE INTO target_tbl t USING source_tbl s ON (t._id = s._id) WHEN MATCHED THEN DELETE OUTPUT DELETED.*;",
        ] {
            assert_eq!(
                parse_sql_to_ir_with_dialect(unsupported_merge, &limits, SqlDialect::SqlServer)
                    .unwrap_err()
                    .code,
                ErrorCode::UnsupportedFeature,
                "expected UnsupportedFeature for `{unsupported_merge}`"
            );
        }

        // Malformed MERGE returns InvalidQuery
        for bad_merge in [
            "MERGE INTO t USING s;",
            "MERGE INTO t USING s ON (t._id = s._id);",
            "MERGE INTO t USING s ON (t._id = s._id) WHEN NOT MATCHED THEN INSERT (_id, a) VALUES (s._id);",
        ] {
            assert_eq!(
                parse_sql_to_ir_with_dialect(bad_merge, &limits, SqlDialect::Native)
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidQuery,
                "expected InvalidQuery for `{bad_merge}`"
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]
        #[test]
        fn prop_sql_parser_never_panics_on_arbitrary_input(s in ".*") {
            let _ = parse_sql_to_ir(&s, &VqlLimits::default());
        }
    }
}
