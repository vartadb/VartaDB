# Track G: MySQL Wire Protocol v10 & WordPress / WooCommerce Profile (`varta-mysqlwire-proto`)

**Crate:** `crates/varta-mysqlwire-proto` (`#![forbid(unsafe_code)]`)
**External CLI Status (`mysql`, `php`):** `NOT_RUN (tools not installed locally)` — all protocol, auth, prepared-statement, and session-state checks are verified via real Rust loopback TCP integration tests.

---

## 1. Protocol & Security Verification

- **Handshake & Auth:** `HandshakeV10` + `HandshakeResponse41` with `mysql_native_password` challenge/response (`SHA1(pw) XOR SHA1(nonce || SHA1(SHA1(pw)))`). Empty auth, wrong password, and capability downgrade (missing `CLIENT_SECURE_CONNECTION`) are rejected with `ERR_Packet` `1045` (`28000`).
- **Prepared Statements:** `COM_STMT_PREPARE` (`0x16`), `COM_STMT_EXECUTE` (`0x17`), and `COM_STMT_CLOSE` (`0x19`) verified over loopback TCP, including parameter binding and `1243` (`HY000`) error on closed statement handles.
- **Session State:** Tracks `autocommit`, `in_tx` (`SERVER_STATUS_IN_TRANS` / `SERVER_STATUS_AUTOCOMMIT`), and `database` (`USE` / `COM_INIT_DB` / `SELECT DATABASE()` / `SELECT @@autocommit`).

---

## 2. WordPress (`wpdb`) & WooCommerce Compatibility Profile

| WordPress / WooCommerce Pattern | VartaDB Disposition | Notes |
| --- | --- | --- |
| **Connection & Auth (`mysqli` / `PDO_MySQL`)** | `SUPPORTED (proto)` | `HandshakeV10`, `mysql_native_password`, `COM_PING`, `COM_QUIT`, `SET NAMES` / `SET sql_mode` / `SET autocommit`. |
| **Prepared Statements (`$wpdb->prepare`)** | `SUPPORTED (proto)` | `COM_STMT_PREPARE` / `COM_STMT_EXECUTE` / `COM_STMT_CLOSE` wired. |
| **`AUTO_INCREMENT` & `ENGINE=InnoDB`** | `REJECTED (dialect boundary)` | Explicitly rejected (`1235` / `42000`). WordPress/WooCommerce DDL requires a schema-translation adapter (`GENERATED ALWAYS AS IDENTITY`, strip `ENGINE=`/`COLLATE=`) or `varta-migrate` pre-provisioning. |
| **`LOCK TABLES` (WP cron / option locks)** | `REJECTED (dialect boundary)` | Explicitly rejected (`1235` / `42000`); VartaDB uses MVCC/SSI (`BEGIN` / `COMMIT` / `ROLLBACK`). |
| **`INSERT ... ON DUPLICATE KEY UPDATE`** | `UNSUPPORTED (SQL gap)` | Not in `varta-sql` S1/S2; required for WooCommerce `wp_options` / session upserts before full WP support. |
| **`SQL_CALC_FOUND_ROWS` / `FOUND_ROWS()`** | `UNSUPPORTED (SQL gap)` | Deprecated in MySQL 8.0, still used by legacy WP plugins. |
| **`SHOW TABLES` / `SHOW COLUMNS` / `DESCRIBE`** | `PARTIAL` | `INFORMATION_SCHEMA` is in `varta-sql`; `SHOW TABLES` / `DESCRIBE` require SQL/wire rewrite. |

---

## 3. Track G Recommendation

- **Recommendation:** **CONDITIONAL_GO** — Wire protocol v10, `mysql_native_password` challenge/response, `COM_STMT_*`, and session state are verified; productionizing for WordPress/WooCommerce requires an explicit ADR scoping `caching_sha2_password` + `TLS`, `ON DUPLICATE KEY UPDATE`, and `AUTO_INCREMENT` translation.
