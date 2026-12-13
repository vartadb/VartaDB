# VartaDB Testing Knowledge Base
Version 1.0 | 12 December 2026 | VARF — VartaDB Automated Validation & Reliability Framework

## 1. Purpose and authority
This is a normative testing companion proposal, not a release certificate. Audience: maintainers, Codex, Antigravity and QA agents. PRD V5 (internal v1.6, 10 Dec 2026), approved language specification, and repository implementation plan govern semantics and scope. Inspect actual HEAD before executing. Preserve S01–S12 and VQL01–VQL15; P3 requires both gates and explicit owner approval. Historical repository status is not fresh test evidence. VartaQL is the canonical name. Do not implement later features merely to test them.

## 2. Quality model
Correctness and durability outrank speed. Testing proves observed behavior under a defined fault model, not absence of bugs. Each test must have an oracle independent of implementation where possible, a reproducible seed, preconditions, expected effects/errors, actual results, and cleanup. Test positive, negative, boundary, adversarial, fault and recovery cases. Use a reference model for native features; compare SQL common subset against PostgreSQL, with declared differences. Never derive expected outputs from the system under test.

| Domain | Core technique | Proposed tools | Evidence |
|---|---|---|---|
| Build/static | lint, dependency review, type checks | cargo fmt, clippy, audit, deny | logs, SBOM, advisories |
| Unit/logic | equivalence classes, boundaries | cargo test, proptest | assertions, seeds |
| Syntax | positive/negative corpus, roundtrip | parser harness, cargo-fuzz | minimized failing query |
| SQL correctness | reference/differential | SQLLogicTest, SQLancer adapter | normalized expected/actual |
| Native semantics | model, golden fixtures | custom Rust oracle | fixture conformance |
| Transaction | history checking | Loom/Shuttle, model harness | history, conflict outcomes |
| Storage | failpoints, corruption, recovery | custom subprocess harness | WAL/state reconciliation |
| Security | threat modeling, negative tests | cargo audit, Semgrep, ZAP (HTTP only) | reproducible findings |
| Performance | reproducible workload | Criterion, custom Rust client, Sysbench adapter | latency histograms, resource metrics |
| Distributed (P3+) | fault histories | Jepsen adapter, Toxiproxy | consistency counterexamples |
| Mutation | test strength | cargo-mutants | surviving mutants |
| Formal (select properties) | model checking | TLA+, Kani | assumptions, counterexamples |

Tools are candidates; verify installed versions, license and compatibility. SQLancer/Sysbench/Jepsen are not assumed to support VartaDB out of the box. Build adapters only for supported APIs. Formal models do not prove the entire engine.

## 3. Test catalog (VARF IDs supplement, never replace existing IDs)
| ID | Domain | Required scenario and oracle |
|---|---|---|
| VF-001 | Build | All supported feature and OS combinations build; warnings gate; no unsupported combinations mislabeled |
| VF-002 | Values | i64 extrema, 2^53, finite f64, UTF-8, duplicate keys, nesting/length limits; exact comparisons and serialization |
| VF-003 | Catalog | Atomic DDL, persistence, reserved metadata, strict/flexible schema, constraints by phase |
| VF-004 | VartaQL | Grammar, alias/projection scope, ordered pipeline including take-before-where, stage legality, error precedence |
| VF-005 | SQL | Supported DDL/DML/transactions, joins, CTE/subquery by phase; unsupported clauses rejected explicitly |
| VF-006 | Shared IR | SQL insert → native update → SQL read → native delete; same snapshot, effects, policy and rollback |
| VF-007 | Types | null vs missing, SQL NULL extension vs native missing, 3VL, short circuit, overflow, aggregate empty/all-null |
| VF-008 | Optimizer | Scan vs index across snapshots, null/missing, stable tie-break when ordered, error parity |
| VF-009 | ACID | Atomic multi-record commits, rollback, read-your-writes, no dirty/nonrepeatable reads under snapshot isolation |
| VF-010 | Conflict | Concurrent writers conflict appropriately; document allowed write skew at snapshot isolation; serializable tests gated P3 |
| VF-011 | Durability | Kill at each WAL/sync/publication/ack boundary; all acknowledged synchronous commits survive supported process crash |
| VF-012 | Recovery | Truncated tail, bad checksums, invalid lengths, corrupted manifest, disk full, sync failure; fail closed, no silent loss |
| VF-013 | Backup | Restore isolated copy, compare logical digest/catalog/indexes; documented RPO/RTO; PITR gated availability |
| VF-014 | Security | Auth failure, TLS configuration, secret redaction, session expiry, input injection and malformed transport |
| VF-015 | Governance | Tenant/row/field access; hidden filters/sorts; all native/SQL/API/SDK routes enforce same policies |
| VF-016 | Guarded mutation | Stale preview, changed policy/catalog, cross-subject approval, expiry, replay and concurrent consume; commit/token atomicity |
| VF-017 | Contracts | Typed/versioned bindings, strict output, resource limits, provisional streaming terminal failure |
| VF-018 | Resource limits | Oversized payload, huge result/join, slow client, cancellation, bounded queues; no starvation or runaway memory |
| VF-019 | SDK/Studio | Real supported client integration: auth, parameters, metadata, CRUD, errors, transactions, compatibility negotiation |
| VF-020 | CDC | Ordered committed events, no rollback emission, resume and declared duplicate semantics; authorization |
| VF-021 | Portability | Linux/macOS/Windows supported profiles, file lock, encoding, paths, crash/restore compatibility |
| VF-022 | Performance | Fixed fixture, mode, workload and seed; throughput, p50/p95/p99/p99.9, RSS, CPU, IO, errors |
| VF-023 | Soak | Repeated load, churn, long snapshots, memory/cache growth and recovery after overload |
| VF-024 | Upgrade | Versioned formats, backup and migration/rollback policy; incompatible versions rejected without damage |
| VF-025 | Distributed P3+ | Partition, restart, failover, acknowledged write guarantees; history checker against declared model |
| VF-026 | Advanced P3+ | Programmability, temporal, branch, consensus and other requirements only on approved implementation |
| VF-027 | Exact finance optional profile | Exact decimal, invariant and duplicate settlement tests per FMC01–10; not general-release requirement unless shared prerequisite affected |

## 4. Database-specific semantics
### Transaction oracle
Maintain a separate append-only test history: begin/snapshot, read set, write set, request ID, invocation/response, outcome. Validate against committed-version model. Distinguish success, definite abort and UNKNOWN_COMMIT; reconcile uncertain outcomes, never blindly replay. Read-only operations do not append WAL. For synchronous disk commits, validate after restart that every acknowledged commit is present once and no partial commit exists. Memory mode is intentionally non-durable. A process kill does not prove power-loss durability; document filesystem, fsync assumptions and machine-failure capability.

### Crash matrix
Inject interruption before frame append, during partial frame, before sync, after sync before publication, after publication before response, during checkpoint/manifest replacement, during compaction and backup. For each use a fresh isolated directory, unique request IDs, independent acknowledged-commit journal, restart, logical state comparison and index/catalog verification. Simulated IO failures complement real process kills. Never inject faults against production.

### Security oracle
Threat model assets, trust boundaries, roles, tenant, privileged maintenance, parser, storage and SDK. Assert unauthorized operation fails before exposing data or metadata; no side effects; safe audit entry. Verify that policy enforcement is at shared engine/commit boundary, not solely UI. Test nested paths, joins, projections, hidden sort/filter keys, bulk/import/cascade and protected collections. Guard approval bound to intent, subject, tenant, policy/catalog versions, snapshot and expiry; atomically consumed at commit. Use synthetic credentials; redact secrets; never scan external infrastructure without authorization.

### SQL–VartaQL equivalence
Use typed fixture and documented common semantics. Compare exact values, effects, errors and authorization; normalize unordered sets as multisets, preserve duplicates, compare explicit ordering when required. Null/missing, numeric and dialect differences are expected only when specified. Do not compare physical plan equality as correctness. PostgreSQL is a useful independent oracle only for compatible SQL semantics. Native-specific operations require a reference interpreter or independent expected fixture.

## 5. Performance and capacity
Use release build, pinned commit, controlled hardware/OS/toolchain, identical dataset/indexes/security/durability settings, warmup, cold/warm cache separation, multiple repetitions and raw latency histogram. Report offered versus achieved rate, committed business transactions versus operations, failures/timeouts, concurrency, queue depth, CPU, RSS, disk/IO, fsync and recovery time. Avoid coordinated omission using an open-loop offered-load workload or explicitly label closed-loop measurements. No hidden retries or dropping errors from denominator. Compare PostgreSQL and Oracle only on equivalent supported workloads and configurations; Oracle requires lawful environment/license. Do not call adapted workloads official audited TPC results.

PRD existing P1 engineering budgets (not measured claims): memory primary-key read 32 clients >=50k ops/s and p99 <=5ms; disk warm primary-key read 32 clients >=20k ops/s and p99 <=10ms; synchronous durable single-record write 8 clients >=500 ops/s and p99 <=50ms; indexed range 100 results p99 <=30ms. P2 dataset >=4x configured cache, P3 1 TB+ target only when qualified. Investigate repeatable throughput decline >10% or p99 rise >10%; require documented owner-approved exception if applicable, never weaken semantics.

Workload families: point read/write, scan/range, index maintenance, bulk ingest, joins/aggregation, mixed CRUD, hot-key contention, multi-tenant noisy neighbor, backup during traffic, CDC. Scale one dimension at a time: dataset, clients, offered rate, query complexity. Stress until controlled saturation; verify bounded rejection and recovery. Abort with configured resource/time caps.

## 6. Evidence and gates
Statuses PASS / FAIL / BLOCKED / NOT RUN / NOT APPLICABLE (approved phase reason only). Record requirement ID, test ID, commit, tool version, feature flags, hardware, fixture hash, seed, command, exit code, timestamp, counts, actual output, artifact location and known limitations. A skipped test is not a pass. A flaky mandatory test blocks qualification until investigated. Keep immutable historical reports and rerun affected gates.

Severity: P0 data loss, corruption, critical auth bypass or systemic integrity failure; P1 major correctness/security/durability; P2 bounded functional/performance defect; P3 minor. Stop release for any known critical/high security issue, lost acknowledged commit, partial commit or policy bypass; triage independently. Never edit assertions or lower targets to hide a bug. CI gates automatically block merge/release; owner decides acceptance and scope exceptions, not agents. Independent expert assessment is still required for enterprise qualification.

## 7. References and reading
- VartaDB_PRD_V5.md (internal v1.6), VartaDB_Antigravity_Phase_2_6_Master_Prompt.md; repository https://github.com/vartadb/VartaDB
- Google OSS-Fuzz Gen https://github.com/google/oss-fuzz-gen
- SQLancer https://github.com/sqlancer/sqlancer
- SQLLogicTest https://www.sqlite.org/sqllogictest/
- Loom https://github.com/tokio-rs/loom
- Jepsen https://jepsen.io/
- Rust fuzzing https://rust-fuzz.github.io/book/
- TPC specifications https://www.tpc.org/
