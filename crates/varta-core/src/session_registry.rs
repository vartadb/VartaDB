//! Unified, bounded, tenant-scoped cross-protocol [`SessionRegistry`] foundation (`ADR-0038`).
//!
//! Composes directly with [`ActiveQueryRegistry`] and [`varta_query::CancelToken`] — never
//! duplicates cooperative cancellation logic and never holds synchronous locks across `.await`
//! or across calls into [`ActiveQueryRegistry`] / external termination hooks.
//!
//! Note: `sessions_management` HTTP capability remains `UNSUPPORTED` until HTTP `/v1`, PGWire,
//! `SecurityManager`, and Studio Phase 6 E2E wiring lands.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value as JsonValue};
use varta_query::CancelToken;
use varta_types::{ErrorCode, Result, VartaError};

use crate::query_registry::ActiveQueryRegistry;

/// Default hard cap on total concurrent sessions tracked per [`SessionRegistry`].
pub const DEFAULT_MAX_TOTAL_SESSIONS: usize = 1_024;
/// Default hard cap on concurrent sessions per authenticated tenant.
pub const DEFAULT_MAX_SESSIONS_PER_TENANT: usize = 256;
/// Default hard cap on concurrent sessions per transport protocol.
pub const DEFAULT_MAX_SESSIONS_PER_PROTOCOL: usize = 768;
/// Default maximum UTF-8 character length of redacted query previews stored in metadata.
pub const DEFAULT_MAX_PREVIEW_CHARS: usize = 256;
/// Absolute upper bound on redacted query preview length.
pub const HARD_MAX_PREVIEW_CHARS: usize = 512;
/// Maximum raw input byte slice scanned by [`redact_query_preview`].
pub const MAX_RAW_QUERY_SCAN_BYTES: usize = 64 * 1024;

const MAX_LABEL_CHARS: usize = 128;
const MAX_APP_NAME_CHARS: usize = 64;
const MAX_PEER_ADDR_CHARS: usize = 64;
const MAX_AUTH_METHOD_CHARS: usize = 32;
const MAX_NONCE_ALLOC_ATTEMPTS: usize = 64;
const SESSION_ID_PREFIX: &str = "sess_";
const SESSION_ID_WIRE_LEN: usize = 5 + 16 + 1 + 16 + 1 + 16; // 55 ASCII bytes: sess_<16>_<16>_<16>

#[inline]
fn constant_time_eq_u64(a: u64, b: u64) -> bool {
    let ab = a.to_be_bytes();
    let bb = b.to_be_bytes();
    let mut diff = 0u8;
    for i in 0..8 {
        diff |= ab[i] ^ bb[i];
    }
    std::hint::black_box(diff) == 0
}

fn capacity_limit_error(message: impl Into<String>) -> VartaError {
    VartaError {
        code: ErrorCode::ResourceLimit,
        message: message.into(),
        pg_sqlstate: Some("53300"),
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn format_session_id_wire(slot: u64, generation: u64, nonce: u64) -> String {
    format!("{SESSION_ID_PREFIX}{slot:016x}_{generation:016x}_{nonce:016x}")
}

fn parse_lower_hex_u64(segment: &str) -> Result<u64> {
    if segment.len() != 16
        || !segment
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(VartaError::invalid_query("malformed session_id"));
    }
    u64::from_str_radix(segment, 16).map_err(|_| VartaError::invalid_query("malformed session_id"))
}

fn validate_required_label(name: &str, raw: &str, max_chars: usize) -> Result<String> {
    if raw.is_empty() {
        return Err(VartaError::invalid_query(format!(
            "{name} must not be empty"
        )));
    }
    if raw.chars().any(|c| c.is_control()) {
        return Err(VartaError::invalid_query(format!(
            "{name} must not contain control characters"
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(VartaError::invalid_query(format!(
            "{name} must not be empty"
        )));
    }
    if trimmed.chars().count() > max_chars {
        return Err(VartaError::invalid_query(format!(
            "{name} exceeds maximum length of {max_chars} characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn sanitize_optional_label(raw: Option<String>, max_chars: usize) -> Option<String> {
    let text = raw?;
    let cleaned: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn push_placeholder(out: &mut String, placeholder_idx: &mut usize) {
    if !out.is_empty() && !out.ends_with(' ') {
        // Keep spacing clean around operators only when immediately preceded by alphanumeric/`_`.
        if out
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            out.push(' ');
        }
    }
    out.push('$');
    out.push_str(&placeholder_idx.to_string());
    *placeholder_idx += 1;
}

fn push_space(out: &mut String) {
    if !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
}

fn match_dollar_tag(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    let mut idx = start + 1;
    if idx >= bytes.len() {
        return None;
    }
    if bytes[idx] == b'$' {
        return Some(idx + 1);
    }
    if !(bytes[idx].is_ascii_alphabetic() || bytes[idx] == b'_') {
        return None;
    }
    idx += 1;
    while idx < bytes.len() {
        let b = bytes[idx];
        if b == b'$' {
            return Some(idx + 1);
        }
        if !(b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        idx += 1;
    }
    None
}

/// Redacts SQL/VartaQL literals and comments before storing a query preview in [`SessionMetadata`].
///
/// Fail-closed properties:
/// - Bounds input scanning at [`MAX_RAW_QUERY_SCAN_BYTES`] on a UTF-8 char boundary.
/// - Strips `--`, `//`, and nested `/* ... */` comments entirely (even when unclosed).
/// - Replaces `'...'`, `E'...'`/`e'...'`, `X'...'`, `B'...'`, `N'...'`, `"..."`, `$$...$$`,
///   `$tag$...$tag$`, `0x`/`0b`/`0o` prefixes, and numeric literals with `$N` (even when unclosed).
/// - Strips ASCII/Unicode control characters and truncates output to `max_chars` (capped at
///   [`HARD_MAX_PREVIEW_CHARS`]).
///
/// Follow-up wiring (Slice 3) should consolidate this helper with
/// `varta-server/src/query_stats.rs::normalize_and_redact_query` into `varta-core::query_redact`.
#[must_use]
pub fn redact_query_preview(raw: &str, max_chars: usize) -> String {
    let cap = max_chars.min(HARD_MAX_PREVIEW_CHARS);
    if cap == 0 || raw.is_empty() {
        return String::new();
    }
    let bounded = truncate_utf8_bytes(raw, MAX_RAW_QUERY_SCAN_BYTES);
    let bytes = bounded.as_bytes();
    let mut out = String::with_capacity(bounded.len().min(cap));
    let mut i = 0usize;
    let mut placeholder_idx = 1usize;

    while i < bytes.len() && out.chars().count() < cap {
        let b = bytes[i];

        // SQL `--` or VartaQL `//` line comments: discard until newline (or EOF).
        if (b == b'-' && bytes.get(i + 1) == Some(&b'-'))
            || (b == b'/' && bytes.get(i + 1) == Some(&b'/'))
        {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            push_space(&mut out);
            continue;
        }

        // Nested `/* ... */` block comments: discard entirely (fail-closed if unclosed).
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            push_space(&mut out);
            continue;
        }

        // Typed/escaped single-quoted literals: E'...', X'...', B'...', N'...'.
        let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if !prev_is_ident
            && matches!(b, b'E' | b'e' | b'X' | b'x' | b'B' | b'b' | b'N' | b'n')
            && bytes.get(i + 1) == Some(&b'\'')
        {
            let allow_backslash = matches!(b, b'E' | b'e');
            i += 2;
            while i < bytes.len() {
                if allow_backslash && bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            push_placeholder(&mut out, &mut placeholder_idx);
            continue;
        }

        // Standard single-quoted string literal (handles '' escapes; fail-closed if unclosed).
        if b == b'\'' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            push_placeholder(&mut out, &mut placeholder_idx);
            continue;
        }

        // Double-quoted literal/identifier: conservatively redacted so VartaQL `"secret"` never leaks.
        if b == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            push_placeholder(&mut out, &mut placeholder_idx);
            continue;
        }

        // Dollar-quoted literal `$$...$$` or `$tag$...$tag$` (fail-closed if unclosed).
        if b == b'$' {
            if let Some(tag_end) = match_dollar_tag(bytes, i) {
                let tag = &bytes[i..tag_end];
                i = tag_end;
                let mut closed = false;
                while i + tag.len() <= bytes.len() {
                    if &bytes[i..i + tag.len()] == tag {
                        i += tag.len();
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    i = bytes.len();
                }
                push_placeholder(&mut out, &mut placeholder_idx);
                continue;
            }
        }

        // Numeric literals (including 0x / 0b / 0o, decimals, and scientific notation).
        if b.is_ascii_digit() && !prev_is_ident {
            if b == b'0'
                && matches!(
                    bytes.get(i + 1),
                    Some(b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
                )
            {
                i += 2;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            } else {
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                    i += 1;
                }
                if bytes.get(i) == Some(&b'.') {
                    i += 1;
                    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                        i += 1;
                    }
                }
                if matches!(bytes.get(i), Some(b'e' | b'E')) {
                    let mut exp = i + 1;
                    if matches!(bytes.get(exp), Some(b'+' | b'-')) {
                        exp += 1;
                    }
                    if bytes.get(exp).is_some_and(|c| c.is_ascii_digit()) {
                        i = exp + 1;
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
            }
            push_placeholder(&mut out, &mut placeholder_idx);
            continue;
        }

        // Advance one UTF-8 scalar value.
        let ch = bounded[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
        if ch.is_whitespace() || ch.is_control() {
            push_space(&mut out);
        } else {
            out.push(ch);
        }
    }

    truncate_chars(out.trim(), cap)
}

/// Transport protocol owning a registered session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SessionProtocol {
    Http,
    PgWire,
    MysqlWire,
    Bridge,
}

impl SessionProtocol {
    /// Returns the stable wire/display label for this protocol.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::PgWire => "pgwire",
            Self::MysqlWire => "mysqlwire",
            Self::Bridge => "bridge",
        }
    }
}

/// Monotonic lifecycle state exposed via [`SessionMetadata`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionState {
    Authenticating,
    Idle,
    ActiveQuery,
    InTransaction,
    TerminateRequested,
    Draining,
    Closed,
}

impl SessionState {
    /// Returns the stable wire/display label for this lifecycle state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Authenticating => "authenticating",
            Self::Idle => "idle",
            Self::ActiveQuery => "active_query",
            Self::InTransaction => "in_transaction",
            Self::TerminateRequested => "terminate_requested",
            Self::Draining => "draining",
            Self::Closed => "closed",
        }
    }

    const fn is_terminating_or_closed(self) -> bool {
        matches!(
            self,
            Self::TerminateRequested | Self::Draining | Self::Closed
        )
    }

    const fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Closed => false,
            Self::Draining => matches!(next, Self::Draining | Self::Closed),
            Self::TerminateRequested => matches!(
                next,
                Self::TerminateRequested | Self::Draining | Self::Closed
            ),
            Self::Authenticating | Self::Idle | Self::ActiveQuery | Self::InTransaction => true,
        }
    }
}

/// Reason recorded on session termination and passed to cooperative cancellation hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminationReason {
    AdminRequested,
    SelfRequested,
    IdleExpired,
    MaxLifetimeExceeded,
    UserDisabled,
    PasswordRotated,
    TokenRevoked,
    ServerShutdown,
    ClientDisconnect,
}

impl TerminationReason {
    /// Returns the stable wire/audit label for this termination reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AdminRequested => "admin_requested",
            Self::SelfRequested => "self_requested",
            Self::IdleExpired => "idle_expired",
            Self::MaxLifetimeExceeded => "max_lifetime_exceeded",
            Self::UserDisabled => "user_disabled",
            Self::PasswordRotated => "password_rotated",
            Self::TokenRevoked => "token_revoked",
            Self::ServerShutdown => "server_shutdown",
            Self::ClientDisconnect => "client_disconnect",
        }
    }
}

/// Unpredictable, monotonically generation-fenced opaque session identifier.
///
/// Format: `sess_<slot:016x>_<generation:016x>_<nonce:016x>` (55 ASCII bytes),
/// where `nonce` is a non-zero 64-bit random value drawn from
/// [`varta_security::try_fill_os_random`].
#[derive(Clone, Eq)]
pub struct SessionId {
    slot: u64,
    generation: u64,
    nonce: u64,
    wire: String,
}

impl SessionId {
    fn new(slot: u64, generation: u64, nonce: u64) -> Self {
        Self {
            slot,
            generation,
            nonce,
            wire: format_session_id_wire(slot, generation, nonce),
        }
    }

    /// Returns the opaque wire string representation of this session identifier.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.wire
    }

    /// Returns the monotonic slot identifier.
    #[must_use]
    pub const fn slot(&self) -> u64 {
        self.slot
    }

    /// Returns the monotonic fencing generation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Strictly parses an external opaque `session_id` parameter.
    ///
    /// Rejects malformed syntax, control characters, uppercase hex, path separators,
    /// wrong length, or zero `slot` / `generation` / `nonce`.
    pub fn parse_opaque(raw: &str) -> Result<Self> {
        if raw.len() != SESSION_ID_WIRE_LEN || !raw.is_ascii() {
            return Err(VartaError::invalid_query("malformed session_id"));
        }
        let Some(rest) = raw.strip_prefix(SESSION_ID_PREFIX) else {
            return Err(VartaError::invalid_query("malformed session_id"));
        };
        let mut parts = rest.split('_');
        let (Some(slot_s), Some(gen_s), Some(nonce_s), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(VartaError::invalid_query("malformed session_id"));
        };
        let slot = parse_lower_hex_u64(slot_s)?;
        let generation = parse_lower_hex_u64(gen_s)?;
        let nonce = parse_lower_hex_u64(nonce_s)?;
        if slot == 0 || generation == 0 || nonce == 0 {
            return Err(VartaError::invalid_query("malformed session_id"));
        }
        Ok(Self::new(slot, generation, nonce))
    }
}

impl PartialEq for SessionId {
    fn eq(&self, other: &Self) -> bool {
        let same_slot = self.slot == other.slot;
        let same_gen = self.generation == other.generation;
        let same_nonce = constant_time_eq_u64(self.nonce, other.nonce);
        same_slot & same_gen & same_nonce
    }
}

impl Hash for SessionId {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.slot.hash(state);
        self.generation.hash(state);
        self.nonce.hash(state);
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.wire)
    }
}

impl fmt::Debug for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SessionId({})", self.wire)
    }
}

/// Bounded capacity and redaction configuration for [`SessionRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRegistryConfig {
    pub max_total_sessions: usize,
    pub max_sessions_per_tenant: usize,
    pub max_sessions_per_protocol: usize,
    pub max_preview_chars: usize,
}

impl Default for SessionRegistryConfig {
    fn default() -> Self {
        Self {
            max_total_sessions: DEFAULT_MAX_TOTAL_SESSIONS,
            max_sessions_per_tenant: DEFAULT_MAX_SESSIONS_PER_TENANT,
            max_sessions_per_protocol: DEFAULT_MAX_SESSIONS_PER_PROTOCOL,
            max_preview_chars: DEFAULT_MAX_PREVIEW_CHARS,
        }
    }
}

impl SessionRegistryConfig {
    fn normalized(self) -> Self {
        Self {
            max_total_sessions: self.max_total_sessions.max(1),
            max_sessions_per_tenant: self.max_sessions_per_tenant.max(1),
            max_sessions_per_protocol: self.max_sessions_per_protocol.max(1),
            max_preview_chars: self.max_preview_chars.min(HARD_MAX_PREVIEW_CHARS),
        }
    }
}

/// Authenticated caller context used for RBAC and tenant-scoped session operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCallerContext {
    pub tenant_id: String,
    pub username: String,
    pub is_admin: bool,
    pub database: Option<String>,
}

impl SessionCallerContext {
    /// Constructs a new caller context bound to an authenticated tenant and username.
    pub fn new(tenant_id: impl Into<String>, username: impl Into<String>, is_admin: bool) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            username: username.into(),
            is_admin,
            database: None,
        }
    }

    /// Restricts listing queries to a single database within `tenant_id`.
    #[must_use]
    pub fn with_database(mut self, database: impl Into<String>) -> Self {
        self.database = Some(database.into());
        self
    }
}

/// Non-blocking cooperative termination callback invoked **outside** the registry mutex.
///
/// Implementations MUST NOT block, acquire engine/`SessionRegistry`/`ActiveQueryRegistry` locks,
/// or `.await`.
pub trait SessionTerminationHook: Send + Sync + 'static {
    fn on_terminate(&self, reason: TerminationReason);
}

impl<F> SessionTerminationHook for F
where
    F: Fn(TerminationReason) + Send + Sync + 'static,
{
    fn on_terminate(&self, reason: TerminationReason) {
        self(reason);
    }
}

/// Registration descriptor supplied when opening a protocol session.
///
/// Structurally excludes passwords, bearer tokens, cancel secrets, cookies, TLS keys, and raw
/// bound parameters.
pub struct SessionRegistration {
    pub protocol: SessionProtocol,
    pub tenant_id: String,
    pub database: String,
    pub username: String,
    pub auth_method: String,
    pub initial_state: SessionState,
    pub peer_addr_redacted: Option<String>,
    pub application_name: Option<String>,
    pub tls_active: bool,
    pub cancel_token: Option<CancelToken>,
    pub terminate_hook: Option<Arc<dyn SessionTerminationHook>>,
}

impl fmt::Debug for SessionRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRegistration")
            .field("protocol", &self.protocol)
            .field("tenant_id", &self.tenant_id)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("auth_method", &self.auth_method)
            .field("initial_state", &self.initial_state)
            .field("peer_addr_redacted", &self.peer_addr_redacted)
            .field("application_name", &self.application_name)
            .field("tls_active", &self.tls_active)
            .field("has_cancel_token", &self.cancel_token.is_some())
            .field("has_terminate_hook", &self.terminate_hook.is_some())
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}

impl SessionRegistration {
    /// Creates a minimal registration descriptor starting in [`SessionState::Idle`].
    pub fn new(
        protocol: SessionProtocol,
        tenant_id: impl Into<String>,
        database: impl Into<String>,
        username: impl Into<String>,
    ) -> Self {
        Self {
            protocol,
            tenant_id: tenant_id.into(),
            database: database.into(),
            username: username.into(),
            auth_method: "unknown".to_string(),
            initial_state: SessionState::Idle,
            peer_addr_redacted: None,
            application_name: None,
            tls_active: false,
            cancel_token: None,
            terminate_hook: None,
        }
    }

    #[must_use]
    pub fn with_auth_method(mut self, auth_method: impl Into<String>) -> Self {
        self.auth_method = auth_method.into();
        self
    }

    #[must_use]
    pub fn with_initial_state(mut self, state: SessionState) -> Self {
        self.initial_state = state;
        self
    }

    #[must_use]
    pub fn with_peer_addr_redacted(mut self, peer: impl Into<String>) -> Self {
        self.peer_addr_redacted = Some(peer.into());
        self
    }

    #[must_use]
    pub fn with_application_name(mut self, app_name: impl Into<String>) -> Self {
        self.application_name = Some(app_name.into());
        self
    }

    #[must_use]
    pub fn with_tls_active(mut self, tls_active: bool) -> Self {
        self.tls_active = tls_active;
        self
    }

    #[must_use]
    pub fn with_cancel_token(mut self, cancel_token: CancelToken) -> Self {
        self.cancel_token = Some(cancel_token);
        self
    }

    #[must_use]
    pub fn with_terminate_hook(mut self, hook: Arc<dyn SessionTerminationHook>) -> Self {
        self.terminate_hook = Some(hook);
        self
    }
}

/// Strictly allowlisted, secret-redacted metadata snapshot of a registered session.
///
/// Structurally excludes passwords, bearer tokens, cancel secrets, cookies, CSRF tokens,
/// TLS keys/certs, and raw SQL/VartaQL literals or bound parameters.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionMetadata {
    pub session_id: SessionId,
    pub generation: u64,
    pub protocol: SessionProtocol,
    pub tenant_id: String,
    pub database: String,
    pub username: String,
    pub auth_method: String,
    pub state: SessionState,
    pub started_at_unix_ms: u64,
    pub last_activity_unix_ms: u64,
    pub elapsed_ms: u64,
    pub idle_ms: u64,
    pub active_query_id: Option<String>,
    pub query_preview_redacted: Option<String>,
    pub application_name: Option<String>,
    pub peer_addr_redacted: Option<String>,
    pub tls_active: bool,
    pub in_transaction: bool,
    pub terminate_reason: Option<TerminationReason>,
}

impl SessionMetadata {
    /// Serializes this metadata snapshot into a strictly allowlisted redacted JSON object.
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        json!({
            "session_id": self.session_id.as_str(),
            "generation": self.generation,
            "protocol": self.protocol.as_str(),
            "tenant_id": self.tenant_id,
            "database": self.database,
            "username": self.username,
            "auth_method": self.auth_method,
            "state": self.state.as_str(),
            "started_at_unix_ms": self.started_at_unix_ms,
            "last_activity_unix_ms": self.last_activity_unix_ms,
            "elapsed_ms": self.elapsed_ms,
            "idle_ms": self.idle_ms,
            "active_query_id": self.active_query_id,
            "query_preview_redacted": self.query_preview_redacted,
            "application_name": self.application_name,
            "peer_addr_redacted": self.peer_addr_redacted,
            "tls_active": self.tls_active,
            "in_transaction": self.in_transaction,
            "terminate_reason": self.terminate_reason.map(TerminationReason::as_str),
        })
    }
}

impl fmt::Debug for SessionMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionMetadata")
            .field("session_id", &self.session_id)
            .field("generation", &self.generation)
            .field("protocol", &self.protocol)
            .field("tenant_id", &self.tenant_id)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("auth_method", &self.auth_method)
            .field("state", &self.state)
            .field("started_at_unix_ms", &self.started_at_unix_ms)
            .field("last_activity_unix_ms", &self.last_activity_unix_ms)
            .field("elapsed_ms", &self.elapsed_ms)
            .field("idle_ms", &self.idle_ms)
            .field("active_query_id", &self.active_query_id)
            .field("query_preview_redacted", &self.query_preview_redacted)
            .field("application_name", &self.application_name)
            .field("peer_addr_redacted", &self.peer_addr_redacted)
            .field("tls_active", &self.tls_active)
            .field("in_transaction", &self.in_transaction)
            .field("terminate_reason", &self.terminate_reason)
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}

/// Outcome of an authorized [`SessionRegistry::terminate_session`] request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminateSessionOutcome {
    /// Session transitioned to [`SessionState::TerminateRequested`] and cancel hooks fired.
    TerminateRequested {
        session_id: SessionId,
        generation: u64,
        cancelled_query_id: Option<String>,
    },
    /// Session was already in a terminating or closed state (idempotent repeat).
    AlreadyTerminating {
        session_id: SessionId,
        generation: u64,
    },
}

struct SessionEntry {
    id: SessionId,
    generation: u64,
    protocol: SessionProtocol,
    tenant_id: String,
    database: String,
    username: String,
    auth_method: String,
    state: SessionState,
    started_at: Instant,
    started_at_unix_ms: u64,
    last_activity: Instant,
    last_activity_unix_ms: u64,
    active_query_id: Option<String>,
    query_preview_redacted: Option<String>,
    application_name: Option<String>,
    peer_addr_redacted: Option<String>,
    tls_active: bool,
    in_transaction: bool,
    terminate_reason: Option<TerminationReason>,
    cancel_token: Option<CancelToken>,
    terminate_hook: Option<Arc<dyn SessionTerminationHook>>,
}

impl SessionEntry {
    fn snapshot(&self) -> SessionMetadata {
        SessionMetadata {
            session_id: self.id.clone(),
            generation: self.generation,
            protocol: self.protocol,
            tenant_id: self.tenant_id.clone(),
            database: self.database.clone(),
            username: self.username.clone(),
            auth_method: self.auth_method.clone(),
            state: self.state,
            started_at_unix_ms: self.started_at_unix_ms,
            last_activity_unix_ms: self.last_activity_unix_ms,
            elapsed_ms: self.started_at.elapsed().as_millis() as u64,
            idle_ms: self.last_activity.elapsed().as_millis() as u64,
            active_query_id: self.active_query_id.clone(),
            query_preview_redacted: self.query_preview_redacted.clone(),
            application_name: self.application_name.clone(),
            peer_addr_redacted: self.peer_addr_redacted.clone(),
            tls_active: self.tls_active,
            in_transaction: self.in_transaction,
            terminate_reason: self.terminate_reason,
        }
    }
}

struct RegistryState {
    next_slot: u64,
    next_generation: u64,
    draining: bool,
    entries: BTreeMap<u64, SessionEntry>,
    tenant_counts: HashMap<String, usize>,
    protocol_counts: HashMap<SessionProtocol, usize>,
}

impl RegistryState {
    fn new() -> Self {
        Self {
            next_slot: 1,
            next_generation: 1,
            draining: false,
            entries: BTreeMap::new(),
            tenant_counts: HashMap::new(),
            protocol_counts: HashMap::new(),
        }
    }

    fn decrement_counters(&mut self, tenant_id: &str, protocol: SessionProtocol) {
        if let Some(count) = self.tenant_counts.get_mut(tenant_id) {
            if *count <= 1 {
                self.tenant_counts.remove(tenant_id);
            } else {
                *count -= 1;
            }
        }
        if let Some(count) = self.protocol_counts.get_mut(&protocol) {
            if *count <= 1 {
                self.protocol_counts.remove(&protocol);
            } else {
                *count -= 1;
            }
        }
    }

    fn remove_fenced(&mut self, session_id: &SessionId, generation: u64) -> Option<SessionEntry> {
        let (exists, entry_nonce, entry_gen) = match self.entries.get(&session_id.slot) {
            Some(entry) => (true, entry.id.nonce, entry.generation),
            None => (false, 0u64, 0u64),
        };
        let nonce_ok = constant_time_eq_u64(entry_nonce, session_id.nonce);
        let gen_ok = entry_gen == generation;
        if !(exists & nonce_ok & gen_ok) {
            return None;
        }
        let removed = self.entries.remove(&session_id.slot)?;
        self.decrement_counters(&removed.tenant_id, removed.protocol);
        Some(removed)
    }
}

struct CancelDispatch {
    tenant_id: String,
    username: String,
    active_query_id: Option<String>,
    cancel_token: Option<CancelToken>,
    terminate_hook: Option<Arc<dyn SessionTerminationHook>>,
}

/// Bounded, thread-safe, tenant-scoped cross-protocol session registry (`ADR-0038`).
///
/// Uses a single synchronous [`std::sync::Mutex`] that is never held across `.await`,
/// [`ActiveQueryRegistry`] calls, or termination hook callbacks.
#[derive(Clone)]
pub struct SessionRegistry {
    config: SessionRegistryConfig,
    active_queries: Option<Arc<ActiveQueryRegistry>>,
    state: Arc<Mutex<RegistryState>>,
}

impl fmt::Debug for SessionRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (active_sessions, draining) = self
            .state
            .lock()
            .map(|g| (g.entries.len(), g.draining))
            .unwrap_or((0, true));
        f.debug_struct("SessionRegistry")
            .field("config", &self.config)
            .field("has_active_queries", &self.active_queries.is_some())
            .field("active_sessions", &active_sessions)
            .field("draining", &draining)
            .finish()
    }
}

impl Default for SessionRegistry {
    fn default() -> Self {
        Self::with_config(SessionRegistryConfig::default())
    }
}

impl SessionRegistry {
    /// Creates a registry capped at `max_total_sessions` (per-tenant and per-protocol caps
    /// are clamped to at most `max_total_sessions`).
    #[must_use]
    pub fn new(max_total_sessions: usize) -> Self {
        let total = max_total_sessions.max(1);
        Self::with_config(SessionRegistryConfig {
            max_total_sessions: total,
            max_sessions_per_tenant: DEFAULT_MAX_SESSIONS_PER_TENANT.min(total),
            max_sessions_per_protocol: DEFAULT_MAX_SESSIONS_PER_PROTOCOL.min(total),
            max_preview_chars: DEFAULT_MAX_PREVIEW_CHARS,
        })
    }

    /// Creates a registry with explicit bounded capacity and preview redaction settings.
    #[must_use]
    pub fn with_config(config: SessionRegistryConfig) -> Self {
        Self {
            config: config.normalized(),
            active_queries: None,
            state: Arc::new(Mutex::new(RegistryState::new())),
        }
    }

    /// Creates a registry hooked directly to an existing shared [`ActiveQueryRegistry`].
    #[must_use]
    pub fn with_active_query_registry(
        config: SessionRegistryConfig,
        active_queries: Arc<ActiveQueryRegistry>,
    ) -> Self {
        Self {
            config: config.normalized(),
            active_queries: Some(active_queries),
            state: Arc::new(Mutex::new(RegistryState::new())),
        }
    }

    /// Returns `true` if this registry dispatches cancellations into the exact same
    /// [`ActiveQueryRegistry`] allocation as `other`.
    #[must_use]
    pub fn shares_active_query_registry(&self, other: &Arc<ActiveQueryRegistry>) -> bool {
        self.active_queries
            .as_ref()
            .is_some_and(|bound| Arc::ptr_eq(bound, other))
    }

    /// Returns the number of currently registered sessions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.state.lock().map(|g| g.entries.len()).unwrap_or(0)
    }

    /// Returns `true` if no sessions are currently registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` after [`Self::drain_all`] has begun shutdown draining.
    #[must_use]
    pub fn is_draining(&self) -> bool {
        self.state.lock().map(|g| g.draining).unwrap_or(true)
    }

    /// Registers a new session and returns `(session_id, guard)`.
    ///
    /// Fails closed with `ResourceLimit` (`pg_sqlstate = "53300"`) if draining or any capacity
    /// cap is reached, and fails closed with `Internal` if the OS CSPRNG is unavailable.
    pub fn register(&self, registration: SessionRegistration) -> Result<(SessionId, SessionGuard)> {
        self.register_with_rng(registration, varta_security::try_fill_os_random)
    }

    fn register_with_rng<F>(
        &self,
        registration: SessionRegistration,
        mut rng_fill: F,
    ) -> Result<(SessionId, SessionGuard)>
    where
        F: FnMut(&mut [u8]) -> Result<()>,
    {
        let tenant_id =
            validate_required_label("tenant_id", &registration.tenant_id, MAX_LABEL_CHARS)?;
        let database =
            validate_required_label("database", &registration.database, MAX_LABEL_CHARS)?;
        let username =
            validate_required_label("username", &registration.username, MAX_LABEL_CHARS)?;
        let auth_method = validate_required_label(
            "auth_method",
            &registration.auth_method,
            MAX_AUTH_METHOD_CHARS,
        )?;
        if registration.initial_state.is_terminating_or_closed() {
            return Err(VartaError::invalid_query(
                "initial session state cannot be terminating or closed",
            ));
        }
        let application_name =
            sanitize_optional_label(registration.application_name, MAX_APP_NAME_CHARS);
        let peer_addr_redacted =
            sanitize_optional_label(registration.peer_addr_redacted, MAX_PEER_ADDR_CHARS);

        // Pre-check draining & capacities before drawing OS entropy.
        {
            let guard = self
                .state
                .lock()
                .map_err(|_| VartaError::internal("session registry lock poisoned"))?;
            self.check_admission(&guard, &tenant_id, registration.protocol)?;
        }

        // Draw non-zero 64-bit unpredictable nonce outside the mutex (fail closed on RNG error).
        let mut nonce = 0u64;
        for _ in 0..MAX_NONCE_ALLOC_ATTEMPTS {
            let mut buf = [0u8; 8];
            rng_fill(&mut buf)?;
            let candidate = u64::from_be_bytes(buf);
            if candidate != 0 {
                nonce = candidate;
                break;
            }
        }
        if nonce == 0 {
            return Err(VartaError::internal(
                "failed to generate non-zero session identifier nonce",
            ));
        }

        let now = Instant::now();
        let now_ms = unix_now_ms();
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("session registry lock poisoned"))?;
        self.check_admission(&guard, &tenant_id, registration.protocol)?;

        let slot = guard.next_slot;
        let generation = guard.next_generation;
        guard.next_slot = slot
            .checked_add(1)
            .ok_or_else(|| capacity_limit_error("session slot counter exhausted"))?;
        guard.next_generation = generation
            .checked_add(1)
            .ok_or_else(|| capacity_limit_error("session generation counter exhausted"))?;

        let session_id = SessionId::new(slot, generation, nonce);
        let entry = SessionEntry {
            id: session_id.clone(),
            generation,
            protocol: registration.protocol,
            tenant_id: tenant_id.clone(),
            database,
            username,
            auth_method,
            state: registration.initial_state,
            started_at: now,
            started_at_unix_ms: now_ms,
            last_activity: now,
            last_activity_unix_ms: now_ms,
            active_query_id: None,
            query_preview_redacted: None,
            application_name,
            peer_addr_redacted,
            tls_active: registration.tls_active,
            in_transaction: registration.initial_state == SessionState::InTransaction,
            terminate_reason: None,
            cancel_token: registration.cancel_token,
            terminate_hook: registration.terminate_hook,
        };
        guard.entries.insert(slot, entry);
        *guard.tenant_counts.entry(tenant_id).or_insert(0) += 1;
        *guard
            .protocol_counts
            .entry(registration.protocol)
            .or_insert(0) += 1;

        let session_guard = SessionGuard {
            state: Arc::clone(&self.state),
            session_id: session_id.clone(),
            generation,
            max_preview_chars: self.config.max_preview_chars,
            closed: AtomicBool::new(false),
        };
        Ok((session_id, session_guard))
    }

    fn check_admission(
        &self,
        state: &RegistryState,
        tenant_id: &str,
        protocol: SessionProtocol,
    ) -> Result<()> {
        if state.draining {
            return Err(capacity_limit_error(
                "session registry is draining for shutdown",
            ));
        }
        if state.entries.len() >= self.config.max_total_sessions {
            return Err(capacity_limit_error("session registry capacity reached"));
        }
        let tenant_count = state.tenant_counts.get(tenant_id).copied().unwrap_or(0);
        if tenant_count >= self.config.max_sessions_per_tenant {
            return Err(capacity_limit_error(
                "per-tenant session registry capacity reached",
            ));
        }
        let protocol_count = state.protocol_counts.get(&protocol).copied().unwrap_or(0);
        if protocol_count >= self.config.max_sessions_per_protocol {
            return Err(capacity_limit_error(
                "per-protocol session registry capacity reached",
            ));
        }
        Ok(())
    }

    /// Lists all active sessions within `caller.tenant_id` (optionally filtered by
    /// `caller.database`).
    ///
    /// Requires `caller.is_admin == true` — non-admins fail closed with `ErrorCode::Forbidden`,
    /// and tenant admins can never enumerate sessions belonging to another tenant.
    pub fn list_sessions(&self, caller: &SessionCallerContext) -> Result<Vec<SessionMetadata>> {
        if !caller.is_admin {
            return Err(VartaError::forbidden(
                "admin permission required to enumerate sessions",
            ));
        }
        let guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("session registry lock poisoned"))?;
        let out = guard
            .entries
            .values()
            .filter(|e| {
                e.tenant_id == caller.tenant_id
                    && caller.database.as_deref().is_none_or(|db| e.database == db)
            })
            .map(SessionEntry::snapshot)
            .collect();
        Ok(out)
    }

    /// Lists only sessions owned by `caller.username` within `caller.tenant_id`.
    pub fn list_own_sessions(&self, caller: &SessionCallerContext) -> Result<Vec<SessionMetadata>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("session registry lock poisoned"))?;
        let out = guard
            .entries
            .values()
            .filter(|e| e.tenant_id == caller.tenant_id && e.username == caller.username)
            .map(SessionEntry::snapshot)
            .collect();
        Ok(out)
    }

    /// Terminates `target_id` if `caller` is a same-tenant admin or the same-tenant session owner.
    ///
    /// Cross-tenant targets (even for admins of another tenant), unknown slots, and mismatched
    /// nonces all return identical `ErrorCode::NotFound` to eliminate existence oracles.
    /// Cooperative cancellation (`CancelToken`, [`ActiveQueryRegistry`], and termination hooks)
    /// is always dispatched **after** releasing the registry mutex.
    pub fn terminate_session(
        &self,
        caller: &SessionCallerContext,
        target_id: &SessionId,
        reason: TerminationReason,
    ) -> Result<TerminateSessionOutcome> {
        self.terminate_session_fenced(caller, target_id, None, reason)
    }

    /// Same as [`Self::terminate_session`] with optional optimistic `expected_generation` fencing.
    pub fn terminate_session_fenced(
        &self,
        caller: &SessionCallerContext,
        target_id: &SessionId,
        expected_generation: Option<u64>,
        reason: TerminationReason,
    ) -> Result<TerminateSessionOutcome> {
        let (outcome, dispatch) = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| VartaError::internal("session registry lock poisoned"))?;
            let (exists, entry_nonce) = match guard.entries.get(&target_id.slot) {
                Some(entry) => (true, entry.id.nonce),
                None => (false, 0u64),
            };
            let nonce_ok = constant_time_eq_u64(entry_nonce, target_id.nonce);
            if !(exists & nonce_ok) {
                return Err(VartaError::not_found("session not found"));
            }

            let entry = guard
                .entries
                .get_mut(&target_id.slot)
                .ok_or_else(|| VartaError::not_found("session not found"))?;
            // Non-disclosing cross-tenant denial: byte-for-byte identical to unknown session.
            if entry.tenant_id != caller.tenant_id {
                return Err(VartaError::not_found("session not found"));
            }
            if !caller.is_admin && entry.username != caller.username {
                return Err(VartaError::forbidden(
                    "cannot terminate session owned by another user",
                ));
            }
            if let Some(expected) = expected_generation {
                if entry.generation != expected {
                    return Err(VartaError::conflict("session generation mismatch"));
                }
            }
            if entry.state.is_terminating_or_closed() {
                return Ok(TerminateSessionOutcome::AlreadyTerminating {
                    session_id: entry.id.clone(),
                    generation: entry.generation,
                });
            }

            entry.state = SessionState::TerminateRequested;
            entry.terminate_reason = Some(reason);
            let dispatch = CancelDispatch {
                tenant_id: entry.tenant_id.clone(),
                username: entry.username.clone(),
                active_query_id: entry.active_query_id.clone(),
                cancel_token: entry.cancel_token.clone(),
                terminate_hook: entry.terminate_hook.clone(),
            };
            let outcome = TerminateSessionOutcome::TerminateRequested {
                session_id: entry.id.clone(),
                generation: entry.generation,
                cancelled_query_id: dispatch.active_query_id.clone(),
            };
            (outcome, dispatch)
        };
        // Registry lock is released before cancelling queries or invoking hooks.
        self.dispatch_cancel(dispatch, reason);
        Ok(outcome)
    }

    /// Marks the registry as draining (rejecting new registrations with `53300`), transitions
    /// all active sessions to [`SessionState::TerminateRequested`] with
    /// [`TerminationReason::ServerShutdown`], and fires cooperative cancellation hooks outside
    /// the registry lock.
    ///
    /// Entries stay visible until their owners' [`SessionGuard`] drops, matching graceful
    /// shutdown drain semantics.
    pub fn drain_all(&self) -> usize {
        let targets: Vec<CancelDispatch> = {
            let Ok(mut guard) = self.state.lock() else {
                return 0;
            };
            guard.draining = true;
            guard
                .entries
                .values_mut()
                .filter(|entry| !entry.state.is_terminating_or_closed())
                .map(|entry| {
                    entry.state = SessionState::TerminateRequested;
                    entry.terminate_reason = Some(TerminationReason::ServerShutdown);
                    CancelDispatch {
                        tenant_id: entry.tenant_id.clone(),
                        username: entry.username.clone(),
                        active_query_id: entry.active_query_id.clone(),
                        cancel_token: entry.cancel_token.clone(),
                        terminate_hook: entry.terminate_hook.clone(),
                    }
                })
                .collect()
        };
        let count = targets.len();
        for dispatch in targets {
            self.dispatch_cancel(dispatch, TerminationReason::ServerShutdown);
        }
        count
    }

    fn dispatch_cancel(&self, dispatch: CancelDispatch, reason: TerminationReason) {
        if let Some(token) = dispatch.cancel_token {
            token.cancel();
        }
        if let (Some(aq_reg), Some(qid)) = (&self.active_queries, &dispatch.active_query_id) {
            if let Err(err) =
                aq_reg.cancel_query(qid, &dispatch.tenant_id, &dispatch.username, true)
            {
                tracing::warn!(
                    reason = reason.as_str(),
                    error_code = err.code.as_str(),
                    "failed to propagate session termination to active query registry"
                );
            }
        }
        if let Some(hook) = dispatch.terminate_hook {
            hook.on_terminate(reason);
        }
    }

    #[cfg(test)]
    fn invariant_holds(&self) -> bool {
        let Ok(guard) = self.state.lock() else {
            return false;
        };
        let total = guard.entries.len();
        let tenant_sum: usize = guard.tenant_counts.values().sum();
        let protocol_sum: usize = guard.protocol_counts.values().sum();
        let no_zero_tenants = guard.tenant_counts.values().all(|&c| c > 0);
        let no_zero_protocols = guard.protocol_counts.values().all(|&c| c > 0);
        total == tenant_sum && total == protocol_sum && no_zero_tenants && no_zero_protocols
    }

    #[cfg(test)]
    fn tenant_map_len(&self) -> usize {
        self.state
            .lock()
            .map(|g| g.tenant_counts.len())
            .unwrap_or(0)
    }

    #[cfg(test)]
    fn protocol_map_len(&self) -> usize {
        self.state
            .lock()
            .map(|g| g.protocol_counts.len())
            .unwrap_or(0)
    }
}

/// Synchronous RAII guard that unregisters its session on [`Drop`] using generation fencing.
///
/// Dropping a stale guard can never remove a newer registration even if the same slot were
/// somehow occupied by a different generation or nonce.
pub struct SessionGuard {
    state: Arc<Mutex<RegistryState>>,
    session_id: SessionId,
    generation: u64,
    max_preview_chars: usize,
    closed: AtomicBool,
}

impl fmt::Debug for SessionGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionGuard")
            .field("session_id", &self.session_id)
            .field("generation", &self.generation)
            .field("closed", &self.closed.load(Ordering::Relaxed))
            .finish()
    }
}

impl SessionGuard {
    /// Returns the opaque fenced [`SessionId`] owned by this guard.
    #[must_use]
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Returns the monotonic generation assigned to this session.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns `true` if this session has been signaled for termination or closed.
    #[must_use]
    pub fn is_terminated(&self) -> bool {
        let Ok(guard) = self.state.lock() else {
            return true;
        };
        match guard.entries.get(&self.session_id.slot) {
            Some(entry)
                if entry.generation == self.generation
                    && constant_time_eq_u64(entry.id.nonce, self.session_id.nonce) =>
            {
                entry.state.is_terminating_or_closed()
            }
            _ => true,
        }
    }

    /// Returns the recorded [`TerminationReason`] if termination was requested.
    #[must_use]
    pub fn terminate_reason(&self) -> Option<TerminationReason> {
        let guard = self.state.lock().ok()?;
        let entry = guard.entries.get(&self.session_id.slot)?;
        if entry.generation == self.generation
            && constant_time_eq_u64(entry.id.nonce, self.session_id.nonce)
        {
            entry.terminate_reason
        } else {
            None
        }
    }

    /// Updates last-activity timestamp; returns `Err(Cancelled)` if termination was requested.
    pub fn touch_activity(&self) -> Result<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("session registry lock poisoned"))?;
        let entry = self.entry_mut(&mut guard)?;
        if entry.state.is_terminating_or_closed() {
            return Err(VartaError::cancelled("session terminated"));
        }
        entry.last_activity = Instant::now();
        entry.last_activity_unix_ms = unix_now_ms();
        Ok(())
    }

    /// Advances the session lifecycle state monotonically.
    pub fn set_state(&self, next: SessionState) -> Result<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("session registry lock poisoned"))?;
        let entry = self.entry_mut(&mut guard)?;
        if !entry.state.can_transition_to(next) {
            return Err(VartaError::cancelled(
                "session cannot transition out of terminating or closed state",
            ));
        }
        entry.state = next;
        entry.last_activity = Instant::now();
        entry.last_activity_unix_ms = unix_now_ms();
        Ok(())
    }

    /// Updates the authorized current database name for this session (tenant scope is immutable).
    pub fn set_database(&self, database: impl Into<String>) -> Result<()> {
        let db = validate_required_label("database", &database.into(), MAX_LABEL_CHARS)?;
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("session registry lock poisoned"))?;
        let entry = self.entry_mut(&mut guard)?;
        if entry.state.is_terminating_or_closed() {
            return Err(VartaError::cancelled("session terminated"));
        }
        entry.database = db;
        entry.last_activity = Instant::now();
        entry.last_activity_unix_ms = unix_now_ms();
        Ok(())
    }

    /// Updates the transaction presence flag for this session.
    pub fn set_in_transaction(&self, in_transaction: bool) -> Result<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("session registry lock poisoned"))?;
        let entry = self.entry_mut(&mut guard)?;
        entry.in_transaction = in_transaction;
        if !entry.state.is_terminating_or_closed() {
            entry.state = if in_transaction {
                SessionState::InTransaction
            } else if entry.active_query_id.is_some() {
                SessionState::ActiveQuery
            } else {
                SessionState::Idle
            };
        }
        entry.last_activity = Instant::now();
        entry.last_activity_unix_ms = unix_now_ms();
        Ok(())
    }

    /// Attaches or clears the currently executing query ID, redacted preview, and [`CancelToken`].
    ///
    /// `raw_query_preview` is always passed through [`redact_query_preview`] **before** acquiring
    /// the registry mutex, guaranteeing raw literals and comments are never stored.
    pub fn set_active_query(
        &self,
        query_id: Option<String>,
        raw_query_preview: Option<&str>,
        cancel_token: Option<CancelToken>,
    ) -> Result<()> {
        let sanitized_qid = match query_id {
            Some(qid) => Some(validate_required_label("query_id", &qid, MAX_LABEL_CHARS)?),
            None => None,
        };
        let redacted =
            raw_query_preview.map(|raw| redact_query_preview(raw, self.max_preview_chars));
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("session registry lock poisoned"))?;
        let entry = self.entry_mut(&mut guard)?;
        if sanitized_qid.is_some() && entry.state.is_terminating_or_closed() {
            return Err(VartaError::cancelled("session terminated"));
        }
        let has_query = sanitized_qid.is_some();
        entry.active_query_id = sanitized_qid;
        entry.query_preview_redacted = redacted;
        if cancel_token.is_some() || !has_query {
            entry.cancel_token = cancel_token;
        }
        if !entry.state.is_terminating_or_closed() {
            entry.state = if has_query {
                SessionState::ActiveQuery
            } else if entry.in_transaction {
                SessionState::InTransaction
            } else {
                SessionState::Idle
            };
        }
        entry.last_activity = Instant::now();
        entry.last_activity_unix_ms = unix_now_ms();
        Ok(())
    }

    /// Explicitly unregisters this session immediately (idempotent with [`Drop`]).
    pub fn close(self, reason: TerminationReason) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            if let Ok(mut guard) = self.state.lock() {
                if let Some(entry) = guard.entries.get_mut(&self.session_id.slot) {
                    if entry.generation == self.generation
                        && constant_time_eq_u64(entry.id.nonce, self.session_id.nonce)
                    {
                        if entry.terminate_reason.is_none() {
                            entry.terminate_reason = Some(reason);
                        }
                        entry.state = SessionState::Closed;
                    }
                }
                guard.remove_fenced(&self.session_id, self.generation);
            }
        }
    }

    fn entry_mut<'a>(&self, state: &'a mut RegistryState) -> Result<&'a mut SessionEntry> {
        let entry = state
            .entries
            .get_mut(&self.session_id.slot)
            .ok_or_else(|| VartaError::not_found("session not found"))?;
        if entry.generation != self.generation
            || !constant_time_eq_u64(entry.id.nonce, self.session_id.nonce)
        {
            return Err(VartaError::not_found("session not found"));
        }
        Ok(entry)
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            if let Ok(mut guard) = self.state.lock() {
                guard.remove_fenced(&self.session_id, self.generation);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    fn admin_ctx(tenant: &str, user: &str) -> SessionCallerContext {
        SessionCallerContext::new(tenant, user, true)
    }

    fn user_ctx(tenant: &str, user: &str) -> SessionCallerContext {
        SessionCallerContext::new(tenant, user, false)
    }

    #[test]
    fn session_id_uniqueness_nonzero_and_parse_opaque_validation() {
        let reg = SessionRegistry::new(64);
        let mut ids = HashSet::new();
        let mut guards = Vec::new();
        let mut prev_gen = 0u64;

        for _ in 0..32 {
            let (id, guard) = reg
                .register(SessionRegistration::new(
                    SessionProtocol::PgWire,
                    "tenant_a",
                    "default",
                    "alice",
                ))
                .expect("register");
            assert_ne!(id.slot(), 0);
            assert_ne!(id.generation(), 0);
            assert_ne!(id.nonce, 0);
            assert!(id.generation() > prev_gen);
            prev_gen = id.generation();

            let parsed = SessionId::parse_opaque(id.as_str()).expect("parse valid session_id");
            assert_eq!(parsed, id);
            assert!(ids.insert(id.as_str().to_string()), "duplicate session id");
            guards.push(guard);
        }

        // Reject malformed wire IDs (`SR-NEG-08`).
        for bad in [
            "",
            "sess_../bad",
            "sess_0000000000000001_0000000000000001_0000000000000000", // zero nonce
            "sess_0000000000000000_0000000000000001_0000000000000001", // zero slot
            "sess_0000000000000001_0000000000000000_0000000000000001", // zero gen
            "sess_0000000000000001_0000000000000001_000000000000000A", // uppercase hex
            "sess_0000000000000001_0000000000000001_0000000000000001\0",
            "xess_0000000000000001_0000000000000001_0000000000000001",
            "sess_0000000000000001_0000000000000001_0000000000000001_extra",
        ] {
            let err = SessionId::parse_opaque(bad).expect_err("malformed session_id must fail");
            assert_eq!(err.code, ErrorCode::InvalidQuery, "bad={bad:?}");
        }

        drop(guards);
        assert!(reg.is_empty());
        assert!(reg.invariant_holds());
    }

    #[test]
    fn sr_neg_rng_failure_and_zero_nonce_exhaustion_fail_closed() {
        let reg = SessionRegistry::new(8);

        // Failing OS CSPRNG must fail closed without inserting or consuming counters.
        let err = reg
            .register_with_rng(
                SessionRegistration::new(SessionProtocol::Http, "t1", "db", "alice"),
                |_buf| Err(VartaError::internal("OS CSPRNG unavailable")),
            )
            .expect_err("rng failure must fail closed");
        assert_eq!(err.code, ErrorCode::Internal);
        assert!(reg.is_empty());
        assert!(reg.invariant_holds());

        // Repeated all-zero RNG output must exhaust retries and fail closed.
        let attempts = AtomicUsize::new(0);
        let err2 = reg
            .register_with_rng(
                SessionRegistration::new(SessionProtocol::MysqlWire, "t1", "db", "alice"),
                |buf| {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    buf.fill(0);
                    Ok(())
                },
            )
            .expect_err("all-zero nonce must fail closed");
        assert_eq!(err2.code, ErrorCode::Internal);
        assert_eq!(attempts.load(Ordering::Relaxed), MAX_NONCE_ALLOC_ATTEMPTS);
        assert!(reg.is_empty());
        assert!(reg.invariant_holds());

        // First draw zero, second draw non-zero succeeds cleanly.
        let mut draw = 0u8;
        let (id, _g) = reg
            .register_with_rng(
                SessionRegistration::new(SessionProtocol::Bridge, "t1", "db", "alice"),
                |buf| {
                    draw += 1;
                    if draw == 1 {
                        buf.fill(0);
                    } else {
                        buf.copy_from_slice(&0x0102_0304_0506_0708u64.to_be_bytes());
                    }
                    Ok(())
                },
            )
            .expect("retry succeeds on non-zero");
        assert_eq!(id.nonce, 0x0102_0304_0506_0708);
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn sr_neg_bounded_capacity_total_tenant_and_protocol() {
        let reg = SessionRegistry::with_config(SessionRegistryConfig {
            max_total_sessions: 3,
            max_sessions_per_tenant: 2,
            max_sessions_per_protocol: 2,
            max_preview_chars: 128,
        });

        let (_id1, g1) = reg
            .register(SessionRegistration::new(
                SessionProtocol::Http,
                "tenant_a",
                "db",
                "u1",
            ))
            .expect("s1");
        let (_id2, _g2) = reg
            .register(SessionRegistration::new(
                SessionProtocol::Http,
                "tenant_a",
                "db",
                "u2",
            ))
            .expect("s2");

        // Per-tenant cap hit (even on a different protocol).
        let err_tenant = reg
            .register(SessionRegistration::new(
                SessionProtocol::PgWire,
                "tenant_a",
                "db",
                "u3",
            ))
            .expect_err("per-tenant cap");
        assert_eq!(err_tenant.code, ErrorCode::ResourceLimit);
        assert_eq!(err_tenant.pg_sqlstate(), "53300");

        // Per-protocol cap hit (even on a different tenant).
        let err_proto = reg
            .register(SessionRegistration::new(
                SessionProtocol::Http,
                "tenant_b",
                "db",
                "u4",
            ))
            .expect_err("per-protocol cap");
        assert_eq!(err_proto.code, ErrorCode::ResourceLimit);
        assert_eq!(err_proto.pg_sqlstate(), "53300");

        // Third slot available for tenant_b on PgWire.
        let (_id3, _g3) = reg
            .register(SessionRegistration::new(
                SessionProtocol::PgWire,
                "tenant_b",
                "db",
                "u4",
            ))
            .expect("s3");

        // Global cap hit.
        let err_total = reg
            .register(SessionRegistration::new(
                SessionProtocol::MysqlWire,
                "tenant_c",
                "db",
                "u5",
            ))
            .expect_err("total cap");
        assert_eq!(err_total.code, ErrorCode::ResourceLimit);
        assert_eq!(err_total.pg_sqlstate(), "53300");

        // Dropping one Http/tenant_a guard frees capacity cleanly.
        drop(g1);
        let (_id4, _g4) = reg
            .register(SessionRegistration::new(
                SessionProtocol::Http,
                "tenant_a",
                "db",
                "u6",
            ))
            .expect("slot reclaimed");
        assert_eq!(reg.len(), 3);
        assert!(reg.invariant_holds());
    }

    #[test]
    fn sr_neg_secret_redaction_in_debug_and_serialized_snapshot() {
        let reg = SessionRegistry::new(8);
        let registration =
            SessionRegistration::new(SessionProtocol::PgWire, "tenant_alpha", "app_db", "alice")
                .with_auth_method("password")
                .with_application_name("psql\r\nInjectedBearer=tok_app_secret_999")
                .with_peer_addr_redacted("127.0.0.1\r\nX-Forwarded-For: evil")
                .with_tls_active(true);

        let reg_debug = format!("{registration:?}");
        assert!(reg_debug.contains("[REDACTED]"));

        let (_id, guard) = reg.register(registration).expect("register");
        let raw_sql = "/* Bearer tok_live_secret_123 */ CREATE USER bob PASSWORD 'super-secret-pw' -- pw=hunter2\n; SELECT * FROM users WHERE ssn = '123-45-6789' AND pin = 987654 AND tag = $k$dollar-secret-xyz$k$ AND key = E'esc\\'secret' AND tok = \"vql-secret-abc\" AND raw = 0xdeadbeef";
        guard
            .set_active_query(Some("q-1".to_string()), Some(raw_sql), None)
            .expect("set_active_query");

        let list = reg
            .list_sessions(&admin_ctx("tenant_alpha", "admin"))
            .expect("list");
        assert_eq!(list.len(), 1);
        let meta = &list[0];
        let debug_str = format!("{meta:?}");
        let json_str = serde_json::to_string(&meta.to_json_value()).expect("serialize json");

        for secret in [
            "super-secret-pw",
            "tok_live_secret_123",
            "hunter2",
            "123-45-6789",
            "987654",
            "dollar-secret-xyz",
            "esc",
            "vql-secret-abc",
            "deadbeef",
        ] {
            assert!(
                !debug_str.contains(secret),
                "debug leaked {secret}: {debug_str}"
            );
            assert!(
                !json_str.contains(secret),
                "json leaked {secret}: {json_str}"
            );
        }
        assert!(!meta
            .application_name
            .as_deref()
            .unwrap_or("")
            .contains('\r'));
        assert!(!meta
            .application_name
            .as_deref()
            .unwrap_or("")
            .contains('\n'));
        assert!(!meta
            .peer_addr_redacted
            .as_deref()
            .unwrap_or("")
            .contains('\n'));
        assert!(debug_str.contains("[REDACTED]"));

        // Unclosed quote & unclosed block comment must fail closed (never leak trailing bytes).
        assert!(!redact_query_preview("SELECT 'unclosed-secret-value", 256)
            .contains("unclosed-secret-value"));
        assert!(
            !redact_query_preview("SELECT /* unclosed-comment-secret", 256)
                .contains("unclosed-comment-secret")
        );
        assert!(
            !redact_query_preview("SELECT $t$unclosed-dollar-secret", 256)
                .contains("unclosed-dollar-secret")
        );
        assert!(!redact_query_preview("SELECT \"unclosed-dq-secret", 256)
            .contains("unclosed-dq-secret"));
    }

    #[test]
    fn sr_neg_cross_tenant_non_admin_unknown_and_generation_fencing() {
        let aq = Arc::new(ActiveQueryRegistry::new(16));
        let reg = SessionRegistry::with_active_query_registry(
            SessionRegistryConfig::default(),
            Arc::clone(&aq),
        );

        let token_a = CancelToken::new();
        let hook_a_hits = Arc::new(AtomicUsize::new(0));
        let reg_for_hook = reg.clone();
        let hook_a_hits_cb = Arc::clone(&hook_a_hits);
        let (id_a, guard_a) = reg
            .register(
                SessionRegistration::new(SessionProtocol::PgWire, "tenant_a", "db1", "alice")
                    .with_terminate_hook(Arc::new(move |_reason| {
                        // Proves SessionRegistry mutex is NOT held while invoking the hook
                        // (re-entering reg.len() would deadlock under a held std::sync::Mutex).
                        assert!(!reg_for_hook.is_empty());
                        hook_a_hits_cb.fetch_add(1, Ordering::Relaxed);
                    })),
            )
            .expect("register a");
        let (qid_a, _aq_guard_a) = aq
            .register(None, "db1", "tenant_a", "alice", "sql", token_a.clone())
            .expect("register aq");
        guard_a
            .set_active_query(Some(qid_a.clone()), Some("SELECT 1"), Some(token_a.clone()))
            .expect("attach query");

        let (id_b, _guard_b) = reg
            .register(SessionRegistration::new(
                SessionProtocol::Http,
                "tenant_b",
                "db2",
                "bob",
            ))
            .expect("register b");

        // SR-NEG-02: non-admin cannot enumerate tenant sessions.
        let err_list_nonadmin = reg
            .list_sessions(&user_ctx("tenant_a", "alice"))
            .expect_err("non-admin list must fail");
        assert_eq!(err_list_nonadmin.code, ErrorCode::Forbidden);

        // Non-admin can list strictly own sessions only.
        let own = reg
            .list_own_sessions(&user_ctx("tenant_a", "alice"))
            .expect("list own");
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].session_id, id_a);

        // SR-NEG-04: tenant_b admin cannot see tenant_a sessions.
        let b_list = reg
            .list_sessions(&admin_ctx("tenant_b", "admin_b"))
            .expect("list b");
        assert_eq!(b_list.len(), 1);
        assert_eq!(b_list[0].session_id, id_b);

        // Database filter inside same tenant.
        let db_filtered = reg
            .list_sessions(&admin_ctx("tenant_a", "admin_a").with_database("other_db"))
            .expect("db filtered");
        assert!(db_filtered.is_empty());

        // SR-NEG-05: cross-tenant admin terminate returns identical NotFound (no oracle).
        let unknown_id = SessionId::new(9999, 9999, 0xdead_beef_cafe_babe);
        let err_unknown = reg
            .terminate_session(
                &admin_ctx("tenant_b", "admin_b"),
                &unknown_id,
                TerminationReason::AdminRequested,
            )
            .expect_err("unknown must fail");
        let err_cross = reg
            .terminate_session(
                &admin_ctx("tenant_b", "admin_b"),
                &id_a,
                TerminationReason::AdminRequested,
            )
            .expect_err("cross-tenant must fail");
        assert_eq!(err_cross.code, ErrorCode::NotFound);
        assert_eq!(err_cross.code, err_unknown.code);
        assert_eq!(err_cross.message, err_unknown.message);
        assert!(!token_a.is_cancelled());
        assert_eq!(hook_a_hits.load(Ordering::Relaxed), 0);

        // Wrong nonce for valid slot returns identical NotFound.
        let wrong_nonce = SessionId::new(id_a.slot(), id_a.generation(), id_a.nonce ^ 1);
        let err_nonce = reg
            .terminate_session(
                &admin_ctx("tenant_a", "admin_a"),
                &wrong_nonce,
                TerminationReason::AdminRequested,
            )
            .expect_err("wrong nonce must fail");
        assert_eq!(err_nonce.code, ErrorCode::NotFound);
        assert_eq!(err_nonce.message, err_unknown.message);

        // SR-NEG-03: same-tenant non-admin cannot terminate another user's session.
        let err_other_user = reg
            .terminate_session(
                &user_ctx("tenant_a", "mallory"),
                &id_a,
                TerminationReason::AdminRequested,
            )
            .expect_err("non-owner non-admin must fail");
        assert_eq!(err_other_user.code, ErrorCode::Forbidden);
        assert!(!token_a.is_cancelled());

        // SR-NEG-07: stale expected_generation returns Conflict without cancelling.
        let err_gen = reg
            .terminate_session_fenced(
                &admin_ctx("tenant_a", "admin_a"),
                &id_a,
                Some(id_a.generation() + 10),
                TerminationReason::AdminRequested,
            )
            .expect_err("stale gen must fail");
        assert_eq!(err_gen.code, ErrorCode::Conflict);
        assert!(!token_a.is_cancelled());

        // Same-user self-termination succeeds and propagates to CancelToken + ActiveQueryRegistry + hook.
        let outcome = reg
            .terminate_session_fenced(
                &user_ctx("tenant_a", "alice"),
                &id_a,
                Some(id_a.generation()),
                TerminationReason::SelfRequested,
            )
            .expect("self terminate");
        assert_eq!(
            outcome,
            TerminateSessionOutcome::TerminateRequested {
                session_id: id_a.clone(),
                generation: id_a.generation(),
                cancelled_query_id: Some(qid_a.clone()),
            }
        );
        assert!(guard_a.is_terminated());
        assert_eq!(
            guard_a.terminate_reason(),
            Some(TerminationReason::SelfRequested)
        );
        assert!(token_a.is_cancelled());
        assert_eq!(hook_a_hits.load(Ordering::Relaxed), 1);

        // ActiveQueryRegistry was cancelled cooperatively (repeat returns AlreadyCancelRequested).
        assert_eq!(
            aq.cancel_query(&qid_a, "tenant_a", "admin_a", true)
                .expect("aq check"),
            crate::query_registry::CancelOutcome::AlreadyCancelRequested
        );

        // Terminated session cannot transition back to Idle or accept new queries.
        assert_eq!(
            guard_a
                .set_state(SessionState::Idle)
                .expect_err("monotonic")
                .code,
            ErrorCode::Cancelled
        );
        assert_eq!(
            guard_a.touch_activity().expect_err("touch").code,
            ErrorCode::Cancelled
        );

        // Idempotent repeat terminate does not double-fire hook.
        let repeat = reg
            .terminate_session(
                &admin_ctx("tenant_a", "admin_a"),
                &id_a,
                TerminationReason::AdminRequested,
            )
            .expect("repeat terminate");
        assert_eq!(
            repeat,
            TerminateSessionOutcome::AlreadyTerminating {
                session_id: id_a,
                generation: guard_a.generation(),
            }
        );
        assert_eq!(hook_a_hits.load(Ordering::Relaxed), 1);
    }

    #[test]
    #[allow(clippy::panic)]
    fn sr_neg_raii_drop_panic_prune_and_stale_guard_fencing() {
        let reg = SessionRegistry::new(16);

        // Panic unwind still triggers SessionGuard::drop and prunes zeroed maps.
        let reg_clone = reg.clone();
        let panic_res = catch_unwind(AssertUnwindSafe(|| {
            let (_id, _g) = reg_clone
                .register(SessionRegistration::new(
                    SessionProtocol::Bridge,
                    "ephemeral_tenant",
                    "db",
                    "alice",
                ))
                .expect("register");
            assert_eq!(reg_clone.len(), 1);
            panic!("simulated handler panic");
        }));
        assert!(panic_res.is_err());
        assert!(reg.is_empty());
        assert_eq!(reg.tenant_map_len(), 0);
        assert_eq!(reg.protocol_map_len(), 0);
        assert!(reg.invariant_holds());

        // Stale guard with older generation (or wrong nonce) cannot remove newer registration.
        let (live_id, live_guard) = reg
            .register(SessionRegistration::new(
                SessionProtocol::Http,
                "tenant_a",
                "db",
                "alice",
            ))
            .expect("register live");

        let stale_gen_guard = SessionGuard {
            state: Arc::clone(&reg.state),
            session_id: live_id.clone(),
            generation: live_id.generation() + 99,
            max_preview_chars: 128,
            closed: AtomicBool::new(false),
        };
        drop(stale_gen_guard);
        assert_eq!(reg.len(), 1);
        assert!(reg.invariant_holds());

        let stale_nonce_guard = SessionGuard {
            state: Arc::clone(&reg.state),
            session_id: SessionId::new(live_id.slot(), live_id.generation(), live_id.nonce ^ 0xFF),
            generation: live_id.generation(),
            max_preview_chars: 128,
            closed: AtomicBool::new(false),
        };
        drop(stale_nonce_guard);
        assert_eq!(reg.len(), 1);
        assert!(reg.invariant_holds());

        live_guard.close(TerminationReason::ClientDisconnect);
        assert!(reg.is_empty());
        assert_eq!(reg.tenant_map_len(), 0);
        assert_eq!(reg.protocol_map_len(), 0);
    }

    #[test]
    fn drain_all_cancels_hooks_and_blocks_new_registrations() {
        let aq = Arc::new(ActiveQueryRegistry::new(16));
        let reg = SessionRegistry::with_active_query_registry(
            SessionRegistryConfig::default(),
            Arc::clone(&aq),
        );
        let hits = Arc::new(AtomicUsize::new(0));
        let t1 = CancelToken::new();
        let t2 = CancelToken::new();

        let h1 = Arc::clone(&hits);
        let (_id1, g1) = reg
            .register(
                SessionRegistration::new(SessionProtocol::Http, "t1", "db", "u1")
                    .with_cancel_token(t1.clone())
                    .with_terminate_hook(Arc::new(move |r| {
                        assert_eq!(r, TerminationReason::ServerShutdown);
                        h1.fetch_add(1, Ordering::Relaxed);
                    })),
            )
            .expect("s1");
        let (q1, _aq1) = aq
            .register(None, "db", "t1", "u1", "sql", t1.clone())
            .expect("aq1");
        g1.set_active_query(Some(q1), Some("SELECT 1"), Some(t1.clone()))
            .expect("attach");

        let h2 = Arc::clone(&hits);
        let (_id2, g2) = reg
            .register(
                SessionRegistration::new(SessionProtocol::PgWire, "t2", "db", "u2")
                    .with_cancel_token(t2.clone())
                    .with_terminate_hook(Arc::new(move |r| {
                        assert_eq!(r, TerminationReason::ServerShutdown);
                        h2.fetch_add(1, Ordering::Relaxed);
                    })),
            )
            .expect("s2");

        // Drain transitions both sessions, fires hooks, cancels tokens, and rejects new logins.
        assert_eq!(reg.drain_all(), 2);
        assert!(reg.is_draining());
        assert!(t1.is_cancelled());
        assert!(t2.is_cancelled());
        assert_eq!(hits.load(Ordering::Relaxed), 2);
        assert_eq!(reg.drain_all(), 0); // idempotent second drain

        let err = reg
            .register(SessionRegistration::new(
                SessionProtocol::Http,
                "t3",
                "db",
                "u3",
            ))
            .expect_err("draining must reject new registrations");
        assert_eq!(err.code, ErrorCode::ResourceLimit);
        assert_eq!(err.pg_sqlstate(), "53300");

        // Entries remain observable until their guards drop.
        assert_eq!(reg.len(), 2);
        drop(g1);
        drop(g2);
        assert!(reg.is_empty());
        assert!(reg.invariant_holds());
    }

    #[test]
    fn concurrent_register_list_terminate_drop_race_no_deadlock_or_leak() {
        let reg = SessionRegistry::with_config(SessionRegistryConfig {
            max_total_sessions: 256,
            max_sessions_per_tenant: 128,
            max_sessions_per_protocol: 256,
            max_preview_chars: 128,
        });
        let hook_count = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();

        for tid in 0..8 {
            let reg = reg.clone();
            let hook_count = Arc::clone(&hook_count);
            handles.push(thread::spawn(move || {
                let tenant = if tid % 2 == 0 { "tenant_a" } else { "tenant_b" };
                let protocol = match tid % 4 {
                    0 => SessionProtocol::Http,
                    1 => SessionProtocol::PgWire,
                    2 => SessionProtocol::MysqlWire,
                    _ => SessionProtocol::Bridge,
                };
                for iter in 0..40 {
                    let hc = Arc::clone(&hook_count);
                    let token = CancelToken::new();
                    let (id, guard) = reg
                        .register(
                            SessionRegistration::new(
                                protocol,
                                tenant,
                                "default",
                                format!("user_{tid}"),
                            )
                            .with_cancel_token(token)
                            .with_terminate_hook(Arc::new(move |_| {
                                hc.fetch_add(1, Ordering::Relaxed);
                            })),
                        )
                        .expect("concurrent register");
                    let _ = guard.set_active_query(
                        Some(format!("q-{tid}-{iter}")),
                        Some("SELECT * FROM accounts WHERE secret = 'top-secret-42'"),
                        None,
                    );
                    let snap = reg
                        .list_sessions(&admin_ctx(tenant, "admin"))
                        .expect("concurrent list");
                    assert!(snap.iter().all(|s| s.tenant_id == tenant));

                    if iter % 3 == 0 {
                        let _ = reg.terminate_session(
                            &admin_ctx(tenant, "admin"),
                            &id,
                            TerminationReason::AdminRequested,
                        );
                    }
                    drop(guard);
                }
            }));
        }

        for h in handles {
            h.join().expect("worker joined without panic");
        }
        assert!(reg.is_empty());
        assert_eq!(reg.tenant_map_len(), 0);
        assert_eq!(reg.protocol_map_len(), 0);
        assert!(reg.invariant_holds());
    }

    #[test]
    fn shares_active_query_registry_checks_pointer_identity() {
        let aq1 = Arc::new(ActiveQueryRegistry::default());
        let aq2 = Arc::new(ActiveQueryRegistry::default());
        let bound = SessionRegistry::with_active_query_registry(
            SessionRegistryConfig::default(),
            Arc::clone(&aq1),
        );
        let unbound = SessionRegistry::new(8);

        assert!(bound.shares_active_query_registry(&aq1));
        assert!(!bound.shares_active_query_registry(&aq2));
        assert!(!unbound.shares_active_query_registry(&aq1));
    }
}
