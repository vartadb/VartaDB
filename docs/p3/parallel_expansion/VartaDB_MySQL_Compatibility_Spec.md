# VartaDB MySQL Compatibility Specification (`varta-mysqlwire`)

**Track:** `G` (`p3/parallel-mysql-compat`) | **Status:** `DESIGN_SPEC` (`NO MySQL wire code implemented`)  
**Prerequisites:** Track F (`M17` `pgwire` session/auth/pool pattern) + Track D (`EP02`/`SQLC08` dialect rules) + Owner PRD Expansion Approval

---

## 1. Strategic & Architectural Boundary
- **New Crate:** `crates/varta-mysqlwire` (`#![forbid(unsafe_code)]`, `tokio` async packet codec).
- **Native Preservation:** Adding MySQL wire compatibility **never** alters VartaQL (`.vql`), VartaDB native SQL (`varta-sql` `$1` mode), or the HTTP/JSON API. MySQL dialect translation is an isolated frontend adapter lowering to `varta-ir`.
- **Single-Engine Policy:** Every MySQL session authenticates via `varta-security` and executes through `varta_core::Engine` with full RBAC, masking, `ChainedAuditLog`, and MVCC/SSI enforcement.

## 2. Wire Protocol & Authentication
- **Handshake:** `Protocol::HandshakeV10` advertising `CLIENT_PROTOCOL_41`, `CLIENT_SECURE_CONNECTION`, `CLIENT_SSL`, `CLIENT_DEPRECATE_EOF`, `CLIENT_PS_MULTI_RESULTS` (disabled by default for safety).
- **TLS & Auth:** `SSLRequest` upgrades to `tokio-rustls` (`require_tls` enforced when configured). Support `caching_sha2_password` (primary) and `mysql_native_password` (TLS-only legacy opt-in), mapped to `Engine::authenticate(Credentials)`.
- **Commands:** `COM_PING`, `COM_QUIT`, `COM_INIT_DB` (maps to VartaDB database/tenant context), `COM_QUERY`, `COM_STMT_PREPARE`, `COM_STMT_EXECUTE`, `COM_STMT_CLOSE`, `COM_STMT_RESET`.

## 3. MySQL Dialect, Types & Session Variables
- **Dialect Normalization (Isolated `MysqlDialect` in `varta-mysqlwire` -> `varta-ir`):**
  - Backtick identifier quoting `` `tbl`.`col` `` -> VartaDB identifiers.
  - `?` positional parameters -> `$1..$N` in `varta_query::Params`.
  - `LIMIT offset, count` -> `LIMIT count OFFSET offset`.
  - `AUTO_INCREMENT` -> explicit `BIGINT` + sequence/counter contract (or explicit `UnsupportedFeature` in Phase 1).
  - Unsupported MySQL-specific syntax (`LOCK TABLES`, `ENGINE=MyISAM`, `STRAIGHT_JOIN`, stored routines `DELIMITER`) returns MySQL error `1235` (`ER_NOT_SUPPORTED_YET`) / `SQLSTATE 42000`, never silently ignored.
- **Type Mapping:** `TINYINT(1)` -> `Bool`, `BIGINT`/`INT` -> `Int`, `DOUBLE` -> `Float`, `DECIMAL(p,s)` -> `Decimal`, `VARCHAR`/`TEXT` -> `String`, `BLOB`/`VARBINARY` -> `Bytes`, `DATE` -> `Date`, `DATETIME`/`TIMESTAMP` -> `Timestamp`, `JSON` -> `Document`.
- **Session Variables & Introspection:** Virtual handlers for `SELECT @@version`, `SELECT @@tx_isolation` / `@@transaction_isolation`, `SET NAMES utf8mb4`, `SET sql_mode`, `SHOW DATABASES`, `SHOW TABLES`, `SHOW COLUMNS FROM ...` backed by `varta-catalog` + `INFORMATION_SCHEMA`.

## 4. Target Ecosystem Rollout Plans
1. **Stage 1 (PHP `mysqli` / `PDO_MYSQL`):** `COM_QUERY` + `COM_STMT_PREPARE`/`EXECUTE`, `utf8mb4`, `SQLSTATE 40001` deadlock/serialization mapping (`ER_LOCK_DEADLOCK` `1213` / `40001`).
2. **Stage 2 (WordPress Core Profile):** Requires `WP` core table DDL (`wp_posts`, `wp_options`, `wp_users`, `wp_postmeta`), `INSERT ... ON DUPLICATE KEY UPDATE` (upsert lowering), `SQL_CALC_FOUND_ROWS` or `COUNT(*)` compatibility, and `LIKE` case-insensitivity rules.
3. **Stage 3 (WooCommerce Profile):** Requires Stage 2 + transactional `SELECT ... FOR UPDATE` / SSI row-level conflict semantics, `DECIMAL` order totals, `JSON` metadata indexing, and `INFORMATION_SCHEMA.STATISTICS`. Explicitly `PLANNED` post-Stage 2.
