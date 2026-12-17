# VartaMigrate Architecture Specification (`varta-migrate`)

**Track:** `I` (`p3/parallel-vartamigrate`) | **Status:** `DESIGN_SPEC` (`NO varta-migrate code implemented`)  
**Builds On:** `docs/p3/P09_MIGRATION_TOOLKIT_SPEC.md`, `S03`, `S10`, `M11`

---

## 1. Purpose & Source Safety Invariant
`VartaMigrate` (`crates/varta-migrate`, `#![forbid(unsafe_code)]`) is a standalone CLI and library for **safe, verifiable, resumable migration** from PostgreSQL, MySQL, SQLite, and synthetic/JSON/NDJSON/CSV sources into VartaDB.

> **READ-ONLY SOURCE SAFETY INVARIANT:** `VartaMigrate` **NEVER** executes `INSERT`, `UPDATE`, `DELETE`, `DROP`, `ALTER`, or lock-escalating DDL against a live source database. Source connections use `READ ONLY` transactions (`SET TRANSACTION READ ONLY` / `PRAGMA query_only = ON`) with bounded statement timeouts.

## 2. Pipeline Stages
1. **Discovery & Compatibility Report (`vartadb migrate inspect`):**
   - Introspects source tables, columns, primary/unique/foreign keys, `CHECK` constraints, indexes, and estimated row counts.
   - Emits a machine-readable JSON + Markdown **Compatibility Report** classifying every object as `COMPATIBLE`, `MAPPED_WITH_WARNING` (e.g., `SERIAL` -> `BIGINT`), or `UNSUPPORTED` (e.g., stored triggers/procedures before `EP04`, `ON DELETE CASCADE` before `SQLC08`).
2. **Strict Type Mapping:**
   - `DECIMAL(p,s)`/`NUMERIC` -> `Decimal` (never silent `f64` coercion).
   - `BOOLEAN` -> `Bool`; `INT*` -> `Int`; `FLOAT`/`DOUBLE` -> `Float`.
   - `TEXT`/`VARCHAR` -> `String`; `BYTEA`/`BLOB` -> `Bytes`.
   - `DATE` -> `Date`; `TIMESTAMP`/`DATETIME` -> `Timestamp` (UTC normalized).
   - `JSON`/`JSONB` -> `Document` / `Array`.
3. **Dry-Run Mode (`--dry-run`):**
   - Validates DDL translation, type conversion, and sample row parsing without writing to the target VartaDB instance.
4. **Resumable Chunked Import (`vartadb migrate run`):**
   - Keyset-paginated source reads (`ORDER BY pk > last_pk LIMIT chunk_size`, avoiding `OFFSET` drift).
   - Writes to VartaDB via bounded batches using `request_id` idempotency (`M11`) and local checkpoint state (`migrate_checkpoint.json`) so interrupted runs resume cleanly without duplicates.
   - Configurable concurrency bounded by target `ExecutionLimits` and `SQLSTATE 40001` exponential backoff.
5. **Verification & Rollback:**
   - Row-count parity + deterministic **SHA-256 canonical JSON checksum** comparison between source query stream and target VartaDB collection.
   - Supports staging-table load + atomic rename/cutover or clean `DROP TABLE` rollback on checksum mismatch.

## 3. Synthetic Database Fixtures
- Includes a deterministic synthetic dataset generator (`--synthetic-source pg|mysql|sqlite`) for testing migration pipelines offline on constrained hosts without requiring external production databases.
