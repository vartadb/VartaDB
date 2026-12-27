# Track F: PostgreSQL Wire Protocol v3 Compatibility Matrix (`varta-pgwire-proto`)

**Crate:** `crates/varta-pgwire-proto` (`#![forbid(unsafe_code)]`)
**External CLI Status (`psql`):** `NOT_RUN (tool not installed locally)` — all protocol, auth, concurrency, transaction-state, and `pg_catalog` checks are verified via real Rust loopback TCP integration tests.

---

## 1. Wire Protocol v3 & Feature Matrix

| Capability | Status | Details & Verification |
| --- | --- | --- |
| **Startup & Framing** | `SUPPORTED` | Protocol v3 (`196608`), `StartupMessage`, `SSLRequest` (`N` or `S` hook), `CancelRequest` (`80877102`) with `(pid, secret)` registry, bounded `max_packet_bytes`. |
| **Authentication** | `PARTIAL` | `AuthenticationOk` (trust) and `AuthenticationCleartextPassword` (`28P01` `FATAL` on mismatch + connection close) verified. `SCRAM-SHA-256` / `MD5` / TLS `rustls` wiring deferred to production `varta-server` ADR. |
| **Simple Query (`Q`)** | `SUPPORTED` | `RowDescription` (`T`), `DataRow` (`D`), `CommandComplete` (`C`), `EmptyQueryResponse` (`I`), `ErrorResponse` (`E`), `ReadyForQuery` (`Z`). |
| **Extended Query (`P`/`B`/`D`/`E`/`S`)** | `SUPPORTED` | `Parse` (`1`), `Bind` (`2`), `Describe` (`T`/`n`), `Execute` (`D`/`C`), `Sync` (`Z`), `Close` (`3`) with `$1` parameter binding. |
| **Transaction State (`ReadyForQuery`)** | `SUPPORTED` | Transitions `I` (Idle) -> `T` (InTransaction on `BEGIN`/`START TRANSACTION`) -> `E` (FailedTransaction on error inside tx, rejecting non-`ROLLBACK` with SQLSTATE `25P02`) -> `I` (on `COMMIT`/`ROLLBACK`). |
| **SQLSTATE Mapping** | `SUPPORTED` | `28P01` (auth failure), `25P02` (in failed tx), `42P01` (undefined table), `42601` (syntax error), `0A000` (unsupported feature: `CREATE EXTENSION`, `LOCK TABLE`), `57014` (query canceled). |
| **`pg_catalog` & Introspection** | `PARTIAL` | `pg_catalog.pg_namespace`, `pg_catalog.pg_type`, `pg_catalog.pg_class`, `SELECT VERSION()`, `SELECT CURRENT_DATABASE()`, `SHOW server_version`. Remaining `pg_catalog.*` views (`pg_attribute`, `pg_index`, `pg_proc`) planned for driver/ORM parity. |
| **Type OIDs (`PgTypeOid`)** | `SUPPORTED` | `Bool` (16), `Bytea` (17), `Int8` (20), `Int4` (23), `Text` (25), `Float8` (701), `Date` (1082), `Timestamp` (1114), `Numeric` (1700). |
| **COPY / Replication / LISTEN-NOTIFY** | `UNSUPPORTED` | `COPY IN/OUT`, logical replication slots, and async `NotificationResponse` are out of prototype scope. |
| **External `psql` CLI Test** | `NOT_RUN` | `psql` binary not installed on host; loopback TCP tests cover framing, auth, concurrency (8 clients), malformed packets, tx rollback, SQLSTATEs, and `pg_catalog`. |

---

## 2. Track F Recommendation

- **Recommendation:** **GO** — Ready for `varta-server` integration ADR (adding `rustls` TLS + `SCRAM-SHA-256` auth + `varta-sql` / `varta-ir` query dispatch).
