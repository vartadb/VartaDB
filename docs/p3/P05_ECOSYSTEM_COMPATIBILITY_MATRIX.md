# Track P05 — Ecosystem Compatibility & Interoperability Matrix

- **Status:** `PREPARATION_COMPLETE`
- **Branch:** `p3/parallel-prep`

| Ecosystem Category | Component / Driver | Current Status on `cab81fe` | Evidence / Notes |
| --- | --- | --- | --- |
| **Native SDKs** | Rust (`varta-client`), Python, TypeScript, Go, Java, PHP (`p3/m15-connector-ssi` `b9d27d0`) | **`TESTED` (`PASS`)** | Live-server E2E (`49331000918`), `Serializable`, `SQLSTATE 40001`, bounded retry, TLS |
| **GUI / Admin** | VartaDB-Studio (`p3/m15-studio-ssi` `4d8ddcb`) | **`TESTED` (`PASS`)** | Full workspace `st01..st11`, `ux10`, `ux12`, `ux13` live against `cab81fe` |
| **CLI** | Unified `vartadb` CLI (`varta-cli`) | **`TESTED` (`PASS`)** | `vf028_cli_integration`, SQL + VartaQL, TLS profiles, JSON/CSV/Table |
| **Wire Drivers** | JDBC, ODBC, `psycopg`, `pgx`, `node-postgres` | **`PLANNED` (`M17`)** | Requires `varta-pgwire` (`P02`); not yet implemented |
| **ORMs** | SQLAlchemy, Prisma, TypeORM, Hibernate | **`PLANNED` (`M17` + `SQLC08`)** | Depends on `pgwire` + `INFORMATION_SCHEMA` / `pg_catalog` parity |
| **BI & Admin Tools** | DBeaver, DataGrip, Metabase, Superset, Grafana | **`PLANNED` (`M17`)** | Depends on `pgwire` Extended Query & `pg_catalog` |
| **Connection Pooling** | `pgbouncer` (transaction/session mode) | **`PLANNED` (`M17`)** | HTTP SDKs already pool via `reqwest` / `http.Client` / `undici` |
| **Migration Tools** | VartaDB Migration Toolkit (`P09`) | **`PLANNED`** | Spec prepared in `P09_MIGRATION_TOOLKIT_SPEC.md` |
