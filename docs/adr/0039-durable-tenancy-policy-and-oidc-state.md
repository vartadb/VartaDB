# ADR-0039: Durable Tenancy, Row/Field Policy & OIDC State (`VDBSECC2`)

- **Status:** Integrated into RC7 Option 2 branch `p3/wave70-alpha2-rc7-full-security` (originally implemented on `p3/wave69-durable-security-catalog` from `476eb387c7fbdc2d787e8382665303c2d78bd0f3`; live `tenant_quotas` auto-persistence added in Wave 70 to close `B-03` completely)
- **Date:** 2026-12-26
- **Directive:** `OD-P3-W69-001` (Track F), grounded in `WAVE68_Q2_DURABLE_TENANCY_AND_WAL_ARCHIVAL_DESIGN.md`
- **Related ADRs:** [ADR-0027](0027-durable-security-catalog.md), [ADR-0036](0036-security-preserving-pitr.md)

## Context

`ADR-0027` introduced AEAD-encrypted `security_catalog.vdb` (`VDBSECC1`) to durably persist `SecurityManager` users, Argon2id password hashes, RBAC grants, and `disabled` flags. However, six authorization/tenancy/federation maps on `EngineInner` (`crates/varta-core/src/lib.rs`) remained strictly in-memory:

1. `tenant_by_user: Mutex<HashMap<String, String>>`
2. `roles_by_user: Mutex<HashMap<String, BTreeSet<String>>>`
3. `collection_tenants: Mutex<HashMap<String, String>>`
4. `row_policies: Mutex<HashMap<String, RowFieldPolicy>>`
5. `oidc_verifier: Mutex<Option<OidcVerifier>>` (contains 32-byte HS256 `hmac_secret: EncryptionKey`)
6. `oidc_role_grants: Mutex<HashMap<String, BTreeMap<String, BTreeSet<Permission>>>>`

On every restart, crash, backup, or PITR restore, all six maps reset to empty—collapsing users and collections to `"default"`, dropping row ownership filters and field masking rules (fail-open confidentiality loss), and causing OIDC federation outages.

In addition, three implementation defects existed in the `VDBSECC1` path:
- `ADR-0027` prose erroneously described the AEAD nonce as `nonce(12)` (ChaCha20-Poly1305). The actual cipher implemented in `crates/varta-security/src/crypto.rs` is **XChaCha20-Poly1305** with **`NONCE_LEN = 24`** (192-bit `XNonce`). This ADR formally reconciles that typo: both `VDBSECC1` and `VDBSECC2` use **24-byte nonces** (`XChaCha20-Poly1305`).
- `catalog.rs` discarded parent-directory `sync_all()` errors (`if let Ok(d) = File::open(parent) { let _ = d.sync_all(); }`) and reused `.security_catalog.vdb.tmp.<pid>` across concurrent writers.
- `persist_security_catalog_if_enabled` allocated `generation` with `fetch_add(1)` without serializing disk writes across concurrent mutators.
- `authenticate_oidc` called `assign_user_tenant_and_roles` on every login, which would cause full `security_catalog.vdb` `fsync` write amplification and risk overwriting persistent local-user assignments.
- `guarded_mutations::policy_digest_for` hashed `format!("{p:?}")` instead of canonical deterministic serialization.

## Decision

### 1. Single Atomic AEAD Envelope (`VDBSECC2`)

Adopt **Option A** from the Wave 68 Q2 design: extend `security_catalog.vdb` in place to format version `2` (`VDBSECC2`) rather than introducing a separate companion file, eliminating split-brain between user disabling and tenancy/policy rules.

Wire format (all multi-byte integers little-endian):

```text
magic(8) = b"VDBSECC2" || format_version_u32_le(4) = 2 || nonce(24) || XChaCha20-Poly1305 ciphertext
```

- **Cipher:** `AeadCipher` (`XChaCha20-Poly1305`), **24-byte OS CSPRNG `XNonce`** (`NONCE_LEN = 24`).
- **AAD:** Domain-separated `b"VDB_SEC_CATALOG:v2"` (`SECURITY_CATALOG_V2_AAD`).
- **Reconciliation of `ADR-0027`:** `VDBSECC1` likewise uses 24-byte `XNonce` (`b"VDBSECC1" || 1u32_le || nonce(24) || ciphertext`, AAD `b"VDB_SEC_CATALOG:v1"`). `ADR-0027`'s `"12"` was a documentation typo only; no wire change is made to `VDBSECC1`.
- **Canonical Plaintext Payload (`SecurityCatalogSnapshotV2`, `#[serde(deny_unknown_fields)]`):**
  - `format_version: u32` (must equal `2`)
  - `generation: u64` (strictly monotonic, `>= 1` once persisted)
  - `users: BTreeMap<String, CatalogUserEntry>` (Argon2id PHC hashes only; never bearer tokens)
  - `tenancy: PersistedTenancyState` (`tenant_by_user`, `roles_by_user`, `collection_tenants`)
  - `row_policies: BTreeMap<String, PersistedRowFieldPolicy>` (strict `deny_unknown_fields`, snake_case `PersistedMaskRule`)
  - `oidc: Option<PersistedOidcState>` (`issuer`, `audience`, optional `hmac_secret_b64: Option<ZeroizingString>`, optional reserved `jwks_trust_anchor`, `role_grants`)
  - `tenant_quotas: BTreeMap<String, PersistedTenantQuota>` (persisted live starting in Wave 70 RC7 Option 2 via `TenantManager::snapshot_quotas()` and write-before-commit `Engine::register_tenant`)
- All maps and sets use `BTreeMap`/`BTreeSet` for deterministic canonical JSON serialization.
- Plaintext buffers and decoded secret bytes are zeroized promptly after sealing or loading.
- Hard DoS bounds enforced before allocation and after decode (`MAX_SECURITY_CATALOG_PLAINTEXT_BYTES = 16 MiB`, `MAX_SECURITY_CATALOG_MAP_ENTRIES = 100_000`, per-user/policy/OIDC role caps), failing closed with `ErrorCode::ResourceLimit`.

### 2. Transparent `VDBSECC1 -> VDBSECC2` Upgrade & No-Downgrade Fencing

- Initialization marker `security_catalog.initialized` records the highest persisted catalog format version:
  - `b"VDBSECC1_INITIALIZED\n"` → `min_required_version = 1`
  - `b"VDBSECC2_INITIALIZED\n"` → `min_required_version = 2`
  - Unknown/corrupt marker bytes fail closed with `ErrorCode::Corruption`.
- Existing `VDBSECC1` catalogs remain readable **only** when `min_required_version <= 1`. On load, `Engine::open` emits a structured warning (`event = "security_catalog_v1_no_policy_maps"`), preserves all users/grants/disabled flags, and initializes the six extended maps empty.
- Fresh durable catalogs write `VDBSECC2` directly. Legacy `VDBSECC1` catalogs transparently upgrade to `VDBSECC2` on the first user, tenancy, policy, or OIDC mutation, or via explicit `Engine::upgrade_security_catalog_v2()`.
- **Crash-safe upgrade order:** Atomically write and `sync_dir` `security_catalog.vdb` (`VDBSECC2`) **before** updating `security_catalog.initialized` to `b"VDBSECC2_INITIALIZED\n"`. A crash between the two leaves a valid `VDBSECC2` catalog with a `VDBSECC1` marker, which safely opens cleanly and advances the marker on the next save.
- **No-downgrade enforcement:** Once `security_catalog.initialized` records `VDBSECC2_INITIALIZED`, presenting a `VDBSECC1` file to `Engine::open` or `restore_pitr` fails closed with `ErrorCode::UnsupportedVersion`. Tampered header magic/version bytes fail closed with `ErrorCode::Corruption` / `ErrorCode::UnsupportedVersion` and AEAD AAD mismatch.
- The legacy v1-only API `SecurityManager::load_encrypted_catalog` remains strictly `VDBSECC1`-only (rejecting `VDBSECC2`). Engine and restore paths use `SecurityManager::load_encrypted_catalog_any` with `min_required_version` derived from the marker.

### 3. Serialized Write-Before-Commit & Fail-Closed Durability

- `EngineInner` adds `security_catalog_write_lock: Mutex<()>` (strict lock order: always acquired **before** any of the six map mutexes; never acquired while holding `catalog`, `txn_mgr`, `journal`, or `chained_audit`).
- Temp files use `.security_catalog.vdb.tmp.<pid>.<generation>` with Unix mode `0600` and RAII cleanup on error (preserving `journal.rs`'s `.security_catalog.vdb.tmp.` orphan prefix detection).
- `catalog::sync_dir` is now **fail-closed**: directory open or `sync_all()` errors propagate as `ErrorCode::StorageError`.
- Extended-state mutators (`assign_user_tenant_and_roles`, `set_collection_tenant`, `set_row_field_policy[_as]`, `configure_oidc`, and `drop_collection` tenant removal) clone the current state, apply the delta to the clone, persist `VDBSECC2` durably (including validation), and commit the in-memory maps **only after** persistence succeeds. Persistence failures leave runtime maps unchanged (zero silent disk/RAM divergence).
- `Session::backup_chunked` snapshots `SecurityManager`, `security_catalog_gen`, `security_catalog_version`, and all six maps under `security_catalog_write_lock`, writing `VDBSECC2` + `security_catalog.initialized` when `version >= 2` or any extended state exists (preventing silent downgrade to `VDBSECC1` during backup).
- `restore_pitr` validates the backup's marker and catalog pre-staging (`RestoreStagingGuard`), decrypts with `backup_key`, re-seals under `target_key` (preserving `VDBSECC2` format and `oidc_secret_external_only` redaction), and writes `security_catalog.vdb` + `security_catalog.initialized` strictly before `manifest.vdb`.

### 4. Avoiding Login-Time Write Amplification (`authenticate_oidc`)

- `authenticate_oidc` no longer calls `assign_user_tenant_and_roles` and never triggers a `security_catalog.vdb` rewrite.
- Instead, federated JWT `(tenant_id, roles)` claims are stored in an ephemeral, bounded (`MAX_EPHEMERAL_OIDC_CLAIMS = 65_536`) in-memory map (`ephemeral_oidc_claims`) that is discarded on restart alongside bearer tokens.
- Persistent explicit entries in `tenant_by_user` / `roles_by_user` take precedence over ephemeral OIDC claims so a federated token cannot override a local user's persistent tenant boundary.

### 5. Secret Handling, `oidc_secret_external_only` & Canonical Policy Digests

- `OidcConfig` and `PersistedOidcState` implement custom `Debug` redacting `hmac_secret` / `hmac_secret_b64` as `"[REDACTED]"`; `ZeroizingString` zeroizes on drop and redacts `Debug`. Base64 decode errors emit static messages without echoing secret material.
- When `EngineConfig.oidc_secret_external_only` is `true`, `configure_oidc` activates the verifier in memory for the current process while persisting `issuer`, `audience`, `role_grants`, and `hmac_secret_b64: None` to `VDBSECC2`. Upon reopen/restore, `authenticate_oidc` fails closed until the operator supplies the secret via `Engine::supply_oidc_hmac_secret(key)` (or `configure_oidc`), preserving `issuer`, `audience`, and `role_grants` across intervening catalog saves via `pending_oidc_metadata`.
- `guarded_mutations::policy_digest_for` replaces `format!("{p:?}")` with canonical JSON serialization of `PersistedRowFieldPolicy` before SHA-256 hashing.
- Consistent with `ADR-0036`, `VDBSECC2` guarantees preservation of **backup-time** tenancy/policy/OIDC state across restore/PITR; operators must still re-apply post-backup security, revocation, or policy deltas before admitting traffic.

## Security Invariants Preserved

- `#![forbid(unsafe_code)]` across `varta-security` and `varta-core`; zero `Cargo.toml` / `Cargo.lock` changes.
- Fail-closed on wrong key, single-byte tamper, truncation, symlink (catalog or marker), unknown JSON field, oversized catalog, downgrade (`VDBSECC1` under `VDBSECC2_INITIALIZED`), missing catalog when marker exists, or directory `fsync` error.
- Zero plaintext passwords, bearer tokens, or `hmac_secret` values in `Debug`, errors, audit logs, manifests, or unencrypted artifacts.

## Follow-Up / Known Limitations

- `tenant_mgr` live `TenantQuota` persistence is **implemented in Wave 70 (RC7 Option 2)**: `register_tenant` validates non-empty `tenant_id`, persists `tenant_quotas` in `VDBSECC2` before committing in-memory state, and `Engine::open` restores all persisted quotas (covering live restart, `restore_backup`, and `restore_pitr`). Runtime *usage* counters remain ephemeral and start at zero after restart.
- Mirroring `security_catalog_version` inside live `Manifest` (protecting against simultaneous deletion of `security_catalog.initialized` plus rollback of `security_catalog.vdb` by a disk-level attacker) is deferred to a future `Manifest` format revision.
- Continuous WAL archival and cross-checkpoint PITR are tracked separately under reserved `ADR-0040`.
