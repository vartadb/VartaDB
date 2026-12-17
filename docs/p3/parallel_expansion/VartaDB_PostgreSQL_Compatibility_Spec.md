# VartaDB PostgreSQL Compatibility Specification (`M17` / `varta-pgwire`)

**Track:** `F` (`p3/parallel-pg-compat`) | **Status:** `DESIGN_SPEC` (`NO M17 code implemented`)  
**Builds On:** `docs/p3/P02_PGWIRE_ARCHITECTURE.md` (`ADR-0020` draft), `S03`, `S05`, `S10`, `M15`

---

## 1. Crate & Architecture Boundary
- **New Crate:** `crates/varta-pgwire` (`#![forbid(unsafe_code)]`, `tokio` async frame codec).
- **Single-Engine Invariant:** All queries route through `varta_core::Engine` (`QueryLanguage::Sql`) and `authorize_ir_and_acquire_tenant`. Never bypass `varta-security` RBAC, masking, `ChainedAuditLog`, or `S07` guarded mutations.
- **Native Preservation:** HTTP/JSON `/v1/query`, VartaQL (`QueryLanguage::VartaQl`), and native SDKs remain first-class and unchanged.

## 2. Wire Protocol & Transport
- **Startup & TLS:** Handle `SSLRequest` (`80877103`), upgrading TCP via `tokio-rustls` with `varta-security` TLS/mTLS (`tls_client_ca_pem`). Reject plaintext connections with `ErrorResponse` (`28000`) when `require_tls` is enabled.
- **Authentication:** `SCRAM-SHA-256` (preferred) and `CleartextPassword` (TLS-only) mapped directly to `Engine::authenticate(Credentials)`. Emit `AuthenticationOk`, `ParameterStatus` (`server_version`, `client_encoding = UTF8`, `standard_conforming_strings = on`, `TimeZone = UTC`), `BackendKeyData(pid, secret_key)`, and `ReadyForQuery('I')`.
- **Cancellation:** `CancelRequest` (`80877102`) matches `(pid, secret_key)` in a bounded session registry and triggers `CancelToken::cancel()`.

## 3. Simple & Extended Query Protocols
- **Simple Query (`'Q'`):** Splits `;`-delimited statements only when explicitly permitted by session mode (or rejects stacked statements per `varta-sql` policy unless inside a `BEGIN; ...; COMMIT;` compatibility batch), returning `RowDescription`, `DataRow`, `CommandComplete`, and `ReadyForQuery` (`'I'`, `'T'`, `'E'`).
- **Extended Query (`Parse` / `Bind` / `Describe` / `Execute` / `Sync`):**
  - Bounded per-session prepared statement cache (`max_prepared_statements = 256`, `max_portals = 64`).
  - Maps `$1..$N` typed parameters to `varta_query::Params` using declared OIDs; rejects type mismatches fail-closed (`22P02` / `42804`).
  - Supports `Execute(max_rows)` portal suspension for cursor-style streaming within `ExecutionLimits`.

## 4. Type OID & SQLSTATE Mapping

| VartaDB Type (`varta-types`) | PG Type | OID | Text / Binary Wire Format |
|---|---|---|---|
| `Bool` | `bool` | `16` | `'t'`/`'f'` (text), `0x01`/`0x00` (bin) |
| `Int` (`i64`) | `int8` | `20` | ASCII decimal / 8-byte BE |
| `Float` (`f64`) | `float8` | `701` | Shortest decimal / IEEE-754 BE |
| `Decimal` | `numeric` | `1700` | Exact decimal string / PG numeric |
| `String` | `text` | `25` | UTF-8 |
| `Bytes` | `bytea` | `17` | `\x<hex>` / raw bytes |
| `Date` | `date` | `1082` | `YYYY-MM-DD` / days since 2000-01-01 |
| `Timestamp` | `timestamptz` | `1184` | RFC3339 / usec since 2000-01-01 |
| `Document` / `Array` | `jsonb` | `3802` | Canonical JSON / version `1` + JSON |

- **SQLSTATE Mapping:** `Conflict` -> `40001` (`serialization_failure`), `AlreadyExists` -> `23505`, `ConstraintViolation` -> `23514`/`23503`, `Unauthenticated` -> `28P01`, `Forbidden` -> `42501`, `InvalidQuery` -> `42601`, `UnsupportedFeature` -> `0A000`, `DeadlineExceeded` -> `57014`.

## 5. Target Compatibility Profiles
1. **Go (`pgx` / `database/sql`):** Extended Query (`Parse`/`Bind`/`Execute`), binary/text OIDs, `SQLSTATE 40001` retry.
2. **ORMs (SQLAlchemy, Prisma, TypeORM, Hibernate):** Requires `pg_catalog` (`pg_class`, `pg_attribute`, `pg_type`, `pg_namespace`, `pg_index`) + `information_schema` virtual views (`SQLC05`) and `RETURNING` (`EP02`/`SQLC08`).
3. **BI Tools (DBeaver, DataGrip, Metabase, Superset):** Read-only `pg_catalog` introspection, `SET application_name`, `SHOW server_version`.
4. **Odoo Profile (Deferred / `SQLC08`-Dependent):** Requires `EP01` views, `EP02` recursive CTEs/window functions/`RETURNING`, `ON DELETE CASCADE`, `pg_catalog` parity, and `SERIAL`/sequence emulation. Explicitly `PLANNED`, not supported in `M17-A`.
