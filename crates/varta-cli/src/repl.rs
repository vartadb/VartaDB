//! Unified VartaDB CLI helpers: exit codes, secure profiles, redacted history,
//! output formatting (`table`/`json`/`csv`), multiline parser completeness, and
//! basic syntax highlighting / autocomplete (`CLI01–10`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as JsonValue};
use varta_types::{ErrorCode, Result, VartaError};

/// Deterministic CLI exit codes (`CLI07`).
pub fn exit_code_for_error(err: &VartaError) -> u8 {
    match err.code {
        ErrorCode::InvalidQuery
        | ErrorCode::TypeError
        | ErrorCode::UnknownField
        | ErrorCode::AmbiguousReference
        | ErrorCode::ConstraintViolation
        | ErrorCode::AssertionFailed
        | ErrorCode::ContractViolation
        | ErrorCode::NumericOverflow
        | ErrorCode::InvalidCursor
        | ErrorCode::NotFound
        | ErrorCode::AlreadyExists
        | ErrorCode::Conflict => 5,
        ErrorCode::Unauthenticated | ErrorCode::Forbidden => 4,
        ErrorCode::UnsupportedFeature | ErrorCode::UnsupportedVersion => 7,
        ErrorCode::Cancelled | ErrorCode::DeadlineExceeded => 6,
        ErrorCode::StorageError
        | ErrorCode::Corruption
        | ErrorCode::UnknownCommit
        | ErrorCode::SnapshotExpired => 3,
        ErrorCode::ResourceLimit | ErrorCode::Internal => 1,
    }
}

/// Output format for CLI query results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Table,
    Json,
    Csv,
}

impl OutputFormat {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "table" => Ok(Self::Table),
            "json" => Ok(Self::Json),
            "csv" => Ok(Self::Csv),
            other => Err(VartaError::invalid_query(format!(
                "unsupported output format '{other}' (expected table, json, or csv)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Json => "json",
            Self::Csv => "csv",
        }
    }
}

/// Secure connection profile (`CLI04`). Never stores plaintext passwords or tokens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionProfile {
    pub url: Option<String>,
    pub data_dir: Option<PathBuf>,
    pub user: Option<String>,
    pub database: Option<String>,
    pub language: Option<String>,
    pub vql_version: Option<String>,
    pub tls_ca: Option<PathBuf>,
}

impl ConnectionProfile {
    pub fn from_json(val: &JsonValue) -> Result<Self> {
        let obj = val
            .as_object()
            .ok_or_else(|| VartaError::invalid_query("profile entry must be a JSON object"))?;
        for forbidden in ["password", "token", "secret", "api_key", "pass"] {
            if obj.contains_key(forbidden) {
                return Err(VartaError::invalid_query(format!(
                    "connection profile must not store '{forbidden}' in plaintext"
                )));
            }
        }
        Ok(Self {
            url: obj.get("url").and_then(|v| v.as_str()).map(str::to_string),
            data_dir: obj
                .get("data_dir")
                .and_then(|v| v.as_str())
                .map(PathBuf::from),
            user: obj.get("user").and_then(|v| v.as_str()).map(str::to_string),
            database: obj
                .get("database")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            language: obj
                .get("language")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            vql_version: obj
                .get("vql_version")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            tls_ca: obj
                .get("tls_ca")
                .and_then(|v| v.as_str())
                .map(PathBuf::from),
        })
    }

    pub fn to_json(&self) -> JsonValue {
        let mut obj = Map::new();
        if let Some(ref u) = self.url {
            obj.insert("url".to_string(), JsonValue::String(u.clone()));
        }
        if let Some(ref d) = self.data_dir {
            obj.insert(
                "data_dir".to_string(),
                JsonValue::String(d.display().to_string()),
            );
        }
        if let Some(ref u) = self.user {
            obj.insert("user".to_string(), JsonValue::String(u.clone()));
        }
        if let Some(ref db) = self.database {
            obj.insert("database".to_string(), JsonValue::String(db.clone()));
        }
        if let Some(ref lang) = self.language {
            obj.insert("language".to_string(), JsonValue::String(lang.clone()));
        }
        if let Some(ref ver) = self.vql_version {
            obj.insert("vql_version".to_string(), JsonValue::String(ver.clone()));
        }
        if let Some(ref ca) = self.tls_ca {
            obj.insert(
                "tls_ca".to_string(),
                JsonValue::String(ca.display().to_string()),
            );
        }
        JsonValue::Object(obj)
    }
}

pub fn default_profiles_path() -> PathBuf {
    if let Ok(p) = std::env::var("VARTADB_PROFILES_FILE") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".vartadb").join("profiles.json");
    }
    PathBuf::from(".vartadb_profiles.json")
}

pub fn load_profiles(path: &Path) -> Result<BTreeMap<String, ConnectionProfile>> {
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let raw = fs::read_to_string(path)
        .map_err(|e| VartaError::storage_error(format!("failed reading profiles: {e}")))?;
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let val: JsonValue = serde_json::from_str(&raw)
        .map_err(|e| VartaError::invalid_query(format!("invalid profiles JSON: {e}")))?;
    let obj = val
        .as_object()
        .ok_or_else(|| VartaError::invalid_query("profiles file must contain a JSON object"))?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        out.insert(k.clone(), ConnectionProfile::from_json(v)?);
    }
    Ok(out)
}

pub fn save_profiles(path: &Path, profiles: &BTreeMap<String, ConnectionProfile>) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| VartaError::storage_error(format!("failed creating profile dir: {e}")))?;
    }
    let mut obj = Map::new();
    for (k, v) in profiles {
        obj.insert(k.clone(), v.to_json());
    }
    let json = serde_json::to_string_pretty(&JsonValue::Object(obj))
        .map_err(|e| VartaError::internal(format!("failed to serialize profiles: {e}")))?;
    fs::write(path, json)
        .map_err(|e| VartaError::storage_error(format!("failed writing profiles: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Redacts credentials, tokens, and secrets before persisting query history (`CLI06`).
pub fn redact_history_line(line: &str) -> String {
    let mut out = line.to_string();
    let lower = out.to_ascii_lowercase();
    for marker in [
        "password=",
        "password =",
        "password:",
        "\"password\"",
        "'password'",
        "token=",
        "token =",
        "token:",
        "\"token\"",
        "secret=",
        "secret =",
        "secret:",
        "\"secret\"",
        "bearer ",
    ] {
        if lower.contains(marker) {
            // Redact the line safely rather than leaking a credential substring.
            return format!(
                "[REDACTED_SENSITIVE_COMMAND length={} marker={}]",
                line.len(),
                marker.trim()
            );
        }
    }
    // Also normalize newlines so history stays one entry per line.
    out = out.replace(['\r', '\n'], " ");
    out
}

pub fn append_history(path: &Path, line: &str) -> Result<()> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| VartaError::storage_error(format!("failed creating history dir: {e}")))?;
    }
    let redacted = redact_history_line(trimmed);
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| VartaError::storage_error(format!("failed opening history file: {e}")))?;
    writeln!(file, "{redacted}")
        .map_err(|e| VartaError::storage_error(format!("failed writing history: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Checks whether a buffered REPL query is parser-complete (`CLI03`).
pub fn is_statement_complete(buf: &str, is_sql: bool) -> bool {
    let trimmed = buf.trim();
    if trimmed.is_empty() {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut paren_depth: i32 = 0;
    let mut brace_depth: i32 = 0;
    let mut bracket_depth: i32 = 0;
    let mut ended_with_semicolon = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'\'' {
                if is_sql && bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        // Line comment (`--` or `//`)
        if (b == b'-' && bytes.get(i + 1) == Some(&b'-'))
            || (b == b'/' && bytes.get(i + 1) == Some(&b'/'))
        {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment (`/* ... */`)
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        match b {
            b'\'' => {
                in_single = true;
                ended_with_semicolon = false;
            }
            b'"' => {
                in_double = true;
                ended_with_semicolon = false;
            }
            b'`' => {
                in_backtick = true;
                ended_with_semicolon = false;
            }
            b'(' => {
                paren_depth += 1;
                ended_with_semicolon = false;
            }
            b')' => {
                paren_depth -= 1;
                ended_with_semicolon = false;
            }
            b'{' => {
                brace_depth += 1;
                ended_with_semicolon = false;
            }
            b'}' => {
                brace_depth -= 1;
                ended_with_semicolon = false;
            }
            b'[' => {
                bracket_depth += 1;
                ended_with_semicolon = false;
            }
            b']' => {
                bracket_depth -= 1;
                ended_with_semicolon = false;
            }
            b';' => {
                ended_with_semicolon = true;
            }
            c if !c.is_ascii_whitespace() => {
                ended_with_semicolon = false;
            }
            _ => {}
        }
        i += 1;
    }

    if in_single
        || in_double
        || in_backtick
        || paren_depth > 0
        || brace_depth > 0
        || bracket_depth > 0
    {
        return false;
    }

    if is_sql {
        ended_with_semicolon
    } else {
        let last = trimmed.chars().last().unwrap_or(' ');
        !matches!(last, '.' | '(' | '{' | '[' | ',')
    }
}

/// Splits a script file or stdin into individual SQL/VartaQL statements.
pub fn split_statements(script: &str, is_sql: bool) -> Vec<String> {
    if !is_sql {
        let mut out = Vec::new();
        let mut buf = String::new();
        for line in script.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("--") || trimmed.starts_with("//") {
                if !buf.trim().is_empty() && is_statement_complete(&buf, false) {
                    out.push(buf.trim().to_string());
                    buf.clear();
                }
                continue;
            }
            if !buf.is_empty() {
                buf.push('\n');
            }
            buf.push_str(line);
            if is_statement_complete(&buf, false) && buf.trim_end().ends_with(';') {
                let s = buf.trim().trim_end_matches(';').trim().to_string();
                if !s.is_empty() {
                    out.push(s);
                }
                buf.clear();
            }
        }
        if !buf.trim().is_empty() {
            out.push(buf.trim().trim_end_matches(';').trim().to_string());
        }
        return out;
    }

    let mut out = Vec::new();
    let mut cur = String::new();
    let bytes = script.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            cur.push(b as char);
            if b == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    cur.push('\'');
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            cur.push(b as char);
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'\'' {
            in_single = true;
            cur.push('\'');
        } else if b == b'"' {
            in_double = true;
            cur.push('"');
        } else if b == b';' {
            let trimmed = cur.trim();
            if !trimmed.is_empty() {
                out.push(format!("{trimmed};"));
            }
            cur.clear();
        } else {
            cur.push(b as char);
        }
        i += 1;
    }
    let trimmed = cur.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_string());
    }
    out
}

/// Formats JSON rows as aligned ASCII table, JSON array, or RFC-4180 CSV (`CLI05`).
pub fn format_rows_output(rows: &[BTreeMap<String, JsonValue>], fmt: OutputFormat) -> String {
    match fmt {
        OutputFormat::Json => {
            serde_json::to_string_pretty(rows).unwrap_or_else(|_| "[]".to_string())
        }
        OutputFormat::Csv => format_csv(rows),
        OutputFormat::Table => format_table(rows),
    }
}

fn collect_columns(rows: &[BTreeMap<String, JsonValue>]) -> Vec<String> {
    let mut cols_set = BTreeSet::new();
    for r in rows {
        for k in r.keys() {
            cols_set.insert(k.clone());
        }
    }
    let mut cols: Vec<String> = cols_set.into_iter().collect();
    if let Some(pos) = cols.iter().position(|c| c == "_id") {
        if pos != 0 {
            cols.remove(pos);
            cols.insert(0, "_id".to_string());
        }
    }
    cols
}

fn cell_text(v: Option<&JsonValue>) -> String {
    match v {
        None => String::new(),
        Some(JsonValue::Null) => "NULL".to_string(),
        Some(JsonValue::String(s)) => s.clone(),
        Some(JsonValue::Bool(b)) => b.to_string(),
        Some(JsonValue::Number(n)) => n.to_string(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn format_csv(rows: &[BTreeMap<String, JsonValue>]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let cols = collect_columns(rows);
    let mut out = String::new();
    for (i, c) in cols.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&csv_escape(c));
    }
    out.push('\n');
    for r in rows {
        for (i, c) in cols.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&csv_escape(&cell_text(r.get(c))));
        }
        out.push('\n');
    }
    out
}

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn format_table(rows: &[BTreeMap<String, JsonValue>]) -> String {
    if rows.is_empty() {
        return "(0 rows)".to_string();
    }
    let cols = collect_columns(rows);
    let mut widths: Vec<usize> = cols.iter().map(String::len).collect();
    let mut matrix: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    for r in rows {
        let mut line = Vec::with_capacity(cols.len());
        for (idx, c) in cols.iter().enumerate() {
            let txt = cell_text(r.get(c));
            widths[idx] = widths[idx].max(txt.len());
            line.push(txt);
        }
        matrix.push(line);
    }

    let mut out = String::new();
    let sep = build_sep(&widths);
    out.push_str(&sep);
    out.push('|');
    for (idx, c) in cols.iter().enumerate() {
        out.push(' ');
        out.push_str(c);
        for _ in c.len()..widths[idx] {
            out.push(' ');
        }
        out.push_str(" |");
    }
    out.push('\n');
    out.push_str(&sep);
    for row in matrix {
        out.push('|');
        for (idx, cell) in row.iter().enumerate() {
            out.push(' ');
            out.push_str(cell);
            for _ in cell.len()..widths[idx] {
                out.push(' ');
            }
            out.push_str(" |");
        }
        out.push('\n');
    }
    out.push_str(&sep);
    out
}

fn build_sep(widths: &[usize]) -> String {
    let mut s = String::from("+");
    for w in widths {
        for _ in 0..(w + 2) {
            s.push('-');
        }
        s.push('+');
    }
    s.push('\n');
    s
}

/// Basic ANSI syntax highlighting for interactive REPL (`CLI09`).
pub fn highlight_query_ansi(input: &str, is_sql: bool) -> String {
    const SQL_KWS: &[&str] = &[
        "SELECT",
        "FROM",
        "WHERE",
        "GROUP",
        "BY",
        "HAVING",
        "ORDER",
        "LIMIT",
        "OFFSET",
        "JOIN",
        "INNER",
        "LEFT",
        "RIGHT",
        "FULL",
        "OUTER",
        "CROSS",
        "ON",
        "AS",
        "AND",
        "OR",
        "NOT",
        "IN",
        "IS",
        "NULL",
        "EXISTS",
        "DISTINCT",
        "UNION",
        "INTERSECT",
        "EXCEPT",
        "ALL",
        "WITH",
        "CREATE",
        "TABLE",
        "INDEX",
        "INSERT",
        "INTO",
        "VALUES",
        "UPDATE",
        "SET",
        "DELETE",
        "CASE",
        "WHEN",
        "THEN",
        "ELSE",
        "END",
        "CAST",
        "COALESCE",
        "NULLIF",
        "LIKE",
        "ILIKE",
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
        "EXPLAIN",
    ];
    const VQL_KWS: &[&str] = &[
        "where", "select", "sort", "take", "skip", "join", "group", "agg", "union", "insert",
        "update", "delete", "get", "ensure", "begin", "commit", "rollback", "explain", "and", "or",
        "not", "true", "false", "null", "missing",
    ];
    let mut out = String::with_capacity(input.len() + 32);
    for token in
        input.split_inclusive(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '\\')
    {
        let (word, sep) = match token
            .rfind(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '\\')
        {
            Some(pos)
                if pos + token[pos..].chars().next().map_or(0, char::len_utf8) == token.len() =>
            {
                (&token[..pos], &token[pos..])
            }
            _ => (token, ""),
        };
        if word.starts_with('\\') {
            out.push_str("\x1b[36m");
            out.push_str(word);
            out.push_str("\x1b[0m");
        } else if (is_sql && SQL_KWS.iter().any(|k| k.eq_ignore_ascii_case(word)))
            || (!is_sql && VQL_KWS.contains(&word))
        {
            out.push_str("\x1b[1;34m");
            out.push_str(word);
            out.push_str("\x1b[0m");
        } else {
            out.push_str(word);
        }
        out.push_str(sep);
    }
    out
}

/// Basic autocomplete suggestions for meta-commands, keywords, tables, and schema columns (`CLI09`, `OD-25`).
pub fn complete_token(
    prefix: &str,
    is_sql: bool,
    tables: &[String],
    columns: &[String],
) -> Vec<String> {
    const META: &[&str] = &[
        "\\help",
        "\\language",
        "\\version",
        "\\databases",
        "\\use",
        "\\tables",
        "\\describe",
        "\\indexes",
        "\\timing",
        "\\format",
        "\\features",
        "\\reset",
        "\\quit",
    ];
    const SQL_KWS: &[&str] = &[
        "SELECT",
        "FROM",
        "WHERE",
        "GROUP BY",
        "HAVING",
        "ORDER BY",
        "LIMIT",
        "OFFSET",
        "JOIN",
        "LEFT JOIN",
        "RIGHT JOIN",
        "FULL OUTER JOIN",
        "CROSS JOIN",
        "UNION",
        "INTERSECT",
        "EXCEPT",
        "WITH",
        "CREATE TABLE",
        "INSERT INTO",
        "UPDATE",
        "DELETE FROM",
        "EXPLAIN",
    ];
    const VQL_KWS: &[&str] = &[
        "where(", "select(", "sort(", "take(", "join(", "group(", "agg(", "union(", "insert(",
        "update(", "delete(", "get(", "ensure(", "explain(",
    ];

    let mut matches = Vec::new();
    if prefix.starts_with('\\') {
        for cmd in META {
            if cmd.starts_with(prefix) {
                matches.push((*cmd).to_string());
            }
        }
        return matches;
    }
    let upper = prefix.to_ascii_uppercase();
    if is_sql {
        for kw in SQL_KWS {
            if kw.starts_with(&upper) {
                matches.push((*kw).to_string());
            }
        }
    } else {
        for kw in VQL_KWS {
            if kw.starts_with(prefix) {
                matches.push((*kw).to_string());
            }
        }
    }
    for t in tables {
        if t.starts_with(prefix) {
            matches.push(t.clone());
        }
    }
    for c in columns {
        if c.starts_with(prefix) && !matches.contains(c) {
            matches.push(c.clone());
        }
    }
    matches
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_are_deterministic() {
        assert_eq!(exit_code_for_error(&VartaError::invalid_query("bad")), 5);
        assert_eq!(
            exit_code_for_error(&VartaError::new(ErrorCode::Unauthenticated, "no auth")),
            4
        );
        assert_eq!(
            exit_code_for_error(&VartaError::unsupported_feature("nope")),
            7
        );
        assert_eq!(exit_code_for_error(&VartaError::cancelled("stop")), 6);
        assert_eq!(exit_code_for_error(&VartaError::storage_error("io")), 3);
    }

    #[test]
    fn history_redacts_secrets_and_profiles_reject_plaintext_credentials() {
        let h1 = redact_history_line("SELECT * FROM users WHERE password='secret'");
        assert!(!h1.contains("secret"));
        assert!(h1.contains("REDACTED_SENSITIVE_COMMAND"));

        let h2 = redact_history_line("Authorization: Bearer my-jwt-token");
        assert!(!h2.contains("my-jwt-token"));

        let bad_prof = serde_json::json!({
            "url": "http://127.0.0.1:7443",
            "user": "admin",
            "password": "plaintext-password"
        });
        assert!(ConnectionProfile::from_json(&bad_prof).is_err());
    }

    #[test]
    fn multiline_completeness_and_statement_splitting() {
        assert!(!is_statement_complete("SELECT *\nFROM users", true));
        assert!(is_statement_complete("SELECT *\nFROM users;", true));
        assert!(!is_statement_complete("SELECT ';' FROM users", true));
        assert!(is_statement_complete("SELECT ';' FROM users;", true));
        assert!(!is_statement_complete("users\n  .where(", false));
        assert!(is_statement_complete("users\n  .where(age >= 18)", false));

        let stmts = split_statements(
            "CREATE TABLE t (_id TEXT PRIMARY KEY);\nSELECT 'a;b' FROM t;\n",
            true,
        );
        assert_eq!(stmts.len(), 2);
        assert_eq!(stmts[0], "CREATE TABLE t (_id TEXT PRIMARY KEY);");
        assert_eq!(stmts[1], "SELECT 'a;b' FROM t;");
    }

    #[test]
    fn csv_table_json_formatting_and_completions() {
        let mut r1 = BTreeMap::new();
        r1.insert("_id".to_string(), JsonValue::String("u1".to_string()));
        r1.insert("name".to_string(), JsonValue::String("Ayu, B".to_string()));
        let rows = vec![r1];
        let csv = format_rows_output(&rows, OutputFormat::Csv);
        assert!(csv.contains("_id,name\n"));
        assert!(csv.contains("u1,\"Ayu, B\"\n"));

        let tbl = format_rows_output(&rows, OutputFormat::Table);
        assert!(tbl.contains("| _id | name"));

        let ansi = highlight_query_ansi("SELECT * FROM users;", true);
        assert!(ansi.contains("\x1b[1;34mSELECT\x1b[0m"));
        assert_eq!(
            complete_token("\\lang", true, &["users".to_string()], &[]),
            vec!["\\language".to_string()]
        );
        assert!(complete_token(
            "us",
            true,
            &["users".to_string()],
            &["users.email".to_string()]
        )
        .contains(&"users".to_string()));
        assert!(complete_token(
            "users.e",
            true,
            &["users".to_string()],
            &["users.email".to_string()]
        )
        .contains(&"users.email".to_string()));
    }
}
