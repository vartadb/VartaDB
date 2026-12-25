//! Bounded, per-database, redacted query execution statistics ring/top-K collector (`Wave 65`).
//!
//! Negative security guarantees:
//! - Never accepts or stores bound parameter maps.
//! - Strips SQL/VartaQL comments and replaces string, dollar-quoted, hex, and numeric literals
//!   with positional `$N` placeholders before computing fingerprints or storing text.
//! - Caps distinct fingerprints per database at [`MAX_FINGERPRINTS_PER_DB`] (evicting LRU entries
//!   and rolling their count into `overflow_evicted_count`) and latency samples per fingerprint at
//!   [`MAX_LATENCY_SAMPLES`].

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use varta_protocol::{QueryLanguage, QueryStatEntryDto, QueryStatsResponse};
use varta_security::sha256_hex;
use varta_types::{Result, VartaError};

/// Maximum distinct query fingerprints retained per database.
pub const MAX_FINGERPRINTS_PER_DB: usize = 1_024;
/// Fixed ring-buffer capacity for per-fingerprint latency samples (microseconds).
pub const MAX_LATENCY_SAMPLES: usize = 64;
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
    seen_seq: u64,
    max_entries: usize,
    entries: BTreeMap<String, FingerprintBucket>,
}

impl DbQueryStats {
    fn new(max_entries: usize) -> Self {
        Self {
            window_started_at_ms: now_unix_ms(),
            overflow_evicted_count: 0,
            seen_seq: 0,
            max_entries: max_entries.max(1),
            entries: BTreeMap::new(),
        }
    }

    fn record(
        &mut self,
        fingerprint: String,
        normalized: String,
        lang: &'static str,
        duration_us: u64,
        outcome: QueryOutcome,
        rows: u64,
    ) {
        self.seen_seq = self.seen_seq.saturating_add(1);
        let seq = self.seen_seq;
        if let Some(bucket) = self.entries.get_mut(&fingerprint) {
            bucket.record(duration_us, outcome, rows, seq);
            return;
        }
        if self.entries.len() >= self.max_entries {
            if let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, b)| b.last_seen_seq)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&evict_key);
                self.overflow_evicted_count = self.overflow_evicted_count.saturating_add(1);
            }
        }
        let mut bucket = FingerprintBucket::new(fingerprint.clone(), normalized, lang);
        bucket.record(duration_us, outcome, rows, seq);
        self.entries.insert(fingerprint, bucket);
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

/// Thread-safe, per-database bounded query execution stats collector.
#[derive(Debug)]
pub struct QueryStatsRegistry {
    max_entries_per_db: usize,
    dbs: Mutex<BTreeMap<String, DbQueryStats>>,
}

impl Default for QueryStatsRegistry {
    fn default() -> Self {
        Self::new(MAX_FINGERPRINTS_PER_DB)
    }
}

impl QueryStatsRegistry {
    #[must_use]
    pub fn new(max_entries_per_db: usize) -> Self {
        Self {
            max_entries_per_db: max_entries_per_db.max(1),
            dbs: Mutex::new(BTreeMap::new()),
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
        if let Ok(mut guard) = self.dbs.lock() {
            let db_stats = guard
                .entry(database.to_string())
                .or_insert_with(|| DbQueryStats::new(self.max_entries_per_db));
            db_stats.record(
                fingerprint,
                normalized,
                lang_str,
                duration_us,
                outcome,
                rows_returned,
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
            .dbs
            .lock()
            .map_err(|_| VartaError::internal("query stats lock poisoned"))?;
        let Some(db_stats) = guard.get(database) else {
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
        if let Ok(mut guard) = self.dbs.lock() {
            guard.remove(database);
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn push_placeholder(out: &mut String, idx: &mut usize) {
    if !out.is_empty()
        && !out.ends_with(' ')
        && !out.ends_with('(')
        && !out.ends_with('[')
        && !out.ends_with(',')
    {
        out.push(' ');
    }
    *idx = idx.saturating_add(1);
    out.push('$');
    out.push_str(&idx.to_string());
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn collapse_whitespace_and_truncate(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    let mut prev_space = true;
    let mut count = 0usize;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_space && count < max_chars {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
        } else {
            if count >= max_chars {
                break;
            }
            out.push(ch);
            count += 1;
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Strips comments and replaces literal values with positional `$N` placeholders so PII/secrets
/// never enter in-memory query telemetry. Truncates cleanly to [`MAX_NORMALIZED_SQL_CHARS`].
pub fn normalize_and_redact_query(raw: &str, language: QueryLanguage) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(len.min(MAX_NORMALIZED_SQL_CHARS));
    let mut placeholder_idx = 0usize;

    while i < len {
        let b = bytes[i];

        // Line comment: -- ... \n
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }

        // Block comment: /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            out.push(' ');
            continue;
        }

        // Dollar-quoted literal: $$...$$
        if b == b'$' && i + 1 < len && bytes[i + 1] == b'$' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'$' && bytes[i + 1] == b'$') {
                i += 1;
            }
            i = (i + 2).min(len);
            push_placeholder(&mut out, &mut placeholder_idx);
            continue;
        }

        // SQL prefixed string/bit/hex literals: E'...', X'...', B'...', N'...'
        if matches!(b, b'E' | b'e' | b'X' | b'x' | b'B' | b'b' | b'N' | b'n')
            && i + 1 < len
            && bytes[i + 1] == b'\''
            && (i == 0 || !is_ident_continue(bytes[i - 1]))
        {
            let is_escape = b == b'E' || b == b'e';
            i += 2;
            while i < len {
                if is_escape && bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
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
            push_placeholder(&mut out, &mut placeholder_idx);
            continue;
        }

        // Single-quoted string literal '...' (handles '' and \')
        if b == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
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
            push_placeholder(&mut out, &mut placeholder_idx);
            continue;
        }

        // In VartaQL, double-quoted strings are literals (redact them); in SQL they are identifiers.
        if b == b'"' && language == QueryLanguage::VartaQl {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_placeholder(&mut out, &mut placeholder_idx);
            continue;
        }

        // Existing positional placeholder $1, $2, ...
        if b == b'$' && i + 1 < len && bytes[i + 1].is_ascii_digit() {
            i += 1;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            push_placeholder(&mut out, &mut placeholder_idx);
            continue;
        }

        // Hex literal 0x... or standalone numeric literal (not attached to an identifier)
        let prev_is_ident = i > 0 && is_ident_continue(bytes[i - 1]);
        if !prev_is_ident && b.is_ascii_digit() {
            if b == b'0' && i + 1 < len && matches!(bytes[i + 1], b'x' | b'X') {
                i += 2;
                while i < len && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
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
            push_placeholder(&mut out, &mut placeholder_idx);
            continue;
        }

        // Copy UTF-8 character safely
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    collapse_whitespace_and_truncate(&out, MAX_NORMALIZED_SQL_CHARS)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn redacts_sql_and_vartaql_literals_comments_and_numbers() {
        let sql = "SELECT id, orders_2026 FROM users /* secret_note */ WHERE email = 'alice@secret.io' AND ssn = $$123-45-6789$$ AND pin = 42999111 AND amt > 99.5e2 -- line_secret\nAND raw = X'deadbeef'";
        let redacted = normalize_and_redact_query(sql, QueryLanguage::Sql);
        for forbidden in [
            "alice@secret.io",
            "secret_note",
            "123-45-6789",
            "42999111",
            "99.5",
            "line_secret",
            "deadbeef",
        ] {
            assert!(
                !redacted.contains(forbidden),
                "leaked '{forbidden}' in '{redacted}'"
            );
        }
        assert!(redacted.contains("orders_2026"));
        assert!(redacted.contains("$1"));

        let vql = r#"from users | where token == "Bearer tok_super_secret" and age >= 42"#;
        let vql_redacted = normalize_and_redact_query(vql, QueryLanguage::VartaQl);
        assert!(!vql_redacted.contains("tok_super_secret"));
        assert!(!vql_redacted.contains("42"));
        assert!(vql_redacted.contains("$1"));
        assert!(vql_redacted.contains("$2"));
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
