# ADR-0011: Multi-Database Registry & Scoped `/v1` Routing

- **Status:** Accepted
- **Date:** 2026-12-09
- **Deciders:** VartaDB Architecture & Studio Engineering (`GAP-09` / `UX13`–`UX15`)

## Context

VartaDB P1/P2 stored a single implicit `"default"` catalog, WAL, checkpoint, and MVCC store per `Engine` directory. Administrative workflows in VartaDB Studio (`UX13`–`UX14`) require managing multiple logical databases (creating, listing, switching, inspecting, backing up, and safely deleting isolated databases) from one running `varta-server` instance without breaking existing `"default"` databases, WAL/segment binary formats, or unified authentication/auditing.

## Decision

1. **Isolated Per-Database Engines under `<data_dir>/databases/<db_name>`:**
   - The root `Engine` continues to manage the `"default"` database directly in `<data_dir>` (preserving 100% backward compatibility with existing single-database deployments and tests, and zero changes to `VDBS` segment or WAL binary formats).
   - Additional databases are stored in isolated subdirectories `<data_dir>/databases/<db_name>/` (or isolated in-memory `Engine` instances when running in `DurabilityMode::Memory`).
   - Each database owns its own `Catalog`, `TransactionManager`, `MvccStore`, `DiskJournal`, `GroupCommitter`, `HybridBlockCache`, `CdcEvent` stream, `ContractRegistry`, and `GuardedMutationRegistry`.

2. **Shared Security & Tamper-Evident Audit:**
   - `Engine` wraps `SecurityManager` and `ChainedAuditLog` in `Arc<...>` so secondary databases opened via `Engine::open_secondary` share the exact same users, password hashes, tokens, RBAC grants, OIDC verifier, and chained audit log as the primary `"default"` engine.

3. **Official `/v1` Server API & Scoping Header:**
   - `GET /v1/capabilities` advertises `"multi_database": true`.
   - `GET /v1/databases` (authenticated): lists all registered databases with `name`, `is_default`, `collection_count`, `commit_seq`, and `ready`.
   - `POST /v1/databases` (`Permission::Admin` on `"*"`): creates and opens a new database after validating `name` (`1..=64` ASCII `[A-Za-z0-9_-]`, cannot be `"default"`).
   - `DELETE /v1/databases/{name}` (`Permission::Admin` on `"*"`): forbids `"default"`, requires `active_snapshots == 0`, removes the engine from the registry, shuts it down, and deletes `<data_dir>/databases/<name>`.
   - Database-scoped endpoints (`/v1/catalog`, `/v1/query`, `/v1/transactions/**`, `/v1/idempotency/{id}`, `/v1/cdc`, `/v1/admin/checkpoint`, `/v1/admin/backup`, `/v1/contracts/**`, `/v1/mutations/**`) inspect the optional `X-Varta-Database` HTTP header, defaulting to `"default"` when absent and failing closed (`404 NotFound` / `400 Bad Request`) for unknown or malformed database names.
   - Server-global routes (`/v1/health`, `/v1/ready`, `/v1/capabilities`, `/v1/metrics`, `/v1/auth/**`, `/v1/admin/{users,audit,restore}`) remain scoped to the root engine.

## Security & Durability Invariants

- Strict database identifier validation (`1..=64` `[A-Za-z0-9_-]`) prevents path traversal (`..`, `/`, `\`).
- Cross-database isolation prevents collection/record/contract bleed or IDOR across databases.
- Deleting `"default"` is blocked with `403 Forbidden`.
- Deleting an active database while MVCC reader/writer snapshots remain open fails with `409 Conflict`.

## Consequences

- Existing clients and SDKs omitting `X-Varta-Database` work identically against `"default"`.
- On server restart, `<data_dir>/databases/` subdirectories are automatically discovered and replayed before serving requests.
