#![forbid(unsafe_code)]

//! VartaScript (`EP03-A`) bounded source loader, lexer, arena AST, and parser.
//!
//! Implements `VS-LANG-001` §3–4 and `VS-ARCH-001` §5.1–5.2 & §9 without
//! semantic analysis, PIR lowering, or runtime execution (`EP03-B..E` gated).

pub mod ast;
pub mod diag;
pub mod lexer;
pub mod limits;
pub mod parser;
pub mod source;

pub use ast::{
    AstArena, AstModule, BinOp, Decl, DeclId, EffectKind, ElifBranch, Expr, ExprId, FieldDecl,
    IdRange, Literal, ParamDecl, QualifiedName, RecordBinding, SpannedIdent, Stmt, StmtId,
    TypeExpr, TypeId, UnaryOp,
};
pub use diag::{Diagnostic, DiagnosticBag, DiagnosticCode, DiagnosticSeverity, Span};
pub use lexer::{lex, Token, TokenKind};
pub use limits::CompilerLimits;
pub use parser::{parse_bytes, parse_str, parse_tokens, ParseOutput};
pub use source::SourceFile;
