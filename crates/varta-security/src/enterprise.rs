//! Enterprise security primitives (P2 `M12`):
//! - Envelope encryption & online KEK rotation (`KeyHierarchy`, `WrappedDek`)
//! - Multi-tenancy & per-tenant quotas (`TenantManager`, `TenantQuota`)
//! - mTLS service identity mapping & OIDC JWT verification (`MtlsIdentityMap`, `OidcVerifier`)
//! - Row/field-level authorization, dynamic masking, and SHA-256 hash-chained audit logs.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use varta_types::{Result, Value, VartaError};

use crate::auth::Permission;
use crate::crypto::{AeadCipher, EncryptionKey, KEY_LEN, NONCE_LEN};

// ---------------------------------------------------------------------------
// 1. Envelope Encryption & Online Key Rotation (M12-01)
// ---------------------------------------------------------------------------

/// A 256-bit Data Encryption Key (DEK) wrapped under a versioned KEK (`XChaCha20-Poly1305`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappedDek {
    pub kek_version: u32,
    pub key_id: String,
    pub nonce: [u8; NONCE_LEN],
    pub ciphertext: Vec<u8>,
}

/// Two-tier KMS/envelope key hierarchy supporting online non-blocking KEK rotation.
#[derive(Debug)]
pub struct KeyHierarchy {
    active_version: u32,
    keks: BTreeMap<u32, EncryptionKey>,
}

impl KeyHierarchy {
    /// Initializes a hierarchy with `initial_kek` at `kek_version = 1`.
    pub fn new(initial_kek: EncryptionKey) -> Self {
        let mut keks = BTreeMap::new();
        keks.insert(1, initial_kek);
        Self {
            active_version: 1,
            keks,
        }
    }

    /// Returns the currently active KEK version.
    pub fn active_version(&self) -> u32 {
        self.active_version
    }

    /// Wraps `dek` under the active KEK, binding `(kek_version, key_id)` in AAD.
    pub fn wrap_dek(&self, key_id: &str, dek: &EncryptionKey) -> Result<WrappedDek> {
        let kek = self
            .keks
            .get(&self.active_version)
            .ok_or_else(|| VartaError::internal("active KEK missing from key hierarchy"))?;
        let aad = format!("varta-dek:v{}:{key_id}", self.active_version);
        let cipher = AeadCipher::new(kek);
        let (nonce, ciphertext) = cipher.seal(dek.as_bytes(), aad.as_bytes())?;
        Ok(WrappedDek {
            kek_version: self.active_version,
            key_id: key_id.to_string(),
            nonce,
            ciphertext,
        })
    }

    /// Unwraps a [`WrappedDek`] using the KEK version recorded in the envelope.
    pub fn unwrap_dek(&self, wrapped: &WrappedDek) -> Result<EncryptionKey> {
        let kek = self.keks.get(&wrapped.kek_version).ok_or_else(|| {
            VartaError::unauthenticated(format!(
                "KEK version {} is unavailable or retired",
                wrapped.kek_version
            ))
        })?;
        let aad = format!("varta-dek:v{}:{}", wrapped.kek_version, wrapped.key_id);
        let cipher = AeadCipher::new(kek);
        let raw = cipher.open(&wrapped.nonce, &wrapped.ciphertext, aad.as_bytes())?;
        if raw.len() != KEY_LEN {
            return Err(VartaError::corruption("unwrapped DEK has invalid length"));
        }
        let mut arr = [0u8; KEY_LEN];
        arr.copy_from_slice(&raw);
        Ok(EncryptionKey::from_bytes(arr))
    }

    /// Rotates the active KEK to `new_kek` (`active_version + 1`), re-wrapping all
    /// provided [`WrappedDek`]s online without touching underlying data blocks, and
    /// optionally retiring older KEK versions.
    pub fn rotate_kek(
        &mut self,
        new_kek: EncryptionKey,
        deks: &mut [WrappedDek],
        retire_old: bool,
    ) -> Result<u32> {
        let next_version = self.active_version.saturating_add(1);
        self.keks.insert(next_version, new_kek);

        let mut rewrapped = Vec::with_capacity(deks.len());
        for d in deks.iter() {
            let plain_dek = self.unwrap_dek(d)?;
            let new_kek_ref = self
                .keks
                .get(&next_version)
                .ok_or_else(|| VartaError::internal("new KEK missing"))?;
            let aad = format!("varta-dek:v{next_version}:{}", d.key_id);
            let (nonce, ciphertext) =
                AeadCipher::new(new_kek_ref).seal(plain_dek.as_bytes(), aad.as_bytes())?;
            rewrapped.push(WrappedDek {
                kek_version: next_version,
                key_id: d.key_id.clone(),
                nonce,
                ciphertext,
            });
        }
        for (dst, src) in deks.iter_mut().zip(rewrapped) {
            *dst = src;
        }

        self.active_version = next_version;
        if retire_old {
            self.keks.retain(|v, _| *v == next_version);
        }
        Ok(next_version)
    }
}

// ---------------------------------------------------------------------------
// 2. Multi-Tenancy & Per-Tenant Resource Quotas (M12-02)
// ---------------------------------------------------------------------------

/// Per-tenant resource limits (`M12-02`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TenantQuota {
    pub max_collections: usize,
    pub max_storage_bytes: u64,
    pub max_concurrent_queries: usize,
}

impl Default for TenantQuota {
    fn default() -> Self {
        Self {
            max_collections: 128,
            max_storage_bytes: 10 * 1024 * 1024 * 1024, // 10 GiB
            max_concurrent_queries: 64,
        }
    }
}

/// Live resource usage counters for a tenant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TenantUsage {
    pub collections: usize,
    pub storage_bytes: u64,
    pub active_queries: usize,
}

#[derive(Debug)]
struct TenantEntry {
    quota: TenantQuota,
    usage: TenantUsage,
}

/// Manages tenant registration, isolation checks, and per-tenant resource quotas.
#[derive(Debug, Default)]
pub struct TenantManager {
    tenants: Arc<Mutex<HashMap<String, TenantEntry>>>,
}

impl TenantManager {
    /// Creates an empty [`TenantManager`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or updates a tenant with its [`TenantQuota`].
    pub fn register_tenant(&self, tenant_id: impl Into<String>, quota: TenantQuota) -> Result<()> {
        let mut guard = self
            .tenants
            .lock()
            .map_err(|_| VartaError::internal("tenant manager lock poisoned"))?;
        let id = tenant_id.into();
        guard
            .entry(id)
            .and_modify(|e| e.quota = quota)
            .or_insert_with(|| TenantEntry {
                quota,
                usage: TenantUsage::default(),
            });
        Ok(())
    }

    /// Enforces strict tenant isolation (cross-tenant access requires `is_global_admin`).
    pub fn authorize_tenant_access(
        actor_tenant: &str,
        resource_tenant: &str,
        is_global_admin: bool,
    ) -> Result<()> {
        if is_global_admin || actor_tenant == resource_tenant {
            return Ok(());
        }
        Err(VartaError::forbidden(format!(
            "cross-tenant access denied ('{actor_tenant}' -> '{resource_tenant}')"
        )))
    }

    /// Reserves a collection slot against the tenant's `max_collections` quota.
    pub fn reserve_collection(&self, tenant_id: &str) -> Result<()> {
        let mut guard = self
            .tenants
            .lock()
            .map_err(|_| VartaError::internal("tenant manager lock poisoned"))?;
        let entry = guard
            .get_mut(tenant_id)
            .ok_or_else(|| VartaError::not_found(format!("tenant '{tenant_id}' not found")))?;
        if entry.usage.collections >= entry.quota.max_collections {
            return Err(VartaError::resource_limit(format!(
                "tenant '{tenant_id}' exceeded max_collections ({})",
                entry.quota.max_collections
            )));
        }
        entry.usage.collections += 1;
        Ok(())
    }

    /// Reserves `bytes` against the tenant's `max_storage_bytes` quota.
    pub fn reserve_storage(&self, tenant_id: &str, bytes: u64) -> Result<()> {
        let mut guard = self
            .tenants
            .lock()
            .map_err(|_| VartaError::internal("tenant manager lock poisoned"))?;
        let entry = guard
            .get_mut(tenant_id)
            .ok_or_else(|| VartaError::not_found(format!("tenant '{tenant_id}' not found")))?;
        let next = entry.usage.storage_bytes.saturating_add(bytes);
        if next > entry.quota.max_storage_bytes {
            return Err(VartaError::resource_limit(format!(
                "tenant '{tenant_id}' exceeded max_storage_bytes ({})",
                entry.quota.max_storage_bytes
            )));
        }
        entry.usage.storage_bytes = next;
        Ok(())
    }

    /// Acquires a concurrent query slot for `tenant_id`, releasing it on drop.
    pub fn acquire_query_slot(&self, tenant_id: &str) -> Result<TenantQueryGuard> {
        let mut guard = self
            .tenants
            .lock()
            .map_err(|_| VartaError::internal("tenant manager lock poisoned"))?;
        let entry = guard
            .get_mut(tenant_id)
            .ok_or_else(|| VartaError::not_found(format!("tenant '{tenant_id}' not found")))?;
        if entry.usage.active_queries >= entry.quota.max_concurrent_queries {
            return Err(VartaError::resource_limit(format!(
                "tenant '{tenant_id}' exceeded max_concurrent_queries ({})",
                entry.quota.max_concurrent_queries
            )));
        }
        entry.usage.active_queries += 1;
        Ok(TenantQueryGuard {
            tenant_id: tenant_id.to_string(),
            tenants: Arc::clone(&self.tenants),
        })
    }

    /// Returns current [`TenantUsage`] for `tenant_id`.
    pub fn usage(&self, tenant_id: &str) -> Result<TenantUsage> {
        let guard = self
            .tenants
            .lock()
            .map_err(|_| VartaError::internal("tenant manager lock poisoned"))?;
        guard
            .get(tenant_id)
            .map(|e| e.usage)
            .ok_or_else(|| VartaError::not_found(format!("tenant '{tenant_id}' not found")))
    }

    /// Returns a deterministic snapshot of all registered tenant quotas (`ADR-0039`).
    pub fn snapshot_quotas(&self) -> Result<BTreeMap<String, TenantQuota>> {
        let guard = self
            .tenants
            .lock()
            .map_err(|_| VartaError::internal("tenant manager lock poisoned"))?;
        Ok(guard.iter().map(|(k, v)| (k.clone(), v.quota)).collect())
    }
}

/// RAII guard releasing a tenant's active query slot on drop.
#[derive(Debug)]
pub struct TenantQueryGuard {
    tenant_id: String,
    tenants: Arc<Mutex<HashMap<String, TenantEntry>>>,
}

impl Drop for TenantQueryGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.tenants.lock() {
            if let Some(entry) = guard.get_mut(&self.tenant_id) {
                entry.usage.active_queries = entry.usage.active_queries.saturating_sub(1);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 3. mTLS Service Identities & OIDC Token Verification (M12-03)
// ---------------------------------------------------------------------------

/// Service identity bound to a verified mTLS client certificate subject/SAN (`M12-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MtlsServiceIdentity {
    pub username: String,
    pub tenant_id: String,
    pub grants: BTreeMap<String, BTreeSet<Permission>>,
}

/// Registry mapping verified mTLS client certificate subjects to VartaDB identities.
#[derive(Debug, Default)]
pub struct MtlsIdentityMap {
    subjects: HashMap<String, MtlsServiceIdentity>,
}

impl MtlsIdentityMap {
    /// Creates an empty [`MtlsIdentityMap`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a client certificate subject/SAN -> service identity mapping.
    pub fn register(&mut self, subject_cn: impl Into<String>, identity: MtlsServiceIdentity) {
        self.subjects.insert(subject_cn.into(), identity);
    }

    /// Resolves a verified client certificate subject, failing closed if unknown.
    pub fn resolve(&self, subject_cn: &str) -> Result<&MtlsServiceIdentity> {
        self.subjects.get(subject_cn).ok_or_else(|| {
            VartaError::unauthenticated(format!("unrecognized mTLS service subject '{subject_cn}'"))
        })
    }
}

/// OIDC token verifier configuration (`M12-03`).
#[derive(Clone)]
pub struct OidcConfig {
    pub issuer: String,
    pub audience: String,
    pub hmac_secret: EncryptionKey,
}

impl std::fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcConfig")
            .field("issuer", &self.issuer)
            .field("audience", &self.audience)
            .field("hmac_secret", &"[REDACTED]")
            .finish()
    }
}

/// Verified OIDC JWT claims.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OidcClaims {
    pub sub: String,
    pub iss: String,
    pub aud: String,
    pub exp: u64,
    pub tenant_id: String,
    #[serde(default)]
    pub roles: Vec<String>,
}

/// Verifies HS256 OIDC JWT bearer tokens against configured issuer, audience, and expiry.
#[derive(Debug, Clone)]
pub struct OidcVerifier {
    config: OidcConfig,
}

impl OidcVerifier {
    /// Creates an [`OidcVerifier`].
    pub fn new(config: OidcConfig) -> Self {
        Self { config }
    }

    /// Returns a reference to the underlying [`OidcConfig`] (secret redacted in `Debug`).
    pub fn config(&self) -> &OidcConfig {
        &self.config
    }

    /// Signs and encodes a compact HS256 JWT for testing and service-to-service flows.
    pub fn issue_hs256_token(&self, claims: &OidcClaims) -> Result<String> {
        let header_b64 = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let payload_json = serde_json::to_vec(claims)
            .map_err(|e| VartaError::internal(format!("OIDC claims encode error: {e}")))?;
        let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_json);
        let signing_input = format!("{header_b64}.{payload_b64}");
        let sig = hmac_sha256(self.config.hmac_secret.as_bytes(), signing_input.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig);
        Ok(format!("{signing_input}.{sig_b64}"))
    }

    /// Verifies JWT header (`alg == "HS256"`), HMAC-SHA256 signature, `iss`, `aud`, non-empty `sub`, and `exp > now_unix`.
    pub fn verify_token(&self, jwt: &str, now_unix: u64) -> Result<OidcClaims> {
        let mut parts = jwt.split('.');
        let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(VartaError::unauthenticated("malformed OIDC JWT"));
        };

        #[derive(Deserialize)]
        struct JwtHeader {
            alg: String,
        }
        let header_bytes = URL_SAFE_NO_PAD
            .decode(header_b64.as_bytes())
            .map_err(|_| VartaError::unauthenticated("invalid OIDC JWT header encoding"))?;
        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|_| VartaError::unauthenticated("invalid OIDC JWT header JSON"))?;
        if header.alg != "HS256" {
            return Err(VartaError::unauthenticated(format!(
                "unsupported OIDC JWT algorithm '{}'",
                header.alg
            )));
        }

        let signing_input = format!("{header_b64}.{payload_b64}");
        let expected_sig =
            hmac_sha256(self.config.hmac_secret.as_bytes(), signing_input.as_bytes());
        let actual_sig = URL_SAFE_NO_PAD
            .decode(sig_b64.as_bytes())
            .map_err(|_| VartaError::unauthenticated("invalid OIDC JWT signature encoding"))?;
        if actual_sig.len() != expected_sig.len() || !ct_eq(&actual_sig, &expected_sig) {
            return Err(VartaError::unauthenticated("invalid OIDC JWT signature"));
        }

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_b64.as_bytes())
            .map_err(|_| VartaError::unauthenticated("invalid OIDC JWT payload encoding"))?;
        let claims: OidcClaims = serde_json::from_slice(&payload_bytes)
            .map_err(|_| VartaError::unauthenticated("invalid OIDC JWT claims JSON"))?;

        if claims.iss != self.config.issuer || claims.aud != self.config.audience {
            return Err(VartaError::unauthenticated(
                "OIDC token issuer or audience mismatch",
            ));
        }
        if claims.sub.trim().is_empty() {
            return Err(VartaError::unauthenticated("OIDC token missing subject"));
        }
        if claims.exp <= now_unix {
            return Err(VartaError::unauthenticated("OIDC token expired"));
        }
        Ok(claims)
    }
}

// ---------------------------------------------------------------------------
// 4. Row/Field Authorization, Dynamic Masking & Chained Audit Log (M12-04)
// ---------------------------------------------------------------------------

/// Dynamic field masking strategy (`M12-04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskRule {
    /// Replaces field value with `"[REDACTED]"`.
    Redact,
    /// Masks local-part of an email (`"a***@domain.com"`).
    PartialEmail,
    /// Replaces field value with `Value::Null`.
    Nullify,
}

impl MaskRule {
    /// Applies the masking rule to `val`.
    pub fn apply(self, val: &Value) -> Value {
        match self {
            MaskRule::Redact => Value::String("[REDACTED]".to_string()),
            MaskRule::Nullify => Value::Null,
            MaskRule::PartialEmail => match val {
                Value::String(s) => match s.split_once('@') {
                    Some((local, domain)) => {
                        let first = local.chars().next().unwrap_or('*');
                        Value::String(format!("{first}***@{domain}"))
                    }
                    None => Value::String("[REDACTED]".to_string()),
                },
                _ => Value::String("[REDACTED]".to_string()),
            },
        }
    }
}

/// Row-level predicate and field-level masking policy (`M12-04`).
#[derive(Debug, Clone, Default)]
pub struct RowFieldPolicy {
    /// Optional row-ownership field: when set, non-exempt actors only see rows where
    /// `row[owner_field] == actor`.
    pub owner_field: Option<String>,
    /// Roles exempt from row filtering (e.g. `["admin", "auditor"]`).
    pub row_exempt_roles: BTreeSet<String>,
    /// Per-field masking rules keyed by field name: `(exempt_roles, MaskRule)`.
    pub field_masks: BTreeMap<String, (BTreeSet<String>, MaskRule)>,
}

impl RowFieldPolicy {
    /// Rejects predicate/sort/group references to masked fields for non-exempt roles (`S05`).
    pub fn authorize_predicate_field(
        &self,
        field: &str,
        actor_roles: &BTreeSet<String>,
    ) -> Result<()> {
        let mut candidates = vec![field];
        for seg in field.split('.') {
            if !seg.is_empty() && !candidates.contains(&seg) {
                candidates.push(seg);
            }
        }
        for cand in candidates {
            if let Some((exempt_roles, _rule)) = self.field_masks.get(cand) {
                let exempt = actor_roles.iter().any(|r| exempt_roles.contains(r));
                if !exempt {
                    return Err(VartaError::forbidden(format!(
                        "predicate or sort on masked field '{field}' is forbidden"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Evaluates row visibility for `(actor, actor_roles)` and applies dynamic masking in-place.
    /// Returns `false` if the row must be hidden from `actor`.
    pub fn apply_to_row(
        &self,
        row: &mut BTreeMap<String, Value>,
        actor: &str,
        actor_roles: &BTreeSet<String>,
    ) -> bool {
        if let Some(ref owner_col) = self.owner_field {
            let exempt = actor_roles
                .iter()
                .any(|r| self.row_exempt_roles.contains(r));
            if !exempt {
                let is_owner = row
                    .get(owner_col)
                    .is_some_and(|v| matches!(v, Value::String(s) if s == actor));
                if !is_owner {
                    return false;
                }
            }
        }

        for (field, (exempt_roles, rule)) in &self.field_masks {
            let exempt = actor_roles.iter().any(|r| exempt_roles.contains(r));
            if !exempt {
                if let Some(val) = row.get_mut(field) {
                    *val = rule.apply(val);
                }
            }
        }
        true
    }
}

/// Tamper-evident hash-chained audit entry (`M12-04`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainedAuditEntry {
    pub seq: u64,
    pub actor: String,
    pub tenant_id: String,
    pub action: String,
    pub target: Option<String>,
    pub decision: String,
    pub request_id: String,
    pub outcome: String,
    pub prev_hash: [u8; 32],
    pub event_hash: [u8; 32],
}

/// Default maximum retained in-memory audit entries per [`ChainedAuditLog`].
pub const DEFAULT_MAX_AUDIT_ENTRIES: usize = 16_384;
/// Default maximum retained in-memory audit bytes per [`ChainedAuditLog`] (16 MiB).
pub const DEFAULT_MAX_AUDIT_BYTES: usize = 16 * 1024 * 1024;
/// Default maximum bytes per rotated durable audit segment (8 MiB).
pub const DEFAULT_MAX_AUDIT_SEGMENT_BYTES: usize = 8 * 1024 * 1024;
/// Default maximum number of retained durable audit segments.
pub const DEFAULT_MAX_AUDIT_SEGMENTS: usize = 16;

/// Retention durability mode for [`ChainedAuditLog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuditDurabilityMode {
    /// Ephemeral bounded in-memory ring buffer (no disk spillover).
    #[default]
    MemoryBounded,
    /// Bounded in-memory ring buffer backed by rotated durable audit segments on disk.
    DurableSegments,
}

/// Fsync policy for durable audit segment writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuditSyncPolicy {
    /// `sync_data()` on every appended audit entry.
    SyncEveryEvent,
    /// `sync_data()` on admin/policy/mutation/deny events; buffered flush on high-volume reads.
    #[default]
    SyncWritesAndSecurity,
    /// Buffered writes flushed on rotation, explicit flush, or drop.
    Buffered,
}

/// Configuration for [`ChainedAuditLog`] (`OD-118`, `ADR-0016`).
#[derive(Debug, Clone)]
pub struct AuditConfig {
    pub max_in_memory_entries: usize,
    pub max_in_memory_bytes: usize,
    pub durability: AuditDurabilityMode,
    pub segment_dir: Option<PathBuf>,
    pub encryption_key: Option<EncryptionKey>,
    pub max_segment_bytes: usize,
    pub max_retained_segments: usize,
    pub sync_policy: AuditSyncPolicy,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            max_in_memory_entries: DEFAULT_MAX_AUDIT_ENTRIES,
            max_in_memory_bytes: DEFAULT_MAX_AUDIT_BYTES,
            durability: AuditDurabilityMode::MemoryBounded,
            segment_dir: None,
            encryption_key: None,
            max_segment_bytes: DEFAULT_MAX_AUDIT_SEGMENT_BYTES,
            max_retained_segments: DEFAULT_MAX_AUDIT_SEGMENTS,
            sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
        }
    }
}

/// Observable queue, retention, and durability telemetry for [`ChainedAuditLog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditStats {
    pub queue_entries: usize,
    pub queue_bytes: usize,
    pub durable_written_seq: u64,
    pub last_seq: u64,
    pub evicted_in_memory_entries: u64,
    pub earliest_retained_seq: u64,
    pub earliest_durable_seq: u64,
    pub retained_segments: usize,
    pub durable_bytes_on_disk: u64,
}

fn audit_io_err(e: std::io::Error) -> VartaError {
    if e.kind() == std::io::ErrorKind::InvalidData {
        VartaError::corruption(format!("corrupt audit segment data: {e}"))
    } else {
        VartaError::internal(format!("audit segment I/O failed: {e}"))
    }
}

/// Decodes raw audit segment bytes (`audit_<seq>.seg`) using the production line decoder (`KL-03`).
pub fn decode_audit_segment_bytes(
    data: &[u8],
    encryption_key: Option<&EncryptionKey>,
) -> Result<Vec<ChainedAuditEntry>> {
    let cipher = encryption_key.map(AeadCipher::new);
    DurableAuditWriter::read_segment_entries_reader(std::io::Cursor::new(data), cipher.as_ref())
}

fn estimate_audit_entry_bytes(e: &ChainedAuditEntry) -> usize {
    std::mem::size_of::<ChainedAuditEntry>()
        + e.actor.len()
        + e.tenant_id.len()
        + e.action.len()
        + e.target.as_ref().map_or(0, String::len)
        + e.decision.len()
        + e.request_id.len()
        + e.outcome.len()
}

struct DurableAuditWriter {
    dir: PathBuf,
    cipher: Option<AeadCipher>,
    max_segment_bytes: usize,
    max_retained_segments: usize,
    sync_policy: AuditSyncPolicy,
    current_seg_idx: u64,
    current_seg_bytes: usize,
    writer: BufWriter<File>,
    segments: VecDeque<(u64, PathBuf, u64)>, // (seg_idx, path, first_seq)
    inject_write_failure: bool,
}

impl std::fmt::Debug for DurableAuditWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableAuditWriter")
            .field("dir", &self.dir)
            .field("current_seg_idx", &self.current_seg_idx)
            .field("current_seg_bytes", &self.current_seg_bytes)
            .field("segments_len", &self.segments.len())
            .finish()
    }
}

impl DurableAuditWriter {
    fn segment_path(dir: &Path, seg_idx: u64) -> PathBuf {
        dir.join(format!("audit_{seg_idx:06}.seg"))
    }

    fn list_segment_files(dir: &Path) -> Result<Vec<(u64, PathBuf)>> {
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).map_err(audit_io_err)? {
            let p = entry.map_err(audit_io_err)?.path();
            if !p.is_file() {
                continue;
            }
            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                if let Some(rest) = name
                    .strip_prefix("audit_")
                    .and_then(|s| s.strip_suffix(".seg"))
                {
                    if let Ok(idx) = rest.parse::<u64>() {
                        out.push((idx, p));
                    }
                }
            }
        }
        out.sort_by_key(|(idx, _)| *idx);
        Ok(out)
    }

    fn decode_line(line: &str, cipher: Option<&AeadCipher>) -> Result<ChainedAuditEntry> {
        let trimmed = line.trim();
        if let Some(c) = cipher {
            let raw = URL_SAFE_NO_PAD
                .decode(trimmed)
                .map_err(|e| VartaError::corruption(format!("corrupt audit cipher b64: {e}")))?;
            if raw.len() < NONCE_LEN {
                return Err(VartaError::corruption("truncated audit ciphertext"));
            }
            let nonce: &[u8; NONCE_LEN] = raw[..NONCE_LEN]
                .try_into()
                .map_err(|_| VartaError::corruption("invalid audit nonce"))?;
            let pt = c
                .open(nonce, &raw[NONCE_LEN..], b"varta-audit-v1")
                .map_err(|e| {
                    VartaError::corruption(format!("audit AEAD verification failed: {e}"))
                })?;
            serde_json::from_slice(&pt)
                .map_err(|e| VartaError::corruption(format!("corrupt audit entry json: {e}")))
        } else {
            serde_json::from_str(trimmed)
                .map_err(|e| VartaError::corruption(format!("corrupt audit entry json: {e}")))
        }
    }

    fn read_segment_entries_reader<R: std::io::Read>(
        reader: R,
        cipher: Option<&AeadCipher>,
    ) -> Result<Vec<ChainedAuditEntry>> {
        let reader = BufReader::new(reader);
        let mut out = Vec::new();
        for line_res in reader.lines() {
            let line = line_res.map_err(audit_io_err)?;
            if line.trim().is_empty() {
                continue;
            }
            out.push(Self::decode_line(&line, cipher)?);
        }
        Ok(out)
    }

    fn read_segment_entries(
        path: &Path,
        cipher: Option<&AeadCipher>,
    ) -> Result<Vec<ChainedAuditEntry>> {
        let file = File::open(path).map_err(audit_io_err)?;
        Self::read_segment_entries_reader(file, cipher)
    }

    fn encode_entry(&self, entry: &ChainedAuditEntry) -> Result<String> {
        if let Some(ref c) = self.cipher {
            let pt = serde_json::to_vec(entry)
                .map_err(|e| VartaError::internal(format!("audit serialize failed: {e}")))?;
            let (nonce, ct) = c.seal(&pt, b"varta-audit-v1")?;
            let mut combined = Vec::with_capacity(NONCE_LEN + ct.len());
            combined.extend_from_slice(&nonce);
            combined.extend_from_slice(&ct);
            Ok(URL_SAFE_NO_PAD.encode(combined))
        } else {
            serde_json::to_string(entry)
                .map_err(|e| VartaError::internal(format!("audit serialize failed: {e}")))
        }
    }

    fn append_entry(&mut self, entry: &ChainedAuditEntry) -> Result<()> {
        if self.inject_write_failure {
            return Err(VartaError::internal(
                "simulated audit segment write failure (disk full)",
            ));
        }
        let encoded = self.encode_entry(entry)?;
        let line_bytes = encoded.len() + 1;
        if self.current_seg_bytes > 0
            && self.current_seg_bytes + line_bytes > self.max_segment_bytes
        {
            self.writer.flush().map_err(audit_io_err)?;
            let _ = self.writer.get_ref().sync_data();
            self.current_seg_idx = self.current_seg_idx.saturating_add(1);
            let next_path = Self::segment_path(&self.dir, self.current_seg_idx);
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&next_path)
                .map_err(audit_io_err)?;
            self.writer = BufWriter::new(file);
            self.current_seg_bytes = 0;
            self.segments
                .push_back((self.current_seg_idx, next_path, entry.seq));
            while self.segments.len() > self.max_retained_segments {
                if let Some((_, old_path, _)) = self.segments.pop_front() {
                    let _ = fs::remove_file(old_path);
                }
            }
        }
        if let Some(last) = self.segments.back_mut() {
            if last.2 == 0 {
                last.2 = entry.seq;
            }
        }
        writeln!(self.writer, "{encoded}").map_err(audit_io_err)?;
        self.current_seg_bytes += line_bytes;
        let must_sync = match self.sync_policy {
            AuditSyncPolicy::SyncEveryEvent => true,
            AuditSyncPolicy::SyncWritesAndSecurity => {
                entry.decision != "allow" || entry.action != "query"
            }
            AuditSyncPolicy::Buffered => false,
        };
        if must_sync {
            self.writer.flush().map_err(audit_io_err)?;
            self.writer.get_ref().sync_data().map_err(audit_io_err)?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.writer.flush().map_err(audit_io_err)?;
        self.writer.get_ref().sync_data().map_err(audit_io_err)?;
        Ok(())
    }
}

#[derive(Debug)]
struct AuditLogState {
    entries: VecDeque<ChainedAuditEntry>,
    in_memory_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    anchor_seq: u64,
    anchor_prev_hash: [u8; 32],
    last_seq: u64,
    last_hash: [u8; 32],
    durable_written_seq: u64,
    evicted_in_memory_entries: u64,
    earliest_durable_seq: u64,
    durable: Option<DurableAuditWriter>,
}

impl Default for AuditLogState {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            in_memory_bytes: 0,
            max_entries: DEFAULT_MAX_AUDIT_ENTRIES,
            max_bytes: DEFAULT_MAX_AUDIT_BYTES,
            anchor_seq: 0,
            anchor_prev_hash: [0u8; 32],
            last_seq: 0,
            last_hash: [0u8; 32],
            durable_written_seq: 0,
            evicted_in_memory_entries: 0,
            earliest_durable_seq: 0,
            durable: None,
        }
    }
}

/// Append-only SHA-256 hash-chained audit log (`M12-04`, `OD-118`) with dual entry/byte bounds
/// and optional durable encrypted segment spillover.
#[derive(Debug, Default)]
pub struct ChainedAuditLog {
    state: Mutex<AuditLogState>,
}

impl ChainedAuditLog {
    /// Creates an empty ephemeral [`ChainedAuditLog`] with default dual bounds.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`ChainedAuditLog`] retaining at most `max_entries` recent entries in memory.
    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            state: Mutex::new(AuditLogState {
                max_entries: max_entries.max(1),
                ..AuditLogState::default()
            }),
        }
    }

    /// Opens or creates a [`ChainedAuditLog`] from [`AuditConfig`], recovering & verifying
    /// any existing durable audit segments (`ErrorCode::Corruption` on tamper).
    pub fn open(cfg: AuditConfig) -> Result<Self> {
        let mut state = AuditLogState {
            max_entries: cfg.max_in_memory_entries.max(1),
            max_bytes: cfg.max_in_memory_bytes.max(512),
            ..AuditLogState::default()
        };
        if cfg.durability == AuditDurabilityMode::DurableSegments {
            let dir = cfg.segment_dir.ok_or_else(|| {
                VartaError::invalid_query("DurableSegments audit mode requires segment_dir")
            })?;
            fs::create_dir_all(&dir).map_err(audit_io_err)?;
            let cipher = cfg.encryption_key.as_ref().map(AeadCipher::new);
            let files = DurableAuditWriter::list_segment_files(&dir)?;
            let mut segments = VecDeque::new();
            let mut expected_prev: Option<[u8; 32]> = None;
            let mut expected_seq: Option<u64> = None;

            for (seg_idx, path) in &files {
                let seg_entries = DurableAuditWriter::read_segment_entries(path, cipher.as_ref())?;
                let first_seq = seg_entries.first().map_or(0, |e| e.seq);
                segments.push_back((*seg_idx, path.clone(), first_seq));
                for entry in seg_entries {
                    if let (Some(exp_s), Some(exp_p)) = (expected_seq, expected_prev) {
                        if entry.seq != exp_s || entry.prev_hash != exp_p {
                            return Err(VartaError::corruption(format!(
                                "durable audit chain linkage broken at seq {}",
                                entry.seq
                            )));
                        }
                    } else if entry.seq == 1 && entry.prev_hash != [0u8; 32] {
                        return Err(VartaError::corruption(
                            "durable audit genesis prev_hash must be zero",
                        ));
                    }
                    let computed = compute_audit_hash(&entry);
                    if entry.event_hash != computed {
                        return Err(VartaError::corruption(format!(
                            "durable audit entry tampered at seq {}",
                            entry.seq
                        )));
                    }
                    if state.earliest_durable_seq == 0 {
                        state.earliest_durable_seq = entry.seq;
                    }
                    expected_seq = Some(entry.seq.saturating_add(1));
                    expected_prev = Some(entry.event_hash);
                    state.last_seq = entry.seq;
                    state.last_hash = entry.event_hash;
                    state.durable_written_seq = entry.seq;
                    Self::push_ring(&mut state, entry);
                }
            }

            let next_seg_idx = segments
                .back()
                .map_or(1, |(idx, _, _)| idx.saturating_add(1));
            let active_path = DurableAuditWriter::segment_path(&dir, next_seg_idx);
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&active_path)
                .map_err(audit_io_err)?;
            segments.push_back((next_seg_idx, active_path, 0));
            while segments.len() > cfg.max_retained_segments.max(1) {
                if let Some((_, old_path, _)) = segments.pop_front() {
                    let _ = fs::remove_file(old_path);
                }
            }
            if let Some((_, _, first_s)) = segments.front() {
                if *first_s > 0 {
                    state.earliest_durable_seq = *first_s;
                }
            }
            state.durable = Some(DurableAuditWriter {
                dir,
                cipher,
                max_segment_bytes: cfg.max_segment_bytes.max(512),
                max_retained_segments: cfg.max_retained_segments.max(1),
                sync_policy: cfg.sync_policy,
                current_seg_idx: next_seg_idx,
                current_seg_bytes: 0,
                writer: BufWriter::new(file),
                segments,
                inject_write_failure: false,
            });
        }
        Ok(Self {
            state: Mutex::new(state),
        })
    }

    fn push_ring(state: &mut AuditLogState, entry: ChainedAuditEntry) {
        let entry_bytes = estimate_audit_entry_bytes(&entry);
        while !state.entries.is_empty()
            && (state.entries.len() >= state.max_entries
                || state.in_memory_bytes + entry_bytes > state.max_bytes)
        {
            if let Some(evicted) = state.entries.pop_front() {
                state.in_memory_bytes = state
                    .in_memory_bytes
                    .saturating_sub(estimate_audit_entry_bytes(&evicted));
                state.anchor_seq = evicted.seq;
                state.anchor_prev_hash = evicted.event_hash;
                state.evicted_in_memory_entries = state.evicted_in_memory_entries.saturating_add(1);
            }
        }
        state.in_memory_bytes = state.in_memory_bytes.saturating_add(entry_bytes);
        state.entries.push_back(entry);
    }

    /// Appends a new audit entry linked cryptographically to the previous entry's hash.
    /// When `DurableSegments` is configured, durable segment persistence is enforced before
    /// advancing the retained chain (returning `StorageError` on disk-full/write failure).
    #[allow(clippy::too_many_arguments)]
    pub fn append(
        &self,
        actor: impl Into<String>,
        tenant_id: impl Into<String>,
        action: impl Into<String>,
        target: Option<String>,
        decision: impl Into<String>,
        request_id: impl Into<String>,
        outcome: impl Into<String>,
    ) -> Result<ChainedAuditEntry> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("chained audit log lock poisoned"))?;
        let seq = guard.last_seq.saturating_add(1);
        let prev_hash = guard.last_hash;
        let mut entry = ChainedAuditEntry {
            seq,
            actor: actor.into(),
            tenant_id: tenant_id.into(),
            action: action.into(),
            target,
            decision: decision.into(),
            request_id: request_id.into(),
            outcome: outcome.into(),
            prev_hash,
            event_hash: [0u8; 32],
        };
        entry.event_hash = compute_audit_hash(&entry);
        let first_s_opt = if let Some(ref mut durable) = guard.durable {
            durable.append_entry(&entry)?;
            Some(durable.segments.front().map_or(0, |s| s.2))
        } else {
            None
        };
        if let Some(first_s) = first_s_opt {
            guard.durable_written_seq = entry.seq;
            if guard.earliest_durable_seq == 0 {
                guard.earliest_durable_seq = entry.seq;
            } else if first_s > 0 {
                guard.earliest_durable_seq = first_s;
            }
        }
        guard.last_seq = seq;
        guard.last_hash = entry.event_hash;
        Self::push_ring(&mut guard, entry.clone());
        Ok(entry)
    }

    /// Flushes any buffered durable audit writes to disk.
    pub fn flush(&self) -> Result<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("chained audit log lock poisoned"))?;
        if let Some(ref mut durable) = guard.durable {
            durable.flush()?;
        }
        Ok(())
    }

    /// Returns a snapshot of all retained in-memory entries.
    pub fn entries(&self) -> Result<Vec<ChainedAuditEntry>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("chained audit log lock poisoned"))?;
        Ok(guard.entries.iter().cloned().collect())
    }

    /// Retrieves historical entries strictly after `after_seq` from durable segments + memory.
    pub fn historical_entries(
        &self,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<ChainedAuditEntry>> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("chained audit log lock poisoned"))?;
        let mut out = Vec::new();
        if let Some(ref mut durable) = guard.durable {
            let _ = durable.flush();
            let seg_paths: Vec<PathBuf> =
                durable.segments.iter().map(|(_, p, _)| p.clone()).collect();
            let cipher = durable.cipher.as_ref();
            for p in seg_paths {
                for e in DurableAuditWriter::read_segment_entries(&p, cipher)? {
                    if e.seq > after_seq {
                        out.push(e);
                        if out.len() >= limit {
                            return Ok(out);
                        }
                    }
                }
            }
            return Ok(out);
        }
        for e in guard.entries.iter() {
            if e.seq > after_seq {
                out.push(e.clone());
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Returns observable queue, retention, and durability telemetry.
    pub fn stats(&self) -> Result<AuditStats> {
        let guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("chained audit log lock poisoned"))?;
        let earliest_retained_seq = guard.entries.front().map_or(0, |e| e.seq);
        let (retained_segments, durable_bytes_on_disk) = match guard.durable {
            Some(ref d) => {
                let bytes = d
                    .segments
                    .iter()
                    .filter_map(|(_, p, _)| fs::metadata(p).ok().map(|m| m.len()))
                    .sum();
                (d.segments.len(), bytes)
            }
            None => (0, 0),
        };
        Ok(AuditStats {
            queue_entries: guard.entries.len(),
            queue_bytes: guard.in_memory_bytes,
            durable_written_seq: guard.durable_written_seq,
            last_seq: guard.last_seq,
            evicted_in_memory_entries: guard.evicted_in_memory_entries,
            earliest_retained_seq,
            earliest_durable_seq: guard.earliest_durable_seq,
            retained_segments,
            durable_bytes_on_disk,
        })
    }

    /// Verifies the cryptographic hash chain across the retained in-memory suffix
    /// (`ErrorCode::Corruption` on tamper). Does not claim verification of evicted history.
    pub fn verify_chain(&self) -> Result<()> {
        let guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("chained audit log lock poisoned"))?;
        let mut expected_prev = guard.anchor_prev_hash;
        for (idx, entry) in guard.entries.iter().enumerate() {
            if entry.seq != guard.anchor_seq + (idx as u64) + 1 || entry.prev_hash != expected_prev
            {
                return Err(VartaError::corruption(format!(
                    "audit chain linkage broken at seq {}",
                    entry.seq
                )));
            }
            let expected_hash = compute_audit_hash(entry);
            if entry.event_hash != expected_hash {
                return Err(VartaError::corruption(format!(
                    "audit entry tampered at seq {}",
                    entry.seq
                )));
            }
            expected_prev = entry.event_hash;
        }
        Ok(())
    }

    /// Verifies the cryptographic hash chain across all retained durable segments on disk.
    pub fn verify_durable_chain(&self) -> Result<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| VartaError::internal("chained audit log lock poisoned"))?;
        let Some(ref mut durable) = guard.durable else {
            return Err(VartaError::invalid_query(
                "durable audit chain verification requires DurableSegments mode",
            ));
        };
        durable.flush()?;
        let seg_paths: Vec<PathBuf> = durable.segments.iter().map(|(_, p, _)| p.clone()).collect();
        let cipher = durable.cipher.as_ref();
        let mut expected_seq: Option<u64> = None;
        let mut expected_prev: Option<[u8; 32]> = None;
        for p in seg_paths {
            for entry in DurableAuditWriter::read_segment_entries(&p, cipher)? {
                if let (Some(exp_s), Some(exp_p)) = (expected_seq, expected_prev) {
                    if entry.seq != exp_s || entry.prev_hash != exp_p {
                        return Err(VartaError::corruption(format!(
                            "durable audit chain linkage broken at seq {}",
                            entry.seq
                        )));
                    }
                } else if entry.seq == 1 && entry.prev_hash != [0u8; 32] {
                    return Err(VartaError::corruption(
                        "durable audit genesis prev_hash must be zero",
                    ));
                }
                if entry.event_hash != compute_audit_hash(&entry) {
                    return Err(VartaError::corruption(format!(
                        "durable audit entry tampered at seq {}",
                        entry.seq
                    )));
                }
                expected_seq = Some(entry.seq.saturating_add(1));
                expected_prev = Some(entry.event_hash);
            }
        }
        Ok(())
    }

    /// Injects a disk-full / writer failure in tests.
    #[doc(hidden)]
    pub fn set_write_failure_for_test(&self, fail: bool) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some(ref mut d) = guard.durable {
                d.inject_write_failure = fail;
            }
        }
    }

    /// Replaces an entry in tests to simulate host-level tampering.
    #[doc(hidden)]
    pub fn tamper_for_test(&self, idx: usize, new_outcome: impl Into<String>) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some(e) = guard.entries.get_mut(idx) {
                e.outcome = new_outcome.into();
            }
        }
    }
}

fn compute_audit_hash(e: &ChainedAuditEntry) -> [u8; 32] {
    let mut buf = Vec::new();
    buf.extend_from_slice(&e.seq.to_le_bytes());
    buf.extend_from_slice(e.actor.as_bytes());
    buf.push(0);
    buf.extend_from_slice(e.tenant_id.as_bytes());
    buf.push(0);
    buf.extend_from_slice(e.action.as_bytes());
    buf.push(0);
    if let Some(ref t) = e.target {
        buf.extend_from_slice(t.as_bytes());
    }
    buf.push(0);
    buf.extend_from_slice(e.decision.as_bytes());
    buf.push(0);
    buf.extend_from_slice(e.request_id.as_bytes());
    buf.push(0);
    buf.extend_from_slice(e.outcome.as_bytes());
    buf.extend_from_slice(&e.prev_hash);
    sha256(&buf)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// Minimal pure-Rust FIPS 180-4 SHA-256 & RFC 2104 HMAC-SHA256
// ---------------------------------------------------------------------------

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        k_block[..32].copy_from_slice(&sha256(key));
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut o_pad = [0x5cu8; BLOCK];
    let mut i_pad = [0x36u8; BLOCK];
    for i in 0..BLOCK {
        o_pad[i] ^= k_block[i];
        i_pad[i] ^= k_block[i];
    }

    let mut inner = Vec::with_capacity(BLOCK + data.len());
    inner.extend_from_slice(&i_pad);
    inner.extend_from_slice(data);
    let inner_hash = sha256(&inner);

    let mut outer = Vec::with_capacity(BLOCK + 32);
    outer.extend_from_slice(&o_pad);
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

/// Computes lowercase hex SHA-256 digest of `data` without copying the full input buffer.
pub fn sha256_hex(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = sha256(data);
    let mut out = [0u8; 64];
    for (i, &b) in digest.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    // SAFETY-free UTF-8 conversion: all bytes are ASCII hex digits.
    String::from_utf8(out.to_vec()).unwrap_or_default()
}

/// Zero-copy streaming FIPS 180-4 SHA-256 (`#![forbid(unsafe_code)]`, zero full-buffer heap copies).
#[inline]
fn sha256_compress(h: &mut [u32; 8], chunk: &[u8]) {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut w = [0u32; 64];
    let (blocks, _) = chunk[..64].as_chunks::<4>();
    for (i, b) in blocks.iter().enumerate() {
        w[i] = u32::from_be_bytes(*b);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = hh
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }
    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);
    h[2] = h[2].wrapping_add(c);
    h[3] = h[3].wrapping_add(d);
    h[4] = h[4].wrapping_add(e);
    h[5] = h[5].wrapping_add(f);
    h[6] = h[6].wrapping_add(g);
    h[7] = h[7].wrapping_add(hh);
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let (full_blocks, rem) = data.as_chunks::<64>();
    for block in full_blocks {
        sha256_compress(&mut h, block);
    }

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total_tail = if rem.len() < 56 { 64 } else { 128 };
    tail[total_tail - 8..total_tail].copy_from_slice(&bit_len.to_be_bytes());
    sha256_compress(&mut h, &tail[..64]);
    if total_tail == 128 {
        sha256_compress(&mut h, &tail[64..128]);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}
