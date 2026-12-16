use serde::{Deserialize, Serialize};

use crate::diag::{Diagnostic, DiagnosticCode, Span};

/// Newtype index into [`AstArena::decls`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeclId(pub u32);

/// Newtype index into [`AstArena::stmts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StmtId(pub u32);

/// Newtype index into [`AstArena::exprs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExprId(pub u32);

/// Newtype index into [`AstArena::types`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TypeId(pub u32);

/// Contiguous slice range `(start, len)` into an arena list buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct IdRange {
    pub start: u32,
    pub len: u32,
}

impl IdRange {
    /// Empty range.
    pub const EMPTY: Self = Self { start: 0, len: 0 };

    /// Converts to `usize` range for indexing.
    #[must_use]
    pub const fn as_range(self) -> std::ops::Range<usize> {
        let s = self.start as usize;
        s..s + (self.len as usize)
    }
}

/// Identifier with source span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpannedIdent {
    pub name: String,
    pub span: Span,
}

/// Dotted qualified name (`a.b.c`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualifiedName {
    pub segments: IdRange,
    pub span: Span,
}

/// Routine effect annotation (`VS-LANG-001` §4 & §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EffectKind {
    Pure,
    Read,
    Write,
}

/// Top-level parsed module (`file = "module" qualified NL { declaration } EOF`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstModule {
    pub name: QualifiedName,
    pub decls: IdRange,
    pub span: Span,
}

/// Top-level declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decl {
    Record {
        name: SpannedIdent,
        fields: IdRange,
        span: Span,
    },
    Function {
        name: SpannedIdent,
        params: IdRange,
        return_type: TypeId,
        effect: EffectKind,
        body: IdRange,
        span: Span,
    },
    Procedure {
        name: SpannedIdent,
        params: IdRange,
        return_type: TypeId,
        effect: EffectKind,
        body: IdRange,
        span: Span,
    },
}

/// Record field declaration (`IDENT ":" type NL`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldDecl {
    pub name: SpannedIdent,
    pub ty: TypeId,
    pub span: Span,
}

/// Routine parameter declaration (`IDENT ":" type`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParamDecl {
    pub name: SpannedIdent,
    pub ty: TypeId,
    pub span: Span,
}

/// Type expression (`IDENT [ "[" type { "," type } "]" ]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeExpr {
    pub name: SpannedIdent,
    pub args: IdRange,
    pub span: Span,
}

/// Statement node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stmt {
    Local {
        mutable: bool,
        name: SpannedIdent,
        ty: Option<TypeId>,
        init: ExprId,
        span: Span,
    },
    Assign {
        target: SpannedIdent,
        value: ExprId,
        span: Span,
    },
    Return {
        value: Option<ExprId>,
        span: Span,
    },
    RaiseError {
        code: String,
        code_span: Span,
        message: String,
        message_span: Span,
        span: Span,
    },
    Break {
        span: Span,
    },
    Continue {
        span: Span,
    },
    Pass {
        span: Span,
    },
    CallStmt {
        expr: ExprId,
        span: Span,
    },
    If {
        cond: ExprId,
        then_body: IdRange,
        elifs: IdRange,
        else_body: Option<IdRange>,
        span: Span,
    },
    For {
        var: SpannedIdent,
        iter: ExprId,
        body: IdRange,
        span: Span,
    },
    While {
        cond: ExprId,
        limit: String,
        limit_span: Span,
        body: IdRange,
        span: Span,
    },
    Try {
        try_body: IdRange,
        error_type: SpannedIdent,
        binding: SpannedIdent,
        except_body: IdRange,
        span: Span,
    },
}

/// `elif` branch inside `Stmt::If`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElifBranch {
    pub cond: ExprId,
    pub body: IdRange,
    pub span: Span,
}

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BinOp {
    Or,
    And,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UnaryOp {
    Not,
    Neg,
}

/// Literal values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Literal {
    Integer(String),
    Decimal(String),
    String { value: String, is_template: bool },
    Bool(bool),
    None,
}

/// Named field/parameter binding inside a record value literal (`IDENT ":" expr`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordBinding {
    pub name: SpannedIdent,
    pub value: ExprId,
    pub span: Span,
}

/// Expression node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expr {
    Literal {
        value: Literal,
        span: Span,
    },
    Ident {
        ident: SpannedIdent,
    },
    Call {
        callee: QualifiedName,
        type_arg: Option<TypeId>,
        args: IdRange,
        span: Span,
    },
    List {
        items: IdRange,
        span: Span,
    },
    RecordValue {
        bindings: IdRange,
        span: Span,
    },
    FieldAccess {
        base: ExprId,
        field: SpannedIdent,
        span: Span,
    },
    Index {
        base: ExprId,
        index: ExprId,
        span: Span,
    },
    Unary {
        op: UnaryOp,
        operand: ExprId,
        span: Span,
    },
    Binary {
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
        span: Span,
    },
}

impl Expr {
    /// Returns the source [`Span`] of this expression.
    #[must_use]
    pub const fn span(&self) -> Span {
        match self {
            Self::Literal { span, .. }
            | Self::Call { span, .. }
            | Self::List { span, .. }
            | Self::RecordValue { span, .. }
            | Self::FieldAccess { span, .. }
            | Self::Index { span, .. }
            | Self::Unary { span, .. }
            | Self::Binary { span, .. } => *span,
            Self::Ident { ident } => ident.span,
        }
    }
}

/// Arena storing all AST nodes in flat contiguous vectors.
///
/// Dropping [`AstArena`] never recurses on AST depth, preventing stack overflow
/// on deeply nested or adversarial inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstArena {
    pub decls: Vec<Decl>,
    pub stmts: Vec<Stmt>,
    pub exprs: Vec<Expr>,
    pub types: Vec<TypeExpr>,
    pub fields: Vec<FieldDecl>,
    pub params: Vec<ParamDecl>,
    pub elifs: Vec<ElifBranch>,
    pub bindings: Vec<RecordBinding>,
    pub idents: Vec<SpannedIdent>,
    pub decl_lists: Vec<DeclId>,
    pub stmt_lists: Vec<StmtId>,
    pub expr_lists: Vec<ExprId>,
    pub type_lists: Vec<TypeId>,
    node_count: usize,
    max_nodes: usize,
}

impl AstArena {
    /// Creates a new [`AstArena`] bounded by `max_nodes`.
    #[must_use]
    pub fn new(max_nodes: usize) -> Self {
        Self {
            decls: Vec::new(),
            stmts: Vec::new(),
            exprs: Vec::new(),
            types: Vec::new(),
            fields: Vec::new(),
            params: Vec::new(),
            elifs: Vec::new(),
            bindings: Vec::new(),
            idents: Vec::new(),
            decl_lists: Vec::new(),
            stmt_lists: Vec::new(),
            expr_lists: Vec::new(),
            type_lists: Vec::new(),
            node_count: 0,
            max_nodes,
        }
    }

    /// Returns total allocated AST node count.
    #[must_use]
    pub const fn node_count(&self) -> usize {
        self.node_count
    }

    fn charge_nodes(&mut self, count: usize, span: Span) -> Result<(), Diagnostic> {
        let next = self.node_count.saturating_add(count);
        if next > self.max_nodes {
            return Err(Diagnostic::error(
                DiagnosticCode::VS0114,
                span,
                format!("AST node count exceeds maximum of {} nodes", self.max_nodes),
            ));
        }
        self.node_count = next;
        Ok(())
    }

    pub(crate) fn alloc_decl(&mut self, decl: Decl, span: Span) -> Result<DeclId, Diagnostic> {
        self.charge_nodes(1, span)?;
        let id = DeclId(u32::try_from(self.decls.len()).unwrap_or(u32::MAX));
        self.decls.push(decl);
        Ok(id)
    }

    pub(crate) fn alloc_stmt(&mut self, stmt: Stmt, span: Span) -> Result<StmtId, Diagnostic> {
        self.charge_nodes(1, span)?;
        let id = StmtId(u32::try_from(self.stmts.len()).unwrap_or(u32::MAX));
        self.stmts.push(stmt);
        Ok(id)
    }

    pub(crate) fn alloc_expr(&mut self, expr: Expr, span: Span) -> Result<ExprId, Diagnostic> {
        self.charge_nodes(1, span)?;
        let id = ExprId(u32::try_from(self.exprs.len()).unwrap_or(u32::MAX));
        self.exprs.push(expr);
        Ok(id)
    }

    pub(crate) fn alloc_type(&mut self, ty: TypeExpr, span: Span) -> Result<TypeId, Diagnostic> {
        self.charge_nodes(1, span)?;
        let id = TypeId(u32::try_from(self.types.len()).unwrap_or(u32::MAX));
        self.types.push(ty);
        Ok(id)
    }

    pub(crate) fn push_decl_list(
        &mut self,
        items: Vec<DeclId>,
        span: Span,
    ) -> Result<IdRange, Diagnostic> {
        let start = u32::try_from(self.decl_lists.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        let _ = span;
        self.decl_lists.extend(items);
        Ok(IdRange { start, len })
    }

    pub(crate) fn push_stmt_list(
        &mut self,
        items: Vec<StmtId>,
        span: Span,
    ) -> Result<IdRange, Diagnostic> {
        let start = u32::try_from(self.stmt_lists.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        let _ = span;
        self.stmt_lists.extend(items);
        Ok(IdRange { start, len })
    }

    pub(crate) fn push_expr_list(
        &mut self,
        items: Vec<ExprId>,
        span: Span,
    ) -> Result<IdRange, Diagnostic> {
        let start = u32::try_from(self.expr_lists.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        let _ = span;
        self.expr_lists.extend(items);
        Ok(IdRange { start, len })
    }

    pub(crate) fn push_type_list(
        &mut self,
        items: Vec<TypeId>,
        span: Span,
    ) -> Result<IdRange, Diagnostic> {
        let start = u32::try_from(self.type_lists.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        let _ = span;
        self.type_lists.extend(items);
        Ok(IdRange { start, len })
    }

    pub(crate) fn push_fields(
        &mut self,
        items: Vec<FieldDecl>,
        span: Span,
    ) -> Result<IdRange, Diagnostic> {
        self.charge_nodes(items.len(), span)?;
        let start = u32::try_from(self.fields.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        self.fields.extend(items);
        Ok(IdRange { start, len })
    }

    pub(crate) fn push_params(
        &mut self,
        items: Vec<ParamDecl>,
        span: Span,
    ) -> Result<IdRange, Diagnostic> {
        self.charge_nodes(items.len(), span)?;
        let start = u32::try_from(self.params.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        self.params.extend(items);
        Ok(IdRange { start, len })
    }

    pub(crate) fn push_elifs(
        &mut self,
        items: Vec<ElifBranch>,
        span: Span,
    ) -> Result<IdRange, Diagnostic> {
        self.charge_nodes(items.len(), span)?;
        let start = u32::try_from(self.elifs.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        self.elifs.extend(items);
        Ok(IdRange { start, len })
    }

    pub(crate) fn push_bindings(
        &mut self,
        items: Vec<RecordBinding>,
        span: Span,
    ) -> Result<IdRange, Diagnostic> {
        self.charge_nodes(items.len(), span)?;
        let start = u32::try_from(self.bindings.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        self.bindings.extend(items);
        Ok(IdRange { start, len })
    }

    pub(crate) fn push_idents(
        &mut self,
        items: Vec<SpannedIdent>,
        span: Span,
    ) -> Result<IdRange, Diagnostic> {
        self.charge_nodes(items.len(), span)?;
        let start = u32::try_from(self.idents.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        self.idents.extend(items);
        Ok(IdRange { start, len })
    }

    /// Returns declarations slice for `range`.
    #[must_use]
    pub fn decl_slice(&self, range: IdRange) -> &[DeclId] {
        &self.decl_lists[range.as_range()]
    }

    /// Returns statements slice for `range`.
    #[must_use]
    pub fn stmt_slice(&self, range: IdRange) -> &[StmtId] {
        &self.stmt_lists[range.as_range()]
    }

    /// Returns expressions slice for `range`.
    #[must_use]
    pub fn expr_slice(&self, range: IdRange) -> &[ExprId] {
        &self.expr_lists[range.as_range()]
    }

    /// Returns types slice for `range`.
    #[must_use]
    pub fn type_slice(&self, range: IdRange) -> &[TypeId] {
        &self.type_lists[range.as_range()]
    }

    /// Returns fields slice for `range`.
    #[must_use]
    pub fn field_slice(&self, range: IdRange) -> &[FieldDecl] {
        &self.fields[range.as_range()]
    }

    /// Returns params slice for `range`.
    #[must_use]
    pub fn param_slice(&self, range: IdRange) -> &[ParamDecl] {
        &self.params[range.as_range()]
    }

    /// Returns elifs slice for `range`.
    #[must_use]
    pub fn elif_slice(&self, range: IdRange) -> &[ElifBranch] {
        &self.elifs[range.as_range()]
    }

    /// Returns bindings slice for `range`.
    #[must_use]
    pub fn binding_slice(&self, range: IdRange) -> &[RecordBinding] {
        &self.bindings[range.as_range()]
    }

    /// Returns idents slice for `range`.
    #[must_use]
    pub fn ident_slice(&self, range: IdRange) -> &[SpannedIdent] {
        &self.idents[range.as_range()]
    }
}
