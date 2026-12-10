# VartaDB Implementation Plan

Governed by [VartaDB_PRD_V4.md](plan/VartaDB_PRD_V4.md) (**v1.5**, canonical incl. §10B `FMC01–FMC10`; [VartaDB_PRD_V3.md](plan/VartaDB_PRD_V3.md) v1.4 and [VartaDB_PRD.md](plan/VartaDB_PRD.md) v1.3 preserved for history), [VartaQL_Language_Specification.md](plan/VartaQL_Language_Specification.md) (v0.2-draft), [VartaDB_Development_Plan.md](plan/VartaDB_Development_Plan.md) (**v2.3**), and [VartaDB_Testing_Validation_Protocol.md](../VartaDB_Testing_Validation_Protocol.md) (`L1–L4`, [validation_manifest.json](validation_manifest.json)).

> **Current Stage:** **Phase 2.5 — Stabilization and PRD Alignment (`S01–S11` VERIFIED, `S12` BLOCKED)**.  
> Historical repository milestones (`M0–M13`) are preserved below for traceability, reconciled against Plan v2.3 requirements. **Do not start Phase 3 (`P3A`/`P3B`/`P3C`/`P3-FMC`, `M14–M17`, `EP01–EP06`, `TD01–TD07`, `FMC01–FMC10`)** until all mandatory `S01–S12` gates pass (including `S12` independent review) and the owner explicitly approves advancement.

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
| `S12` | P1 | `S01–S11` | Reproducible `v0.1.0-alpha` artifacts, checksums, SBOM, release notes, clean OS validation, independent human review | `BLOCKED` *(`scripts/package_alpha.py` artifacts & draft notes generated; `S01` & `S08` verified; blocked awaiting independent human review & owner sign-off)* |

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
| `M15` | `P3C` | `S01–S12` + Owner GO | Serializability ADR & implementation (write-skew elimination, reference histories, anomaly detection, retry policy) | `PLANNED` |
| `M16` | `P3C` | `M14`, `S09` | Vetted consensus replication, fencing, failover, partition tolerance (`no cross-shard ACID` unless separately validated) | `PLANNED` |
| `M17` | `P3C` | `S03`, `S10` + Owner GO | PostgreSQL wire profile & selected driver/ORM interoperability | `PLANNED` |
| `EP01` | `P3A` | `S03`, `S04` + Owner GO | Persistent logical views (security invoker default) & transactional materialized views with acyclic dependency tracking | `PLANNED` |
| `EP02` | `P3A` | `S03`, `S04` + Owner GO | SQL window functions, bounded recursive CTEs, temporary tables & complex joins via `varta-ir` | `PLANNED` |
| `EP03` | `P3A` | `EP01`, `EP02`, VartaScript Spec ADR | `VartaScript` typed procedural DSL over shared IR (bounded loops/recursion/CPU/mem, zero OS/eval access) | `PLANNED` |
| `EP04` | `P3A` | `EP03`, `M15` *(where serializable)* | Transactional `BEFORE`/`AFTER` row triggers (`OLD`/`NEW`, rollback atomicity, deterministic WAL replay) | `PLANNED` |
| `EP05` | `P3A` | `EP04`, `S09` | Async `AFTER COMMIT` durable transactional outbox & persistent lease scheduler (at-least-once, DLQ, fencing) | `PLANNED` |
| `EP06` | `P3A` | `EP01–EP05` incrementally | Programmable-object DDL lifecycle (`CREATE`/`ALTER`/`DROP`/`CALL`), grants, versioning, audit & backup/restore | `PLANNED` |
| `TD01` | `P3B` | `S07`, `EP01`/`EP06` | `VartaGuard` — redacted impact graph preview, explicit incompleteness bounds & replay/TOCTOU defenses | `PLANNED` |
| `TD02` | `P3B` | `M15` (mandatory), `M9` | `VartaRules` — versioned declarative cross-record invariants enforced atomically at commit | `PLANNED` |
| `TD03` | `P3B` | `M14` (mandatory), `TD01`, `EP05` | `VartaUndo` — selective compensating transactions with conflict & external-effect checks; respects erasure/retention | `PLANNED` |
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
