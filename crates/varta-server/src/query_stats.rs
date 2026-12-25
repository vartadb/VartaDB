//! Bounded, per-database, redacted query execution statistics ring/top-K collector (`Wave 65`).
//!
//! Negative security guarantees:
//! - Never accepts or stores bound parameter maps.
//! - Strips SQL (`--`, nested `/* ... */`) and VartaQL (`//`, nested `/* ... */`) comments and
//!   replaces string (`'...'` with `''`, `E'...'` with `\'`/`''`, `X'`/`B'`/`N'`), dollar-quoted
//!   (`$$...$$` and tagged `$tag$...$tag$`), VartaQL double-quoted (`"..."` with `\` escapes),
//!   hex/binary/octal (`0x`, `0b`, `0o`), and numeric literals with positional `$N` placeholders
//!   before computing fingerprints or storing text.
//! - Bounds raw scan length at [`MAX_RAW_QUERY_SCAN_BYTES`] on a UTF-8 char boundary and output
//!   length inline at [`MAX_NORMALIZED_SQL_CHARS`] so hostile multi-megabyte inputs cannot cause
//!   CPU/memory spikes or split UTF-8 sequences.
//! - Enforces BOTH per-database ([`MAX_FINGERPRINTS_PER_DB`]) and global cross-database bounds
//!   ([`MAX_GLOBAL_FINGERPRINTS`], [`MAX_TRACKED_DATABASES`]) so creating many databases cannot
//!   cause unbounded heap growth.
//! - Scope note: Wired to HTTP `/v1/query` and `/v1/transactions/{id}/query` only (NOT PGWire or
//!   MySQLWire).

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use varta_protocol::{QueryLanguage, QueryStatEntryDto, QueryStatsResponse};
use varta_security::sha256_hex;
use varta_types::{Result, VartaError};

/// Maximum distinct query fingerprints retained per database.
pub const MAX_FINGERPRINTS_PER_DB: usize = 1_024;
/// Hard global cap on distinct query fingerprints across all databases combined.
pub const MAX_GLOBAL_FINGERPRINTS: usize = 4_096;
/// Hard global cap on distinct database buckets retained simultaneously.
pub const MAX_TRACKED_DATABASES: usize = 256;
/// Fixed ring-buffer capacity for per-fingerprint latency samples (microseconds).
pub const MAX_LATENCY_SAMPLES: usize = 64;
/// Maximum raw input bytes scanned per query before truncating on a UTF-8 char boundary.
pub const MAX_RAW_QUERY_SCAN_BYTES: usize = 64 * 1024;
/// Maximum character length of stored normalized redacted query text.
pub const MAX_NORMALIZED_SQL_CHARS: usize = 512;
/// Hard upper bound for `GET /v1/stats/queries?limit=...`.
pub const MAX_STATS_PAGE_LIMIT: usize = 200;

/// Supported sort keys for `GET /v1/stats/queries`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatsSort {
    TotalTimeMs,
    Calls,
    Errors,
    Cancellations,
    P95Ms,
    P99Ms,
    RowsReturnedTotal,
}

impl StatsSort {
    pub fn parse(raw: Option<&str>) -> Result<Self> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("total_time_ms") => Ok(Self::TotalTimeMs),
            Some("calls") => Ok(Self::Calls),
            Some("errors") => Ok(Self::Errors),
            Some("cancellations") => Ok(Self::Cancellations),
            Some("p95_ms") => Ok(Self::P95Ms),
            Some("p99_ms") => Ok(Self::P99Ms),
            Some("rows_returned_total") => Ok(Self::RowsReturnedTotal),
            Some(other) => Err(VartaError::invalid_query(format!(
                "unsupported stats sort key '{other}'"
            ))),
        }
    }
}

/// Execution outcome classification recorded for a query invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryOutcome {
    Ok,
    Error,
    Cancelled,
}

#[derive(Debug, Clone)]
struct FingerprintBucket {
    fingerprint_sha256: String,
    normalized_sql_redacted: String,
    language: &'static str,
    calls: u64,
    errors: u64,
    cancellations: u64,
    total_time_us: u64,
    rows_returned_total: u64,
    samples_us: [u64; MAX_LATENCY_SAMPLES],
    sample_count: usize,
    sample_cursor: usize,
    last_seen_seq: u64,
}

impl FingerprintBucket {
    fn new(
        fingerprint_sha256: String,
        normalized_sql_redacted: String,
        lang: &'static str,
    ) -> Self {
        Self {
            fingerprint_sha256,
            normalized_sql_redacted,
            language: lang,
            calls: 0,
            errors: 0,
            cancellations: 0,
            total_time_us: 0,
            rows_returned_total: 0,
            samples_us: [0; MAX_LATENCY_SAMPLES],
            sample_count: 0,
            sample_cursor: 0,
            last_seen_seq: 0,
        }
    }

    fn record(&mut self, duration_us: u64, outcome: QueryOutcome, rows: u64, seen_seq: u64) {
        self.calls = self.calls.saturating_add(1);
        match outcome {
            QueryOutcome::Ok => {}
            QueryOutcome::Error => self.errors = self.errors.saturating_add(1),
            QueryOutcome::Cancelled => self.cancellations = self.cancellations.saturating_add(1),
        }
        self.total_time_us = self.total_time_us.saturating_add(duration_us);
        self.rows_returned_total = self.rows_returned_total.saturating_add(rows);
        self.samples_us[self.sample_cursor] = duration_us;
        self.sample_cursor = (self.sample_cursor + 1) % MAX_LATENCY_SAMPLES;
        if self.sample_count < MAX_LATENCY_SAMPLES {
            self.sample_count += 1;
        }
        self.last_seen_seq = seen_seq;
    }

    fn to_dto(&self) -> QueryStatEntryDto {
        let mut sorted = [0u64; MAX_LATENCY_SAMPLES];
        let n = self.sample_count;
        sorted[..n].copy_from_slice(&self.samples_us[..n]);
        sorted[..n].sort_unstable();
        QueryStatEntryDto {
            fingerprint_sha256: self.fingerprint_sha256.clone(),
            normalized_sql_redacted: self.normalized_sql_redacted.clone(),
            language: self.language.to_string(),
            calls: self.calls,
            errors: self.errors,
            cancellations: self.cancellations,
            total_time_ms: (self.total_time_us as f64) / 1000.0,
            p50_ms: percentile_ms(&sorted[..n], 50),
            p95_ms: percentile_ms(&sorted[..n], 95),
            p99_ms: percentile_ms(&sorted[..n], 99),
            rows_returned_total: self.rows_returned_total,
        }
    }
}

fn percentile_ms(sorted_us: &[u64], pct: usize) -> f64 {
    if sorted_us.is_empty() {
        return 0.0;
    }
    let idx = ((sorted_us.len() - 1) * pct) / 100;
    (sorted_us[idx] as f64) / 1000.0
}

#[derive(Debug)]
struct DbQueryStats {
    window_started_at_ms: u64,
    overflow_evicted_count: u64,
    last_seen_seq: u64,
    entries: BTreeMap<String, FingerprintBucket>,
}

impl DbQueryStats {
    fn new() -> Self {
        Self {
            window_started_at_ms: now_unix_ms(),
            overflow_evicted_count: 0,
            last_seen_seq: 0,
            entries: BTreeMap::new(),
        }
    }

    fn evict_lru(&mut self) -> bool {
        let Some(evict_key) = self
            .entries
            .iter()
            .min_by_key(|(_, b)| b.last_seen_seq)
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        self.entries.remove(&evict_key);
        self.overflow_evicted_count = self.overflow_evicted_count.saturating_add(1);
        true
    }

    fn snapshot(&self, limit: usize, sort: StatsSort) -> QueryStatsResponse {
        let mut entries: Vec<QueryStatEntryDto> = self
            .entries
            .values()
            .map(FingerprintBucket::to_dto)
            .collect();
        entries.sort_by(|a, b| {
            let ord = match sort {
                StatsSort::TotalTimeMs => b
                    .total_time_ms
                    .partial_cmp(&a.total_time_ms)
                    .unwrap_or(std::cmp::Ordering::Equal),
                StatsSort::Calls => b.calls.cmp(&a.calls),
                StatsSort::Errors => b.errors.cmp(&a.errors),
                StatsSort::Cancellations => b.cancellations.cmp(&a.cancellations),
                StatsSort::P95Ms => b
                    .p95_ms
                    .partial_cmp(&a.p95_ms)
                    .unwrap_or(std::cmp::Ordering::Equal),
                StatsSort::P99Ms => b
                    .p99_ms
                    .partial_cmp(&a.p99_ms)
                    .unwrap_or(std::cmp::Ordering::Equal),
                StatsSort::RowsReturnedTotal => b.rows_returned_total.cmp(&a.rows_returned_total),
            };
            ord.then_with(|| a.fingerprint_sha256.cmp(&b.fingerprint_sha256))
        });
        entries.truncate(limit.clamp(1, MAX_STATS_PAGE_LIMIT));
        QueryStatsResponse {
            window_started_at_ms: self.window_started_at_ms,
            overflow_evicted_count: self.overflow_evicted_count,
            entries,
        }
    }
}

#[derive(Debug)]
struct RegistryInner {
    global_seen_seq: u64,
    total_entries: usize,
    global_overflow_evicted_count: u64,
    dbs: BTreeMap<String, DbQueryStats>,
}

/// Thread-safe, per-database and globally bounded query execution stats collector.
#[derive(Debug)]
pub struct QueryStatsRegistry {
    max_entries_per_db: usize,
    max_global_entries: usize,
    max_tracked_dbs: usize,
    inner: Mutex<RegistryInner>,
}

impl Default for QueryStatsRegistry {
    fn default() -> Self {
        Self::with_limits(
            MAX_FINGERPRINTS_PER_DB,
            MAX_GLOBAL_FINGERPRINTS,
            MAX_TRACKED_DATABASES,
        )
    }
}

impl QueryStatsRegistry {
    /// Creates a registry with a custom per-database cap and default global caps.
    #[cfg(test)]
    #[must_use]
    pub fn new(max_entries_per_db: usize) -> Self {
        Self::with_limits(
            max_entries_per_db,
            MAX_GLOBAL_FINGERPRINTS,
            MAX_TRACKED_DATABASES,
        )
    }

    /// Creates a registry enforcing explicit per-DB, global fingerprint, and tracked-DB caps.
    #[must_use]
    pub fn with_limits(
        max_entries_per_db: usize,
        max_global_entries: usize,
        max_tracked_dbs: usize,
    ) -> Self {
        Self {
            max_entries_per_db: max_entries_per_db.max(1),
            max_global_entries: max_global_entries.max(1),
            max_tracked_dbs: max_tracked_dbs.max(1),
            inner: Mutex::new(RegistryInner {
                global_seen_seq: 0,
                total_entries: 0,
                global_overflow_evicted_count: 0,
                dbs: BTreeMap::new(),
            }),
        }
    }

    /// Records one redacted query execution for `database`. Never accepts raw bound parameters.
    pub fn record(
        &self,
        database: &str,
        raw_query: &str,
        language: QueryLanguage,
        duration: Duration,
        outcome: QueryOutcome,
        rows_returned: u64,
    ) {
        let lang_str = match language {
            QueryLanguage::Sql => "sql",
            QueryLanguage::VartaQl => "vartaql",
        };
        let normalized = normalize_and_redact_query(raw_query, language);
        let fingerprint = sha256_hex(format!("{lang_str}:{normalized}").as_bytes());
        let duration_us = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        if let Ok(mut guard) = self.inner.lock() {
            guard.global_seen_seq = guard.global_seen_seq.saturating_add(1);
            let gseq = guard.global_seen_seq;

            // Fast path: update existing fingerprint bucket without increasing total memory.
            if let Some(db_stats) = guard.dbs.get_mut(database) {
                if let Some(bucket) = db_stats.entries.get_mut(&fingerprint) {
                    db_stats.last_seen_seq = gseq;
                    bucket.record(duration_us, outcome, rows_returned, gseq);
                    return;
                }
            }

            // Ensure tracked database count stays within `max_tracked_dbs`.
            if !guard.dbs.contains_key(database) {
                while guard.dbs.len() >= self.max_tracked_dbs {
                    let Some(victim_db) = guard
                        .dbs
                        .iter()
                        .min_by_key(|(_, d)| d.last_seen_seq)
                        .map(|(k, _)| k.clone())
                    else {
                        break;
                    };
                    if let Some(removed) = guard.dbs.remove(&victim_db) {
                        let count = removed.entries.len();
                        guard.total_entries = guard.total_entries.saturating_sub(count);
                        guard.global_overflow_evicted_count = guard
                            .global_overflow_evicted_count
                            .saturating_add(count as u64);
                    }
                }
                guard.dbs.insert(database.to_string(), DbQueryStats::new());
            }

            // Enforce per-database LRU cap first.
            let per_db_full = guard
                .dbs
                .get(database)
                .is_some_and(|d| d.entries.len() >= self.max_entries_per_db);
            if per_db_full {
                if let Some(db_stats) = guard.dbs.get_mut(database) {
                    if db_stats.evict_lru() {
                        guard.total_entries = guard.total_entries.saturating_sub(1);
                    }
                }
            }

            // Enforce global cross-database cap with noisy-neighbor fairness:
            // always evict from the DB holding the most entries first (tie-break: oldest seen).
            while guard.total_entries >= self.max_global_entries {
                let Some(victim_db) = guard
                    .dbs
                    .iter()
                    .filter(|(_, d)| !d.entries.is_empty())
                    .max_by_key(|(_, d)| (d.entries.len(), Reverse(d.last_seen_seq)))
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                let (evicted, became_empty) = if let Some(victim) = guard.dbs.get_mut(&victim_db) {
                    let ev = victim.evict_lru();
                    (ev, victim.entries.is_empty())
                } else {
                    (false, false)
                };
                if evicted {
                    guard.total_entries = guard.total_entries.saturating_sub(1);
                    guard.global_overflow_evicted_count =
                        guard.global_overflow_evicted_count.saturating_add(1);
                }
                if became_empty && victim_db != database {
                    guard.dbs.remove(&victim_db);
                }
            }

            if let Some(db_stats) = guard.dbs.get_mut(database) {
                let mut bucket = FingerprintBucket::new(fingerprint.clone(), normalized, lang_str);
                bucket.record(duration_us, outcome, rows_returned, gseq);
                db_stats.last_seen_seq = gseq;
                db_stats.entries.insert(fingerprint, bucket);
                guard.total_entries = guard.total_entries.saturating_add(1);
            }
            debug_assert_eq!(
                guard.total_entries,
                guard.dbs.values().map(|d| d.entries.len()).sum::<usize>()
            );
        }
    }

    /// Returns redacted query execution stats scoped strictly to `database`.
    pub fn snapshot(
        &self,
        database: &str,
        limit: usize,
        sort: StatsSort,
    ) -> Result<QueryStatsResponse> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| VartaError::internal("query stats lock poisoned"))?;
        let Some(db_stats) = guard.dbs.get(database) else {
            return Ok(QueryStatsResponse {
                window_started_at_ms: now_unix_ms(),
                overflow_evicted_count: 0,
                entries: Vec::new(),
            });
        };
        Ok(db_stats.snapshot(limit, sort))
    }

    /// Removes a dropped database's stats bucket so telemetry cannot leak across recreated names.
    pub fn remove_database(&self, database: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(removed) = guard.dbs.remove(database) {
                guard.total_entries = guard.total_entries.saturating_sub(removed.entries.len());
            }
        }
    }

    #[cfg(test)]
    fn global_counts(&self) -> (usize, usize, u64) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.dbs.len(),
            guard.total_entries,
            guard.global_overflow_evicted_count,
        )
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn truncate_utf8_prefix(raw: &str, max_bytes: usize) -> &str {
    if raw.len() <= max_bytes {
        return raw;
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    &raw[..end]
}

/// Inline whitespace-collapsing, char-bounded output buffer so normalization never grows beyond
/// `MAX_NORMALIZED_SQL_CHARS` Unicode scalar values even for hostile huge inputs.
struct OutputWriter {
    out: String,
    chars: usize,
    pending_space: bool,
    full: bool,
    max_chars: usize,
}

impl OutputWriter {
    fn new(hint: usize, max_chars: usize) -> Self {
        Self {
            out: String::with_capacity(hint.min(max_chars)),
            chars: 0,
            pending_space: false,
            full: false,
            max_chars,
        }
    }

    fn push_space(&mut self) {
        if !self.out.is_empty() {
            self.pending_space = true;
        }
    }

    fn push_char(&mut self, ch: char) {
        if self.full {
            return;
        }
        if ch.is_whitespace() {
            self.push_space();
            return;
        }
        let extra = usize::from(self.pending_space) + 1;
        if self.chars.saturating_add(extra) > self.max_chars {
            self.full = true;
            return;
        }
        if self.pending_space {
            self.out.push(' ');
            self.chars += 1;
            self.pending_space = false;
        }
        self.out.push(ch);
        self.chars += 1;
    }

    fn push_placeholder(&mut self, idx: &mut usize) {
        if self.full {
            return;
        }
        let next_idx = idx.saturating_add(1);
        let token = format!("${next_idx}");
        let need_space = !self.out.is_empty()
            && (self.pending_space
                || (!self.out.ends_with('(')
                    && !self.out.ends_with('[')
                    && !self.out.ends_with(',')));
        let extra = usize::from(need_space) + token.len();
        if self.chars.saturating_add(extra) > self.max_chars {
            self.full = true;
            return;
        }
        if need_space {
            self.out.push(' ');
            self.chars += 1;
        }
        self.pending_space = false;
        *idx = next_idx;
        self.out.push_str(&token);
        self.chars += token.len();
    }

    fn finish(self) -> String {
        self.out
    }
}

/// Attempts to parse a PostgreSQL dollar-quote opening delimiter (`$$` or `$tag$`) at `raw[i..]`.
/// Returns `Some(delimiter_len)` when matched.
fn match_dollar_quote_delim(raw: &str, i: usize, prev_is_ident: bool) -> Option<usize> {
    let bytes = raw.as_bytes();
    if bytes.get(i) != Some(&b'$') {
        return None;
    }
    if bytes.get(i + 1) == Some(&b'$') {
        return Some(2);
    }
    let mut j = i + 1;
    let first = raw[j..].chars().next()?;
    if !(first.is_alphabetic() || first == '_') {
        return None;
    }
    j += first.len_utf8();
    while j < bytes.len() {
        if bytes[j] == b'$' {
            let delim_len = (j + 1) - i;
            if prev_is_ident {
                // Avoid misclassifying identifier fragments like `a$b` unless a matching closing
                // `$tag$` appears later in the statement.
                let delim = &bytes[i..i + delim_len];
                find_bytes(&bytes[i + delim_len..], delim)?;
            }
            return Some(delim_len);
        }
        let ch = raw[j..].chars().next()?;
        if !(ch.is_alphanumeric() || ch == '_') {
            return None;
        }
        j += ch.len_utf8();
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Scans a quoted identifier starting at `i` with doubled-delimiter escaping (`""` or `` `` ``).
/// Returns `Some(end_excl)` if properly closed, or `None` if unterminated.
fn scan_doubled_quoted_ident(bytes: &[u8], i: usize, quote: u8) -> Option<usize> {
    let mut j = i + 1;
    while j < bytes.len() {
        if bytes[j] == quote {
            if bytes.get(j + 1) == Some(&quote) {
                j += 2;
                continue;
            }
            return Some(j + 1);
        }
        j += 1;
    }
    None
}

/// Strips comments and replaces literal values with positional `$N` placeholders so PII/secrets
/// never enter in-memory query telemetry. Bounds scanned bytes to [`MAX_RAW_QUERY_SCAN_BYTES`] and
/// stored output cleanly to [`MAX_NORMALIZED_SQL_CHARS`] Unicode scalar values.
pub fn normalize_and_redact_query(raw: &str, language: QueryLanguage) -> String {
    let raw = truncate_utf8_prefix(raw, MAX_RAW_QUERY_SCAN_BYTES);
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut writer = OutputWriter::new(len, MAX_NORMALIZED_SQL_CHARS);
    let mut placeholder_idx = 0usize;

    while i < len && !writer.full {
        let b = bytes[i];
        let prev_is_ident = i > 0 && is_ident_continue(bytes[i - 1]);

        // SQL line comment: -- ... \n
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            writer.push_space();
            continue;
        }

        // VartaQL line comment: // ... \n (matches varta-vql lexer)
        if language == QueryLanguage::VartaQl && b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            writer.push_space();
            continue;
        }

        // Nested block comment: /* outer /* inner */ still comment */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth = depth.saturating_add(1);
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            writer.push_space();
            continue;
        }

        // Dollar-quoted literal: $$...$$ and tagged $tag$...$tag$ (non-nested per PostgreSQL;
        // unterminated consumes to EOF so secrets cannot leak).
        if b == b'$' {
            if let Some(delim_len) = match_dollar_quote_delim(raw, i, prev_is_ident) {
                let delim = &bytes[i..i + delim_len];
                let body_start = i + delim_len;
                match find_bytes(&bytes[body_start..], delim) {
                    Some(rel_pos) => i = body_start + rel_pos + delim_len,
                    None => i = len,
                }
                writer.push_placeholder(&mut placeholder_idx);
                continue;
            }
        }

        // SQL prefixed string/bit/hex literals: E'...' (backslash + '' escapes),
        // X'...', B'...', N'...' ('' escapes only).
        if matches!(b, b'E' | b'e' | b'X' | b'x' | b'B' | b'b' | b'N' | b'n')
            && i + 1 < len
            && bytes[i + 1] == b'\''
            && !prev_is_ident
        {
            let is_escape = b == b'E' || b == b'e';
            i += 2;
            while i < len {
                if is_escape && bytes[i] == b'\\' {
                    if i + 1 < len {
                        let skip = raw[i + 1..].chars().next().map_or(1, char::len_utf8);
                        i += 1 + skip;
                    } else {
                        i = len;
                    }
                    continue;
                }
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            writer.push_placeholder(&mut placeholder_idx);
            continue;
        }

        // Single-quoted string literal '...' using standard SQL '' escaping only.
        // Backslash is treated as literal so `'C:\' AND s = 'secret'` cannot flip quote polarity
        // and leak `secret`. Use `E'...'` above for backslash-escaped strings.
        if b == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            writer.push_placeholder(&mut placeholder_idx);
            continue;
        }

        // Double-quoted handling:
        // - VartaQL: string literal using backslash escapes ONLY (matches varta-vql lexer; no `""` doubling).
        // - SQL: quoted identifier using `""` doubling. Unterminated identifiers fail closed by
        //   redacting the remainder so malformed SQL cannot flip quote polarity.
        if b == b'"' {
            if language == QueryLanguage::VartaQl {
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' {
                        if i + 1 < len {
                            let skip = raw[i + 1..].chars().next().map_or(1, char::len_utf8);
                            i += 1 + skip;
                        } else {
                            i = len;
                        }
                        continue;
                    }
                    if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                writer.push_placeholder(&mut placeholder_idx);
                continue;
            }
            if let Some(end_excl) = scan_doubled_quoted_ident(bytes, i, b'"') {
                for ch in raw[i..end_excl].chars() {
                    writer.push_char(ch);
                    if writer.full {
                        break;
                    }
                }
                i = end_excl;
                continue;
            }
            i = len;
            writer.push_placeholder(&mut placeholder_idx);
            continue;
        }

        // VartaQL backticked identifiers `` `...` `` (`` `` `` escaped); fail closed if unterminated.
        if b == b'`' && language == QueryLanguage::VartaQl {
            if let Some(end_excl) = scan_doubled_quoted_ident(bytes, i, b'`') {
                for ch in raw[i..end_excl].chars() {
                    writer.push_char(ch);
                    if writer.full {
                        break;
                    }
                }
                i = end_excl;
                continue;
            }
            i = len;
            writer.push_placeholder(&mut placeholder_idx);
            continue;
        }

        // Existing positional placeholder $1, $2, ...
        if b == b'$' && i + 1 < len && bytes[i + 1].is_ascii_digit() {
            i += 1;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            writer.push_placeholder(&mut placeholder_idx);
            continue;
        }

        // Hex (0x...), binary (0b...), octal (0o...), or standalone numeric literal.
        if !prev_is_ident && b.is_ascii_digit() {
            if b == b'0' && i + 1 < len && matches!(bytes[i + 1], b'x' | b'X') {
                i += 2;
                while i < len && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
                    i += 1;
                }
            } else if b == b'0' && i + 1 < len && matches!(bytes[i + 1], b'b' | b'B') {
                i += 2;
                while i < len && matches!(bytes[i], b'0' | b'1' | b'_') {
                    i += 1;
                }
            } else if b == b'0' && i + 1 < len && matches!(bytes[i + 1], b'o' | b'O') {
                i += 2;
                while i < len && (matches!(bytes[i], b'0'..=b'7') || bytes[i] == b'_') {
                    i += 1;
                }
            } else {
                while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                    i += 1;
                }
                if i + 1 < len && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < len && matches!(bytes[i], b'e' | b'E') {
                    let mut j = i + 1;
                    if j < len && matches!(bytes[j], b'+' | b'-') {
                        j += 1;
                    }
                    if j < len && bytes[j].is_ascii_digit() {
                        i = j;
                        while i < len && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
            }
            writer.push_placeholder(&mut placeholder_idx);
            continue;
        }

        // Copy UTF-8 character safely
        if let Some(ch) = raw[i..].chars().next() {
            writer.push_char(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    writer.finish()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn redacts_sql_and_vartaql_literals_comments_and_numbers() {
        let sql = "SELECT id, orders_2026 FROM users /* secret_note */ WHERE email = 'alice@secret.io' AND ssn = $$123-45-6789$$ AND pin = 42999111 AND amt > 99.5e2 -- line_secret\nAND raw = X'deadbeef' AND b = 0b10110110 AND o = 0o755123 AND h = 0xfeedface";
        let redacted = normalize_and_redact_query(sql, QueryLanguage::Sql);
        for forbidden in [
            "alice@secret.io",
            "secret_note",
            "123-45-6789",
            "42999111",
            "99.5",
            "line_secret",
            "deadbeef",
            "10110110",
            "755123",
            "feedface",
        ] {
            assert!(
                !redacted.contains(forbidden),
                "leaked '{forbidden}' in '{redacted}'"
            );
        }
        assert!(redacted.contains("orders_2026"));
        assert!(redacted.contains("$1"));

        let vql = r#"from users | where token == "Bearer tok_super_secret" and age >= 42 // vql_comment_secret"#;
        let vql_redacted = normalize_and_redact_query(vql, QueryLanguage::VartaQl);
        for forbidden in ["tok_super_secret", "42", "vql_comment_secret"] {
            assert!(
                !vql_redacted.contains(forbidden),
                "leaked '{forbidden}' in '{vql_redacted}'"
            );
        }
        assert!(vql_redacted.contains("$1"));
        assert!(vql_redacted.contains("$2"));
    }

    #[test]
    fn redacts_single_quote_and_e_string_escapes_without_quote_flip() {
        // Standard SQL '' doubling
        let doubled = "SELECT id FROM u WHERE note = 'it''s top_secret_val' AND pin = '98765'";
        let r_doubled = normalize_and_redact_query(doubled, QueryLanguage::Sql);
        assert!(!r_doubled.contains("top_secret_val"), "{r_doubled}");
        assert!(!r_doubled.contains("98765"), "{r_doubled}");
        assert_eq!(r_doubled, "SELECT id FROM u WHERE note = $1 AND pin = $2");

        // Standard SQL backslash is literal inside plain '...': must NOT flip quote polarity!
        let slash_sql = "SELECT id FROM u WHERE path = 'C:\\' AND secret = 'hunter2_secret'";
        let r_slash = normalize_and_redact_query(slash_sql, QueryLanguage::Sql);
        assert!(!r_slash.contains("hunter2_secret"), "{r_slash}");
        assert!(!r_slash.contains("C:"), "{r_slash}");
        assert_eq!(r_slash, "SELECT id FROM u WHERE path = $1 AND secret = $2");

        // PostgreSQL E'...' backslash escapes including escaped quotes, slashes, and UTF-8
        let e_str = r#"SELECT id FROM u WHERE a = E'it\'s secret_e1\\and\é' AND b = e'end\\' AND c = 'secret_c'"#;
        let r_e = normalize_and_redact_query(e_str, QueryLanguage::Sql);
        for forbidden in ["secret_e1", "secret_c", "é"] {
            assert!(!r_e.contains(forbidden), "leaked '{forbidden}' in '{r_e}'");
        }
        assert_eq!(r_e, "SELECT id FROM u WHERE a = $1 AND b = $2 AND c = $3");

        // Unterminated E'...' with trailing backslash
        let unterminated_e = r#"SELECT id FROM u WHERE a = E'secret_e_tail\"#;
        let r_ue = normalize_and_redact_query(unterminated_e, QueryLanguage::Sql);
        assert!(!r_ue.contains("secret_e_tail"), "{r_ue}");
        assert_eq!(r_ue, "SELECT id FROM u WHERE a = $1");

        // SQL quoted identifier containing apostrophe must not flip quote polarity
        let ident_quote = r#"SELECT "a'b" FROM t WHERE p = 'hunter2_after_ident'"#;
        let r_iq = normalize_and_redact_query(ident_quote, QueryLanguage::Sql);
        assert!(!r_iq.contains("hunter2_after_ident"), "{r_iq}");
        assert_eq!(r_iq, r#"SELECT "a'b" FROM t WHERE p = $1"#);

        // Unterminated SQL quoted identifier fails closed
        let bad_ident = r#"SELECT "oops 'secret_after_bad_ident'"#;
        let r_bi = normalize_and_redact_query(bad_ident, QueryLanguage::Sql);
        assert!(!r_bi.contains("secret_after_bad_ident"), "{r_bi}");

        // VartaQL double-quoted strings use `\` only (NOT `""` doubling)
        let vql_empty = r#"users.where(a == "" or b == "vql_secret_after_empty")"#;
        let r_ve = normalize_and_redact_query(vql_empty, QueryLanguage::VartaQl);
        assert!(!r_ve.contains("vql_secret_after_empty"), "{r_ve}");
        assert_eq!(r_ve, "users.where(a == $1 or b == $2)");

        let vql_esc = r#"users.where(a == "foo\"vql_secret_esc\\" or b == "vql_second")"#;
        let r_vesc = normalize_and_redact_query(vql_esc, QueryLanguage::VartaQl);
        assert!(!r_vesc.contains("vql_secret_esc"), "{r_vesc}");
        assert!(!r_vesc.contains("vql_second"), "{r_vesc}");
        assert_eq!(r_vesc, "users.where(a == $1 or b == $2)");

        // VartaQL backticked identifier containing `"` must not flip quote polarity
        let vql_bt = r#"users.where(`a"b` == "vql_after_bt")"#;
        let r_bt = normalize_and_redact_query(vql_bt, QueryLanguage::VartaQl);
        assert!(!r_bt.contains("vql_after_bt"), "{r_bt}");
        assert_eq!(r_bt, r#"users.where(`a"b` == $1)"#);
    }

    #[test]
    fn redacts_tagged_nested_and_unterminated_dollar_quotes() {
        let tagged =
            "SELECT $tag$secret_tagged$tag$, $_1$secret_u1$_1$, $täg$secret_utf8$täg$ FROM t";
        let r_tagged = normalize_and_redact_query(tagged, QueryLanguage::Sql);
        for forbidden in ["secret_tagged", "secret_u1", "secret_utf8"] {
            assert!(
                !r_tagged.contains(forbidden),
                "leaked '{forbidden}' in '{r_tagged}'"
            );
        }
        assert_eq!(r_tagged, "SELECT $1, $2, $3 FROM t");

        // Inner delimiters of different tag must not terminate outer dollar-quote
        let nested = "SELECT $outer$ before $$inner_secret$$ $inner$more_secret$inner$ after $outer$ AS x, 'next_secret' AS y";
        let r_nested = normalize_and_redact_query(nested, QueryLanguage::Sql);
        for forbidden in [
            "inner_secret",
            "more_secret",
            "before",
            "after",
            "next_secret",
        ] {
            assert!(
                !r_nested.contains(forbidden),
                "leaked '{forbidden}' in '{r_nested}'"
            );
        }
        assert_eq!(r_nested, "SELECT $1 AS x, $2 AS y");

        // Unterminated tagged and empty dollar quotes consume to EOF
        for bad in [
            "SELECT $tag$unterminated_tagged_secret",
            "SELECT $tag$secret$other$still_secret",
            "SELECT $$unterminated_plain_secret",
            "SELECT foo$bar$attached_secret$bar$",
        ] {
            let out = normalize_and_redact_query(bad, QueryLanguage::Sql);
            for forbidden in [
                "unterminated_tagged_secret",
                "still_secret",
                "unterminated_plain_secret",
                "attached_secret",
            ] {
                assert!(!out.contains(forbidden), "leaked '{forbidden}' in '{out}'");
            }
        }
    }

    #[test]
    fn redacts_nested_and_unterminated_block_comments_and_line_comments() {
        let nested = "SELECT id /* outer /* inner */ leaked_outer_secret */ FROM users -- line_secret\nWHERE k = 'v'";
        let r_nested = normalize_and_redact_query(nested, QueryLanguage::Sql);
        for forbidden in [
            "outer",
            "inner",
            "leaked_outer_secret",
            "line_secret",
            "'v'",
        ] {
            assert!(
                !r_nested.contains(forbidden),
                "leaked '{forbidden}' in '{r_nested}'"
            );
        }
        assert_eq!(r_nested, "SELECT id FROM users WHERE k = $1");

        // Unterminated nested comment and tricky `/*/` opener
        for bad in [
            "SELECT /* outer /* inner */ still_open_secret",
            "SELECT /*/ slash_star_slash_secret",
            "SELECT /*/*/*/ nested_edge_secret",
        ] {
            let out = normalize_and_redact_query(bad, QueryLanguage::Sql);
            for forbidden in [
                "still_open_secret",
                "slash_star_slash_secret",
                "nested_edge_secret",
            ] {
                assert!(!out.contains(forbidden), "leaked '{forbidden}' in '{out}'");
            }
            assert_eq!(out, "SELECT");
        }
    }

    #[test]
    fn handles_huge_inputs_and_multibyte_utf8_boundaries_safely() {
        // > 64 KiB query with multi-byte UTF-8 right on the 64 KiB boundary and secret past 64 KiB
        let prefix = "/* ".to_string() + &"é".repeat(32_766) + " */ SELECT 'past_64k_secret'";
        assert!(prefix.len() > MAX_RAW_QUERY_SCAN_BYTES);
        let r_big = normalize_and_redact_query(&prefix, QueryLanguage::Sql);
        assert!(!r_big.contains("past_64k_secret"));
        assert!(r_big.chars().count() <= MAX_NORMALIZED_SQL_CHARS);

        // > 64 KiB query packed with literals must stay bounded at MAX_NORMALIZED_SQL_CHARS
        let many_lits = "SELECT ".to_string() + &"1,".repeat(40_000) + "'tail_secret'";
        let r_many = normalize_and_redact_query(&many_lits, QueryLanguage::Sql);
        assert!(!r_many.contains("tail_secret"));
        assert!(r_many.chars().count() <= MAX_NORMALIZED_SQL_CHARS);
        assert!(
            !r_many.ends_with('$'),
            "must not truncate mid-placeholder: {r_many}"
        );

        // 4-byte emoji right across MAX_NORMALIZED_SQL_CHARS boundary
        let emoji_q = format!("SELECT {} WHERE p = 'emoji_secret'", "🔐".repeat(700));
        let r_emoji = normalize_and_redact_query(&emoji_q, QueryLanguage::Sql);
        assert!(!r_emoji.contains("emoji_secret"));
        assert!(r_emoji.chars().count() <= MAX_NORMALIZED_SQL_CHARS);
    }

    #[test]
    fn enforces_max_fingerprints_bound_and_counts_evictions() {
        let reg = QueryStatsRegistry::new(4);
        for i in 0..7 {
            let q = format!("SELECT col_{i} FROM tbl_{i}");
            reg.record(
                "default",
                &q,
                QueryLanguage::Sql,
                Duration::from_millis((i + 1) as u64),
                QueryOutcome::Ok,
                i as u64,
            );
        }
        let snap = reg.snapshot("default", 50, StatsSort::TotalTimeMs).unwrap();
        assert_eq!(snap.entries.len(), 4);
        assert_eq!(snap.overflow_evicted_count, 3);
    }

    #[test]
    fn enforces_global_cross_database_memory_cap_and_noisy_neighbor_fairness() {
        // Cap: 4 per DB, 10 global fingerprints, 5 tracked DBs
        let reg = QueryStatsRegistry::with_limits(4, 10, 5);

        // Quiet tenant records 1 query; noisy tenants fill the remaining slots.
        reg.record(
            "quiet_db",
            "SELECT id FROM quiet_tbl",
            QueryLanguage::Sql,
            Duration::from_millis(5),
            QueryOutcome::Ok,
            1,
        );
        for d in 0..4 {
            let db = format!("noisy_{d}");
            for q in 0..4 {
                reg.record(
                    &db,
                    &format!("SELECT c_{q} FROM t_{d}_{q}"),
                    QueryLanguage::Sql,
                    Duration::from_millis(1),
                    QueryOutcome::Ok,
                    1,
                );
            }
        }
        let (db_count, total_entries, global_evicted) = reg.global_counts();
        assert!(db_count <= 5, "db_count={db_count}");
        assert_eq!(total_entries, 10, "must enforce hard global cap");
        assert!(global_evicted >= 7, "global_evicted={global_evicted}");

        // Quiet tenant (1 entry) must survive noisy tenants (multiple entries evicted first).
        let quiet = reg.snapshot("quiet_db", 10, StatsSort::Calls).unwrap();
        assert_eq!(quiet.entries.len(), 1);
        assert_eq!(quiet.overflow_evicted_count, 0);

        // Creating 100 more databases must never exceed tracked DB cap or global fingerprint cap.
        for d in 0..100 {
            let db = format!("flood_{d}");
            reg.record(
                &db,
                &format!("SELECT x FROM flood_tbl_{d}"),
                QueryLanguage::Sql,
                Duration::from_millis(1),
                QueryOutcome::Ok,
                1,
            );
        }
        let (db_count_after, total_after, evicted_after) = reg.global_counts();
        assert_eq!(db_count_after, 5);
        assert!(total_after <= 10);
        assert!(evicted_after > global_evicted);

        // Dropping a database decrements total_entries cleanly.
        reg.remove_database("flood_99");
        let (_, total_dropped, _) = reg.global_counts();
        assert_eq!(total_dropped, total_after - 1);
    }

    #[test]
    fn isolates_databases_and_computes_percentiles_and_truncates_utf8() {
        let reg = QueryStatsRegistry::new(16);
        for ms in [10, 20, 30, 40, 100] {
            reg.record(
                "db_a",
                "SELECT * FROM orders WHERE status = 'open'",
                QueryLanguage::Sql,
                Duration::from_millis(ms),
                QueryOutcome::Ok,
                5,
            );
        }
        reg.record(
            "db_a",
            "SELECT * FROM orders WHERE status = 'closed'",
            QueryLanguage::Sql,
            Duration::from_millis(50),
            QueryOutcome::Error,
            0,
        );
        reg.record(
            "db_b",
            "SELECT * FROM secrets_b WHERE key = 'hidden_b'",
            QueryLanguage::Sql,
            Duration::from_millis(7),
            QueryOutcome::Ok,
            1,
        );

        let a = reg.snapshot("db_a", 50, StatsSort::Calls).unwrap();
        assert_eq!(a.entries.len(), 1);
        assert_eq!(a.entries[0].calls, 6);
        assert_eq!(a.entries[0].errors, 1);
        assert_eq!(a.entries[0].rows_returned_total, 25);
        assert!(a.entries[0].p95_ms >= a.entries[0].p50_ms);
        assert!(!a.entries[0].normalized_sql_redacted.contains("open"));
        assert!(!a.entries[0].normalized_sql_redacted.contains("closed"));

        let b = reg.snapshot("db_b", 50, StatsSort::Calls).unwrap();
        assert_eq!(b.entries.len(), 1);
        assert!(!b.entries[0].normalized_sql_redacted.contains("hidden_b"));

        reg.remove_database("db_b");
        let b_after = reg.snapshot("db_b", 50, StatsSort::Calls).unwrap();
        assert!(b_after.entries.is_empty());

        let long_unicode = format!("SELECT '{}' FROM t {}", "é".repeat(100), "x".repeat(700));
        let truncated = normalize_and_redact_query(&long_unicode, QueryLanguage::Sql);
        assert!(truncated.chars().count() <= MAX_NORMALIZED_SQL_CHARS);
    }
}
