# VartaDB PostgreSQL Compatibility Matrix

**Document ID:** `WAVE4-PGWIRE-001`  
**Date:** `2026-12-18`  
**Crate Scope:** `varta-pgwire-proto` (`11/11` proto tests PASS on `3a78af8a7d`) + `varta-engine-adapter`  
**Overall Classification:** `EXPERIMENTAL_PARTIAL` | **Local `psql` Binary:** `NOT_INSTALLED` (`E2E = NOT_RUN`)

---

## 1. Layered Compatibility Matrix

| Layer | Feature / Protocol Element | Classification | Evidence / Gap |
|---|---|---|---|
| **Wire Protocol** | StartupMessage (`v3.0`), ParameterStatus, ReadyForQuery | `EXPERIMENTAL_VERIFIED` | `varta-pgwire-proto` unit/bridge tests (`11/11` PASS) |
| **Wire Protocol** | Auth: Cleartext / MD5 / SCRAM-SHA-256 negotiation | `EXPERIMENTAL_PARTIAL` | Basic auth verified in proto; SCRAM-SHA-256 & TLS ALPN full E2E `NOT_RUN` locally |
| **Wire Protocol** | Simple Query (`Q`) & Extended Query (`Parse`/`Bind`/`Execute`/`Sync`) | `EXPERIMENTAL_VERIFIED` | Bridged to `varta-engine-adapter` (`engine_bridge.rs`) |
| **Wire Protocol** | `COPY IN` / `COPY OUT` bulk streaming, Logical Replication | `NOT_IMPLEMENTED` | Not present in `varta-pgwire-proto` |
| **SQL Dialect** | `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `CREATE TABLE`, `WHERE`, `JOIN`, `GROUP BY`, `ORDER BY` | `EXPERIMENTAL_VERIFIED` | Executed via `varta-sql` (S1/S2) through `varta-engine-adapter` |
| **SQL Dialect** | CTEs (`WITH`), Window Functions, `UPSERT` (`ON CONFLICT`), `RETURNING`, JSONB | `NOT_IMPLEMENTED` / `BLOCKED` | Gated on `EP02`/`SQLC08` and `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` |
| **System Catalog** | `pg_catalog.pg_class`, `pg_type`, `pg_namespace`, `pg_attribute`, `information_schema` | `EXPERIMENTAL_PARTIAL` | Minimal virtual rows in `varta-pgwire-proto`; full introspection incomplete |
| **Drivers** | `psql` CLI, `psycopg`/`asyncpg`, `pgx`/`database/sql`, `node-postgres`, JDBC `pgjdbc` | `NOT_RUN` | `psql`, `go`, `node` = `NOT_INSTALLED` locally; queued for `wave4-real-client-qual.yml` |
| **Applications** | Odoo ORM (`psycopg2` + `pg_catalog` + `FOR UPDATE` + `SAVEPOINT`) | `NOT_IMPLEMENTED` | Blocked by missing `SAVEPOINT`, `ON CONFLICT`, full `pg_catalog`, and `EP02` |

---

## 2. Local vs. Remote CI Verification Boundary

- **Verified in `3a78af8a7d`:** `11/11` `varta-pgwire-proto` tests pass against `varta-engine-adapter` (`varta-core`).
- **Not Verified Locally:** Real `psql` client handshake, TLS 1.3 `sslmode=require`, and third-party driver E2E are **`NOT_RUN`** (`psql = NOT_INSTALLED` on local host).
