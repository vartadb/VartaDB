use crate::ast::{
    AstArena, AstModule, BinOp, Decl, DeclId, EffectKind, ElifBranch, Expr, ExprId, FieldDecl,
    IdRange, Literal, ParamDecl, QualifiedName, RecordBinding, SpannedIdent, Stmt, StmtId,
    TypeExpr, TypeId, UnaryOp,
};
use crate::diag::{Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::lexer::{lex, Token, TokenKind};
use crate::limits::CompilerLimits;
use crate::source::SourceFile;

/// Result of parsing a VartaScript source file (`EP03-A`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseOutput {
    pub module: Option<AstModule>,
    pub arena: AstArena,
    pub diagnostics: Vec<Diagnostic>,
}

impl ParseOutput {
    /// Returns `true` if parsing succeeded with a valid `AstModule` and zero error diagnostics.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.module.is_some() && self.diagnostics.is_empty()
    }
}

/// Parses raw VartaScript source bytes under `limits`.
#[must_use]
pub fn parse_bytes(bytes: &[u8], limits: &CompilerLimits) -> ParseOutput {
    let mut diags = DiagnosticBag::new(limits.max_errors);
    let source = match SourceFile::from_bytes(bytes, limits) {
        Ok(src) => src,
        Err(diag) => {
            diags.push(diag);
            return ParseOutput {
                module: None,
                arena: AstArena::new(limits.max_ast_nodes),
                diagnostics: diags.into_vec(),
            };
        }
    };

    let tokens = lex(&source, limits, &mut diags);
    if diags.has_errors() {
        return ParseOutput {
            module: None,
            arena: AstArena::new(limits.max_ast_nodes),
            diagnostics: diags.into_vec(),
        };
    }

    parse_tokens(&tokens, limits, diags)
}

/// Parses a VartaScript `&str` under `limits`.
#[must_use]
pub fn parse_str(src: &str, limits: &CompilerLimits) -> ParseOutput {
    parse_bytes(src.as_bytes(), limits)
}

/// Parses a pre-lexed token stream into an [`AstModule`] and [`AstArena`].
#[must_use]
pub fn parse_tokens(
    tokens: &[Token],
    limits: &CompilerLimits,
    diags: DiagnosticBag,
) -> ParseOutput {
    let mut parser = Parser {
        tokens,
        pos: 0,
        limits,
        arena: AstArena::new(limits.max_ast_nodes),
        diags,
        depth: 0,
    };
    let module = parser.parse_file();
    let has_errors = parser.diags.has_errors();
    ParseOutput {
        module: if has_errors { None } else { module },
        arena: parser.arena,
        diagnostics: parser.diags.into_vec(),
    }
}

type ParseResult<T> = Result<T, ()>;

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    limits: &'a CompilerLimits,
    arena: AstArena,
    diags: DiagnosticBag,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> &'a Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| &self.tokens[self.tokens.len() - 1])
    }

    fn peek_n(&self, offset: usize) -> &'a Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| &self.tokens[self.tokens.len() - 1])
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    fn advance(&mut self) -> &'a Token {
        let tok = self.peek();
        if !matches!(tok.kind, TokenKind::Eof) {
            self.pos += 1;
        }
        tok
    }

    fn enter_depth(&mut self, span: Span) -> ParseResult<()> {
        if self.depth >= self.limits.max_parse_depth {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0113,
                span,
                format!(
                    "parse nesting depth exceeds maximum of {}",
                    self.limits.max_parse_depth
                ),
            ));
            return Err(());
        }
        self.depth += 1;
        Ok(())
    }

    fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn expect(&mut self, expected: &TokenKind, msg: &str) -> ParseResult<&'a Token> {
        let tok = self.peek();
        if std::mem::discriminant(&tok.kind) == std::mem::discriminant(expected) {
            Ok(self.advance())
        } else {
            let span = tok.span;
            let got = tok.kind.label();
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0111,
                span,
                format!("{msg}; found {got}"),
            ));
            Err(())
        }
    }

    fn expect_ident(&mut self, msg: &str) -> ParseResult<SpannedIdent> {
        let tok = self.peek();
        if let TokenKind::Ident(name) = &tok.kind {
            let span = tok.span;
            let name = name.clone();
            self.advance();
            Ok(SpannedIdent { name, span })
        } else {
            let span = tok.span;
            let got = tok.kind.label();
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0111,
                span,
                format!("{msg}; found {got}"),
            ));
            Err(())
        }
    }

    fn expect_user_ident(&mut self, context: &str) -> ParseResult<SpannedIdent> {
        let ident = self.expect_ident(&format!("expected {context} identifier"))?;
        if is_reserved_user_name(&ident.name) {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0112,
                ident.span,
                format!("reserved type or intrinsic name cannot be used as {context} identifier"),
            ));
            return Err(());
        }
        Ok(ident)
    }

    fn expect_keyword_ident(&mut self, kw: &str) -> ParseResult<Span> {
        let tok = self.peek();
        if let TokenKind::Ident(name) = &tok.kind {
            if name == kw {
                let span = tok.span;
                self.advance();
                return Ok(span);
            }
        }
        let span = tok.span;
        let got = tok.kind.label();
        self.diags.push(Diagnostic::error(
            DiagnosticCode::VS0111,
            span,
            format!("expected '{kw}'; found {got}"),
        ));
        Err(())
    }

    fn parse_file(&mut self) -> Option<AstModule> {
        if self.tokens.is_empty() {
            return None;
        }
        let mod_tok = match self.expect(&TokenKind::KwModule, "expected 'module' header") {
            Ok(t) => t,
            Err(()) => return None,
        };
        let start_span = mod_tok.span;
        let name = self.parse_qualified().ok()?;
        if self
            .expect(&TokenKind::Newline, "expected newline after module header")
            .is_err()
        {
            return None;
        }

        let mut decl_ids = Vec::new();
        let mut last_span = name.span;
        while !self.at_eof() {
            match self.parse_declaration() {
                Ok(id) => {
                    last_span = match &self.arena.decls[id.0 as usize] {
                        Decl::Record { span, .. }
                        | Decl::Function { span, .. }
                        | Decl::Procedure { span, .. } => *span,
                    };
                    decl_ids.push(id);
                }
                Err(()) => {
                    self.sync_to_next_decl();
                }
            }
        }

        let decls = match self.arena.push_decl_list(decl_ids, start_span) {
            Ok(r) => r,
            Err(d) => {
                self.diags.push(d);
                return None;
            }
        };

        Some(AstModule {
            name,
            decls,
            span: start_span.merge(last_span),
        })
    }

    fn sync_to_next_decl(&mut self) {
        while !self.at_eof() {
            if matches!(
                self.peek().kind,
                TokenKind::KwRecord | TokenKind::KwDef | TokenKind::KwProcedure
            ) {
                break;
            }
            self.advance();
        }
    }

    fn sync_to_next_stmt(&mut self) {
        while !self.at_eof() {
            match self.peek().kind {
                TokenKind::Newline => {
                    self.advance();
                    break;
                }
                TokenKind::Dedent => break,
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn parse_qualified(&mut self) -> ParseResult<QualifiedName> {
        let first = self.expect_ident("expected identifier")?;
        let mut span = first.span;
        let mut segs = vec![first];
        while matches!(self.peek().kind, TokenKind::Dot) {
            self.advance();
            let seg = self.expect_ident("expected identifier after '.'")?;
            span = span.merge(seg.span);
            segs.push(seg);
        }
        let segments = self
            .arena
            .push_idents(segs, span)
            .map_err(|d| self.diags.push(d))?;
        Ok(QualifiedName { segments, span })
    }

    fn parse_declaration(&mut self) -> ParseResult<DeclId> {
        match self.peek().kind {
            TokenKind::KwRecord => self.parse_record_decl(),
            TokenKind::KwDef => self.parse_function_decl(),
            TokenKind::KwProcedure => self.parse_procedure_decl(),
            _ => {
                let span = self.peek().span;
                let got = self.peek().kind.label();
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0111,
                    span,
                    format!("expected declaration ('record', 'def', or 'procedure'); found {got}"),
                ));
                Err(())
            }
        }
    }

    fn parse_record_decl(&mut self) -> ParseResult<DeclId> {
        let kw = self.expect(&TokenKind::KwRecord, "expected 'record'")?;
        let start_span = kw.span;
        let name = self.expect_user_ident("record")?;
        self.expect(&TokenKind::Colon, "expected ':' after record name")?;
        self.expect(&TokenKind::Newline, "expected newline after ':'")?;
        self.expect(&TokenKind::Indent, "expected indented record body")?;

        let mut fields = Vec::new();
        while !matches!(self.peek().kind, TokenKind::Dedent | TokenKind::Eof) {
            let field_name = self.expect_user_ident("field")?;
            self.expect(&TokenKind::Colon, "expected ':' after field name")?;
            let ty = self.parse_type()?;
            let nl = self.expect(&TokenKind::Newline, "expected newline after field type")?;
            let span = field_name.span.merge(nl.span);
            fields.push(FieldDecl {
                name: field_name,
                ty,
                span,
            });
        }

        if fields.is_empty() {
            let span = self.peek().span;
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0111,
                span,
                "record declaration must contain at least one field",
            ));
            return Err(());
        }

        let end_tok = self.expect(&TokenKind::Dedent, "expected dedent after record body")?;
        let full_span = start_span.merge(end_tok.span);
        let fields_range = self
            .arena
            .push_fields(fields, full_span)
            .map_err(|d| self.diags.push(d))?;
        self.arena
            .alloc_decl(
                Decl::Record {
                    name,
                    fields: fields_range,
                    span: full_span,
                },
                full_span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn parse_function_decl(&mut self) -> ParseResult<DeclId> {
        let kw = self.expect(&TokenKind::KwDef, "expected 'def'")?;
        let start_span = kw.span;
        let name = self.expect_user_ident("function")?;
        let params = self.parse_param_list()?;
        self.expect(&TokenKind::Arrow, "expected '->' and return type")?;
        let return_type = self.parse_type()?;
        let effect = if matches!(self.peek().kind, TokenKind::KwRead) {
            self.advance();
            EffectKind::Read
        } else {
            EffectKind::Pure
        };
        self.expect(&TokenKind::Colon, "expected ':' before function body")?;
        let (body, body_span) = self.parse_suite()?;
        let full_span = start_span.merge(body_span);
        self.arena
            .alloc_decl(
                Decl::Function {
                    name,
                    params,
                    return_type,
                    effect,
                    body,
                    span: full_span,
                },
                full_span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn parse_procedure_decl(&mut self) -> ParseResult<DeclId> {
        let kw = self.expect(&TokenKind::KwProcedure, "expected 'procedure'")?;
        let start_span = kw.span;
        let name = self.expect_user_ident("procedure")?;
        let params = self.parse_param_list()?;
        self.expect(&TokenKind::Arrow, "expected '->' and return type")?;
        let return_type = self.parse_type()?;
        let effect = match self.peek().kind {
            TokenKind::KwRead => {
                self.advance();
                EffectKind::Read
            }
            TokenKind::KwWrite => {
                self.advance();
                EffectKind::Write
            }
            _ => {
                let span = self.peek().span;
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0111,
                    span,
                    "procedure declaration must specify 'read' or 'write' effect",
                ));
                return Err(());
            }
        };
        self.expect(&TokenKind::Colon, "expected ':' before procedure body")?;
        let (body, body_span) = self.parse_suite()?;
        let full_span = start_span.merge(body_span);
        self.arena
            .alloc_decl(
                Decl::Procedure {
                    name,
                    params,
                    return_type,
                    effect,
                    body,
                    span: full_span,
                },
                full_span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn parse_param_list(&mut self) -> ParseResult<IdRange> {
        let lparen = self.expect(&TokenKind::LParen, "expected '('")?;
        let mut params = Vec::new();
        if !matches!(self.peek().kind, TokenKind::RParen) {
            loop {
                let name = self.expect_user_ident("parameter")?;
                self.expect(&TokenKind::Colon, "expected ':' after parameter name")?;
                let ty = self.parse_type()?;
                let ty_span = self.arena.types[ty.0 as usize].span;
                let span = name.span.merge(ty_span);
                params.push(ParamDecl { name, ty, span });
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        let rparen = self.expect(&TokenKind::RParen, "expected ')' after parameter list")?;
        let span = lparen.span.merge(rparen.span);
        self.arena
            .push_params(params, span)
            .map_err(|d| self.diags.push(d))
    }

    fn parse_type(&mut self) -> ParseResult<TypeId> {
        let span = self.peek().span;
        self.enter_depth(span)?;
        let res = self.parse_type_inner();
        self.exit_depth();
        res
    }

    fn parse_type_inner(&mut self) -> ParseResult<TypeId> {
        let name = self.expect_ident("expected type name")?;
        let mut span = name.span;
        let mut args_vec = Vec::new();
        if matches!(self.peek().kind, TokenKind::LBracket) {
            self.advance();
            loop {
                let arg = self.parse_type()?;
                args_vec.push(arg);
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            let rbracket =
                self.expect(&TokenKind::RBracket, "expected ']' after type arguments")?;
            span = span.merge(rbracket.span);
        }
        let args = self
            .arena
            .push_type_list(args_vec, span)
            .map_err(|d| self.diags.push(d))?;
        self.arena
            .alloc_type(TypeExpr { name, args, span }, span)
            .map_err(|d| self.diags.push(d))
    }

    fn parse_suite(&mut self) -> ParseResult<(IdRange, Span)> {
        let nl = self.expect(&TokenKind::Newline, "expected newline before block")?;
        self.enter_depth(nl.span)?;
        let res = self.parse_suite_inner(nl.span);
        self.exit_depth();
        res
    }

    fn parse_suite_inner(&mut self, start_span: Span) -> ParseResult<(IdRange, Span)> {
        self.expect(&TokenKind::Indent, "expected indented block")?;
        let mut stmts = Vec::new();
        while !matches!(self.peek().kind, TokenKind::Dedent | TokenKind::Eof) {
            match self.parse_stmt() {
                Ok(id) => stmts.push(id),
                Err(()) => {
                    self.sync_to_next_stmt();
                }
            }
        }
        if stmts.is_empty() {
            let span = self.peek().span;
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0111,
                span,
                "block suite must contain at least one statement",
            ));
            return Err(());
        }
        let end = self.expect(&TokenKind::Dedent, "expected dedent after block")?;
        let span = start_span.merge(end.span);
        let range = self
            .arena
            .push_stmt_list(stmts, span)
            .map_err(|d| self.diags.push(d))?;
        Ok((range, span))
    }

    fn parse_stmt(&mut self) -> ParseResult<StmtId> {
        let span = self.peek().span;
        self.enter_depth(span)?;
        let res = self.parse_stmt_inner();
        self.exit_depth();
        res
    }

    fn parse_stmt_inner(&mut self) -> ParseResult<StmtId> {
        match &self.peek().kind {
            TokenKind::KwLet | TokenKind::KwVar => self.parse_local_stmt(),
            TokenKind::KwReturn => self.parse_return_stmt(),
            TokenKind::KwRaise => self.parse_raise_stmt(),
            TokenKind::KwBreak => {
                let tok = self.advance();
                let nl = self.expect(&TokenKind::Newline, "expected newline after 'break'")?;
                let span = tok.span.merge(nl.span);
                self.arena
                    .alloc_stmt(Stmt::Break { span }, span)
                    .map_err(|d| self.diags.push(d))
            }
            TokenKind::KwContinue => {
                let tok = self.advance();
                let nl = self.expect(&TokenKind::Newline, "expected newline after 'continue'")?;
                let span = tok.span.merge(nl.span);
                self.arena
                    .alloc_stmt(Stmt::Continue { span }, span)
                    .map_err(|d| self.diags.push(d))
            }
            TokenKind::KwPass => {
                let tok = self.advance();
                let nl = self.expect(&TokenKind::Newline, "expected newline after 'pass'")?;
                let span = tok.span.merge(nl.span);
                self.arena
                    .alloc_stmt(Stmt::Pass { span }, span)
                    .map_err(|d| self.diags.push(d))
            }
            TokenKind::KwIf => self.parse_if_stmt(),
            TokenKind::KwFor => self.parse_for_stmt(),
            TokenKind::KwWhile => self.parse_while_stmt(),
            TokenKind::KwTry => self.parse_try_stmt(),
            TokenKind::Ident(_) => {
                if matches!(self.peek_n(1).kind, TokenKind::Assign) {
                    self.parse_assign_stmt()
                } else if self.looks_like_call() {
                    let expr_id = self.parse_call_expr()?;
                    let expr_span = self.arena.exprs[expr_id.0 as usize].span();
                    let nl = self.expect(&TokenKind::Newline, "expected newline after call")?;
                    let span = expr_span.merge(nl.span);
                    self.arena
                        .alloc_stmt(
                            Stmt::CallStmt {
                                expr: expr_id,
                                span,
                            },
                            span,
                        )
                        .map_err(|d| self.diags.push(d))
                } else {
                    let span = self.peek().span;
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0111,
                        span,
                        "expected assignment ('=') or call statement",
                    ));
                    Err(())
                }
            }
            _ => {
                let span = self.peek().span;
                let got = self.peek().kind.label();
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0111,
                    span,
                    format!("expected statement; found {got}"),
                ));
                Err(())
            }
        }
    }

    fn parse_local_stmt(&mut self) -> ParseResult<StmtId> {
        let kw = self.advance();
        let mutable = matches!(kw.kind, TokenKind::KwVar);
        let start_span = kw.span;
        let name = self.expect_user_ident("variable")?;
        let ty = if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(&TokenKind::Assign, "expected '=' in variable declaration")?;
        let init = self.parse_expr()?;
        let nl = self.expect(&TokenKind::Newline, "expected newline after declaration")?;
        let span = start_span.merge(nl.span);
        self.arena
            .alloc_stmt(
                Stmt::Local {
                    mutable,
                    name,
                    ty,
                    init,
                    span,
                },
                span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn parse_assign_stmt(&mut self) -> ParseResult<StmtId> {
        let target = self.expect_user_ident("assignment target")?;
        self.expect(&TokenKind::Assign, "expected '='")?;
        let value = self.parse_expr()?;
        let nl = self.expect(&TokenKind::Newline, "expected newline after assignment")?;
        let span = target.span.merge(nl.span);
        self.arena
            .alloc_stmt(
                Stmt::Assign {
                    target,
                    value,
                    span,
                },
                span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn parse_return_stmt(&mut self) -> ParseResult<StmtId> {
        let kw = self.expect(&TokenKind::KwReturn, "expected 'return'")?;
        let value = if matches!(self.peek().kind, TokenKind::Newline) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        let nl = self.expect(&TokenKind::Newline, "expected newline after 'return'")?;
        let span = kw.span.merge(nl.span);
        self.arena
            .alloc_stmt(Stmt::Return { value, span }, span)
            .map_err(|d| self.diags.push(d))
    }

    fn parse_raise_stmt(&mut self) -> ParseResult<StmtId> {
        let kw = self.expect(&TokenKind::KwRaise, "expected 'raise'")?;
        self.expect_keyword_ident("error")?;
        self.expect(&TokenKind::LParen, "expected '(' after 'raise error'")?;
        let (code, code_span) = self.expect_string_literal("error code string literal")?;
        self.expect(&TokenKind::Comma, "expected ',' after error code")?;
        let (message, message_span) = self.expect_string_literal("error message string literal")?;
        self.expect(&TokenKind::RParen, "expected ')' after error message")?;
        let nl = self.expect(&TokenKind::Newline, "expected newline after 'raise error'")?;
        let span = kw.span.merge(nl.span);
        self.arena
            .alloc_stmt(
                Stmt::RaiseError {
                    code,
                    code_span,
                    message,
                    message_span,
                    span,
                },
                span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn expect_string_literal(&mut self, what: &str) -> ParseResult<(String, Span)> {
        let tok = self.peek();
        if let TokenKind::String { value, is_template } = &tok.kind {
            if *is_template {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0115,
                    tok.span,
                    format!("expected double-quoted {what}, not triple-quoted template"),
                ));
                return Err(());
            }
            let out = (value.clone(), tok.span);
            self.advance();
            Ok(out)
        } else {
            let span = tok.span;
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0115,
                span,
                format!("expected {what}"),
            ));
            Err(())
        }
    }

    fn parse_if_stmt(&mut self) -> ParseResult<StmtId> {
        let kw = self.expect(&TokenKind::KwIf, "expected 'if'")?;
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::Colon, "expected ':' after 'if' condition")?;
        let (then_body, mut end_span) = self.parse_suite()?;

        let mut elifs_vec = Vec::new();
        while matches!(self.peek().kind, TokenKind::KwElif) {
            let elif_kw = self.advance();
            let elif_cond = self.parse_expr()?;
            self.expect(&TokenKind::Colon, "expected ':' after 'elif' condition")?;
            let (elif_body, elif_end) = self.parse_suite()?;
            end_span = elif_end;
            elifs_vec.push(ElifBranch {
                cond: elif_cond,
                body: elif_body,
                span: elif_kw.span.merge(elif_end),
            });
        }

        let else_body = if matches!(self.peek().kind, TokenKind::KwElse) {
            self.advance();
            self.expect(&TokenKind::Colon, "expected ':' after 'else'")?;
            let (body, else_end) = self.parse_suite()?;
            end_span = else_end;
            Some(body)
        } else {
            None
        };

        let full_span = kw.span.merge(end_span);
        let elifs = self
            .arena
            .push_elifs(elifs_vec, full_span)
            .map_err(|d| self.diags.push(d))?;
        self.arena
            .alloc_stmt(
                Stmt::If {
                    cond,
                    then_body,
                    elifs,
                    else_body,
                    span: full_span,
                },
                full_span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn parse_for_stmt(&mut self) -> ParseResult<StmtId> {
        let kw = self.expect(&TokenKind::KwFor, "expected 'for'")?;
        let var = self.expect_user_ident("loop variable")?;
        self.expect(&TokenKind::KwIn, "expected 'in' after loop variable")?;
        let iter = self.parse_expr()?;
        self.expect(&TokenKind::Colon, "expected ':' after 'for' iterable")?;
        let (body, end_span) = self.parse_suite()?;
        let full_span = kw.span.merge(end_span);
        self.arena
            .alloc_stmt(
                Stmt::For {
                    var,
                    iter,
                    body,
                    span: full_span,
                },
                full_span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn parse_while_stmt(&mut self) -> ParseResult<StmtId> {
        let kw = self.expect(&TokenKind::KwWhile, "expected 'while'")?;
        let cond = self.parse_expr()?;
        if !matches!(self.peek().kind, TokenKind::KwLimit) {
            let span = self.peek().span;
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0115,
                span,
                "while loop requires explicit 'limit <INTEGER>' clause",
            ));
            return Err(());
        }
        self.advance();
        let (limit, limit_span) = match &self.peek().kind {
            TokenKind::Integer(digits) => {
                let res = (digits.clone(), self.peek().span);
                self.advance();
                res
            }
            _ => {
                let span = self.peek().span;
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0115,
                    span,
                    "expected positive integer literal after 'limit'",
                ));
                return Err(());
            }
        };
        self.expect(&TokenKind::Colon, "expected ':' after 'while ... limit'")?;
        let (body, end_span) = self.parse_suite()?;
        let full_span = kw.span.merge(end_span);
        self.arena
            .alloc_stmt(
                Stmt::While {
                    cond,
                    limit,
                    limit_span,
                    body,
                    span: full_span,
                },
                full_span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn parse_try_stmt(&mut self) -> ParseResult<StmtId> {
        let kw = self.expect(&TokenKind::KwTry, "expected 'try'")?;
        self.expect(&TokenKind::Colon, "expected ':' after 'try'")?;
        let (try_body, _) = self.parse_suite()?;
        self.expect(&TokenKind::KwExcept, "expected 'except' after 'try' block")?;
        let error_type = self.expect_ident("expected exception type identifier")?;
        self.expect_keyword_ident("as")?;
        let binding = self.expect_user_ident("exception binding")?;
        self.expect(&TokenKind::Colon, "expected ':' after 'except' clause")?;
        let (except_body, end_span) = self.parse_suite()?;
        let full_span = kw.span.merge(end_span);
        self.arena
            .alloc_stmt(
                Stmt::Try {
                    try_body,
                    error_type,
                    binding,
                    except_body,
                    span: full_span,
                },
                full_span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn parse_expr(&mut self) -> ParseResult<ExprId> {
        let span = self.peek().span;
        self.enter_depth(span)?;
        let res = self.parse_or_expr();
        self.exit_depth();
        res
    }

    fn parse_or_expr(&mut self) -> ParseResult<ExprId> {
        let mut lhs = self.parse_and_expr()?;
        while matches!(self.peek().kind, TokenKind::KwOr) {
            self.advance();
            let rhs = self.parse_and_expr()?;
            let span = self.arena.exprs[lhs.0 as usize]
                .span()
                .merge(self.arena.exprs[rhs.0 as usize].span());
            lhs = self
                .arena
                .alloc_expr(
                    Expr::Binary {
                        op: BinOp::Or,
                        lhs,
                        rhs,
                        span,
                    },
                    span,
                )
                .map_err(|d| self.diags.push(d))?;
        }
        Ok(lhs)
    }

    fn parse_and_expr(&mut self) -> ParseResult<ExprId> {
        let mut lhs = self.parse_not_expr()?;
        while matches!(self.peek().kind, TokenKind::KwAnd) {
            self.advance();
            let rhs = self.parse_not_expr()?;
            let span = self.arena.exprs[lhs.0 as usize]
                .span()
                .merge(self.arena.exprs[rhs.0 as usize].span());
            lhs = self
                .arena
                .alloc_expr(
                    Expr::Binary {
                        op: BinOp::And,
                        lhs,
                        rhs,
                        span,
                    },
                    span,
                )
                .map_err(|d| self.diags.push(d))?;
        }
        Ok(lhs)
    }

    fn parse_not_expr(&mut self) -> ParseResult<ExprId> {
        if matches!(self.peek().kind, TokenKind::KwNot) {
            let kw = self.advance();
            self.enter_depth(kw.span)?;
            let operand = self.parse_not_expr();
            self.exit_depth();
            let operand = operand?;
            let span = kw.span.merge(self.arena.exprs[operand.0 as usize].span());
            self.arena
                .alloc_expr(
                    Expr::Unary {
                        op: UnaryOp::Not,
                        operand,
                        span,
                    },
                    span,
                )
                .map_err(|d| self.diags.push(d))
        } else {
            self.parse_comparison()
        }
    }

    fn parse_comparison(&mut self) -> ParseResult<ExprId> {
        let lhs = self.parse_additive()?;
        if let Some(op) = self.peek_comparison_op() {
            self.advance();
            let rhs = self.parse_additive()?;
            if self.peek_comparison_op().is_some() {
                let span = self.peek().span;
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0116,
                    span,
                    "chained comparisons are not supported in VartaScript",
                ));
                return Err(());
            }
            let span = self.arena.exprs[lhs.0 as usize]
                .span()
                .merge(self.arena.exprs[rhs.0 as usize].span());
            self.arena
                .alloc_expr(Expr::Binary { op, lhs, rhs, span }, span)
                .map_err(|d| self.diags.push(d))
        } else {
            Ok(lhs)
        }
    }

    fn peek_comparison_op(&self) -> Option<BinOp> {
        match self.peek().kind {
            TokenKind::EqEq => Some(BinOp::Eq),
            TokenKind::NotEq => Some(BinOp::NotEq),
            TokenKind::Lt => Some(BinOp::Lt),
            TokenKind::LtEq => Some(BinOp::LtEq),
            TokenKind::Gt => Some(BinOp::Gt),
            TokenKind::GtEq => Some(BinOp::GtEq),
            _ => None,
        }
    }

    fn parse_additive(&mut self) -> ParseResult<ExprId> {
        let mut lhs = self.parse_multiplicative()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_multiplicative()?;
            let span = self.arena.exprs[lhs.0 as usize]
                .span()
                .merge(self.arena.exprs[rhs.0 as usize].span());
            lhs = self
                .arena
                .alloc_expr(Expr::Binary { op, lhs, rhs, span }, span)
                .map_err(|d| self.diags.push(d))?;
        }
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> ParseResult<ExprId> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Mod,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_unary()?;
            let span = self.arena.exprs[lhs.0 as usize]
                .span()
                .merge(self.arena.exprs[rhs.0 as usize].span());
            lhs = self
                .arena
                .alloc_expr(Expr::Binary { op, lhs, rhs, span }, span)
                .map_err(|d| self.diags.push(d))?;
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> ParseResult<ExprId> {
        if matches!(self.peek().kind, TokenKind::Minus) {
            let tok = self.advance();
            self.enter_depth(tok.span)?;
            let operand = self.parse_unary();
            self.exit_depth();
            let operand = operand?;
            let span = tok.span.merge(self.arena.exprs[operand.0 as usize].span());
            self.arena
                .alloc_expr(
                    Expr::Unary {
                        op: UnaryOp::Neg,
                        operand,
                        span,
                    },
                    span,
                )
                .map_err(|d| self.diags.push(d))
        } else {
            self.parse_postfix()
        }
    }

    fn parse_postfix(&mut self) -> ParseResult<ExprId> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek().kind {
                TokenKind::Dot => {
                    self.advance();
                    let field = self.expect_ident("expected field name after '.'")?;
                    let span = self.arena.exprs[expr.0 as usize].span().merge(field.span);
                    expr = self
                        .arena
                        .alloc_expr(
                            Expr::FieldAccess {
                                base: expr,
                                field,
                                span,
                            },
                            span,
                        )
                        .map_err(|d| self.diags.push(d))?;
                }
                TokenKind::LBracket => {
                    self.advance();
                    let index = self.parse_expr()?;
                    let rbracket = self.expect(&TokenKind::RBracket, "expected ']' after index")?;
                    let span = self.arena.exprs[expr.0 as usize]
                        .span()
                        .merge(rbracket.span);
                    expr = self
                        .arena
                        .alloc_expr(
                            Expr::Index {
                                base: expr,
                                index,
                                span,
                            },
                            span,
                        )
                        .map_err(|d| self.diags.push(d))?;
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> ParseResult<ExprId> {
        let tok = self.peek();
        match &tok.kind {
            TokenKind::Integer(v) => {
                let lit = Literal::Integer(v.clone());
                let span = tok.span;
                self.advance();
                self.arena
                    .alloc_expr(Expr::Literal { value: lit, span }, span)
                    .map_err(|d| self.diags.push(d))
            }
            TokenKind::Decimal(v) => {
                let lit = Literal::Decimal(v.clone());
                let span = tok.span;
                self.advance();
                self.arena
                    .alloc_expr(Expr::Literal { value: lit, span }, span)
                    .map_err(|d| self.diags.push(d))
            }
            TokenKind::String { value, is_template } => {
                let lit = Literal::String {
                    value: value.clone(),
                    is_template: *is_template,
                };
                let span = tok.span;
                self.advance();
                self.arena
                    .alloc_expr(Expr::Literal { value: lit, span }, span)
                    .map_err(|d| self.diags.push(d))
            }
            TokenKind::KwTrue => {
                let span = tok.span;
                self.advance();
                self.arena
                    .alloc_expr(
                        Expr::Literal {
                            value: Literal::Bool(true),
                            span,
                        },
                        span,
                    )
                    .map_err(|d| self.diags.push(d))
            }
            TokenKind::KwFalse => {
                let span = tok.span;
                self.advance();
                self.arena
                    .alloc_expr(
                        Expr::Literal {
                            value: Literal::Bool(false),
                            span,
                        },
                        span,
                    )
                    .map_err(|d| self.diags.push(d))
            }
            TokenKind::KwNone => {
                let span = tok.span;
                self.advance();
                self.arena
                    .alloc_expr(
                        Expr::Literal {
                            value: Literal::None,
                            span,
                        },
                        span,
                    )
                    .map_err(|d| self.diags.push(d))
            }
            TokenKind::Ident(name) => {
                if self.looks_like_call() {
                    self.parse_call_expr()
                } else {
                    let ident = SpannedIdent {
                        name: name.clone(),
                        span: tok.span,
                    };
                    self.advance();
                    self.arena
                        .alloc_expr(
                            Expr::Ident {
                                ident: ident.clone(),
                            },
                            ident.span,
                        )
                        .map_err(|d| self.diags.push(d))
                }
            }
            TokenKind::LBracket => self.parse_list_expr(),
            TokenKind::LBrace => self.parse_record_value_expr(),
            TokenKind::LParen => {
                self.advance();
                let inner = self.parse_expr()?;
                self.expect(&TokenKind::RParen, "expected ')' after expression")?;
                Ok(inner)
            }
            _ => {
                let span = tok.span;
                let got = tok.kind.label();
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0111,
                    span,
                    format!("expected expression; found {got}"),
                ));
                Err(())
            }
        }
    }

    /// Lookahead to distinguish `qualified [ "[" type "]" ] "(" ...` from `IDENT` + postfix.
    fn looks_like_call(&self) -> bool {
        let mut idx = self.pos;
        if !matches!(
            self.tokens.get(idx).map(|t| &t.kind),
            Some(TokenKind::Ident(_))
        ) {
            return false;
        }
        idx += 1;
        while matches!(self.tokens.get(idx).map(|t| &t.kind), Some(TokenKind::Dot)) {
            idx += 1;
            if !matches!(
                self.tokens.get(idx).map(|t| &t.kind),
                Some(TokenKind::Ident(_))
            ) {
                return false;
            }
            idx += 1;
        }
        match self.tokens.get(idx).map(|t| &t.kind) {
            Some(TokenKind::LParen) => true,
            Some(TokenKind::LBracket) => {
                let mut depth = 1usize;
                idx += 1;
                while let Some(tok) = self.tokens.get(idx) {
                    match tok.kind {
                        TokenKind::LBracket => depth += 1,
                        TokenKind::RBracket => {
                            depth -= 1;
                            if depth == 0 {
                                idx += 1;
                                break;
                            }
                        }
                        TokenKind::Eof | TokenKind::Newline => return false,
                        _ => {}
                    }
                    idx += 1;
                }
                depth == 0
                    && matches!(
                        self.tokens.get(idx).map(|t| &t.kind),
                        Some(TokenKind::LParen)
                    )
            }
            _ => false,
        }
    }

    fn parse_call_expr(&mut self) -> ParseResult<ExprId> {
        let callee = self.parse_qualified()?;
        let type_arg = if matches!(self.peek().kind, TokenKind::LBracket) {
            self.advance();
            let ty = self.parse_type()?;
            self.expect(
                &TokenKind::RBracket,
                "expected ']' after call type argument",
            )?;
            Some(ty)
        } else {
            None
        };
        self.expect(&TokenKind::LParen, "expected '(' in call expression")?;
        let mut args_vec = Vec::new();
        if !matches!(self.peek().kind, TokenKind::RParen) {
            loop {
                args_vec.push(self.parse_expr()?);
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        let rparen = self.expect(&TokenKind::RParen, "expected ')' after call arguments")?;
        let span = callee.span.merge(rparen.span);
        let args = self
            .arena
            .push_expr_list(args_vec, span)
            .map_err(|d| self.diags.push(d))?;
        self.arena
            .alloc_expr(
                Expr::Call {
                    callee,
                    type_arg,
                    args,
                    span,
                },
                span,
            )
            .map_err(|d| self.diags.push(d))
    }

    fn parse_list_expr(&mut self) -> ParseResult<ExprId> {
        let lbracket = self.expect(&TokenKind::LBracket, "expected '['")?;
        let mut items_vec = Vec::new();
        if !matches!(self.peek().kind, TokenKind::RBracket) {
            loop {
                items_vec.push(self.parse_expr()?);
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        let rbracket = self.expect(&TokenKind::RBracket, "expected ']' after list elements")?;
        let span = lbracket.span.merge(rbracket.span);
        let items = self
            .arena
            .push_expr_list(items_vec, span)
            .map_err(|d| self.diags.push(d))?;
        self.arena
            .alloc_expr(Expr::List { items, span }, span)
            .map_err(|d| self.diags.push(d))
    }

    fn parse_record_value_expr(&mut self) -> ParseResult<ExprId> {
        let lbrace = self.expect(&TokenKind::LBrace, "expected '{'")?;
        let mut bindings_vec = Vec::new();
        if !matches!(self.peek().kind, TokenKind::RBrace) {
            loop {
                let name = self.expect_ident("expected binding field name")?;
                self.expect(&TokenKind::Colon, "expected ':' after binding name")?;
                let value = self.parse_expr()?;
                let val_span = self.arena.exprs[value.0 as usize].span();
                let b_span = name.span.merge(val_span);
                bindings_vec.push(RecordBinding {
                    name,
                    value,
                    span: b_span,
                });
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        let rbrace = self.expect(&TokenKind::RBrace, "expected '}' after record bindings")?;
        let span = lbrace.span.merge(rbrace.span);
        let bindings = self
            .arena
            .push_bindings(bindings_vec, span)
            .map_err(|d| self.diags.push(d))?;
        self.arena
            .alloc_expr(Expr::RecordValue { bindings, span }, span)
            .map_err(|d| self.diags.push(d))
    }
}

/// Returns `true` if `name` is a reserved type name or intrinsic namespace (`VS-LANG-001` §3-4).
fn is_reserved_user_name(name: &str) -> bool {
    matches!(
        name,
        "sql"
            | "vartaql"
            | "core"
            | "range"
            | "error"
            | "decimal"
            | "catalog"
            | "Bool"
            | "Int"
            | "Decimal"
            | "Text"
            | "Bytes"
            | "Date"
            | "Timestamp"
            | "List"
            | "Option"
            | "Unit"
            | "Error"
            | "UserError"
    )
}
