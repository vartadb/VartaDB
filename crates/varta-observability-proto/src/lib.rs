#![forbid(unsafe_code)]
//! Track O observability prototype:
//! - Bounded label cardinality metric registry (overflow bucketed into `_overflow`)
//! - PII / credential redaction filter
//! - Non-blocking bounded telemetry sink (telemetry failure/overflow never fails DB txns)

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

/// Canonical label key-value pairs (sorted for deterministic series keys).
pub type LabelSet = BTreeMap<String, String>;

/// Bounded-cardinality counter & histogram summary registry.
#[derive(Debug)]
pub struct MetricRegistry {
    max_cardinality_per_metric: usize,
    counters: Mutex<BTreeMap<String, BTreeMap<LabelSet, u64>>>,
    overflow_series_events: AtomicU64,
}

impl MetricRegistry {
    pub fn new(max_cardinality_per_metric: usize) -> Self {
        Self {
            max_cardinality_per_metric: max_cardinality_per_metric.max(1),
            counters: Mutex::new(BTreeMap::new()),
            overflow_series_events: AtomicU64::new(0),
        }
    }

    /// Increments a counter metric, capping distinct label combinations per metric
    /// at `max_cardinality_per_metric` and routing excess combinations to `_overflow`.
    pub fn inc_counter(&self, name: &str, labels: LabelSet, delta: u64) {
        let Ok(mut guard) = self.counters.lock() else {
            return;
        };
        let series_map = guard.entry(name.to_string()).or_default();
        if series_map.contains_key(&labels) || series_map.len() < self.max_cardinality_per_metric {
            *series_map.entry(labels).or_insert(0) += delta;
        } else {
            self.overflow_series_events.fetch_add(1, Ordering::Relaxed);
            let mut overflow_labels = BTreeMap::new();
            overflow_labels.insert("_overflow".to_string(), "true".to_string());
            *series_map.entry(overflow_labels).or_insert(0) += delta;
        }
    }

    pub fn series_count(&self, name: &str) -> usize {
        self.counters
            .lock()
            .ok()
            .and_then(|g| g.get(name).map(BTreeMap::len))
            .unwrap_or(0)
    }

    pub fn overflow_events(&self) -> u64 {
        self.overflow_series_events.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> BTreeMap<String, Vec<(LabelSet, u64)>> {
        let Ok(guard) = self.counters.lock() else {
            return BTreeMap::new();
        };
        guard
            .iter()
            .map(|(k, v)| (k.clone(), v.iter().map(|(l, c)| (l.clone(), *c)).collect()))
            .collect()
    }
}

/// Returns `true` if a field key may hold credentials or PII.
pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "password"
            | "passwd"
            | "secret"
            | "token"
            | "auth_token"
            | "bearer"
            | "authorization"
            | "api_key"
            | "apikey"
            | "ssn"
            | "pin"
            | "credential"
            | "private_key"
            | "email"
    ) || lower.contains("password")
        || lower.contains("secret")
        || lower.contains("token")
}

/// Redacts bearer tokens and email-like substrings in free-form log messages.
pub fn redact_message(msg: &str) -> String {
    let mut out = Vec::new();
    let mut prev_bearer = false;
    for word in msg.split_whitespace() {
        if prev_bearer {
            out.push(REDACTED_PLACEHOLDER.to_string());
            prev_bearer = false;
            continue;
        }
        let lower = word.to_ascii_lowercase();
        if lower == "bearer" {
            out.push(word.to_string());
            prev_bearer = true;
        } else if word.contains('@') && word.contains('.') {
            out.push(REDACTED_PLACEHOLDER.to_string());
        } else {
            out.push(word.to_string());
        }
    }
    out.join(" ")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEvent {
    pub level: String,
    pub target: String,
    pub message: String,
    pub fields: BTreeMap<String, String>,
}

impl LogEvent {
    pub fn redacted(mut self) -> Self {
        self.message = redact_message(&self.message);
        for (k, v) in &mut self.fields {
            if is_sensitive_key(k) {
                *v = REDACTED_PLACEHOLDER.to_string();
            } else {
                *v = redact_message(v);
            }
        }
        self
    }
}

/// Non-blocking bounded telemetry sink.
///
/// Never blocks caller threads and never propagates errors to database transactions.
#[derive(Debug)]
pub struct NonBlockingLogSink {
    capacity: usize,
    queue: Mutex<VecDeque<LogEvent>>,
    emitted: AtomicU64,
    dropped: AtomicU64,
}

impl NonBlockingLogSink {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            queue: Mutex::new(VecDeque::with_capacity(capacity.max(1))),
            emitted: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    /// Attempts to enqueue a redacted log event without blocking.
    /// If the ring buffer is full, drops the event and increments `dropped_count()`.
    pub fn try_emit(&self, event: LogEvent) {
        let clean = event.redacted();
        let Ok(mut guard) = self.queue.try_lock() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if guard.len() >= self.capacity {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        guard.push_back(clean);
        self.emitted.fetch_add(1, Ordering::Relaxed);
    }

    pub fn drain(&self) -> Vec<LogEvent> {
        let Ok(mut guard) = self.queue.lock() else {
            return Vec::new();
        };
        guard.drain(..).collect()
    }

    pub fn emitted_count(&self) -> u64 {
        self.emitted.load(Ordering::Relaxed)
    }

    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn metric_registry_caps_cardinality_and_buckets_overflow() {
        let reg = MetricRegistry::new(3);
        for i in 0..10 {
            let mut labels = BTreeMap::new();
            labels.insert("tenant".to_string(), format!("t-{i}"));
            reg.inc_counter("varta_queries_total", labels, 1);
        }
        // 3 distinct series + 1 _overflow series = 4 max
        assert_eq!(reg.series_count("varta_queries_total"), 4);
        assert_eq!(reg.overflow_events(), 7);
    }

    #[test]
    fn pii_and_credential_redaction_strips_secrets() {
        let mut fields = BTreeMap::new();
        fields.insert("password".to_string(), "super-secret-123".to_string());
        fields.insert("api_key".to_string(), "ak_live_999".to_string());
        fields.insert("database".to_string(), "orders".to_string());

        let evt = LogEvent {
            level: "INFO".to_string(),
            target: "varta::auth".to_string(),
            message: "login for alice@example.com with Bearer tok_abc_123".to_string(),
            fields,
        }
        .redacted();

        assert_eq!(evt.fields.get("password").unwrap(), REDACTED_PLACEHOLDER);
        assert_eq!(evt.fields.get("api_key").unwrap(), REDACTED_PLACEHOLDER);
        assert_eq!(evt.fields.get("database").unwrap(), "orders");
        assert!(!evt.message.contains("alice@example.com"));
        assert!(!evt.message.contains("tok_abc_123"));
        assert!(evt.message.contains(REDACTED_PLACEHOLDER));
    }

    #[test]
    fn non_blocking_sink_drops_excess_without_failing_caller() {
        let sink = NonBlockingLogSink::new(2);
        for i in 0..5 {
            sink.try_emit(LogEvent {
                level: "INFO".to_string(),
                target: "varta::txn".to_string(),
                message: format!("commit {i}"),
                fields: BTreeMap::new(),
            });
        }
        assert_eq!(sink.emitted_count(), 2);
        assert_eq!(sink.dropped_count(), 3);
        assert_eq!(sink.drain().len(), 2);
    }
}
