# VartaDB PRD V6 — Integration and Revision Plan
Proposed internal version 1.7 | 13 December 2026 | Planning only; not release evidence

## 1. Authority and scope
Inputs: VartaDB_PRD_V5.md (internal v1.6), VartaDB_Testing_Knowledge_Base.md (VARF v1.0), VartaDB_Testing_Implementation_Plan.md (VARF v1.0). Preserve all existing PRD V5 clauses and milestone identifiers unless a documented owner-approved amendment explicitly supersedes them. Repository evidence must be refreshed at implementation time. Do not modify code or publish a release under this planning task.

V6 shall add a permanent VARF program, ISO/IEC 9075:2023 standards alignment and an expanded unified CLI, without replacing VartaQL, Shared Typed IR, S01–S12, LS01–18, VQL01–15, M0–21, EP/TD/AI/UP/RD or FMC01–10. Keep P3 authorization gated. Companion specs define details; PRD controls scope and acceptance. Tests never redefine requirements.

## 2. Findings and required resolutions
| Finding | Resolution |
|---|---|
| VARF is comprehensive but currently external to PRD | Make it a normative lifecycle requirement and cross-reference versioned companions |
| T12 continuous operation depends on T11 | Start routine CI/nightly evidence as soon as T01/T02 are available; T12 operational handover remains after qualification |
| T11 qualification could duplicate S12/VQL15 | One evidence manifest and owner review; T11 supplies evidence, never silently promotes existing gates |
| T04 depends on language implementation | Define fixtures and independent oracles before implementation; executable conformance runs incrementally on available behavior |
| T08 baseline could occur after code changes | Capture T00/T01 controlled pre-change benchmark baseline; T08 extends workloads and regression comparison |
| VF-019 combines SDK and Studio but CLI lacks dedicated coverage | Add CLI-specific VF-028 and explicit optional external client scope |
| SQL subset conformance is not ISO Core conformance | Add VF-029; import exact feature IDs and mandatory classification from authorized normative sources; distinguish PostgreSQL dialect tests |
| VARF status and defect severity could be conflated with phase priorities | Keep PASS/FAIL/BLOCKED/NOT RUN/approved N/A separate from severity P0–P3; use explicit fields |
| Evidence example permits null placeholders | Separate planned cases from actual execution schema; reject missing required execution metadata for PASS |
| CI merge/release blocking stated as target | Verify branch protection and actual required checks; distinguish configuration intent from enforced status |
| 24–72h soak and P1/P2 performance thresholds are different | Keep existing phase gates unchanged; use longer workloads for explicitly approved release profiles, not retroactive mandatory scope |
| Security/financial profiles need independent sign-off | No agent self-certification, no critical/high security exceptions, no correctness/durability waiver |
| Existing PRD guarded mutations and SQL compatibility may diverge | Define standard SQL profile and guarded extension behavior separately; if a mandatory ISO feature is restricted, mark nonconforming rather than bypass security |
| Candidate tools not necessarily compatible | Pin/version/license-check tools; validate adapters with independent canary; unavailable tooling is BLOCKED, never PASS |

## 3. Proposed V6 section changes
| PRD section | Amendment |
|---|---|
| Header and revision history | Internal v1.7; state planning vs verified status |
| 0 Baseline | Refresh HEAD, test manifest, CI and supported profile inventory |
| 1 Mission and success | Add reproducible conformance, safety and reliability evidence |
| 2 Release plan | Make VARF cross-cutting from P0 through P5; include pre-P3 evidence dependencies |
| 3 Architecture | Add test-control-plane diagram; no runner in trusted production query path |
| 7A SQL | ISO alignment, exact feature taxonomy, SQLSTATE and metadata strategy, dialect extensions and claims |
| 7B Phase 2.6 | Add SQLC and CLI workstreams under existing VQL milestones; no duplicate S/VQL gate |
| 8 Interfaces | Unified CLI command grammar, output formats, auth, cancellation, batch, metadata and optional external clients |
| 10A/10B Enterprise and FMC | Profile-specific qualification and chaos/fault requirements, no premature claims |
| 13 Acceptance | Normative VARF integration, traceability, evidence schema, scheduling, exception policy |
| New companion index | Link approved language, SQL2023, CLI, VARF KB, VARF plan and evidence manifest |

## 4. Crosswalk for all 27 existing domains
Exact S-gate mappings must be imported from repository plan rather than inferred. This table maps to known PRD requirement families and test work packages.
| VF | Domain | Work packages | Requirement family / gate |
|---|---|---|---|
| 001 | Build | T02 | M0, VQL14, supported OS/profile |
| 002 | Values | T03 | M1, LS04/05, VQL04 |
| 003 | Catalog | T03 | M1, LS05/13, constraints |
| 004 | VartaQL | T04 | LS01–03/07, VQL02–06 |
| 005 | SQL | T04 | SQL-01–07, VQL08 |
| 006 | Shared IR | T04 | LS16, SQL-02–05, VQL08 |
| 007 | Types | T03/T04 | LS04–06/09, VQL04/07 |
| 008 | Optimizer | T04/T08 | LS16, VQL12 |
| 009 | ACID | T03/T05 | M2, LS11/15 |
| 010 | Conflict | T05 | M2, M15 only when eligible |
| 011 | Durability | T06 | M3, LS14 |
| 012 | Recovery | T06 | M3, VQL14 |
| 013 | Backup | T06 | M6, PITR when available |
| 014 | Security | T07 | M5, LS06/13/17 |
| 015 | Governance | T07 | LS13, VQL11 |
| 016 | Guarded mutation | T07/T06 | LS14, VQL10 |
| 017 | Contracts | T07 | LS12, VQL09 |
| 018 | Resource limits | T05/T07 | LS12/16, VQL09/12 |
| 019 | SDK/Studio | T10 | LS18, VQL13, SQL-07 |
| 020 | CDC | T10 | M11/P2, committed-event semantics |
| 021 | Portability | T02/T10 | M6, VQL14 |
| 022 | Performance | T08 | PRD budgets, VQL12 |
| 023 | Soak | T08 | P2 scale/qualification |
| 024 | Upgrade | T06 | M3/M6, version and migration policy |
| 025 | Distributed | T13 | M16, approved P3 profile |
| 026 | Advanced | T13 | M14–21, EP/TD/AI/UP/RD by scope |
| 027 | Finance | T13 | FMC01–10, separate qualification |

## 5. Proposed additional VARF domains
IDs below are proposals, not existing test results. Owner ratifies namespace before implementation. Prefer subcases within existing domains where possible.
| ID | Domain | New minimum acceptance |
|---|---|---|
| VF-028 | CLI | PTY and noninteractive runs, exit statuses, language switching within same session, cancellation, multiline grammar, history redaction, export encoding, stdout/stderr separation, no secrets in args, platform quoting and disconnect behavior |
| VF-029 | ISO SQL | Exact feature/subfeature IDs, grammar, semantic/negative tests, metadata and errors; independent oracle; restricted operations explicitly nonconforming when required semantics cannot be supplied |
| VF-030 | Evidence integrity | Reject missing required fields, stale commit or artifact hash, wrong profile, skipped mandatory case, fail-closed runner aggregation |
| VF-031 | Protocol interoperability | Real supported driver/ORM/BI versions, metadata, type mappings, prepared binds, cancel, transaction and error status; PG wire only eligible P3 |
| VF-032 | Test framework reliability | Harness canaries deliberately fail, timeout, kill, malformed report and cleanup; demonstrate runner does not report false PASS |

## 6. SQL alignment and CLI mapping
| New workstream | Existing dependency | Deliverable |
|---|---|---|
| SQLC01–02 | VQL01–03 | Authorized ISO edition/corrigenda inventory, feature classification and grammar profile |
| SQLC03 | VQL04–05 | Types/expressions, null, collation, exact arithmetic, casts |
| SQLC04 | VQL07–08 | SQL S2 closure, joins, HAVING, subqueries/CTEs, constraints |
| SQLC05 | VQL08/13 | Metadata, SQLSTATE mapping, explicit dialect feature flags |
| SQLC06–07 | VQL14/15 | VF-029 suite and scoped conformance report; no full Core claim |
| SQLC08–10 | approved P3/P4 | Remaining Core and optional modern features; full claim only after every mandatory requirement proven |
| CLI01–04 | VQL13 | Shared SDK, REPL, formatter, metadata-driven navigation and completion |
| CLI05–08 | VQL13 | Secure profiles/history, deterministic machine output, scripting, timing/explain |
| CLI09–10 | VQL11/13/14 | Auth/redaction, portability and VF-028/031 tests |

SQL conformance shall be separate from dialect compatibility and wire compatibility. No claim based on percentage alone or parser recognition. Exact ISO feature inventory requires access to normative parts 2 and 11 and applicable corrigenda; do not invent feature IDs. Phase 2.6 target is S2 plus measured standards baseline, not complete Core conformance. Any new mandatory P3 blocker beyond existing scope needs owner approval.

## 7. Testing architecture and execution
Use isolated runner on synthetic data, fixture/oracle layer, adapters (embedded/native/SQL/HTTP/CLI/SDK), fault injection controller, workload generator, evidence collector and offline aggregator. Never expose production fault injection endpoints or credentials. Runner uses allowlisted temporary paths, host/network and time/memory/disk caps; destructive suites reject non-test targets. Separate test tooling from runtime engine and production build.

Representative matrix: memory and synchronous durable disk; hybrid only if actually supported; strict/flexible schema; native/SQL and mixed transactions; supported OS and feature combinations; concurrency and crash points. Choose complete coverage for safety-critical combinations and justified pairwise coverage elsewhere. Missing mandatory coverage is BLOCKED/NOT RUN. Seeds, fixture hashes, deterministic replay, independent expected values and minimization are required.

For process crashes, record invocation/ack/outcome independently of engine WAL, restart and reconcile logical state; do not equate process kill with machine power loss. Security cases verify no unauthorized data/metadata and no side effects through every entry point. Performance keeps hardware, build, dataset, durability, security, offered rate, concurrency, warmup and measurement durations fixed; compare common behavior against reference engines without TPC claims.

## 8. Evidence and gates
Required execution fields: schema version, requirements, test and case IDs, commit/tree state, toolchain/versions, profile, feature flags, OS/hardware, seed, fixture digest, command, start/end UTC, exit code, expected/actual, status, raw artifact paths + hashes, limitations, review identity/status. Separate not-run planning records from executed records. Keep report immutable per run; superseding run linked, never overwrite. A PASS needs explicit assertions and valid artifacts, not merely zero exit status. Approved N/A has reason and owner, not a passing result.

Stop for known critical/high security, data loss, corruption, partial commits, policy bypass or mandatory failed/blocked/not-run gate. Metrics regressions investigated against existing >10% alarms and original PRD budgets; only permitted performance exceptions may be owner-approved with expiry and remediation. No weakening of security, durability or semantics. T11 produces consolidated manifest; S12 and VQL15 retain their authority. VARF scope applicable to phase must pass; P3 needs S01–12 and VQL01–15 PASS plus independent review and explicit owner GO. Existing evidence reusable only when unchanged and justified.

## 9. Implementation sequence (planning)
1. Owner confirms V6 scope, status definitions, SQL/CLI/VARF amendments and optional profile boundaries.
2. T00 fresh repository/PRD inventory, gate mapping, baseline (1–2 days original estimate).
3. T01/T02 runner, fixture schema, CI and evidence validation; begin routine checks as soon as available.
4. T03/T04 independent correctness and language fixtures; implement alongside VQL milestones.
5. T05/T06 concurrency, recovery and backup, T07 security, T09 fuzz/mutation; prioritize correctness failures.
6. T08 controlled performance and soak, T10 real integration, CLI and metadata, with dependent functionality available.
7. T11/VQL14 integrated evidence, remediate and rerun, VQL15 independent review/owner decision; T12 operational handover.
8. T13 approved P3+ profile qualification; no distributed or financial tests used to imply current capability.

Original VARF estimate 6–10 weeks assumes parallel agent-assisted execution and available infrastructure; not a new commitment and excludes product remediation/new SQL/CLI implementation. Re-estimate from T00 dependency graph and capacity. Preserve cadence: commit smoke, PR parity/integration, nightly crash/fuzz/concurrency, weekly controlled stress/benchmarks, pre-release approved soak/restore. No schedules created by this document.

## 10. Deliverables and owner review
Create new VartaDB_PRD_V6.md (full preserved V5 + approved revisions), VartaDB_SQL2023_Conformance_Specification.md, VartaDB_SQL2023_Feature_Matrix.md, VartaDB_CLI_Technical_Specification.md, revised VARF companions and consolidated Antigravity/Codex prompt. Update actual implementation plan and STATUS only from real evidence. Do not overwrite inputs.
Owner decisions: target SQL Core qualification phase; exact edition/corrigenda access; which CLI features mandatory pre-P3 vs staged; compute budget and independent reviewer; whether long soak is mandatory for particular release profiles; approved connector/ORM/BI versions.
V6 drafting done when all prior IDs/roadmap still present; explicit normative precedence; dependency graph acyclic; new crosswalk reviewed; no promise of implementation or certification; plan approved by owner. Actual release qualification is separate.

