# VartaDB Phase 3 — `M15` Plan, Version Proposal & Baseline Manifest

**Gate:** `PHASE_3_M15_ARCHITECTURE_APPROVAL_GATE`  
**Status:** `AWAITING_OWNER_APPROVAL` *(No `M15` production code implemented.)*

---

## 1. Connector Merge Verification (`Section 1` & `Section 9.1`)
- **`VartaDB-Connector` `phase-2.6-validation` → `main`:** Fast-forward merged `319a271a7b6e230e06ccb10e863cb12772a01c84` → **`d6948db58cf7d1607230ebad9708588d50bed5f7`**, preserving all 5 qualified commits (`7152558`, `5ca2a9d`, `0a50197`, `ec0282e`, `d6948db`) across `sdks/python/vartadb/client.py` and `sdks/typescript/src/index.ts`.
- **Package Publication:** `NOT_PUBLISHED` (compliant; requires separate approval).
- **Live 6-SDK E2E:** `49241338100` (`VartaDB` `d37f22c` + `VartaDB-Connector` `d6948db`) **`PASS`** across all 6 SDKs. *(Re-dispatch `49247889904` with `connector_ref=main` hit a transient Maven Central `maven-resources-plugin:3.4.0` download error; `main` == `d6948db`.)*

## 2. Final Phase 2.6 Baseline Manifest (`Section 2` & `Section 9.2`)
- **`VartaDB` (`main`):** `ba9f47f197b342721251a5990d39a9ad624978c7` (code parity `285088cd33ad9545219a23c637724caa86b252cd`; immutable tag **`v0.2.0-alpha.1`** @ `fd8dee7e19f4cfc26cbcafb666bd9ad56adc026d`).
- **`VartaDB` CI Evidence:** `49238027274` (`fd8dee7`, code-identical to `ba9f47f`) **`PASS`** all 4 jobs incl. `macos-latest` (`4m33s`); `49246254589` (`ba9f47f`) `Format/Clippy/Audit` + `ubuntu-latest` `PASS`, `windows-latest` hit `od108_sustained_full_engine_mvcc_gc_workload` (`expected sustained updates, got 2` debug-runner timing), `macos-latest` `cancelled` in queue.
- **`VartaDB-Connector` (`main`):** `d6948db58cf7d1607230ebad9708588d50bed5f7`.
- **`VartaDB-Studio` (`phase-2.6-validation`):** `992fc7afc1f47d1b71c2dafa55a8049c128e1372`.
- **Accepted Alpha Baseline:** Memory YCSB-B `43,569.0 ops/sec` (`48,000 ops/sec` preserved as future optimization target).
- **Open Governance Gates:** `Independent Human Reviewer` (`OD-03`/`OD-123`) = `PENDING`; `SQLC01` = `UNRESOLVED_NORMATIVE_ACCESS`.

## 3. Version Metadata Reconciliation Proposal (`Section 2` & `Section 9.4`)
- **Current State:** `Cargo.toml` workspace version is `0.1.0-dev` (`vartadb --version` → `vartadb 0.1.0-dev`), `v0.2.0-alpha.1` tag is immutable, and `VartaDB-Connector` versions are Python `0.2.0`, TypeScript `0.2.0`, Java/JDBC `0.1.0-alpha`.
- **Proposed Phase 3 Version Change (for `phase-3-dev` ONLY, upon owner approval):**
  - Bump `VartaDB` workspace `Cargo.toml` version from `0.1.0-dev` → **`0.2.0-dev`** (so `vartadb --version` reports `0.2.0-dev` during Phase 3, aligning with `v0.2.0-alpha.1` / `0.2.0` SDKs and preparing `v0.2.0` / `v0.3.0-alpha` without rewriting `v0.2.0-alpha.1`).
  - Align `VartaDB-Connector` Java/JDBC `pom.xml` (`0.1.0-alpha` → `0.2.0-dev`) when Phase 3 SDK work begins.

## 4. Phase 3 Branch Inventory (`Section 3` & `Section 9.5`)
- `phase-3-dev` (created from `ba9f47f197b342721251a5990d39a9ad624978c7`)
- `p3/kl03-decoder-fuzzing` (`bf244bd91c909faf9296b9373e639c2e6f862b3b` — Wave 0, 3 new fuzz targets)
- `p3/m15-ssi` (created from `phase-3-dev` — `ADR-0018` + `M15` planning)
- `phase-3-planning` (`docs/PHASE_3_IMPLEMENTATION_PLAN.md`)

## 5. Wave 0 Decoder Fuzzing (`Section 4`, `Section 9.6` & `Section 9.7`)
- Added `decode_audit_segment_bytes`, `decode_cdc_segment_bytes`, and `decode_cdc_offsets_bytes` and 3 dedicated libFuzzer targets in [fuzz/Cargo.toml](../../fuzz/Cargo.toml):
  1. `audit_segment_decode`
  2. `cdc_segment_decode`
  3. `cdc_offsets_decode`
- Integrated into [.github/workflows/qualify-fuzz.yml](../../.github/workflows/qualify-fuzz.yml) (all 8 targets × 900s on `x86_64-unknown-linux-gnu`).
- **Wave 0 Fuzz Execution Evidence ([`49248295707`](https://github.com/vartadb/VartaDB/actions/runs/49248295707) on `bf244bd`, `321,410,972` total units, `0` crashes):**
  - `audit_segment_decode` (NEW): `38,130,515` units (`cov: 2362`, `exec/s: 42320`)
  - `cdc_segment_decode` (NEW): `18,158,617` units (`cov: 1515`, `exec/s: 20153`)
  - `cdc_offsets_decode` (NEW): `23,681,954` units (`cov: 990`, `exec/s: 26284`)
  - `expr_eval`: `22,974,749` units | `protocol_decode`: `45,646,690` units | `sql_parser`: `36,786,789` units | `vql_parser`: `17,835,520` units | `wal_storage_decode`: `118,196,138` units.

## 6. `M15` Implementation & Qualification Plan (`Section 6` & `Section 9.9`)
1. **Stage M15.1 (`varta-txn`):** Implement `IsolationLevel::{SnapshotIsolation, Serializable}`, `SsiTracker` (`SIREAD` key + predicate/range locks, `in_conflict`/`out_conflict` pivot abort, bounded coarsening).
2. **Stage M15.2 (`varta-core` / `varta-query`):** Wire `SIREAD` read/scan/FK hooks, `Engine::gc_versions()` `Serializable` commit-history pinning, `SQLSTATE 40001`, and `CdcStore` abort exclusion.
3. **Stage M15.3 (`varta-sql`, `varta-vql`, `varta-server`):** `SET TRANSACTION ISOLATION LEVEL SERIALIZABLE`, `BEGIN SERIALIZABLE`, `/v1/capabilities` `"serializable_isolation": true`.
4. **Stage M15.4 (`VARF` Qualification):** Hermitage/Elle anomaly suite (write-skew, phantom, read-only), `40001` concurrency storm, `ADR-0015` FK + SSI matrix, YCSB-B `SI` vs `Serializable` parity benchmark, and WAL crash-recovery.

## 7. Enterprise 24h & FMC 72h Soak Profiles & Compute Budgets (`Section 8`)
- **Enterprise 24-Hour Soak (`T13` / `OD-03`):** Recommended 16+ vCPU, 64 GB RAM, 500 GB NVMe; full-engine SSI + temporal + views + durable Audit/CDC + GC; estimated spot/dedicated runner budget ~$25–$60/run *(requires separate owner compute approval before provisioning)*.
- **FMC 72-Hour Soak (`FMC09`):** Recommended 5-node `2/2/1` cluster (16+ vCPU, 64 GB RAM, NVMe per node); `5k` sustained / `15k` peak / `30k` stress synthetic TPS; estimated budget ~$250–$600/run *(requires separate owner compute approval)*.

## 8. Updated Traceability, Risks & `PHASE_3_M15_ARCHITECTURE_APPROVAL_GATE` (`Section 9.10–9.11`, `Section 10`)
- **`KL-03`:** **`QUALIFIED_WAVE_0`** (`49248295707`, 8 targets × 900s, `321,410,972` units, `0` crashes).
- **`M15`:** `ADR-0018` (`PROPOSED`), **NO production code implemented**.
- **`PHASE_3_M15_ARCHITECTURE_APPROVAL_GATE` Recommendation:** **`GO_FOR_M15_IMPLEMENTATION_UPON_ADR_0018_APPROVAL`** (subject to owner approval of [ADR-0018](../adr/0018-serializable-snapshot-isolation.md) and `0.2.0-dev` workspace version bump).
