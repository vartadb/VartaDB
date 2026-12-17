# Track J — `VartaLab` Application Compatibility Farm Report

**Document ID:** `WAVE3-TRACK-J-001`  
**Status:** `SPECIFICATION_COMPLETE` (`CONDITIONAL_GO` — `S-1G` local only; `>=10 GB` & missing-runtime profiles `NOT_RUN` / `NO_GO` locally)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. Farm Architecture (`tools/varf` / `VartaLab`)

`VartaLab` is the deterministic (`seed = 42`) application compatibility farm inside `tools/varf`. It validates VartaDB end-to-end across **9 synthetic application profiles** (`VL-01`..`VL-09`) and **2 future full-stack ERP/CMS profiles** (`Odoo` and `WordPress`), strictly separating `PHYSICAL`, `SIMULATED`, and `ANALYTICAL` outputs.

---

## 2. 9 Synthetic Application Profiles (`VL-01`..`VL-09`)

| Profile ID | Domain | Primary DB Capabilities Tested | Correctness & Security Oracle | Local Status (`p3/parallel-prep`) |
|---|---|---|---|---|
| `VL-01` | **Go REST API (OLTP CRUD + Keyset Pagination)** | `varta-server`/`pgwire`, unique keys, keyset pagination, idempotent `POST` | In-memory map parity; zero plaintext tokens in `ChainedAuditLog` | `NOT_RUN` (`go = NOT_INSTALLED`) |
| `VL-02` | **Digital Signage (Conceptual `PI3`/`beeb.ly`-Style)** | Heartbeat `UPDATE`s, `CdcStore` (`ADR-0017`), `M14` CoW branch preview, `AS OF` | Committed `proof_of_play` == `CdcStore` `main` count; `RowFieldPolicy` org isolation | `NOT_RUN` (local build prohibited) |
| `VL-03` | **Social Platform (Zipfian Fan-Out & Counters)** | Joins, `.aggregate()`, `M15` SSI (`40001` retry), `EncryptedSpillSorter` | Exact `COUNT(likes)` == counter after bounded retries; blocked-user `VQL11` filter | `NOT_RUN` (local build prohibited) |
| `VL-04` | **E-Commerce Storefront (Inventory & Checkout)** | `Decimal` (`RoundingMode::Down`), `CHECK (>= 0)`, `ADR-0015` FK, `M15` SSI | Zero oversell (`SUM(sold) + remaining == initial`); `SIGKILL` leaves zero orphans | `NOT_RUN` (local build prohibited) |
| `VL-05` | **Double-Entry Banking Ledger (`FMC` Core)** | Exact `Decimal`, `M15` SSI, `TD02` VartaRules, `ChainedAuditLog`, `VartaVault` PITR | `SUM(postings) == 0`; `elle` `:strict-serializable`; cross-group `M16-B` fails closed | `NOT_RUN` (local build prohibited) |
| `VL-06` | **PostgreSQL ORM (SQLAlchemy/Prisma-Style)** | `varta-pgwire` (`M17`), `Parse`/`Bind`/`Execute`, `pg_catalog`, `RETURNING` (`EP02`) | Differential result parity vs PG reference; `40001` SQLSTATE parity | `NOT_RUN` (`M17` `PLANNED`; `psql` missing) |
| `VL-07` | **PHP / MySQL CMS (`PDO`/`mysqli`-Style)** | `varta-mysqlwire` (Track G), `LIMIT offset, count`, PHP `VartaClient` | Differential result parity vs MySQL reference; zero SQLi | `NOT_RUN` (`php` missing; Track G `PLANNED`) |
| `VL-08` | **Redis-Compatible Cache (`VartaCache`)** | `RESP2`/`RESP3` `GET`/`SET EX`/`INCR`/`MGET`, LRU/LFU eviction, `max_memory_bytes` | RSS <= cap; cold restart leaves `VDBS` completely unaffected | `NOT_RUN` (`redis-cli` missing; Track H `PLANNED`) |
| `VL-09` | **BI & Analytical Reporting (TPC-H-Inspired)** | Multi-way joins, `GROUP BY`, `EncryptedSpillSorter`, `M14` `AS OF`, `EP02` windows | Exact aggregate parity vs reference; `CancelToken` cleans spill files | `S-1G` local only (prior `PASS`); `S-10G` `NO_GO` locally |

---

## 3. Future Full-Stack Profiles (`Odoo` & `WordPress`)

| Profile | Stack | Blocking Prerequisites | Execution Target |
|---|---|---|---|
| **Odoo Profile** | Python + `psycopg` -> `varta-pgwire` (`M17`) | `M17` `varta-pgwire` (`Parse`/`Bind`/`Execute`, `pg_catalog`), `EP01` views, `EP02` CTEs/windows/`RETURNING`, `SQLC08` DDL/`ON DELETE CASCADE`, `M15` `40001` | Remote CI (`CI-Ecosystem` + `S-10G` runner) |
| **WordPress Profile** | PHP + `mysqli`/`PDO` -> `varta-mysqlwire` (Track G) | Track G `varta-mysqlwire` (`PRD-EXP-01`), `INSERT ... ON DUPLICATE KEY UPDATE`, `LAST_INSERT_ID()`, `EP01` views | Remote CI (`CI-Ecosystem` runner) |

---

## 4. Track J Recommendation
**`CONDITIONAL_GO`** — All 9 synthetic profiles and 2 future profiles are specified with deterministic oracles; physical execution is routed to Remote CI (Track Q) to respect the `2.3–2.4 GiB` local disk limit.
