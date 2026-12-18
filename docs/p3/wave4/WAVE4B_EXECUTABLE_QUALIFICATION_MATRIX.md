# Wave 4B Executable Qualification Matrix

**Document ID:** `WAVE4B-QUAL-MATRIX-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs` | **Gate:** `VARTADB_PARALLEL_IMPLEMENTATION_WAVE_4B_OWNER_REVIEW_GATE`  
**Preserved Invariants:** `raft-rs` sole backend | OpenRaft `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION` | `v0.2.0-alpha.1` / `0.2.0-dev` | `KL-02 = TARGET_MET` | `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` | `Independent Human Reviewer = PENDING` | `Apache-2.0`

---

## 1. Evidence Provenance Rule

Wave 4B strictly separates **Wave 3 Inherited Evidence** from **Wave 4B Newly Executed Evidence**. `NOT_RUN`, `CANCELLED`, `FAIL`, and `BLOCKED` outcomes are preserved verbatim and never reclassified as `PASS`.

---

## 2. Executable Qualification Ledger

| Provenance | Stream | Commit SHA / Branch | OS / Arch | Exact Command / Workflow | Outcome | Notes |
|---|---|---|---|---|---|---|
| **Wave 3 Inherited** | Stream A (`M16-A`) | `0ae07a9e46ff0bf3d5704e37cf09e54763e3d100` (`p3/m16-a-raft-rs-foundation`) | `aarch64-apple-darwin` & CI | `cargo test -p varta-consensus --all-features --tests` | **`PASS`** (`41/41`) | Includes Track A3 `a3_transport_backpressure_saturation_isolation_and_snapshot_recovery` (`9.62s`) |
| **Wave 3 Inherited** | Stream A (`M16-A`) | `0ae07a9e46ff0bf3d5704e37cf09e54763e3d100` | `aarch64-apple-darwin` (local equivalence) | `3600s` soak (`3600.60s`) | **`PASS`** | Submitted for Owner equivalence sign-off (`sha256: 781aa95a...`) |
| **Wave 3 Inherited** | Stream A (`M16-A`) | `a1f19890a69d4007504e28d23c6a3d794020f51b` (`p3/m16-a-evidence-hardening`) | `x86_64-unknown-linux-gnu` (Remote CI `50176984119`) | `qualify-fuzz.yml` (`900s` ASan, 9 `raft_*` targets) | **`PASS`** (`9/9`) | Stateless codec targets; stateful fuzzing queued for `M16-B` |
| **Wave 3 Inherited** | Stream A (`M16-A`) | `a1f19890a69d4007504e28d23c6a3d794020f51b` | Multi-OS CI (`50176995168`) | Ubuntu, Windows (`30/30` election), Lint/Audit | **`PASS`** (`6/8`) | Hosted `macos-latest` (`2/8`) **`CANCELLED`** (preserved verbatim) |
| **Wave 3 Inherited** | Stream A (`M16-A`) | `0ae07a9e46ff0bf3d5704e37cf09e54763e3d100` | `x86_64-unknown-linux-gnu` | UBSan fuzzing (`cargo-fuzz`) | **`NOT_RUN`** | Unsupported by `cargo-fuzz`; mitigated by `#![forbid(unsafe_code)]` |
| **Wave 3 Inherited** | Stream B (`Protos`) | `3a78af8a7d42048899ebb82af1328d3977142493` (`p3/wave1-prototypes`) | `aarch64-apple-darwin` | Wave 3 proto suite + `vartalab` (`9` profiles) | **`PASS`** (`58/58`) | `pgwire` 11, `mysqlwire` 10, `cache` 10, `opt` 13, `migrate` 8, `obs` 3, `adapter` 2, `vartalab` 1 |
| **Wave 3 Inherited** | Stream D (`EP03-B`) | `fbb4ed66abe4b75c8d74ffac5a48d4e29e8ddd1e` (`p3/ep03-b-compiler-runtime`) | Linux / Windows / CI (`49831229628`, `49831272805`) | `varta-script` (`22+11`), `900s` ASan fuzz, `15m` soak | **`PASS`** | Hosted `macos-latest` `CANCELLED`; `mergeable: True` into `phase-3-dev` @ `0e6ab25` |
| **Wave 4B New** | Stream B (`CI`) | `6a498dd642f21d24dfda194ba9333e6ffe8ddce6` (`p3/wave4-qualification`) | `ubuntu-latest` (Run `50198328896`) | `wave4-real-client-qual.yml` | **`FAIL`** | Failed on `clippy::panic` in `crates/varta-engine-adapter/tests/wave4_sqlite_diff.rs` |
| **Wave 4B New** | Stream B (`CI`) | `4f685b1922ec2264b2ae94ed835426025d44821f` (`p3/wave4-qualification`) | `ubuntu-latest` (Run `50198584309`) | `cargo fmt --all -- --check` + `cargo clippy ... -D warnings` + `cargo test` (8 Wave 4 crates incl. `wave4_sqlite_diff`) | **`PASS`** | All 8 Wave 4 crates + `track_d_sqlite_differential_sql_execution` passed |
| **Wave 4B New** | Stream B (`CI`) | `4f685b1922ec2264b2ae94ed835426025d44821f` | `ubuntu-latest` (Run `50198584309`) | `cargo build` (`pgwire_server`, `mysqlwire_server`, `cache_server`) | **`PASS`** | Server binaries compiled cleanly |
| **Wave 4B New** | Stream B (`CI`) | `4f685b1922ec2264b2ae94ed835426025d44821f` | `ubuntu-latest` (Run `50198584309`) | Live `psql` + `psycopg2` against `pgwire_server` | **`FAIL`** | Real `psql` failed startup due to missing `ParameterStatus` `client_encoding` |
| **Wave 4B New** | Stream B (`CI`) | `4f685b1922ec2264b2ae94ed835426025d44821f` | `ubuntu-latest` (Run `50198584309`) | Live `mysql` + PHP `mysqli`, live `redis-cli` + `python3-redis` | **`NOT_RUN`** | Skipped after `psql` step failure |
| **Wave 4B New** | Stream B & F | `59c2cc297a29476b152c79d1bdd211aec080f4f7` (`p3/wave4-qualification`) | `ubuntu-latest` (pending CI dispatch) | `ParameterStatus` `client_encoding` fix + `tools/varf/qual_runner.{sh,ps1}` | **`NOT_RUN`** | Authored & pushed; awaiting Remote CI run |
| **Wave 4B New** | Stream C (`SQL`) | `p3/wave4-docs` (static audit) | `aarch64-apple-darwin` | Audit of `crates/varta-sql/src/lib.rs` + `SQLC01` gate check | **`BLOCKED`** | Formal SQL:2023 conformance blocked by `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` |
| **Wave 4B New** | Stream E (`Pilots`) | `p3/wave4-docs` | N/A | `pi3 Digital Signage` & `beeb.ly` pilot repos | **`BLOCKED`** | Source repositories not authorized or accessed |
| **Wave 4B New** | Docs Governance | `149f280` -> HEAD (`p3/wave4-docs`) | `aarch64-apple-darwin` | `python3 scripts/validate_governance.py --ci` | **`PASS`** | Zero `cargo build`/`cargo test` executed in `VartaDB-wt-wave4-docs` |
