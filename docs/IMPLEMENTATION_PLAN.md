# VartaDB Implementation Plan

Governed by [VartaDB_PRD_V5.md](plan/VartaDB_PRD_V5.md) (**v1.6**, canonical incl. §7B `LS01–LS18` Phase 2.6 VartaQL stabilization & §10B `FMC01–FMC10`; [VartaDB_PRD_V4.md](plan/VartaDB_PRD_V4.md) v1.5, [VartaDB_PRD_V3.md](plan/VartaDB_PRD_V3.md) v1.4, and [VartaDB_PRD.md](plan/VartaDB_PRD.md) v1.3 preserved for history), [VartaQL_Language_Specification_v0.4.md](spec/vartaql-v0.4/VartaQL_Language_Specification_v0.4.md) (`0.4-draft`), [VartaDB_Development_Plan.md](plan/VartaDB_Development_Plan.md) (**v2.3**), and [VartaDB_Testing_Validation_Protocol.md](../VartaDB_Testing_Validation_Protocol.md) (`L1–L4`, [validation_manifest.json](validation_manifest.json)).

> **Current Stage:** **Phase 2.5 (`S01–S12` `VERIFIED`) → Phase 2.6 (`v0.2.0-alpha.1` released) → Phase 3 (`M15` `M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` at `cab81fe`; `M14` `M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` at `310b1fb` / `9668af4` per [PHASE_3_M14_FINAL_QUALIFICATION_REPORT.md](PHASE_3_M14_FINAL_QUALIFICATION_REPORT.md); `TD02`, `TD03`, `M16`, `EP01–EP06`, `FMC01–FMC10` gated on owner approval)**.
> Historical repository milestones (`M0–M13`) and Phase 2.5 (`S01–S12`) are preserved below.

---

## Phase 2.5 — Stabilization & PRD Alignment Queue (CURRENT)

| ID | Priority | Depends on | Action & Acceptance Gate | Status |
|---|---|---|---|---|
| `S01` | P0 | None | Fix Rust CI (`.github/workflows/ci.yml`: `dtolnay/rust-toolchain@master` + `toolchain: 1.100.1`), verify local toolchain/fmt/clippy/tests; native Ubuntu/Windows/macOS CI + `cargo-deny`/`cargo-audit` + TS `tsc` green | `VERIFIED` *(GitHub Actions run `48473615185` on commit `99687d8b40`: `lint-and-audit`, `ubuntu-latest`, `macos-latest`, `windows-latest` all `success`; `cargo-fuzz` `NOT RUN`)* |
| `S02` | P0 | None | Audit codebase vs PRD & VartaQL v0.2-draft, reconcile `M0–M13`, produce `TEST_MATRIX.md` & `THREAT_MODEL.md`, update governance docs | `VERIFIED` *(reconciled to PRD v1.4 / Dev Plan v2.2 on `2026-12-10`)* |
| `S04` | P0 | `S01, S02` | Shared typed IR (`varta-ir`), ordered VartaQL pipeline stages (`.take()`, `.group()`, `.aggregate()`, legacy aliases), 3-valued predicate logic (`T/F/U`), `UNKNOWN_FIELD` / `UNSUPPORTED_FEATURE` | `VERIFIED` |
| `S03` | P0 | `S04` | SQL S1 (`varta-sql`) over shared IR (`SELECT`, `WHERE`, `ORDER BY`, `LIMIT`, `INSERT`, `UPDATE`, `DELETE`, `CREATE/DROP TABLE/INDEX`, `BEGIN/COMMIT/ROLLBACK`, `$1`), `SQL-01..07`, plus scoped S2 joins/aggs | `VERIFIED` |
| `S05` | P0 | `S01, S02` | End-to-end security audit & wiring: wire M12 `TenantManager`, `OidcVerifier`, `RowFieldPolicy` (including predicates), `KeyHierarchy`, `ChainedAuditLog` into `varta-core`/`varta-server`; `cargo-deny`/`audit`/`fuzz` | `VERIFIED` *(runtime/e2e wired & tested; remote `cargo-deny`/`audit` passed on `51e9a1c`, re-check pending push of `2bfbfa5`/`ba6a6e0`)* |
| `S09` | P0 | `S01, S02` | Wire M8 `VDBS` v2 segments, `HybridBlockCache`, and `GroupCommitter` into `Engine` Disk mode; fault-inject WAL, compaction, checkpoint, disk-full, PITR, CDC, idempotency | `VERIFIED` |
| `S06` | P1 | `S04, S05` | Typed reusable query contracts (versioned, parameter/result validation, effect inference, policy intersection, resource caps, `L18`/`L21`) | `VERIFIED` |
| `S07` | P1 | `S06, S03` | Guarded mutations (`change`/`preview`, redacted dry-run, approvals, expiry, collection mutation epoch check, one-use atomic token, `L19`/`L20`, SQL bypass denied) | `VERIFIED` |
| `S08` | P1 | `S01, S04` | End-to-end 1M-doc benchmark (>=4× cache RAM, bounded RSS), larger-than-RAM workload, 60-min soak, meet P1 durable write target (500 ops/s, p99 <= 50 ms) | `VERIFIED` *(2026-12-10 full run in [benchmarks/s08_raw_results.log](benchmarks/s08_raw_results.log), `1h0m51s`, exit `0`: 1M segment write `30,179 docs/s` `15.4x` cache, 4x+ lookups `908 ops/s` p99=`3.65 ms`, 16-writer GroupCommit `2,045 ops/s` p99=`10.86 ms`, 60m soak `60/60` windows with `6` WAL checkpoint rotations, `peak_rss=89,040 KiB`, `total_errors=0`, exact recovery `checkpoint_seq=458631`, `latest_seq=476865`, `replayed_wal_entries=18234`)* |
| `S10` | P1 | `S03, S05` | Verify Rust/Python/TS SDK & CLI `--language vartaql\|sql` interoperability, parameter binding, cancellation, error mapping | `VERIFIED` *(Rust/Python/CLI verified locally; TS `tsc` passed remotely at `51e9a1c`, `NOT RUN` locally)* |
| `S11` | P1 | `S02..S10` | Reconcile `README.md`, `AGENTS.md`, `STATUS.md`, `KNOWN_LIMITATIONS.md`, `docs/spec/`, feature matrix against verified evidence | `VERIFIED` *(docs updated for `GAP-08`/`GAP-09`, verified `S08`, and PRD v1.4 / Plan v2.2)* |
| `S12` | P1 | `S01–S11` | Reproducible `v0.1.0-alpha` artifacts, checksums, SBOM, release notes, clean OS validation, independent human review | `VERIFIED` *(Owner GO on `2026-12-10`; merged `phase-2.5-validation` -> `main` at `ef3babf`, tagged `v0.1.0-alpha`, published GitHub Pre-Release with CycloneDX SBOM & `SHA256SUMS`; Phase 2.6 `VQL01–VQL15` gated before Phase 3)* |

### Post-Release YCSB Performance Optimization (`511edc7`)

- **`511edc7` (`main`):** Added YCSB Workloads A–F harness ([ycsb_bench.rs](../crates/varta-core/examples/ycsb_bench.rs), [YCSB_BENCHMARK.md](benchmarks/YCSB_BENCHMARK.md)) and implemented `PrimaryKeyLookup` pushdown (`_id == $id`) + `O(log N + K)` `BTreeMap` `IndexRangeScan` with `Sort`/`Limit` pushdown (`memory` A: `147.7 -> 60,674.6 ops/s`, E: `89.3 -> 8,434.7 ops/s`, F: `143.8 -> 49,806.9 ops/s`; `disk` E: `96.8 -> 1,995.7 ops/s`).

---

## Phase 2.6 — VartaQL v0.4 Language Stabilization Queue (PRD v1.6 §7B, `VQL01–VQL15`)

> **Execution Order:** `VQL01 → VQL02 → VQL03 → VQL04 → VQL05 → VQL06 → VQL07 → VQL08 → VQL09 → VQL11 (policy freeze) → VQL10 → VQL12 → VQL13 → VQL14 → VQL15`. Owner approved Phase 2.6 execution (`2026-12-11`, [ADR-0013](adr/0013-vartaql-v0.4-ls01-ls18-resolutions.md) `ACCEPTED`).

| ID | Depends on | Deliverable & Scope Summary | Status |
|---|---|---|---|
| `VQL01` | `P2.5` baseline | Consolidated v0.4 specification suite ([docs/spec/vartaql-v0.4/](spec/vartaql-v0.4/VartaQL_Language_Specification_v0.4.md)), `LS01–LS18` traceability, & [ADR-0013](adr/0013-vartaql-v0.4-ls01-ls18-resolutions.md) | `VERIFIED` *([ADR-0013](adr/0013-vartaql-v0.4-ls01-ls18-resolutions.md) `ACCEPTED` on `2026-12-11` under PRD v1.6 §7B defaults)* |
| `VQL02` | `VQL01` | Phase-labeled formal grammar ([VartaQL_Formal_Grammar.ebnf](spec/vartaql-v0.4/VartaQL_Formal_Grammar.ebnf)) & lexical/conformance matrix ([VartaQL_Conformance_Test_Suite.md](spec/vartaql-v0.4/VartaQL_Conformance_Test_Suite.md)) | `VERIFIED` *(82 productions verified; zero dangling non-terminals; `L01–L24` + `VL26-001..030` mapped)* |
| `VQL03` | `VQL02` | Parser & ordered typed AST: contextual keywords, `true`/`false` gates, literal-cmp gate, golden AST & formatter roundtrip | `VERIFIED` *(2026-12-11: `VartaqlDialect::{V0_4, V0_2Legacy}`, contextual stage keywords, `TokenKind::QuotedIdent`, `Expr::BoolLiteral`, canonical `format_statement` roundtrip, migrated canonical `.take`/`.group`/`.aggregate`, `varta-vql` 10/10 + `varta-query` 11/11 + full workspace `89/89` PASS)* |
| `VQL04` | `VQL03` | Exact `i64`/`f64` ordering, explicit bytes encoding, feature-gated `Decimal`/`Date`/`Timestamp`, nested strict schema & `Optional`≠`Nullable` | `VERIFIED` *(2026-12-11: `LS17` `ErrorCode`s, `cmp_i64_f64` & `cmp_numeric`, 38-digit `Decimal` math/rounding, `parse_prefixed_bytes`/`$bytes`, `Date::parse_iso`/`Timestamp::parse_rfc3339`/`TypeFeatureGates`, recursive `FieldDef.nested_fields` & strict VartaQL/SQL planner path checks; `varta-types` 13/13, `varta-catalog` 3/3, `varta-query` 12/12, full workspace `96/96` PASS)* |
| `VQL05` | `VQL04` | Checked arithmetic, explicit casts, computed projections, conditionals & short-circuit error preservation | `VERIFIED` *(2026-12-11: `TokenKind::{Plus, Minus, Star, Slash, Percent}`, `ValueExpr::{Field, UnaryNeg, Binary, Cast, If, Call}`, `Expr::CompareExpr`, `BoundProjection`/`eval_value_expr`, `bound_expr_may_error` safe index fallback preserving `Unknown and Error` -> `NumericOverflow`, checked arithmetic/casts/functions/short-circuit `if`, `varta-vql` 11/11 + `varta-ir` 2/2 + `varta-query` 14/14 + full workspace `99/99` PASS)* |
| `VQL06` | `VQL03–05` | Typed `Relation`/`OrderedRelation`/`GroupedRelation`, parameterized `.take($n)`, deterministic logical row identity | `VERIFIED` *(2026-12-11: `LimitSpec::{Literal, Param}`, `RelationKind` state machine rejecting bare/misordered `.group(...)`, `bind_limit_spec`, hidden `_id` tie-break across `.select(...)` -> `.sort(...)`, `KeysetCursor::validate`, `varta-vql` 12/12 + `varta-ir` 3/3 + `varta-query` 16/16 + full workspace `103/103` PASS)* |
| `VQL07` | `VQL06` | Join alias grammar & self-join `AMBIGUOUS_REFERENCE`, left join `Missing` vs `NULL`, aggregate arity/empty/overflow rules | `VERIFIED` *(2026-12-11: `JoinType::{Inner, Left}`, `as <alias>` / `type = "left"`, self-join `AMBIGUOUS_REFERENCE`, `LEFT JOIN` `Missing` in VartaQL vs `NULL` in SQL + null-key exclusion, aggregate arity validation, `row_get_path` `count(path)` skipping null/missing, empty global singleton vs empty grouped 0 rows, checked `sum`/`avg` overflow -> `NumericOverflow`, `varta-vql` 13/13 + `varta-ir` 3/3 + `varta-query` 19/19 + `s03_sql_conformance` 2/2 + full workspace 107/107 PASS)* |
| `VQL08` | `VQL04–07` | Shared `varta-ir` semantic parity across SQL S1/S2 & VartaQL, new diagnostic `ErrorCode` variants (`LS17`) | `TESTED_LOCALLY` *(PARTIAL — NOT QUALIFIED: `S1` + scoped `S2` `INNER`/`LEFT JOIN`, `GROUP BY`, `COUNT/SUM/MIN/MAX/AVG` pass locally `4/4` + `3/3`, but `HAVING`, `DISTINCT`, `OFFSET`, `WITH` CTEs, subqueries, `CHECK`/`FK` & `SQLC04` remain `PLANNED`)* |
| `VQL09` | `VQL06, VQL08` | Typed query contracts audit: strict pre-publish validation vs explicit provisional streaming (`L21`), intersected quotas & spill | `VERIFIED` *(2026-12-11: `ContractDeliveryMode::{Strict, Provisional}`, `ProvisionalStreamEvent::{Chunk, Complete, TerminalError}`, `validate_row_output` -> `ErrorCode::ContractViolation` pre-publish (`L21`), `PolicyLimits.allow_spill` fail-closed intersection (`L18`) gating `spill_dir` + `spill = true|false` contract block syntax & clean spill temp cleanup, `s06_query_contracts` 4/4 + full workspace 109/109 PASS)* |
| `VQL11` | `VQL08` | **Freeze Protected Data Policy:** fail-closed auth before evaluation (`L11`, never mask to `Missing`), opaque errors, audit & all-entry enforcement | `VERIFIED` *(2026-12-11: single choke point `authorize_ir_and_acquire_tenant` (Session, SessionTransaction, managed txns, contracts, guarded mutations; VartaQL + SQL) returns non-enumerating `FORBIDDEN "access denied"` for hidden-field predicates/sort/group/aggregate/nested/EXPLAIN and renamed projections, cross-tenant access, and non-admin drop of protected collections; exact hidden field/tenant only in restricted `ChainedAuditLog`; `Engine::is_protected_collection` + admin-only audited `set_row_field_policy_as`; `vql11_protected_policy` 2/2 + full workspace 111/111 PASS)* |
| `VQL10` | `VQL08–09, VQL11` | P2 ordered bounded mutations, `.get()` `NOT_FOUND` writes, record-local `ensure` assertions, atomic guarded preview/consume (`L19`/`L20a–d`) | `VERIFIED` *(2026-12-11: `Statement`/`IrStatement` ordered bounded `.where(...)[.sort(...)][.take(K)].update|delete`, `.get($id).update|delete|ensure` (`require_target -> NotFound`), `transaction:` blocks + record-local `ensure` RYOW/False/Unknown -> `AssertionFailed` & unsafe multi-record/aggregate rejection -> `UnsupportedFeature`, `PhysicalPlan::Update` computed `BoundValueExpr` patches, `PreviewRecord.in_flight` atomic race guard, `DiskJournal` `AfterWalWriteBeforeSync` -> `UnknownCommit` vs `BeforeWalWrite` -> `CertainFailure`, `varta-vql` 14/14 + `s07_guarded_mutations` 3/3 + `vql10_mutations_and_assertions` 4/4 + full workspace 116/116 PASS)* |
| `VQL12` | `VQL07–11` | Differential scan vs index equivalence preserving errors & short-circuiting; before/after YCSB + `S08` benchmark comparison (`<=10%` regression gate) | `VERIFIED` *(2026-12-11: `extract_index_range` left-to-right prefix-only `And` extraction preserving short-circuit `TypeError`, `Transaction::index_range_scan_limit` `write_set` type homogeneity check, `prop_differential_ops_nulls_and_staged_writes_match_scan` + `vql12_vl26_027_optimizer_differential_errors_and_short_circuit_parity` (`varta-query` 21/21, full workspace 118/118 PASS); release YCSB A–F + `p2_scale_bench` smoke `0` errors in `vql12_ycsb_raw_results.log` / `vql12_memory_ycsb.log`)* |
| `VQL13` | `VQL08–12` | Language/version negotiation (`0.4` vs `0.2-legacy`), formatter, diagnostics, SDK (`VartaDB-Connector`) & Studio compatibility | `TESTED_LOCALLY` *(PARTIAL — NOT QUALIFIED: protocol `language_version`, `/v1/capabilities`, `vartadb format`, `VartaClient` pass locally `2/2` + `2/2`, but unified CLI `CLI01–10` `\meta`/profiles/CSV/PTY `VF-028` is incomplete, `VartaDB-Connector` E2E is `NOT_RUN` (`T10`), and `VartaDB-Studio` has `DEFECT-STUDIO-001` `.agg(` & `NOT VERIFIED` in CI)* |
| `VQL14` | `VQL01–13` | Full `L01–L24` + `VL26-001..030` conformance, parser fuzzing, concurrency/crash recovery & multi-OS matrix | `TESTED_LOCALLY` *(PARTIAL — NOT QUALIFIED: local macOS `125/125` + `--release` + `VL26-022/029/030` PASS, but hosted `ubuntu`/`macos`/`windows` CI, `cargo-deny`, `cargo-audit`, and `cargo-fuzz` are pending `T02`)* |
| `VQL15` | `S01–S12, VQL14` | Signed qualification report, updated `STATUS`/`IMPLEMENTATION_PLAN`, independent review & explicit owner P3 authorization | `IN_PROGRESS` *(NOT QUALIFIED / NOT `OWNER_APPROVED`: awaiting `T02` CI, `SQLC01–07`, `CLI01–10`, `OD-04` connector E2E, independent review & owner `GO`)* |

### Post-Audit Phase 2.5 Remediation Increments (GAP-08 / GAP-09)

- **`GAP-08` (`2bfbfa5`):** Added `DROP TABLE` / drop collection DDL across `varta-vql`, `varta-sql`, `varta-ir`, `varta-catalog`, `varta-core`, WAL replay, guarded mutation check, and checkpoint WAL sequence synchronization (verified locally; awaits remote CI push).
- **`GAP-09` (`ba6a6e0`, [ADR-0011](adr/0011-multi-database-registry.md)):** Added Multi-Database Registry, `/v1/databases` routes, and `X-Varta-Database` request scoping (verified locally; awaits remote CI push).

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

---

## Future Roadmap Backlog (PRD v1.4 / Plan v2.2 — `PLANNED`, Gated on Phase 2.5 Exit)

> **Guardrail:** All items below are **`PLANNED`** and **NOT IMPLEMENTED**. Phase track labels (`P3A`, `P3B`, `P3C`, `P4A`, `P4B`, `P5`) do not override hard dependencies; see [VartaDB_Development_Plan.md §5A](plan/VartaDB_Development_Plan.md) for the dependency graph, threat model expectations, and acceptance evidence.

### Phase 3 — Core Enterprise, Programmability & Trusted Database (`P3A`, `P3B`, `P3C`)

| ID | Track | Depends on | Scope Summary | Status |
|---|---|---|---|---|
| `M14` | `P3C` | `S01–S12` + Owner GO | Temporal system-time snapshots, provenance (`as_of`), copy-on-write branches, bounded quota & merge conflict rules | `PLANNED` |
| `M15` | `P3C` | `S01–S12` + Owner GO | Serializability ADR & implementation (write-skew elimination, reference histories, anomaly detection, retry policy) | `QUALIFIED` *(`M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` on frozen `cab81fe`: 3,600s SSI soak (`573,271` committed, `905 ms` recovery, `0` errors), Elle 3-seed `49330950234`, Fuzz `49330984275`, SQL Diff `49330992173`, 6-SDK E2E `49331000918`, Studio E2E `4d8ddcb`, Perf+S08 `49330977412` (`KL-02`: `TARGET_MET` at `57,971.7 ops/s`), Linux+Windows CI `49330949961`, native `aarch64-apple-darwin` CI+VARF `PASS`; GitHub `macos-latest` `CANCELLED`; `Independent Human Reviewer` `PENDING`)* |
| `M16` | `P3C` | `M14`, `S09` | Vetted consensus replication, fencing, failover, partition tolerance (`no cross-shard ACID` unless separately validated) | `PLANNED` |
| `M17` | `P3C` | `S03`, `S10` + Owner GO | PostgreSQL wire profile & selected driver/ORM interoperability | `PLANNED` |
| `EP01` | `P3A` | `S03`, `S04` + Owner GO | Persistent logical views (security invoker default) & transactional materialized views with acyclic dependency tracking | `PLANNED` |
| `EP02` | `P3A` | `S03`, `S04` + Owner GO | SQL window functions, bounded recursive CTEs, temporary tables & complex joins via `varta-ir` | `PLANNED` |
| `EP03` | `P3A` | `EP01`, `EP02`, VartaScript Spec ADR | `VartaScript` typed procedural DSL over shared IR (bounded loops/recursion/CPU/mem, zero OS/eval access) | `PLANNED` |
| `EP04` | `P3A` | `EP03`, `M15` *(where serializable)* | Transactional `BEFORE`/`AFTER` row triggers (`OLD`/`NEW`, rollback atomicity, deterministic WAL replay) | `PLANNED` |
| `EP05` | `P3A` | `EP04`, `S09` | Async `AFTER COMMIT` durable transactional outbox & persistent lease scheduler (at-least-once, DLQ, fencing) | `PLANNED` |
| `EP06` | `P3A` | `EP01–EP05` incrementally | Programmable-object DDL lifecycle (`CREATE`/`ALTER`/`DROP`/`CALL`), grants, versioning, audit & backup/restore | `PLANNED` |
| `TD01` | `P3B` | `S07`, `EP01`/`EP06` | `VartaGuard` — redacted impact graph preview, explicit incompleteness bounds & replay/TOCTOU defenses | `PLANNED` |
| `TD02` | `P3B` | `M15` (mandatory), `M9` | `VartaRules` — versioned declarative cross-record invariants enforced atomically at commit | `OWNER_APPROVED` (`TD02_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`, `40bcb8e`, [TD02_QUALIFICATION_MANIFEST.json](TD02_QUALIFICATION_MANIFEST.json)) |
| `TD03` | `P3B` | `M14` (mandatory), `TD01`, `EP05` | `VartaUndo` — selective compensating transactions with conflict & external-effect checks; respects erasure/retention | `TESTED_LOCALLY` (`p3/td03-vartaundo`, [PHASE_3_TD03_QUALIFICATION_REPORT.md](PHASE_3_TD03_QUALIFICATION_REPORT.md)) |
| `TD04` | `P3B` | `S05`, `varta-catalog` | `Data Passport` — typed origin, classification, purpose, retention & lineage propagation | `PLANNED` |
| `TD05` | `P3B` | `S06`, `varta-core` | `Query SLA Contract` — workload classes, admission control, fair scheduling & bounded deadlines | `PLANNED` |
| `TD06` | `P3B` | `S05`, `TD04` | `Purpose-Based Access` — independently authorized purpose intersected with RBAC/ABAC/row-field/retention | `PLANNED` |
| `TD07` | `P3B` | `S05`, `S09` | `Behavioral Database Firewall` — explainable anomaly rules across SQL/VartaQL/VartaScript (observe default -> explicit block) | `PLANNED` |

### Phase 4 — Intelligent Database & Unified Platform (`P4A`, `P4B`)

| ID | Track | Depends on | Scope Summary | Status |
|---|---|---|---|---|
| `M18` | `P4A` | `S05`, `S06`, `S07` | First-class delegated AI agent identity, read-only default, per-agent quotas & delegation audit | `PLANNED` |
| `AI01` | `P4A` | `M14`, `TD01`, `TD02`, `EP05` | `VartaSim` — quota-bound CoW branch what-if execution with outbound effects disabled | `PLANNED` |
| `AI02` | `P4A` | `M18`, `M14`, `TD01`, `TD04`, `TD06` | `VartaAgent` — sandboxed branch workspace, typed contracts, prompt-injection defense & reviewed merge | `PLANNED` |
| `AI03` | `P4A` | `TD04`, `varta-ir` | `Explainable Query Results` — bounded authorized lineage without exposing hidden records | `PLANNED` |
| `AI04` | `P4A` | `S08`, `AI01` | `Autonomous Advisor` — shadow-evaluated index/rewrite recommendations with approval & rollback | `PLANNED` |
| `AI05` | `P4A` | `TD01`, `TD06`, `M14` | `Policy & Schema Simulation` — pre-migration regression & privacy impact preview | `PLANNED` |
| `M19` | `P4B` | `S04`, `S05`, `S08` | Vector similarity (`exact` vs `ANN`, `recall@k`) & full-text search under unified IDs & RBAC | `PLANNED` |
| `M20` | `P4B` | `S04`, `S05` | Bounded graph traversal (visited-set, depth & expansion budgets, per-step policy checks) | `PLANNED` |
| `M21` | `P4B` | `EP01`, `S09` | Incremental materialized views / HTAP isolation & metered capability-based WASM sandbox | `PLANNED` |
| `UP01` | `P4B` | `S04`, `M9` | Geo & time-series operators/indexes, retention & downsampling | `PLANNED` |
| `UP02` | `P4B` | `EP01`, `M21`, `S09` | Continuous queries, streaming windows & HTAP workload isolation | `PLANNED` |
| `UP03` | `P4B` | `S06`, `M16` | Federation with typed contracts, pushdown equivalence, residency & scoped credentials | `PLANNED` |
| `UP04` | `P4B` | `M14`, `M8` | Offline edge sync & adaptive placement (explicit conflict semantics; no blind LWW for financial records) | `PLANNED` |

### Phase 5 — Research Track (`R1–R6`, `RD01–RD05` — Explicit Promotion Required)

| ID | Linked Track | Scope Summary | Status |
|---|---|---|---|
| `R1–R6` | Core Research | Semantic operators, speculative transactions, IVM, disaggregated storage, adaptive indexes, confidential/hardware exploration | `PLANNED` *(Research)* |
| `RD01` | `M16`, `R5` | Self-healing infrastructure & fenced replica repair recommendations | `PLANNED` *(Research)* |
| `RD02` | `TD04`, `R6` | Confidential computing, privacy budgets & verifiable query receipts | `PLANNED` *(Research)* |
| `RD03` | `S06`, `R1`/`R5` | Semantic catalog/cache, data-quality rules & bounded AQP | `PLANNED` *(Research)* |
| `RD04` | `M14`, `TD04`, `R2` | Schema time travel, historical event replay & automated residency | `PLANNED` *(Research)* |
| `RD05` | `M8`, `R4`/`R6` | Disaggregated storage, adaptive indexing & SIMD/GPU/CXL exploration | `PLANNED` *(Research)* |

---

### Phase 3-FMC — Financial Mission-Critical Qualification (`FMC01–FMC10` — PRD v1.5 §10B, `PLANNED`)

> **Guardrail:** Optional `P3-FMC` profile is **NOT implemented, NOT certified, and NOT approved by any financial institution**. VartaDB remains a general-purpose database. Security design (`FMC07`) starts early in parallel with design reviews, while all final acceptance gates strictly follow the dependency order below (`S01–S12` -> `M14`/`M15`/`TD02`/`EP05` -> `FMC01–03` -> `M16`/`FMC04–06` -> `FMC07–08` -> `FMC09–10`). Proposed financial syntax MUST undergo separate language specification review while preserving the single shared `varta-ir` semantic binder across VartaQL and SQL. `P4`/`P5` research never bypasses correctness gates.

| ID & Subtasks | Deps | Owning Subsystem(s) | Overlap / Reuse (No Duplication) | ADR Need | Test Cases & Acceptance Metric | Primary Risk | Impl / Test / Evidence |
|---|---|---|---|---|---|---|---|
| **`FMC01` Financial Correctness Contract**<br>- `FMC01.1`: Deterministic fixed-point decimal/int money types, currency-aware rounding/overflow policy<br>- `FMC01.2`: Strict serializability & linearizable visibility hook<br>- `FMC01.3`: Explicit isolation/durability introspection API (`SDK`/`/v1/health`) | `P2.5`, `M15`, `TD02` | `varta-types`, `varta-txn`, `varta-ir`, `varta-core`, `varta-protocol` | Reuses `varta-types::Decimal` (`M9`), `varta-txn` (`M15`), `varta-ir` (`S04`), `varta-core` introspection (`S06`) | `ADR-0013` (`M15`) + Money Semantics ADR | Negative `f64` accounting rejection, overflow/rounding reference parity, concurrent debit & write-skew/predicate conflict histories, real-time ordering checks | Float coercion or snapshot write skew causing silent balance drift | **Impl:** `PLANNED`<br>**Tests:** `NOT_RUN`<br>**Evid:** `NONE` |
| **`FMC02` Durable Request / Outcome Registry**<br>- `FMC02.1`: Scoped `(tenant, op, idempotency_key)` canonical payload digest<br>- `FMC02.2`: Txn-atomic committed outcome storage + configurable retention horizon<br>- `FMC02.3`: Authenticated payment status inquiry & expired-key rejection | `M11` idempotency, `FMC01` | `varta-storage`, `varta-core`, `varta-txn`, `varta-server` | Extends `M11` `IdempotencyMarker` (`varta-core`/`storage`), `S07` one-use outcome semantics, `/v1` routes | Idempotency & Retention ADR | Same-key replay exact result, payload-digest mismatch rejected, crash/timeout before & after commit, concurrent duplicate storm, expired key never reprocessed as new payment | Duplicate settlement or premature key expiry during retry storm | **Impl:** `PLANNED`<br>**Tests:** `NOT_RUN`<br>**Evid:** `NONE` |
| **`FMC03` Native Financial Primitives**<br>- `FMC03.1`: Append-only immutable ledger + balanced multi-leg postings per currency<br>- `FMC03.2`: Account balance/overdraft constraints & atomic transfer operator<br>- `FMC03.3`: Compensating reversal entries + transactional outbox/CDC dedup | `FMC01`, `FMC02`, `TD02`, `EP05`, `M14` | `varta-ir`, `varta-query`, `varta-core`, `varta-vql`, `varta-sql` | Extends `TD02` invariants, `EP05` outbox, `M11` CDC, `S03`/`S04` shared IR (needs separate syntax spec review before DDL/query surface) | Ledger Semantics ADR + Language Spec Review | Per-currency `sum(debit) == sum(credit)`, unauthorized ledger mutation/update denied, zero negative overdraft when banned, rollback, reversal, CDC dedup, VartaQL/SQL parity | Unbalanced multi-currency posting or history mutation bypassing audit | **Impl:** `PLANNED`<br>**Tests:** `NOT_RUN`<br>**Evid:** `NONE` |
| **`FMC04` Shared-Nothing Consensus Replication**<br>- `FMC04.1`: Vetted Rust Raft adapter wrapping replicated WAL + majority `3/5` ack<br>- `FMC04.2`: Replicated catalog/membership consensus & single writable leader fencing<br>- `FMC04.3`: Encrypted Raft snapshot transfer + joint membership reconfiguration | `M16`, `FMC01`, `FMC02` | `varta-storage`, `varta-txn`, `varta-core`, `varta-catalog` | Extends `M16` consensus base, `DiskJournal` WAL framing (`M3`/`S09`), `AeadCipher` (`M5`) | [ADR-0012](adr/0012-fmc-shared-nothing-consensus-topology.md), Replicated WAL/Storage ADR | `TLA+`/model check, partition, stale leader fenced, power loss, torn WAL write, disk full, snapshot install, joint config change crash (`0` lost acked commits) | Split-brain or stale leader serving uncommitted/divergent writes | **Impl:** `PLANNED`<br>**Tests:** `NOT_RUN`<br>**Evid:** `NONE` |
| **`FMC05` Multi-Site HA (`2/2/1` Shared-Nothing)**<br>- `FMC05.1`: Topology-aware placement (Site A 2, B 2, C 1; zero shared SAN)<br>- `FMC05.2`: Linearizable `ReadIndex` routing + redundant stateless routers/control plane<br>- `FMC05.3`: Automated failover (`<= 30s` RTO) & failback catch-up throttling | `FMC04` | `varta-server`, `varta-client`, `varta-core`, `varta-storage` | Reuses `FMC04` Raft groups, `varta-client` retry/timeout (`S10`), `varta-server` TLS/health (`M5`) | [ADR-0012](adr/0012-fmc-shared-nothing-consensus-topology.md) | Loss of Site A, Site B, or Site C independently; asymmetric partition; minority writes fail-closed (`RPO=0`, `RTO<=30s`); `N-1` capacity & metro vs remote RTT matrix | Stale follower read leaks or `N-1` saturation causing cascaded timeout | **Impl:** `PLANNED`<br>**Tests:** `NOT_RUN`<br>**Evid:** `NONE` |
| **`FMC06` Cross-Shard Distributed Atomic Commit**<br>- `FMC06.1`: Replicated coordinator decision log (`prepare`/`commit`/`abort`)<br>- `FMC06.2`: Strict serializability + deadlock/conflict resolution + in-doubt recovery<br>- `FMC06.3`: Atomic cross-shard CDC visibility (Raft is NOT 2PC) | `FMC01–FMC05`, `M16` | `varta-txn`, `varta-core`, `varta-storage`, `varta-query` | Extends `M15` + `FMC04` Raft groups + `varta-txn` coordinator | Distributed Atomic Commit ADR | Crash at every prepare & decision boundary, coordinator failover mid-commit, retry & shard split during txn, zero partial transfers or fractured reads | Blocked in-doubt txns holding locks or partial commit across shards | **Impl:** `PLANNED`<br>**Tests:** `NOT_RUN`<br>**Evid:** `NONE` |
| **`FMC07` Financial Secure Operations & Supply Chain**<br>- `FMC07.1`: External KMS/HSM key-provider envelope integration & dual control<br>- `FMC07.2`: Externally anchored tamper-evident audit + mandatory SQL/VartaQL/VartaScript policy parity<br>- `FMC07.3`: Signed releases, SBOM, `cargo-deny`/`audit` supply-chain gates | PRD §9 (`SEC-01..12`), `TD04`, `TD06`, `TD07`, `FMC04` *(design early)* | `varta-security`, `varta-server`, `varta-core`, CI | Extends `KeyHierarchy` & `ChainedAuditLog` (`M12`/`S05`), `TD04`/`06`/`07`, CI/SBOM (`S01`/`S12`) | HSM/KMS & Security Operations ADR | Online key rotation/revocation, cross-env restore with keys, compromised-admin drills, audit truncation detected, zero dialect bypass, independent pentest | Single admin unilaterally tampering keys/audit or dialect policy bypass | **Impl:** `PLANNED`<br>**Tests:** `NOT_RUN`<br>**Evid:** `NONE` |
| **`FMC08` Resilience & Cyber Recovery Vault**<br>- `FMC08.1`: Isolated encrypted immutable recovery vault (separate credentials/failure domain)<br>- `FMC08.2`: Verified PITR & deterministic logical recovery + integrity scrubbing<br>- `FMC08.3`: Guarded rolling upgrade & ledger reconciliation tool | `FMC03–FMC07`, `M14`, `RD01` *(where qualified)* | `varta-storage`, `varta-core`, `varta-cli` | Extends `M6`/`M11` backup/PITR (`varta-core`), `ADR-0012` vault boundary | Cyber Vault & Recovery ADR | Restore to clean isolated cluster drill, silent corruption scrubbing, incompatible upgrade rollback, failback reconciliation (`backup != replication`) | Ransomware/insider corrupting both live replicas & backup keys | **Impl:** `PLANNED`<br>**Tests:** `NOT_RUN`<br>**Evid:** `NONE` |
| **`FMC09` Financial Benchmark Suite & Readiness**<br>- `FMC09.1`: Topology-aware synthetic interparticipant load generator (no real BI data)<br>- `FMC09.2`: 72h sustained (`5k TPS`), peak (`15k`), stress (`30k`), hot-account & duplicate storms<br>- `FMC09.3`: Fault injection + independent ledger reconciliation | `FMC01–FMC08`, `TD05` | `varta-core` (benches), `tests/` | Extends `p2_scale_bench` (`S08`) & `TD05` workload classes; [FMC_BENCHMARK_PLAN.md](benchmarks/FMC_BENCHMARK_PLAN.md) | Benchmark Methodology ADR + [FMC_BENCHMARK_PLAN.md](benchmarks/FMC_BENCHMARK_PLAN.md) | 72h continuous soak (`0` corruption/split-brain/unbalanced postings), `p99 <= 20ms` metro PoC budget, `N-1` capacity, `> RAM` dataset, independent reconciliation PASS | Overfit memory-only microbenchmarks masking `N-1` or tail-latency collapse | **Impl:** `PLANNED`<br>**Tests:** `NOT_RUN`<br>**Evid:** `NONE` |
| **`FMC10` Independent Validation & Staged Pilot Gate**<br>- `FMC10.1`: Staged pilot harness (reporting -> CDC shadow -> parallel sim -> controlled pilot)<br>- `FMC10.2`: Independent security/correctness audit, 24/7 SLO runbooks & rollback rehearsal<br>- `FMC10.3`: Formal institutional & owner `GO/NO-GO` sign-off gate | `FMC01–FMC09` | Governance, `docs/`, `varta-core`/`server` | Extends `S12` release review & `VartaDB_Testing_Validation_Protocol.md` `L3`/`L4` | Pilot & Operational Readiness Review | Independent audit `0` critical/high open defects, full reconciliation across pilot stages, rollback rehearsal verified, institutional + owner sign-off | Premature production/BI claim when any required gate is `NOT_RUN` or `BLOCKED` | **Impl:** `PLANNED`<br>**Tests:** `NOT_RUN`<br>**Evid:** `NONE` |
