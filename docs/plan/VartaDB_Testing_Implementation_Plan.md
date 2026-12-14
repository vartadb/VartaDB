# VartaDB Testing Implementation Plan (VARF)
Version 1.0 | 12 December 2026 | Executable engineering backlog and agent instructions

## 1. Scope
Implement a permanent validation framework for VartaDB, not a replacement engine. Companion: VartaDB_Testing_Knowledge_Base.md. PRD V5 (internal v1.6), canonical language spec and repository implementation plan are authoritative. This plan supplements S01–S12 and VQL01–VQL15; P3 remains blocked until both pass and owner authorizes advancement. No claim of actual repository status or tests run in this planning document. Existing tests must be inventoried and reused. No push, release, license change, destructive migration or production fault injection.

## 2. Work packages and gates
Estimates are planning ranges for agent-assisted work with access to runners; actual effort depends on gaps and failures. Implement independent tasks in dependency order, not blindly by number.

| ID | Work package | Depends | Acceptance / deliverable | Indicative effort |
|---|---|---|---|---|
| T00 | Discovery | none | HEAD inventory, baseline logs, requirement-to-test map; actual S/VQL gate states | 1–2 days |
| T01 | Reproducible harness | T00 | isolated temp data, seed, fixtures, test runner, JSON report, fail-on-error | 2–4 days |
| T02 | Build and CI | T00/T01 | supported OS/feature jobs, pinned deps; distinguish unavailable runner | 2–4 days |
| T03 | Core correctness | T01 | VF-002/003/007/009; reference model, invariant/property tests | 4–7 days |
| T04 | Language conformance | T01 + relevant language gate | VF-004–008; SQL/native parity, supported/unsupported matrix | 5–10 days |
| T05 | Concurrency | T03 | VF-009/010/018; bounded model and real threaded stress | 4–7 days |
| T06 | Durable storage | T03 | VF-011–013/024; fault matrix and logical reconciliation | 5–10 days |
| T07 | Security/governance | T01 + applicable features | VF-014–018; threat model, dependency scan, negative access matrix | 5–10 days |
| T08 | Performance | T01/T03 | VF-022/023; baseline, controlled comparison, machine metadata | 4–7 days |
| T09 | Fuzz and mutation | T01/T03 | parser/protocol/storage targets, corpus and minimized reproductions; mutation baseline | 3–7 days |
| T10 | Integration | T02 + supported SDK | VF-019/020/021; server/embedded/SDK/Studio actual E2E | 3–7 days |
| T11 | Qualification | T02–T10 | mandatory applicable tests pass, evidence manifest, independent review, owner decision | 3–5 days |
| T12 | Continuous operation | T11 | nightly/weekly schedules, dashboard and incident workflow | ongoing |
| T13 | P3+ profiles | approved P3+ | VF-025–027 and roadmap-specific tests; independent qualification | separate estimate |

Critical path: T00 → T01 → T03 → T06/T05 → T11. T02/T04/T07/T08/T09/T10 can proceed when their dependencies and feature scope are satisfied. Remediation of product defects is separately estimated. Initial target 6–10 weeks with parallel agent-assisted execution and available infrastructure; not a guarantee.

## 3. Proposed repository structure (adapt to existing layout)
```text
tests/
  conformance/{sql,vartaql,parity}/
  fixtures/
  model/
  e2e/
  security/
  recovery/
  concurrency/
  compatibility/
benches/
fuzz/fuzz_targets/
tools/varf/                  # runner, fixtures, evidence schema
docs/testing/                # strategy, threat model, traceability
.github/workflows/           # existing workflows enhanced, not duplicated
artifacts/varf/               # ignored local output; CI artifact retention
```
Do not rename actual canonical crates or duplicate authoritative tests. Map existing IDs L01–24, SQL-01–07, S01–12, VQL01–15 to VF IDs and evidence; preserve split and legacy mappings from approved prompt. Include LS01–18 design resolutions in traceability. Do not invent S gate descriptions; import their exact definitions from repository plan.

## 4. Discovery and initial commands
Inspect AGENTS.md and repository docs, git status, branch, HEAD, Cargo.toml, lockfile, toolchain, feature flags, tests and workflows; inventory actual profiles and language support. Run supported commands in an isolated development workspace:
```sh
git status --short
git rev-parse HEAD
rustc -Vv
cargo --version
cargo metadata --no-deps --format-version 1
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test --workspace --no-default-features
cargo build --workspace --release
```
If features conflict, use documented supported combinations. Audit/deny, coverage, fuzz, Loom, mutation and external workloads need verified installed tooling and suitable actual adapters. Log unavailable tools as BLOCKED, no simulated results. Capture baseline before changing implementation.

## 5. Runner acceptance contract
Proposed runner CLI (not currently implemented): varf run --suite smoke|correctness|security|recovery|performance|full --seed N --profile memory|disk|hybrid --out DIR. Support test listing, dry-run, timeouts, report aggregation, isolated setup/teardown and deterministic seed replay. Only supported profiles run; unimplemented profile explicitly NOT RUN or approved N/A. Return nonzero for mandatory failure/blocker. Separate safety limits and cleanup; never accept production connection strings or unscoped paths for destructive test suites.

Sample evidence schema (illustrative, not real results):
```json
{
  "schema_version": 1, "test_id": "VF-011", "requirements": ["PRD-section-5"],
  "git_commit": null, "profile": "disk", "seed": 42,
  "environment": {"os": null, "cpu": null, "ram_bytes": null, "rust": null},
  "command": null, "tool_versions": {}, "fixture_sha256": null,
  "started_utc": null, "duration_ms": null, "exit_code": null,
  "status": "NOT RUN", "expected": "All acknowledged sync commits recovered",
  "actual": null, "metrics": {}, "artifact_paths": [], "limitations": []
}
```
Real evidence must fill execution fields and use actual measured metrics. Store raw logs and hashes, do not fabricate null replacements.

## 6. Concrete initial test cases
| Case | Setup/action | Expected |
|---|---|---|
| COR-001 | Insert two records in one transaction; rollback | Neither visible |
| COR-002 | Hold snapshot A; B updates and commits; A rereads | A sees original snapshot |
| COR-003 | Two transactions write same record from same snapshot | At most one commits, other follows conflict contract |
| COR-004 | SQL insert, VartaQL read/update, SQL read; rollback mixed transaction | Shared state and atomic rollback |
| COR-005 | Native take-before-filter vs filter-before-take with explicit deterministic order | Each follows its distinct specified sequence |
| COR-006 | Values near 2^53, i64 extrema, null/missing | Exact ordering, declared errors and 3VL |
| REC-001 | Kill after acknowledged synchronous write | Recovered record present |
| REC-002 | Kill midway through transaction frame | No partially applied transaction |
| REC-003 | Inject disk full/sync fault | Write-disabled/unknown outcome per contract; no false success |
| REC-004 | Restore backup to new temp directory | Catalog, records and indexes match logical digest |
| SEC-001 | Tenant A accesses B data through SQL/native/API | Denied without disclosure or side effects |
| SEC-002 | Unauthorized sort/filter field | Fail closed; no field existence leak where required |
| SEC-003 | Reuse same guarded approval concurrently | At most one committed use |
| SEC-004 | Change policy/snapshot after preview | Stale intent rejected per spec |
| SEC-005 | Oversize/malformed request and slow clients | Controlled error; bounded resources |
| PERF-001 | Fixed durable point-write workload; 8 clients | Record ops/s and p99 against PRD budget, reconcile state |
| E2E-001 | Real SDK authenticated CRUD plus rollback | Correct results; no mocked engine |
Every case must map to applicable PRD clauses and actual feature availability. Expand into parameterized matrices, not only these 17 examples.

## 7. Infrastructure and scheduling
Proposed resources: fast CI runner 4 vCPU/8 GB; integration runner 8 vCPU/16–32 GB; dedicated benchmark host 16+ cores/64 GB RAM/NVMe as affordable; separate capacity host for beyond-RAM testing. These are suggested starting configurations, not required vendor purchases. Pin CPU/hardware for comparisons. Reserve enough disk for fixtures/WAL/backup with explicit abort threshold; enforce RAM, process, runtime and network caps. Use synthetic data and encrypted artifacts when needed.

| Cadence | Suite | Proposed budget / gate |
|---|---|---|
| Every commit | fmt, clippy, unit/smoke | 5–15 min; fail merge |
| PR | integration, property, short fuzz/security, parity | 15–45 min; fail merge on mandatory applicable failure |
| Nightly | full regression, extended fuzz, crash, concurrency | 1–4 h; quarantine new failures immediately |
| Weekly | stress, performance, recovery, OS matrix | dedicated host; 4–24 h |
| Monthly/pre-release | 24–72h soak, chaos, full benchmarks, restore | stop release for critical defects |
Actual times tune after baseline. Hosted CI is not a reliable performance comparison unless environment controlled. Long jobs use dedicated runners and artifact retention policy.

## 8. Performance protocol
Start 100k → 1M → 10M rows; 1, 8, 32, 100 clients; step offered load to saturation; only expand beyond RAM or 1TB after eligible storage implementation. Warmup 60s, steady measurement >=5min, >=3 repeats as initial target; longer runs where necessary; cold cache separately. Include read, durable write, range, mixed, skew, large joins, cancellation, overload and recovery. Record full histogram, completed vs offered, errors, resource use and state reconciliation. Use the exact PRD engineering budgets in Knowledge Base. No durability/security changes to improve numbers. Compare PostgreSQL/Oracle using common supported behavior, same host/resources and durable settings; adapted TPC-C/H labeled as such. Separate microbenchmarks from end-to-end server throughput.

## 9. QA governance and release gate
Roles: owner/architect defines spec and approves release, development agent fixes code, QA agent owns independent expected fixtures, security agent evaluates threat model, performance/reliability agent measures and fault-tests, reviewer checks evidence. If only one agent is available, use separate independent review session and external reference model; do not pretend independent review occurred. Contributor cannot self-certify critical changes. CI reports generated from execution artifacts, not agent prose.

Mandatory qualification: all applicable S01–S12 and VQL01–VQL15 PASS for P3; no known critical/high security defect, data loss, partial commit or policy bypass; all required VARF suites passed, benchmark misses investigated and exceptions approved where PRD permits; verified recovery and support matrix; independent technical review and explicit owner approval. NOT RUN and BLOCKED are not PASS. Optional future scope is documented N/A, not green. No auto-publish or auto-start P3.

## 10. Dashboard and issue workflow
Publish only verified, sanitized evidence: commit, build configuration, test totals by suite (pass/fail/skip/blocked), coverage and mutation score, supported dialect matrix, performance histograms, security severity summary, recovery cycles, historical regression trend, report links. Do not disclose credentials, exploitable unpatched details or customer data. Track defect ID, severity, reproducible seed, environment, expected/actual, owner, root cause, fix commit and regression test. Failed mandatory gate → reproduce → classify → fix → rerun affected suites → independent review → close.

## 11. Copy-ready Antigravity / Codex master instruction
Act as VartaDB validation lead in the existing repository. Read AGENTS.md, PRD V5 v1.6, approved VartaQL spec, implementation plan/status, Phase 2.6 master prompt, VARF knowledge base and this plan. Inspect actual branch/HEAD and preserve unrelated changes. Do not assume any milestone passed; inventory existing evidence. Execute T00 then the first eligible T tasks. Implement real portable Rust-based test harnesses and adapters using isolated synthetic data. Reuse existing tests, preserve existing gate IDs and map requirements to VF IDs. Prioritize correctness, durability, security; never lower assertions, bypass auth, disable fsync, fabricate benchmark or silently skip mandatory tests. Do not implement P3 until S01–S12 and VQL01–VQL15 pass and owner explicitly authorizes it. No remote push, release publication, production tests, destructive migration or license changes. Run actual commands and capture immutable artifacts with seed, commit, environment, exit code, results, limitations. If test fails, reproduce, minimize, classify root cause, create regression test, implement safe fix only within authorized scope and rerun. If environment/tool/feature unavailable, mark BLOCKED/NOT RUN and continue independent work. Use independent specification/reference models and external test suites, never expected values generated by the tested engine. At each milestone report evidence files, changed files, gate status, failures and next eligible action. Finish with qualification matrix and owner review checklist; do not claim enterprise readiness without independent validation.

## 12. Definition of done for initial VARF implementation
- Repository inventory and traceability matrix.
- Reproducible runner, fixture corpora, reference models, CI gates.
- Real correctness, concurrency, crash, security, fuzz, integration and performance results for supported scope.
- Machine-readable evidence and dashboard data.
- Known risks and unsupported/blocked features explicitly visible.
- Existing phase gate evidence retained; owner authorization required for P3.
