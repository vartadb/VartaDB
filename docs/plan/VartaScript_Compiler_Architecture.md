# VartaScript Compiler Architecture

**Document:** VS-ARCH-001 · **Revision:** 1.0-draft.1 · **Date:** 2026-12-16  
**Status:** PROPOSED architecture approval package for EP03; assigned ADR: [`docs/adr/0022-ep03-vartascript-compiler-and-runtime.md`](../adr/0022-ep03-vartascript-compiler-and-runtime.md) (“EP03: VartaScript Typed Procedural Compiler and Bounded Runtime”).  
**Implementation:** safe Rust, single VartaDB engine.  
**Companions:** VartaScript_Language_Specification_V1.md (normative proposed language); VartaScript_Conformance_and_Testing_Specification.md.

## 1. Objective and decision

Build a compact statically typed procedural compiler with a bounded interpreter first. Compile VartaScript source into a verified typed procedural intermediate representation (PIR) with explicit control flow and effects. Execute the PIR in a Rust interpreter with explicit frames, cooperative deadlines and host call budgets. Every SQL/VartaQL statement lowers into the existing shared query IR and goes through the existing policy-aware query/transaction engine. PIR is control-flow representation, not a second database IR.

Bytecode is a future performance option, not mandatory in first implementation. No JIT, CPython, LLVM or WebAssembly runtime dependency in initial EP03. No unsafe code in VartaDB-owned crates. Dependency audits and actual target support are required; Rust implementation does not imply all dependencies are memory-safe or that no database correctness defect can occur.

| Alternative | Trade-off | Decision |
|---|---|---|
| Embed Python | Python package ecosystem; dynamic typing, runtime and unrestricted host concerns | Reject initial EP03 |
| Translate source into SQL/PL/SQL | Reuses existing SQL but loses procedural/effect semantics and introduces dialect dependency | Reject |
| AST interpreter | Fast prototype; harder explicit control-flow and verification | Prototype only |
| Typed PIR + interpreter | Auditable, explicit types/effects, deterministic limits; reasonable development cost | Adopt |
| Bytecode VM | Compact execution and dispatch efficiency; adds verifier/format complexity | After measured need |
| Native/JIT code | Potential throughput; complexity, portability and sandboxing risks | Deferred ADR |

## 2. Baseline governance and scope

Reconciled against `phase-3-dev` (`fc7197b`, `0.2.0-dev` workspace, immutable `v0.2.0-alpha.1` preserved): M15 SSI (`cab81fe`), M14 temporal/CoW branching (`310b1fb`), and TD02 VartaRules (`40bcb8e`) are `OWNER_APPROVED` for Phase 3 development; TD03 VartaUndo is in local qualification on `p3/td03-vartaundo` (`ede2a10`) and remains gated on owner acceptance. `SQLC01` (`UNRESOLVED_NORMATIVE_ACCESS`) and `Independent Human Reviewer` (`PENDING`) are preserved. All 14 existing workspace crates (`varta-types`..`varta-cli`) enforce `#![forbid(unsafe_code)]`, and `scripts/validate_governance.py --ci` enforces acyclic crate dependencies.

EP03-A/B can be prepared without distributed production code. EP03-C/D require accepted local engine transaction and security paths plus approved dialect binder and type mapping. EP06 persistent object deployment, EP04 row triggers and EP05 outbox/scheduler separately gated. M16 distributed semantics do not follow from local interpreter correctness; later ADR must revalidate budgets, placement, retries and transactional effects across nodes. If owner changes wave order, revise plan before implementation.

## 3. System diagram

```mermaid
flowchart TD
  S[VartaScript source + language version] --> L[Bounded lexer + parser]
  L --> A[AST + source spans]
  A --> R[Name resolution + types + effect analysis]
  R --> B[Bind static SQL/VartaQL templates]
  B --> Q[Existing query frontends and shared varta-ir]
  R --> P[Lower to typed procedural IR]
  Q --> P
  P --> V[PIR verifier + dependency manifest]
  V --> C[Versioned verified module cache]
  C --> I[Budgeted Rust interpreter]
  I --> H[Restricted host query adapter]
  H --> E[Existing policy-aware planner/executor]
  E --> T[Existing session and transaction coordinator]
  T --> W[VartaRules + constraints + SSI + durability]
  W --> D[Storage / Audit / CDC]
  I --> O[Typed result or sanitized error]
  T --> O
```

Flow separation: compile/build has no data mutations. Host invocation resolves current identity, module version and effect permission before runtime. SQL/VartaQL data access always uses engine query paths with explicit transaction identity. For standalone write invocation, successful external result is finalized only after durable commit as configured. Managed transaction return is provisional. No commit initiated by the interpreter.

## 4. Proposed component map

Validate crate dependency direction against workspace graph. Avoid cycle from varta-query/core back to compiler. Names below are suggestions, not approved additions.

| Component | Responsibility | Dependencies / direction |
|---|---|---|
| varta-script crate (proposed) | lexer/parser, AST, type/effect checker, PIR, interpreter, limits, diagnostics | varta-types, small interfaces; no varta-core or direct storage |
| compile binder adapter | static query parsing/parameter/type contract and existing query IR handles | varta-core composition or designated layer; existing varta-sql/varta-vql/varta-ir |
| runtime host adapter | verified module invocation using existing session, transaction, policy and planner | varta-core; implements narrow script-host traits |
| catalog adapter | versioned code objects + grants + dependencies | varta-catalog, approved EP06 integration |
| storage adapter | metadata activation/checkpoint/backup/replay | existing journal/catalog pattern; no direct interpreter storage accesses |
| protocol/client adapters | capability negotiation and authorized invocation if owner approves | varta-protocol/server/client; no implicit new endpoint |
| CLI/Studio adapters | syntax lint, autocomplete, safe diff, diagnostics if approved | varta-cli and VartaDB-Studio; no production editing before lifecycle approved |
| VARF | deterministic manifests, fuzz/soak/bench qualification | tools/varf only, not engine control plane |

Enforce `#![forbid(unsafe_code)]` in new Rust crates. No hidden shell, environment, subprocess, filesystem, network or raw engine transaction pointer exposed to language. Prefer existing dependencies and audit any new parser/decimal crate (license, advisories, maintenance, MSRV, feature flags). Default no runtime plugins.

## 5. Compiler phases and contracts

### 5.1 Source loading and lexical analysis

Accept UTF-8 bytes with max size before allocation. Normalize line endings, preserve source offset mapping. Lexer validates ASCII identifiers, numeric and string tokens, four-space indentation, balanced delimiters, escapes; no recursive unbounded lexing. Token cap and string literal bytes enforced. Error offset must be valid UTF-8 boundary or safe byte-only location. Bounded error count (proposed 32) prevents diagnostic amplification. No execution from invalid source.

### 5.2 Parser/AST

Pratt or precedence-climbing expression parser with explicit depth guard; statements/declarations via recursive descent or iterative equivalent. Use immutable typed arena/indexed AST objects with span IDs; checked indices and node count. No unrestricted recursive destructors on attacker-controlled depth. Grammar from VS-LANG-001; no alternate unversioned syntax. Parser rejects use of reserved identifiers, missing limit clauses, undeclared syntax and malformed indentation. Golden snapshots and negative grammar canaries required.

### 5.3 Name resolution and type checking

Collect module/record/routine signatures before bodies, detect duplicates. Resolve field selection, locals, immutable bindings, loop scopes, qualified approved catalog references. Definite initialization and all-path return analysis; reject record/type cycles that would cause unbounded representation. Infer local initializer only, no broad generic inference. Query projection nullability/type descriptor from existing binder: validate exact nominal record mapping and Option field requirements; unknown nullability treated as nullable. Types not representable by shared engine rejected before live access. Decimal uses checked base-10 operations, no float fallback; record actual type compatibility in ADR.

### 5.4 Effect analysis and call DAG

Annotate each routine and intrinsic with PURE, READ or WRITE. Compute transitive joins along call graph. Reject recursion and understated effects before lowering. Reject DDL, transaction control, multi-statements, admin/branch/undo operations through embedded text regardless of spelling or alias. Typed query AST determines effect, not first keyword. UserError catch permitted only in PURE routines. All runtime failures from engine remain noncatchable as language spec demands. No exception bypass of commit validation.

### 5.5 Shared query binding

Compile static query template with approved frontend; treat named tokens according to dialect lexer, never replace strings via text templating. Parameter binding list validates exact names and type descriptors. A query descriptor contains dialect/language version, stable template hash, bound IR or stable IR handle, schema/policy/catalog dependency tokens, typed parameter and result projections, effect, budget envelope. Query handles cannot be constructed/mutated by scripts. When catalog/policy generation changes, rebind under current context or reject stale/incompatible plan. Compiler may not prefetch rows using owner privileges. Host checks current caller permissions on execution; query runtime remains authoritative for masking/limits. Unknown capability fails closed.

### 5.6 PIR lowering and verification

PIR uses typed slots and explicit basic blocks, terminators and structured exception edges. It is not persisted directly in initial implementation. Hypothetical Rust-level model:

```rust
// Illustrative only: type names are not existing implementation.
enum Effect { Pure, Read, Write }
struct Routine {
    signature: Signature,
    declared_effect: Effect,
    slots: Vec<TypeId>,
    blocks: Vec<Block>,
}
enum Op {
    Const { dst: Slot, value: ConstId },
    Copy { dst: Slot, src: Slot },
    CheckedBin { dst: Slot, op: BinOp, lhs: Slot, rhs: Slot },
    MakeRecord { dst: Slot, fields: Vec<Slot> },
    Call { dst: Option<Slot>, routine: RoutineId, args: Vec<Slot> },
    Query { dst: Slot, handle: QueryId, bindings: Vec<Slot> },
    FuelCheck,
    LoopTick { loop_id: LoopId },
}
enum Term {
    Jump(BlockId),
    Branch { cond: Slot, yes: BlockId, no: BlockId },
    Return(Option<Slot>),
    Raise(UserErrorId),
}
```

Also lower checked index/Option/list/intrinsics with equivalent typed ops; error handlers encoded as verified pure-region metadata. All blocks terminate. Verifier checks block target range, slot/type validity, definite initialization across predecessor edges, routine/constant/query handle validity, effect lattice, correct exception regions, return type and reachable loops budget edges. Runtime charges fuel for **all** operations/terminators whether or not FuelCheck is optimized. No optimization can remove LoopTick semantics or deadline checks. Verifier rejects unknown opcode/profile/version. Initially only in-process compiler-created IR may execute; no public serialized IR upload. Debug/fuzz verifier independently handles malformed structures with bounded memory.

### 5.7 Optimization

Conservative constant folding only using same checked arithmetic and error semantics; do not turn runtime failure into silently different value. Preserve short-circuit and effect ordering. No elimination or duplication of queries, policy checks or audit-bearing operations. No cross-transaction plan reuse absent dependency/context validation. Use query optimizer already in varta-query rather than optimizing SQL inside script compiler. Interpreter equivalence test before/after any optimization.

## 6. Runtime and host adapter

Use iterative stack/frame machine; bounded slot arrays, no recursion through host callback. Typed values immutable except declared variable slots; references/Arc may share objects but retention and allocator metadata must be accounted with explicit ownership rules. No Rust GC runtime; normal ownership/reference counts are separate from VartaDB MVCC historical-version reclamation. Track per-invocation live values, peak allocation, nested frames, host-return materialization, allocations pending release. Checked size arithmetic and fallible bounded reservation where available. OS RSS and allocator retention are measured separately from semantic budget.

Illustrative interface contract (not existing API):

```rust
trait ScriptHost {
    fn execute_bound(
        &mut self,
        query: QueryHandle,
        params: BoundValues,
        budget: &mut Budget,
    ) -> Result<QueryResult, HostError>;
    fn check_cancelled(&self) -> Result<(), HostError>;
}
```

Actual async/sync boundary follows existing engine. Interpreter MUST NOT call block_on recursively or block async runtime workers indefinitely; use bounded blocking workers for CPU work and existing asynchronous orchestration if required. No await external service while coordinator lock held. A suspended script retains only managed frame/context with transaction lifetime and cancellation tracked. No per-script worker thread without pool cap. Host cannot return unbounded row list: streamed/iterator conversion within row/byte limits, cancel underlying execution on overflow. If underlying engine materializes entire results before limit enforcement, fix adapter/engine budget path or gate feature; do not claim memory bound from post-filtering.

### Invocation state machine

```mermaid
stateDiagram-v2
  [*] --> Authorize
  Authorize --> ResolvePinnedModule: allowed
  Authorize --> Rejected: denied
  ResolvePinnedModule --> Rejected: stale/invalid
  ResolvePinnedModule --> AttachTxn
  AttachTxn --> Interpret
  Interpret --> Abort: error/cancel/budget
  Interpret --> CommitGate: standalone success
  Interpret --> Provisional: managed success
  CommitGate --> Abort: SSI/rule/constraint rejection
  CommitGate --> Committed: durable success
  Abort --> Failed
  Provisional --> [*]
  Committed --> [*]
  Failed --> [*]
  Rejected --> [*]
```

Managed transaction errors mark rollback-only through approved API; no successful partial result after error. Pure invocations need not attach a data transaction if supported; still require authorization and bounds. Ensure correct commit-versus-timeout classification: after durable commit ambiguous response is recoverable outcome not rollback. Reuse proven idempotency/request registry only if contract covers script version, arguments, scope and result atomically; otherwise limit retry claims and block automatic write retries. A duplicate request with different payload/version rejected. No code executes during WAL replay; persist committed mutations and metadata, not procedural side effects.

## 7. Security, catalog and dependency lifecycle

Threat model: malicious tenant/user/source author, compromised low-privilege routine, malformed serialized metadata, replay and concurrent schema/policy changes, exhaustion, query injection, masking inference, malicious dependency. Security invoker only. Separate deploy/execute/object privileges; caller row/field permission still governs query and result. No service credential capture. Never store plaintext secret in source examples/logs. Redact query values, error messages, modules or names outside visibility. Existing permission-sensitive plan cache rules apply.

Catalog metadata proposed: database/tenant namespace, object ID, module name, immutable revision, language version, profile flags, source bytes/hash, declared/inferred effects, parameter/result types, dependency versions, compiler ABI fingerprint, activation generation, grant metadata, created/activated timestamps and audit links. Persist source + verified metadata; compile on activate/recovery or lazily before first use. Do not persist unchecked executable bytecode. Corrupt/unsupported record fails closed, explicit integrity error. Older engine unable to interpret new catalog data must reject unsupported format; never drop unknown writable metadata. Design format/version migration and rollback in EP06 ADR before shipping.

Atomic activation uses existing catalog/storage transaction mechanism, with commit audit. Concurrent calls pin exact module revision; revocation must be applied per current engine contract during data access, and before write commit if required. Define cache key including source hash, language/profile/compiler version, schema and catalog generation, dependency versions and policy/tenant/security context as appropriate. Bounded cache entries/bytes, LRU or equivalent; in-flight pin tracking with separate live memory accounting. Cache entries never authorize a caller. Drop/alter dependency handles follow existing catalog rules; invalidate or reject; no stale plan silently changes semantics. Record dependency cycles and topological restore order. Versioned metadata and grants replicated/backup according to approved lifecycle; code activation never re-executes business procedures.

## 8. Durability, audit, CDC and integration

- Reuse common transaction coordinator, FK / CHECK / UNIQUE, SSI, guarded mutations, query contracts and TD02 rule enforcement. Audit all user commit paths; no direct MVCC mutation for scripts.
- Main and branch namespace remain distinct; historical read-only; no branch merging. CDC main-only rules preserved. Global CommitSeq watermark may skip branch commits; not an event count.
- Existing audit chain records invocation context, module revision, requester, correlation ID, decision and safe stats; no raw argument/secret values. Audit fail-closed policy per existing ADR-0016; durable segments not overwritten silently. CDC event semantics follow ADR-0017. Rollback produces no committed CDC mutations. Exactly-once external delivery not promised.
- TD03 remains a separate preview/approve/execute operation; no script primitive to forge approval. Test compensation of script-generated writes *after* TD03 qualification if supported.
- EP04 trigger extension must pass explicit trigger context and bounded recursion/ordering, execute within existing transaction. No code re-run on replay. EP05 outbox/scheduler uses atomic commit and leased jobs, retries, deduplication and dead-letter; external activity through explicit gateway not ambient access.
- Distributed M16/FMC: no promise of cross-shard or strict serializable script execution from this local contract. Host must reject unsupported topology until separately qualified.

## 9. Budgets and telemetry

Proposed defaults mirror language spec: 256 KiB source, 50k AST nodes, 128 parse depth, 32 call depth, 10k max per loop/list, 1M fuel, 16 MiB live VM values, 1k result rows, 4 MiB result bytes, 100 query calls, 5s deadline. Add compiler time budget and aggregate concurrent compilation/execution caps per tenant and process (owner sizing decision); budget must survive nested calls and retries; no reset inside routine. Effective minimum of applicable policies. Query engine budget for scan/write/sort/spill separate. Budget failure noncatchable, marks transaction rollback-only and emits sanitized code. Release test override hooks forbidden from production reachable interfaces; prefer cfg(test) or dedicated test-only feature with release audit.

Structured metrics: compile latency (cold/warm), cache hit/miss/evictions/live bytes, invocation counts by sanitized effect/result, steps/fuel, query calls/rows/bytes, aborted/committed/provisional outcomes, rule/SSI conflicts, cancellation/limit counts, p50/p95/p99/p99.9, CPU/RSS, allocator/live bytes, durability mode, checkpoint/recovery. No unbounded per-invocation logs or cardinality (do not label by user/input/request ID). Export through existing authorized telemetry only; no new public endpoint without owner approval.

## 10. Source layout and milestones (proposed)

| Task | Scope | Exit evidence |
|---|---|---|
| EP03-A | ADR, grammar, dependency map, lexical parser and golden fixtures | VS01, negative suite, bounded parser, docs |
| EP03-B | Type/effect system, PIR verifier, pure interpreter + limits | VS02–06/10/14/17, differential/property/fuzz |
| EP03-C | Static query adapters and typed projection, read-only integration | VS07/08/13, RBAC/tenant/masking, schema invalidation |
| EP03-D | Write procedure transaction path, SSI, rule/guard/constraint hooks | VS09/16, atomicity, fault injection, durability, performance |
| EP03-E | Full qualification, ecosystem compatibility, docs | VS18–20, VARF manifests, multi-OS, 60-min soak |
| EP06 integration | Catalog activation/grants/versioning, format migration | Separate authorization; must precede production persistent exposure |
| EP04/EP05 | Trigger and scheduler/outbox | Separate architecture and qualification |

Branch proposal: p3/ep03-vartascript-spec (docs only), p3/ep03-a-parser, p3/ep03-b-runtime, p3/ep03-c-query, p3/ep03-d-write; integrate into phase-3-dev only after required antecedent milestones and owner authorization. Feature branches use exact accepted baseline and no change to main/tag. Keep M16 etc independent. No automatic version bump. Existing Rust workspace dependency policy and current crate inventory must be reconciled before adding crate.

## 11. Rollout and rollback

Stage 0 grammar proposal and test design; stage 1 pure compile/eval harness not exposed remotely; stage 2 local read-only prototype with explicit opt-in; stage 3 write procedure controlled validation; stage 4 catalog and authorized interface integration only after EP06 decision; stage 5 developer preview feature disabled by default until evidence and owner acceptance. No stable/enterprise claim until human review. Rollback disables capability, rejects new invocations, drains/cancels outstanding work safely, rolls activation pointer back only to compatible source/catalog version. Already committed business writes remain; no destructive history rewrite. Upgrade/downgrade with new metadata requires tested version compatibility, backup and restoration; avoid unsafe old binary opening new format. In-memory compiler cache invalidation harmless but never reset durable approval/idempotency state.

## 12. Approval checklist

- Confirm actual source and baseline parity against latest phase-3-dev.
- Approve ADR number and staged EP03-A through E.
- Approve initial syntax, type mapping, effect and error contracts.
- Approve deployment boundary / EP06 handoff and interface choices (Rust API first vs SQL/CLI/SDK).
- Approve budgets, CI/fuzz/benchmark compute, reviewer and security threat model.
- Approve only explicitly scoped implementation; remaining independent normative SQL and enterprise review blockers preserved.

Stop at VARTASCRIPT_ARCHITECTURE_APPROVAL_GATE. This package is design, not production implementation. The detailed qualification register is in companion testing spec.
