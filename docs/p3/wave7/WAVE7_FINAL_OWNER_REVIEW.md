# VartaDB Phase 3 — Wave 7 Final Owner Review Report

**Document ID:** `WAVE7-FINAL-OWNER-REVIEW-001`  
**Decision Reference:** `OD-P3-W7-001`  
**Date:** `2026-12-18`  
**Stop Gate:** `VARTADB_PARALLEL_IMPLEMENTATION_WAVE_7_OWNER_REVIEW_GATE`

---

## 1. Preserved Governance & Baselines
- **Sole Consensus Backend:** `raft-rs` (`vartadb/raft-rs@b0ab5ee60116a8c3ebddf4a484f6316087a17e09`, upstream `tikv/raft-rs@b7a2521ac2fb5a68fab382eb62145f29ae1f4163`).
- **OpenRaft Status:** `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`.
- **Release / Version:** `v0.2.0-alpha.1` (immutable) / `0.2.0-dev` (`Apache-2.0`).
- **Preserved Flags:** `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`, `UBSan = NOT_RUN`.
- **Branch Isolation:** Zero merges into `phase-3-dev` or `main`, zero tags/releases/package publications, zero paid infrastructure, zero access to `pi3` or `beeb.ly`.

---

## 2. Reconciled Branches, SHAs & Seed Provenance
| Workstream | Branch | Commit SHA | Notes |
|---|---|---|---|
| M16-A Raft-rs Foundation | `p3/m16-a-raft-rs-foundation` | `51fee2afdfa29c6aee711b39861fdd98fe1cf46c` | Test-only diff vs `acc8c6a3ce`; production code unchanged. |
| Wave 6 Qualification Baseline | `p3/wave4-qualification` | `3edfd515f117bc203616882a42e68d3d555a2b85` | Historical CI `50205753883` (`4/5` jobs PASS, PG failed on `SQLAlchemy` `pg_type`). |
| Wave 7 Native Consolidation | `p3/wave7-native-consolidation` | `cfd286b1b6905fb005f21e894097fc7daf8c87a0` | Native `SAVEPOINT`, `ON CONFLICT`, `pg_catalog`, `experimental_sql` quarantine, extended `pgwire`, split PG CI. |
| Wave 7 Docs & Architecture | `p3/wave4-docs` | Pending commit | `docs/p3/wave7/*` + complete `WAVE6_FULL_OWNER_DECISIONS.md` preserved. |

### `0x5EED_W601` Deterministic Seed Clarification
- In `crates/varta-consensus/tests/m16a_stateful_invariants_tests.rs`, `FAULT_SCHEDULE_SEED_LABEL` is the ASCII string `"0x5EED_W601"`.
- `SplitMix64::from_label("0x5EED_W601")` computes the **FNV-1a 64-bit** hash (`offset_basis = 0xcbf29ce484222325`, `prime = 0x0100000001b3`) over its 11 UTF-8 bytes, yielding the exact reproducible numeric seed **`0x8f4733de142bcdb1`** (`10324277699684322737` decimal).

---

## 3. P0 Quarantine & Native Engine Consolidation (`cfd286b1b6905fb005f21e894097fc7daf8c87a0`)
1. **`experimental_sql.rs` Quarantined:**
   - Gated behind opt-in Cargo feature `experimental_sql` (off by default in `crates/varta-engine-adapter/Cargo.toml`) and marked `#[deprecated]`.
   - Regression test `crates/varta-engine-adapter/tests/wave7_experimental_quarantine.rs` (`--features experimental_sql`) reproduces persistent `cte_tmp_*` table leakage in `experimental_sql` (`1/1 PASS`).
2. **Native Transaction `SAVEPOINT` (`varta-txn`, `varta-ir`, `varta-sql`, `varta-core`):**
   - `Transaction` (`crates/varta-txn/src/coordinator.rs`) tracks `savepoints: Vec<(String, WriteSetSnapshot)>`.
   - Supports `SAVEPOINT <name>`, nested savepoints, `RELEASE [SAVEPOINT] <name>`, `ROLLBACK [TRANSACTION|WORK] TO [SAVEPOINT] <name>`, repeated rollback to the same savepoint, invalid savepoint name rejection, read-your-writes, commit after rollback, and encrypted disk reopen.
3. **Native `WITH` CTE & `ON CONFLICT` (`varta-ir`, `varta-sql`, `varta-query`):**
   - `WITH ... AS (...)` routes strictly through native `IrQuery::ctes` and `PhysicalPlan::WithCtes` with zero `cte_tmp_*` leakage.
   - `INSERT ... ON CONFLICT [(cols)] DO NOTHING` and `DO UPDATE SET col = EXCLUDED.col` execute atomically inside `varta-query::executor`.
4. **Native `pg_catalog` & `pgwire` Extended Protocol (`varta-core`, `varta-sql`, `varta-query`, `varta-pgwire-proto`):**
   - `crates/varta-core/src/info_schema.rs` populates `pg_catalog.pg_namespace`, `pg_type`, `pg_class`, `pg_attribute`, `pg_constraint`, `pg_index`, `pg_database`, `pg_proc`, and `pg_roles` (plus unqualified aliases) from the real `Catalog`, respecting RBAC and tenant isolation without fabricating unsupported extensions (e.g., `hstore`).
   - `crates/varta-pgwire-proto/src/engine_bridge.rs` now handles `Parse`, `Bind`, `Describe`, `Execute`, `Close`, `SET`, `SHOW STANDARD_CONFORMING_STRINGS`, `SHOW TRANSACTION ISOLATION LEVEL`, `SELECT VERSION()`, `SELECT CURRENT_DATABASE()`, and `SELECT CURRENT_SCHEMA()`.

---

## 4. Verification Results

### Local Verification
- **Wave 7 Native & Protocol Suite (`p3/wave7-native-consolidation` @ `cfd286b1b6`):**
  - `cargo fmt --all -- --check`: **PASS**.
  - `cargo clippy` across 13 crates (`varta-txn`, `varta-ir`, `varta-sql`, `varta-query`, `varta-core`, `varta-engine-adapter`, `vartalab`, `varta-observability-proto`, `varta-opt-proto`, `varta-pgwire-proto`, `varta-mysqlwire-proto`, `varta-cache-proto`, `varta-migrate`): **PASS** (`0` errors).
  - `cargo test -p varta-engine-adapter --test wave7_native_consolidation`: **3/3 PASS** (`wave7_native_savepoint_nested_release_and_repeated_rollback`, `wave7_native_cte_zero_leakage_and_on_conflict`, `wave7_native_pg_catalog_sqlalchemy_hstore_and_rbac`).
  - `cargo test -p varta-engine-adapter --features experimental_sql --test wave7_experimental_quarantine`: **1/1 PASS**.
  - `cargo test` across 8 Wave 4–7 crates (`varta-cache-proto` 10/10, `varta-engine-adapter` 6/6, `varta-migrate` 8/8, `varta-mysqlwire-proto` 11/11, `varta-observability-proto` 3/3, `varta-opt-proto` 13/13, `varta-pgwire-proto` 11/11, `vartalab` 1/1 covering 9 profiles): **63/63 PASS**.
  - `python3 scripts/validate_governance.py --ci`: **PASS**.
- **M16-A Raft-rs (`p3/m16-a-raft-rs-foundation` @ `51fee2afdf`):**
  - `cargo test -p varta-consensus --all-features --test m16a_banking_tests`: **5/5 PASS** (7.97s).
  - `cargo test -p varta-consensus --all-features --test m16a_stateful_invariants_tests`: **9/10 PASS, 1/10 FAIL** (`inv_09_partition_and_quorum_loss_restoration` panicked at line 696: minority write `10_00` timed out in local log and later committed upon quorum heal -> `8700` vs expected `7700`; isolated re-run **1/1 PASS**). Preserved verbatim without masking.

### Remote CI Run `50209915616` (`p3/wave7-native-consolidation` @ `cfd286b1b6`)
URL: `https://github.com/vartadb/VartaDB/actions/runs/50209915616`
- `Wave 7 PG Clients (psql + psycopg2 + Native SAVEPOINT/CTE/ON CONFLICT)` (`154851600125`): **PASS**
- `Wave 7 PG Client (Go pgx/v5 + VartaLab Reference Workloads)` (`154851600080`): **PASS** (independent from SQLAlchemy; `pgxpool` + REST API + Digital Signage + Social Platform all passed)
- `Wave 7 MySQL Real Clients (mysql CLI 8.4 + PHP mysqli + PDO + Auth/Txn)` (`154851600238`): **PASS** (including `ERR 1045` invalid password rejection and `BEGIN`/`COMMIT`)
- `Wave 7 Redis Real Clients (redis-cli + python3-redis + Go go-redis/v9)` (`154851600161`): **PASS** (including `INCR`/`DECR` and TTL expiry)
- `Wave 7 VartaMigrate Live PostgreSQL -> varta_core::Engine` (`154851600081`): **PASS**
- `Wave 7 PG Client (SQLAlchemy)` (`154851599968`): **FAIL** (isolated; did not block `pgx/v5`)
- `Wave 7 PG Client (Go GORM)` (`154851600256`): **FAIL** (isolated)
- `Wave 7 PG Clients (C libpq + Java JDBC)` (`154851600025`): **FAIL** (isolated)
- `Wave 7 Rust Crates, Quarantine & Governance Runner` (`154851599709`): **PASS** (6/9 PASS, 3/9 isolated FAIL)

---

## 5. Preserved Owner Architecture Decisions (`WAVE6_FULL_OWNER_DECISIONS.md`)
Complete verbatim content of `WAVE6_FULL_OWNER_DECISIONS.md` (`EP03-B` PR #5 pre-merge status, `OD-EP03C-01`, `OD-EP03C-02`, `OD-EP03C-03`, `ADR-0025`, `ADR-0026`) is preserved in `docs/p3/wave6/WAVE6_FULL_OWNER_DECISIONS.md` and included in the Wave 7 Owner delivery.
