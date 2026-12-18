# VartaDB MySQL Compatibility Matrix

**Document ID:** `WAVE4-MYSQL-001`  
**Date:** `2026-12-18`  
**Crate Scope:** `varta-mysqlwire-proto` (`10/10` proto tests PASS on `3a78af8a7d`) + `varta-engine-adapter`  
**Overall Classification:** `EXPERIMENTAL_PARTIAL` | **Local `mysql` Binary:** `NOT_INSTALLED` (`E2E = NOT_RUN`)

---

## 1. Protocol & Feature Compatibility Matrix

| Component | Feature / Capability | Classification | Evidence / Gap |
|---|---|---|---|
| **Handshake** | Initial Handshake v10, Capability Flags, `OK_Packet` / `ERR_Packet` | `EXPERIMENTAL_VERIFIED` | `varta-mysqlwire-proto` (`10/10` tests PASS) |
| **Authentication** | `mysql_native_password` (legacy) | `EXPERIMENTAL_VERIFIED` | Implemented in `varta-mysqlwire-proto` (`server.rs`) |
| **Authentication** | `caching_sha2_password` (MySQL 8.0+ default) | `NOT_IMPLEMENTED` | Legacy `mysql_native_password` only; required for modern MySQL 8/9 clients |
| **Query & Stmts** | `COM_QUERY` text protocol, `COM_PING`, `COM_QUIT` | `EXPERIMENTAL_VERIFIED` | Bridged to `varta-engine-adapter` (`engine_bridge.rs`) |
| **Prepared Stmts** | `COM_STMT_PREPARE`, `COM_STMT_EXECUTE`, `COM_STMT_CLOSE` | `EXPERIMENTAL_PARTIAL` | Basic binary parameter binding in proto; complex types & cursors incomplete |
| **Dialect & Catalog** | `SHOW TABLES`, `SHOW DATABASES`, `SELECT @@version`, `INFORMATION_SCHEMA` | `EXPERIMENTAL_PARTIAL` | Subset handled in `engine_bridge.rs`; full `INFORMATION_SCHEMA` missing |
| **SQL Features** | Backtick identifiers, `AUTO_INCREMENT`, `ON DUPLICATE KEY UPDATE`, `REPLACE INTO` | `NOT_IMPLEMENTED` | Core `varta-sql` uses standard SQL S1/S2; MySQL-specific DML extensions absent |
| **Applications** | WordPress (`wpdb` / `mysqli` / `PDO_MySQL`) | `NOT_IMPLEMENTED` | Blocked by `caching_sha2_password`, `ON DUPLICATE KEY UPDATE`, `SQL_CALC_FOUND_ROWS`, `ALTER TABLE` |

---

## 2. Local vs. Remote CI Verification Boundary

- **Verified in `3a78af8a7d`:** `10/10` `varta-mysqlwire-proto` tests pass against `varta-engine-adapter`.
- **Not Verified Locally:** Real `mysql` CLI, `mysqli`, and `PDO_MySQL` E2E tests are **`NOT_RUN`** (`mysql` and `php` = `NOT_INSTALLED` locally).
