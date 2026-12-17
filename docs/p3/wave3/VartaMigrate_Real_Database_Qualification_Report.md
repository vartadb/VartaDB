# Track I — `VartaMigrate` Real Database Qualification Report

**Document ID:** `WAVE3-TRACK-I-001`  
**Status:** `DESIGN_SPEC_ONLY` (`CONDITIONAL_GO` — live PG/MySQL qualification `NOT_RUN` locally)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | `#![forbid(unsafe_code)]`

---

## 1. Scope & Non-Negotiable Source Safety Invariant

`VartaMigrate` (`crates/varta-migrate`) is the standalone CLI/library (`vartadb migrate inspect|run|verify`) for migrating PostgreSQL, MySQL, SQLite, and deterministic synthetic/CSV/NDJSON sources into VartaDB.

> **READ-ONLY SOURCE INVARIANT:** `VartaMigrate` **NEVER** executes `INSERT`, `UPDATE`, `DELETE`, `DROP`, `ALTER`, or lock-escalating DDL against a live source database. Source sessions open strictly in `READ ONLY` mode (`SET TRANSACTION READ ONLY` / `PRAGMA query_only = ON`) with bounded statement timeouts.

---

## 2. Pipeline & Verification Architecture

1. **Discovery (`inspect`):** Introspects tables, PK/UK/FK/CHECK constraints, indexes, and row estimates; emits JSON + Markdown classifying objects as `COMPATIBLE`, `MAPPED_WITH_WARNING` (`SERIAL` -> `BIGINT`), or `UNSUPPORTED` (`ON DELETE CASCADE` pre-`SQLC08`, triggers pre-`EP04`).
2. **Strict Type Mapping:** `DECIMAL(p,s)`/`NUMERIC` -> `Decimal` (zero `f64` coercion), `BOOLEAN` -> `Bool`, `INT*` -> `Int`, `FLOAT`/`DOUBLE` -> `Float`, `TEXT`/`VARCHAR` -> `String`, `BYTEA`/`BLOB` -> `Bytes`, `DATE` -> `Date`, `TIMESTAMP`/`DATETIME` -> `Timestamp` (UTC), `JSON`/`JSONB` -> `Document`/`Array`.
3. **Dry-Run (`--dry-run`):** Validates DDL lowering and sample row conversion with zero target writes.
4. **Resumable Chunked Import (`run`):** Keyset-paginated source reads (`ORDER BY pk > last_pk LIMIT chunk_size`), `request_id` idempotency (`M11`), `migrate_checkpoint.json` resume state, and `SQLSTATE 40001` exponential backoff.
5. **Cryptographic Parity (`verify`) & Rollback:** Row-count parity + deterministic **SHA-256 canonical JSON checksum** comparison; staging-table atomic cutover or `DROP TABLE` rollback on mismatch.

---

## 3. Qualification Matrix (Honest Status)

| Qualification Target | Source Engine | Status on `p3/parallel-prep` | Execution Target |
|---|---|---|---|
| `MIG-01` Synthetic Offline Source (`--synthetic-source pg|mysql|sqlite`) | In-process generator | **`NOT_RUN`** (crate not yet implemented; local build prohibited) | Remote CI (`CI-Standard`) |
| `MIG-02` Real PostgreSQL (`14`/`16`) Live Inspect + Import + SHA-256 | Live PG container | **`NOT_RUN`** (`psql` `NOT_INSTALLED`; no Docker/PG run locally) | Remote CI (`CI-Ecosystem`) |
| `MIG-03` Real MySQL (`8.0`/`8.4`) Live Inspect + Import + SHA-256 | Live MySQL container | **`NOT_RUN`** (`mysql` `NOT_INSTALLED`; no Docker/MySQL run locally) | Remote CI (`CI-Ecosystem`) |
| `MIG-04` Real SQLite (`3.x`) + Crash-Resume (`SIGKILL` mid-chunk) | Local SQLite file | **`NOT_RUN`** (crate not yet implemented) | Remote CI (`CI-Ecosystem`) |

---

## 4. Track I Recommendation
**`CONDITIONAL_GO`** — Architecture, read-only source guardrails, and SHA-256 verification contracts are complete; live qualification executes on Remote CI (Track Q) once `crates/varta-migrate` is implemented.
