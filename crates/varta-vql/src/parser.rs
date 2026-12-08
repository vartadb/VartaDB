//! Recursive descent VQL P1 parser with depth bounds and single-statement enforcement.

use std::collections::BTreeMap;

use varta_types::{Result, Value, VartaError};

use crate::ast::{
    AggFunc, AggSpec, Comparator, Expr, JoinSpec, QueryStmt, SortSpec, Statement, ValueExpr,
};
use crate::lexer::{tokenize, Span, Token, TokenKind, VqlLimits};

/// Parses a single VQL statement. Rejects empty input or trailing statements.
pub fn parse_statement(input: &str, limits: &VqlLimits) -> Result<Statement> {
    let tokens = tokenize(input, limits)?;
    if tokens.is_empty() {
        return Err(VartaError::invalid_query("empty VQL statement"));
    }
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        limits,
    };
    let stmt = parser.parse_stmt(1)?;
    if let Some(tok) = parser.peek() {
        return Err(VartaError::invalid_query(format!(
            "unexpected trailing token {:?} at byte {} (only one statement allowed per request)",
            tok.kind, tok.span.start
        )));
    }
    Ok(stmt)
}

/// Parses a sequence of VQL statements (used for `.vql` fixture scripts and CLI batches).
pub fn parse_script(input: &str, limits: &VqlLimits) -> Result<Vec<Statement>> {
    let tokens = tokenize(input, limits)?;
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        limits,
    };
    let mut stmts = Vec::new();
    while parser.peek().is_some() {
        stmts.push(parser.parse_stmt(1)?);
    }
    Ok(stmts)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    limits: &'a VqlLimits,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&Token> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn current_offset(&self) -> usize {
        self.peek()
            .map(|t| t.span.start)
            .or_else(|| self.tokens.last().map(|t| t.span.end))
            .unwrap_or(0)
    }

    fn check_depth(&self, depth: usize) -> Result<()> {
        if depth > self.limits.max_expr_depth {
            return Err(VartaError::resource_limit(format!(
                "VQL nesting depth exceeds max_expr_depth ({})",
                self.limits.max_expr_depth
            )));
        }
        Ok(())
    }

    fn expect_ident(&mut self, context: &str) -> Result<String> {
        let off = self.current_offset();
        match self.next() {
            Some(Token {
                kind: TokenKind::Ident(name),
                ..
            }) => Ok(name.clone()),
            Some(tok) => Err(VartaError::invalid_query(format!(
                "expected identifier for {context}, found {:?} at byte {}",
                tok.kind, tok.span.start
            ))),
            None => Err(VartaError::invalid_query(format!(
                "expected identifier for {context} at byte {off}"
            ))),
        }
    }

    fn expect_kind(&mut self, expected: TokenKind, label: &str) -> Result<Span> {
        let off = self.current_offset();
        match self.next() {
            Some(tok) if tok.kind == expected => Ok(tok.span),
            Some(tok) => Err(VartaError::invalid_query(format!(
                "expected {label}, found {:?} at byte {}",
                tok.kind, tok.span.start
            ))),
            None => Err(VartaError::invalid_query(format!(
                "expected {label} at byte {off}"
            ))),
        }
    }

    fn parse_stmt(&mut self, depth: usize) -> Result<Statement> {
        self.check_depth(depth)?;
        let Some(tok) = self.peek().cloned() else {
            return Err(VartaError::invalid_query("unexpected end of input"));
        };

        match tok.kind {
            TokenKind::Explain => {
                self.next();
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Explain)) {
                    return Err(VartaError::invalid_query("nested explain is not allowed"));
                }
                let inner = self.parse_stmt(depth + 1)?;
                Ok(Statement::Explain(Box::new(inner)))
            }
            TokenKind::Begin => {
                self.next();
                Ok(Statement::Begin)
            }
            TokenKind::Commit => {
                self.next();
                Ok(Statement::Commit)
            }
            TokenKind::Rollback => {
                self.next();
                Ok(Statement::Rollback)
            }
            TokenKind::Create => {
                self.next();
                match self.next().map(|t| t.kind.clone()) {
                    Some(TokenKind::Collection) => {
                        let collection = self.expect_ident("collection name")?;
                        Ok(Statement::CreateCollection { collection })
                    }
                    Some(TokenKind::Index) => {
                        let collection = self.expect_ident("collection name")?;
                        self.expect_kind(TokenKind::Dot, "'.'")?;
                        let field = self.expect_ident("index field name")?;
                        Ok(Statement::CreateIndex { collection, field })
                    }
                    other => Err(VartaError::invalid_query(format!(
                        "expected 'collection' or 'index' after 'create', found {other:?}"
                    ))),
                }
            }
            TokenKind::Ident(collection) => {
                self.next();
                self.parse_collection_pipeline(collection, depth)
            }
            other => Err(VartaError::invalid_query(format!(
                "unexpected token {other:?} at byte {}",
                tok.span.start
            ))),
        }
    }

    fn parse_query_pipeline(&mut self, collection: String, depth: usize) -> Result<QueryStmt> {
        let mut filter: Option<Expr> = None;
        if self.peek_dot_method(&[TokenKind::Where]) {
            self.next(); // '.'
            self.next(); // 'where'
            self.expect_kind(TokenKind::LParen, "'('")?;
            filter = Some(self.parse_or_expr(depth + 1)?);
            self.expect_kind(TokenKind::RParen, "')'")?;
        }

        let mut join: Option<JoinSpec> = None;
        if self.peek_dot_method(&[TokenKind::Join]) {
            self.next(); // '.'
            self.next(); // 'join'
            self.expect_kind(TokenKind::LParen, "'('")?;
            let right_collection = self.expect_ident("joined collection name")?;
            self.expect_kind(TokenKind::Comma, "','")?;
            let left_field = self.expect_ident("left join field")?;
            self.expect_kind(TokenKind::EqEq, "'=='")?;
            let right_field = self.expect_ident("right join field")?;
            self.expect_kind(TokenKind::RParen, "')'")?;
            join = Some(JoinSpec {
                right_collection,
                left_field,
                right_field,
            });
        }

        let mut group_by: Option<Vec<String>> = None;
        if self.peek_dot_method(&[TokenKind::GroupBy]) {
            self.next(); // '.'
            self.next(); // 'group_by'
            self.expect_kind(TokenKind::LParen, "'('")?;
            let mut fields = Vec::new();
            fields.push(self.expect_ident("group_by field")?);
            while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                self.next();
                fields.push(self.expect_ident("group_by field")?);
            }
            self.expect_kind(TokenKind::RParen, "')'")?;
            group_by = Some(fields);
        }

        let mut agg: Option<Vec<AggSpec>> = None;
        if self.peek_dot_method(&[TokenKind::Agg]) {
            self.next(); // '.'
            self.next(); // 'agg'
            self.expect_kind(TokenKind::LParen, "'('")?;
            let mut specs = Vec::new();
            loop {
                let alias = self.expect_ident("aggregate alias")?;
                self.expect_kind(TokenKind::Eq, "'='")?;
                let func_name = self.expect_ident("aggregate function")?;
                let func = match func_name.as_str() {
                    "count" => AggFunc::Count,
                    "sum" => AggFunc::Sum,
                    "min" => AggFunc::Min,
                    "max" => AggFunc::Max,
                    "avg" => AggFunc::Avg,
                    other => {
                        return Err(VartaError::invalid_query(format!(
                            "unknown aggregate function '{other}' (expected count, sum, min, max, avg)"
                        )));
                    }
                };
                self.expect_kind(TokenKind::LParen, "'('")?;
                let field = if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                    if func != AggFunc::Count {
                        return Err(VartaError::invalid_query(format!(
                            "aggregate function '{func_name}' requires a field argument"
                        )));
                    }
                    None
                } else {
                    Some(self.expect_ident("aggregate target field")?)
                };
                self.expect_kind(TokenKind::RParen, "')'")?;
                specs.push(AggSpec { alias, func, field });
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                    self.next();
                } else {
                    break;
                }
            }
            self.expect_kind(TokenKind::RParen, "')'")?;
            agg = Some(specs);
        }

        let mut select: Option<Vec<String>> = None;
        if self.peek_dot_method(&[TokenKind::Select]) {
            self.next(); // '.'
            self.next(); // 'select'
            self.expect_kind(TokenKind::LParen, "'('")?;
            let mut fields = Vec::new();
            fields.push(self.expect_ident("projected field")?);
            while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                self.next();
                fields.push(self.expect_ident("projected field")?);
            }
            self.expect_kind(TokenKind::RParen, "')'")?;
            select = Some(fields);
        }

        let mut sort: Option<SortSpec> = None;
        if self.peek_dot_method(&[TokenKind::Sort]) {
            self.next(); // '.'
            self.next(); // 'sort'
            self.expect_kind(TokenKind::LParen, "'('")?;
            let field = self.expect_ident("sort field")?;
            let desc = match self.peek().map(|t| &t.kind) {
                Some(TokenKind::Asc) => {
                    self.next();
                    false
                }
                Some(TokenKind::Desc) => {
                    self.next();
                    true
                }
                _ => false,
            };
            self.expect_kind(TokenKind::RParen, "')'")?;
            sort = Some(SortSpec { field, desc });
        }

        let mut limit: Option<usize> = None;
        if self.peek_dot_method(&[TokenKind::Limit]) {
            self.next(); // '.'
            self.next(); // 'limit'
            self.expect_kind(TokenKind::LParen, "'('")?;
            let count = match self.next() {
                Some(Token {
                    kind: TokenKind::Int(n),
                    span,
                }) => {
                    if *n < 0 {
                        return Err(VartaError::invalid_query(format!(
                            "limit must be non-negative at byte {}",
                            span.start
                        )));
                    }
                    usize::try_from(*n).map_err(|_| {
                        VartaError::resource_limit("limit integer exceeds platform usize")
                    })?
                }
                Some(tok) => {
                    return Err(VartaError::invalid_query(format!(
                        "expected integer limit, found {:?} at byte {}",
                        tok.kind, tok.span.start
                    )));
                }
                None => return Err(VartaError::invalid_query("expected integer limit")),
            };
            self.expect_kind(TokenKind::RParen, "')'")?;
            limit = Some(count);
        }

        let mut union_with: Option<Box<QueryStmt>> = None;
        if self.peek_dot_method(&[TokenKind::Union]) {
            if depth >= self.limits.max_expr_depth {
                return Err(VartaError::resource_limit(
                    "union nesting exceeds max_expr_depth",
                ));
            }
            self.next(); // '.'
            self.next(); // 'union'
            self.expect_kind(TokenKind::LParen, "'('")?;
            let right_coll = self.expect_ident("union right collection")?;
            let right_q = self.parse_query_pipeline(right_coll, depth + 1)?;
            self.expect_kind(TokenKind::RParen, "')'")?;
            union_with = Some(Box::new(right_q));
        }

        // Reject unsupported methods (e.g. P3+ vector_search/graph_traverse) with explicit error if `.` follows
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Dot)) {
            let next_ident = self.tokens.get(self.pos + 1).map(|t| &t.kind);
            return Err(VartaError::unsupported(format!(
                "unsupported pipeline method {next_ident:?} in VQL P2"
            )));
        }

        Ok(QueryStmt {
            collection,
            filter,
            join,
            group_by,
            agg,
            select,
            sort,
            limit,
            union_with,
        })
    }

    fn parse_collection_pipeline(&mut self, collection: String, depth: usize) -> Result<Statement> {
        // Optional `.insert(...)` or `.get(...)`
        if self.peek_dot_method(&[TokenKind::Insert, TokenKind::Get]) {
            self.next(); // '.'
            match self.next().map(|t| t.kind.clone()) {
                Some(TokenKind::Insert) => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let object = self.parse_object(depth + 1)?;
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    return Ok(Statement::Insert { collection, object });
                }
                Some(TokenKind::Get) => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let id = self.parse_value_expr(depth + 1)?;
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    return Ok(Statement::Get { collection, id });
                }
                _ => unreachable!(),
            }
        }

        // Unfiltered `.update(...)` or `.delete()` is explicitly forbidden.
        if self.peek_dot_method(&[TokenKind::Update, TokenKind::Delete]) {
            return Err(VartaError::invalid_query(
                "unfiltered update/delete is forbidden; add .where(...) before mutating",
            ));
        }

        // Check for `.where(...)` followed by `.update(...)` or `.delete()`.
        if self.peek_dot_method(&[TokenKind::Where]) {
            let saved_pos = self.pos;
            self.next(); // '.'
            self.next(); // 'where'
            self.expect_kind(TokenKind::LParen, "'('")?;
            let filter = self.parse_or_expr(depth + 1)?;
            self.expect_kind(TokenKind::RParen, "')'")?;

            if self.peek_dot_method(&[TokenKind::Update, TokenKind::Delete]) {
                self.next(); // '.'
                match self.next().map(|t| t.kind.clone()) {
                    Some(TokenKind::Update) => {
                        self.expect_kind(TokenKind::LParen, "'('")?;
                        let patch = self.parse_object(depth + 1)?;
                        self.expect_kind(TokenKind::RParen, "')'")?;
                        return Ok(Statement::Update {
                            collection,
                            filter,
                            patch,
                        });
                    }
                    Some(TokenKind::Delete) => {
                        self.expect_kind(TokenKind::LParen, "'('")?;
                        self.expect_kind(TokenKind::RParen, "')'")?;
                        return Ok(Statement::Delete { collection, filter });
                    }
                    _ => unreachable!(),
                }
            }
            // Otherwise rewind and parse full read query pipeline.
            self.pos = saved_pos;
        }

        let query = self.parse_query_pipeline(collection, depth)?;
        Ok(Statement::Query(query))
    }

    fn peek_dot_method(&self, methods: &[TokenKind]) -> bool {
        matches!(
            self.tokens.get(self.pos).map(|t| &t.kind),
            Some(TokenKind::Dot)
        ) && self
            .tokens
            .get(self.pos + 1)
            .is_some_and(|t| methods.contains(&t.kind))
    }

    fn parse_or_expr(&mut self, depth: usize) -> Result<Expr> {
        self.check_depth(depth)?;
        let mut parts = vec![self.parse_and_expr(depth + 1)?];
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Or)) {
            self.next();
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
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::And)) {
            self.next();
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
        let Some(tok) = self.peek().cloned() else {
            return Err(VartaError::invalid_query("expected expression atom"));
        };
        match tok.kind {
            TokenKind::LParen => {
                self.next();
                let expr = self.parse_or_expr(depth + 1)?;
                self.expect_kind(TokenKind::RParen, "')'")?;
                Ok(expr)
            }
            TokenKind::Not => {
                self.next();
                let inner = self.parse_atom(depth + 1)?;
                Ok(Expr::Not(Box::new(inner)))
            }
            TokenKind::IsNull => {
                self.next();
                self.expect_kind(TokenKind::LParen, "'('")?;
                let field = self.expect_ident("field name")?;
                self.expect_kind(TokenKind::RParen, "')'")?;
                Ok(Expr::IsNull(field))
            }
            TokenKind::IsMissing => {
                self.next();
                self.expect_kind(TokenKind::LParen, "'('")?;
                let field = self.expect_ident("field name")?;
                self.expect_kind(TokenKind::RParen, "')'")?;
                Ok(Expr::IsMissing(field))
            }
            TokenKind::Ident(field) => {
                self.next();
                let op = match self.next().map(|t| t.kind.clone()) {
                    Some(TokenKind::EqEq) => Comparator::Eq,
                    Some(TokenKind::NotEq) => Comparator::Ne,
                    Some(TokenKind::GtEq) => Comparator::Ge,
                    Some(TokenKind::LtEq) => Comparator::Le,
                    Some(TokenKind::Gt) => Comparator::Gt,
                    Some(TokenKind::Lt) => Comparator::Lt,
                    other => {
                        return Err(VartaError::invalid_query(format!(
                            "expected comparator after field '{field}', found {other:?}"
                        )));
                    }
                };
                let value = self.parse_value_expr(depth + 1)?;
                Ok(Expr::Compare { field, op, value })
            }
            other => Err(VartaError::invalid_query(format!(
                "unexpected token {other:?} in expression at byte {}",
                tok.span.start
            ))),
        }
    }

    fn parse_value_expr(&mut self, depth: usize) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        let Some(tok) = self.next().cloned() else {
            return Err(VartaError::invalid_query("expected value or parameter"));
        };
        match tok.kind {
            TokenKind::Param(name) => Ok(ValueExpr::Param(name)),
            TokenKind::Null => Ok(ValueExpr::Literal(Value::Null)),
            TokenKind::True => Ok(ValueExpr::Literal(Value::Bool(true))),
            TokenKind::False => Ok(ValueExpr::Literal(Value::Bool(false))),
            TokenKind::Int(i) => Ok(ValueExpr::Literal(Value::Int(i))),
            TokenKind::Float(f) => Ok(ValueExpr::Literal(Value::Float(f))),
            TokenKind::String(s) => Ok(ValueExpr::Literal(Value::String(s))),
            TokenKind::LBracket => {
                let mut items = Vec::new();
                if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBracket)) {
                    items.push(self.parse_value_expr(depth + 1)?);
                    while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                        self.next();
                        items.push(self.parse_value_expr(depth + 1)?);
                    }
                }
                self.expect_kind(TokenKind::RBracket, "']'")?;
                Ok(ValueExpr::Array(items))
            }
            TokenKind::LBrace => {
                // Step back one token so `parse_object` consumes `{`
                self.pos -= 1;
                let obj = self.parse_object(depth + 1)?;
                Ok(ValueExpr::Object(obj))
            }
            other => Err(VartaError::invalid_query(format!(
                "expected value literal or $parameter, found {other:?} at byte {}",
                tok.span.start
            ))),
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<BTreeMap<String, ValueExpr>> {
        self.check_depth(depth)?;
        self.expect_kind(TokenKind::LBrace, "'{'")?;
        let mut map = BTreeMap::new();
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBrace)) {
            loop {
                let key = match self.next() {
                    Some(Token {
                        kind: TokenKind::String(k),
                        ..
                    }) => k.clone(),
                    Some(tok) => {
                        return Err(VartaError::invalid_query(format!(
                            "expected double-quoted object key, found {:?} at byte {}",
                            tok.kind, tok.span.start
                        )));
                    }
                    None => return Err(VartaError::invalid_query("expected object key")),
                };
                if map.contains_key(&key) {
                    return Err(VartaError::invalid_query(format!(
                        "duplicate object key '{key}' is forbidden"
                    )));
                }
                self.expect_kind(TokenKind::Colon, "':'")?;
                let val = self.parse_value_expr(depth + 1)?;
                map.insert(key, val);

                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                    self.next();
                } else {
                    break;
                }
            }
        }
        self.expect_kind(TokenKind::RBrace, "'}'")?;
        Ok(map)
    }
}
