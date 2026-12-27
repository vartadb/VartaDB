# ADR-0027: Encrypted Durable Security Catalog (`SecurityManager` Persistence)

> **ADR Number Reconciliation (`OD-P3-W60-001`):** Originally drafted in Wave 59 as `ADR-0026-durable-security-catalog.md`. Because `ADR-0026` was previously assigned in Wave 2/4 to **Enterprise Shared Foundation & VartaLicense** (Track K), this decision is renumbered to **`ADR-0027`**. Both decisions remain preserved without conflict.

**Status:** Proposed Integration Implemented on `p3/wave60-integrated-correctness-security` (Owner review required before Alpha 2 promotion)
**Date:** 2026-12-22
**Directive:** `OD-P3-W59-001` (Track 8), `OD-P3-W60-001` (Track D)

## Context

Previously, `SecurityManager` in `crates/varta-security/src/auth.rs` kept users, Argon2id hashes, RBAC grants, and revocation state solely in memory (`AuthInner`). On every `Engine::open`, only the `--owner-user` / `--owner-password-file` bootstrap user existed. Non-admin users, rotated passwords, disabled accounts, and updated RBAC grants did not survive process restart or backup/restore.

## Decision

1. **Single Authoritative `SecurityManager`:** Do **not** introduce a second authentication subsystem. Extend `StoredUser` with `disabled: bool` plus `disable_user`, `enable_user`, and `rotate_password` directly on `SecurityManager` (immediately revoking affected bearer tokens on disable or password rotation).
2. **Encrypted Envelope Format (`VDBSECC1`):** Persist only `Principal` (RBAC grants), Argon2id PHC `password_hash`, and `disabled: bool` via `SecurityManager::save_encrypted_catalog` / `load_encrypted_catalog` (`crates/varta-security/src/catalog.rs`):
   - Binary layout: `magic(8) = "VDBSECC1" || format_version_u32_le(4) = 1 || nonce(12) || aead_ciphertext`.
   - Cipher: existing `AeadCipher` (ChaCha20-Poly1305) keyed by the database `EncryptionKey`, domain-separated AAD `b"VDB_SEC_CATALOG:v1"`.
   - Write durability: mode `0600` temp file → `write_all` → `sync_all` → atomic `rename` → parent-dir `sync_all`.
   - Symlink rejection on both save and load (`ErrorCode::Forbidden`).
   - Fail closed on truncation, magic mismatch, unknown format version (`ErrorCode::UnsupportedVersion`), wrong key, or single-byte tamper (`ErrorCode::Corruption`).
3. **Session & Bootstrap Safety Across Restarts:**
   - Active bearer tokens are **never** serialized; restarts and restores invalidate all prior sessions (fail-closed).
   - After restoring a catalog with at least one user, `bootstrap_owner` fails with `ErrorCode::AlreadyExists`.
4. **Backup / Restore & Future Engine Integration (Next Step after Owner Approval):**
   - Wire `security_catalog.vdb` into `Engine::open`, backup bundle export/import, and WAL/checkpoint generation fencing so user/role mutations serialize atomically with the database encryption key lifecycle (including DEK rotation re-wrapping).
   - Until Owner approval integrates this into `Engine::open` + full crash/SIGKILL tests, `varta-core` retains its existing bootstrap contract on frozen baselines.
   - Multi-protocol listeners (`MySQLWire` empty-user fix, `VartaCache` `AUTH` gate) remain isolated until wired through the same `SecurityManager` and qualified.

## Security Invariants Preserved

- `#![forbid(unsafe_code)]` across `varta-security`.
- Zero plaintext passwords persisted or logged.
- Argon2id parameters unchanged.
- Fail-closed on corruption, wrong key, symlink, unknown version, or disabled user.
