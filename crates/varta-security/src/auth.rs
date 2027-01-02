//! Authentication (Argon2id), CSPRNG bearer tokens, deny-by-default RBAC, and redacted audit logs.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use argon2::password_hash::rand_core::OsRng as ArgonOsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tracing::info;
use varta_types::{Result, VartaError};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Collection-level permissions in P1 RBAC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Read,
    Write,
    Ddl,
    Backup,
    Admin,
}

/// Authenticated principal identity and permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Principal {
    pub username: String,
    /// Per-collection permissions; `"*"` grants permission across all collections.
    pub grants: BTreeMap<String, BTreeSet<Permission>>,
}

impl Principal {
    /// Checks whether this principal holds `perm` on `collection` (deny by default).
    pub fn has_permission(&self, perm: Permission, collection: &str) -> bool {
        if let Some(global) = self.grants.get("*") {
            if global.contains(&perm) || global.contains(&Permission::Admin) {
                return true;
            }
        }
        if let Some(coll_perms) = self.grants.get(collection) {
            if coll_perms.contains(&perm) || coll_perms.contains(&Permission::Admin) {
                return true;
            }
        }
        false
    }

    /// Enforces `perm` on `collection`, returning `Forbidden` if denied.
    pub fn require(&self, perm: Permission, collection: &str) -> Result<()> {
        if self.has_permission(perm, collection) {
            Ok(())
        } else {
            Err(VartaError::forbidden(format!(
                "principal '{}' lacks {:?} permission on '{collection}'",
                self.username, perm
            )))
        }
    }
}

/// Secret password wrapper that zeroizes on drop and redacts `Debug`.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretString([REDACTED])")
    }
}

/// CSPRNG bearer token that redacts `Debug` and zeroizes on drop.
#[derive(Clone, PartialEq, Eq, Hash, Zeroize, ZeroizeOnDrop)]
pub struct AuthToken(String);

impl AuthToken {
    /// Generates a 256-bit cryptographically random hex token.
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        let mut hex = String::with_capacity(64);
        for b in bytes {
            hex.push_str(&format!("{b:02x}"));
        }
        Self(hex)
    }

    pub fn from_raw(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthToken([REDACTED])")
    }
}

/// Credentials submitted during authentication.
#[derive(Debug, Clone)]
pub struct Credentials {
    pub username: String,
    pub password: SecretString,
}

/// Structured security audit record (never contains passwords, tokens, or row payloads).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp_ms: u64,
    pub principal: String,
    pub operation: String,
    pub collection: Option<String>,
    pub decision: String,
    pub request_id: String,
    pub outcome: String,
}

/// Security configuration for authentication, throttling, and token TTL.
#[derive(Debug, Clone)]
pub struct SecurityConfig {
    pub token_ttl: Duration,
    pub max_failed_logins: u32,
    pub lockout_duration: Duration,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            token_ttl: Duration::from_secs(3600),
            max_failed_logins: 5,
            lockout_duration: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StoredUser {
    pub(crate) principal: Principal,
    pub(crate) password_hash: String,
    pub(crate) disabled: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SessionEntry {
    pub(crate) principal: Principal,
    token_handle: u64,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
pub(crate) struct ThrottleState {
    failures: u32,
    locked_until: Option<Instant>,
}

#[derive(Debug, Default)]
pub(crate) struct AuthInner {
    pub(crate) users: BTreeMap<String, StoredUser>,
    pub(crate) tokens: HashMap<String, SessionEntry>,
    next_token_handle: u64,
    throttles: HashMap<String, ThrottleState>,
    #[cfg(any(test, debug_assertions))]
    clock_offset: Duration,
    audit_log: Vec<AuditEvent>,
}

impl AuthInner {
    #[inline]
    fn now(&self) -> Instant {
        #[cfg(any(test, debug_assertions))]
        {
            Instant::now() + self.clock_offset
        }
        #[cfg(not(any(test, debug_assertions)))]
        {
            Instant::now()
        }
    }
}

/// Thread-safe authentication, RBAC, token, and audit manager.
#[derive(Debug, Clone)]
pub struct SecurityManager {
    config: SecurityConfig,
    inner: Arc<Mutex<AuthInner>>,
}

impl SecurityManager {
    pub fn new(config: SecurityConfig) -> Self {
        Self {
            config,
            inner: Arc::new(Mutex::new(AuthInner::default())),
        }
    }

    /// One-time owner bootstrap. Fails if any user already exists (no default passwords).
    pub fn bootstrap_owner(
        &self,
        username: impl Into<String>,
        password: &SecretString,
    ) -> Result<Principal> {
        let username = username.into();
        if username.trim().is_empty() || password.expose().len() < 8 {
            return Err(VartaError::invalid_query(
                "username must be non-empty and password at least 8 characters",
            ));
        }

        let mut guard = self.lock_inner()?;
        if !guard.users.is_empty() {
            return Err(VartaError::already_exists(
                "owner already bootstrapped; cannot re-bootstrap",
            ));
        }

        let hash = hash_password(password)?;
        let mut perms = BTreeSet::new();
        perms.insert(Permission::Read);
        perms.insert(Permission::Write);
        perms.insert(Permission::Ddl);
        perms.insert(Permission::Backup);
        perms.insert(Permission::Admin);
        let mut grants = BTreeMap::new();
        grants.insert("*".to_string(), perms);

        let principal = Principal {
            username: username.clone(),
            grants,
        };
        guard.users.insert(
            username.clone(),
            StoredUser {
                principal: principal.clone(),
                password_hash: hash,
                disabled: false,
            },
        );

        record_audit_locked(
            &mut guard,
            &username,
            "bootstrap_owner",
            None,
            "allow",
            "bootstrap",
            "ok",
        );
        Ok(principal)
    }

    /// Creates a new user with explicit collection-level RBAC grants (requires Admin).
    pub fn create_user(
        &self,
        actor: &Principal,
        username: impl Into<String>,
        password: &SecretString,
        grants: BTreeMap<String, BTreeSet<Permission>>,
        request_id: &str,
    ) -> Result<Principal> {
        if let Err(e) = actor.require(Permission::Admin, "*") {
            self.audit(
                &actor.username,
                "create_user",
                None,
                "deny",
                request_id,
                "forbidden",
            );
            return Err(e);
        }
        let username = username.into();
        if username.trim().is_empty() || password.expose().len() < 8 {
            return Err(VartaError::invalid_query(
                "username must be non-empty and password at least 8 characters",
            ));
        }

        let hash = hash_password(password)?;
        let mut guard = self.lock_inner()?;
        if guard.users.contains_key(&username) {
            return Err(VartaError::already_exists(format!(
                "user '{username}' already exists"
            )));
        }

        let principal = Principal {
            username: username.clone(),
            grants,
        };
        guard.users.insert(
            username.clone(),
            StoredUser {
                principal: principal.clone(),
                password_hash: hash,
                disabled: false,
            },
        );
        record_audit_locked(
            &mut guard,
            &actor.username,
            "create_user",
            None,
            "allow",
            request_id,
            "ok",
        );
        Ok(principal)
    }

    /// Disables a user account and immediately revokes all active tokens for that user.
    pub fn disable_user(&self, actor: &Principal, username: &str, request_id: &str) -> Result<()> {
        if let Err(e) = actor.require(Permission::Admin, "*") {
            self.audit(
                &actor.username,
                "disable_user",
                Some(username),
                "deny",
                request_id,
                "forbidden",
            );
            return Err(e);
        }
        let mut guard = self.lock_inner()?;
        let Some(user) = guard.users.get_mut(username) else {
            return Err(VartaError::not_found(format!(
                "user '{username}' not found"
            )));
        };
        user.disabled = true;
        guard
            .tokens
            .retain(|_, entry| entry.principal.username != username);
        record_audit_locked(
            &mut guard,
            &actor.username,
            "disable_user",
            Some(username),
            "allow",
            request_id,
            "ok",
        );
        Ok(())
    }

    /// Re-enables a previously disabled user account (does not restore revoked tokens).
    pub fn enable_user(&self, actor: &Principal, username: &str, request_id: &str) -> Result<()> {
        if let Err(e) = actor.require(Permission::Admin, "*") {
            self.audit(
                &actor.username,
                "enable_user",
                Some(username),
                "deny",
                request_id,
                "forbidden",
            );
            return Err(e);
        }
        let mut guard = self.lock_inner()?;
        let Some(user) = guard.users.get_mut(username) else {
            return Err(VartaError::not_found(format!(
                "user '{username}' not found"
            )));
        };
        user.disabled = false;
        record_audit_locked(
            &mut guard,
            &actor.username,
            "enable_user",
            Some(username),
            "allow",
            request_id,
            "ok",
        );
        Ok(())
    }

    /// Rotates a user's Argon2id password hash and revokes all active tokens for that user.
    pub fn rotate_password(
        &self,
        actor: &Principal,
        username: &str,
        new_password: &SecretString,
        request_id: &str,
    ) -> Result<()> {
        if actor.username != username {
            if let Err(e) = actor.require(Permission::Admin, "*") {
                self.audit(
                    &actor.username,
                    "rotate_password",
                    Some(username),
                    "deny",
                    request_id,
                    "forbidden",
                );
                return Err(e);
            }
        }
        if new_password.expose().len() < 8 {
            return Err(VartaError::invalid_query(
                "password must be at least 8 characters",
            ));
        }
        let hash = hash_password(new_password)?;
        let mut guard = self.lock_inner()?;
        let Some(user) = guard.users.get_mut(username) else {
            return Err(VartaError::not_found(format!(
                "user '{username}' not found"
            )));
        };
        user.password_hash = hash;
        guard
            .tokens
            .retain(|_, entry| entry.principal.username != username);
        guard.throttles.remove(username);
        record_audit_locked(
            &mut guard,
            &actor.username,
            "rotate_password",
            Some(username),
            "allow",
            request_id,
            "ok",
        );
        Ok(())
    }

    /// Lists all registered users without exposing password hashes (requires `Admin` on `*`).
    pub fn list_users(&self, actor: &Principal) -> Result<Vec<Principal>> {
        actor.require(Permission::Admin, "*")?;
        let guard = self.lock_inner()?;
        Ok(guard.users.values().map(|u| u.principal.clone()).collect())
    }

    /// Updates an existing user's RBAC grants in-place (requires `Admin` on `*`).
    ///
    /// Takes effect immediately for all active sessions and open transactions because
    /// [`Self::validate_token`] refreshes local user grants on every check (`VL26-022`).
    pub fn update_user_grants(
        &self,
        actor: &Principal,
        username: &str,
        grants: BTreeMap<String, BTreeSet<Permission>>,
        request_id: &str,
    ) -> Result<()> {
        if let Err(e) = actor.require(Permission::Admin, "*") {
            self.audit(
                &actor.username,
                "update_grants",
                Some(username),
                "deny",
                request_id,
                "forbidden",
            );
            return Err(e);
        }
        let mut guard = self.lock_inner()?;
        let Some(user) = guard.users.get_mut(username) else {
            return Err(VartaError::not_found(format!(
                "user '{username}' not found"
            )));
        };
        user.principal.grants = grants;
        record_audit_locked(
            &mut guard,
            &actor.username,
            "update_grants",
            Some(username),
            "allow",
            request_id,
            "ok",
        );
        Ok(())
    }

    /// Authenticates credentials with Argon2id and login throttling, issuing a CSPRNG [`AuthToken`].
    pub fn authenticate(
        &self,
        creds: &Credentials,
        request_id: &str,
    ) -> Result<(Principal, AuthToken)> {
        let stored_hash_and_principal = {
            let mut guard = self.lock_inner()?;
            let now = guard.now();
            if let Some(st) = guard.throttles.get(&creds.username) {
                if let Some(until) = st.locked_until {
                    if now < until {
                        record_audit_locked(
                            &mut guard,
                            &creds.username,
                            "login",
                            None,
                            "deny",
                            request_id,
                            "throttled",
                        );
                        return Err(VartaError::resource_limit(
                            "too many failed login attempts; account temporarily throttled",
                        ));
                    }
                }
            }
            guard
                .users
                .get(&creds.username)
                .map(|u| (u.password_hash.clone(), u.principal.clone(), u.disabled))
        };

        let Some((hash, principal, disabled)) = stored_hash_and_principal else {
            self.record_login_failure(&creds.username, request_id, Instant::now());
            return Err(VartaError::unauthenticated("invalid credentials"));
        };

        if disabled {
            self.audit(
                &creds.username,
                "login",
                None,
                "deny",
                request_id,
                "account_disabled",
            );
            return Err(VartaError::unauthenticated("invalid credentials"));
        }

        if !verify_password(&creds.password, &hash) {
            self.record_login_failure(&creds.username, request_id, Instant::now());
            return Err(VartaError::unauthenticated("invalid credentials"));
        }

        let token = AuthToken::generate();
        let mut guard = self.lock_inner()?;
        let issued_at = guard.now();
        let token_handle = next_token_handle(&mut guard)?;
        guard.throttles.remove(&creds.username);
        guard.tokens.insert(
            token.expose().to_string(),
            SessionEntry {
                principal: principal.clone(),
                token_handle,
                expires_at: issued_at + self.config.token_ttl,
            },
        );
        record_audit_locked(
            &mut guard,
            &principal.username,
            "login",
            None,
            "allow",
            request_id,
            "ok",
        );
        Ok((principal, token))
    }

    /// Issues a session token for an externally authenticated principal (OIDC / mTLS).
    pub fn issue_federated_session(
        &self,
        principal: Principal,
        request_id: &str,
    ) -> Result<AuthToken> {
        let token = AuthToken::generate();
        let mut guard = self.lock_inner()?;
        let issued_at = guard.now();
        let token_handle = next_token_handle(&mut guard)?;
        guard.tokens.insert(
            token.expose().to_string(),
            SessionEntry {
                principal: principal.clone(),
                token_handle,
                expires_at: issued_at + self.config.token_ttl,
            },
        );
        record_audit_locked(
            &mut guard,
            &principal.username,
            "federated_login",
            None,
            "allow",
            request_id,
            "ok",
        );
        Ok(token)
    }

    /// Validates a bearer token, checking expiry and revocation.
    pub fn validate_token(&self, token: &AuthToken) -> Result<Principal> {
        let mut guard = self.lock_inner()?;
        let now = guard.now();
        let Some(entry) = guard.tokens.get(token.expose()).cloned() else {
            return Err(VartaError::unauthenticated("invalid or revoked token"));
        };
        if now >= entry.expires_at {
            guard.tokens.remove(token.expose());
            return Err(VartaError::unauthenticated("authentication token expired"));
        }
        let mut principal = entry.principal;
        if let Some(user) = guard.users.get(&principal.username) {
            if user.disabled {
                guard.tokens.remove(token.expose());
                return Err(VartaError::unauthenticated("invalid or revoked token"));
            }
            principal.grants = user.principal.grants.clone();
        }
        Ok(principal)
    }

    /// Revokes a bearer token (logout).
    pub fn revoke_token(&self, token: &AuthToken, request_id: &str) -> Result<()> {
        let mut guard = self.lock_inner()?;
        if let Some(removed) = guard.tokens.remove(token.expose()) {
            record_audit_locked(
                &mut guard,
                &removed.principal.username,
                "logout",
                None,
                "allow",
                request_id,
                "ok",
            );
        }
        Ok(())
    }

    /// Returns the opaque non-secret monotonic handle bound to a valid bearer token.
    pub fn token_handle(&self, token: &AuthToken) -> Result<u64> {
        let mut guard = self.lock_inner()?;
        let now = guard.now();
        let Some(entry) = guard.tokens.get(token.expose()).cloned() else {
            return Err(VartaError::unauthenticated("invalid or revoked token"));
        };
        if now >= entry.expires_at {
            guard.tokens.remove(token.expose());
            return Err(VartaError::unauthenticated("authentication token expired"));
        }
        if let Some(user) = guard.users.get(&entry.principal.username) {
            if user.disabled {
                guard.tokens.remove(token.expose());
                return Err(VartaError::unauthenticated("invalid or revoked token"));
            }
        }
        Ok(entry.token_handle)
    }

    /// Returns `true` if a token with `handle` still exists, is unexpired, and its user is enabled.
    /// Removes expired or disabled entries lazily.
    pub fn is_token_handle_active(&self, handle: u64) -> bool {
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        let now = guard.now();
        let mut found_active = false;
        let mut remove_keys = Vec::new();
        for (k, entry) in &guard.tokens {
            if entry.token_handle == handle {
                let disabled = guard
                    .users
                    .get(&entry.principal.username)
                    .is_some_and(|u| u.disabled);
                if now >= entry.expires_at || disabled {
                    remove_keys.push(k.clone());
                } else {
                    found_active = true;
                }
                break;
            }
        }
        for k in remove_keys {
            guard.tokens.remove(&k);
        }
        found_active
    }

    /// Revokes the bearer token identified by its opaque non-secret `handle` (e.g., on admin
    /// session termination or graceful shutdown drain). Returns `true` if a token was removed.
    pub fn revoke_token_by_handle(&self, handle: u64, request_id: &str) -> Result<bool> {
        let mut guard = self.lock_inner()?;
        let mut removed_user: Option<String> = None;
        guard.tokens.retain(|_, entry| {
            if entry.token_handle == handle {
                removed_user = Some(entry.principal.username.clone());
                false
            } else {
                true
            }
        });
        if let Some(username) = removed_user {
            record_audit_locked(
                &mut guard,
                &username,
                "session_terminate_revoke",
                None,
                "allow",
                request_id,
                "ok",
            );
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Deterministically advances the authentication token expiry clock (test/debug only).
    #[cfg(any(test, debug_assertions))]
    #[doc(hidden)]
    pub fn advance_clock(&self, delta: Duration) -> Result<()> {
        let mut guard = self.lock_inner()?;
        guard.clock_offset = guard.clock_offset.saturating_add(delta);
        Ok(())
    }

    /// Records a structured security audit event.
    pub fn audit(
        &self,
        principal: &str,
        operation: &str,
        collection: Option<&str>,
        decision: &str,
        request_id: &str,
        outcome: &str,
    ) {
        if let Ok(mut guard) = self.inner.lock() {
            record_audit_locked(
                &mut guard, principal, operation, collection, decision, request_id, outcome,
            );
        }
    }

    /// Returns a snapshot of recorded audit events (requires Admin).
    pub fn audit_events(&self, actor: &Principal) -> Result<Vec<AuditEvent>> {
        actor.require(Permission::Admin, "*")?;
        let guard = self.lock_inner()?;
        Ok(guard.audit_log.clone())
    }

    fn record_login_failure(&self, username: &str, request_id: &str, now: Instant) {
        if let Ok(mut guard) = self.inner.lock() {
            let entry = guard
                .throttles
                .entry(username.to_string())
                .or_insert(ThrottleState {
                    failures: 0,
                    locked_until: None,
                });
            entry.failures = entry.failures.saturating_add(1);
            if entry.failures >= self.config.max_failed_logins {
                entry.locked_until = Some(now + self.config.lockout_duration);
            }
            record_audit_locked(
                &mut guard,
                username,
                "login",
                None,
                "deny",
                request_id,
                "invalid_credentials",
            );
        }
    }

    pub(crate) fn lock_inner(&self) -> Result<std::sync::MutexGuard<'_, AuthInner>> {
        self.inner
            .lock()
            .map_err(|_| VartaError::internal("security manager lock poisoned"))
    }
}

fn hash_password(password: &SecretString) -> Result<String> {
    let salt = SaltString::generate(&mut ArgonOsRng);
    let argon2 = Argon2::default();
    argon2
        .hash_password(password.expose().as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|_| VartaError::internal("Argon2id password hashing failed"))
}

fn verify_password(password: &SecretString, hash_str: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash_str) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.expose().as_bytes(), &parsed)
        .is_ok()
}

fn record_audit_locked(
    guard: &mut AuthInner,
    principal: &str,
    operation: &str,
    collection: Option<&str>,
    decision: &str,
    request_id: &str,
    outcome: &str,
) {
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let event = AuditEvent {
        timestamp_ms,
        principal: principal.to_string(),
        operation: operation.to_string(),
        collection: collection.map(ToString::to_string),
        decision: decision.to_string(),
        request_id: request_id.to_string(),
        outcome: outcome.to_string(),
    };
    info!(
        target: "varta_audit",
        principal = %event.principal,
        operation = %event.operation,
        collection = ?event.collection,
        decision = %event.decision,
        request_id = %event.request_id,
        outcome = %event.outcome,
        "security_audit"
    );
    if guard.audit_log.len() >= 10_000 {
        guard.audit_log.remove(0);
    }
    guard.audit_log.push(event);
}

fn next_token_handle(guard: &mut AuthInner) -> Result<u64> {
    let next = guard
        .next_token_handle
        .checked_add(1)
        .ok_or_else(|| VartaError::internal("token handle counter exhausted"))?;
    guard.next_token_handle = next;
    Ok(next)
}
