# ADR-0007: Enterprise Security, Multi-Tenancy, Envelope Encryption, and Chained Audit

- **Status:** Accepted
- **Date:** 2026-12-08
- **Phase:** Phase 2 (`M12`)

## Context

Phase 1 (`M5`) established single-tenant Argon2id owner bootstrap, CSPRNG bearer tokens, collection-level RBAC, TLS 1.3 transport, and redacted audit logging. Phase 2 (`M12`) requires enterprise-grade multi-tenancy, online key rotation via envelope encryption, mTLS/OIDC service authentication, row/field-level authorization with dynamic masking, and tamper-evident chained audit logs.

## Decision

### 1. Envelope Encryption & Online Key Rotation (`M12-01`)
- Introduce a 2-tier key hierarchy:
  - **Key Encryption Key (KEK):** Versioned 256-bit `EncryptionKey` (`kek_version: u32`) managed by `KeyHierarchy` (or external KMS adapter).
  - **Data Encryption Key (DEK):** Per-segment/WAL 256-bit `EncryptionKey` wrapped under the active KEK using `XChaCha20-Poly1305` (`WrappedDek { kek_version, key_id, nonce, ciphertext }`) with AAD binding `(kek_version, key_id)`.
- **Online Key Rotation:** `rotate_kek()` registers a new `kek_version + 1`, re-wraps all active `WrappedDek`s under the new KEK without re-encrypting existing data blocks, and zeroes/retires superseded KEKs once no wrapped DEK references them.

### 2. Multi-Tenancy & Per-Tenant Quotas (`M12-02`)
- Every `Principal` and tenant-scoped resource carries a `tenant_id` (default `"default"`).
- `TenantRegistry` enforces strict tenant isolation: cross-tenant collection access is denied (`ErrorCode::Forbidden`) unless the actor holds explicit cross-tenant `Admin` authority.
- Per-tenant `TenantQuota { max_collections, max_storage_bytes, max_concurrent_queries }` is enforced atomically, returning `ErrorCode::ResourceLimit` when exceeded.

### 3. mTLS Service Identities & OIDC Token Verification (`M12-03`)
- **mTLS:** `rustls::server::WebPkiClientVerifier` validates client certificates against a configured client CA bundle; verified subject/SAN identities map to `Principal`s via `MtlsIdentityMap`.
- **OIDC:** `OidcVerifier` validates bearer JWTs (header, `iss`, `aud`, `exp`, `sub`, `tenant_id`, and cryptographic signature) and maps claims to a scoped `Principal` without storing long-lived passwords.

### 4. Row/Field-Level Authorization, Dynamic Masking & Hash-Chained Audit (`M12-04`)
- **Row/Field Policy:** `RowFieldPolicy` filters rows by principal attribute predicates (e.g., `owner_field == principal.username`) and applies dynamic `MaskRule`s (`Redact`, `PartialEmail`, `Nullify`) to sensitive fields on read.
- **Chained Audit Log:** Each `AuditEvent` stores `seq`, `prev_hash`, and `event_hash` computed via cryptographic hash chaining over `(seq, actor, action, target, decision, request_id, outcome, prev_hash)`. Any modification, deletion, or reordering of historical audit entries is detected by `verify_chain()`.

## Consequences
- Master key rotation completes in `O(#DEKs)` time without downtime or full database re-encryption.
- Multi-tenant workloads share a single process safely with strict RBAC and quota boundaries.
- Zero `unsafe` code is required (`#![forbid(unsafe_code)]` preserved).
