# Track L — `VartaLab` Application Compatibility & Qualification Lab (VARF Subsystem)

**Document ID:** `WAVE2-TRACK-L-001`  
**Status:** `SPECIFICATION_COMPLETE` (`DESIGN_SPEC_ONLY` — no local execution of `>=10 GB` or missing-runtime fixtures)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. VartaLab Subsystem Architecture

`VartaLab` is a dedicated `tools/varf` subsystem that validates VartaDB against **9 synthetic end-to-end application fixtures** (`VL-01`..`VL-09`) plus **2 future full-stack ERP/CMS profiles** (`Odoo` & `WordPress`). Every fixture is deterministic (`seed = 42`), enforces single-engine `varta-ir` routing, and separates `PHYSICAL`, `SIMULATED`, and `ANALYTICAL` outputs.

---

## 2. Synthetic Application Fixtures (`VL-01`..`VL-09`)

### `VL-01`: Go REST API Service (OLTP CRUD + Pagination)
- **Schema:** `users(id, email, role, created_at)`, `sessions(id, user_id, token_hash, expires_at)`, `api_keys(id, user_id, prefix, revoked)`.
- **Data Generator:** Deterministic synthetic users (`10k–1M`), keyset-indexed timestamps, unique email/token hashes.
- **Workload:** HTTP REST CRUD + keyset-paginated `SELECT ... WHERE created_at > $1 ORDER BY created_at LIMIT 50` + token lookup.
- **Required DB Capabilities:** `varta-server` HTTP/JSON or `pgwire`, unique constraints, keyset pagination, parameterized queries.
- **Txn Semantics:** `SnapshotIsolation` for reads/writes; idempotent `POST` via `idempotency_key`.
- **Correctness Oracle:** Reference in-memory map + monotonic keyset page parity (zero duplicates/skips).
- **Compat Assertions:** Go `VartaDB-Connector` SDK (`VartaError.SQLState`, `capabilities()`).
- **Perf Metrics:** p50/p95/p99 query latency, req/s, RSS, zero 5xx errors.
- **Security:** `VQL11` RBAC tenant isolation; zero plaintext tokens in `ChainedAuditLog`.
- **Recovery:** Mid-write `SIGKILL` + WAL replay -> zero committed key loss.
- **Unsupported Features (Fail-Closed):** Missing `go` toolchain locally (`NOT_RUN` on MacBook).

### `VL-02`: Digital Signage Platform (Conceptual `PI3` / `beeb.ly`-Style — Synthetic Only)
- **Schema:** `screens(id, org_id, status, last_heartbeat)`, `playlists(id, org_id, version, schedule_json)`, `proof_of_play(id, screen_id, media_id, played_at)`.
- **Data Generator:** Synthetic fleet (`1,000` screens, `50` playlists, `100k` proof-of-play events). *(Conceptual inspiration only; zero proprietary code/assets.)*
- **Workload:** High-frequency heartbeat `UPDATE`s + append-only `proof_of_play` `INSERT`s + `CdcStore` schedule push.
- **Required DB Capabilities:** `varta-vql` / `varta-sql`, `CdcStore` (`ADR-0017`), `M14` CoW branch for staged playlist preview.
- **Txn Semantics:** `SnapshotIsolation` for heartbeats; `M14` branch isolation for draft vs `main` schedules.
- **Correctness Oracle:** Exact count of committed `proof_of_play` events == `CdcStore` emitted events on `main`.
- **Compat Assertions:** `M14` `AS OF` snapshot read matches pre-publish state.
- **Perf Metrics:** Heartbeat write throughput, CDC lag p99, WAL fsync latency.
- **Security:** Org-level `RowFieldPolicy` prevents cross-org screen enumeration (`VQL11`).
- **Recovery:** Power-loss simulation mid-playlist publish -> atomic rollback or full commit (`RPO = 0`).
- **Unsupported Features:** Binary media blob storage > `VDBS` record limits (out of scope; metadata only).

### `VL-03`: Social Platform (Fan-Out, Feeds & Counters)
- **Schema:** `profiles(id, handle)`, `follows(follower_id, followee_id)`, `posts(id, author_id, body, created_at)`, `likes(post_id, user_id)`.
- **Data Generator:** Zipfian follower graph (`alpha = 1.2`) to induce hot-key contention.
- **Workload:** Mixed timeline reads (`JOIN`/`IN`), post inserts, concurrent like/unlike mutations.
- **Required DB Capabilities:** Join execution, `GROUP BY` / `.aggregate()`, unique composite keys `(post_id, user_id)`.
- **Txn Semantics:** `Serializable` (`M15` SSI) for like-count consistency or guarded mutations (`ADR-0010`).
- **Correctness Oracle:** Exact `COUNT(likes)` == materialized like counter after bounded `40001` retries.
- **Compat Assertions:** `SQLSTATE 40001` retry parity across Python/TS/Rust clients.
- **Perf Metrics:** Contention abort rate, tail p99 under Zipfian hot-spot, `EncryptedSpillSorter` spill bytes.
- **Security:** Blocked-user `RowFieldPolicy` filter on timeline reads.
- **Recovery:** Crash during hot-key burst -> zero negative or phantom counts.
- **Unsupported Features:** Full-text inverted index / graph recursive CTEs (`EP02` planned).

### `VL-04`: E-Commerce Storefront (Inventory, Cart & Order Checkout)
- **Schema:** `products(id, sku, stock_qty, price_dec)`, `orders(id, user_id, total_dec, status)`, `order_items(order_id, product_id, qty, unit_price_dec)`.
- **Data Generator:** `10k` SKUs with `Decimal` prices and bounded stock (`1..100` units).
- **Workload:** Concurrent flash-sale checkouts decrementing `stock_qty` + creating `orders`/`order_items`.
- **Required DB Capabilities:** `Decimal` (`RoundingMode::Down`), `CHECK (stock_qty >= 0)`, FK referential integrity (`ADR-0015`).
- **Txn Semantics:** `Serializable` (`M15` SSI) + `ADR-0015` commit-time FK validation.
- **Correctness Oracle:** `SUM(order_items.qty) + remaining_stock == initial_stock` (zero oversell).
- **Compat Assertions:** `ConstraintViolation` on negative stock; `40001` on concurrent last-item race.
- **Perf Metrics:** Checkout TPS, SSI conflict rate, p99 commit latency.
- **Security:** `RowFieldPolicy` masks customer PII from warehouse role.
- **Recovery:** `SIGKILL` between `order_items` insert and `COMMIT` -> zero orphan orders.
- **Unsupported Features:** Distributed 2PC across `M16-B` shards (`ErrorCode::UnsupportedFeature` until `M16-C`).

### `VL-05`: Double-Entry Banking Ledger (`FMC01–FMC10` Core)
- **Schema:** `accounts(id, currency, balance_dec)`, `journal_entries(id, tx_ref, created_at)`, `postings(id, entry_id, account_id, amount_dec)`.
- **Data Generator:** `1,000` accounts, zero-sum initial balances, `Decimal` exact arithmetic.
- **Workload:** Concurrent multi-account transfers (`debit A`, `credit B`) + `SUM(postings.amount_dec)` invariant audit.
- **Required DB Capabilities:** Exact `Decimal`, `M15` SSI, `TD02` VartaRules (balance >= 0), `ChainedAuditLog` (`ADR-0016`).
- **Txn Semantics:** `Serializable` (`M15` SSI) mandatory; `SnapshotIsolation` rejected by `TD02` rule.
- **Correctness Oracle:** Global `SUM(balance_dec) == const` and per-entry `SUM(postings) == 0`; `elle` `:strict-serializable` `{:valid? true}`.
- **Compat Assertions:** `40001` retry parity + `idempotency_key` replay returns exact prior commit.
- **Perf Metrics:** Ledger TPS, `fsync` p99, `ChainedAuditLog` verification time.
- **Security:** Dual-control admin ops + immutable hash-chained audit trail.
- **Recovery:** Crash + WAL recovery + `VartaVault` PITR -> zero penny loss, intact audit hash chain.
- **Unsupported Features:** Cross-group `M16-B` ledger splits (`UnsupportedFeature` until `M16-C`/`FMC06`).

### `VL-06`: PostgreSQL ORM Workload (SQLAlchemy / Prisma-Style)
- **Schema:** Normalized relational tables (`orgs`, `projects`, `tasks`, `tags`, `task_tags`) with FKs.
- **Data Generator:** Synthetic hierarchical project/task trees.
- **Workload:** ORM-generated `BEGIN`, parameterized `SELECT ... JOIN`, `INSERT ... RETURNING` (`EP02` planned), `UPDATE`, `COMMIT`.
- **Required DB Capabilities:** `varta-pgwire` (`M17` planned), `SQLC05`/`pg_catalog` introspection, `SQLSTATE` mapping.
- **Txn Semantics:** `SnapshotIsolation` default; `Serializable` opt-in.
- **Correctness Oracle:** Differential SQL result parity against PostgreSQL reference.
- **Compat Assertions:** `pg_catalog` table/column discovery + `40001` error code parity.
- **Perf Metrics:** Extended query protocol (`Parse`/`Bind`/`Execute`) latency.
- **Security:** SCRAM-SHA-256 / TLS 1.3 (`M17` + `S05`).
- **Recovery:** Connection drop mid-extended-query -> clean server txn rollback.
- **Unsupported Features:** `M17` `varta-pgwire` & `EP02` `RETURNING` are `PLANNED` (`NOT_RUN`).

### `VL-07`: PHP / MySQL Web App Workload (`PDO` / `mysqli`-Style)
- **Schema:** `posts(id, slug, title, body, status)`, `categories(id, name)`, `comments(id, post_id, author, body)`.
- **Data Generator:** Synthetic blog/CMS corpus (`50k` posts, `200k` comments).
- **Workload:** Prepared `SELECT` by `slug`, `INSERT`/`UPDATE` with `LAST_INSERT_ID()`/`LIMIT`, pagination.
- **Required DB Capabilities:** `varta-mysqlwire` (Track G `PLANNED`), `SQL S1/S2`, `VartaDB-Connector` PHP SDK.
- **Txn Semantics:** Autocommit + explicit `BEGIN`/`COMMIT` for multi-table updates.
- **Correctness Oracle:** Differential query result parity against MySQL reference.
- **Compat Assertions:** `mysql_native_password`/`caching_sha2_password` handshake (Track G) + PHP `VartaClient`.
- **Perf Metrics:** Short-lived connection/pool throughput, p95 page query latency.
- **Security:** Parameterized binding prevents SQLi; RBAC read-only public role.
- **Recovery:** Crash during post publish -> zero half-written comment/post pairs.
- **Unsupported Features:** `varta-mysqlwire` is `PLANNED` (`PRD-EXP-01`); `php` CLI `NOT_INSTALLED` locally.

### `VL-08`: Redis-Compatible Ephemeral Cache (`VartaCache` `RESP2`/`RESP3`)
- **Schema:** Ephemeral key-value namespace (`session:*`, `ratelimit:*`, `page_cache:*`).
- **Data Generator:** Zipfian key distribution with mixed TTLs (`1s..3600s`) and `64B..16KB` values.
- **Workload:** `GET`, `SET EX`, `DEL`, `INCR`, `MGET`, `PING` under memory pressure (`max_memory_bytes`).
- **Required DB Capabilities:** `varta-cache` (`Track H` `PLANNED`), LRU/LFU eviction, bounded memory.
- **Txn Semantics:** Ephemeral single-key atomicity only (**strictly non-authoritative**; zero DB WAL/storage coupling).
- **Correctness Oracle:** Cache hit returns valid non-expired value or `nil`; RSS <= `max_memory_bytes` cap.
- **Compat Assertions:** `RESP2`/`RESP3` protocol parser conformance; `redis-cli` smoke.
- **Perf Metrics:** Ops/sec, p99 `GET`/`SET`, eviction overhead, RSS ceiling.
- **Security:** `AUTH` + TLS 1.3 + tenant key prefix isolation.
- **Recovery:** Cache restart = cold empty cache (database `VDBS` completely unaffected).
- **Unsupported Features:** `varta-cache` is `PLANNED` (`PRD-EXP-02`); `redis-cli` `NOT_INSTALLED` locally.

### `VL-09`: BI & Analytical Reporting Workload (TPC-H-Inspired)
- **Schema:** `lineitem`, `orders`, `customer`, `part`, `supplier` (TPC-H-inspired synthetic schema).
- **Data Generator:** Deterministic synthetic `1 GB` (`S-1G`) and `10 GB` (`S-10G` cloud-only) datasets.
- **Workload:** Multi-way joins, `GROUP BY`, `SUM`/`AVG`/`COUNT`, `ORDER BY ... LIMIT`, window functions (`EP02` planned).
- **Required DB Capabilities:** `varta-query`, `EncryptedSpillSorter`, Track E CBO/stats (planned), `EP01` views (planned).
- **Txn Semantics:** Read-only `SnapshotIsolation` / `M14` `AS OF` consistent point-in-time reporting.
- **Correctness Oracle:** Exact row/aggregate parity against reference SQLite/DuckDB/PG on `S-1G`.
- **Compat Assertions:** `Decimal` precision preservation across `SUM`/`AVG`; zero spill corruption.
- **Perf Metrics:** Query wall-clock p50/p95, `EncryptedSpillSorter` temp disk usage, peak RSS.
- **Security:** `RowFieldPolicy` column masking on PII in `customer` table.
- **Recovery:** Query cancellation (`check_cancelled()`) cleans up encrypted spill files deterministically.
- **Unsupported Features:** `>= 10 GB` `NO_GO` locally; window functions/CTEs (`EP02`) `PLANNED`.

---

## 3. Future Full-Stack Profiles (`Odoo` & `WordPress`)

| Profile | Target Stack | Required Prerequisites Before Execution |
|---|---|---|
| **Odoo Profile** | Python + `psycopg` / `varta-pgwire` (`M17`) | `M17` `varta-pgwire` (`Parse`/`Bind`/`Execute`, `pg_catalog`), `EP01` views, `EP02` CTEs/`RETURNING`/window functions, `SQLC08` DDL/constraints, `M15` `40001` retry. |
| **WordPress Profile** | PHP + `mysqli`/`PDO` / `varta-mysqlwire` (Track G) | `Track G` `varta-mysqlwire` (`PRD-EXP-01`), `SQL_CALC_FOUND_ROWS` / `LAST_INSERT_ID()` / `ON DUPLICATE KEY UPDATE` or VartaMigrate rewrite, `EP01` views. |
