# ADR-0004: P1 Threat Model and Security Boundaries

- **Status:** Accepted
- **Date:** 2026-12-08

## Context
Security is a mandatory P1 requirement (SEC-01 through SEC-12), not post-MVP polish.

## Decision
1. **In-Scope Threats (P1):**
   - Untrusted network clients, credential stuffing/theft, bearer token leakage.
   - Malicious or resource-exhausting VQL queries (deep nesting, oversized payloads, unfiltered mutations, DoS).
   - Unauthorized cross-principal data or transaction access.
   - Hostile file modification, path traversal, unsafe symlinks, and offline theft of disk files or backups.
2. **Out-of-Scope Threats (P1):**
   - Compromised OS kernel, compromised process memory, or malicious privileged host administrators.
3. **Key Controls:**
   - TLS 1.3 default (`rustls`), no plaintext remote bind.
   - Argon2id password hashing with unique salts and one-time owner bootstrap.
   - Deny-by-default collection-level RBAC.
   - Default at-rest AEAD encryption for disk mode (detailed in upcoming ADR-0005 before M3).

## Consequences
- Every milestone must include negative security tests covering these boundaries.
