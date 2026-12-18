# VartaDB Odoo & WordPress Compatibility Assessment

**Document ID:** `WAVE4-ODOO-WP-001`  
**Date:** `2026-12-18`  
**Overall Classification:** `NOT_IMPLEMENTED` (Application-level compatibility not yet achieved)

---

## 1. Odoo Assessment (PostgreSQL Stack)

- **Target Stack:** Python (`psycopg2`/`psycopg3`), PostgreSQL 14–16 wire protocol, heavy ORM DDL/DML.
- **Required Capabilities vs. Current VartaDB Status:**
  - `varta-pgwire-proto` Simple/Extended Query: `EXPERIMENTAL_VERIFIED` (`11/11` proto tests)
  - Full `pg_catalog` (`pg_class`, `pg_attribute`, `pg_constraint`, `pg_index`, `pg_namespace`): `EXPERIMENTAL_PARTIAL` (minimal virtual rows only)
  - `SAVEPOINT` / `RELEASE SAVEPOINT` / `ROLLBACK TO SAVEPOINT`: `NOT_IMPLEMENTED`
  - `INSERT ... ON CONFLICT DO UPDATE` / `RETURNING`: `NOT_IMPLEMENTED` (`BLOCKED` on `SQLC01` / `EP02`)
  - `SELECT ... FOR UPDATE NOWAIT` / advisory locks (`pg_advisory_lock`): `NOT_IMPLEMENTED`
  - `JSONB` operators (`->>`, `@>`), `ARRAY` columns, `UNACCENT` / full-text search: `NOT_IMPLEMENTED`
- **Odoo Verdict:** **`NOT_IMPLEMENTED`** — Odoo cannot run against VartaDB until `M17` (`varta-pgwire` productionization), `EP02`/`SQLC08`, `SAVEPOINT`, and `pg_catalog` parity are completed.

---

## 2. WordPress Assessment (MySQL Stack)

- **Target Stack:** PHP (`mysqli` / `PDO_MySQL`), MySQL 8.0+ / MariaDB wire protocol, `wpdb` query builder.
- **Required Capabilities vs. Current VartaDB Status:**
  - `varta-mysqlwire-proto` handshake + `mysql_native_password`: `EXPERIMENTAL_VERIFIED` (`10/10` proto tests)
  - `caching_sha2_password` (MySQL 8.0+ default): `NOT_IMPLEMENTED`
  - Backtick quoting, `AUTO_INCREMENT`, `LAST_INSERT_ID()`: `NOT_IMPLEMENTED`
  - `INSERT ... ON DUPLICATE KEY UPDATE`, `REPLACE INTO`: `NOT_IMPLEMENTED`
  - `SHOW FULL COLUMNS`, `SHOW TABLE STATUS`, `INFORMATION_SCHEMA` introspection: `EXPERIMENTAL_PARTIAL`
  - `SQL_CALC_FOUND_ROWS`, `ALTER TABLE ... MODIFY/CHANGE COLUMN`: `NOT_IMPLEMENTED`
- **WordPress Verdict:** **`NOT_IMPLEMENTED`** — WordPress cannot run against VartaDB until `caching_sha2_password`, MySQL DML extensions, and `php` + `mysql` Remote CI E2E qualification are implemented.
