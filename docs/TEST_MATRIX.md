# VartaDB Requirement-to-Implementation & Test Matrix (`S02`)

**Baseline:** `main` (`39cd626` + Phase 2.5 S01/S02 updates) | **Date:** 2026-12-09 | **Host:** `aarch64-apple-darwin`, Rust `1.100.1`

## 1. PRD v1.3 & Architecture Matrix

| Area | PRD Requirement | Implementation Status | Test / Evidence | Gap & Target Task |
|---|---|---|---|---|
| Workspace & Toolchain | 12+ crates, acyclic DAG, pinned `1.100.1`, `#![forbid(unsafe_code)]` | `IMPLEMENTED` | `cargo metadata`, `clippy --all-targets`, `test --all-features` (57 pass) | CI matrix pending remote run (`S01`), `cargo-deny`/`audit` `NOT RUN` |
| Types & Catalog | `Value` (bool, i64, f64, UTF-8, bytes, array, object, Decimal, Timestamp), schema, constraints | `IMPLEMENTED` | `varta-types` (8 tests), `varta-catalog` (2 tests), `m9` (4 tests) | Missing `UNKNOWN_FIELD` & `UNSUPPORTED_FEATURE` error codes (`S04`) |
| MVCC & Transactions | Snapshot isolation, read-own-writes, write-write conflict, GC, `UNKNOWN_COMMIT` | `IMPLEMENTED` | `varta-txn` (5 unit + 4 `m9` tests) | Integrated with `GroupCommitter` pending (`S09`) |
| Disk Durability (P1) | WAL, manifest, checkpoint, AEAD (`XChaCha20-Poly1305`), recovery, torn-write vs corruption | `IMPLEMENTED` | `varta-storage` (2 unit + 6 crash/failpoint tests), `backup_restore` (1 test) | Fault-injection expansion for P2 features (`S09`) |
| Hybrid Storage (P2) | `VDBS` v2 segments, `HybridBlockCache`, streaming compaction, `GroupCommitter` | `IMPLEMENTED` | `m8` (4 tests), `s09_durability_fault_injection` (2 tests), `p2_scale_bench.rs` | 1M-doc >=4× cache RAM & 60-min soak pending (`S08`) |
| VartaQL Native | Normative P1 EBNF, ordered stages, `.take`/`.group`/`.aggregate`, 3-valued logic | `IMPLEMENTED` | `varta-vql` (4 tests), `varta-ir` (2 tests), `varta-query` (4 unit + 3 `m10` + 2 `s04` tests) | `L01–L21` verified |
| Shared Typed IR | `varta-ir` shared logical IR & semantic binder for VartaQL + SQL | `IMPLEMENTED` | `varta-ir` (2 tests), `varta-query` (`s04_vartaql_conformance`) | SQL AST lowering deferred to `S03` |
| SQL S1 / S2 | `varta-sql` over shared IR, `$1` params, `SQL-01..07`, `--language sql` | `IMPLEMENTED` | `varta-sql` (3 tests), `varta-core` (`s03_sql_conformance`: 2 tests) | `LEFT JOIN`, `HAVING`, subqueries/CTEs remain `UnsupportedFeature` |
| Query Contracts | Versioned typed contracts, policy intersection, resource caps (`L18`, `L21`) | `IMPLEMENTED` | `varta-core` (`s06_query_contracts`: 3 tests) | — |
| Guarded Mutations | `change`/`preview`, approvals, epoch check, atomic one-use token (`L19`, `L20`) | `IMPLEMENTED` | `varta-core` (`s07_guarded_mutations`: 3 tests) | — |
| Server, CLI & SDKs | TLS 1.3 `/v1`, `/v1/metrics`, `/v1/cdc`, Rust/Python/TS SDKs, `vartadb` CLI | `IMPLEMENTED` | `varta-server` (4 tests incl. `s10_sdk_cli_interop`), `varta-cli` (1 test), Python (4 tests) | TS `tsc` build `NOT RUN` (Node not installed locally) |
| Enterprise Security | `KeyHierarchy`, `TenantManager`, `OidcVerifier`, `RowFieldPolicy`, `ChainedAuditLog`, mTLS | `IMPLEMENTED` | `varta-security` (3 unit + 4 `m12` tests), `varta-server` (`s05_enterprise_security_e2e`: 1 pass) | `cargo-deny`/`audit`/`fuzz` pending CI (`S01`) |
| Benchmarks & Soak | 1M-doc benchmark, >=4× cache RAM, 500 ops/s durable write, 60-min soak | `PARTIAL` / `NOT_RUN` | `p1_bench` (2k docs: 246 ops/s sync write), `p2_scale_bench` (4k segments) | Below P1 sync write target; 1M-doc & 60-min soak `NOT RUN` (`S08`) |

## 2. VartaQL Conformance (`L01–L21`) & SQL (`SQL-01–07`) Summary

| Fixture Range | Current Status | Notes |
|---|---|---|
| `L01–L17` | `VERIFIED` | `crates/varta-query/tests/s04_vartaql_conformance.rs` (`2 passed`), `varta-ir` (`2 passed`) |
| `L18, L21` (P2 Query Contracts) | `VERIFIED` | `crates/varta-core/tests/s06_query_contracts.rs` (`3 passed`) |
| `L19–L20` (P2 Guarded Writes) | `VERIFIED` | `crates/varta-core/tests/s07_guarded_mutations.rs` (`3 passed`) |
| `SQL-01–07` | `VERIFIED` | `crates/varta-sql` (`3 passed`), `crates/varta-core/tests/s03_sql_conformance.rs` (`2 passed`); mixed-txn Disk recovery & RBAC verified |

## 3. Security Controls (`SEC-01–SEC-12`) Summary

- `SEC-01`..`SEC-09`, `SEC-11`, `SEC-12`: Core P1 controls implemented and tested in `varta-security` & `varta-server` (`3` unit + `3` server tests + `backup_restore`). End-to-end wiring of P2 `enterprise.rs` controls + predicate-level masking audit scheduled in `S05`.
- `SEC-10` (Dependency audit/deny, fuzzing, CI): `deny.toml` configured; `cargo-deny`, `cargo-audit`, `cargo-fuzz` `NOT RUN` locally; CI workflow fixed in `S01` (awaiting remote run).
