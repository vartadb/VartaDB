//! Unified, bounded, tenant-scoped registry of in-flight queries extending [`CancelToken`].
//!
//! Designed as the single authoritative backend for `/v1/query/{id}/cancel` (`GAP-03`),
//! `/v1/queries`, VartaDB Studio, CLI, and protocol compatibility adapters.
//! Never duplicates cooperative cancellation logic — every registered entry holds a clone
//! of the existing [`varta_query::CancelToken`] passed into query execution.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use uuid::Uuid;
use varta_query::CancelToken;
use varta_types::{Result, VartaError};

/// Default maximum number of concurrently tracked queries per registry instance.
pub const DEFAULT_MAX_ACTIVE_QUERIES: usize = 4096;

/// Lifecycle state of a registered query execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryLifecycleState {
    Running,
    CancelRequested,
    Completed,
    Cancelled,
}

/// Redacted public snapshot of an active query (never contains raw parameters or secrets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveQueryInfo {
    pub query_id: String,
    pub database: String,
    pub tenant_id: String,
    pub username: String,
    pub language: String,
    pub state: QueryLifecycleState,
    pub started_at_unix_ms: u64,
    pub elapsed_ms: u64,
}

/// Outcome of an authorized cancellation request against [`ActiveQueryRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    /// Cooperative [`CancelToken::cancel()`] was signaled on the active query.
    CancelRequested,
    /// Query was already signaled for cancellation (idempotent repeat).
    AlreadyCancelRequested,
    /// Query was not found (already completed/deregistered or never existed).
    NotFoundOrCompleted,
}

#[derive(Debug)]
struct RegistryEntry {
    database: String,
    tenant_id: String,
    username: String,
    language: String,
    state: QueryLifecycleState,
    started_at: Instant,
    started_at_unix_ms: u64,
    cancel: CancelToken,
}

/// Bounded, thread-safe registry of active queries sharing the engine [`CancelToken`].
#[derive(Debug, Clone)]
pub struct ActiveQueryRegistry {
    max_entries: usize,
    inner: Arc<Mutex<BTreeMap<String, RegistryEntry>>>,
}

impl Default for ActiveQueryRegistry {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ACTIVE_QUERIES)
    }
}

impl ActiveQueryRegistry {
    /// Creates a new registry capped at `max_entries` concurrent queries.
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            inner: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Registers an executing query and returns `(query_id, guard)`.
    ///
    /// Dropping the returned [`ActiveQueryGuard`] deterministically deregisters `query_id`,
    /// guaranteeing zero leaked entries across early returns, timeouts, or panics.
    pub fn register(
        &self,
        requested_id: Option<String>,
        database: impl Into<String>,
        tenant_id: impl Into<String>,
        username: impl Into<String>,
        language: impl Into<String>,
        cancel: CancelToken,
    ) -> Result<(String, ActiveQueryGuard)> {
        let query_id = match requested_id {
            Some(id) if !id.trim().is_empty() && id.len() <= 128 => id.trim().to_string(),
            Some(_) => {
                return Err(VartaError::invalid_query(
                    "query_id must be non-empty and at most 128 bytes",
                ));
            }
            None => Uuid::new_v4().to_string(),
        };
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| VartaError::internal("active query registry lock poisoned"))?;
        if guard.len() >= self.max_entries {
            return Err(VartaError::resource_limit(
                "active query registry capacity reached",
            ));
        }
        if guard.contains_key(&query_id) {
            return Err(VartaError::invalid_query(format!(
                "duplicate active query_id '{query_id}'"
            )));
        }
        let started_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        guard.insert(
            query_id.clone(),
            RegistryEntry {
                database: database.into(),
                tenant_id: tenant_id.into(),
                username: username.into(),
                language: language.into(),
                state: QueryLifecycleState::Running,
                started_at: Instant::now(),
                started_at_unix_ms,
                cancel,
            },
        );
        let reg_guard = ActiveQueryGuard {
            registry: Arc::clone(&self.inner),
            query_id: query_id.clone(),
        };
        Ok((query_id, reg_guard))
    }

    /// Returns the number of currently registered active queries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// Returns `true` if no active queries are currently registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Lists active queries visible to the caller within their tenant boundary.
    pub fn list_for_actor(
        &self,
        actor_tenant: &str,
        actor_user: &str,
        is_admin: bool,
    ) -> Result<Vec<ActiveQueryInfo>> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| VartaError::internal("active query registry lock poisoned"))?;
        let out = guard
            .iter()
            .filter(|(_, e)| e.tenant_id == actor_tenant && (is_admin || e.username == actor_user))
            .map(|(id, e)| ActiveQueryInfo {
                query_id: id.clone(),
                database: e.database.clone(),
                tenant_id: e.tenant_id.clone(),
                username: e.username.clone(),
                language: e.language.clone(),
                state: e.state,
                started_at_unix_ms: e.started_at_unix_ms,
                elapsed_ms: e.started_at.elapsed().as_millis() as u64,
            })
            .collect();
        Ok(out)
    }

    /// Signals cooperative cancellation on `query_id` if authorized within `actor_tenant`.
    ///
    /// Fails closed with `Forbidden` on cross-tenant or unauthorized non-owner cancellation.
    pub fn cancel_query(
        &self,
        query_id: &str,
        actor_tenant: &str,
        actor_user: &str,
        is_admin: bool,
    ) -> Result<CancelOutcome> {
        let (outcome, token) = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| VartaError::internal("active query registry lock poisoned"))?;
            let Some(entry) = guard.get_mut(query_id) else {
                return Ok(CancelOutcome::NotFoundOrCompleted);
            };
            if entry.tenant_id != actor_tenant {
                return Err(VartaError::forbidden(
                    "cross-tenant query cancellation denied",
                ));
            }
            if !is_admin && entry.username != actor_user {
                return Err(VartaError::forbidden(
                    "cannot cancel query owned by another user",
                ));
            }
            if entry.state == QueryLifecycleState::CancelRequested {
                return Ok(CancelOutcome::AlreadyCancelRequested);
            }
            entry.state = QueryLifecycleState::CancelRequested;
            (CancelOutcome::CancelRequested, entry.cancel.clone())
        };
        token.cancel();
        Ok(outcome)
    }

    /// Signals cooperative cancellation on all currently registered queries.
    ///
    /// Used during bounded graceful shutdown (deadline expiry or repeated shutdown signal).
    pub fn cancel_all(&self) -> usize {
        let tokens: Vec<CancelToken> = {
            let Ok(mut guard) = self.inner.lock() else {
                return 0;
            };
            guard
                .values_mut()
                .map(|entry| {
                    entry.state = QueryLifecycleState::CancelRequested;
                    entry.cancel.clone()
                })
                .collect()
        };
        let count = tokens.len();
        for token in tokens {
            token.cancel();
        }
        count
    }
}

/// RAII guard that deregisters a query from [`ActiveQueryRegistry`] on drop.
#[derive(Debug)]
pub struct ActiveQueryGuard {
    registry: Arc<Mutex<BTreeMap<String, RegistryEntry>>>,
    query_id: String,
}

impl Drop for ActiveQueryGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.registry.lock() {
            guard.remove(&self.query_id);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use varta_types::ErrorCode;

    #[test]
    fn register_cancel_idempotent_and_raii_cleanup() {
        let reg = ActiveQueryRegistry::new(4);
        let token = CancelToken::new();
        let (qid, guard) = reg
            .register(None, "default", "t1", "alice", "sql", token.clone())
            .expect("register");
        assert_eq!(reg.len(), 1);
        assert!(!token.is_cancelled());

        let first = reg
            .cancel_query(&qid, "t1", "alice", false)
            .expect("cancel");
        assert_eq!(first, CancelOutcome::CancelRequested);
        assert!(token.is_cancelled());

        // Idempotent repeat cancel.
        let second = reg
            .cancel_query(&qid, "t1", "alice", false)
            .expect("repeat cancel");
        assert_eq!(second, CancelOutcome::AlreadyCancelRequested);

        drop(guard);
        assert!(reg.is_empty());

        // Completed query returns NotFoundOrCompleted.
        let after = reg
            .cancel_query(&qid, "t1", "alice", false)
            .expect("after drop");
        assert_eq!(after, CancelOutcome::NotFoundOrCompleted);
    }

    #[test]
    fn cross_tenant_and_non_owner_cancellation_denied() {
        let reg = ActiveQueryRegistry::new(4);
        let token = CancelToken::new();
        let (qid, _guard) = reg
            .register(None, "default", "tenant_a", "alice", "sql", token.clone())
            .expect("register");

        // Cross-tenant admin MUST still be denied.
        let err = reg
            .cancel_query(&qid, "tenant_b", "admin_b", true)
            .expect_err("cross-tenant must fail");
        assert_eq!(err.code, ErrorCode::Forbidden);
        assert!(!token.is_cancelled());

        // Same-tenant non-owner non-admin MUST be denied.
        let err2 = reg
            .cancel_query(&qid, "tenant_a", "bob", false)
            .expect_err("non-owner must fail");
        assert_eq!(err2.code, ErrorCode::Forbidden);
        assert!(!token.is_cancelled());

        // Same-tenant admin succeeds.
        let ok = reg
            .cancel_query(&qid, "tenant_a", "admin_a", true)
            .expect("same-tenant admin");
        assert_eq!(ok, CancelOutcome::CancelRequested);
        assert!(token.is_cancelled());
    }

    #[test]
    fn capacity_limit_fails_closed() {
        let reg = ActiveQueryRegistry::new(2);
        let (_q1, _g1) = reg
            .register(None, "db", "t1", "u", "sql", CancelToken::new())
            .expect("q1");
        let (_q2, _g2) = reg
            .register(None, "db", "t1", "u", "sql", CancelToken::new())
            .expect("q2");
        let err = reg
            .register(None, "db", "t1", "u", "sql", CancelToken::new())
            .expect_err("over capacity must fail");
        assert_eq!(err.code, ErrorCode::ResourceLimit);
    }
}
