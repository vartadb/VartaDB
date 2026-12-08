# ADR-0002: Acyclic Crate Graph and Transport-Independent Error Boundaries

- **Status:** Accepted
- **Date:** 2026-12-08

## Context
Core database logic (storage, transactions, VQL execution) must remain usable in both embedded Rust applications and the `/v1` TLS HTTP server without leaking transport DTOs into storage or creating circular dependencies.

## Decision
1. Enforce a strict acyclic dependency DAG: `varta-types` → (`varta-catalog`, `varta-security`, `varta-vql`) → `varta-storage` → `varta-txn` → `varta-query` → `varta-core` → (`varta-server`, `varta-cli`), with `varta-protocol` depending only on `varta-types`.
2. Define canonical `ErrorCode` variants in `varta-types` (`INVALID_QUERY`, `TYPE_ERROR`, `NOT_FOUND`, `ALREADY_EXISTS`, `UNAUTHENTICATED`, `FORBIDDEN`, `CONFLICT`, `RESOURCE_LIMIT`, `DEADLINE_EXCEEDED`, `STORAGE_ERROR`, `CORRUPTION`, `UNKNOWN_COMMIT`, `UNSUPPORTED_VERSION`, `INTERNAL`).
3. Internal error details and stack traces are logged via `tracing` (with secrets redacted) and never exposed verbatim to network clients.

## Consequences
- Embedded and server modes share identical query and transaction semantics.
- Clean separation allows independent unit and property testing of each layer.
