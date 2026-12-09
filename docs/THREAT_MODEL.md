# VartaDB Threat Model (`S02` Baseline)

Consolidates [ADR-0004](adr/0004-threat-model-p1.md) (P1 Threat Model), [ADR-0005](adr/0005-encryption.md) (At-Rest AEAD), [ADR-0007](adr/0007-enterprise-security-and-tenancy.md) (Enterprise Security), and Phase 2.5 `S02` audit findings.

## 1. Trust Boundaries & Out-of-Scope Threats
- **Protected against:** Untrusted network clients, credential brute-force/theft, query/VQL/SQL injection, resource exhaustion/DoS, unauthorized cross-principal or cross-tenant access, path traversal/symlink attacks, WAL/checkpoint/backup tampering or offline disk theft.
- **Outside P1/P2 protection:** Compromised host OS kernel, privileged root host administrator, or physical memory scraping of a running process.

## 2. Implemented Controls
- **Transport (`SEC-01`):** `rustls` TLS 1.3 default (with AEAD-only TLS 1.2 fallback for legacy TLS clients); non-loopback plaintext binds rejected; optional mTLS `WebPkiClientVerifier` (`tls_client_ca_pem`).
- **Authentication & RBAC (`SEC-02`–`SEC-04`):** Argon2id password hashing, one-time owner bootstrap, login throttling, 256-bit CSPRNG `AuthToken` with TTL/revocation, deny-by-default collection RBAC, secret-redacted error/audit outputs.
- **At-Rest Cryptography (`SEC-05`–`SEC-06`):** `XChaCha20-Poly1305` AEAD with 192-bit OS CSPRNG nonces and AAD context binding; `ZeroizeOnDrop` keys; `0o600` & symlink checks; fail-closed corruption handling; separate backup key.
- **Query & Resource Bounds (`SEC-07`–`SEC-08`, `SEC-11`):** Single-statement parameterized VQL, bounded lexer/AST/sort/result/txn limits, exclusive data-dir lock, safe path validation.

## 3. Open Security & Wiring Risks (Remediate in `S05` / `S07` / `S09`)
1. **Unwired Enterprise Controls (`S05`):** `TenantManager`, `OidcVerifier`, `RowFieldPolicy` (including predicate/sort field leakage checks), `KeyHierarchy`, and `ChainedAuditLog` (`crates/varta-security/src/enterprise.rs`) are not yet enforced on live `/v1` server and `varta-core` execution paths.
2. **SQL Injection & Cross-Language Policy (`S03`, `S05`):** When `varta-sql` is added, it must share the same binder, RBAC, affected-row cap, and parameterization rules as VartaQL.
3. **Mutation Guard TOCTOU (`S07`):** Guarded mutations (`change`/`preview`) must bind target collection mutation epoch and consume approval tokens atomically under the serialized commit coordinator.
4. **Dependency & Fuzzing Coverage (`S05`, `S01`):** `cargo-deny`, `cargo-audit`, and continuous `cargo-fuzz` targets have not been executed locally or in a green CI run yet.
