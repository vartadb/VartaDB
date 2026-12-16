use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Valid UTF-8 byte-offset span within a normalized [`crate::SourceFile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Span {
    /// Inclusive start byte offset (UTF-8 char boundary).
    pub start: u32,
    /// Exclusive end byte offset (UTF-8 char boundary).
    pub end: u32,
    /// 1-based line number of `start`.
    pub line: u32,
    /// 1-based column number (Unicode scalar offset) of `start`.
    pub col: u32,
}

impl Span {
    /// Creates a new [`Span`].
    #[must_use]
    pub const fn new(start: u32, end: u32, line: u32, col: u32) -> Self {
        Self {
            start,
            end,
            line,
            col,
        }
    }

    /// Merges two spans, preserving the start of `self` and the end of `other`.
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        let (start, line, col) = if self.start <= other.start {
            (self.start, self.line, self.col)
        } else {
            (other.start, other.line, other.col)
        };
        let end = if self.end >= other.end {
            self.end
        } else {
            other.end
        };
        Self {
            start,
            end,
            line,
            col,
        }
    }
}

/// Severity of a compiler diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
}

/// Stable `VS01xx`–`VS05xx` diagnostic codes for `EP03-A`/`EP03-B`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiagnosticCode {
    /// Source exceeds `max_source_bytes`.
    VS0101,
    /// Source is not valid UTF-8.
    VS0102,
    /// Invalid character or non-ASCII identifier outside string/comment.
    VS0103,
    /// Tab character outside string literal.
    VS0104,
    /// Invalid indentation (not a multiple of 4 spaces, extra indent, or inconsistent dedent).
    VS0105,
    /// Unterminated or malformed string / triple-quoted template literal.
    VS0106,
    /// Invalid string escape sequence or Unicode scalar `\u{...}`.
    VS0107,
    /// Malformed integer or decimal literal.
    VS0108,
    /// Unclosed or mismatched delimiter (`(`, `)`, `[`, `]`, `{`, `}`).
    VS0109,
    /// Token count exceeds `max_tokens`.
    VS0110,
    /// Syntax error / unexpected token in grammar.
    VS0111,
    /// Reserved type or intrinsic namespace used as user declaration or binding.
    VS0112,
    /// Parse nesting depth exceeds `max_parse_depth`.
    VS0113,
    /// AST node count exceeds `max_ast_nodes`.
    VS0114,
    /// Missing `limit <INTEGER>` on `while` loop or invalid `raise error(...)` form.
    VS0115,
    /// Chained comparison is disallowed in VartaScript.
    VS0116,
    /// Diagnostic limit reached; additional errors suppressed.
    VS0199,

    // --- EP03-B Semantic / Type / Scope (`VS02xx`) ---
    /// Duplicate top-level declaration, field, parameter, or local redeclaration.
    VS0201,
    /// Undeclared symbol, type, record, field, or routine.
    VS0202,
    /// Recursive record field cycle.
    VS0203,
    /// Type mismatch or missing contextual type (`None`, `[]`, record literal).
    VS0204,
    /// Invalid assignment target (immutable `let`, parameter, loop var, or field).
    VS0205,
    /// Definite initialization violation (read before assignment).
    VS0206,
    /// Unsupported operator or operand types (e.g. `Decimal /`, `List`/`Record` equality, `Text` indexing).
    VS0207,
    /// Invalid record literal (missing/extra/duplicate fields).
    VS0208,
    /// Invalid intrinsic call (arity, type argument, or constant argument).
    VS0209,
    /// Invalid `raise error(code, msg)` or `except` clause.
    VS0210,
    /// Invalid integer or decimal literal range/precision/scale.
    VS0211,

    // --- EP03-B Effects / Control Flow / DAG (`VS03xx`) ---
    /// Effect lattice violation (`PURE` calling `READ`/`WRITE`, `READ` calling `WRITE`).
    VS0301,
    /// Direct or indirect recursion in call graph.
    VS0302,
    /// `try ... except UserError` is allowed only in `PURE` routines.
    VS0303,
    /// `READ`/`WRITE` routine or database intrinsic is unsupported in `EP03-B` pure runtime.
    VS0304,
    /// Non-`Unit` routine does not return on all reachable paths, or `Unit` returns a value.
    VS0305,
    /// `break`/`continue` outside loop, or invalid `while ... limit` bound.
    VS0306,

    // --- EP03-B PIR Verifier & Decoder (`VS04xx`) ---
    /// Malformed, truncated, or unsupported PIR encoding/version.
    VS0401,
    /// Invalid PIR block, slot, type, constant, routine, or error handle.
    VS0402,
    /// PIR slot type mismatch.
    VS0403,
    /// PIR uninitialized slot read along a control-flow path.
    VS0404,
    /// PIR effect or `UserError` region invariant violation.
    VS0405,
    /// PIR loop cycle missing `LoopTick` or `FuelCheck`.
    VS0406,
    /// PIR contains database `Query` operation rejected by `EP03-B` pure verifier.
    VS0407,
}

impl DiagnosticCode {
    /// Returns the canonical string code (e.g. `"VS0101"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VS0101 => "VS0101",
            Self::VS0102 => "VS0102",
            Self::VS0103 => "VS0103",
            Self::VS0104 => "VS0104",
            Self::VS0105 => "VS0105",
            Self::VS0106 => "VS0106",
            Self::VS0107 => "VS0107",
            Self::VS0108 => "VS0108",
            Self::VS0109 => "VS0109",
            Self::VS0110 => "VS0110",
            Self::VS0111 => "VS0111",
            Self::VS0112 => "VS0112",
            Self::VS0113 => "VS0113",
            Self::VS0114 => "VS0114",
            Self::VS0115 => "VS0115",
            Self::VS0116 => "VS0116",
            Self::VS0199 => "VS0199",
            Self::VS0201 => "VS0201",
            Self::VS0202 => "VS0202",
            Self::VS0203 => "VS0203",
            Self::VS0204 => "VS0204",
            Self::VS0205 => "VS0205",
            Self::VS0206 => "VS0206",
            Self::VS0207 => "VS0207",
            Self::VS0208 => "VS0208",
            Self::VS0209 => "VS0209",
            Self::VS0210 => "VS0210",
            Self::VS0211 => "VS0211",
            Self::VS0301 => "VS0301",
            Self::VS0302 => "VS0302",
            Self::VS0303 => "VS0303",
            Self::VS0304 => "VS0304",
            Self::VS0305 => "VS0305",
            Self::VS0306 => "VS0306",
            Self::VS0401 => "VS0401",
            Self::VS0402 => "VS0402",
            Self::VS0403 => "VS0403",
            Self::VS0404 => "VS0404",
            Self::VS0405 => "VS0405",
            Self::VS0406 => "VS0406",
            Self::VS0407 => "VS0407",
        }
    }
}

/// Sanitized compiler diagnostic with stable code and source span.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("[{code:?}] {line}:{col}: {message}", line = span.line, col = span.col)]
pub struct Diagnostic {
    pub code: DiagnosticCode,
    pub severity: DiagnosticSeverity,
    pub span: Span,
    pub message: String,
    pub suggestion: Option<String>,
}

impl Diagnostic {
    /// Creates an error diagnostic.
    #[must_use]
    pub fn error(code: DiagnosticCode, span: Span, message: impl Into<String>) -> Self {
        Self {
            code,
            severity: DiagnosticSeverity::Error,
            span,
            message: message.into(),
            suggestion: None,
        }
    }

    /// Attaches a short remediation hint.
    #[must_use]
    pub fn with_suggestion(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestion = Some(suggestion.into());
        self
    }
}

/// Bounded collector for compiler diagnostics (caps at `max_errors`, default 32).
#[derive(Debug, Clone)]
pub struct DiagnosticBag {
    max_errors: usize,
    items: Vec<Diagnostic>,
    truncated: bool,
}

impl DiagnosticBag {
    /// Creates a new bounded diagnostic bag.
    #[must_use]
    pub fn new(max_errors: usize) -> Self {
        Self {
            max_errors: max_errors.max(1),
            items: Vec::new(),
            truncated: false,
        }
    }

    /// Pushes an error diagnostic if under the cap; records truncation once when full.
    pub fn push(&mut self, diag: Diagnostic) {
        if self.items.len() < self.max_errors {
            self.items.push(diag);
        } else if !self.truncated {
            self.truncated = true;
            if let Some(last) = self.items.last_mut() {
                *last = Diagnostic::error(
                    DiagnosticCode::VS0199,
                    diag.span,
                    "diagnostic limit reached; further errors suppressed",
                );
            }
        }
    }

    /// Returns `true` if any error diagnostic was recorded.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.items
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error)
    }

    /// Returns `true` if the error cap was hit.
    #[must_use]
    pub const fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Returns collected diagnostics.
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.items
    }

    /// Consumes the bag and returns the collected diagnostics.
    #[must_use]
    pub fn into_vec(self) -> Vec<Diagnostic> {
        self.items
    }
}
