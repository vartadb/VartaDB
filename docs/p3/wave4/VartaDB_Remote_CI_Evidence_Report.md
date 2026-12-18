# VartaDB Remote CI Evidence Report

**Document ID:** `WAVE4-REMOTE-CI-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs` | **Host:** `aarch64-apple-darwin` (`8c / 8 GiB RAM / 3.4 GiB free disk`)

---

## 1. Local Host Preflight & Tool Inventory

| Check / Tool | Observed State | Impact on Wave 4 |
|---|---|---|
| **CPU / RAM / Free Disk** | `8` cores / `8 GiB` RAM / **`3.4 GiB` free** | Zero `cargo build` or `cargo test` executed in `VartaDB-wt-wave4-docs` |
| **Installed Tools** | `python3`, `java`, `cargo` | Governance validation (`validate_governance.py --ci`) + XML/JSON checks executed locally |
| **Missing Tools (`NOT_INSTALLED`)** | `psql`, `mysql`, `redis-cli`, `docker`, `go`, `php`, `node` | All live wire/SDK/container E2E suites are **`NOT_RUN`** locally |
| **Isolated Worktrees** | `VartaDB-wt-m16a-raftrs`, `VartaDB-wt-m16a-evidence-hardening`, `VartaDB-wt-wave1-protos`, `VartaDB-wt-wave4-qual`, `target-m16a-raftrs` | Strictly **UNTOUCHED** |

---

## 2. Reconciled Remote CI Runs (Observed)

| Run ID | Workflow / Ref | Result | Honesty Disposition |
|---|---|---|---|
| `50176984119` | `qualify-fuzz.yml` on `0ae07a9e46` (`900s` Linux GNU ASan) | **9/9 `raft_*` targets `PASS`** | `PASS` (stateless codec targets; stateful fuzzing queued for `M16-B`) |
| `50176995168` | Multi-OS CI on `0ae07a9e46` | **6/8 `PASS`**, **2 `macos-latest` `CANCELLED`** | `CANCELLED` preserved verbatim; native `aarch64-apple-darwin` equivalence submitted |

---

## 3. Queued Remote CI Qualification (`wave4-real-client-qual.yml`)

`wave4-real-client-qual.yml` (queued for ephemeral Ubuntu 24.04 Remote CI runners upon Stop Gate 5 approval; **zero paid infra provisioned**) will execute:
1. **Live Wire & CLI Matrix:** `psql`, `mysql`, `redis-cli` against `varta-pgwire-proto`, `varta-mysqlwire-proto`, and `varta-cache-proto`.
2. **6-SDK Live E2E:** Rust, Python, Go, Java, PHP, TypeScript clients against `varta-server` (TLS 1.3 + `40001` SSI retry).
3. **`VartaMigrate` Live Import:** Real containerized PostgreSQL 16 + MySQL 8.4 -> VartaDB with SHA-256 parity.
4. **Container & Scale Tiers:** `deploy/experimental/Dockerfile` build + `VartaLab` `S-10G` / `S-100G` / `S-1T` / `24h` / `72h`.

All unexecuted Remote CI suites remain **`NOT_RUN`** until dispatched and observed.

---

## Executed Wave 4 Remote CI Runs (`p3/wave4-qualification`)

1. **Run `50198328896` (`6a498dd642f21d24dfda194ba9333e6ffe8ddce6`):** `completed / failure` (failed on `clippy::panic` in `wave4_sqlite_diff.rs`).
2. **Run `50198584309` (`4f685b1922ec2264b2ae94ed835426025d44821f`):** `completed / failure` (`https://github.com/vartadb/VartaDB/actions/runs/50198584309`):
   - `Install real client CLIs & drivers` (`psql`, `mysql`, `redis-tools`, `sqlite3`, `php-cli`/`php-mysql`, `python3-psycopg2`, `python3-redis`, `golang-go`): **PASS**
   - `Run Rust Wave 4 crate tests & clippy` (`fmt`, `clippy -D warnings`, `cargo test` across all 8 Wave 4 crates including `wave4_sqlite_diff`): **PASS**
   - `Build experimental wire & cache servers` (`pgwire_server`, `mysqlwire_server`, `cache_server`): **PASS**
   - `Real PostgreSQL client tests (psql + psycopg2)`: **FAIL** (real `psql` client surfaced protocol/startup incompatibility with `pgwire_server`; requires targeted wire debugging before PostgreSQL real-client promotion)
   - `Real MySQL client tests (mysql CLI + PHP mysqli/PDO)`: **NOT_RUN / skipped**
   - `Real Redis client tests (redis-cli + python3-redis)`: **NOT_RUN / skipped**
