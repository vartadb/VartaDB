# VartaScript Conformance and Testing Specification

**Document:** VS-TEST-001 · **Revision:** 1.0-draft.1 · **Date:** 2026-12-16  
**Status:** PROPOSED — all test requirements below are planned/NOT RUN for VartaScript. No compiler implementation or actual test execution claimed.  
**Depends on:** VS-LANG-001 and VS-ARCH-001; PRD V6, existing VARF VF-001–032, EP03 and approved dependency scope.  
**Release profiles:** VS-CORE, VS-DB, VS-DEPLOY (EP06), VS-TRIGGER (EP04), VS-ASYNC (EP05).

## 1. Qualification contract

A conforming implementation satisfies all mandatory tests for each advertised profile and associated previous milestone regressions on an exact pinned revision/configuration. Pass for one profile is not pass for another. EP03 qualification must not imply triggers, scheduler/outbox or durable catalog deployment qualified unless separately implemented and evidenced. No full Python or SQL:2023 conformance claimed. Preserve SQLC01 = UNRESOLVED_NORMATIVE_ACCESS and Independent Human Reviewer = PENDING until actual resolution. Preserve accepted M15, M14, TD02 and later TD03 baseline, immutable v0.2.0-alpha.1 and workspace development version. Do not loosen pre-existing gates.

Status vocabulary: NOT_RUN, PASS, FAIL, BLOCKED, CANCELLED, UNSUPPORTED_APPROVED_SCOPE, NOT_APPLICABLE (explicit scoped reason). An unsupported feature is not a passed test. A safety rejection test passes only if expected diagnostic and no effect are verified. Compilation alone does not prove fuzz/runtime coverage. All failures retained with exact logs and regression fixtures; no blanket error reclassification, skipped mandatory cases, masking via pipe, or treating process success as correctness proof.

## 2. Traceability and test inventory

Identifiers VST-* are proposed VartaScript-specific cases under VS20, supplemental to existing VARF IDs. Do not renumber VF-001–032. Each case gets executable fixture, seed or deterministic schedule, expected typed result / diagnostic, actual result and digest. All cases planned until run. Multiple assertions per case allowed; report exact counts rather than claim one row = one executed test.

| ID | Profile / requirement | Mandatory acceptance |
|---|---|---|
| VST-L01 | CORE VS01 lexer | UTF-8/CRLF normalization; offsets correct; invalid byte/escape fails |
| VST-L02 | CORE VS01 indentation | 4 spaces, nested suites, continuation and comment lines; tabs/mismatched dedent fail |
| VST-L03 | CORE VS01 numeric/string | underscores, decimal precision, delimiter escapes, malformed tokens rejected |
| VST-L04 | CORE VS01 parser | positive AST goldens for module, records, routines, locals, loops, calls, handlers |
| VST-L05 | CORE VS01 parser negative | missing colon/return type/limit, recursive malformed expressions, trailing tokens |
| VST-L06 | CORE VS01 limits | source/token/AST/depth/diagnostic cap fail bounded, no panic/stack overflow |
| VST-T01 | CORE VS02 inference | immutable let, typed var assignment, scopes, duplicate/undeclared symbol rejection |
| VST-T02 | CORE VS02 record/list | exact fields, nominal record, contextual empty list, invalid/negative index |
| VST-T03 | CORE VS02 Option | None only contextual, some/require/or_else, reject implicit arithmetic |
| VST-T04 | CORE VS03 integer | checked i64 extrema, divide zero, min/-1, remainder sign, no wrap |
| VST-T05 | CORE VS03 decimal | exact 0.1 + 0.2, precision/scale cap, explicit rounding ties both signs, no Float |
| VST-T06 | CORE VS03 expression | precedence, LTR, short circuit, Bool-only conditions, no chained comparison |
| VST-T07 | CORE VS02 date/text | typed host representations, Unicode scalar count, byte cap, invalid date/UTC binding |
| VST-C01 | CORE VS04 control | if/elif/else correct, all path returns, break/continue target loop |
| VST-C02 | CORE VS05 loops | range exclusive and bounded, while explicit positive limit and overflow failure |
| VST-C03 | CORE VS05 limits | nested loop/call fuel shared; no budget reset; cancellation safe |
| VST-C04 | CORE VS06 calls | direct/indirect recursion rejected, signature mismatches, pure call DAG |
| VST-C05 | CORE VS06 effects | infer transitive PURE/READ/WRITE; read-to-write rejected |
| VST-C06 | CORE VS10 errors | pure UserError catch only, sanitized messages; resource/host errors uncatchable |
| VST-C07 | CORE VS17 verifier | invalid slot/target/type/return/handler/query handle/loop rejected |
| VST-C08 | CORE VS17 semantics | independent reference evaluator vs PIR execution for same bounded pure program |
| VST-Q01 | DB VS07 SQL | typed static SELECT/CRUD, exact parameters, correct affected count |
| VST-Q02 | DB VS08 VartaQL | pinned v0.4 fixtures; typed read/mutation and SQL parity on same data |
| VST-Q03 | DB VS07/08 injection | values resembling query syntax never alter AST; identifiers/dynamic queries rejected |
| VST-Q04 | DB VS07 projection | type/nullability/Option; ambiguous missing rejected; no unsafe coercion |
| VST-Q05 | DB VS06/07 effects | reject DDL, multiple statements, admin commands, branch/txn control through both dialects |
| VST-Q06 | DB VS14 materialization | rows/bytes caps during conversion; no silent truncation or unbounded copy |
| VST-Q07 | DB VS07/13 cache | stale schema/policy/catalog change rebind or fail before side effect |
| VST-X01 | DB VS09 commit | successful standalone write; managed result provisional; read own staged writes |
| VST-X02 | DB VS09 atomicity | error after first UPDATE rolls back all effects including CDC |
| VST-X03 | DB VS09 isolation | deterministic concurrent SSI write-skew and phantom; 40001 and whole-invocation retry |
| VST-X04 | DB VS09 constraints | FK/UNIQUE/CHECK rejected atomically; old value preserved |
| VST-X05 | DB VS16 rules | TD02 rule violation; automatic SSI where supported; explicit SI fails closed |
| VST-X06 | DB VS16 guarded writes | no path through script bypasses guard/contract requirements |
| VST-X07 | DB VS09/16 branches | main/sibling/nested isolation, branch quota, historical read-only, CDC watermark accounting |
| VST-X08 | DB VS09 recovery | crash before durability/after commit-before-response, no lost/duplicate effect |
| VST-X09 | DB VS09 idempotency | same key/payload/version returns prior outcome when supported, mismatch rejects; restart |
| VST-X10 | DB VS16 undo | authorized TD03 compensation of script-generated commit if in approved scope; rules and audit preserved |
| VST-S01 | DB VS13 RBAC | deploy/call permissions separated from underlying READ/WRITE; no definer elevation |
| VST-S02 | DB VS13 tenant | cross-tenant/db/branch capability/argument/query attempt denied |
| VST-S03 | DB VS13 masking | row/field policy, joins/aliases/subqueries, aggregate/predicate leakage; redacted errors |
| VST-S04 | DB VS13 revocation | deterministic barrier between invoke/query/commit; existing security contract enforced |
| VST-S05 | ALL VS13 sandbox | filesystem/network/shell/eval/import/FFI/clock/random unsupported; no ambient identity |
| VST-S06 | ALL VS14 quotas | per-invocation + aggregate memory, compiler and execution caps; nested host materialization charged |
| VST-S07 | DB VS14 cancellation | cancel during CPU loop, query wait, commit; durable completion not misreported as rollback |
| VST-S08 | DB VS13 audit/CDC | sanitized metadata; no aborted events; durable chain recovery and main-only CDC |
| VST-D01 | DEPLOY VS12 activation | deploy immutable version, authorize execute, atomic activation and rollback pointer |
| VST-D02 | DEPLOY VS12 dependencies | invalid schema/record/call dependency, cycles, version conflict fail closed |
| VST-D03 | DEPLOY VS19 format | encrypted checkpoint/backup/reopen restores metadata/grants; corruption fail closed |
| VST-D04 | DEPLOY VS19 replay | WAL recovery restores committed effects without reexecuting code |
| VST-D05 | DEPLOY VS19 upgrade | source/ABI compatibility, older format, unsupported language/profile explicitly rejected |
| VST-D06 | DEPLOY VS12 concurrency | simultaneous activation/invocation pins source version, revocations respected |
| VST-E01 | TRIGGER VS11 | deterministic BEFORE/AFTER row order and atomic rollback |
| VST-E02 | TRIGGER VS11 | recursion/cycle/row budget and caller policy; no replay reexecution |
| VST-E03 | ASYNC VS15 | transactional outbox only on commit, lease fencing, restart, retry/dead-letter |
| VST-E04 | ASYNC VS15 | duplicate delivery/reconciliation, no claim exactly-once external effects |
| VST-O01 | ALL VS18 diagnostics | stable code and source location; no sensitive data, bounded diagnostics |
| VST-O02 | ALL VS18 metrics | bounded telemetry labels, fuel/row/byte and outcome counters reconcile |
| VST-O03 | ALL VS19 capabilities | version negotiation; reject unsupported scripts/profile before effects |
| VST-O04 | ALL VS20 regression | full engine, M14/M15/TD02/TD03 qualified scope, SDK and Studio compatibility |
| VST-O05 | ALL VS20 performance/soak | profiles below, exact environment/config and raw artifacts |
| VST-O06 | ALL VS20 release safety | no test-only hooks in public release, audit/deny, governance, artifacts verified |

VST-X09 must be a required gate if advertising retry-safe standalone writes; if durable request/outcome contract unavailable, disable such automatic retry and document scope limitation. VST-X10 must wait for accepted TD03 (currently in local qualification on `p3/td03-vartaundo` `ede2a10`, not yet owner-accepted on `phase-3-dev`) and approved integration scope; no claim of undo support until tested. VS-DEPLOY/VS-TRIGGER/VS-ASYNC tests remain deferred (not counted in EP03 pass rate) until each corresponding milestone authorized. `VF-001..032` IDs are preserved without renumbering; all `62` `VST-*` groups map as subordinate suites under `VF-001..032` (see [VARTASCRIPT_TRACEABILITY_AND_VARF_PLAN.md](../p3/VARTASCRIPT_TRACEABILITY_AND_VARF_PLAN.md)). If a gated feature is exposed remotely prematurely, that is a defect, not an exclusion.

## 3. Concrete golden fixtures

Use exact syntax from language spec. Store fixtures in proposed tests/fixtures/vartascript/{positive,negative,query,security,recovery}. Test scripts need no actual Python interpreter; `.vts` extension. Proposed manifest fields: case_id, language_version, profile, source_path, source_sha256, input_typed_json, expected typed value/error class, expected effects, expected commit/CDC/audit counters, fixture schema/seed, dependency revisions. Source fixtures are proposals, not executed.

### G01: pure arithmetic (VST-T04/T05)

```python
module arithmetic

def exact() -> Decimal:
    return 0.1 + 0.2

def half_even() -> Decimal:
    return decimal.divide(1.00, 8.00, 2, "HALF_EVEN")
```

Expected exact Decimal 0.3; second 0.12. Also test -1.00/8.00 -> -0.12 HALF_EVEN, HALF_UP -> -0.13. Test signed boundary and overflow (9223372036854775807 + 1). No wrap or Float. If shared decimal range differs, record architecture decision; not a silent coercion.

### G02: bounded loops (VST-C02/C03)

```python
module looping

def count(n: Int) -> Int:
    var i = 0
    while i < n limit 3:
        i = i + 1
    return i
```

count(3) returns 3; count(4) fails with noncatchable resource limit; count(0) returns 0. Add nested calls/loops with artificially low shared fuel (test-only configuration) proving no reset. A missing limit is compile failure.

### G03: effect rejection (VST-C05)

```python
module violation

procedure change() -> Int write:
    return sql.exec("DELETE FROM accounts WHERE id = :id", {id: 1})

def bad() -> Int:
    return change()
```

Compiler rejects transitive WRITE from PURE, before query or mutation. Query deployment might require fixture schema; failure must be specifically effect diagnostic, not missing table.

### G04: pure error recovery (VST-C06)

```python
module handling

def require_positive(n: Int) -> Int:
    if n <= 0:
        raise error("BAD_NUMBER", "Invalid number")
    return n

def checked(n: Int) -> Int:
    try:
        return require_positive(n)
    except UserError as e:
        return 0
```

checked(-1) returns 0; checked(4) returns 4. Similar handler does not catch arithmetic overflow, cancellation or resource failure. Handler in READ/WRITE routine is compile rejection.

### G05: parameter binding (VST-Q03)

```python
module search

record Match:
    id: Int

def lookup(name: Text) -> List[Match] read:
    return sql.query[Match](
        "SELECT id FROM users WHERE name = :name",
        {name: name}
    )
```

Fixture users with a normal name and a name containing quote, SQL metacharacters and comment characters. Exact match only; no extra records, no side effects. Missing binding, duplicate key, extra key, dynamic template, DDL and multi-statements rejected. Verify bound parameter semantics approved by dialect addendum; no string substitution. VartaQL equivalent generated using verified pinned source fixtures rather than invented method names.

### G06: atomic transfer (VST-X02/X04/X05)

Use transfer example from VS-LANG-001. Fixture source account 1=100.00, destination 2=50.00; active nonnegative and total rules. transfer(1,2,10.00) -> 90.00/60.00; absent destination 99 -> abort, both initial balances preserved; amount <=0 or same account -> user error; insufficient funds -> abort. Test competing debit under SSI, one conflicting outcome allowed but no negative balance. Inject failure after first mutation, before WAL durability, and after durable commit before response. Assert actual committed data, audit outcomes and CDC events; no duplicate compensation on retry. Permission and rule rejection must be indistinguishable from masked-data inference to unauthorized callers per engine policy.

## 4. Test architecture

| Layer | Harness | Evidence |
|---|---|---|
| Lex/parse | Rust unit/integration tests; source/AST golden files | normalized tokens, spans, negative diagnostics |
| Type/PIR | compiler golden + verifier negative fixtures | type/effect graph, verified blocks and expected error class |
| Pure runtime | independent small reference evaluator (not same PIR) + proptest | expected values/errors, generated seed and minimized counterexample |
| DB bridge | actual isolated in-process / live engine | SQL & VartaQL parity, typed mapping, query/transaction counters |
| Security | real users/tenants/databases/branches with masks and revocation barriers | zero policy bypass, redacted output, no side effect |
| Concurrency | deterministic schedule/barriers, Hermitage and Official Elle as applicable | history files, real analyzer output, invariant checks |
| Durability | encrypted disk failpoints, checkpoint/WAL/backup/reopen | pre/post checksums, commit seq, audit/CDC recovery |
| Ecosystem | pinned Rust/Python/TS/Go/Java/PHP and Studio when relevant | baseline regression plus approved VartaScript contract only |
| Long workloads | controlled dedicated runners | time windows, resource bounds, raw machine metrics, recovery |

Reference evaluator must be independently implemented with small explicit mathematical checked semantics; Python may be used as test oracle for integers/decimal with explicit i64/precision/rounding rules, not unmodified Python dynamic semantics and never production runtime. SQL reference tests compare compatible scoped behavior to independent approved fixtures/SQLite/PostgreSQL; classify engine/dialect differences and test setup errors, not blanket INVALID_QUERY skip. Use true runtime error assertions, not compiler result substitute. Proptest minimum proposed 1,024 cases per generator with seed capture; generated programs bounded by grammar and size. Metamorphic checks: pure repeated calls same result; whitespace/comment normalization preserves meaning; optional optimization on/off equivalence; matching SQL/VartaQL typed query equivalence for supported subset.

## 5. Fuzzing qualification

Retain 10 previously reported mandatory targets (vql_parser, sql_parser, expr_eval, protocol_decode, wal_storage_decode, audit_segment_decode, cdc_segment_decode, cdc_offsets_decode, checkpoint_branch_decode, branch_storage_op_decode), verify actual current inventory and retain any later approved targets. Add proposed targets:
- script_lexer_parser: arbitrary bytes UTF-8 and malformed indentation, nesting, strings.
- script_type_pir_verify: malformed bounded AST/PIR graphs, types, handles, loops, exception regions, dependency descriptors.
- script_pure_eval: bounded generated valid and malformed typed programs; no network/production host; checked arithmetic and termination.
- script_query_bind: static template/parameter bridge, malformed bindings/context/version; never executes mutations against real data.
- script_catalog_decode only if VS-DEPLOY persistent format added; corruption and unknown version mapping.

Use pinned GNU nightly target x86_64-unknown-linux-gnu and cargo-fuzz, explicit fuzz workspace/target, ASan, strict pipefail, bounded corpus/time/RSS, fail-closed artifact manifests. Local cargo check is not execution. Proposed minimum 900s per target; store iterations, cov/ft, final corpus size, seed, toolchain, flags, crashes/timeouts and minimized reproducer. No unresolved crash, sanitizer error, panic, unbounded resource counterexample or confirmed invariant failure. Fuzz coverage is empirical, not proof of absence of bugs. Corpus contains synthetic-only inputs, no production secrets. Re-run impacted target on exact fixed revision; source equivalence explained for unaffected suites.

## 6. Controlled benchmarks

No performance claim until actual data. Use --release, fixed seed, compiler flags, same ABI, same host/OS/CPU/RAM/disk mode/encryption/audit/CDC settings. Compare pure interpreter vs independent baseline and direct SQL/VartaQL versus equivalent VartaScript invocation on the same engine candidate. Do not compare to historical YCSB-B as equivalent workload. Keep zero-rule vs active-rule, SI vs SSI separate when legal; do not use SI for governed writes that require Serializable.

| Profile | Workload | Metrics |
|---|---|---|
| P1 Cold compile | 1k/16k/128k source bytes and realistic routines | compile p50/p95/p99, AST/PIR size, memory peak |
| P2 Warm pure | arithmetic loop, typed list, conditional, function calls | ops/s, p50/p95/p99, fuel, allocations |
| P3 Read bridge | indexed point, range, bounded 10/100/1000 result rows | overhead vs direct SQL/VartaQL, projection bytes |
| P4 Write bridge | 1/10/100 rows, 0/1/3 active rules, encrypted disk and memory separately | committed TPS, aborts/retries, latency, RSS, fsync, storage growth |
| P5 Concurrency | 1/4/8/16 workers, disjoint keys vs hotspots, default budgets | throughput, fairness per time window, errors/limits, p99.9 |
| P6 Cache/metadata | cold/warm module calls, activation/invalidation when supported | cache hits, evictions, bound memory and stale rejection |
| P7 Recovery | checkpoint/reopen after workload, fault cases | restore latency, data/audit/CDC consistency |

3 repetitions per practical comparable profile; 60s warmup + 300s steady measurement for representative P3/P4/P5; short microbench separately labeled. Use bounded reservoir or histogram rather than retaining every latency. Report attempted/logical/committed operations separately, percentile units and sampling method, CPU/RSS current and peak, VM live bytes, errors, query costs and durability. Compare with same configuration and variance; no regression threshold inferred from one short run.

Proposed owner thresholds for discussion (not established PRD requirements): warm indexed point overhead <=20% versus equivalent same-framework direct query; no material unexplained regression in pure engine baseline; bounded-memory counters obey configured limits; zero unexpected errors/duplicate effects/invariant violations. If target missed, preserve actual results, investigate or obtain explicit owner acceptance; do not silently lower threshold. Measure p99 and p99.9 separately; agree workload, runner and numeric target before classifying performance PASS.

## 7. Soak and resource exhaustion

Profile A: at least 3,600s full-engine encrypted durable disk, audit/CDC durable segments, mixed read/write bounded scripts, active rules, contention and disjoint workload, GC, branch rotation if included, module cache/invalidation if deployment included. Capture 60s windows: attempted/logical/committed/aborted terminal outcomes, rejections by exact class, retries, active transactions/pins, module cache/live VM bytes/RSS/CPU, disk/WAL, audit/CDC stats, per-worker progress, p50/p95/p99/p99.9 and cancellation. All windows present; no silent memory growth beyond configured VM/cache accounting; investigate RSS slope separately (allocator/engine). No unexpected errors, no duplicate effects, no invariant violation. Post-soak authenticated fresh session checkpoint/shutdown/encrypted reopen with key handling, verify row results, constraints, audit chain, CDC and idempotency/outcome records. Process exit 0 and validated manifest.

Profile B: deliberate source/parse/depth/fuel/list/result/VM bytes/query/execution/transaction/branch quota exhaustion; expired sessions and policy revocation; safe abort and recovery. Assert only intended rejections, no side effects; other ResourceLimit errors remain unexpected. Use isolated fixtures and explicit caps; do not inflate production limits merely to pass. Preserve failed historical evidence. Reconcile counts: actual attempts = all mutually exclusive terminal categories; retries separate logical ops; audit/CDC global sequence watermarks not event count. Avoid classifying expected concurrency conflict as unexpected, but high abort rates still measured and diagnosed; balanced totals not proof of starvation freedom. 24h enterprise and 72h FMC soaks future approved profiles, not substitute or implied completed by EP03.

## 8. CI, VARF and reproducibility

Proposed suite names script-core, script-db, script-security, script-recovery, script-fuzz, script-perf, script-soak, registered in VARF only after review; keep existing VF IDs and runner guarantees. Use test-only local isolated DB/loopback, temporary directories, production-target rejection, no external network in pure tests. CI matrix Linux/macOS/Windows: cargo fmt --all -- --check, cargo clippy --workspace --all-targets --all-features -- -D warnings, workspace tests all-features/no-default-features, release build, cargo-deny/audit, governance. Native macOS evidence can supplement but not relabel cancelled hosted job. Long workloads manual/scheduled qualification workflows per existing policy; CI-only main workflow change requires explicit owner authorization, never merge production candidate for dispatch convenience.

Capture exact engine/connector/studio SHA, dirty state/source-tree hash, lockfiles/build artifacts digests, toolchain/OS/CPU/RAM/disk/limits, compiler ABI/source language version, fixture hash, seed, command and flags, started/ended/duration, exit code, counts/status per case, artifact path/hash. Use actual VARF run_manifest.json schema; attach supplemental script profile metadata as approved extension, not silently incompatible schema. Verify manifest via existing runner, retain raw logs and counterexamples. Self-test canaries: failed command, timeout, pipefail, empty artifact, skipped mandatory case, corrupt hash, negative fixture unexpectedly succeeds, no runtime fuzz executions despite compile success, profile mismatch. Canaries must fail closed in qualification pipeline. Retain actual PASS/FAIL/BLOCKED/NOT_RUN/CANCELLED. All mandatory evidence tied to frozen candidate or precise source/lockfile/toolchain equivalence.

## 9. Exit gates

| Gate | Required evidence | Decision |
|---|---|---|
| VARTASCRIPT_ARCHITECTURE_APPROVAL_GATE | accepted language/architecture/testing specs, ADR and exact baseline, owner scope/caps | stop for approval |
| EP03-A | grammar/lexer tests, negative/resource cases and initial fuzz | owner review before broader implementation |
| EP03-B | typed compiler/PIR pure conformance, property/fuzz/budget tests | no DB writes |
| EP03-C | static SQL/VartaQL read bridge, policy/masking/cache tests | no write procedures until approved |
| EP03-D | atomic write integration, SSI/constraints/rules/guard tests, failure recovery | local implementation gate |
| EP03_FINAL_QUALIFICATION_GATE | all applicable mandatory VST, prior regressions, multi-OS CI, fuzz, benchmarks, 60m soak, VARF, interface scope | frozen manifest + reviewer/owner decision |
| EP06/EP04/EP05 | own ADRs and qualification | separately gated |

A development qualification is not an enterprise production or stable release certification. Independent human reviewer remains pending per governance. No main production merge, release tag, packages or future milestones without explicit scope approval.

## 10. Antigravity handoff prompt

MODE: PLAN_AND_DRAFT — EP03 architecture preparation only.

Read the three supplied VartaScript documents as PROPOSED specifications. Inspect the current repository PRD V6, approved ADR inventory, M14/M15/TD02/TD03 qualification baseline, actual SQL/VartaQL grammars, varta-types Decimal/date/timestamp representation, varta-ir, transaction and security commit paths, VARF, current branch and dependency locks. Check every proposed interface and syntax against actual implementation and report contradictions without silently changing scope.

Create an isolated documentation-only branch p3/ep03-vartascript-spec from approved base (or report authorization needed). Assign available ADR number. Produce EP03 architecture approval package: grammar review, type/effect contracts, static query template/placeholder decision, exact crate/DAG proposal, single transaction/security model, budget decision, proposed test matrix mapping VS01–20/VST to PRD and VARF, rollout and rollback, risk register and approved scope options. Include baseline SHAs and exact documentation-only diff; preserve immutable release, SQLC01, KL-02, independent reviewer and open TD03 gate. Do not implement production compiler/runtime, do not add dependencies, do not amend later milestones, do not merge main or tag/publish. Stop at VARTASCRIPT_ARCHITECTURE_APPROVAL_GATE requesting explicit owner approval.

Following approval, implement only the specifically authorized EP03 substage and stop at its qualification gate. Preserve all prior failures and report raw evidence; no feature or compliance claim without tests. No automatic deployment of proposed syntax or EP04/EP05/EP06 functionality.

## 11. Known open decisions

Actual Decimal capacity, UTC/date representation, parameter token convention and safe plan binding interface must be verified in repository. Invocation interface, persistence lifecycle dependency on EP06, aggregate quota and performance thresholds require owner approval. Existing TD03 final acceptance must be confirmed. Draft test matrix is not independently audited, executed or a substitute for official PRD/VARF. All new tests NOT_RUN.
