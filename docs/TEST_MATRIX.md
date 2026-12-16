# VartaDB Requirement-to-Implementation & Test Matrix (`S02`)

**Baseline:** `phase-2.5-validation` (`ba6a6e049088589e248a97ad06847c524142d65c`) | **Date:** 2026-12-10 | **Host:** `aarch64-apple-darwin`, Rust `1.100.1`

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
| Benchmarks & Soak | 1M-doc benchmark, >=4× cache RAM, 500 ops/s durable write, 60-min soak | `VERIFIED` | `p2_scale_bench` (`docs/benchmarks/s08_raw_results.log`, `1h0m51s`): 1M segment `15.4x` cache (`30,179 docs/s`), 4x+ lookup `908 ops/s` p99=`3.65ms`, 16-writer GroupCommit `2,045 ops/s` p99=`10.86ms`, 60m soak `60/60` windows (`6` WAL checkpoint rotations, `peak_rss=89,040 KiB`, `0` errors), exact recovery (`checkpoint_seq=458631`, `latest_seq=476865`, `replayed_wal_entries=18234`) | Unbatched single-writer APFS sync remains ~246 ops/s (`p1_bench`); GroupCommit meets P1 target |
| Multi-DB & Drop DDL (`GAP-08`/`09`) | `DROP TABLE` / drop collection DDL (`GAP-08`), Multi-Database Registry & `X-Varta-Database` scoping (`GAP-09`, `ADR-0011`) | `IMPLEMENTED` | Local workspace `--all-features` tests pass (`2bfbfa5`, `ba6a6e0`) | Unpushed locally; awaits remote CI matrix (`S01`) |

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

---

## 4. PRD v1.4 & Phase 3–5 Requirements-to-Tests Traceability Matrix (`PLANNED / NOT_RUN`)

> All capabilities below are governed by [VartaDB_PRD_V3.md](plan/VartaDB_PRD_V3.md) (v1.4 §10/§10A) and [VartaDB_Development_Plan.md](plan/VartaDB_Development_Plan.md) (v2.2 §5/§5A). All are currently **`PLANNED`** and **`NOT_RUN`** until Phase 2.5 (`S01–S12`) completes and owner approval is granted.

| Req ID | Track | Prerequisites | Planned Automated Test Suites (Positive / Negative / Security / Recovery / Perf) | Status |
|---|---|---|---|---|
| `M14` | `P3C` | `S01–S12`, Owner GO | `as_of` temporal correctness, CoW branch isolation & quota limits, merge conflicts, retention vs lawful erasure policy tests | `PLANNED / NOT_RUN` |
| `M15` | `P3C` | `S01–S12`, Owner GO | Serializability ADR + Loom/Jepsen-style anomaly histories (write skew rejected), predicate conflict retry tests | `PLANNED / NOT_RUN` |
| `M16` | `P3C` | `M14`, `S09` | Consensus leader loss, network partition, stale leader fencing, log divergence fault injection, failover p99 bench | `PLANNED / NOT_RUN` |
| `M17` | `P3C` | `S03`, `S10`, Owner GO | PostgreSQL wire TLS/SCRAM auth, extended query protocol, prepared statements, cancellation, real driver/ORM suite | `PLANNED / NOT_RUN` |
| `EP01` | `P3A` | `S03`, `S04`, Owner GO | View vs base query equivalence, nested view cycle rejection, dependency invalidation, row/field policy, materialized refresh recovery | `PLANNED / NOT_RUN` |
| `EP02` | `P3A` | `S03`, `S04`, Owner GO | SQL/VartaQL differential window/CTE/temp-table tests, recursion cap enforcement, NULL/missing parity, encrypted temp spill | `PLANNED / NOT_RUN` |
| `EP03` | `P3A` | `EP01`, `EP02`, Spec ADR | `VartaScript` parser fuzz, shared IR enforcement, CPU/mem/recursion bounds, rollback, privilege checks, zero OS/eval escape | `EP03-A` `QUALIFIED` (`EP03_A_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`, PR #2 `bfd6297`, code `444207c`, `vscript_parser` 901s fuzz `49800459910`, CI `49800467132`, native `aarch64-apple-darwin` + `varf correctness` PASS); `EP03-B` `PLANNED / NOT_RUN` |
| `EP04` | `P3A` | `EP03`, `M15` *(serializable)* | Trigger firing order, rollback atomicity, WAL recovery without double side effects, cascade depth/deadlock bounds, no escalation | `PLANNED / NOT_RUN` |
| `EP05` | `P3A` | `EP04`, `S09` | Outbox rollback zero-event, committed recovery, crash between delivery & ack, lease fencing, DLQ & tz schedule tests | `PLANNED / NOT_RUN` |
| `EP06` | `P3A` | `EP01–EP05` | `CREATE`/`ALTER`/`DROP`/`CALL` auth matrix, mid-flight grant revocation, dependency safety, backup/restore round-trip | `PLANNED / NOT_RUN` |
| `TD01` | `P3B` | `S07`, `EP01`/`EP06` | `VartaGuard` stale preview rejection, concurrent race, masked/hidden row non-disclosure, SQL/proc bypass denied | `PLANNED / NOT_RUN` |
| `TD02` | `P3B` | `M15`, `M9` | `VartaRules` concurrent write-skew counterexamples prevented, constraint races, pre-activation validation, rule migration | `PLANNED / NOT_RUN` |
| `TD03` | `P3B` | `M14`, `TD01`, `EP05` | `VartaUndo` conflict vs later writes, external outbox warning, retention/erasure block, idempotent compensation & recovery | `QUALIFIED` (`TD03_QUALIFIED_FOR_PHASE_3_DEVELOPMENT`, PR #1 `63fa101`, `td03_vartaundo` 13/13, `td03_ssi_gc_regressions` 8/8, 3,602.79s soak `9dc991b` PASS, Studio E2E PASS) |
| `TD04` | `P3B` | `S05`, `varta-catalog` | `Data Passport` join/view propagation, completeness vs unknown origin, redaction, retention across cache/backup/branches | `PLANNED / NOT_RUN` |
| `TD05` | `P3B` | `S06`, `varta-core` | `Query SLA` multi-class load/noisy-neighbor isolation, backpressure, starvation freedom, deadline cancellation, class p99 bench | `PLANNED / NOT_RUN` |
| `TD06` | `P3B` | `S05`, `TD04` | `Purpose Access` spoofing rejection, mid-session revocation, aggregate/error timing leakage tests, redacted policy simulation | `PLANNED / NOT_RUN` |
| `TD07` | `P3B` | `S05`, `S09` | `Behavioral Firewall` precision/recall tests, cross-dialect evasion (SQL/VartaQL/VartaScript), protected audit, overhead bench | `PLANNED / NOT_RUN` |
| `M18` | `P4A` | `S05`, `S06`, `S07` | Delegated agent identity revocation, read-only default, per-agent quota caps, delegation chain audit, zero model-driven grants | `PLANNED / NOT_RUN` |
| `AI01` | `P4A` | `M14`, `TD01`, `TD02`, `EP05` | `VartaSim` branch isolation, deterministic parity, merge conflict preview, TTL cleanup, blocked outbox/external side effects | `PLANNED / NOT_RUN` |
| `AI02` | `P4A` | `M18`, `M14`, `TD01`, `TD04`, `TD06` | `VartaAgent` indirect prompt/data injection tests, zero ambient credentials/network, stale approval, cross-tenant leakage, budget caps | `PLANNED / NOT_RUN` |
| `AI03` | `P4A` | `TD04`, `varta-ir` | `Explainable Results` lineage reconstruction, exact vs approx flag, null/missing/agg/join & hidden-record redaction tests | `PLANNED / NOT_RUN` |
| `AI04` | `P4A` | `S08`, `AI01` | `Autonomous Advisor` reproducible shadow A/B replay delta, regression gate, rollback verification, zero autonomous destructive DDL | `PLANNED / NOT_RUN` |
| `AI05` | `P4A` | `TD01`, `TD06`, `M14` | `Policy/Schema Simulation` dependency/regression/privacy leak checks, stale version rejection, crash-safe migration & rollback | `PLANNED / NOT_RUN` |
| `M19` | `P4B` | `S04`, `S05`, `S08` | Vector metric/dimension bounds, exact vs ANN recall@k bench, FTS relevance & RBAC/row-policy filtering tests | `PLANNED / NOT_RUN` |
| `M20` | `P4B` | `S04`, `S05` | Graph traversal cycle termination, visited/depth/expansion caps, deterministic outputs, per-hop authorization checks | `PLANNED / NOT_RUN` |
| `M21` | `P4B` | `EP01`, `S09` | Incremental MV vs full recompute equivalence, freshness bounds, metered capability WASM sandbox with zero ambient I/O | `PLANNED / NOT_RUN` |
| `UP01` | `P4B` | `S04`, `M9` | Geo/time-series boundary/timezone/precision tests, retention purge & index crash recovery | `PLANNED / NOT_RUN` |
| `UP02` | `P4B` | `EP01`, `M21`, `S09` | Streaming window watermarks, late/out-of-order events, bounded window memory, OLTP vs HTAP isolation bench | `PLANNED / NOT_RUN` |
| `UP03` | `P4B` | `S06`, `M16` | Federation pushdown equivalence, timeout/partial failure tests, SSRF/credential isolation, data residency checks | `PLANNED / NOT_RUN` |
| `UP04` | `P4B` | `M14`, `M8` | Edge sync deterministic conflict policy (no silent financial LWW), interrupted sync resume, encrypted export, durability parity | `PLANNED / NOT_RUN` |
| `R1–R6`, `RD01–RD05` | `P5` | `P4A`/`P4B`, ADR, Owner GO | Hypothesis-specific prior-art validation, fault injection, formal bounds, portable CPU fallback & security review before promotion | `PLANNED / NOT_RUN` |

---

## 5. PRD v1.5 `FMC01–FMC10` (`P3-FMC`) Traceability & Reuse/Gap Matrix (`PLANNED / NOT_RUN`)

> Governed by [VartaDB_PRD_V4.md §10B](plan/VartaDB_PRD_V4.md), [ADR-0012](adr/0012-fmc-shared-nothing-consensus-topology.md), and [FMC_BENCHMARK_PLAN.md](benchmarks/FMC_BENCHMARK_PLAN.md). All `FMC` suites are **`PLANNED`** and **`NOT_RUN`** (zero financial-grade or BI certification claims). Proposed financial syntax MUST stay on the single shared `varta-ir` and undergo separate specification review before exposure.

| Req ID | Reused Tasks | Gating Dependencies | Missing Capabilities | Planned Automated Verification Suites | Status |
|---|---|---|---|---|---|
| `FMC01` | `M9` `Decimal`, `S04` `varta-ir`, `S06` introspection | `P2.5`, `M15`, `TD02` | Fixed-point money rules, strict serializability hook, float accounting block, isolation/durability API | Precision/overflow parity, `f64` accounting negative test, concurrent debit/write-skew/predicate conflict histories, real-time ordering | `PLANNED / NOT_RUN` |
| `FMC02` | `M11` idempotency, `S07` outcome semantics | `M11`, `FMC01` | Tenant/op/payload canonical digest, atomic outcome retention window, status inquiry endpoint | Same-key replay parity, payload mismatch rejection, pre/post-commit crash, concurrent duplicate storm, expired-key rejection | `PLANNED / NOT_RUN` |
| `FMC03` | `S03`/`S04` shared IR, `EP05` outbox, `M11` CDC, `TD02` | `FMC01–02`, `TD02`, `EP05`, `M14` | Append-only ledger primitive, per-currency `debit == credit`, overdraft/reversal primitives, spec review | Per-currency balance conservation, unauthorized ledger update denial, rollback/reversal/CDC dedup, VartaQL/SQL parity | `PLANNED / NOT_RUN` |
| `FMC04` | `M3`/`S09` `DiskJournal`, `M5` AEAD, `M16` consensus | `M16`, `FMC01–02` | Vetted Rust Raft adapter, `3/5` replicated WAL ack, leader fencing, replicated catalog, snapshots | `TLA+` model check, network partition, stale leader fenced, power loss/torn WAL/disk full, snapshot & joint config crash (`0` ack loss) | `PLANNED / NOT_RUN` |
| `FMC05` | `M5` TLS server, `S10` client retry/timeouts | `FMC04` | `2/2/1` site placement, `ReadIndex` routing, redundant routers/control plane, RTO `<= 30s` failover | Site A/B/C independent loss, asymmetric partition, minority write fail-closed, `N-1` capacity, metro vs remote RTT matrix | `PLANNED / NOT_RUN` |
| `FMC06` | `varta-txn` coordinator, `FMC04` Raft | `FMC01–05`, `M16` | Replicated 2PC coordinator log, cross-shard strict serializability, in-doubt recovery, atomic CDC | Crash at prepare & decision boundaries, coordinator failover, shard split during txn, zero partial transfers or fractured reads | `PLANNED / NOT_RUN` |
| `FMC07` | `M12`/`S05` security, `TD04`/`06`/`07`, `S01`/`S12` | PRD §9, `TD04`/`06`/`07`, `FMC04` *(design early)* | HSM/KMS integration, dual-control approvals, externally anchored audit, supply-chain signing | Key rotation/revocation, cross-env restore, compromised admin drill, audit truncation detection, zero SQL/VartaQL/VartaScript bypass | `PLANNED / NOT_RUN` |
| `FMC08` | `M6`/`M11` PITR & encrypted backup | `FMC03–07`, `M14`, `RD01` *(where qualified)* | Isolated credential/failure-domain immutable vault, integrity scrubber, guarded rolling upgrade | Restore to isolated clean cluster, silent corruption scrubbing, incompatible rollback, failback ledger reconciliation | `PLANNED / NOT_RUN` |
| `FMC09` | `S08` scale harness, `TD05` SLA | `FMC01–08`, `TD05` | Synthetic payment loadgen, `2/2/1` fault injector, independent ledger reconciler | 72h continuous soak (`5k` PoC budget), `15k` peak/`30k` stress, hot accounts, duplicate storms, `N-1`, `> RAM`, independent reconciliation | `PLANNED / NOT_RUN` |
| `FMC10` | `S12` release gate, `L3`/`L4` protocol | `FMC01–09` | Staged pilot harness, 24/7 operational SLO runbooks, independent external audit | Staged pilot parity, rollback rehearsal, independent security/correctness sign-off, institutional & owner `GO/NO-GO` gate | `PLANNED / NOT_RUN` |

---

## 6. PRD v1.6 Phase 2.6 (`VQL01–VQL15` & `LS01–LS18`) Conformance Traceability (`VQL01–14 VERIFIED`, `VQL15 PLANNED`)

> Governed by [VartaDB_PRD_V5.md §7B](plan/VartaDB_PRD_V5.md), [VartaQL_Conformance_Test_Suite.md](spec/vartaql-v0.4/VartaQL_Conformance_Test_Suite.md), and [ADR-0013](adr/0013-vartaql-v0.4-ls01-ls18-resolutions.md).

| Req ID | Target Spec Section | Preserved Legacy IDs | New Phase 2.6 Test IDs | Status |
|---|---|---|---|---|
| `LS01–LS03` | Framing, Booleans, Canonical Stages, Contextual Keywords | `L01, L07, L09, L13` | `VL26-001..006, VL26-028` | `VERIFIED (VQL03 & VQL13 — VL26-001..006 & VL26-028 HTTP/CLI negotiation & safe migration formatter PASS)` |
| `LS04–LS05` | Bytes Encoding, `Decimal`/Temporal, Exact `i64`/`f64`, Strict `Optional`≠`Nullable` | `L06, L22` | `VL26-007..011` | `VERIFIED (VQL04 — L06, L22, VL26-007..011 PASS)` |
| `LS06` | 3VL Short-Circuit Error Preservation, Opaque `FORBIDDEN` (No Masking to Missing) | `L02–04, L11` | `VL26-012, VL26-021..022` | `VERIFIED (VQL05: VL26-012 PASS; VQL11: L11, VL26-021..022 PASS)` |
| `LS07–LS08` | Typed Pipeline Relations, Row Identity, Tie-Break, Cursors | `L01, L05, L10, L12` | `VL26-014..015` | `VERIFIED (VQL06 — L01, L05, L10, L12, VL26-014..015 PASS)` |
| `LS09–LS10` | Join Aliases, Self/Left Join, Aggregates, Computed Projections & Casts | — | `VL26-012..013, VL26-016..018` | `VERIFIED (VQL05: LS10 VL26-012..013 PASS; VQL07: LS09 VL26-016..018 PASS)` |
| `LS11, LS15` | Bounded Snapshot / Ordered / `.get()` Writes, `ensure` Assertions | `L08–09, L23` | `VL26-003..004, VL26-023..025` | `VERIFIED (VQL03: L08–09, L23, VL26-003..004 PASS; VQL10: VL26-023..025 PASS)` |
| `LS12–LS14` | Versioned Contracts, Admin Protected Policy, Atomic Guarded Preview/Consume | `L18, L19, L20a–d, L21` | `VL26-020..022, VL26-026` | `VERIFIED (VQL09: L18, L21, VL26-020 PASS; VQL11: VL26-021..022 PASS; VQL10: L19, L20a–d, VL26-026 PASS)` |
| `LS16–LS18` | Shared SQL IR, Optimizer Equivalence, `ErrorCode`s, Negotiation & Tooling | `L14, L15, L16, L17, L24` | `VL26-019, VL26-027..030` | `VERIFIED (VQL08: VL26-019 & LS17 PASS; VQL12: L14–16, VL26-027 PASS; VQL13: LS18 VL26-028 PASS; VQL14: VL26-029..030 PASS)` |
