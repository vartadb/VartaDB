//! SQL S1 and scoped S2 dialect frontend lowering into `varta-ir` (`S03`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use varta_catalog::{CollectionSchema, FieldDef};
use varta_ir::{IrOrderKey, IrProjection, IrQuery, IrStage, IrStatement, SemanticMode};
use varta_types::{FieldType, FiniteF64, Result, Value, VartaError};
use varta_vql::{AggFunc, AggSpec, Comparator, Expr, JoinSpec, ValueExpr, VqlLimits};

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
    LParen,
    RParen,
    Semicolon,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

#[derive(Debug, Clone)]
struct SqlToken {
    kind: SqlTokenKind,
    offset: usize,
}

/// Parses a single SQL S1/S2 statement and lowers it directly into [`IrStatement`].
///
/// Rejects stacked statements, unsupported clauses (`UnsupportedFeature`), and malformed
/// syntax (`InvalidQuery`). Never silently ignores unsupported SQL clauses.
pub fn parse_sql_to_ir(input: &str, limits: &VqlLimits) -> Result<IrStatement> {
    let tokens = tokenize_sql(input, limits)?;
    if tokens.is_empty() {
        return Err(VartaError::invalid_query("empty SQL statement"));
    }
    let mut parser = SqlParser {
        tokens,
        pos: 0,
        limits,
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
            b'-' | b'0'..=b'9' => {
                let mut end = pos;
                if bytes[end] == b'-' {
                    end += 1;
                }
                let mut has_digit = false;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    has_digit = true;
                    end += 1;
                }
                if !has_digit {
                    return Err(VartaError::invalid_query(format!(
                        "unexpected '-' at byte {start}"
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

struct SqlParser<'a> {
    tokens: Vec<SqlToken>,
    pos: usize,
    limits: &'a VqlLimits,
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
        if self.consume_kw("COMMIT") {
            let _ = self.consume_kw("TRANSACTION");
            return Ok(IrStatement::Commit);
        }
        if self.consume_kw("ROLLBACK") {
            let _ = self.consume_kw("TRANSACTION");
            return Ok(IrStatement::Rollback);
        }
        if self.consume_kw("CREATE") {
            return self.parse_create();
        }
        if self.consume_kw("DROP") {
            return self.parse_drop();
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
        if self.consume_kw("SELECT") {
            return self.parse_select(depth).map(IrStatement::Query);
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

    fn parse_create(&mut self) -> Result<IrStatement> {
        if self.consume_kw("TABLE") {
            let table = self.expect_ident("table name")?;
            self.expect_kind(&SqlTokenKind::LParen, "'('")?;
            let mut fields = BTreeMap::new();
            let mut has_pk = false;
            loop {
                let col = self.expect_ident("column name")?;
                let ty_kw = self.expect_ident("column type")?;
                let field_type = match ty_kw.to_ascii_uppercase().as_str() {
                    "TEXT" | "VARCHAR" => FieldType::String,
                    "BIGINT" | "INT" | "INTEGER" => FieldType::Int,
                    "DOUBLE" => {
                        let _ = self.consume_kw("PRECISION");
                        FieldType::Float
                    }
                    "FLOAT" => FieldType::Float,
                    "BOOLEAN" | "BOOL" => FieldType::Bool,
                    "BYTEA" => FieldType::Bytes,
                    "DECIMAL" => FieldType::Decimal,
                    "TIMESTAMP" => FieldType::Timestamp,
                    "JSON" => FieldType::Object,
                    other => {
                        return Err(VartaError::unsupported_feature(format!(
                            "unsupported SQL column type '{other}' in CREATE TABLE"
                        )));
                    }
                };
                let mut nullable = true;
                if self.consume_kw("PRIMARY") {
                    self.expect_kw("KEY")?;
                    if col != "_id" || field_type != FieldType::String {
                        return Err(VartaError::unsupported_feature(
                            "CREATE TABLE requires '_id TEXT PRIMARY KEY'",
                        ));
                    }
                    has_pk = true;
                    nullable = false;
                } else if self.consume_kw("NOT") {
                    self.expect_kw("NULL")?;
                    nullable = false;
                }
                if col != "_id" {
                    if fields.contains_key(&col) {
                        return Err(VartaError::invalid_query(format!(
                            "duplicate column '{col}' in CREATE TABLE"
                        )));
                    }
                    fields.insert(
                        col,
                        FieldDef {
                            field_type,
                            required: !nullable,
                            nullable,
                        },
                    );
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
                    "CREATE TABLE requires '_id TEXT PRIMARY KEY'",
                ));
            }
            return Ok(IrStatement::CreateTable {
                collection: table,
                schema: CollectionSchema {
                    version: 1,
                    fields,
                    strict: true,
                    constraints: BTreeMap::new(),
                },
            });
        }
        if self.consume_kw("INDEX") {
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
            });
        }
        Err(VartaError::unsupported_feature(
            "only CREATE TABLE and CREATE INDEX are supported in SQL S1",
        ))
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
        Err(VartaError::unsupported_feature(
            "only DROP TABLE [IF EXISTS] is supported in SQL",
        ))
    }

    fn parse_insert(&mut self) -> Result<IrStatement> {
        self.expect_kw("INTO")?;
        let table = self.expect_ident("table name")?;
        self.expect_kind(&SqlTokenKind::LParen, "'('")?;
        let mut cols = Vec::new();
        loop {
            cols.push(self.expect_ident("column name")?);
            if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        self.expect_kind(&SqlTokenKind::RParen, "')'")?;
        self.expect_kw("VALUES")?;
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
        for (c, v) in cols.into_iter().zip(vals) {
            if object.insert(c.clone(), v).is_some() {
                return Err(VartaError::invalid_query(format!(
                    "duplicate column '{c}' in INSERT"
                )));
            }
        }
        Ok(IrStatement::Insert {
            collection: table,
            object,
        })
    }

    fn parse_update(&mut self, depth: usize) -> Result<IrStatement> {
        let table = self.expect_ident("table name")?;
        self.expect_kw("SET")?;
        let mut patch = BTreeMap::new();
        loop {
            let col = self.expect_ident("column name")?;
            self.expect_kind(&SqlTokenKind::Eq, "'='")?;
            let val = self.parse_value_expr()?;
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
        if !self.consume_kw("WHERE") {
            return Err(VartaError::invalid_query(
                "UPDATE requires a WHERE clause in SQL S1",
            ));
        }
        let filter = self.parse_or_expr(depth + 1)?;
        Ok(IrStatement::Update {
            collection: table,
            filter,
            patch,
        })
    }

    fn parse_delete(&mut self, depth: usize) -> Result<IrStatement> {
        self.expect_kw("FROM")?;
        let table = self.expect_ident("table name")?;
        if !self.consume_kw("WHERE") {
            return Err(VartaError::invalid_query(
                "DELETE requires a WHERE clause in SQL S1",
            ));
        }
        let filter = self.parse_or_expr(depth + 1)?;
        Ok(IrStatement::Delete {
            collection: table,
            filter,
        })
    }

    fn parse_select(&mut self, depth: usize) -> Result<IrQuery> {
        if self.consume_kw("DISTINCT") {
            return Err(VartaError::unsupported_feature(
                "SELECT DISTINCT is not supported in SQL S1",
            ));
        }

        let mut select_all = false;
        let mut projections = Vec::new();
        let mut aggs = Vec::new();

        if self.peek_kind() == Some(&SqlTokenKind::Star) {
            self.next();
            select_all = true;
        } else {
            let mut seen_out = BTreeSet::new();
            loop {
                let ident = self.expect_ident("select column or aggregate")?;
                if self.peek_kind() == Some(&SqlTokenKind::LParen) {
                    let func = match ident.to_ascii_uppercase().as_str() {
                        "COUNT" => AggFunc::Count,
                        "SUM" => AggFunc::Sum,
                        "MIN" => AggFunc::Min,
                        "MAX" => AggFunc::Max,
                        "AVG" => AggFunc::Avg,
                        other => {
                            return Err(VartaError::unsupported_feature(format!(
                                "unsupported SQL function '{other}'"
                            )));
                        }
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
                    if !seen_out.insert(alias.clone()) {
                        return Err(VartaError::invalid_query(format!(
                            "duplicate SELECT output '{alias}'"
                        )));
                    }
                    aggs.push(AggSpec { alias, func, field });
                } else {
                    let mut path = ident;
                    while self.peek_kind() == Some(&SqlTokenKind::Dot) {
                        self.next();
                        let seg = self.expect_ident("column name")?;
                        path.push('.');
                        path.push_str(&seg);
                    }
                    let output_name = if self.consume_kw("AS") {
                        self.expect_ident("column alias")?
                    } else {
                        path.rsplit('.').next().unwrap_or(&path).to_string()
                    };
                    if !seen_out.insert(output_name.clone()) {
                        return Err(VartaError::invalid_query(format!(
                            "duplicate SELECT output '{output_name}'"
                        )));
                    }
                    projections.push(IrProjection { output_name, path });
                }

                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                    self.next();
                } else {
                    break;
                }
            }
        }

        self.expect_kw("FROM")?;
        let table = self.expect_ident("table name")?;

        let mut stages = Vec::new();

        // Optional S2 INNER JOIN
        if self.consume_kw("LEFT") || self.consume_kw("RIGHT") || self.consume_kw("FULL") {
            return Err(VartaError::unsupported_feature(
                "OUTER JOIN is not yet supported in SQL S2",
            ));
        }
        if self.consume_kw("INNER") || self.peek_kw("JOIN") {
            if !self.peek_kw("JOIN") {
                self.expect_kw("JOIN")?;
            } else {
                self.next();
            }
            let right_collection = self.expect_ident("joined table")?;
            self.expect_kw("ON")?;
            let left_field = self.parse_dotted_name("left join column")?;
            self.expect_kind(&SqlTokenKind::Eq, "'='")?;
            let right_field = self.parse_dotted_name("right join column")?;
            let lf = left_field
                .rsplit('.')
                .next()
                .unwrap_or(&left_field)
                .to_string();
            let rf = right_field
                .rsplit('.')
                .next()
                .unwrap_or(&right_field)
                .to_string();
            stages.push(IrStage::Join(JoinSpec {
                right_collection,
                left_field: lf,
                right_field: rf,
            }));
        }

        if self.consume_kw("WHERE") {
            let filter = self.parse_or_expr(depth + 1)?;
            stages.push(IrStage::Filter(filter));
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

        if self.consume_kw("HAVING") {
            return Err(VartaError::unsupported_feature(
                "HAVING is not yet supported in SQL",
            ));
        }

        if !aggs.is_empty() {
            stages.push(IrStage::Aggregate(aggs));
        } else if !select_all && !projections.is_empty() {
            stages.push(IrStage::Project(projections));
        }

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
                keys.push(IrOrderKey { field, descending });
                if self.peek_kind() == Some(&SqlTokenKind::Comma) {
                    self.next();
                } else {
                    break;
                }
            }
            stages.push(IrStage::Sort(keys));
        }

        if self.consume_kw("LIMIT") {
            let count = match self.next().cloned() {
                Some(SqlToken {
                    kind: SqlTokenKind::Int(n),
                    ..
                }) if n >= 0 => usize::try_from(n)
                    .map_err(|_| VartaError::resource_limit("LIMIT exceeds usize"))?,
                _ => {
                    return Err(VartaError::invalid_query(
                        "expected non-negative integer LIMIT",
                    ))
                }
            };
            stages.push(IrStage::Limit(count));
        }

        if self.consume_kw("OFFSET") {
            return Err(VartaError::unsupported_feature(
                "OFFSET is not supported in SQL S1",
            ));
        }

        Ok(IrQuery {
            collection: table,
            mode: SemanticMode::Sql,
            stages,
        })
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
        if self.peek_kind() == Some(&SqlTokenKind::LParen) {
            self.next();
            let inner = self.parse_or_expr(depth + 1)?;
            self.expect_kind(&SqlTokenKind::RParen, "')'")?;
            return Ok(inner);
        }

        let field = self.parse_dotted_name("column name")?;
        if self.consume_kw("IS") {
            let negated = self.consume_kw("NOT");
            self.expect_kw("NULL")?;
            // SQL IS NULL matches both present null and missing field.
            let is_null_or_missing =
                Expr::Or(vec![Expr::IsNull(field.clone()), Expr::IsMissing(field)]);
            return Ok(if negated {
                Expr::Not(Box::new(is_null_or_missing))
            } else {
                is_null_or_missing
            });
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
        let value = self.parse_value_expr()?;
        Ok(Expr::Compare { field, op, value })
    }

    fn parse_value_expr(&mut self) -> Result<ValueExpr> {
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
                if s.eq_ignore_ascii_case("TRUE") {
                    Ok(ValueExpr::Literal(Value::Bool(true)))
                } else if s.eq_ignore_ascii_case("FALSE") {
                    Ok(ValueExpr::Literal(Value::Bool(false)))
                } else if s.eq_ignore_ascii_case("NULL") {
                    Ok(ValueExpr::Literal(Value::Null))
                } else {
                    Err(VartaError::invalid_query(format!(
                        "unexpected identifier '{s}' in SQL value position at byte {offset}"
                    )))
                }
            }
            Some(tok) => Err(VartaError::invalid_query(format!(
                "expected SQL literal or $N parameter, found {:?} at byte {}",
                tok.kind, tok.offset
            ))),
            None => Err(VartaError::invalid_query("expected SQL value")),
        }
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
            IrStatement::CreateIndex { .. }
        ));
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
        assert_eq!(
            parse_sql_to_ir("SELECT DISTINCT name FROM users;", &limits)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedFeature
        );
        assert_eq!(
            parse_sql_to_ir("SELECT * FROM users LIMIT 10 OFFSET 5;", &limits)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedFeature
        );
    }

    proptest! {
        #[test]
        fn prop_sql_parser_never_panics_on_arbitrary_input(s in ".*") {
            let _ = parse_sql_to_ir(&s, &VqlLimits::default());
        }
    }
}
