//! Recursive descent VQL P1 parser with depth bounds and single-statement enforcement.

use std::collections::BTreeMap;

use varta_types::{Result, Value, VartaError};

use crate::ast::{
    AggFunc, AggSpec, BinaryOp, CastType, Comparator, EnsureTarget, Expr, JoinSpec, JoinType,
    LimitSpec, PipelineStage, ProjectionItem, QueryStmt, ScalarFunc, SortSpec, Statement,
    ValueExpr, VartaqlDialect,
};
use crate::lexer::{tokenize, Span, Token, TokenKind, VqlLimits};

/// Parses a single VQL statement under VartaQL v0.4 rules. Rejects empty input or trailing statements.
pub fn parse_statement(input: &str, limits: &VqlLimits) -> Result<Statement> {
    parse_statement_with_dialect(input, VartaqlDialect::V0_4, limits)
}

/// Parses a single VQL statement under the requested [`VartaqlDialect`]. Rejects empty input or trailing statements.
pub fn parse_statement_with_dialect(
    input: &str,
    dialect: VartaqlDialect,
    limits: &VqlLimits,
) -> Result<Statement> {
    let tokens = tokenize(input, limits)?;
    if tokens.is_empty() {
        return Err(VartaError::invalid_query("empty VQL statement"));
    }
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        dialect,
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

/// Parses a sequence of VQL statements under VartaQL v0.4 rules (used for `.vql` fixture scripts and CLI batches).
pub fn parse_script(input: &str, limits: &VqlLimits) -> Result<Vec<Statement>> {
    parse_script_with_dialect(input, VartaqlDialect::V0_4, limits)
}

/// Parses a sequence of VQL statements under the requested [`VartaqlDialect`].
pub fn parse_script_with_dialect(
    input: &str,
    dialect: VartaqlDialect,
    limits: &VqlLimits,
) -> Result<Vec<Statement>> {
    let tokens = tokenize(input, limits)?;
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        dialect,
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
    dialect: VartaqlDialect,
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

    fn expect_ident_with_quoted(&mut self, context: &str) -> Result<(String, bool)> {
        let off = self.current_offset();
        match self.next() {
            Some(Token {
                kind: TokenKind::Ident(name),
                ..
            }) => Ok((name.clone(), false)),
            Some(Token {
                kind: TokenKind::QuotedIdent(name),
                ..
            }) => Ok((name.clone(), true)),
            Some(Token {
                kind: TokenKind::Collection,
                ..
            }) => Ok(("collection".to_string(), false)),
            Some(Token {
                kind: TokenKind::Index,
                ..
            }) => Ok(("index".to_string(), false)),
            Some(Token {
                kind: TokenKind::Asc,
                ..
            }) => Ok(("asc".to_string(), false)),
            Some(Token {
                kind: TokenKind::Desc,
                ..
            }) => Ok(("desc".to_string(), false)),
            Some(tok) => Err(VartaError::invalid_query(format!(
                "expected identifier for {context}, found {:?} at byte {}",
                tok.kind, tok.span.start
            ))),
            None => Err(VartaError::invalid_query(format!(
                "expected identifier for {context} at byte {off}"
            ))),
        }
    }

    fn expect_ident(&mut self, context: &str) -> Result<String> {
        self.expect_ident_with_quoted(context).map(|(name, _)| name)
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
            TokenKind::QuotedIdent(collection) => {
                self.next();
                self.parse_collection_pipeline(collection, depth)
            }
            TokenKind::Ident(collection) => {
                if collection == "transaction"
                    && matches!(
                        self.tokens.get(self.pos + 1).map(|t| &t.kind),
                        Some(TokenKind::Colon)
                    )
                {
                    self.next(); // 'transaction'
                    self.next(); // ':'
                    return self.parse_transaction_block(depth + 1);
                }
                if collection == "ensure" {
                    self.next(); // 'ensure'
                    return self.parse_ensure_stmt(depth + 1);
                }
                if collection == "drop"
                    && matches!(
                        self.tokens.get(self.pos + 1).map(|t| &t.kind),
                        Some(TokenKind::Collection)
                    )
                {
                    self.next(); // 'drop'
                    self.next(); // 'collection'
                    let if_exists = if matches!(
                        self.peek().map(|t| &t.kind),
                        Some(TokenKind::Ident(s)) if s == "if"
                    ) {
                        self.next();
                        match self.next().map(|t| &t.kind) {
                            Some(TokenKind::Ident(s)) if s == "exists" => true,
                            other => {
                                return Err(VartaError::invalid_query(format!(
                                    "expected 'exists' after 'if', found {other:?}"
                                )));
                            }
                        }
                    } else {
                        false
                    };
                    let target = self.expect_ident("collection name")?;
                    return Ok(Statement::DropCollection {
                        collection: target,
                        if_exists,
                    });
                }
                self.next();
                self.parse_collection_pipeline(collection, depth)
            }
            other => Err(VartaError::invalid_query(format!(
                "unexpected token {other:?} at byte {}",
                tok.span.start
            ))),
        }
    }

    fn parse_query_pipeline(
        &mut self,
        collection: String,
        alias: Option<String>,
        depth: usize,
    ) -> Result<QueryStmt> {
        let mut stages: Vec<PipelineStage> = Vec::new();
        let mut saw_legacy_limit = false;
        let mut saw_legacy_select = false;
        let stage_methods = [
            "where",
            "join",
            "group",
            "group_by",
            "aggregate",
            "agg",
            "select",
            "sort",
            "take",
            "limit",
            "union",
            "as_of",
        ];

        while self.peek_dot_ident(&stage_methods) {
            self.next(); // '.'
            let Some(method_tok) = self.next().cloned() else {
                break;
            };
            let TokenKind::Ident(method_name) = method_tok.kind else {
                break;
            };
            if self.dialect == VartaqlDialect::V0_2Legacy {
                if saw_legacy_limit
                    && matches!(
                        method_name.as_str(),
                        "where" | "join" | "group" | "group_by" | "aggregate" | "agg" | "sort"
                    )
                {
                    return Err(VartaError::invalid_query(format!(
                        "legacy 0.2 stage order '.limit(...)' before '.{method_name}(...)' is not semantically equivalent to VartaQL v0.4 ordered pipelines; reorder stages explicitly and migrate '.limit(...)' to '.take(...)'"
                    )));
                }
                if saw_legacy_select
                    && matches!(
                        method_name.as_str(),
                        "join" | "group" | "group_by" | "aggregate" | "agg"
                    )
                {
                    return Err(VartaError::invalid_query(format!(
                        "legacy 0.2 stage order '.select(...)' before '.{method_name}(...)' is not semantically equivalent to VartaQL v0.4 ordered pipelines; place '.select(...)' after relational/aggregation stages"
                    )));
                }
            }
            match method_name.as_str() {
                "where" => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let expr = self.parse_or_expr(depth + 1)?;
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    stages.push(PipelineStage::Where(expr));
                }
                "join" => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let right_collection = self.expect_ident("joined collection name")?;
                    let right_alias = if matches!(
                        self.peek().map(|t| &t.kind),
                        Some(TokenKind::Ident(s)) if s == "as"
                    ) {
                        self.next();
                        Some(self.expect_ident("joined collection alias")?)
                    } else {
                        None
                    };
                    self.expect_kind(TokenKind::Comma, "','")?;
                    if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Ident(s)) if s == "on")
                        && matches!(
                            self.tokens.get(self.pos + 1).map(|t| &t.kind),
                            Some(TokenKind::Eq)
                        )
                    {
                        self.next(); // 'on'
                        self.next(); // '='
                    }
                    let left_field = self.parse_path("left join field")?;
                    self.expect_kind(TokenKind::EqEq, "'=='")?;
                    let right_field = self.parse_path("right join field")?;
                    let mut join_type = JoinType::Inner;
                    if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                        self.next();
                        let opt = self.expect_ident("join option")?;
                        if opt != "type" {
                            return Err(VartaError::invalid_query(format!(
                                "unknown join option '{opt}' (expected 'type')"
                            )));
                        }
                        self.expect_kind(TokenKind::Eq, "'='")?;
                        let jt = match self.next().map(|t| t.kind.clone()) {
                            Some(TokenKind::String(s)) => s,
                            other => {
                                return Err(VartaError::invalid_query(format!(
                                    "expected string literal for join type, found {other:?}"
                                )));
                            }
                        };
                        join_type = match jt.as_str() {
                            "inner" => JoinType::Inner,
                            "left" => JoinType::Left,
                            "right" | "full" | "cross" => {
                                return Err(VartaError::unsupported_feature(format!(
                                    "join type '{jt}' is not supported in P2 (supported: 'inner', 'left')"
                                )));
                            }
                            other => {
                                return Err(VartaError::invalid_query(format!(
                                    "unknown join type '{other}' (expected 'inner' or 'left')"
                                )));
                            }
                        };
                    }
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    stages.push(PipelineStage::Join(JoinSpec {
                        right_collection,
                        right_alias,
                        left_field,
                        right_field,
                        join_type,
                        extra_on: None,
                    }));
                }
                "group_by" if self.dialect == VartaqlDialect::V0_4 => {
                    return Err(VartaError::invalid_query(
                        "'.group_by(...)' is deprecated and rejected in VartaQL v0.4; use '.group(...)' or negotiate language_version '0.2-legacy'",
                    ));
                }
                "group" | "group_by" => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let mut fields = Vec::new();
                    fields.push(self.parse_path("group field")?);
                    while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                        self.next();
                        fields.push(self.parse_path("group field")?);
                    }
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    stages.push(PipelineStage::GroupBy(fields));
                }
                "agg" if self.dialect == VartaqlDialect::V0_4 => {
                    return Err(VartaError::invalid_query(
                        "'.agg(...)' is deprecated and rejected in VartaQL v0.4; use '.aggregate(...)' or negotiate language_version '0.2-legacy'",
                    ));
                }
                "aggregate" | "agg" => {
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
                        let field =
                            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                                if func != AggFunc::Count {
                                    return Err(VartaError::invalid_query(format!(
                                        "aggregate function '{func_name}' requires a field argument"
                                    )));
                                }
                                None
                            } else {
                                Some(self.parse_path("aggregate target field")?)
                            };
                        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                            return Err(VartaError::invalid_query(format!(
                                "aggregate function '{func_name}' accepts at most 1 argument"
                            )));
                        }
                        self.expect_kind(TokenKind::RParen, "')'")?;
                        specs.push(AggSpec { alias, func, field });
                        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                            self.next();
                        } else {
                            break;
                        }
                    }
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    stages.push(PipelineStage::Agg(specs));
                }
                "select" => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let mut items = Vec::new();
                    let mut seen_names = std::collections::BTreeSet::new();
                    loop {
                        let (first, _) =
                            self.expect_ident_with_quoted("projected field or alias")?;
                        let item = if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Eq)) {
                            self.next(); // '='
                            let rhs = self.parse_value_expr(depth + 1)?;
                            match rhs {
                                ValueExpr::Field(path) => ProjectionItem {
                                    output_name: first,
                                    path,
                                    expr: None,
                                },
                                computed => ProjectionItem {
                                    output_name: first,
                                    path: String::new(),
                                    expr: Some(computed),
                                },
                            }
                        } else {
                            let mut last_seg = first.clone();
                            let mut path = first;
                            while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Dot)) {
                                self.next();
                                let seg = self.expect_ident("nested field")?;
                                last_seg = seg.clone();
                                path.push('.');
                                path.push_str(&seg);
                            }
                            ProjectionItem {
                                output_name: last_seg,
                                path,
                                expr: None,
                            }
                        };
                        if !seen_names.insert(item.output_name.clone()) {
                            return Err(VartaError::invalid_query(format!(
                                "duplicate projection output name '{}'",
                                item.output_name
                            )));
                        }
                        items.push(item);
                        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                            self.next();
                        } else {
                            break;
                        }
                    }
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    if self.dialect == VartaqlDialect::V0_2Legacy {
                        saw_legacy_select = true;
                    }
                    stages.push(PipelineStage::Select(items));
                }
                "sort" => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let mut specs = Vec::new();
                    loop {
                        let field = self.parse_path("sort field")?;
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
                        specs.push(SortSpec { field, desc });
                        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                            self.next();
                        } else {
                            break;
                        }
                    }
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    stages.push(PipelineStage::Sort(specs));
                }
                "limit" if self.dialect == VartaqlDialect::V0_4 => {
                    return Err(VartaError::invalid_query(
                        "'.limit(...)' is deprecated and rejected in VartaQL v0.4; use '.take(...)' or negotiate language_version '0.2-legacy'",
                    ));
                }
                "take" | "limit" => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let spec = match self.next() {
                        Some(Token {
                            kind: TokenKind::Int(n),
                            span,
                        }) => {
                            if *n < 0 {
                                return Err(VartaError::invalid_query(format!(
                                    "take/limit must be non-negative at byte {}",
                                    span.start
                                )));
                            }
                            let count = usize::try_from(*n).map_err(|_| {
                                VartaError::resource_limit(
                                    "take/limit integer exceeds platform usize",
                                )
                            })?;
                            LimitSpec::Literal(count)
                        }
                        Some(Token {
                            kind: TokenKind::Param(name),
                            ..
                        }) => LimitSpec::Param(name.clone()),
                        Some(tok) => {
                            return Err(VartaError::invalid_query(format!(
                                "expected integer or $parameter in take/limit, found {:?} at byte {}",
                                tok.kind, tok.span.start
                            )));
                        }
                        None => {
                            return Err(VartaError::invalid_query(
                                "expected integer or $parameter in take/limit",
                            ))
                        }
                    };
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    if self.dialect == VartaqlDialect::V0_2Legacy && method_name == "limit" {
                        saw_legacy_limit = true;
                    }
                    stages.push(PipelineStage::Limit(spec));
                }
                "union" => {
                    if depth >= self.limits.max_expr_depth {
                        return Err(VartaError::resource_limit(
                            "union nesting exceeds max_expr_depth",
                        ));
                    }
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let right_coll = self.expect_ident("union right collection")?;
                    let right_alias = if matches!(
                        self.peek().map(|t| &t.kind),
                        Some(TokenKind::Ident(s)) if s == "as"
                    ) {
                        self.next();
                        Some(self.expect_ident("union right alias")?)
                    } else {
                        None
                    };
                    let right_q = self.parse_query_pipeline(right_coll, right_alias, depth + 1)?;
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    stages.push(PipelineStage::Union(Box::new(right_q)));
                }
                "as_of" => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let seq = match self.next() {
                        Some(Token {
                            kind: TokenKind::Int(n),
                            ..
                        }) if *n >= 0 => *n as u64,
                        _ => {
                            return Err(VartaError::invalid_query(
                                "expected non-negative commit sequence in .as_of(...)",
                            ));
                        }
                    };
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    stages.push(PipelineStage::AsOf(seq));
                }
                other => {
                    return Err(VartaError::unsupported(format!(
                        "unsupported pipeline method '.{other}(...)' in VartaQL"
                    )));
                }
            }
        }

        // Reject unsupported methods (e.g. P3+ vector_search/graph_traverse) with explicit error if `.` follows
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Dot)) {
            let next_ident = self.tokens.get(self.pos + 1).map(|t| &t.kind);
            return Err(VartaError::unsupported(format!(
                "unsupported pipeline method {next_ident:?} in VartaQL"
            )));
        }

        Ok(QueryStmt {
            collection,
            alias,
            stages,
        })
    }

    fn parse_path(&mut self, context: &str) -> Result<String> {
        let mut path = self.expect_ident(context)?;
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Dot)) {
            self.next();
            let seg = self.expect_ident("nested field")?;
            path.push('.');
            path.push_str(&seg);
        }
        Ok(path)
    }

    fn parse_collection_pipeline(&mut self, collection: String, depth: usize) -> Result<Statement> {
        let alias = if matches!(
            self.peek().map(|t| &t.kind),
            Some(TokenKind::Ident(s)) if s == "as"
        ) {
            self.next();
            Some(self.expect_ident("collection alias")?)
        } else {
            None
        };

        if alias.is_some() {
            let query = self.parse_query_pipeline(collection, alias, depth)?;
            return Ok(Statement::Query(query));
        }

        // Optional `.insert(...)` or `.get(...)`
        if self.peek_dot_ident(&["insert", "get"]) {
            self.next(); // '.'
            let method = self.next().map(|t| t.kind.clone());
            match method {
                Some(TokenKind::Ident(ref s)) if s == "insert" => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let object = self.parse_object(depth + 1)?;
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    return Ok(Statement::Insert { collection, object });
                }
                Some(TokenKind::Ident(ref s)) if s == "get" => {
                    self.expect_kind(TokenKind::LParen, "'('")?;
                    let id = self.parse_value_expr(depth + 1)?;
                    self.expect_kind(TokenKind::RParen, "')'")?;
                    if self.peek_dot_ident(&["update", "delete", "ensure"]) {
                        self.next(); // '.'
                        match self.next().map(|t| t.kind.clone()) {
                            Some(TokenKind::Ident(ref m)) if m == "update" => {
                                self.expect_kind(TokenKind::LParen, "'('")?;
                                let patch = self.parse_update_patch(depth + 1)?;
                                self.expect_kind(TokenKind::RParen, "')'")?;
                                return Ok(Statement::Update {
                                    collection,
                                    target_id: Some(id),
                                    filter: None,
                                    sort: Vec::new(),
                                    limit: None,
                                    patch,
                                });
                            }
                            Some(TokenKind::Ident(ref m)) if m == "delete" => {
                                self.expect_kind(TokenKind::LParen, "'('")?;
                                self.expect_kind(TokenKind::RParen, "')'")?;
                                return Ok(Statement::Delete {
                                    collection,
                                    target_id: Some(id),
                                    filter: None,
                                    sort: Vec::new(),
                                    limit: None,
                                });
                            }
                            Some(TokenKind::Ident(ref m)) if m == "ensure" => {
                                self.expect_kind(TokenKind::LParen, "'('")?;
                                let predicate = self.parse_or_expr(depth + 1)?;
                                self.expect_kind(TokenKind::RParen, "')'")?;
                                return Ok(Statement::Ensure {
                                    target: EnsureTarget::Get { collection, id },
                                    predicate,
                                });
                            }
                            _ => unreachable!(),
                        }
                    }
                    if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Dot)) {
                        let next_ident = self.tokens.get(self.pos + 1).map(|t| &t.kind);
                        return Err(VartaError::unsupported_feature(format!(
                            "unsupported method after get(...): {next_ident:?}"
                        )));
                    }
                    return Ok(Statement::Get { collection, id });
                }
                other => {
                    return Err(VartaError::invalid_query(format!(
                        "expected collection method 'insert' or 'get', found {other:?}"
                    )));
                }
            }
        }

        // Unfiltered `.update(...)` or `.delete()` is explicitly forbidden.
        if self.peek_dot_ident(&["update", "delete"]) {
            return Err(VartaError::invalid_query(
                "unfiltered update/delete is forbidden; add .where(...) before mutating",
            ));
        }

        // Check for `.where(...)[.sort(...)][.take(...)]` followed by `.update(...)`, `.delete()`, or `.ensure(...)`.
        if self.peek_dot_ident(&["where"]) {
            let saved_pos = self.pos;
            self.next(); // '.'
            self.next(); // 'where'
            self.expect_kind(TokenKind::LParen, "'('")?;
            let mut filter = self.parse_or_expr(depth + 1)?;
            self.expect_kind(TokenKind::RParen, "')'")?;

            while self.peek_dot_ident(&["where"]) {
                self.next(); // '.'
                self.next(); // 'where'
                self.expect_kind(TokenKind::LParen, "'('")?;
                let next_f = self.parse_or_expr(depth + 1)?;
                self.expect_kind(TokenKind::RParen, "')'")?;
                filter = match filter {
                    Expr::And(mut parts) => {
                        parts.push(next_f);
                        Expr::And(parts)
                    }
                    other => Expr::And(vec![other, next_f]),
                };
            }

            let mut sort = Vec::new();
            if self.peek_dot_ident(&["sort"]) {
                self.next(); // '.'
                self.next(); // 'sort'
                self.expect_kind(TokenKind::LParen, "'('")?;
                loop {
                    let field = self.parse_path("sort field")?;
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
                    sort.push(SortSpec { field, desc });
                    if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                        self.next();
                    } else {
                        break;
                    }
                }
                self.expect_kind(TokenKind::RParen, "')'")?;
            }

            let mut limit = None;
            if self.peek_dot_ident(&["take"]) {
                self.next(); // '.'
                self.next(); // 'take'
                self.expect_kind(TokenKind::LParen, "'('")?;
                limit = Some(self.parse_take_spec()?);
                self.expect_kind(TokenKind::RParen, "')'")?;
            } else if self.peek_dot_ident(&["limit"]) && self.dialect == VartaqlDialect::V0_2Legacy
            {
                self.next(); // '.'
                self.next(); // 'limit'
                self.expect_kind(TokenKind::LParen, "'('")?;
                limit = Some(self.parse_take_spec()?);
                self.expect_kind(TokenKind::RParen, "')'")?;
            }

            if self.peek_dot_ident(&["ensure"]) {
                return Err(VartaError::unsupported_feature(
                    "multi-record .where(...).ensure(...) assertions are unsupported under Snapshot Isolation (use single-record get().ensure(...) or P3 M15)",
                ));
            }

            if self.peek_dot_ident(&["update", "delete"]) {
                if !sort.is_empty() && limit.is_none() {
                    return Err(VartaError::invalid_query(
                        "ordered mutation with .sort(...) requires bounded .take(N)",
                    ));
                }
                self.next(); // '.'
                match self.next().map(|t| t.kind.clone()) {
                    Some(TokenKind::Ident(ref s)) if s == "update" => {
                        self.expect_kind(TokenKind::LParen, "'('")?;
                        let patch = self.parse_update_patch(depth + 1)?;
                        self.expect_kind(TokenKind::RParen, "')'")?;
                        return Ok(Statement::Update {
                            collection,
                            target_id: None,
                            filter: Some(filter),
                            sort,
                            limit,
                            patch,
                        });
                    }
                    Some(TokenKind::Ident(ref s)) if s == "delete" => {
                        self.expect_kind(TokenKind::LParen, "'('")?;
                        self.expect_kind(TokenKind::RParen, "')'")?;
                        return Ok(Statement::Delete {
                            collection,
                            target_id: None,
                            filter: Some(filter),
                            sort,
                            limit,
                        });
                    }
                    other => {
                        return Err(VartaError::invalid_query(format!(
                            "expected mutation method 'update' or 'delete', found {other:?}"
                        )));
                    }
                }
            }
            // Otherwise rewind and parse full read query pipeline.
            self.pos = saved_pos;
        }

        let query = self.parse_query_pipeline(collection, None, depth)?;
        Ok(Statement::Query(query))
    }

    fn peek_dot_ident(&self, names: &[&str]) -> bool {
        matches!(
            self.tokens.get(self.pos).map(|t| &t.kind),
            Some(TokenKind::Dot)
        ) && matches!(
            self.tokens.get(self.pos + 1).map(|t| &t.kind),
            Some(TokenKind::Ident(s)) if names.contains(&s.as_str())
        )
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
        let next_is_cmp = matches!(
            self.tokens.get(self.pos + 1).map(|t| &t.kind),
            Some(
                TokenKind::EqEq
                    | TokenKind::NotEq
                    | TokenKind::GtEq
                    | TokenKind::LtEq
                    | TokenKind::Gt
                    | TokenKind::Lt
            )
        );
        match tok.kind {
            TokenKind::LParen => {
                let saved_pos = self.pos;
                self.next();
                match self.parse_or_expr(depth + 1) {
                    Ok(expr) => {
                        if self.expect_kind(TokenKind::RParen, "')'").is_ok()
                            && !matches!(
                                self.peek().map(|t| &t.kind),
                                Some(
                                    TokenKind::EqEq
                                        | TokenKind::NotEq
                                        | TokenKind::GtEq
                                        | TokenKind::LtEq
                                        | TokenKind::Gt
                                        | TokenKind::Lt
                                        | TokenKind::Plus
                                        | TokenKind::Minus
                                        | TokenKind::Star
                                        | TokenKind::Slash
                                        | TokenKind::Percent
                                )
                            )
                        {
                            return Ok(expr);
                        }
                    }
                    Err(e) if e.code == varta_types::ErrorCode::ResourceLimit => {
                        return Err(e);
                    }
                    Err(_) => {}
                }
                self.pos = saved_pos;
                self.parse_comparison_expr(depth)
            }
            TokenKind::Not => {
                self.next();
                let inner = self.parse_atom(depth + 1)?;
                Ok(Expr::Not(Box::new(inner)))
            }
            TokenKind::True if !next_is_cmp => {
                self.next();
                Ok(Expr::BoolLiteral(true))
            }
            TokenKind::False if !next_is_cmp => {
                self.next();
                Ok(Expr::BoolLiteral(false))
            }
            TokenKind::IsNull => {
                self.next();
                self.expect_kind(TokenKind::LParen, "'('")?;
                let field = self.parse_path("field name")?;
                self.expect_kind(TokenKind::RParen, "')'")?;
                Ok(Expr::IsNull(field))
            }
            TokenKind::IsMissing => {
                self.next();
                self.expect_kind(TokenKind::LParen, "'('")?;
                let field = self.parse_path("field name")?;
                self.expect_kind(TokenKind::RParen, "')'")?;
                Ok(Expr::IsMissing(field))
            }
            _ => self.parse_comparison_expr(depth),
        }
    }

    fn parse_comparison_expr(&mut self, depth: usize) -> Result<Expr> {
        let lhs = self.parse_value_expr(depth + 1)?;
        if matches!(lhs, ValueExpr::Literal(_)) {
            return Err(VartaError::invalid_query(
                "P1 predicates require a field path or boolean literal (true/false); literal-to-literal comparisons are not supported",
            ));
        }
        let op = match self.next().map(|t| t.kind.clone()) {
            Some(TokenKind::EqEq) => Comparator::Eq,
            Some(TokenKind::NotEq) => Comparator::Ne,
            Some(TokenKind::GtEq) => Comparator::Ge,
            Some(TokenKind::LtEq) => Comparator::Le,
            Some(TokenKind::Gt) => Comparator::Gt,
            Some(TokenKind::Lt) => Comparator::Lt,
            other => {
                return Err(VartaError::invalid_query(format!(
                    "expected comparator after expression, found {other:?}"
                )));
            }
        };
        let rhs = self.parse_value_expr(depth + 1)?;
        if let ValueExpr::Field(field) = lhs {
            if rhs.is_simple_value() {
                return Ok(Expr::Compare {
                    field,
                    op,
                    value: rhs,
                });
            }
            return Ok(Expr::CompareExpr {
                lhs: ValueExpr::Field(field),
                op,
                rhs,
            });
        }
        Ok(Expr::CompareExpr { lhs, op, rhs })
    }

    fn parse_value_expr(&mut self, depth: usize) -> Result<ValueExpr> {
        self.parse_additive_expr(depth)
    }

    fn parse_additive_expr(&mut self, depth: usize) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        let mut lhs = self.parse_mult_expr(depth + 1)?;
        loop {
            let op = match self.peek().map(|t| &t.kind) {
                Some(TokenKind::Plus) => BinaryOp::Add,
                Some(TokenKind::Minus) => BinaryOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_mult_expr(depth + 1)?;
            lhs = ValueExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_mult_expr(&mut self, depth: usize) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        let mut lhs = self.parse_unary_expr(depth + 1)?;
        loop {
            let op = match self.peek().map(|t| &t.kind) {
                Some(TokenKind::Star) => BinaryOp::Mul,
                Some(TokenKind::Slash) => BinaryOp::Div,
                Some(TokenKind::Percent) => BinaryOp::Rem,
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary_expr(depth + 1)?;
            lhs = ValueExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_unary_expr(&mut self, depth: usize) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::Minus) => {
                self.next();
                let inner = self.parse_unary_expr(depth + 1)?;
                Ok(ValueExpr::UnaryNeg(Box::new(inner)))
            }
            Some(TokenKind::Plus) => {
                self.next();
                self.parse_unary_expr(depth + 1)
            }
            _ => self.parse_primary_value_expr(depth),
        }
    }

    fn parse_primary_value_expr(&mut self, depth: usize) -> Result<ValueExpr> {
        self.check_depth(depth)?;
        let Some(tok) = self.peek().cloned() else {
            return Err(VartaError::invalid_query("expected value or parameter"));
        };
        match tok.kind {
            TokenKind::Param(name) => {
                self.next();
                Ok(ValueExpr::Param(name))
            }
            TokenKind::Null => {
                self.next();
                Ok(ValueExpr::Literal(Value::Null))
            }
            TokenKind::True => {
                self.next();
                Ok(ValueExpr::Literal(Value::Bool(true)))
            }
            TokenKind::False => {
                self.next();
                Ok(ValueExpr::Literal(Value::Bool(false)))
            }
            TokenKind::Int(i) => {
                self.next();
                Ok(ValueExpr::Literal(Value::Int(i)))
            }
            TokenKind::Float(f) => {
                self.next();
                Ok(ValueExpr::Literal(Value::Float(f)))
            }
            TokenKind::String(s) => {
                self.next();
                Ok(ValueExpr::Literal(Value::String(s)))
            }
            TokenKind::LParen => {
                self.next();
                let expr = self.parse_value_expr(depth + 1)?;
                self.expect_kind(TokenKind::RParen, "')'")?;
                Ok(expr)
            }
            TokenKind::LBracket => {
                self.next();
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
                let obj = self.parse_object(depth + 1)?;
                Ok(ValueExpr::Object(obj))
            }
            TokenKind::Ident(ref name)
                if matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(TokenKind::LParen)
                ) =>
            {
                let func_name = name.clone();
                self.next(); // func name
                self.next(); // '('
                self.parse_func_or_special_call(&func_name, depth)
            }
            TokenKind::Ident(_)
            | TokenKind::QuotedIdent(_)
            | TokenKind::Collection
            | TokenKind::Index
            | TokenKind::Asc
            | TokenKind::Desc => {
                let path = self.parse_path("field name")?;
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LParen)) {
                    return Err(VartaError::unsupported_feature(format!(
                        "method or cross-record call '{path}(...)' is not supported inside scalar/ensure expressions"
                    )));
                }
                Ok(ValueExpr::Field(path))
            }
            other => Err(VartaError::invalid_query(format!(
                "expected value literal or $parameter, found {other:?} at byte {}",
                tok.span.start
            ))),
        }
    }

    fn parse_func_or_special_call(&mut self, name: &str, depth: usize) -> Result<ValueExpr> {
        match name {
            "cast" => {
                let inner = self.parse_value_expr(depth + 1)?;
                match self.next().map(|t| &t.kind) {
                    Some(TokenKind::Ident(kw)) if kw == "as" => {}
                    other => {
                        return Err(VartaError::invalid_query(format!(
                            "expected 'as' inside cast(...), found {other:?}"
                        )));
                    }
                }
                let type_ident = self.expect_ident("cast target type")?;
                let target = match type_ident.as_str() {
                    "int" | "i64" => CastType::Int,
                    "float" | "f64" => CastType::Float,
                    "bool" => CastType::Bool,
                    "string" => CastType::String,
                    "decimal" => CastType::Decimal,
                    other => {
                        return Err(VartaError::invalid_query(format!(
                            "unsupported cast target type '{other}'"
                        )));
                    }
                };
                self.expect_kind(TokenKind::RParen, "')'")?;
                Ok(ValueExpr::Cast {
                    expr: Box::new(inner),
                    target,
                })
            }
            "if" => {
                let cond = self.parse_or_expr(depth + 1)?;
                self.expect_kind(TokenKind::Comma, "','")?;
                let then_expr = self.parse_value_expr(depth + 1)?;
                self.expect_kind(TokenKind::Comma, "','")?;
                let else_expr = self.parse_value_expr(depth + 1)?;
                self.expect_kind(TokenKind::RParen, "')'")?;
                Ok(ValueExpr::If {
                    cond: Box::new(cond),
                    then_expr: Box::new(then_expr),
                    else_expr: Box::new(else_expr),
                })
            }
            "lower" | "upper" | "len" | "abs" | "round" | "decimal" => {
                let (func, expected_arity) = match name {
                    "lower" => (ScalarFunc::Lower, 1),
                    "upper" => (ScalarFunc::Upper, 1),
                    "len" => (ScalarFunc::Len, 1),
                    "abs" => (ScalarFunc::Abs, 1),
                    "decimal" => (ScalarFunc::Decimal, 1),
                    "round" => (ScalarFunc::Round, 3),
                    _ => unreachable!(),
                };
                let mut args = Vec::new();
                if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                    args.push(self.parse_value_expr(depth + 1)?);
                    while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                        self.next();
                        args.push(self.parse_value_expr(depth + 1)?);
                    }
                }
                self.expect_kind(TokenKind::RParen, "')'")?;
                if args.len() != expected_arity {
                    return Err(VartaError::invalid_query(format!(
                        "function '{name}' expects {expected_arity} argument(s), got {}",
                        args.len()
                    )));
                }
                Ok(ValueExpr::Call { func, args })
            }
            "count" | "sum" | "min" | "max" | "avg" => {
                Err(VartaError::unsupported_feature(format!(
                    "aggregate function '{name}(...)' inside scalar/ensure expression is not supported under Snapshot Isolation"
                )))
            }
            other => Err(VartaError::unsupported_feature(format!(
                "unsupported scalar function '{other}(...)' in VartaQL"
            ))),
        }
    }

    fn parse_take_spec(&mut self) -> Result<LimitSpec> {
        match self.next() {
            Some(Token {
                kind: TokenKind::Int(n),
                span,
            }) => {
                if *n < 0 {
                    return Err(VartaError::invalid_query(format!(
                        "take/limit must be non-negative at byte {}",
                        span.start
                    )));
                }
                let count = usize::try_from(*n).map_err(|_| {
                    VartaError::resource_limit("take/limit integer exceeds platform usize")
                })?;
                Ok(LimitSpec::Literal(count))
            }
            Some(Token {
                kind: TokenKind::Param(name),
                ..
            }) => Ok(LimitSpec::Param(name.clone())),
            Some(tok) => Err(VartaError::invalid_query(format!(
                "expected integer or $parameter in take/limit, found {:?} at byte {}",
                tok.kind, tok.span.start
            ))),
            None => Err(VartaError::invalid_query(
                "expected integer or $parameter in take/limit",
            )),
        }
    }

    fn parse_update_patch(&mut self, depth: usize) -> Result<BTreeMap<String, ValueExpr>> {
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LBrace)) {
            return self.parse_object(depth);
        }
        let mut map = BTreeMap::new();
        loop {
            let key = self.expect_ident("update field name")?;
            if map.contains_key(&key) {
                return Err(VartaError::invalid_query(format!(
                    "duplicate update field '{key}' is forbidden"
                )));
            }
            self.expect_kind(TokenKind::Eq, "'='")?;
            let val = self.parse_value_expr(depth + 1)?;
            map.insert(key, val);
            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                self.next();
            } else {
                break;
            }
        }
        Ok(map)
    }

    fn parse_ensure_stmt(&mut self, depth: usize) -> Result<Statement> {
        self.check_depth(depth)?;
        let is_get_prefix = matches!(
            self.tokens.get(self.pos).map(|t| &t.kind),
            Some(TokenKind::Ident(_) | TokenKind::QuotedIdent(_))
        ) && matches!(
            self.tokens.get(self.pos + 1).map(|t| &t.kind),
            Some(TokenKind::Dot)
        ) && matches!(
            self.tokens.get(self.pos + 2).map(|t| &t.kind),
            Some(TokenKind::Ident(s)) if s == "get"
        ) && matches!(
            self.tokens.get(self.pos + 3).map(|t| &t.kind),
            Some(TokenKind::LParen)
        );

        let target = if is_get_prefix {
            let collection = self.expect_ident("ensure collection name")?;
            self.expect_kind(TokenKind::Dot, "'.'")?;
            let _get_kw = self.expect_ident("'get'")?;
            self.expect_kind(TokenKind::LParen, "'('")?;
            let id = self.parse_value_expr(depth + 1)?;
            self.expect_kind(TokenKind::RParen, "')'")?;
            self.expect_kind(TokenKind::Dot, "'.'")?;
            EnsureTarget::Get { collection, id }
        } else {
            EnsureTarget::ImplicitCurrent
        };

        let predicate = self.parse_or_expr(depth + 1)?;
        Ok(Statement::Ensure { target, predicate })
    }

    fn parse_transaction_block(&mut self, depth: usize) -> Result<Statement> {
        self.check_depth(depth)?;
        let mut stmts = Vec::new();
        while self.peek().is_some() {
            let stmt = self.parse_stmt(depth + 1)?;
            match stmt {
                Statement::Insert { .. }
                | Statement::Update { .. }
                | Statement::Delete { .. }
                | Statement::Ensure { .. } => stmts.push(stmt),
                _ => {
                    return Err(VartaError::invalid_query(
                        "transaction: block only permits insert, update, delete, and ensure statements",
                    ));
                }
            }
        }
        if stmts.is_empty() {
            return Err(VartaError::invalid_query(
                "transaction: block must contain at least one statement",
            ));
        }
        Ok(Statement::TransactionBlock(stmts))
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
