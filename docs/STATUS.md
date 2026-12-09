# VartaDB Project Status

## Current baseline
- **Commit/branch:** `main` based on `39cd626` (`39cd6264e955128cb667a9671904440ec603b98d`), with local uncommitted Phase 2.5 updates + `examples/varta-admin` & `examples/varta-cms`
- **Current milestone:** **Phase 2.5 — Stabilization and PRD Alignment (`S01–S07, S09–S11` Verified; `S08` & `S12` Harness/Draft Ready)**
- **Next actionable task:** Run full `S08` (`VARTA_BENCH_DOCS=1000000 VARTA_SOAK_SECS=3600 cargo run --release -p varta-core --example p2_scale_bench`), push to validate remote CI (`S01`), and complete owner review (`S12`).
- **Verified tasks and evidence (2026-12-09 on `aarch64-apple-darwin`, Rust `1.100.1`):**
  - `cargo fmt --all -- --check`: **PASS**
  - `cargo clippy --workspace --all-targets --all-features -- -D warnings`: **PASS** (0 warnings across 14 workspace packages)
  - `cargo test --workspace --all-features`: **PASS** (**77 passed, 0 failed, 0 ignored** — includes `s10_sdk_cli_interop` and `varta-cli` language tests)
  - `cargo test --workspace --no-default-features`: **PASS** (**66 passed, 0 failed, 0 ignored**)
  - `cargo build --workspace --release`: **PASS**
  - `PYTHONPATH=sdks/python python3 -m unittest discover -s sdks/python/tests -v`: **PASS** (4 passed, 0 failed)
  - `cargo metadata --no-deps --format-version 1`: **PASS** (acyclic crate dependency DAG verified)
  - `S01` (CI/Toolchain): Fixed `.github/workflows/ci.yml` (`dtolnay/rust-toolchain@1.100.1` -> `dtolnay/rust-toolchain@master` with `toolchain: 1.100.1` matching `rust-toolchain.toml`). **Pending remote CI execution** (not pushed).
  - `S02` (Inventory & Gap Audit): Completed requirement-to-implementation gap matrix ([docs/TEST_MATRIX.md](TEST_MATRIX.md)) and threat model ([docs/THREAT_MODEL.md](THREAT_MODEL.md)).
  - `S03` (SQL S1/S2 Frontend over Shared IR): Created `crates/varta-sql` (`parse_sql_to_ir` with `CREATE TABLE`/`CREATE INDEX`/`INSERT`/`UPDATE`/`DELETE`/`SELECT`/`BEGIN`/`COMMIT`/`ROLLBACK`, `$1` positional params, strict schema validation, scoped `INNER JOIN`/`GROUP BY`/`COUNT`/`SUM`), added `plan_ir_statement` to `varta-query`, wired `QueryLanguage` into `varta-core`, `varta-protocol`, `varta-server`, `varta-client`, and `varta-cli --language`, and verified `SQL-01..07` + mixed-language Disk recovery in `s03_sql_conformance.rs`.
  - `S09` (Integrated Storage, Group Commit & Fault Injection): Wired `GroupCommitter` (`DiskConfig.group_commit`), `HybridBlockCache`, and `SegmentWriter`/`SegmentReader` (`write_v2_segment`, `read_v2_segment_record`) into `varta_core::Engine`; verified 8-writer concurrent group commit + checkpoint + reopen, `Failpoint::AfterWalWriteBeforeSync` -> `UnknownCommit` + `write_disabled`, `HybridBlockCache` hits, and Snapshot Isolation write-write conflict in `crates/varta-core/tests/s09_durability_fault_injection.rs`.
  - `p2_scale_bench` (`--release`, `VARTA_BENCH_DOCS=10000`, `VARTA_SOAK_SECS=3`): **PASS** (`19.7x` cache ratio, lookups `4,608 ops/s` p99 `245 us`, RSS `3,904 -> 6,064 KiB`, 16-writer `GroupCommitter` **`2,073 ops/s`**, **`p99 = 23.77 ms`**, 3s mixed soak `416 ops` RSS `5,952 KiB`; full 1M-doc & 60-min soak `NOT RUN`).
  - `python3 scripts/package_alpha.py`: **PASS** (generates `target/release-dist/vartadb-0.1.0-alpha-sbom.cdx.json` + `SHA256SUMS`; release notes drafted in `docs/RELEASE_NOTES_v0.1.0-alpha.md`).
  - `S11` (Documentation & Spec Reconciliation): Reconciled `README.md`, `docs/KNOWN_LIMITATIONS.md`, `docs/FEATURES_AND_SPECIFICATIONS.md`, `docs/STATUS.md`, `docs/IMPLEMENTATION_PLAN.md`, `docs/TEST_MATRIX.md`, and `docs/validation_manifest.json` against verified Phase 2.5 evidence (`S01–S07, S09, S10`); `validate_governance.py --ci` passes.
  - `S10` (SDK & CLI Interoperability): Added `VartaClient::connect_with_timeout` & `DeadlineExceeded` timeout mapping in `varta-client`, `--language vartaql|sql` + `.language` REPL command in `varta-cli`, `language="vartaql"|"sql"` + `DEADLINE_EXCEEDED` timeout/cancellation mapping in Python (`sdks/python`) & TypeScript (`sdks/typescript`) SDKs; verified via `s10_sdk_cli_interop.rs`, `varta-cli` unit test, and 4 Python `unittest` cases (`node`/`npm` not installed locally so TS build is `NOT RUN`).
  - `S07` (Guarded Mutations): Implemented `varta-txn` serialized `collection_epochs` & `Transaction::require_collection_epoch` (`ADR-0010`) and `crates/varta-core/src/guarded_mutations.rs` (`parse_vql_guarded_mutation`, `register_guarded_mutation`, read-only redacted `preview_guarded_mutation`, separation-of-duties `approve_guarded_mutation`, atomic one-use + idempotent `execute_guarded_mutation`, and `set_guarded_mutation_required` blocking raw VartaQL/SQL `UPDATE`/`DELETE` bypasses); verified `L19` & `L20` in `crates/varta-core/tests/s07_guarded_mutations.rs` (3 tests).
  - `S06` (Typed Reusable Query Contracts): Implemented `varta-catalog` `Catalog::version()` epoch tracking, `ExecutionStats` (`scanned_rows`, `returned_rows`, `estimated_memory_bytes`) & `max_scanned_rows`/`max_memory_bytes` in `varta-query`, and `crates/varta-core/src/contracts.rs` (`ADR-0009`: immutable `(name, version)` registry, `parse_vql_contract_def`, optional vs nullable type distinction, `IrEffect` checking, `L18` policy intersection, catalog invalidation, `L21` fail-closed output validation, SHA-256 audit fingerprint) for both VartaQL and SQL; verified 3 tests in `crates/varta-core/tests/s06_query_contracts.rs`.
  - `S04` (Shared Typed IR & VartaQL v0.2-draft Alignment): Created `crates/varta-ir` (`ADR-0008`), added `UNKNOWN_FIELD`/`UNSUPPORTED_FEATURE` to `varta-types`, updated `varta-vql` to ordered `Vec<PipelineStage>` + `.take`/`.group`/`.aggregate`/backticks/aliases/multi-key `sort`, implemented Kleene 3-valued logic (`TruthValue`) and `PhysicalPlan::Pipeline` in `varta-query`, fixed `IndexRangeScan` vs `CollectionScan` type-mismatch equivalence (`L06`/`L15`), and verified `L01–L17` in `s04_vartaql_conformance.rs`.
- **Failed tests/blockers & Not-Run checks:**
  - `cargo-deny`, `cargo-audit`, `cargo-fuzz`: **NOT RUN** (not installed in local environment; `deny.toml` configured for CI).
  - GitHub Actions Linux (`ubuntu-latest`), Windows (`windows-latest`), macOS (`macos-latest`) matrix: **NOT RUN** (local CI fix awaiting push authorization).
  - 1M-document benchmark & 60-minute soak test: **NOT RUN**.
- **Security and durability risks (from S02 Audit):**
  1. **Active Disk Working Set:** `VDBS` v2 segments, `HybridBlockCache`, and `GroupCommitter` are now wired into `Engine`; 1M-doc larger-than-RAM end-to-end benchmark & 60-min soak remain `NOT RUN` (`S08`).
  2. **1M-doc scale benchmark & 60-min soak (`S08`).**
- **Open decisions:**
  - Owner authorization to push `S01`/`S02` updates to `origin/main` to validate GitHub Actions CI matrix.
  - Confirmation of Phase 2.5 execution order (`S04 → S03 → S05/S09 → S06 → S07 → S08/S10 → S11 → S12`).
- **Last update:** 2026-12-09

---

## Historical Baseline (Repo `M0–M13`, Prior to Phase 2.5 Audit)

> **Note:** The historical records below are preserved from prior repository iterations (`d0d43f2`..`39cd626`). Under PRD v1.3 and Development Plan v2.1, these historical milestone labels do **not** represent Phase 2.5 acceptance; see [docs/IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md) and [docs/TEST_MATRIX.md](TEST_MATRIX.md) for the reconciled status.

- **M0–M7 (P1 Developer Preview):** Reported complete in repo history (12 crates, `#![forbid(unsafe_code)]`, `p1_bench` 2,000-doc sample: Memory PK 144,856 ops/s, Disk warm PK 77,340 ops/s, Disk sync write 246 ops/s).
- **M8 (`crates/varta-storage/src/segment.rs`, `group_commit.rs`, `ADR-0006`):** `VDBS` v2 encrypted segments, `HybridBlockCache`, `compact_segments`, `GroupCommitter` implemented as standalone modules + 4 integration tests.
- **M9 (`varta-types`, `varta-catalog`, `varta-txn`):** `Decimal`/`Timestamp`, `FieldConstraint`, composite/unique indexes, `SchemaMigration`, `build_index_online` + 4 integration tests.
- **M10 (`varta-vql`, `varta-query`, `varta-cli`):** `.join`, `.group_by`, `.agg`, `.union`, `CollectionStats`/`PlanCost`, `EncryptedSpillSorter`, `vartadb shell` + 3 integration tests.
- **M11 (`varta-storage`, `varta-core`, `varta-server`):** Durable `request_id` idempotency, PITR (`restore_pitr`), `/v1/cdc` + 3 integration tests.
- **M12 (`varta-security/src/enterprise.rs`, `ADR-0007`):** `KeyHierarchy`, `TenantManager`, `MtlsIdentityMap`, `OidcVerifier`, `RowFieldPolicy`, `ChainedAuditLog`, `tls_client_ca_pem` + 4 integration tests.
- **M13 (`varta-server`, `sdks/python`, `sdks/typescript`):** `GET /v1/metrics`, Python & TypeScript SDKs, `p2_scale_bench.rs`.
