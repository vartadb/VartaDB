# Wave 5 — Evidence Reconciliation & Qualification Addendum (`WAVE4B-QUAL-MATRIX-001`)

- **Stop Gate:** `VARTADB_PARALLEL_IMPLEMENTATION_WAVE_5_OWNER_REVIEW_GATE`
- **Owner Decision Register Applied:**
  - `OD-W5-01`, `OD-W5-02` (Experimental SQL activation), `OD-W5-04`..`OD-W5-08`: **`AUTHORIZED`**
  - `OD-W5-03` (`EP03-B` PR #5 merge): **`NOT_AUTHORIZED`** (pre-merge qualification only; PR #5 remains unmerged)

---

## 1. CI Provenance & Run Reconciliation

| Run ID | Workflow | Tested Source Branch & SHA | Workflow SHA | Evidence Storage SHA | Outcome | Notes |
|---|---|---|---|---|---|---|
| `50176984119` | `qualify-fuzz.yml` | `0ae07a9e46` (`p3/m16-a-raft-rs-foundation`) | `main@79a7cfb` | `a1f19890a6` (`p3/m16-a-evidence-hardening`) | **PASS (9/9 `raft_*` ASan)** | 900s/target, 0 crashes |
| `50176995168` | `ci.yml` | `0ae07a9e46` | `0ae07a9e46` | `a1f19890a6` | **PARTIAL (6/8 PASS, 2 `macos-latest` CANCELLED)** | Ubuntu/Windows/30x PASS; hosted macOS CANCELLED (not PASS) |
| `50198328896` | `wave4-real-client-qual.yml` | `6a498dd642` (`p3/wave4-qualification`) | `6a498dd642` | `149f280081` (`p3/wave4-docs`) | **FAIL (historical)** | `clippy::panic` in `wave4_sqlite_diff.rs` |
| `50198584309` | `wave4-real-client-qual.yml` | `4f685b1922` (`p3/wave4-qualification`) | `4f685b1922` | `149f280081` | **FAIL (historical)** | Rust 8-crate PASS, `psql` PASS, `psycopg2` FAIL (`client_encoding`), MySQL/Redis skipped |
| `50200588660` | `wave4-real-client-qual.yml` | `59c2cc297a` (`p3/wave4-qualification`) | `59c2cc297a` | `7055f93a18` | **CANCELLED** | `psql` + `psycopg2` PASS; monolithic MySQL step hung |
| `50203323622` | `wave4-real-client-qual.yml` (split) | `0a2f10e863` (`p3/wave4-qualification`) | `0a2f10e863` | This addendum | **3/4 PASS, 1 FAIL** | Rust/Portable PASS, PG PASS, Redis PASS; MySQL `--skip-ssl` CLI flag error |
| `50203597456` | `wave4-real-client-qual.yml` (split) | `48cf11fcaf` (`p3/wave4-qualification`) | `48cf11fcaf` | This addendum | **3/4 PASS, 1 FAIL** | Rust/Portable **PASS**, PG (`psql`+`psycopg2`) **PASS**, Redis (`redis-cli`+`redis-py`) **PASS**, `mysql` CLI 8.4 **PASS**, PHP `mysqli`/`PDO` **FAIL (timeout exit 124)** |

---

## 2. Stateful Consensus Qualification (`M16-A`, Section 4)

- **Branch & Commit:** `p3/m16-a-raft-rs-foundation` @ `acc8c6a3ce5757d8f709cb548e0bd8f321075989` (test-only addition on top of `0ae07a9e46` / production `6886159ee6`).
- **Executed Test:** `crates/varta-consensus/tests/m16a_stateful_invariants_tests.rs::wave5_stateful_consensus_all_10_invariants` -> **PASS (`17.33s`)** + `clippy` PASS + `validate_governance.py --ci` PASS.
- **Verified Invariants:** Election safety, leader completeness, log matching, state-machine safety, committed-entry durability, duplicate request idempotency, snapshot recovery, stale leader fencing, partition/quorum loss, and restart recovery.
- **Preserved Limitations:** `UBSan = NOT_RUN` (`#![forbid(unsafe_code)]` mitigates first-party Rust UB but does not prove transitive C FFI deps like `aws-lc-rs` are UB-free); `Independent Human Reviewer = PENDING`.

---

## 3. Real-Client Qualification Ledger (Section 5)

| Client | Outcome (`50203597456`) | Notes |
|---|---|---|
| `psql` | **PASS** | `CREATE TABLE`, `INSERT`, `SELECT` against `varta_core::Engine` |
| `psycopg2` | **PASS** | Remediated via `ParameterStatus` (`client_encoding=UTF8`, etc.) |
| `redis-cli` | **PASS** | `PING`, `SET`, `GET`, `INCR` |
| `python3-redis` | **PASS** | `ping`, `set(ex=60)`, `get`, `ttl` |
| `mysql` CLI 8.4 (`--ssl-mode=DISABLED`) | **PASS** | `CREATE TABLE`, `INSERT`, `SELECT id, v FROM t_my` -> `1 hello_mysql` |
| PHP `mysqli` / `PDO` (`mysqlnd`) | **FAIL (exit 124 timeout)** | `mysqlnd` stalls on `caching_sha2_password` / `AuthMoreData` exchange when `require_password: None` |
| `qual_runner.sh` (`wave4-protos` + `governance`) | **PASS** | Both local (`aarch64-apple-darwin`) and Remote CI (`ubuntu-latest`) |
| `pgx`, `go-redis`, `libpq`, `JDBC`, `GORM`, `SQLAlchemy` | **NOT_RUN** | Not yet wired into CI matrix |

---

## 4. `OD-W5-02` Advanced SQL Experimental Implementation (Section 6)

- **Branch & Commit:** `p3/wave4-qualification` @ `0a2f10e863` / `48cf11fcaf`
- **Implemented Module:** `crates/varta-engine-adapter/src/experimental_sql.rs` + `tests/wave5_advanced_sql_exp.rs` (**PASS `0.91s`**, also **PASS** in Remote CI `50203597456`).
- **Executable Capabilities:** `SAVEPOINT` / `RELEASE SAVEPOINT` / `ROLLBACK TO`, `INSERT ... ON CONFLICT DO NOTHING`, `WITH <cte> AS (...)`, and `INFORMATION_SCHEMA.TABLES` (backed by `varta_core::Engine::catalog_snapshot()`).
- **Governance:** Separated from formal ISO SQL:2023 conformance (`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`).
