# VartaDB Implementation Plan

Governed by [VartaDB_PRD.md](plan/VartaDB_PRD.md) (v1.3), [VartaQL_Language_Specification.md](plan/VartaQL_Language_Specification.md) (v0.2-draft), [VartaDB_Development_Plan.md](plan/VartaDB_Development_Plan.md) (v2.1), and [VartaDB_Testing_Validation_Protocol.md](../VartaDB_Testing_Validation_Protocol.md) (`L1–L4`, [validation_manifest.json](validation_manifest.json)).

> **Current Stage:** **Phase 2.5 — Stabilization and PRD Alignment (`S01–S12`)**.  
> Historical repository milestones (`M0–M13`) are preserved below for traceability, reconciled against Plan v2.1 requirements. **Do not start Phase 3 (`M14–M17`)** until all mandatory `S01–S12` gates pass and the owner approves advancement.

---

## Phase 2.5 — Stabilization & PRD Alignment Queue (CURRENT)

| ID | Priority | Depends on | Action & Acceptance Gate | Status |
|---|---|---|---|---|
| `S01` | P0 | None | Fix Rust CI (`.github/workflows/ci.yml`: `dtolnay/rust-toolchain@master` + `toolchain: 1.100.1`), verify local toolchain/fmt/clippy/tests; native Ubuntu/Windows/macOS CI green | `IN_PROGRESS` *(local fix & checks pass; remote CI pending push)* |
| `S02` | P0 | None | Audit codebase vs PRD v1.3 & VartaQL v0.2-draft, reconcile `M0–M13`, produce `TEST_MATRIX.md` & `THREAT_MODEL.md`, update governance docs | `VERIFIED` |
| `S04` | P0 | `S01, S02` | Shared typed IR (`varta-ir`), ordered VartaQL pipeline stages (`.take()`, `.group()`, `.aggregate()`, legacy aliases), 3-valued predicate logic (`T/F/U`), `UNKNOWN_FIELD` / `UNSUPPORTED_FEATURE` | `VERIFIED` |
| `S03` | P0 | `S04` | SQL S1 (`varta-sql`) over shared IR (`SELECT`, `WHERE`, `ORDER BY`, `LIMIT`, `INSERT`, `UPDATE`, `DELETE`, `CREATE TABLE/INDEX`, `BEGIN/COMMIT/ROLLBACK`, `$1`), `SQL-01..07`, plus scoped S2 joins/aggs | `VERIFIED` |
| `S05` | P0 | `S01, S02` | End-to-end security audit & wiring: wire M12 `TenantManager`, `OidcVerifier`, `RowFieldPolicy` (including predicates), `KeyHierarchy`, `ChainedAuditLog` into `varta-core`/`varta-server`; `cargo-deny`/`audit`/`fuzz` | `VERIFIED` *(code/e2e wired & passing; `cargo-deny`/`audit` pending CI)* |
| `S09` | P0 | `S01, S02` | Wire M8 `VDBS` v2 segments, `HybridBlockCache`, and `GroupCommitter` into `Engine` Disk mode; fault-inject WAL, compaction, checkpoint, disk-full, PITR, CDC, idempotency | `VERIFIED` |
| `S06` | P1 | `S04, S05` | Typed reusable query contracts (versioned, parameter/result validation, effect inference, policy intersection, resource caps, `L18`/`L21`) | `VERIFIED` |
| `S07` | P1 | `S06, S03` | Guarded mutations (`change`/`preview`, redacted dry-run, approvals, expiry, collection mutation epoch check, one-use atomic token, `L19`/`L20`, SQL bypass denied) | `VERIFIED` |
| `S08` | P1 | `S01, S04` | End-to-end 1M-doc benchmark (>=4× cache RAM, bounded RSS), 60-min soak, meet P1 durable write target (500 ops/s, p99 <= 50 ms) | `IN_PROGRESS` *(10k/3s release bench & 16-writer GroupCommit 2,073 ops/s p99=23.77ms pass; 1M/60m soak `NOT RUN`)* |
| `S10` | P1 | `S03, S05` | Verify Rust/Python/TS SDK & CLI `--language vartaql\|sql` interoperability, parameter binding, cancellation, error mapping | `VERIFIED` *(Rust/Python/CLI pass; TS `tsc` pending Node/CI)* |
| `S11` | P1 | `S02..S10` | Reconcile `README.md`, `AGENTS.md`, `STATUS.md`, `KNOWN_LIMITATIONS.md`, `docs/spec/`, feature matrix against verified evidence | `VERIFIED` |
| `S12` | P1 | `S01–S11` | Reproducible `v0.1.0-alpha` artifacts, checksums, SBOM, release notes, clean OS validation, human review | `IN_PROGRESS` *(`scripts/package_alpha.py` & draft release notes ready; awaits `S08`, remote CI, & owner review)* |

---

## Crosswalk: Historical Repo Milestones (`M0–M13`) vs Plan v2.1 / PRD v1.3

| Repo ID | Historical Repo Scope | Current Audit Classification | Remaining Phase 2.5 Gap |
|---|---|---|---|
| `M0–M7` | Foundation, memory/disk, MVCC, VQL, auth, TLS server, Rust SDK, CLI | `PARTIAL` (Core P1 engine works; 55+ tests pass locally) | Missing `varta-sql` (`S03`), `varta-ir` (`S04`), `UNKNOWN_FIELD`/`UNSUPPORTED_FEATURE` (`S04`), CI remote run (`S01`), 1M/60m soak (`S08`) |
| `M8` | `VDBS` v2 segments, `HybridBlockCache`, `compact_segments`, `GroupCommitter` | `IMPLEMENTED_UNWIRED` (Unit/bench tested only; not wired into `Engine`) | Wire into `Engine` & `TransactionManager` + crash/fault tests (`S09`, `S08`) |
| `M9` | `Decimal`, `Timestamp`, `FieldConstraint`, composite/unique indexes, `SchemaMigration` | `IMPLEMENTED_VERIFIED_CORE` (Tested in `varta-txn`) | Validate SQL S2 semantics & shared IR binding (`S03`, `S04`) |
| `M10` | VQL `.join`, `.group_by`, `.agg`, `.union`, `PlanCost`, `EncryptedSpillSorter`, CLI REPL | `PARTIAL` (Works on fixed-slot VQL AST) | Reconcile with ordered pipeline & `.take`/`.group`/`.aggregate` (`S04`), SQL S2 (`S03`) |
| `M11` | Durable `request_id` idempotency, PITR (`restore_pitr`), `/v1/cdc` | `IMPLEMENTED_VERIFIED_CORE` (Tested in `varta-core`) | Fault-injection & CDC resume/expiry/auth hardening (`S09`, `S05`) |
| `M12` | `KeyHierarchy`, `TenantManager`, `OidcVerifier`, `RowFieldPolicy`, `ChainedAuditLog`, mTLS | `IMPLEMENTED_UNWIRED` (`enterprise.rs` tested in isolation; mTLS in `varta-server`) | Wire into `varta-core`/`varta-query`/`varta-server` end-to-end (`S05`) |
| `M13` | `/v1/metrics`, Python/TS SDKs, `p2_scale_bench.rs` | `PARTIAL` (Rust/Python/CLI `S10` verified; TS `tsc` & 1M/60m soak pending) | TS `tsc` in CI (`S10`), full end-to-end scale/soak (`S08`) |
| *New* | Typed Query Contracts & Guarded Mutations (Plan v2.1 `M9/M10`) | `IMPLEMENTED_VERIFIED_CORE` (`S06` & `S07` verified) | — |

---

## Historical Milestone Log (`M0–M13`, Preserved)

<details>
<summary>Expand original M0–M13 task checklist (historical record prior to Phase 2.5)</summary>

- **M0 (`M0-01`..`M0-06`):** Workspace (12 crates), `rust-toolchain.toml`, `deny.toml`, `ADR-0001..0004`, `docs/spec/`, `.github/workflows/ci.yml`.
- **M1 (`M1-01`..`M1-04`):** `varta-types`, canonical JSON, `varta-catalog`, `MemoryEngine`.
- **M2 (`M2-01`..`M2-04`):** MVCC version chains, `TransactionManager`, conflict detection, bounds.
- **M3 (`M3-01`..`M3-06`):** `ADR-0005`, OS adapter, WAL/Checkpoint/Manifest binary format, recovery, failpoint harness.
- **M4 (`M4-01`..`M4-05`):** `varta-vql` lexer/parser, `varta-query` planner/executor, `EXPLAIN`, fuzz/equivalence tests.
- **M5 (`M5-01`..`M5-05`):** `varta-security`, `varta-core`, `varta-protocol`, `varta-server`, `varta-client`, `varta-cli`, `SEC-01..12`.
- **M6 (`M6-01`..`M6-04`):** Backup/restore, `/v1/health` & `/v1/ready`, `p1_bench`.
- **M7 (`M7-01`..`M7-03`):** `tutorial.md`, `runbook.md`, `KNOWN_LIMITATIONS.md`.
- **M8 (`M8-01`..`M8-05`):** `ADR-0006`, `segment.rs`, `HybridBlockCache`, `compact_segments`, `group_commit.rs`.
- **M9 (`M9-01`..`M9-04`):** `Decimal`/`Timestamp`, composite/unique indexes, `build_index_online`, `FieldConstraint`/`ForeignKey`.
- **M10 (`M10-01`..`M10-04`):** `.join`/`.group_by`/`.agg`/`.union`, `PlanCost`, `spill.rs`, `vartadb shell`.
- **M11 (`M11-01`..`M11-03`):** `IdempotencyMarker`, `restore_pitr`, `/v1/cdc`.
- **M12 (`M12-01`..`M12-04`):** `ADR-0007`, `enterprise.rs`, mTLS in `varta-server`.
- **M13 (`M13-01`..`M13-03`):** `/v1/metrics`, Python & TS SDKs, `p2_scale_bench.rs`.

</details>
