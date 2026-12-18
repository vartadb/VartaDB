# VartaDB Real Database Migration Report

**Document ID:** `WAVE4-MIGRATE-001`  
**Date:** `2026-12-18`  
**Crate Scope:** `varta-migrate` (`8/8` tests PASS on `3a78af8a7d`)  
**Classification:** `EXPERIMENTAL_PARTIAL` (Synthetic `PASS`; Live PG/MySQL `NOT_RUN` locally)

---

## 1. Qualification Matrix

| Test / Capability | Classification | Evidence / Gap |
|---|---|---|
| **Synthetic PG/MySQL/SQLite Import** | `EXPERIMENTAL_VERIFIED` | `8/8` `varta-migrate` tests PASS (`engine_bridge.rs` -> `varta-engine-adapter`) |
| **Read-Only Source Guarantee** | `EXPERIMENTAL_VERIFIED` | Importer issues read-only `SELECT` / snapshot reads; never mutates source |
| **SHA-256 Row & Schema Parity** | `EXPERIMENTAL_VERIFIED` | Deterministic per-table row count + SHA-256 digest verification |
| **Fail-Closed Rollback on Error** | `EXPERIMENTAL_VERIFIED` | Transactional staging / abort on checksum mismatch or type error |
| **Unsupported Type Handling** | `EXPERIMENTAL_VERIFIED` | Explicit `UnsupportedType` error (no silent truncation or coercion) |
| **Live PostgreSQL / MySQL E2E** | `NOT_RUN` | `psql`, `mysql`, `docker` = `NOT_INSTALLED` locally; queued for `wave4-real-client-qual.yml` |

---

## 2. Unsupported Source Types (Fail-Closed Inventory)

- **PostgreSQL:** `ARRAY`, `JSONB` (nested indexing), `TSVECTOR`, `GEOMETRY`/`PostGIS`, custom `ENUM`/`DOMAIN`, `BYTEA` > max row cap.
- **MySQL:** `SET`, `ENUM`, `SPATIAL`, `YEAR(2)`, unsigned `BIGINT` values > `i64::MAX` (fail closed rather than overflow).

---

## 3. Next Steps

- Execute `varta-migrate` against live containerized PostgreSQL 16 and MySQL 8.4 instances in Remote CI (`wave4-real-client-qual.yml`).
