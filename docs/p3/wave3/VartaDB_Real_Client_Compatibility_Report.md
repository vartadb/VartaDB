# Tracks F, G, H, K — Real Client Compatibility & Ecosystem Sync Report

**Document ID:** `WAVE3-TRACK-FGHK-001`  
**Status:** `AUDIT_COMPLETE_E2E_NOT_RUN` (`CONDITIONAL_GO`)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. Honest Local Client & Toolchain Preflight

Direct `command -v` inspection on this host (`aarch64-apple-darwin`, `8c / 8 GiB RAM / ~2.3–2.4 GiB free`):

| Client / Toolchain | Host Status | Live Compatibility Test Status | Reason |
|---|---|---|---|
| `psql` | `NOT_INSTALLED` | **`NOT_RUN`** | Binary missing + `varta-pgwire` (`M17`) is `PLANNED` |
| `mysql` | `NOT_INSTALLED` | **`NOT_RUN`** | Binary missing + `varta-mysqlwire` (Track G) is `PLANNED` |
| `redis-cli` | `NOT_INSTALLED` | **`NOT_RUN`** | Binary missing + `varta-cache` (Track H) is `PLANNED` |
| `pgx` (`Go`) | `go = NOT_INSTALLED` | **`NOT_RUN`** | Go toolchain missing + `varta-pgwire` (`M17`) is `PLANNED` |
| `psycopg` (`Python`) | `python3` installed (`psycopg` driver/server `NOT_RUN`) | **`NOT_RUN`** | `varta-pgwire` (`M17`) is `PLANNED` + no local build |
| `JDBC` (`Java`) | `java` installed (`Maven`/live server `NOT_RUN`) | **`NOT_RUN`** | `varta-pgwire` (`M17`) is `PLANNED` + no local build |
| `PHP` (`PDO`/`mysqli`/SDK) | `php = NOT_INSTALLED` | **`NOT_RUN`** | PHP CLI missing + `varta-mysqlwire` `PLANNED` |
| `Go` (`VartaDB-Connector`) | `go = NOT_INSTALLED` | **`NOT_RUN`** | Go toolchain missing + no local server build |
| `Node.js` (`TypeScript` SDK) | `node = NOT_INSTALLED` | **`NOT_RUN`** | Node.js/npm missing + no local server build |

> **Strict Honesty Rule:** Mock unit tests inside `VartaDB-Connector` (`python`/`java`) and compile-only checks are **never** reported as live E2E passes. All 9 client/wire rows above remain **`NOT_RUN`** until executed against a live `varta-server` on Remote CI (Track Q).

---

## 2. `VartaDB-Studio` & `VartaDB-Connector` Synchronization Status

### `VartaDB-Studio` (`/Users/daniel/DEV/VartaDB-Studio`, `p3/td02-studio-vartarules` @ `e24ebad`)
- **`.agg()` vs `.aggregate()` Alignment:** Verified `0` occurrences of `.agg(` in `crates/` and `web/src/`; Studio already emits `.aggregate(...)` across `query_ir.rs`, `grammar.ts`, `vartaql-adapter/index.ts`, `ai_assistant.rs`, and `qb_p7_ai_assistant_e2e.rs`.
- **Implemented Coverage:** `M15` SSI (`serializable_isolation`), `M14` branches/`AS OF`, and `TD02` VartaRules (`CreateRule`/`DropRule`/`ListRules`).
- **Remaining Gaps:**
  - Dirty `M Cargo.lock` in working tree requires clean resolution.
  - `crates/studio-server/Cargo.toml` couples to `../../../VARTADB/crates/*` rather than a versioned workspace/tag.
  - Missing UI/adapter support for `TD03` (`VartaUndo`), `EP03` (`VartaScript`), `M16-B` cluster topology, and Enterprise (`VartaShield`/`VartaVault`/`VartaSentinel`).

### `VartaDB-Connector` (`/Users/daniel/DEV/VartaDB-Connector`, `p3/m15-connector-ssi` @ `b9d27d0`)
- **Implemented Coverage:** `M15` SSI (`Serializable`, `SQLSTATE 40001` detection, `capabilities()`, bounded retry) across `Rust`, `Python` (`0.2.0`), `Go`, `Java` (`0.1.0-alpha`), `PHP`, and `TypeScript` (`0.2.0`).
- **Remaining Gaps:**
  - Version alignment (`Java` `0.1.0-alpha`, unversioned `Go`/`PHP` -> `0.2.0` / `v0.2.0-alpha.1`).
  - Typed helpers for `M14` (`branch`, `AS OF`), `TD02` (`VartaRules`), and `EP03` (`VartaScript`) pending server API stabilization.
  - Live 6-SDK E2E matrix against `varta-server` (`NOT_RUN`, scheduled for Track Q Remote CI).

---

## 3. Track F/G/H/K Readiness & Recommendation

- **Track F (`varta-pgwire` `M17`):** Design spec ready (`Parse`/`Bind`/`Execute`, `SCRAM-SHA-256`, `pg_catalog`, `SQLSTATE`); implementation gated on Phase 3 GO + Remote CI.
- **Track G (`varta-mysqlwire`):** Design spec ready (`HandshakeV10`, `caching_sha2_password`, `MysqlDialect`); gated on Track F stabilization + owner PRD-EXP-01 approval.
- **Track H (`VartaCache` `RESP2`/`RESP3`):** Design spec ready (strict DB-cache isolation, bounded memory); gated on owner PRD-EXP-02 approval.
- **Recommendation:** **`CONDITIONAL_GO`** — proceed to Remote CI (Track Q) for live 6-SDK and wire-protocol qualification once Phase 3 tracks are approved.
