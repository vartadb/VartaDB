# Track P09 — Migration Toolkit Specification

- **Status:** `PREPARATION_COMPLETE` (`PROPOSED` — `NO engine modifications`)
- **Branch:** `p3/parallel-prep`

## Supported Sources & Pipeline
- **Sources:** PostgreSQL (SQL dump / live `SELECT`), SQLite (`.sqlite` / `.db`), MySQL (SQL dump), JSON / NDJSON, CSV.
- **Pipeline Stages:**
  1. **Schema Inspection & Conversion:** Map source DDL to VartaDB `CollectionSchema` + `PRIMARY KEY` (required in VartaDB) + `UNIQUE` / `CHECK` / `FOREIGN KEY`. Report unsupported constructs (`SERIAL` -> explicit `BIGINT`, triggers `EP04`, `ON DELETE CASCADE` `SQLC08`) before execution.
  2. **Type Compatibility:** Strict mapping (`DECIMAL(p,s)` -> `Decimal`, `TEXT/VARCHAR(N)` -> `String`, `BYTEA` -> `Bytes`, `DATE`/`TIMESTAMP` -> `Date`/`Timestamp`) — never silent `f64` coercion for monetary columns.
  3. **Batched Transactional Load & Validation:** Chunked `INSERT`s with `request_id` idempotency, row-count + SHA-256 canonical JSON checksum verification.
  4. **Rollback:** Transactional staging collection or `DROP TABLE` cleanup on validation mismatch.
