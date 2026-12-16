#![forbid(unsafe_code)]

//! VartaScript (`EP03-A` & `EP03-B`) bounded compiler, typed PIR verifier,
//! and pure iterative stack-frame runtime (`VS-CORE`).
//!
//! Implements `VS-LANG-001` §3–6 & §9–10 and `VS-ARCH-001` §5–6 & §9 without
//! `EP03-C` database query execution, `EP03-D` write procedures, or `EP04–EP06`
//! triggers/async/catalog deployment.

pub mod ast;
pub mod diag;
pub mod lexer;
pub mod limits;
pub mod parser;
pub mod pir;
pub mod sema;
pub mod source;
pub mod types;
pub mod verifier;
pub mod vm;

pub use ast::{
    AstArena, AstModule, BinOp, Decl, DeclId, EffectKind, ElifBranch, Expr, ExprId, FieldDecl,
    IdRange, Literal, ParamDecl, QualifiedName, RecordBinding, SpannedIdent, Stmt, StmtId,
    TypeExpr, TypeId, UnaryOp,
};
pub use diag::{Diagnostic, DiagnosticBag, DiagnosticCode, DiagnosticSeverity, Span};
pub use lexer::{lex, Token, TokenKind};
pub use limits::CompilerLimits;
pub use parser::{parse_bytes, parse_str, parse_tokens, ParseOutput};
pub use pir::{
    decode_pir_bytes, encode_pir_bytes, BlockId, ConstId, ExceptionRegion, LoopId, PirBlock,
    PirConst, PirModule, PirOp, PirRoutine, PirTerm, PirUserError, RoutineId, RuntimeLimits,
    SlotId, UserErrorId, PIR_FORMAT_VERSION, PIR_MAGIC,
};
pub use sema::{
    compile_ast, compile_bytes, compile_str, optimize_pir, CompileOptions, CompileOutput,
};
pub use source::SourceFile;
pub use types::{RecordDef, RecordId, TyId, TypeKind, TypeTable, Value};
pub use verifier::{verify_pir_pure, verify_pir_structural};
pub use vm::{
    execute_pure, CancelToken, ExecutionOutput, ExecutionStats, RuntimeError, RuntimeErrorKind,
};
