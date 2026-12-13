//! VQL Lexer with byte spans, structured diagnostics, and token/byte bounds.

use varta_types::{FiniteF64, Result, VartaError};

/// Byte offset span in the source query string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

/// Resource bounds enforced during VQL lexing and parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VqlLimits {
    pub max_query_bytes: usize,
    pub max_tokens: usize,
    pub max_expr_depth: usize,
}

impl Default for VqlLimits {
    fn default() -> Self {
        Self {
            max_query_bytes: 64 * 1024, // 64 KiB
            max_tokens: 4096,
            max_expr_depth: 64,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    // Reserved keywords
    Create,
    Collection,
    Index,
    Begin,
    Commit,
    Rollback,
    Explain,
    Or,
    And,
    Not,
    IsNull,
    IsMissing,
    Asc,
    Desc,
    True,
    False,
    Null,

    // Identifiers & Parameters
    Ident(String),
    QuotedIdent(String),
    Param(String),

    // Literals
    String(String),
    Int(i64),
    Float(FiniteF64),

    // Operators & Punctuation
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    EqEq,
    NotEq,
    GtEq,
    LtEq,
    Gt,
    Lt,
    Dot,
    Comma,
    Colon,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Tokenizes `input` into a bounded stream of [`Token`]s.
pub fn tokenize(input: &str, limits: &VqlLimits) -> Result<Vec<Token>> {
    if input.len() > limits.max_query_bytes {
        return Err(VartaError::resource_limit(format!(
            "query byte length {} exceeds max_query_bytes ({})",
            input.len(),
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

        // Line comments `// ...`
        if b == b'/' && bytes.get(pos + 1) == Some(&b'/') {
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }

        if tokens.len() >= limits.max_tokens {
            return Err(VartaError::resource_limit(format!(
                "token count exceeds max_tokens ({})",
                limits.max_tokens
            )));
        }

        let start = pos;
        let kind = match b {
            b'.' => {
                pos += 1;
                TokenKind::Dot
            }
            b',' => {
                pos += 1;
                TokenKind::Comma
            }
            b':' => {
                pos += 1;
                TokenKind::Colon
            }
            b'(' => {
                pos += 1;
                TokenKind::LParen
            }
            b')' => {
                pos += 1;
                TokenKind::RParen
            }
            b'{' => {
                pos += 1;
                TokenKind::LBrace
            }
            b'}' => {
                pos += 1;
                TokenKind::RBrace
            }
            b'[' => {
                pos += 1;
                TokenKind::LBracket
            }
            b']' => {
                pos += 1;
                TokenKind::RBracket
            }
            b'=' => {
                if bytes.get(pos + 1) == Some(&b'=') {
                    pos += 2;
                    TokenKind::EqEq
                } else {
                    pos += 1;
                    TokenKind::Eq
                }
            }
            b'!' => {
                if bytes.get(pos + 1) == Some(&b'=') {
                    pos += 2;
                    TokenKind::NotEq
                } else {
                    return Err(VartaError::invalid_query(format!(
                        "unexpected '!' at byte {start}; use 'not' or '!='"
                    )));
                }
            }
            b'>' => {
                if bytes.get(pos + 1) == Some(&b'=') {
                    pos += 2;
                    TokenKind::GtEq
                } else {
                    pos += 1;
                    TokenKind::Gt
                }
            }
            b'<' => {
                if bytes.get(pos + 1) == Some(&b'=') {
                    pos += 2;
                    TokenKind::LtEq
                } else {
                    pos += 1;
                    TokenKind::Lt
                }
            }
            b'$' => {
                pos += 1;
                let name = read_ident(input, &mut pos, start)?;
                TokenKind::Param(name)
            }
            b'"' => {
                let s = read_string(input, &mut pos, start)?;
                TokenKind::String(s)
            }
            b'+' => {
                pos += 1;
                TokenKind::Plus
            }
            b'*' => {
                pos += 1;
                TokenKind::Star
            }
            b'/' => {
                pos += 1;
                TokenKind::Slash
            }
            b'%' => {
                pos += 1;
                TokenKind::Percent
            }
            b'`' => {
                let name = read_quoted_ident(input, &mut pos, start)?;
                TokenKind::QuotedIdent(name)
            }
            b'-' => {
                let prev_is_value = tokens.last().is_some_and(|t: &Token| {
                    matches!(
                        t.kind,
                        TokenKind::Ident(_)
                            | TokenKind::QuotedIdent(_)
                            | TokenKind::Param(_)
                            | TokenKind::Int(_)
                            | TokenKind::Float(_)
                            | TokenKind::String(_)
                            | TokenKind::True
                            | TokenKind::False
                            | TokenKind::Null
                            | TokenKind::RParen
                            | TokenKind::RBracket
                            | TokenKind::RBrace
                    )
                });
                if !prev_is_value && bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) {
                    read_number(input, &mut pos, start)?
                } else {
                    pos += 1;
                    TokenKind::Minus
                }
            }
            b'0'..=b'9' => read_number(input, &mut pos, start)?,
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let ident = read_ident(input, &mut pos, start)?;
                match ident.as_str() {
                    "create" => TokenKind::Create,
                    "collection" => TokenKind::Collection,
                    "index" => TokenKind::Index,
                    "begin" => TokenKind::Begin,
                    "commit" => TokenKind::Commit,
                    "rollback" => TokenKind::Rollback,
                    "explain" => TokenKind::Explain,
                    "or" => TokenKind::Or,
                    "and" => TokenKind::And,
                    "not" => TokenKind::Not,
                    "is_null" => TokenKind::IsNull,
                    "is_missing" => TokenKind::IsMissing,
                    "asc" => TokenKind::Asc,
                    "desc" => TokenKind::Desc,
                    "true" => TokenKind::True,
                    "false" => TokenKind::False,
                    "null" => TokenKind::Null,
                    _ => TokenKind::Ident(ident),
                }
            }
            _ => {
                return Err(VartaError::invalid_query(format!(
                    "unexpected byte 0x{b:02x} at offset {start}"
                )));
            }
        };

        tokens.push(Token {
            kind,
            span: Span { start, end: pos },
        });
    }

    Ok(tokens)
}

fn read_ident(input: &str, pos: &mut usize, start: usize) -> Result<String> {
    let bytes = input.as_bytes();
    let ident_start = *pos;
    if ident_start >= bytes.len()
        || !(bytes[ident_start].is_ascii_alphabetic() || bytes[ident_start] == b'_')
    {
        return Err(VartaError::invalid_query(format!(
            "expected ASCII identifier at byte {start}"
        )));
    }
    *pos += 1;
    while *pos < bytes.len() && (bytes[*pos].is_ascii_alphanumeric() || bytes[*pos] == b'_') {
        *pos += 1;
    }
    Ok(input[ident_start..*pos].to_string())
}

fn read_quoted_ident(input: &str, pos: &mut usize, start: usize) -> Result<String> {
    *pos += 1; // skip opening '`'
    let mut out = String::new();
    while *pos < input.len() {
        let rest = &input[*pos..];
        let mut chars = rest.chars();
        let Some(ch) = chars.next() else {
            break;
        };
        *pos += ch.len_utf8();
        if ch == '`' {
            if input.as_bytes().get(*pos) == Some(&b'`') {
                *pos += 1;
                out.push('`');
            } else {
                if out.is_empty() {
                    return Err(VartaError::invalid_query(format!(
                        "empty quoted identifier at byte {start}"
                    )));
                }
                return Ok(out);
            }
        } else {
            out.push(ch);
        }
    }
    Err(VartaError::invalid_query(format!(
        "unterminated quoted identifier starting at byte {start}"
    )))
}

fn read_string(input: &str, pos: &mut usize, start: usize) -> Result<String> {
    let bytes = input.as_bytes();
    *pos += 1; // skip opening '"'
    let mut out = String::new();
    while *pos < bytes.len() {
        let b = bytes[*pos];
        if b == b'"' {
            *pos += 1;
            return Ok(out);
        }
        if b == b'\\' {
            *pos += 1;
            if *pos >= bytes.len() {
                return Err(VartaError::invalid_query(format!(
                    "unterminated escape sequence at byte {start}"
                )));
            }
            let esc = bytes[*pos];
            *pos += 1;
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                _ => {
                    return Err(VartaError::invalid_query(format!(
                        "unsupported string escape '\\{}' at byte {}",
                        esc as char,
                        *pos - 1
                    )));
                }
            }
            continue;
        }
        if b < 0x20 {
            return Err(VartaError::invalid_query(format!(
                "unescaped control character in string at byte {}",
                *pos
            )));
        }
        // Safe UTF-8 char boundary read
        let ch = input[*pos..]
            .chars()
            .next()
            .ok_or_else(|| VartaError::invalid_query("unexpected end of string"))?;
        out.push(ch);
        *pos += ch.len_utf8();
    }

    Err(VartaError::invalid_query(format!(
        "unterminated string literal starting at byte {start}"
    )))
}

fn read_number(input: &str, pos: &mut usize, start: usize) -> Result<TokenKind> {
    let bytes = input.as_bytes();
    if bytes[*pos] == b'-' {
        *pos += 1;
        if *pos >= bytes.len() || !bytes[*pos].is_ascii_digit() {
            return Err(VartaError::invalid_query(format!(
                "invalid '-' at byte {start}"
            )));
        }
    }
    while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
        *pos += 1;
    }

    let mut is_float = false;
    if *pos < bytes.len()
        && bytes[*pos] == b'.'
        && bytes.get(*pos + 1).is_some_and(u8::is_ascii_digit)
    {
        is_float = true;
        *pos += 1;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
    }

    if *pos < bytes.len() && (bytes[*pos] == b'e' || bytes[*pos] == b'E') {
        is_float = true;
        *pos += 1;
        if *pos < bytes.len() && (bytes[*pos] == b'+' || bytes[*pos] == b'-') {
            *pos += 1;
        }
        if *pos >= bytes.len() || !bytes[*pos].is_ascii_digit() {
            return Err(VartaError::invalid_query(format!(
                "invalid exponent in number at byte {start}"
            )));
        }
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
    }

    let slice = &input[start..*pos];
    if is_float {
        let f: f64 = slice.parse().map_err(|_| {
            VartaError::invalid_query(format!("invalid float literal '{slice}' at byte {start}"))
        })?;
        Ok(TokenKind::Float(FiniteF64::new(f)?))
    } else {
        let i: i64 = slice.parse().map_err(|_| {
            VartaError::invalid_query(format!(
                "integer literal '{slice}' out of 64-bit signed range at byte {start}"
            ))
        })?;
        Ok(TokenKind::Int(i))
    }
}
