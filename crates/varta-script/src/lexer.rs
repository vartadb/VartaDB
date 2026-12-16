use serde::{Deserialize, Serialize};

use crate::diag::{Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::limits::CompilerLimits;
use crate::source::SourceFile;

/// Lexical token kinds for VartaScript (`VS-LANG-001` §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TokenKind {
    // Indentation & structure
    Newline,
    Indent,
    Dedent,
    Eof,

    // Reserved keywords (28)
    KwModule,
    KwRecord,
    KwDef,
    KwProcedure,
    KwRead,
    KwWrite,
    KwLet,
    KwVar,
    KwIf,
    KwElif,
    KwElse,
    KwFor,
    KwIn,
    KwWhile,
    KwLimit,
    KwBreak,
    KwContinue,
    KwReturn,
    KwTry,
    KwExcept,
    KwRaise,
    KwPass,
    KwAnd,
    KwOr,
    KwNot,
    KwTrue,
    KwFalse,
    KwNone,

    // Identifiers & literals
    Ident(String),
    Integer(String),
    Decimal(String),
    String { value: String, is_template: bool },

    // Punctuation & operators
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Colon,
    Comma,
    Dot,
    Arrow,   // ->
    EqEq,    // ==
    NotEq,   // !=
    LtEq,    // <=
    GtEq,    // >=
    Lt,      // <
    Gt,      // >
    Assign,  // =
    Plus,    // +
    Minus,   // -
    Star,    // *
    Slash,   // /
    Percent, // %
}

impl TokenKind {
    /// Returns a human-readable token label for diagnostics (never echoing secret literal contents).
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Newline => "NEWLINE",
            Self::Indent => "INDENT",
            Self::Dedent => "DEDENT",
            Self::Eof => "EOF",
            Self::KwModule => "'module'",
            Self::KwRecord => "'record'",
            Self::KwDef => "'def'",
            Self::KwProcedure => "'procedure'",
            Self::KwRead => "'read'",
            Self::KwWrite => "'write'",
            Self::KwLet => "'let'",
            Self::KwVar => "'var'",
            Self::KwIf => "'if'",
            Self::KwElif => "'elif'",
            Self::KwElse => "'else'",
            Self::KwFor => "'for'",
            Self::KwIn => "'in'",
            Self::KwWhile => "'while'",
            Self::KwLimit => "'limit'",
            Self::KwBreak => "'break'",
            Self::KwContinue => "'continue'",
            Self::KwReturn => "'return'",
            Self::KwTry => "'try'",
            Self::KwExcept => "'except'",
            Self::KwRaise => "'raise'",
            Self::KwPass => "'pass'",
            Self::KwAnd => "'and'",
            Self::KwOr => "'or'",
            Self::KwNot => "'not'",
            Self::KwTrue => "'True'",
            Self::KwFalse => "'False'",
            Self::KwNone => "'None'",
            Self::Ident(_) => "identifier",
            Self::Integer(_) => "integer literal",
            Self::Decimal(_) => "decimal literal",
            Self::String { .. } => "string literal",
            Self::LParen => "'('",
            Self::RParen => "')'",
            Self::LBracket => "'['",
            Self::RBracket => "']'",
            Self::LBrace => "'{'",
            Self::RBrace => "'}'",
            Self::Colon => "':'",
            Self::Comma => "','",
            Self::Dot => "'.'",
            Self::Arrow => "'->'",
            Self::EqEq => "'=='",
            Self::NotEq => "'!='",
            Self::LtEq => "'<='",
            Self::GtEq => "'>='",
            Self::Lt => "'<'",
            Self::Gt => "'>'",
            Self::Assign => "'='",
            Self::Plus => "'+'",
            Self::Minus => "'-'",
            Self::Star => "'*'",
            Self::Slash => "'/'",
            Self::Percent => "'%'",
        }
    }
}

/// A lexical token paired with its source [`Span`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Lexes a normalized [`SourceFile`] into a bounded token stream.
pub fn lex(source: &SourceFile, limits: &CompilerLimits, diags: &mut DiagnosticBag) -> Vec<Token> {
    let mut lexer = Lexer {
        source,
        src: source.as_str(),
        bytes: source.as_str().as_bytes(),
        pos: 0,
        limits,
        diags,
        tokens: Vec::new(),
        indent_stack: vec![0],
        paren_depth: 0,
        at_line_start: true,
        aborted: false,
    };
    lexer.run();
    lexer.tokens
}

struct Lexer<'a> {
    source: &'a SourceFile,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    limits: &'a CompilerLimits,
    diags: &'a mut DiagnosticBag,
    tokens: Vec<Token>,
    indent_stack: Vec<usize>,
    paren_depth: usize,
    at_line_start: bool,
    aborted: bool,
}

impl<'a> Lexer<'a> {
    fn run(&mut self) {
        while self.pos < self.bytes.len() && !self.aborted {
            if self.at_line_start {
                self.handle_line_start();
                continue;
            }

            let b = self.bytes[self.pos];
            match b {
                b' ' => {
                    self.pos += 1;
                }
                b'\t' => {
                    let span = self.source.span(self.pos, self.pos + 1);
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0104,
                        span,
                        "tab character is not allowed outside string literals",
                    ));
                    self.pos += 1;
                }
                b'\r' => {
                    let span = self.source.span(self.pos, self.pos + 1);
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0103,
                        span,
                        "unexpected carriage return outside string literal",
                    ));
                    self.pos += 1;
                }
                b'\n' => {
                    let start = self.pos;
                    self.pos += 1;
                    if self.paren_depth == 0 {
                        let span = self.source.span(start, self.pos);
                        self.push_token(Token {
                            kind: TokenKind::Newline,
                            span,
                        });
                    }
                    self.at_line_start = true;
                }
                b'#' => {
                    self.skip_comment();
                }
                b'"' => {
                    if self.src[self.pos..].starts_with("\"\"\"") {
                        self.lex_triple_string();
                    } else {
                        self.lex_string();
                    }
                }
                b'\'' => {
                    let start = self.pos;
                    self.pos += 1;
                    let span = self.source.span(start, self.pos);
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0106,
                        span,
                        "single-quoted strings are not supported; use double quotes",
                    ));
                }
                b'0'..=b'9' => {
                    self.lex_number();
                }
                b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                    self.lex_ident_or_keyword();
                }
                b'(' => {
                    self.paren_depth += 1;
                    self.push_simple(TokenKind::LParen, 1);
                }
                b')' => {
                    if self.paren_depth > 0 {
                        self.paren_depth -= 1;
                    } else {
                        let span = self.source.span(self.pos, self.pos + 1);
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0109,
                            span,
                            "unmatched closing ')'",
                        ));
                    }
                    self.push_simple(TokenKind::RParen, 1);
                }
                b'[' => {
                    self.paren_depth += 1;
                    self.push_simple(TokenKind::LBracket, 1);
                }
                b']' => {
                    if self.paren_depth > 0 {
                        self.paren_depth -= 1;
                    } else {
                        let span = self.source.span(self.pos, self.pos + 1);
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0109,
                            span,
                            "unmatched closing ']'",
                        ));
                    }
                    self.push_simple(TokenKind::RBracket, 1);
                }
                b'{' => self.push_simple(TokenKind::LBrace, 1),
                b'}' => self.push_simple(TokenKind::RBrace, 1),
                b':' => self.push_simple(TokenKind::Colon, 1),
                b',' => self.push_simple(TokenKind::Comma, 1),
                b'.' => self.push_simple(TokenKind::Dot, 1),
                b'+' => self.push_simple(TokenKind::Plus, 1),
                b'*' => self.push_simple(TokenKind::Star, 1),
                b'/' => self.push_simple(TokenKind::Slash, 1),
                b'%' => self.push_simple(TokenKind::Percent, 1),
                b'-' => {
                    if self.bytes.get(self.pos + 1) == Some(&b'>') {
                        self.push_simple(TokenKind::Arrow, 2);
                    } else {
                        self.push_simple(TokenKind::Minus, 1);
                    }
                }
                b'=' => {
                    if self.bytes.get(self.pos + 1) == Some(&b'=') {
                        self.push_simple(TokenKind::EqEq, 2);
                    } else {
                        self.push_simple(TokenKind::Assign, 1);
                    }
                }
                b'!' => {
                    if self.bytes.get(self.pos + 1) == Some(&b'=') {
                        self.push_simple(TokenKind::NotEq, 2);
                    } else {
                        let span = self.source.span(self.pos, self.pos + 1);
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0103,
                            span,
                            "unexpected '!'; use 'not' for boolean negation",
                        ));
                        self.pos += 1;
                    }
                }
                b'<' => {
                    if self.bytes.get(self.pos + 1) == Some(&b'=') {
                        self.push_simple(TokenKind::LtEq, 2);
                    } else {
                        self.push_simple(TokenKind::Lt, 1);
                    }
                }
                b'>' => {
                    if self.bytes.get(self.pos + 1) == Some(&b'=') {
                        self.push_simple(TokenKind::GtEq, 2);
                    } else {
                        self.push_simple(TokenKind::Gt, 1);
                    }
                }
                _ => {
                    let ch_len = self.src[self.pos..]
                        .chars()
                        .next()
                        .map_or(1, char::len_utf8);
                    let span = self.source.span(self.pos, self.pos + ch_len);
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0103,
                        span,
                        "unexpected character outside string literal or comment",
                    ));
                    self.pos += ch_len;
                }
            }
        }

        if self.aborted {
            return;
        }

        if self.paren_depth > 0 {
            let eof_span = self.source.span(self.bytes.len(), self.bytes.len());
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0109,
                eof_span,
                "unclosed '(' or '[' before end of file",
            ));
        }

        let needs_newline = matches!(
            self.tokens.last().map(|t| &t.kind),
            Some(k) if !matches!(k, TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent)
        );
        let eof_span = self.source.span(self.bytes.len(), self.bytes.len());
        if needs_newline {
            self.push_token(Token {
                kind: TokenKind::Newline,
                span: eof_span,
            });
        }

        while self.indent_stack.len() > 1 && !self.aborted {
            self.indent_stack.pop();
            self.push_token(Token {
                kind: TokenKind::Dedent,
                span: eof_span,
            });
        }

        if !self.aborted {
            self.push_token(Token {
                kind: TokenKind::Eof,
                span: eof_span,
            });
        }
    }

    fn handle_line_start(&mut self) {
        self.at_line_start = false;
        let line_start = self.pos;
        let mut spaces = 0usize;
        let mut saw_tab = false;
        let mut tab_pos = 0usize;

        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' => {
                    spaces += 1;
                    self.pos += 1;
                }
                b'\t' => {
                    if !saw_tab {
                        saw_tab = true;
                        tab_pos = self.pos;
                    }
                    self.pos += 1;
                }
                _ => break,
            }
        }

        if saw_tab {
            let span = self.source.span(tab_pos, tab_pos + 1);
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0104,
                span,
                "tab character is not allowed in indentation",
            ));
        }

        // Empty or comment-only line does not alter indentation.
        if self.pos >= self.bytes.len() {
            return;
        }
        if self.bytes[self.pos] == b'\n' {
            self.pos += 1;
            self.at_line_start = true;
            return;
        }
        if self.bytes[self.pos] == b'#' {
            self.skip_comment();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'\n' {
                self.pos += 1;
                self.at_line_start = true;
            }
            return;
        }

        if self.paren_depth > 0 {
            return;
        }

        if !spaces.is_multiple_of(4) {
            let span = self.source.span(line_start, self.pos);
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0105,
                span,
                "indentation must be a multiple of 4 spaces",
            ));
            return;
        }

        let current = *self.indent_stack.last().unwrap_or(&0);
        if spaces > current {
            let span = self.source.span(line_start, self.pos);
            if spaces != current + 4 {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0105,
                    span,
                    "unexpected extra indentation; expected 4 spaces per level",
                ));
            }
            self.indent_stack.push(current + 4);
            self.push_token(Token {
                kind: TokenKind::Indent,
                span,
            });
        } else if spaces < current {
            let span = self.source.span(line_start, self.pos);
            while let Some(&top) = self.indent_stack.last() {
                if top > spaces {
                    self.indent_stack.pop();
                    self.push_token(Token {
                        kind: TokenKind::Dedent,
                        span,
                    });
                } else {
                    break;
                }
            }
            if self.indent_stack.last().copied() != Some(spaces) {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0105,
                    span,
                    "inconsistent dedentation level",
                ));
            }
        }
    }

    fn skip_comment(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
            if self.bytes[self.pos] == b'\t' {
                let span = self.source.span(self.pos, self.pos + 1);
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0104,
                    span,
                    "tab character is not allowed outside string literals",
                ));
            }
            self.pos += 1;
        }
    }

    fn lex_string(&mut self) {
        let start = self.pos;
        self.pos += 1; // opening '"'
        let mut out = String::new();
        let mut closed = false;

        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            match b {
                b'"' => {
                    self.pos += 1;
                    closed = true;
                    break;
                }
                b'\n' | b'\r' => {
                    break;
                }
                b'\\' => {
                    let esc_start = self.pos;
                    self.pos += 1;
                    if self.pos >= self.bytes.len() {
                        break;
                    }
                    match self.bytes[self.pos] {
                        b'"' => {
                            out.push('"');
                            self.pos += 1;
                        }
                        b'\\' => {
                            out.push('\\');
                            self.pos += 1;
                        }
                        b'n' => {
                            out.push('\n');
                            self.pos += 1;
                        }
                        b'r' => {
                            out.push('\r');
                            self.pos += 1;
                        }
                        b't' => {
                            out.push('\t');
                            self.pos += 1;
                        }
                        b'u' => {
                            self.pos += 1;
                            if let Some(ch) = self.lex_unicode_escape(esc_start) {
                                out.push(ch);
                            }
                        }
                        _ => {
                            let ch_len = self.src[self.pos..]
                                .chars()
                                .next()
                                .map_or(1, char::len_utf8);
                            let span = self.source.span(esc_start, self.pos + ch_len);
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0107,
                                span,
                                "unsupported string escape sequence",
                            ));
                            self.pos += ch_len;
                        }
                    }
                }
                _ => {
                    let ch = self.src[self.pos..].chars().next().unwrap_or('\0');
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }

            if out.len() > self.limits.max_string_bytes {
                let span = self.source.span(start, self.pos);
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0106,
                    span,
                    "string literal exceeds maximum byte length",
                ));
                // Skip to closing quote or newline to recover cleanly.
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b'"'
                    && self.bytes[self.pos] != b'\n'
                {
                    self.pos += 1;
                }
                if self.pos < self.bytes.len() && self.bytes[self.pos] == b'"' {
                    self.pos += 1;
                }
                return;
            }
        }

        let span = self.source.span(start, self.pos);
        if !closed {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0106,
                span,
                "unterminated string literal",
            ));
            return;
        }
        self.push_token(Token {
            kind: TokenKind::String {
                value: out,
                is_template: false,
            },
            span,
        });
    }

    fn lex_unicode_escape(&mut self, esc_start: usize) -> Option<char> {
        if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'{' {
            let span = self.source.span(esc_start, self.pos);
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0107,
                span,
                "expected '{' in unicode escape \\u{...}",
            ));
            return None;
        }
        self.pos += 1; // '{'
        let hex_start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_hexdigit() {
            self.pos += 1;
        }
        let hex_end = self.pos;
        if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'}' {
            let span = self.source.span(esc_start, self.pos);
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0107,
                span,
                "unterminated unicode escape \\u{...}",
            ));
            return None;
        }
        self.pos += 1; // '}'
        let hex = &self.src[hex_start..hex_end];
        if hex.is_empty() || hex.len() > 6 {
            let span = self.source.span(esc_start, self.pos);
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0107,
                span,
                "unicode escape must contain 1 to 6 hexadecimal digits",
            ));
            return None;
        }
        let code_point = u32::from_str_radix(hex, 16).ok();
        let ch = code_point.and_then(char::from_u32);
        if ch.is_none() {
            let span = self.source.span(esc_start, self.pos);
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0107,
                span,
                "unicode escape is not a valid Unicode scalar value",
            ));
        }
        ch
    }

    fn lex_triple_string(&mut self) {
        let start = self.pos;
        self.pos += 3; // opening """
        let content_start = self.pos;
        if let Some(rel_end) = self.src[content_start..].find("\"\"\"") {
            let content_end = content_start + rel_end;
            let content = &self.src[content_start..content_end];
            self.pos = content_end + 3;
            let span = self.source.span(start, self.pos);
            if content.len() > self.limits.max_string_bytes {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0106,
                    span,
                    "triple-quoted template literal exceeds maximum byte length",
                ));
                return;
            }
            self.push_token(Token {
                kind: TokenKind::String {
                    value: content.to_owned(),
                    is_template: true,
                },
                span,
            });
        } else {
            self.pos = self.bytes.len();
            let span = self.source.span(start, self.pos);
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0106,
                span,
                "unterminated triple-quoted template literal",
            ));
        }
    }

    fn lex_number(&mut self) {
        let start = self.pos;
        let (int_digits, int_ok) = self.scan_digit_group();
        let mut is_decimal = false;
        let mut frac_digits = String::new();
        let mut frac_ok = true;

        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            is_decimal = true;
            self.pos += 1;
            if self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                let (digits, ok) = self.scan_digit_group();
                frac_digits = digits;
                frac_ok = ok;
            } else {
                frac_ok = false;
            }
        }

        // Reject trailing identifier characters (e.g. 0x10, 123abc, 1.5e2).
        let mut bad_suffix = false;
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_alphabetic() || self.bytes[self.pos] == b'_')
        {
            bad_suffix = true;
            while self.pos < self.bytes.len()
                && (self.bytes[self.pos].is_ascii_alphanumeric() || self.bytes[self.pos] == b'_')
            {
                self.pos += 1;
            }
        }

        let span = self.source.span(start, self.pos);
        if !int_ok || !frac_ok || bad_suffix {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0108,
                span,
                if is_decimal && !frac_ok {
                    "decimal literal requires digits on both sides of '.'"
                } else {
                    "malformed numeric literal"
                },
            ));
            return;
        }

        if is_decimal {
            let mut value = int_digits;
            value.push('.');
            value.push_str(&frac_digits);
            self.push_token(Token {
                kind: TokenKind::Decimal(value),
                span,
            });
        } else {
            self.push_token(Token {
                kind: TokenKind::Integer(int_digits),
                span,
            });
        }
    }

    fn scan_digit_group(&mut self) -> (String, bool) {
        let mut digits = String::new();
        let mut prev_underscore = false;
        let mut ok = true;

        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_digit() {
                digits.push(b as char);
                prev_underscore = false;
                self.pos += 1;
            } else if b == b'_' {
                if digits.is_empty() || prev_underscore {
                    ok = false;
                }
                prev_underscore = true;
                self.pos += 1;
            } else {
                break;
            }
        }

        if prev_underscore || digits.is_empty() {
            ok = false;
        }
        (digits, ok)
    }

    fn lex_ident_or_keyword(&mut self) {
        let start = self.pos;
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_alphanumeric() || self.bytes[self.pos] == b'_')
        {
            self.pos += 1;
        }
        let lexeme = &self.src[start..self.pos];
        let span = self.source.span(start, self.pos);
        let kind = match lexeme {
            "module" => TokenKind::KwModule,
            "record" => TokenKind::KwRecord,
            "def" => TokenKind::KwDef,
            "procedure" => TokenKind::KwProcedure,
            "read" => TokenKind::KwRead,
            "write" => TokenKind::KwWrite,
            "let" => TokenKind::KwLet,
            "var" => TokenKind::KwVar,
            "if" => TokenKind::KwIf,
            "elif" => TokenKind::KwElif,
            "else" => TokenKind::KwElse,
            "for" => TokenKind::KwFor,
            "in" => TokenKind::KwIn,
            "while" => TokenKind::KwWhile,
            "limit" => TokenKind::KwLimit,
            "break" => TokenKind::KwBreak,
            "continue" => TokenKind::KwContinue,
            "return" => TokenKind::KwReturn,
            "try" => TokenKind::KwTry,
            "except" => TokenKind::KwExcept,
            "raise" => TokenKind::KwRaise,
            "pass" => TokenKind::KwPass,
            "and" => TokenKind::KwAnd,
            "or" => TokenKind::KwOr,
            "not" => TokenKind::KwNot,
            "True" => TokenKind::KwTrue,
            "False" => TokenKind::KwFalse,
            "None" => TokenKind::KwNone,
            _ => TokenKind::Ident(lexeme.to_owned()),
        };
        self.push_token(Token { kind, span });
    }

    fn push_simple(&mut self, kind: TokenKind, len: usize) {
        let span = self.source.span(self.pos, self.pos + len);
        self.pos += len;
        self.push_token(Token { kind, span });
    }

    fn push_token(&mut self, token: Token) {
        if self.tokens.len() >= self.limits.max_tokens {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0110,
                token.span,
                format!(
                    "token count exceeds maximum of {} tokens",
                    self.limits.max_tokens
                ),
            ));
            self.aborted = true;
            return;
        }
        self.tokens.push(token);
    }
}
