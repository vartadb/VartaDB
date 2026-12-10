# VartaDB — Antigravity Master Development Plan

**Version:** 2.3 | **Date:** 2026-12-10 (Asia/Jakarta)  
**Status:** Reconciled roadmap — Phase 2.5 (`S01–S11` VERIFIED, `S12` BLOCKED on independent review/sign-off); `P3A/P3B/P3C/P3-FMC/P4/P5` reconciled with PRD v1.5 Section 10A & 10B (`PLANNED`, gated).  
**Audience:** Antigravity, Codex, engineering agents and maintainers.  
**Companion specifications:** [VartaDB_PRD_V4.md](VartaDB_PRD_V4.md) (**v1.5**, canonical; [VartaDB_PRD_V3.md](VartaDB_PRD_V3.md) v1.4 and [VartaDB_PRD.md](VartaDB_PRD.md) v1.3 preserved for history), [VartaQL_Language_Specification.md](VartaQL_Language_Specification.md) (v0.2-draft), and [VartaDB_Testing_Validation_Protocol.md](../../VartaDB_Testing_Validation_Protocol.md).

## 0. START HERE — existing repository, not greenfield

Baseline: https://github.com/vartadb/VartaDB at `39cd6264e955128cb667a9671904440ec603b98d`. Inspect current HEAD again before work. Do not reset, delete or regenerate working code. Milestones M0–M13 are reported complete in repo STATUS but not independently accepted against this plan. Source tree and CI configuration were inspected; Rust toolchain unavailable in review environment, so no independent test rerun. 55 passing tests are reported only. Three CI runs failed; latest annotations identify invalid action ref and macOS runner capacity. No release/tag observed.

### Crosswalk: repository milestone IDs versus original plan requirements

| Repository milestone | Existing functionality reported | Outstanding acceptance |
|---|---|---|
| M0–M7 | Foundation, memory/disk, MVCC, VQL, auth, CLI | SQL S1, shared IR, dialect conformance, CI, durability and portability |
| M8 | Segments, cache, compaction, group commit | Integrated bounded RSS, crash safety, end-to-end group commit |
| M9 | Decimal/timestamp, indexes, constraints, migrations | Map to plan M11/M13; validate SQL semantics |
| M10 | Join/aggregation/union, planner, spill, CLI | Map to plan M11; VartaQL semantics and SQL S2 gaps |
| M11 | Idempotency, PITR, CDC | Map to plan M13; recovery, resume, authorization tests |
| M12 | Key hierarchy, tenant/quota, mTLS/OIDC, masking, audit | Map to plan M12; prove end-to-end enforcement |
| M13 | Metrics, Python/TS/Rust SDK and scale microbenchmarks | Map to plan M13; native runners, soak, real workload |
| Not found/verified | Query contracts and guarded mutation | Plan M9/M10 remain mandatory |

Keep repository historical IDs intact; use S01–S12 for corrective work, and map to original product milestones. Never overwrite history to make the plan appear complete.

## 1. Mission

Build an original portable Rust database engine combining enterprise transactional integrity, SQL interoperability, NoSQL simplicity, async-first execution, secure-by-default operation and selectable memory/disk/hybrid storage. Make VartaQL an expressive declarative query language, not an execution environment for arbitrary Python. Establish measurable differentiation before marketing claims.

**Product positioning:** Enterprise power. NoSQL simplicity. AI-ready architecture.

This plan operationalizes the PRD and language specification; it does not silently replace their normative semantics. Where an experimental extension differs from the PRD, retain current behavior until a dedicated ADR and owner-approved specification amendment. Dates and targets are planning assumptions, not measured results.

## 2. Antigravity operating contract

1. Read this file, both companion specs, repository instructions and recent changes before modifying code.
2. Discover existing code, branches, tests, toolchain, storage format, security settings and uncommitted modifications. Never assume a greenfield repository or overwrite unrelated work.
3. Create/update AGENTS.md, docs/IMPLEMENTATION_PLAN.md, docs/STATUS.md, docs/adr/, docs/THREAT_MODEL.md, docs/FEATURE_MATRIX.md and docs/TEST_MATRIX.md. Keep canonical specifications intact.
4. Mark each task TODO, IN_PROGRESS, BLOCKED, or VERIFIED. VERIFIED requires actual command output and acceptance evidence; pre-existing functionality must be verified, not reimplemented indiscriminately.
5. Work on the first unmet dependency. Implement a small vertical slice; run tests, review diff, fix and record results. Continue until the authorized milestone passes or there is a concrete blocker. Do not jump to the next phase when a gate fails.
6. Use isolated temporary test databases. Never use production data, real secrets, destructive commands, external publishing, deployments or remote pushes without explicit authorization.
7. No fabricated tests, benchmark numbers, fake persistence, stub success paths, silent SQL clause omission, skipped security gates or durability downgrades. Future functionality returns explicit UNSUPPORTED_FEATURE.
8. Escalate license selection, backward-incompatible formats, changes to security/durability guarantees and material scope changes. Routine reversible choices use ADRs and the conservative default.
9. Avoid unnecessary tool dependencies and agent-specific APIs in the engine. Antigravity is a development agent, not a runtime dependency.
10. Report every task: task ID, changed files, commands and results, test coverage, tradeoffs, known gaps, next task. Stop at a safe checkpoint if execution budget runs out.

## 3. Competitive strategy and validation

| Engine | Established strength | VartaDB design hypothesis | Required proof |
|---|---|---|---|
| Oracle | Enterprise transactions, complex SQL and operational tooling | Simpler developer experience with unified flexible and relational data | Complex query correctness; recovery; usability trial; operational readiness |
| PostgreSQL | Mature SQL, extensibility, ACID, ecosystem | Native composable VartaQL plus explicitly scoped SQL over one engine | Cross-language conformance; mixed transactions; later real driver certification |
| Redis | Memory-first, low-latency operations and data structures | Selectable memory/durable/hybrid profiles with shared query semantics | Matched KV workloads; memory use; independent durability comparisons |
| MongoDB | Flexible document model and application tooling | Flexible documents with typed contracts and relational constraints | CRUD and nested queries; schema evolution; joins; guarded writes |

Do not imply these competitors lack overlapping features. VartaDB is not a drop-in replacement for any engine. Compare actual versions, editions, hardware, configuration, consistency guarantees, and supported workloads. Publish limitations and regressions. Do not claim first-ever, faster, cheaper, more secure, or Oracle-class maturity before relevant evidence.

### Differentiation priorities

- P1: single engine, memory + durable disk, embedded/server, dual query interfaces, secure async operation.
- P2: durable bounded hybrid caching; typed query contracts; guarded mutation preview/approval; joins and constraints; native CDC; tenant policy.
- P3: historical data, isolated branches, replication and tested interoperability.
- P4: policy-governed AI agents, vector/graph and incremental HTAP.
- Research track: native semantic operators, speculative branch execution, autonomous tuning and disaggregated storage. Experimental only; their adoption requires workload evidence and ADRs.

## 4. Architecture and non-negotiable invariants

```mermaid
flowchart TD
    A[Embedded SDK or TLS Server] --> B[Identity, session, admission]
    B --> C[VartaQL frontend]
    B --> D[SQL frontend]
    C --> E[Typed IR, binder, policy]
    D --> E
    E --> F[Planner and executor]
    F --> G[MVCC and commit coordinator]
    G --> H[Storage abstraction]
    H --> I[Memory]
    H --> J[WAL and durable storage]
    J --> K[Bounded hybrid cache P2]
```

- One logical model, one authorization pipeline, one transaction manager and one executor; SQL and VartaQL are not separate databases.
- Prefer safe Rust; forbid first-party unsafe by default. Any exception requires review, documented safety invariant, tests, and measured necessity.
- Pin stable Rust and lock dependencies. Choose vetted crates with license and vulnerability review. No custom cryptography or consensus.
- Tokio async network/session orchestration; bounded blocking workers for filesystem I/O and fsync, bounded CPU workers for heavy query execution. No synchronous lock across await. Deadlines, cancellation and backpressure must propagate.
- Engine is portable; isolate filesystem locking, sync and replacement in platform adapters. Native execution tests on Linux x86_64/aarch64, macOS aarch64 and Windows x86_64 are required before calling those targets supported.
- Durable data directory has one process owner; stable format and explicit byte order, versioning, bounds checks and authenticated encryption. Refuse incompatible formats or keys. No silent repair of interior corruption.
- Memory profile is volatile; disk profile is synchronous durable by default; hybrid P2 uses disk as authority. Durability never weakens to satisfy performance targets.
- Snapshot isolation P1: read-own-writes, write-write conflict detection, atomic publication and complete WAL transaction frames. Write skew possible; serializability is a distinct P3 feature.
- Commit order: validate authorization/constraints and conflict → assign sequence → append complete WAL frame → sync → publish all effects → acknowledge. Uncertain storage outcome disables writes pending verified recovery. Lost response can be UNKNOWN_COMMIT; do not retry blindly.
- Query permissions apply to fields referenced in filters/sorts, not just projected fields. Deny by default; policy and ownership rechecked before durable mutation. All future interfaces share policy enforcement.
- Integrity and security > correct query semantics > compatibility > performance > feature count.

### Workspace layout

Use PRD crate names; avoid artificial crates for future features until needed.

```text
Cargo.toml / Cargo.lock / rust-toolchain.toml
AGENTS.md / README.md
VartaDB_PRD.md / VartaQL_Language_Specification.md
VartaDB_Development_Plan.md
crates/
  varta-types/ varta-catalog/ varta-storage/ varta-txn/
  varta-vartaql/ varta-sql/ varta-ir/ varta-query/
  varta-security/ varta-core/ varta-protocol/
  varta-server/ varta-client/ varta-cli/
tests/ benches/ fuzz/
docs/adr/ docs/spec/ docs/benchmarks/
docs/STATUS.md docs/IMPLEMENTATION_PLAN.md
docs/THREAT_MODEL.md docs/TEST_MATRIX.md docs/FEATURE_MATRIX.md
.github/workflows/
```

Dependency direction: types → storage/catalog/IR → transaction/query/security → core → transport/client/CLI. Detect cycles through cargo metadata. Keep transports separate from storage DTOs.

## 5. Ordered roadmap

| Phase | Milestones | Release gate |
|---|---|---|
| P0 foundations | M0.1–M0.4 | Architecture, semantics, CI and test harness reviewed |
| P1 developer preview | M1–M7 | Functional secure single-node product; memory/disk, SQL and VartaQL |
| P2 production candidate | M8–M13 | Bounded hybrid, contracts, guarded writes, relational constraints, isolation, CDC/PITR |
| P2.5 stabilization (current) | S01–S12 | All mandatory P1/P2 requirements independently verified; owner review before P3 (`S01–S11` VERIFIED; `S12` BLOCKED awaiting independent review & owner GO) |
| P3A enterprise programmability | EP01–EP06 | Views, SQL analytics, VartaScript DSL, triggers, durable outbox/scheduler, programmable catalog (`PLANNED`; gated on P2.5 exit + M14/M15 prerequisites) |
| P3B trusted database | TD01–TD07 | VartaGuard, VartaRules, VartaUndo, Data Passport, Query SLA, purpose access, behavioral firewall (`PLANNED`; M14 before undo, M15 before cross-record rules) |
| P3C distributed & core enterprise | M14–M17 | Temporal/branches (`M14`), serializability (`M15`), replication/sharding (`M16`), PostgreSQL wire (`M17`) (`PLANNED`) |
| P3-FMC financial mission-critical | FMC01–FMC10 | Optional FMC qualification track: strict money/serializability (`FMC01`), durable outcomes (`FMC02`), ledger (`FMC03`), `2/2/1` Raft (`FMC04–05`), cross-shard 2PC (`FMC06`), HSM/audit (`FMC07`), cyber vault (`FMC08`), 72h benchmark (`FMC09`), staged pilot (`FMC10`) (`PLANNED`; not BI-certified) |
| P4A intelligent database | M18, AI01–AI05 | Delegated agent identity (`M18`), VartaSim (`AI01`), VartaAgent (`AI02`), explainable results (`AI03`), advisor (`AI04`), policy simulation (`AI05`) (`PLANNED`) |
| P4B unified workloads | M19–M21, UP01–UP04 | Graph/vector/full-text/HTAP/WASM (`M19–M21`), geo/time-series (`UP01`), continuous queries/HTAP (`UP02`), federation (`UP03`), edge sync (`UP04`) (`PLANNED`) |
| P5 research only | R1–R6, RD01–RD05 | Separate research hypotheses (`RD01–RD05` + `R1–R6`); no promotion without evidence, ADR, security review, portable fallback, and owner approval (`PLANNED`) |

### P0 — foundations (M0)

| ID | Action | Acceptance evidence |
|---|---|---|
| M0.1 | Inspect repo, map existing work, pin toolchain, workspace, CI; create instructions/status | clean baseline or documented failures; build/test logs; dependency graph |
| M0.2 | ADRs for values, storage/durability, threat model, encryption/nonces, shared typed IR, platform capabilities | explicit invariants, alternatives, replay and compatibility rules; review before durable storage |
| M0.3 | Create golden VartaQL and SQL fixtures, transaction reference model, deterministic seed/failpoint APIs | L01–L17, SQL-01–07, SEC-01–12 mapped to tests; model fixtures run |
| M0.4 | Define protocol versions, error envelope, budgets, benchmark harness, feature matrix | no undocumented defaults; compile CI; benchmark reproducibility checklist |

P0 deliverable is design and test infrastructure, not a performance claim. Model-check the commit lifecycle, visibility and approval epoch before building advanced concurrency. Use proptest, Loom where applicable, and a deterministic filesystem/clock abstraction for crash and concurrency injection.

### P1 — minimum viable secure database

| ID | Dependencies | Action | Gate |
|---|---|---|---|
| M1.1 | M0 | Implement Value, IDs, canonical serialization, bounds, catalog/schema | duplicate, missing/null, UTF-8, integer/float overflow and schema tests |
| M1.2 | M1.1 | Memory storage, primary-key lookup, scans, schema validation | reference-map properties; bounded allocation; no fake disk |
| M2.1 | M1 | MVCC snapshots, staged writes, rollback, conflict detection | repeatable reads, read-own-writes, no dirty reads, conflict and rollback |
| M2.2 | M2.1 | Serialized commit coordinator, version GC, atomic index publication | concurrent history/reference model; snapshot expiry; write-skew limitation documented |
| M3.1 | M2 + reviewed ADR | WAL framing, authenticated encryption, key handling, recovery and exclusive directory lock | every sync/publication failpoint, wrong key, truncation, interior corruption, disk full |
| M3.2 | M3.1 | Consistent checkpoints/manifest, backup and restore primitives | crash at each replacement step; no loss of acknowledged durable commits; restore into new directory |
| M4a.1 | M2 | VartaQL lexer/parser/binder, typed params and IR, read stages | grammar golden tests; L01–L07, L10–L13, L17 |
| M4a.2 | M4a.1 | Mutation stages, resource-limited executor, secondary scalar index and EXPLAIN | L08–L09, L11, L15–L16; scan/index equivalence; authorization hooks |
| M4b | M4a | SQL S1 adapter using shared IR, SQL DDL/CRUD/transaction controls | SQL-01–04, SQL-06; unsupported syntax explicit; mixed-language recovery |
| M5.1 | M3,M4 | Shared security/session/token/permission layer, TLS server, throttling, bounded request decoding | SEC-01–09, SEC-11–12; ownership, revocation, redaction and abuse tests |
| M5.2 | M5.1 | Embedded API, Rust SDK, CLI, explicit language selection, stable error codes | authenticated end-to-end tutorial both modes/languages; unknown commit handling |
| M6 | M5 | Backup/restore CLI, observability, fuzz, chaos, benchmark and native portability checks | SEC-10, SQL-05/07, all regression suites; real results and OS matrix |
| M7 | M6 | Developer preview packaging and release review | reproducible release artifacts, security/correctness review, limitations disclosed |

M4a can be developed on the memory reference implementation while M3 is under test, but M7 requires both profiles. No public server release until full P1 security controls pass. Preserve SEC-05 at-rest encryption on by default; no plaintext WAL/checkpoint/backup release loophole.

#### P1 language contract

```vql
create collection users
users.insert({"_id": "u1", "name": "Ayu", "age": 28})
users.where(age >= $min_age).sort(age desc).take(20).select(_id, name)
users.where(_id == $id).update({"age": 29})
```

```sql
SELECT _id, name FROM users WHERE age >= $1 ORDER BY age DESC LIMIT 20;
```

Use normative P1 grammar from the companion language spec. Each request contains one statement. Pipeline order is observable. Projection removes fields. VartaQL distinguishes missing vs null; SQL maps missing to NULL. Both use three-valued predicates; WHERE keeps TRUE only. Preserve different null sort policies. No implicit coercion, arbitrary evaluation, stacked queries, unsupported clauses or unsafe unbounded mutations. Both languages support typed parameters and affected-row caps. SQL S1 is not full SQL or PostgreSQL wire compatibility.

### P2 — production candidate and differentiated MVP+

| ID | Dependencies | Action | Acceptance criteria |
|---|---|---|---|
| M8 | M7 | Versioned segmented durable store, disk indexes, bounded block cache, streaming compaction, hybrid placement | dataset >= 4x cache, bounded RSS, crash-safe compaction and explicit format migration |
| M9 | M7 | Versioned typed query contracts (input/output, effect, timeout, memory, scanned/returned limits) | L18, L21; server policy intersection; no privilege escalation or false successful partial result |
| M10 | M9,M8 | Guarded mutation intent registration, preview, approval, stale checks, durable one-use execution | L19–20; reauthorization, collection mutation epoch, transaction-atomic token consumption and recovery |
| M11 | M8,M9 | Shared join/aggregate operators; relational constraints; composite/unique indexes; decimal/timestamp | snapshot-safe joins, overflow and null rules, constraint tests, bounded intermediate results/spill |
| M12 | M8,M10 | Tenant isolation, row/field policy, mTLS/service identity, OIDC, key rotation, encrypted temp spill | cross-tenant negative suite through both languages, masking of predicates/results, key change/recovery |
| M13 | M8,M11,M12 | Committed CDC, durable idempotency, online backup/PITR, online index, metrics, Python/JS SDK | no uncommitted events, resume/expired offset, at-least-once semantics, verified restore, load and review gate |

Guarded writes: Preview never mutates. Redacted diff and an opaque expiring server token bind identity, tenant, branch, intent version, parameter digest, schema/policy epochs and target dependencies. Approver authorization is independent. Conservative P2 single-node implementation rejects any collection mutation epoch change before re-evaluating under commit lock. Consume token atomically with commit; recovery and repeated request return documented outcome. Raw SQL cannot bypass this policy. Record-local assertions only unless cross-record predicates receive serializable protection.

P2 gate: all P1 regressions, bounded disk operation, verified isolation, recovery and review. Production candidate does not mean independently certified or ready for every critical workload.

### P2.5 — stabilization and PRD alignment (CURRENT EXECUTION QUEUE)

All tasks are initially OPEN / TO VERIFY, never pre-marked done. Priority P0 blocks feature promotion; P1 is still mandatory for the P2.5 exit unless owner explicitly amends the PRD. Execute in small independently testable changes. S01/S02 first; independent audits may run alongside development.

| ID | Priority | Depends on | Action and acceptance evidence |
|---|---|---|---|
| S01 | P0 | None | Fix Rust CI: verify actual released toolchain and action ref independently; use verified action commit/ref with explicit toolchain input or rustup install from pinned rust-toolchain.toml. Keep MSRV/lockfile aligned. Native Ubuntu, Windows and macOS build/test matrix, fmt, clippy, deny/audit green. Runner outage remains pending, not passing. |
| S02 | P0 | None | Inventory every requirement against source, tests and actual results. Capture current branch/HEAD/status, retain historical milestone IDs, classify implemented/tested/failed/not run/unsupported. Reconcile repo PRD without destroying original history. Produce requirement→test matrix and threat model. |
| S04 | P0 | S01,S02 | Design/version shared typed IR and binder; replace fixed-slot normalization where necessary with ordered stage semantics. Preserve existing APIs through adapters; verify golden AST/IR, predicate/null/missing rules, scan/index equivalence, mutation authorization. |
| S03 | P0 | S04 | Implement SQL S1 over shared IR including DDL, CRUD, typed parameters, transaction statements; SQL-01–07; SQL injection, unauthorized DDL, mixed-language transaction/reopen tests. Add required S2 joins/aggregation, subqueries/CTEs within PRD scope incrementally; explicit unsupported response otherwise; no duplicate executor. |
| S05 | P0 | S01,S02 | Audit every access path, crypto/key lifecycle, TLS/mTLS identity binding, OIDC signature/issuer/audience/expiry/algorithm policy, tenant separation, row/field masking including predicates, CDC, backup, spill and logging. Dependency audit/deny, fuzz parser/decoder/storage, negative tests; remediate critical/high issues or block release. Test server end-to-end, not just helper units. |
| S06 | P1 | S04,S05 | Typed reusable query contracts: immutable versions, parameter and result validation, effect inference, policy intersection, limits on scanned/returned rows/memory/time, schema invalidation, audit. L18/L21 and SQL equivalent controls. Never return false success on partial execution. |
| S07 | P1 | S06,S03 | Guarded mutations with redacted dry-run, approvals, expiry, actor/tenant/policy/catalog/intent binding, target epoch check under serialized commit, one-use atomic token consumption, durable idempotency/outcome lookup. L19/L20; stale and replay tests, raw SQL bypass denied. |
| S08 | P1 | S01,S04 | End-to-end benchmark 1M and proposed 10M records, dataset >=4x configured cache and at least one larger-than-RAM workload under explicit memory limit; report RSS, disk size, concurrency, p50/p95/p99, errors, fsync policy, seed/hardware; 60 min soak. Meet PRD budgets on declared reference hardware. |
| S09 | P0 | S01,S02 | Fault-inject WAL writes/sync, compaction, checkpoint publication, disk full, power/process interruption, corruption, key rotation, backup/PITR, CDC and idempotency. No lost acknowledged durable commit, no partial visibility, explicit unknown commit outcome. Validate integrated group commit and concurrency model; document SI/write skew. |
| S10 | P1 | S03,S05 | Verify Rust/Python/TS client/server interoperability, language negotiation, parameter binding, cancellation, error mapping, backup/import and migration guidance. No PG wire compatibility claim until P3. |
| S11 | P1 | S02 and all preceding tasks | Reconcile README, AGENTS.md, STATUS, IMPLEMENTATION_PLAN, KNOWN_LIMITATIONS, docs/spec and feature matrix. Each claim linked to real test/benchmark evidence. Report unsupported features and scope. |
| S12 | P1 | S01–S11 | Prepare reproducible v0.1.0-alpha artifacts, checksums, SBOM, release notes, migration/rollback instructions; validate on clean OS installs; independent human review. Do not publish/tag/push without explicit owner authorization. Alpha is not production-ready. |

Execution order: S01 + S02 → S04 → S03 → S05/S09 → S06 → S07 → S08/S10 → S11 → S12. S05/S09 may start earlier after dependencies; revisit after changed paths. Do not start P3 simply because P0 tasks are green.

Baseline reported benchmarks: memory PK 144,856 ops/s p99 1.144 ms; disk warm PK 77,340 ops/s p99 2.213 ms; range p99 1.137 ms; synchronous durable write 246 ops/s p99 125 ms (target 500 ops/s / 50 ms). Group commit microbench 1,030 ops/s p99 23.06 ms, not proof of integrated performance. 1M-doc and 60-minute soak not run. Full cross-platform matrix not verified. Preserve original targets unless owner approves change.

### P2.5 exit gate
- [ ] All S01–S12 mandatory criteria passed with artifacts; no skipped tests presented as passes.
- [ ] All normative P1/P2 tests and SQL S1/S2 scoped requirements satisfied; shared IR and cross-language policy verified.
- [ ] Native OS tests; no unresolved critical/high security defects or durability violations; regression and recovery tests.
- [ ] Bounded memory, durable write targets and soak passed; benchmark methodology reproducible.
- [ ] Documentation and release artifacts reviewed; owner approves P3 separately.

### P3 — enterprise expansion

| ID | Action | Acceptance criteria |
|---|---|---|
| M14 | Temporal system-time snapshots and provenance; copy-on-write branches | correct as-of results, retention, branch isolation, bounded quota, explicit merge conflict handling; deletion/retention privacy rules |
| M15 | Serializability ADR and implementation | reference histories, anomaly detection including write skew, documented retry policy |
| M16 | Replication via vetted consensus implementation, fencing, failover, partitioning | deterministic fault tests: lost leader, restart, partitions, stale leader, log divergence; no acknowledged loss under declared failure model |
| M17 | PostgreSQL wire profile and actual driver interoperability | TLS/auth, extended queries, types, prepared statements, transaction states, cancellation tested with selected drivers/ORMs |

Keep sharding separate from cross-shard ACID; explicitly reject unsupported transactions. Multi-region consistency and residency require additional review. Use snapshot/branch contexts only with policy revalidation, including historical access. Do not represent snapshot isolation as serializability.

### P4 — AI-ready and unified advanced workloads

| ID | Action | Acceptance criteria |
|---|---|---|
| M18 | First-class delegated agent identity, scoped read-only default, query contracts and guarded write workflows | revocation, per-agent budgets, actor/delegation audit, adversarial prompt/data tests; no grants derived from model output |
| M19 | Vector search and full-text retrieval with shared logical IDs and policy enforcement | dimensions/metric checks, exact vs approximate quality, recall@k, no unauthorized candidates or metadata leakage |
| M20 | Graph traversal bounded by visited set, depth and expansion budget | cycle termination, policy at each step, deterministic test results, no hidden graph data leakage |
| M21 | Incremental materialized views / HTAP experiment and secure WASM extension evaluation | compare fresh batch results; explicit freshness, isolation and resource budgets; metered sandbox without ambient access |

AI integration is not synonymous with vector search. Agent governance is the ability to control who can query, what operations are allowed, resource budget, approval and audit. Treat retrieved records/model-generated queries as untrusted; do not automatically execute arbitrary model-generated code or grant privileges.

### Research track (parallel design only; implementation after relevant prerequisites)

| ID | Hypothesis | Promotion gate |
|---|---|---|
| R1 | Agent-first semantic operators / natural language to typed plans | human-verifiable contracts, exact vs probabilistic distinction, provenance, cost and error measures |
| R2 | Speculative transactions / branches for what-if analysis | isolated effects, zero accidental external side effects, checked merge, quotas |
| R3 | Incremental view maintenance and streaming analytics | equivalence to recomputation, update latency, workload isolation |
| R4 | Disaggregated storage/compute, object storage, remote cache | explicit durable commit protocol, recovery/partition tests, measurable economics |
| R5 | Adaptive indexes and placement recommendations | reproducible benefit, rollback, explainability; no unauthorized automatic index deletion |
| R6 | Confidential computing, SIMD/GPU, CXL exploration | hardware availability, threat model, portable fallback, CPU-equivalent correctness |

Research is a hypothesis backlog, not an independent literature review or promise of novelty. Before implementing, validate prior art and current peer-reviewed research, record papers, reproducible prototype results and applicability. Never adopt complexity purely because it is fashionable.

---

## 5A. PRD v1.4 Section 10A Extended Roadmap & Dependency Graph

> **Status & Guardrail:** Every capability in `P3A`, `P3B`, `P3C`, `P4A`, `P4B`, and `P5` is **`PLANNED`** and **NOT IMPLEMENTED** in the engine. PRD v1.4 extends future scope and does **not** alter Phase 2.5 (`S01–S12`) completion criteria. Phase labels (`P3A`/`P3B`/`P3C`) never override hard technical dependencies: e.g., `M14` local history precedes `TD03` (`VartaUndo`), `M15` serializability (or proven equivalent predicate locking) precedes cross-record `TD02` (`VartaRules`), `M14` copy-on-write branch isolation precedes `AI01`/`AI02`, and `TD01`/`TD04`/`TD06` + `M18` delegated identity precede autonomous `AI02` writes.

### Dependency-Ordered Milestone Graph

```mermaid
flowchart TD
    P25["Phase 2.5 Exit Gate: S01-S12 PASS + Independent Review + Owner Approval"]

    subgraph P3C["P3C: Core Enterprise Foundations (M14-M17)"]
        M14["M14: Temporal History & Copy-on-Write Branches"]
        M15["M15: Serializable Isolation & Anomaly Detection"]
        M16["M16: Consensus Replication, Fencing & Failover"]
        M17["M17: PostgreSQL Wire Profile & Driver Interop"]
    end

    subgraph P3A["P3A: Enterprise Programmability (EP01-EP06)"]
        EP01["EP01: Persistent & Materialized Views"]
        EP02["EP02: SQL Window Functions, Recursive CTEs & Temp Tables"]
        EP03["EP03: VartaScript Typed Procedural DSL (Separate Spec First)"]
        EP04["EP04: Transactional BEFORE/AFTER Row Triggers"]
        EP05["EP05: Durable Outbox Async Handlers & Scheduler"]
        EP06["EP06: Programmable Catalog Lifecycle & Grants"]
    end

    subgraph P3B["P3B: Trusted Database (TD01-TD07)"]
        TD01["TD01: VartaGuard Extended Impact Graph & Approvals"]
        TD02["TD02: VartaRules Declarative Cross-Record Invariants"]
        TD03["TD03: VartaUndo Compensating Transactions"]
        TD04["TD04: Data Passport Metadata & Lineage"]
        TD05["TD05: Query SLA Contracts & Fair Scheduling"]
        TD06["TD06: Purpose-Based Access Control"]
        TD07["TD07: Behavioral Database Firewall"]
    end

    subgraph P4A["P4A: Intelligent Database (M18, AI01-AI05)"]
        M18["M18: Delegated AI Agent Identity & Scoped Contracts"]
        AI01["AI01: VartaSim Isolated What-If Branch Execution"]
        AI02["AI02: VartaAgent Sandboxed Workspace & Reviewed Merge"]
        AI03["AI03: Explainable Query Results & Bounded Provenance"]
        AI04["AI04: Autonomous Index/Rewrite Advisor (Shadow Eval)"]
        AI05["AI05: Policy & Schema Migration Simulation"]
    end

    subgraph P4B["P4B: Unified Platform & Workloads (M19-M21, UP01-UP04)"]
        M19["M19: Vector & Full-Text Search"]
        M20["M20: Bounded Graph Traversal"]
        M21["M21: Incremental Materialized Views / HTAP & WASM Sandbox"]
        UP01["UP01: Geo & Time-Series Operators/Indexes"]
        UP02["UP02: Continuous Queries, Streaming Windows & HTAP"]
        UP03["UP03: Typed Federation"]
        UP04["UP04: Offline Edge Sync & Adaptive Placement"]
    end

    subgraph P5["P5: Research Only (Explicit Promotion Required)"]
        RD["R1-R6 & RD01-RD05"]
    end

    P25 --> M14
    P25 --> M15
    P25 --> M17
    P25 --> EP01
    P25 --> EP02
    P25 --> TD04
    P25 --> TD05
    P25 --> TD07

    M14 --> M16
    EP01 --> EP03
    EP01 --> EP06
    EP02 --> EP03
    EP03 --> EP04
    EP04 --> EP05
    EP06 --> TD01
    M15 --> EP04
    M15 --> TD02
    M14 --> TD03
    TD04 --> TD06
    TD01 --> AI05
    M14 --> AI01
    TD01 --> AI01
    TD02 --> AI01
    M14 --> AI02
    M18 --> AI02
    TD01 --> AI02
    TD04 --> AI02
    TD06 --> AI02
    TD04 --> AI03
    EP01 --> M21
    M21 --> UP02
    M16 --> UP03
    M14 --> UP04
    P4A -.->|Evidence + ADR + Owner Gate| RD
    P4B -.->|Evidence + ADR + Owner Gate| RD
```

### Track P3A — Enterprise Programmability (`EP01–EP06`)

| ID | Capability | Track | Prerequisites | Acceptance Tests | Threats | Initial Priority | Expected Evidence | Status |
|---|---|---|---|---|---|---|---|---|
| `EP01` | Persistent logical views & transactional materialized views (catalog deps, security invoker default) | P3A | `P2.5 (S01–S12)`, `S03`, `S04` | View/base equivalence, nested view cycles rejected, dep invalidation on ALTER/DROP, row/field policy, refresh crash recovery | Stale cached view leakage, cycle DoS, SECURITY DEFINER escalation | P1 | `varta-ir` / `varta-catalog` / `varta-core` integration tests + ADR | `PLANNED` |
| `EP02` | SQL window functions, bounded recursive CTEs, temp tables, reusable expressions & complex joins (plus matching VartaQL) | P3A | `P2.5 (S01–S12)`, `S03`, `S04` | Differential tests vs reference SQL, recursion bound/termination, NULL/missing semantics, overflow, temp spill isolation | Unbounded recursion OOM/CPU DoS, temp spill plaintext exposure | P1 | Cross-dialect conformance suite + spill encryption tests | `PLANNED` |
| `EP03` | `VartaScript` typed procedural DSL (Python-style flow, functions/procedures, packages, declared effects — not arbitrary Python/PL-SQL) | P3A | `P2.5`, `EP01`, `EP02`, approved VartaScript Spec ADR | Shared IR for all data access, deterministic semantics, CPU/mem/recursion bounds, cancellation, rollback, privilege & dep invalidation | Arbitrary OS/network execution, eval injection, resource exhaustion, ambient privileges | P2 | Dedicated normative spec + parser fuzz + sandbox enforcement tests | `PLANNED` |
| `EP04` | Transactional `BEFORE`/`AFTER` row triggers (`OLD`/`NEW` bounded context, synchronous atomic tx) | P3A | `EP03` (or scoped IR subset), `M15` for cross-record invariants | Trigger execution order, rollback atomicity, WAL replay without re-executing external side effects, cascade depth/deadlock bounds | Infinite trigger loops, hidden privilege escalation, replay double-execution | P2 | Trigger cascade/conflict & crash-recovery replay tests | `PLANNED` |
| `EP05` | Async `AFTER COMMIT` handlers via durable transactional outbox & persistent lease scheduler | P3A | `EP04`, `S09` recovery invariants | Zero event on rollback, committed recovery, at-least-once duplicate tolerance, lease fencing, DLQ, missed-run/tz tests | Phantom events after rollback, lease split-brain, unbounded queue/DLQ growth | P2 | Outbox failpoint/crash suite + scheduler lease tests | `PLANNED` |
| `EP06` | Programmable-object lifecycle (`CREATE`/`ALTER`/`DROP`/`CALL`, grants, dependency graph, versioning, audit, backup/restore) | P3A | `EP01–EP05` incrementally | Auth on create/alter/execute, mid-execution revocation, migration/rollback, backup/restore round-trip, cross-language contracts | Unauthorized DDL/CALL, stale grant execution, dependency corruption on DROP | P1 | DDL negative security matrix + backup/restore integration tests | `PLANNED` |

### Track P3B — Trusted Database (`TD01–TD07`)

| ID | Capability | Track | Prerequisites | Acceptance Tests | Threats | Initial Priority | Expected Evidence | Status |
|---|---|---|---|---|---|---|---|---|
| `TD01` | `VartaGuard` — extend `S07` guarded mutations with redacted impact graph (FKs, views, triggers, policies), bounded preview & explicit incompleteness | P3B | `S07`, `EP01`/`EP06` (for derived objects) | Stale preview rejection, concurrent modification race, hidden row non-disclosure, trigger cascade preview, approval replay & SQL/proc bypass denied | Side-channel disclosure of masked/hidden rows in impact preview, TOCTOU bypass | P1 | Redacted impact graph security tests + `L19`/`L20` extension suite | `PLANNED` |
| `TD02` | `VartaRules` — versioned declarative cross-record business invariants validated on existing data and enforced atomically at commit | P3B | `M15` (serializable isolation or proven predicate locking), `M9` constraints | Concurrent write-skew counterexamples blocked, constraint race tests, rollback, existing-data precheck, rule version migration | Write-skew invariant bypass under Snapshot Isolation, denial-of-service by unindexed global rules | P1 | Concurrent Jepsen/Loom/proptest anomaly suite proving zero invariant violation | `PLANNED` |
| `TD03` | `VartaUndo` — selective compensating transactions from retained before/after history + conflict preview vs later writes/external outbox | P3B | `M14` durable provenance/history, `TD01`, `EP05` | Conflict detection vs later writes, irreversible external effect warnings, authorization/retention/erasure compliance, idempotent compensation + crash recovery | Rewriting committed audit trail, resurrecting lawfully erased PII (`GDPR`/retention violation), partial compensation | P2 | `M14` provenance integration + conflict/crash recovery tests | `PLANNED` |
| `TD04` | `Data Passport` — typed origin, owner, classification, purpose, retention & lineage metadata across transforms/joins/backups | P3B | `P2.5` (`S05`), `varta-catalog` metadata ext | Propagation through joins/views/derived objects, completeness vs unknown origin, redaction, retention across cache/index/backup/branches | Metadata stripping on join/derive, unintended payload capture in lineage logs, covert inference | P2 | Lineage propagation matrix + backup/branch retention audit tests | `PLANNED` |
| `TD05` | `Query SLA Contract` — extend `S06` contracts with workload classes, admission control, fair scheduling, deadlines & resource reservation | P3B | `S06`, `varta-core` execution budgets | Multi-tenant noisy-neighbor isolation, backpressure, starvation prevention, deadline cancellation, p99 per class (no unconditional SLA guarantees) | Starvation DoS, high-priority quota spoofing, unbounded admission queue memory | P2 | Multi-class load/starvation benchmark with raw p50/p95/p99 per class | `PLANNED` |
| `TD06` | `Purpose-Based Access` — require declared purpose & independently authorized context intersected with RBAC/ABAC/row-field/retention policy | P3B | `S05`, `TD04` | Purpose spoofing rejected, revoked policy mid-session, aggregate/error/timing leakage review, redacted policy simulation, fail-closed checks | Client-asserted unverified purpose strings, predicate/error timing channel | P2 | Negative security matrix + redacted simulation tests | `PLANNED` |
| `TD07` | `Behavioral Database Firewall` — explainable anomaly detection on query patterns, effects & resource bursts (observe-only default -> explicit block mode) | P3B | `P2.5` (`S05`), `S09` audit log | Precision/recall eval, SQL/VartaQL/VartaScript bypass tests, audit protection, latency overhead measurement, emergency recovery bypass | Firewall evasion across query dialects, admin lockout DoS, false-positive outages | P2 | Dual-language evasion suite + throughput overhead benchmark (< budget) | `PLANNED` |

### Track P3C — Distributed & Core Enterprise (`M14–M17`)

> `M14` (Temporal history & copy-on-write branches), `M15` (Serializability ADR & implementation), `M16` (Vetted consensus replication, fencing & failover), and `M17` (PostgreSQL wire profile & driver interoperability) retain their definitions in §5 above and PRD §10/§10A. Status: **`PLANNED`**.

### Track P4A — Intelligent Database (`M18`, `AI01–AI05`)

> Prerequisite boundary: **`M18`** (delegated AI agent identity) retains its §5 definition. **`AI01`–`AI05`** must never autonomously write without `M14` branch isolation, `TD` guards/lineage/purpose, and `M18` delegation.

| ID | Capability | Track | Prerequisites | Acceptance Tests | Threats | Initial Priority | Expected Evidence | Status |
|---|---|---|---|---|---|---|---|---|
| `AI01` | `VartaSim` — isolated what-if execution on quota-bound copy-on-write branch comparing data, invariants & plans (outbound effects disabled) | P4A | `M14` branches, `TD01`, `TD02`, `EP05` | Branch isolation, deterministic parity with base semantics, policy enforcement, merge conflict report, TTL cleanup, blocked outbox/network side effects | Simulation mutating primary branch, firing outbox webhooks during what-if, quota exhaustion | P2 | Branch isolation & disabled-side-effect integration suite | `PLANNED` |
| `AI02` | `VartaAgent` — `M18` delegated identity + isolated branch workspace, typed contracts, budgets, read-only default & reviewed merge | P4A | `M18`, `M14`, `TD01`, `TD04`, `TD06` | Adversarial prompt/retrieved-record injection tests, no ambient credentials/network, instant revocation, stale approval rejection, cross-tenant leakage, budget cap | Indirect prompt injection via DB rows, autonomous privilege escalation, model bypassing guarded mutation | P2 | Adversarial agent security suite + bounded merge audit tests | `PLANNED` |
| `AI03` | `Explainable Query Results` — optional bounded provenance identifying source records/operators/rule versions without exposing hidden rows | P4A | `TD04`, `varta-ir` explain hooks | Reconstruct supported results from authorized lineage, exact vs approximate distinction, aggregation/join/null/missing & hidden-row policy tests | Inference/exfiltration of filtered or row-masked records through provenance graph | P2 | Lineage reconstruction & row/field redaction negative tests | `PLANNED` |
| `AI04` | `Autonomous Advisor` — recommend indexes/rewrites/placement via telemetry + shadow replay (approval required for DDL; versioned rollback) | P4A | `P2.5` metrics, `AI01` (or shadow harness) | Reproducible A/B replay delta, regression gate, workload drift & rollback tests; zero autonomous privilege/durability/destructive DDL changes | Unverified index bloat/regression, advisor triggering unauthorized index drop or security downgrade | P3 | Shadow A/B replay benchmark + rollback verification | `PLANNED` |
| `AI05` | `Policy & Schema Simulation` — preview policy/schema migrations against authorized snapshots, deps, compatibility & cost with version-bound approval | P4A | `TD01`, `TD06`, `M14` (optional snapshot) | Invalid dependency detection, policy regression/privacy leak detection, stale version rejection, crash-safe migration & rollback | Migration preview exposing protected records or leaving half-applied schema/policy state | P2 | Policy/schema dry-run regression & crash recovery tests | `PLANNED` |

### Track P4B — Unified Platform & Workloads (`M19–M21`, `UP01–UP04`)

| ID | Capability | Track | Prerequisites | Acceptance Tests | Threats | Initial Priority | Expected Evidence | Status |
|---|---|---|---|---|---|---|---|---|
| `UP01` | Geo and time-series operators/indexes, automated retention & downsampling | P4B | `P2.5` indexes, `varta-ir`, `M9` Timestamp | Reference correctness, antimeridian/precision/timezone boundaries, retention purge & index crash recovery | Precision drift, timezone confusion, retention purge skipping secondary/branch indexes | P3 | Spatial/TS reference test suite + recovery tests | `PLANNED` |
| `UP02` | Continuous queries, streaming windows & incremental materialized views / HTAP (`M21`) | P4B | `EP01`, `M21`, `S09` CDC | Recompute equivalence vs batch, late/out-of-order events, watermarks, bounded state, crash recovery & OLTP CPU/RAM isolation | Unbounded window state OOM, HTAP queries starving OLTP GroupCommitter/workers | P3 | Watermark/out-of-order suite + mixed OLTP/HTAP isolation benchmark | `PLANNED` |
| `UP03` | Federation with typed contracts, explicit remote consistency & scoped credentials | P4B | `S06`, `M16` / network isolation | Pushdown equivalence, timeouts, partial remote failure handling, data residency, credential scoping (zero implied distributed ACID) | SSRF via federation targets, remote credential leakage, hanging sync coordinator locks | P3 | Mock/faulted remote federation failure & SSRF negative suite | `PLANNED` |
| `UP04` | Offline edge sync & adaptive memory/disk placement | P4B | `M14` / versioning, `M8` HybridBlockCache | Explicit deterministic merge/conflict policy (no blind LWW for financial docs), interrupted sync resume, bounded cache, unchanged durability | Silent financial overwrite via LWW, unauthorized unencrypted export, broken sync resume | P3 | Edge conflict/interruption tests + durability parity verification | `PLANNED` |

### Track P5 — Research Only (`R1–R6`, `RD01–RD05`)

> Status: **`PLANNED` (Research Hypotheses Only — Do Not Promote Without Evidence, Prior-Art Validation, ADR, Threat Model, Portable Fallback & Owner Approval)**.

| ID | Research Direction | Linked Track | Promotion & Acceptance Gate | Threats | Priority | Status |
|---|---|---|---|---|---|---|
| `RD01` | Self-healing infrastructure (anomaly detection, replica repair, safe recovery recommendations) | `M16`, `R5` | Fault injection + verified backup parity; fencing & rollback; zero autonomous destructive repair | Automated split-brain repair destroying divergent valid history | P4 (Research) | `PLANNED` |
| `RD02` | Confidential computing, privacy budgets & verifiable query receipts | `TD04`, `R6` | Separate enclave/attestation threat model, DP privacy accounting, key management review, proof verification, portable CPU fallback | Side-channel enclave leakage, exhausted privacy budget bypass | P4 (Research) | `PLANNED` |
| `RD03` | Semantic catalog/cache, data-quality rules & approximate query processing (AQP) | `S06`, `R1`/`R5` | Policy/version-bound cache invalidation, formal AQP error bounds vs exact reference queries | Serving stale or cross-principal cached semantic answers | P4 (Research) | `PLANNED` |
| `RD04` | Schema time travel, historical event replay & data residency automation | `M14`, `TD04`, `R2` | Version-aware schema evolution, lawful erasure limits vs history, deterministic replay, no historical bypass of current access policy | Residency violation or resurrecting deleted data via time-travel replay | P4 (Research) | `PLANNED` |
| `RD05` | Disaggregated storage/object cache, adaptive indexing & SIMD/GPU/CXL hardware acceleration | `M8`, `R4`/`R6` | Explicit durable commit protocol, partition/recovery faults, measurable economics, portable CPU-equivalent fallback | Partial cloud-object durability assumptions causing committed data loss | P4 (Research) | `PLANNED` |

---

## 5B. Proposed (Non-Finalized) VartaQL Extensions & Separate VartaScript Outline

> **NON-NORMATIVE PROPOSAL ONLY:** Nothing in §5B modifies `VartaQL_Language_Specification.md` (v0.2-draft) or current parser behavior. Currently unsupported keywords/stages **must continue returning `ErrorCode::UnsupportedFeature` (`UNSUPPORTED_FEATURE`)**. Promoting any extension requires an ADR, grammar/type-system proof, `varta-ir` binder design, and explicit owner sign-off. `VartaScript` (`EP03`) is a **separate procedural language**, never a replacement for declarative VartaQL.

### Proposed VartaQL P3/P4 Declarative Extensions (Draft Only — Require ADR)

| Proposal Area | Candidate Clause / Operator | Linked Milestone | Design Constraints (Must Preserve) |
|---|---|---|---|
| Views (`EP01`) | `create view <name> as <vql_query>`, `refresh view <name>` | `EP01` | Static type check via `varta-ir`; security invoker by default; acyclic dependency check |
| Window / Analytics (`EP02`) | `.window(partition: [...], order: [...], fn: ...)` | `EP02` | Exact SQL `S2+`/window parity via shared `varta-ir` node; bounded memory/spill |
| Temporal / Branch (`M14`) | `.as_of(<timestamp\|tx_id>)`, `.in_branch(<branch>)` | `M14` | Policy revalidated against historical/branch context; respects lawful retention/erasure |
| Impact / Simulation (`TD01`, `AI01`) | `simulate <vql_mutation>`, `change.impact()` | `TD01`, `AI01` | Read-only dry-run / isolated CoW branch only; never disables authorization or triggers outbox |
| Purpose Declaration (`TD06`) | `with purpose($p)` metadata envelope / clause | `TD06` | Client declaration never self-authorizes; intersected server-side with RBAC/ABAC/policy |

### Proposed Separate Specification Scope: `docs/plan/VartaScript_Language_Specification.md` (Future `EP03` Deliverable)

Before implementing `EP03`, author and owner-approve a standalone `VartaScript` specification defining:
1. **Execution Model & Safety:** Statically typed, Python-inspired readable control flow compiled to a deterministic bytecode/IR over `varta-ir` — **not** embedded CPython, eval, or ambient FFI/OS/network/filesystem I/O.
2. **Effects System:** Functions default to `[read_only]`; procedures must explicitly declare `[writes(collections...)]` or `[outbox(topics...)]`. Pure expressions share exact VartaQL/SQL 3-valued `Null`/`Missing` and numeric overflow rules.
3. **Resource & Transaction Bounds:** Mandatory loop iteration limits, recursion depth caps, memory/CPU metering, cooperative Tokio cancellation, and transaction-atomic execution under caller identity (no nested independent commits).
4. **Interoperability:** Callable through `CALL` (SQL), `.call()` / procedure endpoints, and `varta-core` contracts (`S06`) with shared `Value` encoding and stable error codes.

---

## 5C. PRD v1.5 Section 10B (`P3-FMC`: `FMC01–FMC10`) Dependency Graph, Reuse Matrix & Guardrails

> **NON-CLAIMS & SCOPE GUARDRAIL:** `FMC01–FMC10` define an **optional future Financial Mission-Critical deployment profile (`PLANNED` / NOT implemented)**. They do **not** alter `S01–S12`, do **not** block general-purpose VartaDB releases unless a shared prerequisite is affected, and constitute **zero claim** of institutional approval or Bank Indonesia (BI-FAST / PADG) certification. VartaQL and SQL MUST continue lowering through the single shared `varta-ir` semantic binder; any proposed financial ledger/transfer syntax MUST be reviewed and ratified in `VartaQL_Language_Specification.md` / SQL specs prior to exposure. Security engineering (`FMC07`) begins early across ADRs/threat models, while final qualification gates strictly follow the dependency graph below. `P4`/`P5` research (`R1–R6`, `RD01–RD05`) never bypasses correctness gates.

### FMC Dependency Graph (Integrated with `P2.5`, `P3A`, `P3B`, `P3C`)

```mermaid
flowchart TD
    P25["Phase 2.5 Exit: S01-S12 PASS + Owner GO"]
    SEC9["Existing SEC-01..12 & S05 Audit/OIDC/mTLS/Masking"]
    M11["Existing M11 Idempotency & PITR"]
    M14["M14: Temporal History & CoW Branches"]
    M15["M15: Strict Serializability"]
    M16["M16: Vetted Consensus Base"]
    TD02["TD02: VartaRules Cross-Record Invariants"]
    TD0467["TD04/TD06/TD07: Passport, Purpose, Firewall"]
    TD05["TD05: Query SLA & Admission Control"]
    EP05["EP05: Durable Transactional Outbox"]

    subgraph P3FMC["P3-FMC Financial Mission-Critical Track (PLANNED)"]
        FMC01["FMC01: Money Types & Strict Serializability"]
        FMC02["FMC02: Durable Request/Outcome Registry"]
        FMC03["FMC03: Native Ledger, Postings & Transfer"]
        FMC04["FMC04: 5-Voter Raft & Replicated WAL (ADR-0012)"]
        FMC05["FMC05: Multi-Site HA (2/2/1, RTO<=30s)"]
        FMC06["FMC06: Cross-Shard Atomic Commit (2PC)"]
        FMC07["FMC07: HSM/KMS, Dual Control & Anchored Audit"]
        FMC08["FMC08: Cyber Recovery Vault & Ledger Reconciliation"]
        FMC09["FMC09: 72h Synthetic Payment Bench & Soak"]
        FMC10["FMC10: Independent Qualification & Staged Pilot"]
    end

    P25 --> M14
    P25 --> M15
    P25 --> EP05
    M15 --> TD02
    M15 --> FMC01
    TD02 --> FMC01
    P25 --> FMC01

    M11 --> FMC02
    FMC01 --> FMC02

    FMC01 --> FMC03
    FMC02 --> FMC03
    TD02 --> FMC03
    EP05 --> FMC03
    M14 --> FMC03

    M16 --> FMC04
    FMC01 --> FMC04
    FMC02 --> FMC04
    FMC04 --> FMC05

    FMC01 --> FMC06
    FMC04 --> FMC06
    FMC05 --> FMC06
    M16 --> FMC06

    SEC9 -.->|Early design & ongoing hardening| FMC07
    TD0467 --> FMC07
    FMC04 --> FMC07

    FMC03 --> FMC08
    FMC04 --> FMC08
    FMC05 --> FMC08
    FMC06 --> FMC08
    FMC07 --> FMC08
    M14 --> FMC08

    FMC01 --> FMC09
    FMC06 --> FMC09
    FMC07 --> FMC09
    FMC08 --> FMC09
    TD05 --> FMC09

    FMC09 --> FMC10
```

### Overlap, Reuse & Missing-Capability Gap Matrix

| Requirement | Reused Existing Components (Zero Duplication) | Missing Capabilities / Gating Dependencies | Target Subtasks |
|---|---|---|---|
| `FMC01` Correctness & Money | `varta-types::Decimal` (`M9`), `varta-ir` (`S04`), `varta-txn` MVCC (`M2`/`M15`) | Strict serializability (`M15`), cross-record invariants (`TD02`), fixed-point rounding/currency rules, float accounting ban, isolation introspection | `FMC01.1–01.3` |
| `FMC02` Durable Outcomes | `M11` `IdempotencyMarker`, `S07` one-use outcome token, `/v1` routes | Canonical payload digest binding (`tenant + op + payload`), TTL retention horizon enforcement, expired-key rejection, status inquiry API | `FMC02.1–02.3` |
| `FMC03` Financial Primitives | `S03`/`S04` shared IR, `EP05` outbox, `M11` CDC, `TD02` invariants | Append-only ledger primitive, per-currency `debit == credit` checks, overdraft rules, compensating entries, **separate language spec review** | `FMC03.1–03.3` |
| `FMC04` Shared-Nothing Raft | `DiskJournal` WAL framing (`M3`/`S09`), `AeadCipher` (`M5`), `GroupCommitter` | Vetted Rust Raft adapter (`M16`), `3/5` replicated WAL ack, leader fencing, replicated catalog, `TLA+` / deterministic fault model | `FMC04.1–04.3` |
| `FMC05` Multi-Site `2/2/1` | `varta-server` TLS (`M5`), `varta-client` timeouts (`S10`), `FMC04` Raft | `2/2/1` placement policy, `ReadIndex` linearizable reads, redundant router/control plane, `<= 30s` RTO failover & `N-1` validation | `FMC05.1–05.3` |
| `FMC06` Cross-Shard Atomicity | `varta-txn` coordinator, `FMC04`/`M16` consensus | Replicated coordinator 2PC log (`prepare`/`commit`/`abort`), strict cross-shard serializability, deadlock recovery, atomic CDC visibility | `FMC06.1–06.3` |
| `FMC07` Secure Operations | `KeyHierarchy`, `ChainedAuditLog`, OIDC/mTLS (`M12`/`S05`), `CI` (`S01`/`S12`) | External KMS/HSM provider, dual control approvals, externally anchored audit, `TD04`/`06`/`07` enforcement, signed supply-chain gates | `FMC07.1–07.3` |
| `FMC08` Cyber Recovery Vault | `M6`/`M11` encrypted backup & PITR (`varta-core`/`cli`) | Independent-credential immutable vault (`ADR-0012`), deterministic logical recovery, silent corruption scrubbing, rolling upgrade guards | `FMC08.1–08.3` |
| `FMC09` Financial Benchmark | `p2_scale_bench` (`S08`), `TD05` workload classes | Topology-aware synthetic transfer loadgen ([FMC_BENCHMARK_PLAN.md](../benchmarks/FMC_BENCHMARK_PLAN.md)), 72h soak, `N-1` fault + reconciliation | `FMC09.1–09.3` |
| `FMC10` Independent Pilot | `S12` release & `VartaDB_Testing_Validation_Protocol.md` `L3`/`L4` | Staged reporting/CDC shadow/parallel sim harness, independent security/correctness audit, 24/7 SLO runbooks, institutional + owner sign-off | `FMC10.1–10.3` |

## 6. Security release checklist

| ID | Required engineering evidence |
|---|---|
| SEC-01 | TLS 1.3 default, trusted certificates, reject plaintext remote startup |
| SEC-02 | Argon2id with reviewed costs/salts, no default password, one-time bootstrap, login throttling |
| SEC-03 | Deny-by-default RBAC, owner-bound session/transaction IDs, negative access matrix |
| SEC-04 | CSPRNG tokens, expiry/revocation, no token logs |
| SEC-05 | Vetted AEAD, unique nonces across crashes/restores/key rotation, wrong-key/tamper failure, encrypted sentinel tests |
| SEC-06 | Protected key input and ACL tests; no raw key next to data, distinct backup keys |
| SEC-07 | Shared query/commit policy, parameterization, parser limits, reauthorization on revoked writer |
| SEC-08 | Bounded memory/queues/concurrency/rows and deadline/cancellation/overload tests |
| SEC-09 | Restricted structured audit, redacted logs, outcome and request IDs |
| SEC-10 | Dependency checks, secret scanning, fuzzing, release integrity; signed production artifacts |
| SEC-11 | Exclusive directory ownership, safe paths, symlink defenses and platform permission tests |
| SEC-12 | Authorized encrypted backup/restore/inspection, tested recovery |

Threat model excludes compromised OS/process memory/privileged host in P1; explicitly state this. TLS, encryption and Rust do not alone establish security. Require independent review before production.

## 7. Reliability, performance and usability acceptance

### Benchmark protocol and target budgets

Reference: 8 logical cores, 16 GiB RAM, NVMe, release builds; declare actual machine, OS, compiler, DB versions, encryption/durability configuration, client transport, concurrency and dataset seed. Use 1M approximately 1 KiB records; uniform/skewed; cold/warm; 1/8/32/64 clients. Warmup 60 seconds, 180-second runs x3. Measure p50/p95/p99, throughput, RSS, CPU, I/O, error rate and recovery. Report all trials and raw artifacts.

| Workload | P1 provisional target (not actual result) |
|---|---|
| Memory primary key read / 32 clients | >= 50k ops/s, p99 <= 5 ms |
| Disk warm primary key read / 32 clients | >= 20k ops/s, p99 <= 10 ms |
| Synchronous single-record writes / 8 clients | >= 500 ops/s, p99 <= 50 ms |
| Indexed range / 100 results | p99 <= 30 ms |
| Replay 100k post-checkpoint records | <= 30 s |
| Mixed workload / 60 minutes | no crash, unexpected errors or unbounded growth |

P2 storage target: dataset >= 4x configured cache with bounded memory. P3 1 TB+ is an aspiration until actually validated. If targets fail, investigate and document; never weaken integrity or auth. Use PRD target definitions where unspecified.

### Comparative benchmark matrix

| Workload | Peer comparison | Fairness rules |
|---|---|---|
| Point lookup and cache-like operations | Redis, PostgreSQL, MongoDB | separate volatile / durable profiles; equal value size and client locality |
| Durable transactional CRUD | PostgreSQL, MongoDB, Oracle where available | equivalent acknowledgment, write concern, isolation, encryption and commit size |
| Nested document selection | MongoDB, PostgreSQL JSON | equivalent output semantics and indexing |
| SQL joins and aggregation (P2+) | PostgreSQL, Oracle where available | identical rows, index resources and result correctness |
| AI/vector (P4) | comparable vector-enabled peers | equal corpus/dimension/metric; recall, latency, memory and filters |

Never fabricate an Oracle baseline if a licensed deployment is unavailable. Record unsupported workloads as N/A. Benchmark parse/bind overhead separately from execution. Store run manifest, commands, raw results and report in docs/benchmarks/. A performance regression budget is established only after baseline measured; proposed threshold 10% on repeatable controlled runs, with noise analysis and justified ADR exceptions.

Usability: recruit >=15 developers (SQL and Python backgrounds), counterbalance SQL vs VartaQL tasks. Measure completion time, correctness, error count and perceived ease. Hypothesis: 20% lower median time for CRUD/nested tasks without reduced correctness. Record real results, not ratings invented by agents.

## 8. Test and verification policy

Mandatory suites: unit, integration, conformance L01–L21 as phases land, SQL-01–07, SEC-01–12, property-based, fuzz, concurrency histories, crash/recovery, interoperability, performance and native OS tests. Map tests to task IDs and threat controls. Test malicious parser depth, malformed frames, incorrect keys, stale approvals, cancellation after commit, disk full, network loss and policy revocation.

Baseline commands:
```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test --workspace --no-default-features
cargo build --workspace --release
```
Add cargo audit/deny, fuzz and model-check commands once their dependencies and CI policy are defined. If mutually exclusive features exist, document and test valid combinations separately. Never claim tests not run. Test native platforms; cross-compile is insufficient.

### Definition of Done

- Requested behavior implemented and public API documented; no deceptive placeholders.
- Positive/negative automated tests and regression fixtures pass on declared configurations.
- Actual verification logs and limitations recorded; no unresolved known high/critical security issue for release.
- Format, protocol and language changes versioned; migration and rollback documented.
- Independent review on production release gates; release sign-off by owner.

## 9. Delivery sequence and planning estimates

No fixed completion date or token budget is assumed. Start with S01 and S02, measure agent iterations, test runtime, rework and review cost, then re-estimate remaining S tasks using optimistic/base/pessimistic ranges. Only initialize M0 if genuinely starting a new repository. P1 is a substantial multi-month engineering effort for a small team even with agents; P2–P4 are longer, gated efforts. Correctness must not be traded for schedule. Report token/cost only where actually exposed by tools, otherwise mark unknown.

Maintain docs/STATUS.md:
```markdown
## Current baseline
- Commit/branch:
- Current milestone:
- Next actionable task:
- Verified tasks and evidence:
- Failed tests/blockers:
- Security and durability risks:
- Open decisions:
- Last update:
```

## 10. Copy-ready Antigravity kickoff prompt

```text
Act as lead Rust database engineer for the EXISTING VartaDB repository.
Read VartaDB_PRD.md v1.3, VartaQL_Language_Specification.md v0.2-draft,
VartaDB_Development_Plan.md v2.1 and AGENTS.md completely.
Verify the current branch, commit and working tree. Preserve all existing work.
Do not reset or rebuild the engine from scratch. Report any version mismatch.

Start Phase 2.5 with S01 and S02 ONLY for the first checkpoint:
1. Inspect and fix CI/toolchain setup, verifying real Rust version and action ref.
2. Run all available baseline checks. Record exact commands/results and OS;
   mark unavailable runners and tools NOT RUN, never PASS.
3. Map repo M0–M13 to canonical product requirements, source and tests;
   identify missing, partial, unverified and conflicting capabilities.
4. Update docs/IMPLEMENTATION_PLAN.md, STATUS.md, KNOWN_LIMITATIONS.md
   and AGENTS.md to reflect corrective queue S01–S12 without erasing history.
5. Report changed files, failed gates, risks, remaining backlog and next S task.

After this checkpoint, continue only when dependencies permit: shared typed IR
(S04), SQL S1/S2 (S03), security/durability (S05/S09), contracts (S06),
guarded writes (S07), benchmark and SDK checks (S08/S10), documentation and
alpha packaging (S11/S12). Preserve compatible legacy syntax explicitly.
Never fabricate results, weaken authorization, disable fsync, suppress tests,
overwrite unrelated files, or publish/push/tag without owner authorization.
Do not start Phase 3 until every mandatory gate passes and owner approves.
```

## 11. Owner decisions and assumptions

- Repository baseline was inspected read-only at the stated commit. Antigravity must refresh the baseline and run actual tests before accepting milestones.
- License/business strategy, supported customer workload, hardware/budget, public release approvals and certification targets remain owner decisions.
- P2/P3/P4 ordering preserves PRD phase boundaries; research items are proposals, not scope promises. This document does not itself constitute a new normative grammar or a verified scientific novelty claim.
- VartaQL naming has not been legally cleared. Do not claim trademark registration or unique prior art.
- No external publishing, repository write, or actual code implementation was performed in preparing this document.

---

## 12. Roadmap Changelog

| Plan Version | Date | Source Spec | Summary of Reconciled Changes |
|---|---|---|---|
| `v2.0 / v2.1` | 2026-12-09 | `VartaDB_PRD.md` v1.3, `VartaQL_Language_Specification.md` v0.2-draft | Established Phase 2.5 stabilization queue (`S01–S12`) over historical `M0–M13` repository milestones, enforcing `varta-ir` shared IR, `varta-sql` S1/S2, `SEC-01..12`, query contracts (`S06`), guarded mutations (`S07`), scale/soak (`S08`), and alpha gating (`S12`). |
| `v2.2` | 2026-12-10 | `VartaDB_PRD_V3.md` v1.4 | Added §5A/§5B reconciling Section 10A tracks (`P3A` `EP01–EP06`, `P3B` `TD01–TD07`, `P3C` `M14–M17`, `P4A` `M18`/`AI01–AI05`, `P4B` `M19–M21`/`UP01–UP04`, `P5` `R1–R6`/`RD01–RD05`), cross-track dependency graph, and non-normative `VartaScript` outline; completed `S08` (1M-doc/60m soak `0` errors) and `S01` (4/4 remote CI matrix jobs `success` at `99687d8b40`). |
| `v2.3` | 2026-12-10 | `VartaDB_PRD_V4.md` v1.5 | Integrated Section 10B **`P3-FMC` (`FMC01–FMC10`)** into §5, §5C, [IMPLEMENTATION_PLAN.md](../IMPLEMENTATION_PLAN.md), and [TEST_MATRIX.md](../TEST_MATRIX.md); added [ADR-0012](../adr/0012-fmc-shared-nothing-consensus-topology.md) (`2/2/1` shared-nothing Raft proposal) and [FMC_BENCHMARK_PLAN.md](../benchmarks/FMC_BENCHMARK_PLAN.md) (`PLANNED`); preserved `S01–S11` VERIFIED, `S12` BLOCKED, shared VartaQL/SQL IR invariant, and general-purpose positioning without financial/BI certification claims. |

**End of plan.**
