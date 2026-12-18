# Wave 7 — Parallel Execution Plan, 24-Workstream Ownership Matrix & Readiness Specification

**Document ID:** `WAVE7-EXEC-PLAN-MATRIX-001`  
**Date:** `2026-12-18`  
**Worktree / Branch:** `/Users/daniel/DEV/VartaDB-wt-wave4-docs` (`p3/wave4-docs`)  
**Baseline Version & License:** `v0.2.0-alpha.1` / `0.2.0-dev` | `Apache-2.0`  
**Consensus Backend:** `raft-rs` (sole backend; `OpenRaft = SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`)  
**Preserved Governance Invariants:** `KL-02 = TARGET_MET` | `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` | `Independent Human Reviewer = PENDING` | `UBSan = NOT_RUN`  
**Baseline Provenance:** [WAVE6_FULL_OWNER_DECISIONS.md](../wave6/WAVE6_FULL_OWNER_DECISIONS.md) | [WAVE6_FINAL_OWNER_REVIEW.md](../wave6/WAVE6_FINAL_OWNER_REVIEW.md)

---

## 1. Purpose & Execution Governance

Wave 7 operationalizes the post-Wave-6 remediation, reference-application qualification, and gated architecture readiness across **24 parallel workstreams (`W7-01..W7-24`)** coordinated by **1 central coordinator (`W7-COORD`)**.

All Wave 7 workstreams obey these non-negotiable governance rules:
1. **Exclusive File Ownership:** Every workstream owns a strictly disjoint file/directory scope. No two parallel workstreams may edit the same file.
2. **Stop-Gate Enforcement:** Phase 3 implementation merges (`EP03-B` PR #5, `EP03-C`, `M16-B`, `ADR-0026` Enterprise) remain gated on explicit Owner sign-off at `VARTADB_PARALLEL_IMPLEMENTATION_WAVE_6_OWNER_REVIEW_GATE` and `M16-A` Stop Gate 1 (`Independent Human Reviewer = PENDING`).
3. **Zero Silent Bypass:** Unsupported SQL clauses, wire auth exchanges, or catalog tables MUST fail closed (`ErrorCode::UnsupportedFeature` / `SQLSTATE`) rather than being silently dropped or stubbed.
4. **Synthetic Data Only:** All Wave 7 reference applications and WordPress/Odoo prerequisite harnesses use **100% synthetic data** in isolated temporary directories. There is **zero access** to `pi3` or `beeb.ly` source repositories or production data.
5. **Security & Durability:** `#![forbid(unsafe_code)]`, no blocking Tokio reactor threads or holding synchronous locks across `.await`, no disabled `fsync`/AEAD/auth, and no fabricated test results.

---

## 2. Baseline Reconciliation (Wave 6 -> Wave 7)

Wave 7 starts from the exact reconciled Wave 6 code and remote CI provenance:

| Artifact / Run | Commit / Run ID | Verified Scope & Exact Result |
|---|---|---|
| `p3/m16-a-raft-rs-foundation` | `51fee2afdfa29c6aee711b39861fdd98fe1cf46c` | `m16a_stateful_invariants_tests`: **10/10 PASS** (`13.40s`, seed `0x5EED_W601`); `clippy`, `fmt`, `validate_governance.py --ci`: **PASS**. |
| `p3/wave4-qualification` | `3edfd515f117bc203616882a42e68d3d555a2b85` | Local **17/17 PASS** (`varta-engine-adapter` + `varta-mysqlwire-proto`, including `wave6_advanced_sql_exp`). |
| Remote CI Run `50205753883` (`https://github.com/vartadb/VartaDB/actions/runs/50205753883`) | `4/5` parallel jobs **PASS** | — |
| ↳ `Wave 6 Rust Crates & Governance Runner` | Job `154837720457` | **PASS** |
| ↳ `Wave 6 MySQL Real Clients` (`mysql` CLI 8.4 + PHP `mysqli` + `PDO`) | Job `154837720742` | **PASS** (`AuthMoreData(0x03)` + `COM_INIT_DB` + `COM_SET_OPTION` remediated PHP `mysqlnd` timeout). |
| ↳ `Wave 6 Redis Real Clients` (`redis-cli` + `python3-redis` + Go `go-redis/v9`) | Job `154837720856` | **PASS** |
| ↳ `Wave 6 VartaMigrate Live PostgreSQL -> varta_core::Engine` | Job `154837720974` | **PASS** |
| ↳ `Wave 6 PG Real Clients` | Job `154837720796` | `psql` & `psycopg2`: **PASS**; `SQLAlchemy`: **FAIL** (`sqlalchemy.exc.ProgrammingError: [42P01] collection 'pg_type' not found` on `_hstore_oids`); Go `pgx/v5`, `GORM`, and Go reference workloads: **`NOT_RUN`** (skipped after SQLAlchemy failure). |

### Preserved Section 14 & Governance State
- **Core (`v0.2.0-alpha.1` / `0.2.0-dev`):** `RELEASED_VERIFIED` (`Apache-2.0`, `KL-02 = TARGET_MET`).
- **`varta-script` (`EP03-B` PR #5):** `IMPLEMENTED_NOT_RELEASED` (`fbb4ed66abe4b75c8d74ffac5a48d4e29e8ddd1e` -> `phase-3-dev@0e6ab25`, `OD-W5-03 = NOT_AUTHORIZED`).
- **`varta-consensus` (`M16-A`):** `EXPERIMENTAL_VERIFIED` (`raft-rs` sole backend; `OpenRaft = SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`; `Independent Human Reviewer = PENDING`; `UBSan = NOT_RUN`).
- **SQL Standards (`EP02`/`SQLC08`):** `BLOCKED` (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`).
- **Pilot Migrations (`pi3`, `beeb.ly`):** `BLOCKED` (no repository/data access).

---

## 3. Central Coordinator + 24 Parallel Workstreams (Exclusive File Ownership)

| ID | Workstream Name | Role / Track | Exclusive File / Path Ownership | Primary Gate / Dependency | Exit Criteria |
|---|---|---|---|---|---|
| **`W7-COORD`** | **Central Program Coordinator** | Governance, DAG & Evidence Reconciliation | `docs/p3/wave7/WAVE7_EXECUTION_PLAN_AND_MATRIX.md`, `docs/p3/wave7/WAVE7_FINAL_EVIDENCE_MANIFEST.json`, `docs/IMPLEMENTATION_PLAN.md`, `docs/STATUS.md`, `docs/TEST_MATRIX.md`, `docs/validation_manifest.json` | All `W7-01..W7-24` reports | `validate_governance.py --ci` **PASS**; zero conflicting edits; reconciled SHA/CI manifest. |
| **`W7-01`** | `M16-A` Independent Reviewer Package | Consensus Closure | `docs/p3/P07_INDEPENDENT_REVIEWER_PACKAGE.md`, `docs/p3/wave7/W7_01_M16A_REVIEW_CLOSURE.md` | `51fee2af` | Complete reviewer checklist + macOS equivalence dossier (`Independent Human Reviewer = PENDING` until signed). |
| **`W7-02`** | `M16-A` UBSan & Sanitizer Parity | Consensus Verification | `docs/p3/wave7/W7_02_M16A_SANITIZER_PARITY.md`, `scripts/ci/m16a_ubsan_check.sh` | `51fee2af` | Executable UBSan harness ready; `UBSan = NOT_RUN` preserved until CI/runner executes it. |
| **`W7-03`** | `EP03-B` PR #5 Pre-Merge Verification | VartaScript Gate | `docs/p3/wave7/W7_03_EP03B_PR5_MERGE_CHECK.md` | `fbb4ed66` -> `0e6ab25` | Confirm `mergeable: True`, zero drift, and readiness for `VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE`. |
| **`W7-04`** | `EP03-C` `Date` / `Timestamp` Binder | `OD-EP03C-01` Prep | `crates/varta-script/src/binder.rs`, `crates/varta-script/tests/ep03c_date_binding.rs` | `EP03-B` merge + `OD-EP03C-01` | Midnight-UTC normalization (`00:00:00.000Z`), fail-closed `InvalidQuery`/`TypeMismatch`, zero `VDBS` v2 change. |
| **`W7-05`** | `EP03-C` Idempotency & Exclusion Gate | `OD-EP03C-02/03` Prep | `crates/varta-script/src/host_gate.rs`, `crates/varta-script/tests/ep03c_exclusion_gate.rs` | `EP03-B` merge + `OD-EP03C-02/03` | `VST-X09` `client_req_id` dedup, zero VM auto-retry; fail-closed rejection of `UNDO`/`RULE`/`BRANCH`/DDL/`VartaCache`. |
| **`W7-06`** | `M16-B` Sharded Scheduler & Group `0` | `ADR-0025` Multi-Raft | `crates/varta-consensus/src/multi_raft/scheduler.rs`, `crates/varta-consensus/src/multi_raft/group0.rs` | `M16-A` Stop Gate 1 + `ADR-0025` | Single-owner `RawNode` (`group_id % N_sched`), `spawn_blocking` `fsync`, Group `0` tombstones, mTLS 1.3. |
| **`W7-07`** | `M16-B` `MRFT-01..14` Test Suite | `ADR-0025` Verification | `crates/varta-consensus/tests/mrft_01_14.rs` | `W7-06` + `ADR-0025` | `14/14` `MRFT` invariants PASS, including `RR-M16A-ADV-01..03` bounds & fail-closed cross-group txns. |
| **`W7-08`** | Enterprise `VartaLicense` Verifier | `ADR-0026` Licensing | `crates/varta-security/src/license.rs`, `crates/varta-security/tests/ent_license_tests.rs` | `ADR-0026` | Offline Ed25519 verification, zero phone-home, `varta-storage`/`varta-txn` zero dependency verified. |
| **`W7-09`** | Enterprise Control-Plane Services | `ADR-0026` Entitlements | `crates/varta-core/src/enterprise/`, `crates/varta-core/tests/ent_01_10.rs` | `W7-08` + `ADR-0026` | `VartaLifecycle`/`Shield`/`Vault`/`Sentinel`/`Key` + Sovereign MAC; `ENT-01..10` non-destructive expiration PASS. |
| **`W7-10`** | PG Wire `pg_catalog` Virtual Tables | PG Wire Remediation | `crates/varta-pgwire-proto/src/catalog.rs`, `crates/varta-pgwire-proto/tests/pgwire_sqlalchemy_compat.rs` | CI `50205753883` (`154837720796`) | Resolves `pg_type` (`_hstore_oids`), `pg_class`, `pg_attribute`, `pg_namespace`; `SQLAlchemy` **PASS**. |
| **`W7-11`** | PG Wire Extended Query & Type OIDs | `ODOO-02` Prep | `crates/varta-pgwire-proto/src/extended_query.rs`, `crates/varta-pgwire-proto/tests/pgwire_extended_query.rs` | `W7-10` | `Parse`/`Bind`/`Execute` parity for `bool`, `int8`, `numeric`, `timestamptz`, `bytea`. |
| **`W7-12`** | Native `SAVEPOINT` in `varta-txn` | Unified SQL (`ODOO-04`) | `crates/varta-txn/src/savepoint.rs`, `crates/varta-txn/tests/native_savepoint.rs` | Wave 6 Section 5 | Native write-set checkpoint & rollback in `varta-txn` (replaces `experimental_sql.rs` command-log). |
| **`W7-13`** | Unified SQL `WITH` & `INFO_SCHEMA` Routing | Unified SQL Quarantine | `crates/varta-engine-adapter/tests/unified_sql_routing.rs` | Wave 6 Section 5 + `3edfd515` | Verifies `experimental_sql.rs` quarantine and native `varta-sql` -> `varta-ir` -> `varta-query` routing. |
| **`W7-14`** | MySQL Wire `mysqlnd` Guard & Prereqs | MySQL Wire (`WP-02/03`) | `crates/varta-mysqlwire-proto/tests/mysqlnd_regression.rs` | CI `50205753883` (`154837720742`) | Locks in `AuthMoreData(0x03)`/`COM_INIT_DB`/`COM_SET_OPTION` fix; documents `WP-03` dialect gaps. |
| **`W7-15`** | Cache Wire `go-redis/v9` Pipeline Parity | Cache Wire | `crates/varta-cache-proto/tests/goredis_parity.rs` | CI `50205753883` (`154837720856`) | `PING`/`SET`/`GET`/`INCR`/`TTL` & pipeline parity; `RESP3`/PubSub fail closed. |
| **`W7-16`** | `varta-migrate` Live PG Parity | Migration Toolkit | `crates/varta-migrate/tests/live_pg_parity.rs` | CI `50205753883` (`154837720974`) | Reproducible synthetic PG -> `varta_core::Engine` schema/row/checksum parity test. |
| **`W7-17`** | Ref App: Go `pgx/v5` REST API | VartaLab Ref App | `examples/ref_apps/go_pgx_rest/` | `W7-10` | Synthetic CRUD + `Serializable` `40001` retry REST API over `varta-pgwire-proto`. |
| **`W7-18`** | Ref App: Go `GORM` Service | VartaLab Ref App | `examples/ref_apps/go_gorm_app/` | `W7-10` | Synthetic GORM AutoMigrate/CRUD/Transaction workload over `varta-pgwire-proto`. |
| **`W7-19`** | Ref App: Digital Signage Reference | VartaLab Ref App | `examples/ref_apps/digital_signage_ref/` | `W7-10` | Synthetic screen/playlist/schedule heartbeat app (zero `pi3` access). |
| **`W7-20`** | Ref App: Social Platform Reference | VartaLab Ref App | `examples/ref_apps/social_platform_ref/` | `W7-10` | Synthetic user/post/feed/follow app with `RowFieldPolicy` masking (zero `beeb.ly` access). |
| **`W7-21`** | Ref App: Go `go-redis/v9` Cache | VartaLab Ref App | `examples/ref_apps/go_redis_cache/` | `W7-15` | Synthetic cache-aside + TTL rate-limiter app over `varta-cache-proto`. |
| **`W7-22`** | Ref App: PHP `mysqli` / `PDO_MySQL` | VartaLab Ref App | `examples/ref_apps/php_mysql_app/` | `W7-14` | Synthetic prepared-statement & CRUD suite verifying `mysqlnd` over `varta-mysqlwire-proto`. |
| **`W7-23`** | WordPress & Odoo Prerequisite Matrix | Ecosystem Qualification | `ci/ecosystem/wp_odoo_prereqs/` | `W7-10`, `W7-12`, `W7-14` | Ephemeral synthetic-data prerequisite probes (`WP-01..05`, `ODOO-01..06`) with fail-closed assertions. |
| **`W7-24`** | Wave 7 Remote CI & Real-Client Runner | CI / Qual Automation | `.github/workflows/wave7-qualification.yml`, `scripts/wave7_qual_runner.sh` | `W7-10..W7-23` | Executes Rust + PG (`psql`/`psycopg2`/`SQLAlchemy`/`pgx`/`GORM`) + MySQL + PHP + Redis + Ref Apps in CI. |

---

## 4. Reference VartaLab Application Specifications (Synthetic Data Only)

All 6 Wave 7 reference applications run against isolated temporary directories with synthetic datasets and bounded retry/resource budgets:

| Workstream | Application | Driver / Stack | Target Protocol | Core Workload & Assertions | Explicit Exclusions / Boundaries |
|---|---|---|---|---|---|
| `W7-17` | **Go `pgx/v5` REST API** | Go 1.22+, `jackc/pgx/v5` | `varta-pgwire-proto` | HTTP JSON endpoints (`POST /accounts`, `POST /transfer`, `GET /ledger`), `IsolationLevel::Serializable` with bounded 5-attempt `40001` retry. | No cross-shard 2PC (`M16-C`); no `LISTEN/NOTIFY`. |
| `W7-18` | **Go `GORM` App** | Go 1.22+, `gorm.io/gorm` + `gorm.io/driver/postgres` | `varta-pgwire-proto` | Schema introspection (`pg_type`, `pg_class`), CRUD, `Begin`/`Commit`/`Rollback` transaction tests. | `ON CONFLICT DO UPDATE` & `SAVEPOINT` gated on `W7-12` / `SQLC01`. |
| `W7-19` | **Digital Signage Ref App** | Go or Rust + PG wire | `varta-pgwire-proto` | Synthetic fleet of displays, media playlists, schedule windows, and device heartbeats; deterministic state-transition checks. | **Zero `pi3` repo/data access**; synthetic assets only. |
| `W7-20` | **Social Platform Ref App** | Go or Python + PG wire | `varta-pgwire-proto` | Synthetic profiles, posts, follower edges, and paginated timelines; `RowFieldPolicy` PII masking verification. | **Zero `beeb.ly` repo/data access**; synthetic users only. |
| `W7-21` | **Go `go-redis/v9` Cache Integration** | Go 1.22+, `redis/go-redis/v9` | `varta-cache-proto` | Cache-aside read-through, `SET` with `EX`/`TTL`, `INCR` sliding-window counter, `DEL` invalidation. | `RESP3` and `PUBLISH`/`SUBSCRIBE` remain `NOT_IMPLEMENTED` (fail closed). |
| `W7-22` | **PHP `mysqli` / `PDO_MySQL` App** | PHP 8.2+, `mysqli` & `PDO_MySQL` (`mysqlnd`) | `varta-mysqlwire-proto` | Auth handshake (`AuthMoreData(0x03)`), `COM_INIT_DB`, `COM_SET_OPTION`, `CREATE`/`INSERT`/`SELECT`/`UPDATE`/`DELETE`. | WordPress-specific MySQL syntax (`ON DUPLICATE KEY`, backticks) tracked in `W7-23`. |

---

## 5. WordPress & Odoo Prerequisite Matrix (Synthetic Data Only)

Per Section 11 of [WAVE6_WORDPRESS_AND_ODOO_ASSESSMENT.md](../wave6/WAVE6_WORDPRESS_AND_ODOO_ASSESSMENT.md), both WordPress and Odoo remain **`NOT_IMPLEMENTED`** at the application level. `W7-23` maintains isolated synthetic-data prerequisite probes (never bypassing `varta-ir`/`varta-txn`/`varta-security` and never accessing `pi3` or `beeb.ly`):

| Platform | Check ID | Prerequisite Scope | Wave 6 Baseline | Wave 7 Owner | Target Gate / Pass Condition |
|---|---|---|---|---|---|
| **Odoo (PG)** | `ODOO-01` | `psycopg2` handshake, `ParameterStatus`, Simple Query | **`PASS`** (`50205753883`) | `W7-10` | Regression-guarded in `W7-24` CI. |
| **Odoo (PG)** | `ODOO-02` | `psycopg2` Extended Query (`Parse`/`Bind`/`Execute`) + `typoid` | **`NOT_RUN`** | `W7-11` | **PASS** for `bool`, `int8`, `numeric`, `timestamptz`, `bytea`. |
| **Odoo (PG)** | `ODOO-03` | `pg_catalog` (`pg_type`, `pg_class`, `pg_attribute`, `pg_constraint`, `pg_index`, `pg_namespace`) | **`FAIL` / `NOT_IMPLEMENTED`** | `W7-10` | **PASS** when native virtual catalog tables resolve `SQLAlchemy` + ORM reflection. |
| **Odoo (PG)** | `ODOO-04` | Native `SAVEPOINT` / `RELEASE` / `ROLLBACK TO` | **`NOT_IMPLEMENTED`** | `W7-12` | **PASS** only when `varta-txn` natively rolls back uncommitted write-sets. |
| **Odoo (PG)** | `ODOO-05` | `ON CONFLICT DO UPDATE` + `RETURNING` + `FOR UPDATE NOWAIT` | **`BLOCKED`** (`SQLC01`) | `W7-23` (probe) | Remains **`BLOCKED`** until `SQLC01` normative access or formal waiver. |
| **Odoo (PG)** | `ODOO-06` | Isolated Odoo boot (`odoo-bin -i base --stop-after-init`, synthetic DB) | **`NOT_RUN`** | `W7-23` | Gated on `ODOO-01..05` all reaching **`PASS`**. |
| **WordPress (MySQL)** | `WP-01` | `mysql` CLI 8.4 (`--ssl-mode=DISABLED`) basic SQL | **`PASS`** (`50205753883`) | `W7-14` | Regression-guarded in `W7-24` CI. |
| **WordPress (MySQL)** | `WP-02` | PHP `mysqli` / `PDO_MySQL` (`mysqlnd`) handshake | **`PASS`** (`50205753883`, `154837720742`) | `W7-14` / `W7-22` | Remediated via `AuthMoreData(0x03)` + `COM_INIT_DB` + `COM_SET_OPTION`; regression-guarded. |
| **WordPress (MySQL)** | `WP-03` | Backtick quoting, `AUTO_INCREMENT`, `LAST_INSERT_ID()` | **`NOT_IMPLEMENTED`** | `W7-14` / `W7-23` | **PASS** only when native `varta-sql` / `varta-catalog` sequence support lands. |
| **WordPress (MySQL)** | `WP-04` | `ON DUPLICATE KEY UPDATE`, `REPLACE INTO`, `SHOW FULL COLUMNS` | **`NOT_IMPLEMENTED`** | `W7-23` (probe) | Must fail closed (`UnsupportedFeature`) until natively implemented. |
| **WordPress (MySQL)** | `WP-05` | Isolated WordPress install (`wp core install` + `wp post create`, synthetic data) | **`NOT_RUN`** | `W7-23` | Gated on `WP-01..04` all reaching **`PASS`**. |

---

## 6. Enterprise & Multi-Raft Architecture Readiness Notes

1. **`EP03-B` PR #5 Pre-Merge Status (`W7-03`):**
   - Source: `origin/p3/ep03-b-compiler-runtime` @ `fbb4ed66abe4b75c8d74ffac5a48d4e29e8ddd1e` (frozen code SHA `9b6afddde6c40e51740832767eae59cdd44db3a0`) targeting `phase-3-dev` @ `0e6ab25` (`mergeable: True`).
   - Verified evidence: `22` `varta-script` tests + `11` `ep03_b_resource_audit` regressions (`PASS`), `900s` Linux GNU ASan fuzzing (`vscript_pir_decode` `51,680,471` runs, `0` crashes + `vscript_parser`, `PASS`), `15-min` soak (`37,934,468` exec ops, `peak_rss_kib = 4,000`, `PASS`), PR #5 CI `49831229628` (`format_clippy`, `ubuntu-latest`, `windows-latest` `PASS`; `macos-latest` `CANCELLED`, covered by native `aarch64-apple-darwin` parity).
   - Remains **`IMPLEMENTED_NOT_RELEASED`** (`OD-W5-03 = NOT_AUTHORIZED`) until Owner executes `VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE`.

2. **`EP03-C` (`VS-DB`) Owner Decisions (`OD-EP03C-01..03`, `W7-04` & `W7-05`):**
   - **`OD-EP03C-01`:** `FieldType::Date` metadata-only mapping to normalized midnight-UTC `Timestamp` (`00:00:00.000Z`) at `CompileBinder` / `ScriptHost`; zero `VDBS` v2 on-disk format changes; malformed/non-midnight bindings fail closed.
   - **`OD-EP03C-02`:** `VST-X09` standalone `WRITE` requires explicit caller-supplied `client_req_id` (`RR-M16A-ADV-02`); zero hidden VM auto-retries on `UnknownCommit` or `40001`.
   - **`OD-EP03C-03`:** Strict fail-closed exclusion of `TD03` (`VST-X10` `UNDO`), `EP04` triggers, `EP05`/`EP06`, and `VartaCache` from `EP03-C`; `varta-script/Cargo.toml` depends exclusively on `varta-types` (`ADR-0022`).

3. **`ADR-0025` (`M16-B` Multi-Raft Sharded Consensus, `W7-06` & `W7-07`):**
   - Sole consensus backend: `raft-rs` (`vartadb/raft-rs@b0ab5ee`); `OpenRaft = SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`.
   - Sharded single-owner `RawNode` actor pool (`group_id % N_sched`, zero `Arc<Mutex<RawNode>>`), `tokio::task::spawn_blocking` `fsync` before `RawNode::advance()`, coalesced `100ms` ticks, quiescent group hibernation, Group `0` authoritative shard-placement metadata and `(group_id, final_epoch)` tombstones, and multiplexed mTLS 1.3 (`WebPkiClientVerifier`).
   - Carries forward `RR-M16A-ADV-01..03` (jittered WAL compaction, bounded `applied_ops` dedup ring buffer, per-peer `OutboundTransportBudget`). Cross-group transactions fail closed (`ErrorCode::UnsupportedFeature`) until `M16-C`.
   - Gated on `M16-A` Stop Gate 1 (`Independent Human Reviewer = PENDING`) + `ADR-0025` approval + `MRFT-01..14` (`NOT_RUN`).

4. **`ADR-0026` (Enterprise Shared Foundation & Non-Destructive `VartaLicense`, `W7-08` & `W7-09`):**
   - Acyclic crate hierarchy: `varta-types` -> `varta-security` -> `varta-core` -> `varta-server` / `varta-cli`; `varta-storage` and `varta-txn` **never** import `VartaLicense`.
   - Offline Ed25519-signed license manifest with **zero phone-home** (`Apache-2.0` core preserved).
   - **Non-Destructive Invariant (`ENT-01`, `ENT-10`):** License expiration or tamper **never** deletes data, disables AEAD encryption, or blocks reads, exports, backups, or PITR; only new enterprise control-plane expansions fail closed (`ErrorCode::LicenseExpired` / `EntitlementRequired`).
   - Covers `VartaLifecycle`, `VartaShield`, `VartaVault`, `VartaSentinel`, `VartaKey`, and Sovereign Enterprise (`SecurityDomain` MAC + air-gap), gated on `ADR-0026` approval + `ENT-01..10` (`NOT_RUN`).
