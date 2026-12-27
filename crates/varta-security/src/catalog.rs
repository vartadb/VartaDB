//! Encrypted persistent security catalog (`ADR-0027`, `ADR-0039`).
//!
//! `VDBSECC1` persists Argon2id password hashes, RBAC grants, and account enabled/disabled state.
//! `VDBSECC2` atomically persists the same user state together with tenancy mappings,
//! row/field policies, OIDC verifier configuration (with optional external-only secret omission),
//! OIDC role grants, and a reserved `tenant_quotas` extension slot inside a single
//! generation-fenced XChaCha20-Poly1305 AEAD envelope.
//!
//! Both `VDBSECC1` and `VDBSECC2` use 24-byte `XNonce` values (`NONCE_LEN = 24`); `ADR-0027`'s
//! prose mention of `nonce(12)` was a documentation typo reconciled in `ADR-0039`.
//! Active bearer tokens are intentionally excluded so restarts and restores fail closed on prior
//! sessions.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use varta_types::{Result, VartaError};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::auth::{Permission, Principal, SecurityConfig, SecurityManager, StoredUser};
use crate::crypto::{AeadCipher, EncryptionKey, KEY_LEN, NONCE_LEN};
use crate::enterprise::{MaskRule, OidcConfig, OidcVerifier, RowFieldPolicy, TenantQuota};

pub const SECURITY_CATALOG_MAGIC: &[u8; 8] = b"VDBSECC1";
pub const SECURITY_CATALOG_FORMAT_VERSION: u32 = 1;
pub const SECURITY_CATALOG_AAD: &[u8] = b"VDB_SEC_CATALOG:v1";

pub const SECURITY_CATALOG_V2_MAGIC: &[u8; 8] = b"VDBSECC2";
pub const SECURITY_CATALOG_V2_FORMAT_VERSION: u32 = 2;
pub const SECURITY_CATALOG_V2_AAD: &[u8] = b"VDB_SEC_CATALOG:v2";

pub const SECURITY_CATALOG_V1_MARKER_BYTES: &[u8] = b"VDBSECC1_INITIALIZED\n";
pub const SECURITY_CATALOG_V2_MARKER_BYTES: &[u8] = b"VDBSECC2_INITIALIZED\n";

/// Maximum serialized plaintext size for a `VDBSECC2` envelope (16 MiB).
pub const MAX_SECURITY_CATALOG_PLAINTEXT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum allowed entries in each top-level `VDBSECC2` map.
pub const MAX_SECURITY_CATALOG_MAP_ENTRIES: usize = 100_000;
/// Maximum allowed roles assigned to a single user in `VDBSECC2`.
pub const MAX_SECURITY_CATALOG_ROLES_PER_USER: usize = 256;
/// Maximum allowed field masks on a single collection policy in `VDBSECC2`.
pub const MAX_SECURITY_CATALOG_MASKS_PER_POLICY: usize = 1_024;
/// Maximum allowed OIDC role mappings in `VDBSECC2`.
pub const MAX_SECURITY_CATALOG_OIDC_ROLES: usize = 4_096;

const MAX_SECURITY_CATALOG_MARKER_BYTES: u64 = 1_024;
const ENVELOPE_OVERHEAD_BYTES: u64 = 8 + 4 + (NONCE_LEN as u64) + 16;

/// Zeroizing string wrapper that redacts `Debug` output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(transparent)]
pub struct ZeroizingString(String);

impl ZeroizingString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ZeroizingString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\"[REDACTED]\"")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogUserEntry {
    pub principal: Principal,
    /// Argon2id PHC string; plaintext passwords are never stored.
    pub password_hash: String,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityCatalogSnapshot {
    pub format_version: u32,
    pub generation: u64,
    pub users: BTreeMap<String, CatalogUserEntry>,
}

/// Persisted representation of [`MaskRule`] with strict snake_case encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedMaskRule {
    Redact,
    PartialEmail,
    Nullify,
}

impl From<MaskRule> for PersistedMaskRule {
    fn from(value: MaskRule) -> Self {
        match value {
            MaskRule::Redact => Self::Redact,
            MaskRule::PartialEmail => Self::PartialEmail,
            MaskRule::Nullify => Self::Nullify,
        }
    }
}

impl From<PersistedMaskRule> for MaskRule {
    fn from(value: PersistedMaskRule) -> Self {
        match value {
            PersistedMaskRule::Redact => Self::Redact,
            PersistedMaskRule::PartialEmail => Self::PartialEmail,
            PersistedMaskRule::Nullify => Self::Nullify,
        }
    }
}

/// Persisted per-field masking entry (`exempt_roles` + `rule`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedFieldMask {
    pub exempt_roles: BTreeSet<String>,
    pub rule: PersistedMaskRule,
}

/// Canonical, strictly validated persistence schema for [`RowFieldPolicy`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedRowFieldPolicy {
    pub owner_field: Option<String>,
    pub row_exempt_roles: BTreeSet<String>,
    pub field_masks: BTreeMap<String, PersistedFieldMask>,
}

impl From<&RowFieldPolicy> for PersistedRowFieldPolicy {
    fn from(value: &RowFieldPolicy) -> Self {
        let field_masks = value
            .field_masks
            .iter()
            .map(|(field, (exempt_roles, rule))| {
                (
                    field.clone(),
                    PersistedFieldMask {
                        exempt_roles: exempt_roles.clone(),
                        rule: (*rule).into(),
                    },
                )
            })
            .collect();
        Self {
            owner_field: value.owner_field.clone(),
            row_exempt_roles: value.row_exempt_roles.clone(),
            field_masks,
        }
    }
}

impl From<PersistedRowFieldPolicy> for RowFieldPolicy {
    fn from(value: PersistedRowFieldPolicy) -> Self {
        let field_masks = value
            .field_masks
            .into_iter()
            .map(|(field, mask)| (field, (mask.exempt_roles, mask.rule.into())))
            .collect();
        Self {
            owner_field: value.owner_field,
            row_exempt_roles: value.row_exempt_roles,
            field_masks,
        }
    }
}

/// Persisted tenancy and role-assignment maps (`tenant_by_user`, `roles_by_user`,
/// `collection_tenants`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedTenancyState {
    pub tenant_by_user: BTreeMap<String, String>,
    pub roles_by_user: BTreeMap<String, BTreeSet<String>>,
    pub collection_tenants: BTreeMap<String, String>,
}

/// Reserved non-secret trust configuration slot for future JWKS/RS256/ES256 support.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedJwksTrustAnchor {
    pub jwks_uri: String,
    pub pinned_kids: BTreeSet<String>,
    pub allowed_algs: BTreeSet<String>,
    pub max_clock_skew_secs: u64,
}

/// Persisted OIDC configuration and role-to-RBAC grant matrix.
///
/// `hmac_secret_b64` is only stored inside the AEAD-sealed `VDBSECC2` envelope, zeroized on drop,
/// and redacted in `Debug`. When `None` (`oidc_secret_external_only`), reopen leaves OIDC disabled
/// until the secret is supplied externally.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedOidcState {
    pub issuer: String,
    pub audience: String,
    pub hmac_secret_b64: Option<ZeroizingString>,
    #[serde(default)]
    pub jwks_trust_anchor: Option<PersistedJwksTrustAnchor>,
    pub role_grants: BTreeMap<String, BTreeMap<String, BTreeSet<Permission>>>,
}

impl fmt::Debug for PersistedOidcState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PersistedOidcState")
            .field("issuer", &self.issuer)
            .field("audience", &self.audience)
            .field(
                "hmac_secret_b64",
                &self.hmac_secret_b64.as_ref().map(|_| "[REDACTED]"),
            )
            .field("jwks_trust_anchor", &self.jwks_trust_anchor)
            .field("role_grants_count", &self.role_grants.len())
            .finish()
    }
}

/// Decoded OIDC runtime state: either an active verifier or pending `(issuer, audience)` metadata
/// when secret storage is external-only.
pub type ResolvedOidcVerifier = (Option<OidcVerifier>, Option<(String, String)>);

impl PersistedOidcState {
    /// Captures verifier metadata and role grants for persistence, optionally omitting the
    /// HMAC secret when `external_secret_only` is `true`.
    pub fn from_verifier(
        verifier: &OidcVerifier,
        role_grants: BTreeMap<String, BTreeMap<String, BTreeSet<Permission>>>,
        external_secret_only: bool,
    ) -> Self {
        let cfg = verifier.config();
        let hmac_secret_b64 = if external_secret_only {
            None
        } else {
            Some(ZeroizingString::new(
                BASE64_STANDARD.encode(cfg.hmac_secret.as_bytes()),
            ))
        };
        Self {
            issuer: cfg.issuer.clone(),
            audience: cfg.audience.clone(),
            hmac_secret_b64,
            jwks_trust_anchor: None,
            role_grants,
        }
    }

    /// Reconstructs an [`OidcVerifier`] if `hmac_secret_b64` is present, or returns pending
    /// `(issuer, audience)` metadata when secret storage is external-only.
    pub fn to_verifier(&self) -> Result<ResolvedOidcVerifier> {
        match &self.hmac_secret_b64 {
            Some(encoded) => {
                let decoded = decode_hmac_secret_b64(encoded)?;
                let mut key_bytes = [0u8; KEY_LEN];
                key_bytes.copy_from_slice(&decoded);
                let hmac_secret = EncryptionKey::from_bytes(key_bytes);
                key_bytes.zeroize();
                let verifier = OidcVerifier::new(OidcConfig {
                    issuer: self.issuer.clone(),
                    audience: self.audience.clone(),
                    hmac_secret,
                });
                Ok((Some(verifier), None))
            }
            None => Ok((None, Some((self.issuer.clone(), self.audience.clone())))),
        }
    }
}

/// Reserved extension schema for future persistent per-tenant quotas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedTenantQuota {
    pub max_collections: usize,
    pub max_storage_bytes: u64,
    pub max_concurrent_queries: usize,
}

impl From<TenantQuota> for PersistedTenantQuota {
    fn from(value: TenantQuota) -> Self {
        Self {
            max_collections: value.max_collections,
            max_storage_bytes: value.max_storage_bytes,
            max_concurrent_queries: value.max_concurrent_queries,
        }
    }
}

impl From<PersistedTenantQuota> for TenantQuota {
    fn from(value: PersistedTenantQuota) -> Self {
        Self {
            max_collections: value.max_collections,
            max_storage_bytes: value.max_storage_bytes,
            max_concurrent_queries: value.max_concurrent_queries,
        }
    }
}

/// Extended non-user security state persisted atomically inside `VDBSECC2`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecurityCatalogExtendedState {
    pub tenancy: PersistedTenancyState,
    pub row_policies: BTreeMap<String, PersistedRowFieldPolicy>,
    pub oidc: Option<PersistedOidcState>,
    pub tenant_quotas: BTreeMap<String, PersistedTenantQuota>,
}

impl SecurityCatalogExtendedState {
    /// Returns `true` if any tenancy, policy, OIDC, or quota entry is populated.
    pub fn has_any_state(&self) -> bool {
        !self.tenancy.tenant_by_user.is_empty()
            || !self.tenancy.roles_by_user.is_empty()
            || !self.tenancy.collection_tenants.is_empty()
            || !self.row_policies.is_empty()
            || self.oidc.is_some()
            || !self.tenant_quotas.is_empty()
    }
}

/// Canonical `VDBSECC2` plaintext JSON payload (`#[serde(deny_unknown_fields)]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityCatalogSnapshotV2 {
    pub format_version: u32,
    pub generation: u64,
    pub users: BTreeMap<String, CatalogUserEntry>,
    pub tenancy: PersistedTenancyState,
    pub row_policies: BTreeMap<String, PersistedRowFieldPolicy>,
    pub oidc: Option<PersistedOidcState>,
    #[serde(default)]
    pub tenant_quotas: BTreeMap<String, PersistedTenantQuota>,
}

/// Result of loading either a legacy `VDBSECC1` or current `VDBSECC2` encrypted catalog.
#[derive(Debug)]
pub struct LoadedSecurityCatalog {
    pub format_version: u32,
    pub generation: u64,
    pub manager: SecurityManager,
    pub extended: SecurityCatalogExtendedState,
}

/// Parses the contents of `security_catalog.initialized`, returning the recorded minimum
/// required catalog format version (`1` or `2`). Fails closed on unknown/corrupt markers.
pub fn parse_security_catalog_marker(bytes: &[u8]) -> Result<u32> {
    let trimmed = bytes.trim_ascii();
    if trimmed == SECURITY_CATALOG_V1_MARKER_BYTES.trim_ascii() {
        Ok(SECURITY_CATALOG_FORMAT_VERSION)
    } else if trimmed == SECURITY_CATALOG_V2_MARKER_BYTES.trim_ascii() {
        Ok(SECURITY_CATALOG_V2_FORMAT_VERSION)
    } else {
        Err(VartaError::corruption(
            "invalid or corrupt security catalog initialization marker",
        ))
    }
}

/// Reads and validates `security_catalog.initialized` while rejecting symlinks, non-regular
/// files, oversized payloads, and corrupt marker contents.
pub fn read_security_catalog_marker(path: &Path) -> Result<u32> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| VartaError::storage_error(format!("stat security catalog marker: {e}")))?;
    if meta.file_type().is_symlink() {
        return Err(VartaError::forbidden(
            "security catalog marker path must not be a symlink",
        ));
    }
    if !meta.is_file() {
        return Err(VartaError::forbidden(
            "security catalog marker path must be a regular file",
        ));
    }
    if meta.len() > MAX_SECURITY_CATALOG_MARKER_BYTES {
        return Err(VartaError::corruption(
            "security catalog initialization marker exceeds maximum allowed size",
        ));
    }
    let raw = fs::read(path)
        .map_err(|e| VartaError::storage_error(format!("read security catalog marker: {e}")))?;
    parse_security_catalog_marker(&raw)
}

impl SecurityManager {
    /// Exports user credentials (Argon2id hashes only), RBAC grants, and disabled state (`v1`).
    pub fn export_catalog_snapshot(&self, generation: u64) -> Result<SecurityCatalogSnapshot> {
        let users = self.export_catalog_users()?;
        Ok(SecurityCatalogSnapshot {
            format_version: SECURITY_CATALOG_FORMAT_VERSION,
            generation,
            users,
        })
    }

    /// Exports user credentials together with extended tenancy, policy, OIDC, and reserved quota
    /// state (`v2`).
    pub fn export_catalog_snapshot_v2(
        &self,
        generation: u64,
        extended: &SecurityCatalogExtendedState,
    ) -> Result<SecurityCatalogSnapshotV2> {
        let users = self.export_catalog_users()?;
        let snapshot = SecurityCatalogSnapshotV2 {
            format_version: SECURITY_CATALOG_V2_FORMAT_VERSION,
            generation,
            users,
            tenancy: extended.tenancy.clone(),
            row_policies: extended.row_policies.clone(),
            oidc: extended.oidc.clone(),
            tenant_quotas: extended.tenant_quotas.clone(),
        };
        validate_snapshot_v2(&snapshot)?;
        Ok(snapshot)
    }

    fn export_catalog_users(&self) -> Result<BTreeMap<String, CatalogUserEntry>> {
        let guard = self.lock_inner()?;
        Ok(guard
            .users
            .iter()
            .map(|(name, stored)| {
                (
                    name.clone(),
                    CatalogUserEntry {
                        principal: stored.principal.clone(),
                        password_hash: stored.password_hash.clone(),
                        disabled: stored.disabled,
                    },
                )
            })
            .collect())
    }

    /// Saves the authoritative legacy `VDBSECC1` security catalog atomically to `path`.
    ///
    /// Envelope layout: `magic(8) || version_u32_le(4) || nonce(24) || aead_ciphertext`.
    pub fn save_encrypted_catalog(
        &self,
        path: &Path,
        key: &EncryptionKey,
        generation: u64,
    ) -> Result<()> {
        reject_symlink_if_exists(path)?;
        let snapshot = self.export_catalog_snapshot(generation)?;
        let plaintext = Zeroizing::new(
            serde_json::to_vec(&snapshot)
                .map_err(|e| VartaError::internal(format!("serialize security catalog: {e}")))?,
        );
        if plaintext.len() > MAX_SECURITY_CATALOG_PLAINTEXT_BYTES {
            return Err(VartaError::resource_limit(
                "security catalog plaintext exceeds maximum allowed size",
            ));
        }

        write_encrypted_envelope(
            path,
            generation,
            key,
            SECURITY_CATALOG_MAGIC,
            SECURITY_CATALOG_FORMAT_VERSION,
            SECURITY_CATALOG_AAD,
            &plaintext,
        )
    }

    /// Saves the authoritative `VDBSECC2` security catalog (users + tenancy + row/field policies
    /// + OIDC config/role grants + reserved quotas) atomically to `path`, encrypted with `key`.
    ///
    /// Envelope layout: `magic(8) || version_u32_le(4) || nonce(24) || aead_ciphertext`.
    pub fn save_encrypted_catalog_v2(
        &self,
        path: &Path,
        key: &EncryptionKey,
        generation: u64,
        extended: &SecurityCatalogExtendedState,
    ) -> Result<()> {
        reject_symlink_if_exists(path)?;
        if generation < 1 {
            return Err(VartaError::invalid_query(
                "security catalog v2 generation must be >= 1",
            ));
        }
        let snapshot = self.export_catalog_snapshot_v2(generation, extended)?;
        let plaintext =
            Zeroizing::new(serde_json::to_vec(&snapshot).map_err(|e| {
                VartaError::internal(format!("serialize security catalog v2: {e}"))
            })?);
        if plaintext.len() > MAX_SECURITY_CATALOG_PLAINTEXT_BYTES {
            return Err(VartaError::resource_limit(
                "security catalog v2 plaintext exceeds maximum allowed size",
            ));
        }

        write_encrypted_envelope(
            path,
            generation,
            key,
            SECURITY_CATALOG_V2_MAGIC,
            SECURITY_CATALOG_V2_FORMAT_VERSION,
            SECURITY_CATALOG_V2_AAD,
            &plaintext,
        )
    }

    /// Loads and verifies a strictly `VDBSECC1` encrypted security catalog into a fresh
    /// authoritative [`SecurityManager`]. Rejects `VDBSECC2` and unknown versions.
    pub fn load_encrypted_catalog(
        config: SecurityConfig,
        path: &Path,
        key: &EncryptionKey,
    ) -> Result<(Self, u64)> {
        let raw = read_catalog_bytes(path)?;
        let min_len = SECURITY_CATALOG_MAGIC.len() + 4 + NONCE_LEN;
        if raw.len() < min_len {
            return Err(VartaError::corruption(
                "security catalog truncated or corrupt",
            ));
        }
        if &raw[..8] != SECURITY_CATALOG_MAGIC {
            return Err(VartaError::corruption("security catalog magic mismatch"));
        }
        let loaded = decode_v1_catalog(config, &raw, key)?;
        Ok((loaded.manager, loaded.generation))
    }

    /// Loads and verifies a strictly `VDBSECC2` encrypted security catalog, rejecting `VDBSECC1`
    /// downgrades with `ErrorCode::UnsupportedVersion`.
    pub fn load_encrypted_catalog_v2(
        config: SecurityConfig,
        path: &Path,
        key: &EncryptionKey,
    ) -> Result<LoadedSecurityCatalog> {
        Self::load_encrypted_catalog_any(config, path, key, SECURITY_CATALOG_V2_FORMAT_VERSION)
    }

    /// Loads and verifies either a `VDBSECC1` or `VDBSECC2` encrypted security catalog while
    /// enforcing `min_required_version` to block downgrade/rollback attacks.
    pub fn load_encrypted_catalog_any(
        config: SecurityConfig,
        path: &Path,
        key: &EncryptionKey,
        min_required_version: u32,
    ) -> Result<LoadedSecurityCatalog> {
        let raw = read_catalog_bytes(path)?;
        let min_len = SECURITY_CATALOG_MAGIC.len() + 4 + NONCE_LEN;
        if raw.len() < min_len {
            return Err(VartaError::corruption(
                "security catalog truncated or corrupt",
            ));
        }
        match &raw[..8] {
            magic if magic == SECURITY_CATALOG_MAGIC => {
                let version = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
                if version != SECURITY_CATALOG_FORMAT_VERSION {
                    return Err(VartaError::unsupported(format!(
                        "unsupported security catalog format version {version}"
                    )));
                }
                if min_required_version > SECURITY_CATALOG_FORMAT_VERSION {
                    return Err(VartaError::unsupported(format!(
                        "security catalog downgrade rejected: found v{SECURITY_CATALOG_FORMAT_VERSION}, minimum required v{min_required_version}"
                    )));
                }
                decode_v1_catalog(config, &raw, key)
            }
            magic if magic == SECURITY_CATALOG_V2_MAGIC => {
                let version = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
                if version != SECURITY_CATALOG_V2_FORMAT_VERSION {
                    return Err(VartaError::unsupported(format!(
                        "unsupported security catalog v2 format version {version}"
                    )));
                }
                if min_required_version > SECURITY_CATALOG_V2_FORMAT_VERSION {
                    return Err(VartaError::unsupported(format!(
                        "security catalog downgrade rejected: found v{SECURITY_CATALOG_V2_FORMAT_VERSION}, minimum required v{min_required_version}"
                    )));
                }
                decode_v2_catalog(config, &raw, key)
            }
            _ => Err(VartaError::corruption("security catalog magic mismatch")),
        }
    }
}

fn decode_v1_catalog(
    config: SecurityConfig,
    raw: &[u8],
    key: &EncryptionKey,
) -> Result<LoadedSecurityCatalog> {
    let version = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
    if version != SECURITY_CATALOG_FORMAT_VERSION {
        return Err(VartaError::unsupported(format!(
            "unsupported security catalog format version {version}"
        )));
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&raw[12..12 + NONCE_LEN]);
    let ciphertext = &raw[12 + NONCE_LEN..];

    let cipher = AeadCipher::new(key);
    let plaintext = Zeroizing::new(cipher.open(&nonce, ciphertext, SECURITY_CATALOG_AAD)?);
    if plaintext.len() > MAX_SECURITY_CATALOG_PLAINTEXT_BYTES {
        return Err(VartaError::resource_limit(
            "security catalog plaintext exceeds maximum allowed size",
        ));
    }
    let snapshot: SecurityCatalogSnapshot = serde_json::from_slice(&plaintext)
        .map_err(|e| VartaError::corruption(format!("decode security catalog JSON: {e}")))?;
    if snapshot.format_version != SECURITY_CATALOG_FORMAT_VERSION {
        return Err(VartaError::unsupported(format!(
            "unsupported inner security catalog version {}",
            snapshot.format_version
        )));
    }
    if snapshot.users.len() > MAX_SECURITY_CATALOG_MAP_ENTRIES {
        return Err(VartaError::resource_limit(
            "security catalog users exceed maximum allowed entries",
        ));
    }

    let manager = build_manager_from_users(config, snapshot.users)?;
    Ok(LoadedSecurityCatalog {
        format_version: SECURITY_CATALOG_FORMAT_VERSION,
        generation: snapshot.generation,
        manager,
        extended: SecurityCatalogExtendedState::default(),
    })
}

fn decode_v2_catalog(
    config: SecurityConfig,
    raw: &[u8],
    key: &EncryptionKey,
) -> Result<LoadedSecurityCatalog> {
    let version = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
    if version != SECURITY_CATALOG_V2_FORMAT_VERSION {
        return Err(VartaError::unsupported(format!(
            "unsupported security catalog v2 format version {version}"
        )));
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&raw[12..12 + NONCE_LEN]);
    let ciphertext = &raw[12 + NONCE_LEN..];

    let cipher = AeadCipher::new(key);
    let plaintext = Zeroizing::new(cipher.open(&nonce, ciphertext, SECURITY_CATALOG_V2_AAD)?);
    if plaintext.len() > MAX_SECURITY_CATALOG_PLAINTEXT_BYTES {
        return Err(VartaError::resource_limit(
            "security catalog v2 plaintext exceeds maximum allowed size",
        ));
    }
    let snapshot: SecurityCatalogSnapshotV2 = serde_json::from_slice(&plaintext)
        .map_err(|e| VartaError::corruption(format!("decode security catalog v2 JSON: {e}")))?;
    drop(plaintext);
    validate_snapshot_v2(&snapshot)?;

    let manager = build_manager_from_users(config, snapshot.users)?;
    let extended = SecurityCatalogExtendedState {
        tenancy: snapshot.tenancy,
        row_policies: snapshot.row_policies,
        oidc: snapshot.oidc,
        tenant_quotas: snapshot.tenant_quotas,
    };
    Ok(LoadedSecurityCatalog {
        format_version: SECURITY_CATALOG_V2_FORMAT_VERSION,
        generation: snapshot.generation,
        manager,
        extended,
    })
}

fn build_manager_from_users(
    config: SecurityConfig,
    users: BTreeMap<String, CatalogUserEntry>,
) -> Result<SecurityManager> {
    let manager = SecurityManager::new(config);
    {
        let mut guard = manager.lock_inner()?;
        for (name, entry) in users {
            guard.users.insert(
                name,
                StoredUser {
                    principal: entry.principal,
                    password_hash: entry.password_hash,
                    disabled: entry.disabled,
                },
            );
        }
    }
    Ok(manager)
}

fn validate_snapshot_v2(snapshot: &SecurityCatalogSnapshotV2) -> Result<()> {
    if snapshot.format_version != SECURITY_CATALOG_V2_FORMAT_VERSION {
        return Err(VartaError::unsupported(format!(
            "unsupported inner security catalog version {}",
            snapshot.format_version
        )));
    }
    if snapshot.generation < 1 {
        return Err(VartaError::corruption(
            "security catalog v2 generation must be >= 1",
        ));
    }

    if snapshot.users.len() > MAX_SECURITY_CATALOG_MAP_ENTRIES
        || snapshot.tenancy.tenant_by_user.len() > MAX_SECURITY_CATALOG_MAP_ENTRIES
        || snapshot.tenancy.roles_by_user.len() > MAX_SECURITY_CATALOG_MAP_ENTRIES
        || snapshot.tenancy.collection_tenants.len() > MAX_SECURITY_CATALOG_MAP_ENTRIES
        || snapshot.row_policies.len() > MAX_SECURITY_CATALOG_MAP_ENTRIES
        || snapshot.tenant_quotas.len() > MAX_SECURITY_CATALOG_MAP_ENTRIES
    {
        return Err(VartaError::resource_limit(
            "security catalog v2 exceeds maximum allowed map entries",
        ));
    }

    for (username, tenant) in &snapshot.tenancy.tenant_by_user {
        if username.trim().is_empty() || tenant.trim().is_empty() {
            return Err(VartaError::corruption(
                "security catalog v2 contains empty username or tenant_id in tenant_by_user",
            ));
        }
    }
    for (username, roles) in &snapshot.tenancy.roles_by_user {
        if username.trim().is_empty() {
            return Err(VartaError::corruption(
                "security catalog v2 contains empty username in roles_by_user",
            ));
        }
        if roles.len() > MAX_SECURITY_CATALOG_ROLES_PER_USER {
            return Err(VartaError::resource_limit(
                "security catalog v2 exceeds maximum allowed roles per user",
            ));
        }
        if roles.iter().any(|r| r.trim().is_empty()) {
            return Err(VartaError::corruption(
                "security catalog v2 contains empty role name in roles_by_user",
            ));
        }
    }
    for (collection, tenant) in &snapshot.tenancy.collection_tenants {
        if collection.trim().is_empty() || tenant.trim().is_empty() {
            return Err(VartaError::corruption(
                "security catalog v2 contains empty collection or tenant_id in collection_tenants",
            ));
        }
    }
    for (collection, policy) in &snapshot.row_policies {
        if collection.trim().is_empty() {
            return Err(VartaError::corruption(
                "security catalog v2 contains empty collection name in row_policies",
            ));
        }
        if let Some(ref owner_field) = policy.owner_field {
            if owner_field.trim().is_empty() {
                return Err(VartaError::corruption(
                    "security catalog v2 contains empty owner_field in row_policies",
                ));
            }
        }
        if policy.row_exempt_roles.iter().any(|r| r.trim().is_empty()) {
            return Err(VartaError::corruption(
                "security catalog v2 contains empty row_exempt_role in row_policies",
            ));
        }
        if policy.field_masks.len() > MAX_SECURITY_CATALOG_MASKS_PER_POLICY {
            return Err(VartaError::resource_limit(
                "security catalog v2 exceeds maximum allowed field masks per policy",
            ));
        }
        for (field, mask) in &policy.field_masks {
            if field.trim().is_empty() || mask.exempt_roles.iter().any(|r| r.trim().is_empty()) {
                return Err(VartaError::corruption(
                    "security catalog v2 contains empty field or exempt role in field_masks",
                ));
            }
        }
    }
    if let Some(ref oidc) = snapshot.oidc {
        if oidc.issuer.trim().is_empty() || oidc.audience.trim().is_empty() {
            return Err(VartaError::corruption(
                "security catalog v2 OIDC config has empty issuer or audience",
            ));
        }
        if let Some(ref secret_b64) = oidc.hmac_secret_b64 {
            let _ = decode_hmac_secret_b64(secret_b64)?;
        }
        if let Some(ref anchor) = oidc.jwks_trust_anchor {
            if anchor.jwks_uri.trim().is_empty() {
                return Err(VartaError::corruption(
                    "security catalog v2 JWKS trust anchor has empty jwks_uri",
                ));
            }
        }
        if oidc.role_grants.len() > MAX_SECURITY_CATALOG_OIDC_ROLES {
            return Err(VartaError::resource_limit(
                "security catalog v2 exceeds maximum allowed OIDC role mappings",
            ));
        }
        for (role, col_grants) in &oidc.role_grants {
            if role.trim().is_empty() {
                return Err(VartaError::corruption(
                    "security catalog v2 contains empty role key in oidc.role_grants",
                ));
            }
            if col_grants.keys().any(|c| c.trim().is_empty()) {
                return Err(VartaError::corruption(
                    "security catalog v2 contains empty collection key in oidc.role_grants",
                ));
            }
        }
    }
    for tenant in snapshot.tenant_quotas.keys() {
        if tenant.trim().is_empty() {
            return Err(VartaError::corruption(
                "security catalog v2 contains empty tenant_id in tenant_quotas",
            ));
        }
    }
    Ok(())
}

fn decode_hmac_secret_b64(encoded: &ZeroizingString) -> Result<Zeroizing<Vec<u8>>> {
    let decoded = Zeroizing::new(
        BASE64_STANDARD
            .decode(encoded.expose())
            .map_err(|_| VartaError::corruption("invalid base64 encoding for OIDC HMAC secret"))?,
    );
    if decoded.len() != KEY_LEN {
        return Err(VartaError::corruption(
            "OIDC HMAC secret in security catalog must decode to exactly 32 bytes",
        ));
    }
    Ok(decoded)
}

fn write_encrypted_envelope(
    path: &Path,
    generation: u64,
    key: &EncryptionKey,
    magic: &[u8; 8],
    version: u32,
    aad: &[u8],
    plaintext: &[u8],
) -> Result<()> {
    let cipher = AeadCipher::new(key);
    let (nonce, ciphertext) = cipher.seal(plaintext, aad)?;

    let mut buf = Vec::with_capacity(magic.len() + 4 + NONCE_LEN + ciphertext.len());
    buf.extend_from_slice(magic);
    buf.extend_from_slice(&version.to_le_bytes());
    buf.extend_from_slice(&nonce);
    buf.extend_from_slice(&ciphertext);

    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)
        .map_err(|e| VartaError::storage_error(format!("create security catalog dir: {e}")))?;
    let tmp_path = parent.join(format!(
        ".{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("security_catalog"),
        std::process::id(),
        generation
    ));

    let mut tmp_opts = OpenOptions::new();
    tmp_opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        tmp_opts.mode(0o600);
    }
    let mut tmp_guard = TmpFileGuard {
        path: &tmp_path,
        armed: true,
    };
    let mut f = tmp_opts
        .open(&tmp_path)
        .map_err(|e| VartaError::storage_error(format!("open temp security catalog: {e}")))?;
    f.write_all(&buf)
        .map_err(|e| VartaError::storage_error(format!("write temp security catalog: {e}")))?;
    f.sync_all()
        .map_err(|e| VartaError::storage_error(format!("fsync temp security catalog: {e}")))?;
    drop(f);

    fs::rename(&tmp_path, path)
        .map_err(|e| VartaError::storage_error(format!("rename security catalog: {e}")))?;
    tmp_guard.armed = false;
    sync_dir(parent)?;
    Ok(())
}

fn read_catalog_bytes(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| VartaError::storage_error(format!("stat security catalog: {e}")))?;
    if meta.file_type().is_symlink() {
        return Err(VartaError::forbidden(
            "security catalog path must not be a symlink",
        ));
    }
    if !meta.is_file() {
        return Err(VartaError::forbidden(
            "security catalog path must be a regular file",
        ));
    }
    let max_envelope_bytes =
        (MAX_SECURITY_CATALOG_PLAINTEXT_BYTES as u64) + ENVELOPE_OVERHEAD_BYTES;
    if meta.len() > max_envelope_bytes {
        return Err(VartaError::resource_limit(
            "security catalog envelope exceeds maximum allowed size",
        ));
    }
    fs::read(path).map_err(|e| VartaError::storage_error(format!("read security catalog: {e}")))
}

fn reject_symlink_if_exists(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(VartaError::forbidden(
            "security catalog path must not be a symlink",
        )),
        Ok(_) | Err(_) => Ok(()),
    }
}

/// Fail-closed directory metadata synchronization (`fsync` on parent directory).
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let dir_handle = File::open(dir).map_err(|e| {
            VartaError::storage_error(format!(
                "failed to open security catalog directory '{}' for fsync: {e}",
                dir.display()
            ))
        })?;
        dir_handle.sync_all().map_err(|e| {
            VartaError::storage_error(format!(
                "failed to fsync security catalog directory '{}': {e}",
                dir.display()
            ))
        })?;
    }
    #[cfg(not(unix))]
    {
        // Match `varta_storage::platform::sync_dir` fail-closed parity under `#![forbid(unsafe_code)]`.
        // Note: NTFS directory-handle `FlushFileBuffers` is not performed here; Windows builds are
        // NOT sudden-power-loss-certified for directory metadata durability.
        if !dir.is_dir() {
            return Err(VartaError::storage_error(format!(
                "security catalog directory '{}' does not exist or is not a directory",
                dir.display()
            )));
        }
    }
    Ok(())
}

struct TmpFileGuard<'a> {
    path: &'a Path,
    armed: bool,
}

impl Drop for TmpFileGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(self.path);
        }
    }
}
