# Wave 6 — Isolated WordPress & Odoo Compatibility Assessment (Section 11)

**Document ID:** `WAVE6-WP-ODOO-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | **License:** `Apache-2.0`  
**Overall Application Classification:** `NOT_IMPLEMENTED` (Application-level compatibility not yet achieved)  
**Normative Gate:** `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` (`EP02`/`SQLC08` remain `BLOCKED`)

---

## 1. Non-Bypass Governance Rule

WordPress and Odoo compatibility **MUST NOT** be simulated by silently dropping unsupported SQL clauses, faking `SAVEPOINT` rollbacks, or bypassing `varta-ir` / `varta-txn` / `varta-security`. Every missing dialect feature, wire auth exchange, or catalog table MUST fail closed with explicit `ErrorCode::UnsupportedFeature` / `SQLSTATE` diagnostics until implemented natively.

---

## 2. Odoo Compatibility Profile (PostgreSQL Stack)

### 2.1 Target Stack & Dependency Discovery
- **Runtime / Driver:** Python 3.10+ with `psycopg2` (`2.9.x`) or `psycopg` (`3.x`).
- **Wire Protocol:** PostgreSQL v3 (`varta-pgwire-proto`, `EXPERIMENTAL_PARTIAL` — `psql` and `psycopg2` basic `CREATE`/`INSERT`/`SELECT` **PASS** in Remote CI `50203597456` after `ParameterStatus` `client_encoding=UTF8` fix).
- **Odoo ORM (`odoo.sql_db` / `BaseModel`) Core Dependencies:**
  1. **Catalog & Introspection:** `pg_catalog.pg_class`, `pg_attribute`, `pg_constraint`, `pg_index`, `pg_namespace`, `pg_type`, `pg_depend`, `information_schema.tables/columns`, `current_database()`, `version()`.
  2. **Transaction Control:** `SAVEPOINT`, `RELEASE SAVEPOINT`, `ROLLBACK TO SAVEPOINT` (used pervasively by Odoo ORM `_cr.savepoint()`).
  3. **DML & Upsert:** `INSERT INTO ... VALUES ... ON CONFLICT (...) DO UPDATE SET ... RETURNING id`, `RETURNING` on `INSERT`/`UPDATE`/`DELETE`, `DEFAULT VALUES`.
  4. **Locking & Concurrency:** `SELECT ... FOR UPDATE [NOWAIT | SKIP LOCKED]`, `pg_try_advisory_lock()`, `pg_advisory_unlock()`.
  5. **Types & Operators:** `SERIAL` / `BIGSERIAL` sequences, `JSONB` (`->>`, `@>`, `?`), `ARRAY` (`ANY(%s)`), `ILIKE`, `UNACCENT`, `tsvector`/`tsquery`.
  6. **DDL:** `ALTER TABLE ... ADD COLUMN / ALTER COLUMN / ADD CONSTRAINT ... ON DELETE CASCADE`.

### 2.2 Odoo Qualification Criteria (`PASS` / `FAIL` / `NOT_RUN` / `BLOCKED`)

| Check ID | Scope | Current Status | Pass / Fail / Blocked / Not-Run Criteria |
|---|---|---|---|
| `ODOO-01` | `psycopg2` handshake, `ParameterStatus`, Simple Query | **`PASS`** (`50203597456`) | **PASS** when `psycopg2.connect()` + `CREATE`/`INSERT`/`SELECT` succeed without protocol hang. |
| `ODOO-02` | `psycopg2` Extended Query (`Parse`/`Bind`/`Execute`) + `typoid` | **`NOT_RUN`** | **NOT_RUN** in real-client CI for Odoo ORM parameter types (`bool`, `int8`, `numeric`, `timestamptz`, `bytea`). |
| `ODOO-03` | `pg_catalog` full ORM schema reflection | **`FAIL` / `NOT_IMPLEMENTED`** | **FAIL** until native `pg_class`/`pg_attribute`/`pg_constraint`/`pg_index`/`pg_namespace` virtual tables are exposed in `varta-query`. |
| `ODOO-04` | Native `SAVEPOINT` / `ROLLBACK TO SAVEPOINT` | **`NOT_IMPLEMENTED`** | **FAIL** if wrapper-only; **PASS** only when `varta-txn` natively rolls back uncommitted write-sets to savepoint checkpoint. |
| `ODOO-05` | `ON CONFLICT DO UPDATE` + `RETURNING` + `FOR UPDATE NOWAIT` | **`BLOCKED`** | **BLOCKED** by `SQLC01` / `EP02` (`varta-sql` fails closed with `UnsupportedFeature`). |
| `ODOO-06` | Isolated Odoo boot (`odoo-bin -i base --stop-after-init`) | **`NOT_RUN`** | **NOT_RUN**; gated on `ODOO-01..05` all reaching `PASS` in an isolated ephemeral CI container. |

---

## 3. WordPress Compatibility Profile (MySQL Stack)

### 3.1 Target Stack & Dependency Discovery
- **Runtime / Driver:** PHP 8.2+ (`mysqli` and `PDO_MySQL` via `mysqlnd`).
- **Wire Protocol:** MySQL 8.0+ / MariaDB (`varta-mysqlwire-proto`, `EXPERIMENTAL_PARTIAL` — `mysql` CLI 8.4 `--ssl-mode=DISABLED` **PASS** in `50203597456`; PHP `mysqli`/`PDO` **FAIL** with exit 124 timeout in `50203597456` because `mysqlnd` stalls on `caching_sha2_password` / `AuthMoreData` exchange when `require_password: None`).
- **WordPress (`wpdb` / `wp-admin/install.php`) Core Dependencies:**
  1. **Wire Auth:** `caching_sha2_password` (default in MySQL 8.0+ / PHP `mysqlnd`) or full `mysql_native_password` capability negotiation (`CLIENT_PLUGIN_AUTH` + `AuthSwitchRequest`).
  2. **Lexical & DDL:** Backtick identifier quoting (`` `wp_options` ``), `AUTO_INCREMENT`, `ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci`, `ALTER TABLE ... CHANGE/MODIFY COLUMN`, `CREATE TABLE IF NOT EXISTS`.
  3. **DML & Built-ins:** `LAST_INSERT_ID()`, `INSERT ... ON DUPLICATE KEY UPDATE`, `REPLACE INTO`, `SQL_CALC_FOUND_ROWS` + `FOUND_ROWS()`, `SHOW FULL COLUMNS FROM ...`, `SHOW TABLE STATUS LIKE ...`, `SELECT @@version`, `SET NAMES utf8mb4`.

### 3.2 WordPress Qualification Criteria (`PASS` / `FAIL` / `NOT_RUN` / `BLOCKED`)

| Check ID | Scope | Current Status | Pass / Fail / Blocked / Not-Run Criteria |
|---|---|---|---|
| `WP-01` | `mysql` CLI 8.4 (`--ssl-mode=DISABLED`) basic SQL | **`PASS`** (`50203597456`) | **PASS** when `CREATE TABLE`, `INSERT`, `SELECT` succeed against `varta-mysqlwire-proto`. |
| `WP-02` | PHP `mysqli` / `PDO_MySQL` (`mysqlnd`) handshake | **`FAIL`** (`50203597456`, exit `124`) | **FAIL** until `varta-mysqlwire-proto` completes `caching_sha2_password` / `mysql_native_password` `AuthSwitchRequest` cleanly without `mysqlnd` stall. |
| `WP-03` | Backtick quoting, `AUTO_INCREMENT`, `LAST_INSERT_ID()` | **`NOT_IMPLEMENTED`** | **FAIL** until `varta-sql` (or scoped MySQL dialect frontend) + `varta-catalog` sequence support are implemented natively. |
| `WP-04` | `ON DUPLICATE KEY UPDATE`, `REPLACE INTO`, `SHOW FULL COLUMNS` | **`NOT_IMPLEMENTED`** | **BLOCKED** / **NOT_IMPLEMENTED**; must fail closed without silent clause stripping. |
| `WP-05` | Isolated WordPress install (`wp core install` + `wp post create`) | **`NOT_RUN`** | **NOT_RUN**; gated on `WP-01..04` all reaching `PASS` in an isolated ephemeral CI container. |

---

## 4. Conclusion

Both **WordPress** and **Odoo** remain **`NOT_IMPLEMENTED`** at the application level. Priority remediation for WordPress unblocking is `WP-02` (`mysqlnd` auth handshake fix in `varta-mysqlwire-proto`), while Odoo unblocking requires `M17` (`varta-pgwire` productionization), native `SAVEPOINT` in `varta-txn`, native `pg_catalog`, and `SQLC01`/`EP02` resolution (`ODOO-05`).
