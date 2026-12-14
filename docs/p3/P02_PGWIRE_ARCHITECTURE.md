# Track P02 — PostgreSQL Wire Protocol (`pgwire`, `M17`) Architecture & Proposed ADR

- **Status:** `PREPARATION_COMPLETE` (`PROPOSED` — `NO M17 production code implemented`)
- **Branch:** `p3/parallel-prep`
- **Dependencies:** `S03` (SQL S1/S2), `S05` (Auth/TLS/RBAC), `S10` (Timeouts/SQLSTATE), `M15` (`SQLSTATE 40001`)

## 1. Protocol & Transport Architecture
- **Startup & TLS:** Support `SSLRequest` (`80877103`) upgrading TCP stream via `tokio-rustls` using existing `varta-security` TLS configuration (`tls_client_ca_pem` / mTLS optional). Reject plaintext when `require_tls` is enabled.
- **Authentication:** `SCRAM-SHA-256` or `CleartextPassword` over TLS mapped directly to `Engine::authenticate(Credentials)`. No password bypass.
- **Simple & Extended Query Protocols:**
  - `Query` (`'Q'`): single/multi-statement split -> `Engine::query_with_language(..., QueryLanguage::Sql)` or session txn.
  - `Parse` / `Bind` / `Describe` / `Execute` / `Sync`: server-side prepared statement cache scoped per authenticated `Session` (bounded `max_prepared_statements = 256`), mapping `$1..$N` parameters to `varta_query::Params`.
- **Type Mapping (`OID`):** `BOOL(16)`, `INT8(20)`, `TEXT(25)`, `BYTEA(17)`, `FLOAT8(701)`, `NUMERIC(1700)`, `DATE(1082)`, `TIMESTAMPTZ(1184)`, `JSONB(3802)`.
- **Transactions, SQLSTATE & Cancellation:**
  - `ReadyForQuery` status `'I'` (idle), `'T'` (in txn), `'E'` (failed txn requiring `ROLLBACK`).
  - Map `ErrorCode::Conflict` -> `SQLSTATE 40001`, `AlreadyExists` -> `23505`, `ConstraintViolation` -> `23514`/`23503`, `Unauthenticated` -> `28P01`, `Forbidden` -> `42501`.
  - `CancelRequest` (`80877102`) cancels active `CancelToken` via `(pid, secret_key)`.
- **Connection Pooling, Metadata & Compatibility Matrix:**
  - Stateless `pgbouncer` transaction-pooling compatibility when not holding session-local prepared statements.
  - `pg_catalog` / `information_schema` virtual views (`S03`/`SQLC05`) for JDBC, ODBC, `psycopg`, `pgx`, Prisma/SQLAlchemy, DBeaver/DataGrip.

## 2. Implementation Plan & Proposed ADR (`ADR-0020` Draft)
1. `M17-A`: Crate `crates/varta-pgwire` (`#![forbid(unsafe_code)]`, `tokio` async codec, `SSLRequest`, auth).
2. `M17-B`: Simple Query + `ReadyForQuery` + `SQLSTATE` + `CancelRequest`.
3. `M17-C`: Extended Query (`Parse`/`Bind`/`Describe`/`Execute`/`Sync`) + type OIDs.
4. `M17-D`: Live compatibility suite (`psql`, Python `psycopg`, Go `pgx`, Java JDBC).
