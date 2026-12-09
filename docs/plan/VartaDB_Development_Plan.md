# VartaDB — Antigravity Master Development Plan

**Version:** 2.1 | **Date:** 2026-12-09 (Asia/Jakarta)  
**Status:** Current execution plan — Phase 2.5 stabilization; baseline reviewed 2026-12-09.  
**Audience:** Antigravity, Codex, engineering agents and maintainers.  
**Companion specifications:** VartaDB_PRD.md v1.3 (2026-12-09), VartaQL_Language_Specification.md v0.2-draft.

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
| P2.5 stabilization (current) | S01–S12 | All mandatory P1/P2 requirements independently verified; owner review before P3 |
| P3 enterprise growth | M14–M17 | Historical/branching, tested replication, serializability and driver interoperability |
| P4 differentiated platform | M18–M21 | Policy-aware AI/vector/graph/HTAP prototypes promoted only on correctness and workload evidence |
| R research | R1–R6 | Separate experiments, no auto-promotion to product |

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

**End of plan.**
