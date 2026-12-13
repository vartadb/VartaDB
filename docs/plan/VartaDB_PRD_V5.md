# VartaDB — Product Requirements & Engineering Specification

**Version:** 1.6 | **Date:** 2026-12-10 | **Status:** Current product specification; advanced roadmap approved for planning, implementation gated  
**Audience:** Codex, Antigravity, engineering agents, maintainers  
**Canonical branding:** VartaDB; executable `vartadb`; query language VartaQL (Varta Query Language; proposed product name); file extensions `.vql` and `.sql`. VartaQL is native; SQL is a mandatory compatibility interface.

**Revision 1.2:** VartaQL replaces the working name VQL. The companion [VartaQL_Language_Specification.md](VartaQL_Language_Specification.md) defines normative P1 grammar and semantics, P2 contracts and guarded mutations, and future extension requirements.

**Revision 1.1:** Dual-language architecture is mandatory from P0; basic SQL is a P1 exit requirement, not an optional future feature. All other core requirements remain in force.

**Revision 1.3 — synchronized baseline:** Repository https://github.com/vartadb/VartaDB at commit `39cd6264e955128cb667a9671904440ec603b98d` (2026-12-09 review). Repository reports M0–M13 completed under its own milestone mapping; this is not acceptance of the PRD gates. This revision preserves product requirements, adds a remediation gate and delegates execution order to Development Plan v2.1. Companion language specification v0.2-draft is normative for target language semantics. Existing implementation is evidence, not authority to redefine semantics.

**Revision 1.4:** Adds enterprise programmability, trusted data controls, intelligent database capabilities and an explicit research track. Preserves Phase 2.5 gates and existing milestone IDs. Historical repository findings below are from the 2026-12-09 review, not a fresh verification. Future roadmap requirements supersede conflicting future-scope descriptions in Development Plan v2.1; S01–S12 and language semantics remain unchanged. See section 10A and the companion Antigravity prompt.

**Revision 1.5:** Adds the FMC01–FMC10 financial mission-critical roadmap (section 10B), integrated into P3 dependencies and qualification. Preserves existing gates, general-purpose positioning and historical baseline. All FMC capabilities are targets, not current release claims.

**Revision 1.6:** Adds mandatory P2.6 VartaQL Language Stabilization, incorporating v0.3 and redline technical reviews. Preserves all earlier scope, IDs, S01–S12 gates and FMC roadmap. Section 7B governs revised language requirements; no P3 implementation before P2.5 and P2.6 exit and owner authorization. This is a planning revision, not proof of implementation.

## 0. Current baseline and mandatory remediation

- Existing Rust workspace, memory/disk engine, MVCC snapshot isolation, native VQL parser, security, advanced storage/query/CDC and SDK components: preserve and verify rather than rebuild.
- SQL S1 and shared typed IR are mandatory outstanding requirements; no SQL frontend found in reviewed crate tree.
- Query contracts, guarded mutations and complete cross-language security are not verified.
- Existing native syntax includes `.limit()`, `.group_by()`, `.agg()` and fixed-slot AST; reconcile with the normative ordered pipeline, not a superficial rename.
- CI runs #1–#3 failed. Run #3 annotations identify unresolved GitHub action `dtolnay/rust-toolchain@1.100.1` and macOS hosted runner capacity. Do not infer compiler failure or passing CI. See https://github.com/vartadb/VartaDB/actions/runs/48035425348.
- 55 tests and local benchmarks were reported in repository STATUS, not independently executed in review. Durable writes missed P1 targets (246 ops/s, p99 125 ms versus 500 ops/s, 50 ms); group-commit microbenchmark is not server end-to-end evidence.
- Phase 2.5 is a required reconciliation and validation gate for incomplete P1/P2 requirements, not a replacement for them. No P3 implementation until all mandatory S01–S12 and VQL01–VQL15 acceptance gates pass and owner authorizes advancement. No production-ready claim.
- Preserve existing license files and repository governance; commercial strategy remains owner-controlled. No license changes, remote push, release publication, irreversible migration or weakening security without authorization.

## 1. Mission and product positioning

Build an original, secure-by-default, async-first, portable database engine in Rust that combines the transactional reliability and complex-query capabilities associated with enterprise relational databases with the developer simplicity of document databases. Offer embedded and server deployment, memory-only and durable disk modes, and eventually intelligent tiering and distributed operation from one codebase.

“Oracle-class” is a long-term capability aspiration, not a claim of compatibility, feature parity, certification, or performance. Do not copy proprietary internals, interfaces or assets. Prove correctness before optimizing throughput. VartaDB is not a wrapper around another database server.

### Target users
- Application developers who need simple schema-flexible CRUD plus trustworthy transactions.
- SaaS teams requiring isolated tenants, predictable resource use, and event streams.
- Edge/embedded applications that need local persistence without a separate server.
- Data and AI teams needing a governed, auditable interface to operational data.
- Enterprise teams requiring complex joins, recovery, governance and later horizontal scaling.

### Key differentiation hypotheses
These are potential combinations to validate against competing products, not claims that no other database offers individual features:
1. One logical data/query model, embedded and client/server, with explicit durability profiles.
2. Python-inspired composable, typed VartaQL pipelines with enforceable query contracts and guarded mutation intents (P2), plus an explicitly scoped SQL dialect, both lowered into a shared typed query IR.
3. Policy-aware queries shared by human users, services and AI agents; preview and approval of risky mutations.
4. Native event streams tied to transaction commit, with resumable offsets.
5. Temporal provenance and isolated database branches for safe what-if testing.
6. Declarative resource, data-residency and latency policies with observable enforcement.

### Success measurements
- A new developer can build an authenticated CRUD app and a transaction within 15 minutes using a documented tutorial.
- Acknowledged synchronous durable commits survive the supported crash model; no partial transactions.
- Identical query semantics on supported OS and memory/disk modes, except explicitly documented durability limitations.
- Reproducible benchmark reports with latency percentiles, throughput, RAM, CPU, errors and dataset size.
- No knowingly unresolved critical/high security defects at a production release gate.

## 2. Release plan and scope

| Release | Must deliver | Explicitly excluded |
|---|---|---|
| P0 foundation | Rust workspace, ADRs, CI, spec fixtures, threat model, test harness | Database claims |
| P1 MVP / developer preview | Single process, embedded + server, document + KV logical access, VartaQL subset and basic SQL CRUD/DDL/transactions, primary/secondary indexes, snapshot transactions, memory and disk, WAL/recovery, TLS/auth/RBAC, limits, backup/restore, benchmark | Production certification, cluster, PostgreSQL wire protocol, advanced SQL, graph/vector, arbitrary scripts |
| P2 production candidate | Hardening, scalable storage and compaction, bounded hybrid cache, typed reusable query contracts, guarded mutation preview/approval, shared VartaQL/SQL joins/aggregation, subqueries/CTEs, relational constraints, tenant isolation, CDC, online index build, metrics, point-in-time recovery, SDKs | Global distribution, full Oracle compatibility |
| P2.5 remediation gate | Restore CI, close mandatory P1/P2 gaps, validate security, performance and portability, prepare alpha artifacts | Distributed feature implementation or production-readiness claims |
| P2.6 VartaQL stabilization | Consolidated v0.4 language, formal grammar, type and pipeline semantics, shared IR, contracts, guarded mutations, governance, tooling and conformance | P3 programmable objects, distributed or advanced multi-model implementation |
| P3A/B/C enterprise expansion | Programmable objects, trusted database controls, temporal history/branches, serializable isolation, consensus, partitioning, failover, PostgreSQL wire profile (see section 10A) | Unverified multi-region guarantees; full Oracle PL/SQL compatibility |
| P3-FMC qualification | FMC01–FMC10; financial correctness, multi-site HA, distributed settlement, secure recovery and independent validation | No production claim before qualification and institutional approval |
| P4A/B intelligent and unified platform | VartaSim, VartaAgent, explainable results, advisor, graph/vector, HTAP, WASM sandbox, edge synchronization, residency policies | Universal consistency/latency promises |
| P5 research | Optional promotion of self-healing, privacy and infrastructure experiments | Unvalidated production commitments |

P1 is a real working single-node engine, **not production-ready**. Release order is dependency-driven; do not start later phases while earlier correctness gates fail. Timelines and Codex token consumption are not commitments; track work per milestone and revise after P0. For a small team using agents, P1 may take months; enterprise maturity takes substantially longer.

## 3. Architecture

```mermaid
flowchart TD
    A["Embedded API / Server API"] --> B["Session, auth and quotas"]
    B --> C["VartaQL parser"]
    B --> S["SQL parser"]
    C --> U["Shared typed IR and semantic binder"]
    S --> U
    U --> D["Planner and executor"]
    D --> E["Transaction manager / MVCC"]
    E --> F["Storage abstraction"]
    F --> G["Memory engine"]
    F --> H["Durable engine: WAL and segments"]
    E --> I["Indexes / catalog"]
    H --> J["Checkpoint / recovery"]
```

### Engineering principles
- Cargo workspace; Rust stable with a pinned toolchain selected during P0. Prefer safe Rust. Forbid unsafe code in first-party crates by default; exceptions require ADR, review and tests.
- Tokio for asynchronous network/session APIs, deadlines and orchestration. CPU-heavy execution uses bounded dedicated workers; synchronous file I/O and fsync use bounded blocking workers. Never block reactor threads or hold a synchronous lock across await.
- Bound request sizes, queues, concurrency, query memory and result streaming. Backpressure is mandatory. Cancellation propagates until the transaction enters its irrevocable commit stage.
- No dependency on a Linux-only runtime. Define internal file/durability abstractions. Linux optimizations are optional, feature-gated and correctness-equivalent to portable implementations.
- One database process owns a durable data directory through an exclusive platform-appropriate lock. Do not allow concurrent writers from separate processes. Library instances share an engine handle.
- No custom cryptographic primitives, consensus implementation, or unsafe optimizations merely for speed.
- Keep core APIs transport-independent. Do not leak transport DTOs into storage. Use explicit error types, ownership and testable clocks/failpoints.

### Repository layout (create in P0)
```text
Cargo.toml
Cargo.lock
rust-toolchain.toml
AGENTS.md
README.md
LICENSE                  # choose license with owner before release
crates/
  varta-types/           # Value, IDs, error codes, limits
  varta-catalog/         # collection metadata, schema, index definitions
  varta-storage/         # memory, WAL, segment, manifest, recovery
  varta-txn/             # snapshots, conflict detection, commit
  varta-vartaql/             # native tokenizer, parser and AST lowering
  varta-sql/             # SQL dialect parser and AST lowering
  varta-ir/              # shared logical operators, typed expressions, binding
  varta-query/           # plans, execution, indexes integration
  varta-security/        # identities, permissions, cryptographic integration
  varta-core/            # engine/session facade
  varta-protocol/        # versioned request/response types
  varta-server/          # TLS HTTP service
  varta-client/          # asynchronous Rust SDK
  varta-cli/             # vartadb executable
tests/                   # end-to-end, chaos, conformance fixtures
benches/
docs/adr/
docs/spec/
fuzz/
.github/workflows/
```
Dependency direction must remain acyclic: types → lower-level modules → core → server/CLI. Proposed crates include tokio, serde, thiserror, tracing, rustls, argon2, a vetted AEAD library, and axum or equivalent. Select versions and license-compatible dependencies in P0; document why, pin lockfile and run dependency checks. Use a portable native filesystem API first. Reuse a vetted Rust SQL parser (e.g. sqlparser-rs, subject to review) rather than implementing a full SQL grammar from scratch. Reject syntax outside the supported subset; never silently ignore clauses. Avoid heavyweight external database engines for P1.

## 4. Data model and catalog

- Hierarchy: engine → databases → collections → records. P1 supports one database per engine, multiple collections, one security domain.
- Document records map unique string field names to typed values: null, bool, signed 64-bit integer, finite float64, UTF-8 string, bytes, array, object. Preserve integer exactness; reject NaN/infinity, duplicate keys, excessive nesting and out-of-range values. JSON transport uses tagged representations for bytes and integers not safely representable in JavaScript; define canonical encoding fixtures.
- Each record has immutable unique string `_id` (client-supplied or generated UUID), reserved system metadata not user-writable. KV is document access by primary key, not an independent consistency domain.
- Optional collection schema: field type, required, nullable; unknown fields allowed unless strict mode enabled. Validate on commit as well as initial input. No silent coercion.
- Missing and null are distinct. Missing field comparisons yield UNKNOWN except explicit `is_missing`; null equality is explicit via `is_null`. In P1 ordinary comparisons with null/missing yield UNKNOWN; WHERE retains only TRUE; predicate expressions use three-valued logic as specified in the companion document.
- P1 indexes: primary key, non-unique single-field scalar secondary index. Define total ordering for keys, stable tie-break by ID. Strategy may use ordered in-memory structures rebuilt at recovery; secondary index on a collection updated atomically with record versions. Query plans must preserve snapshot visibility even when indexes are used (version-aware entries or fallback scan).
- Catalog DDL is persisted and atomic; serialize DDL with writers and require quiescent active transactions in P1. No online schema migrations initially. Explicitly reject unsupported migrations and indexes.
- P2: composite/unique indexes, decimal/timestamp, constraints, relationships, schema migration, referential integrity. P3+: graph edges/vector types under same authorization and transaction contract, subject to documented restrictions.

## 5. Transaction requirements

P1 provides ACID transactions with **snapshot isolation**, not serializable isolation. State this accurately in documentation; write skew is possible. No dirty reads, non-repeatable reads or partial multi-record commits. Readers see a consistent commit sequence snapshot.

- Begin captures latest published commit sequence; reads see committed versions at or before that sequence plus own writes. Writes buffered until commit.
- Detect write-write conflicts when a written record has a committed version newer than the snapshot; abort with retryable CONFLICT. Validate catalog/schema and authorized mutations. One serialized commit coordinator in P1 simplifies ordering.
- On successful durable commit: validate → assign monotonically increasing sequence → append complete transactional WAL frame → synchronize file → publish all versions/index effects atomically → acknowledge. Readers must never observe partial publication.
- Read-only transactions do not append WAL. Rollback always discards staged writes. Abort on expired session/transaction except once commit is irrevocable.
- If transport fails after commit may have begun, return/represent UNKNOWN_COMMIT; never automatically repeat a possibly committed mutation. Associate client request IDs with commit outcomes; P1 documents status lookup/retention or returns unknown and requires application reconciliation. P2 adds durable idempotency.
- On storage failure/uncertain sync, transition to write-disabled state, signal unknown outcome where applicable, and require verified recovery before accepting writes.
- P1 limits: bounded active snapshots, transaction size/time, and total memory. Old versions reclaimed only when no snapshot needs them. Long-lived snapshots may be expired with a clear error; never silently change snapshot.
- Transactions may span collections within one engine, not across engines/durability profiles. Distributed and serializable transactions are separate future ADRs.

## 6. Storage modes, durability, and recovery

| Profile | Semantics | Scope |
|---|---|---|
| Memory | In-memory state; acknowledged writes survive neither process nor machine restart | P1 |
| Disk | WAL and checkpoint durable; synchronous commit by default; bounded dataset in P1 | P1 |
| Hybrid | Durable disk authority with bounded adaptive RAM cache; eviction never loses acknowledged writes | P2 |

P1 disk employs an in-memory ordered record/version index over a replayed durable record set; it may require the dataset to fit the configured RAM budget. It is explicitly **not** a terabyte-scale implementation. P2 replaces the resident-record assumption with immutable indexed disk segments, bounded block cache, streaming compaction and page/segment reads. Keep on-disk format versioned to allow an explicit migration path, not an implicit incompatible upgrade.

### Disk format and invariants
1. Data directory contains a versioned manifest, exclusive lock, WAL segments and checkpoint files. Stable magic/version, explicit byte order, checksummed frame header and payload (and authentication when encrypted). No reliance on Rust struct layout or architecture endian order.
2. Each WAL transaction frame contains bounded length, sequence, transaction ID, ordered mutation list and integrity check. A frame is replayable only if complete and validated. Encrypted mode authenticates metadata and payload.
3. WAL frame length is checked before allocation. Reject excessive, unsupported or malformed records. Replay ordered frames strictly after checkpoint high-water mark. Duplicate/out-of-order sequence and interior corruption fail closed.
4. An incomplete trailing frame can be discarded only under explicitly tested torn-write rules. Checksum/authentication failure in a complete frame is corruption; do not automatically discard it. Preserve evidence and surface recovery error.
5. Checkpoint captures a consistent sequence, writes a temporary immutable checkpoint, syncs file, publishes updated manifest with platform-tested atomic replacement/durability protocol, then retires old WAL only after the new checkpoint is authoritative. Failpoint tests cover every transition.
6. Confirm filesystem assumptions (local filesystem, power-loss/fsync semantics and atomic metadata replacement) per OS. No unsupported network filesystems. Never promise durability against defective disks, lying hardware or catastrophic loss.
7. P1 synchronous durability only; any future batched/group commits must preserve acknowledgment semantics. Optional async durability later must be an explicit unsafe-for-crash profile, never silently enabled.
8. Provide consistent backup via checkpoint or equivalent snapshot, verified restore to new directory, documented recovery procedure. Do not overwrite existing live databases. RPO zero only for acknowledged synchronous commits within supported crash model; not disk destruction.
9. Persist configuration identity and encryption format; reject opening the same files using incompatible format/key/options. Support read-only inspection tooling without bypassing security.

## 7. VartaQL — native query language

The companion VartaQL_Language_Specification.md is mandatory reading before implementation; reconcile it into v0.4 under section 7B before changing affected behavior. Use its P1 EBNF, type rules, sequential pipeline semantics, effect classification and conformance fixtures. Do not implement obsolete VQL syntax.

```vql
users.where(age >= $min_age).sort(age desc).take(20).select(_id, name, age)
users.where(address.city == "Surabaya").select(name, city = address.city)
users.where(_id == $id).update({"age": 29})
```

P1 requires composable read stages, nested document paths, aliases, multi-key deterministic sorting, typed parameter binding, explicit null/missing tests, structured diagnostics and shared SQL IR. Projection removes fields from subsequent scope. P1 has only bounded CRUD, no arbitrary execution.

P2 mandatory differentiators: immutable versioned typed query contracts (input/output schema, effect, deadlines and resource caps), guarded mutation intents (preview, approval, stale detection, replay protection), joins/aggregation and nested relationships. Server policies dominate all caller declarations; SQL cannot bypass them. P3 adds temporal/snapshot/branch context and protected cross-record assertions. P4 adds policy-governed AI delegation, graph/vector composition and other advanced effects. No production claim until tests and independent review pass.

## 7A. SQL compatibility and unified query architecture (normative)

### Product policy
VartaQL remains the default for new projects, documentation and advanced native capabilities. SQL is an alternative, not a replacement. Users can choose either per request and mix them in the same session/transaction. PostgreSQL-inspired syntax is the external baseline; P1 is not PostgreSQL-compatible at the wire or application level. Never advertise full SQL standard or PostgreSQL compatibility without an explicit tested matrix.

### Architecture and contract
- P0: ADR specifying frontend-independent typed IR, identifier resolution, scalar types, null/missing behavior, parameter typing, shared policy validation, and frontend error spans. Both frontends lower to the same operators: Scan, Lookup, Filter, Project, Sort, Limit, Insert, Update, Delete, CatalogOp and TxnControl. Join/Aggregate are P2 additions.
- Distinct ASTs are allowed; SQL must not be translated into VartaQL text or vice versa. Bind and type-check using shared catalog and policy services; retain frontend-specific semantic operators where needed. The optimizer may only apply semantics-preserving rewrites.
- No separate SQL storage, cache, transaction manager, optimizer, or authorization path. A document written in VartaQL is visible via SQL and vice versa. EXPLAIN returns the common physical plan and language-specific diagnostics.

### SQL release matrix
| Level | Release | Supported scope |
|---|---|---|
| S0 | P0 | IR contract, SQL fixtures and parser ADR |
| S1 | P1 | SELECT, WHERE, ORDER BY, LIMIT, INSERT, UPDATE, DELETE, restricted CREATE TABLE/INDEX, BEGIN/COMMIT/ROLLBACK, typed positional parameters |
| S2 | P2 | INNER/LEFT JOIN, GROUP BY, HAVING, aggregates, subqueries, nonrecursive CTEs, typed constraints, decimal/timestamp |
| S3 | P3 | Window functions, additional SQL expressions, PostgreSQL wire protocol subset, tested driver/ORM/BI profiles |
| S4 | P4+ | Migration tooling and selected Oracle/MySQL/PostgreSQL dialect extensions, guided by real workloads |

### S1 examples
```sql
CREATE TABLE users (_id TEXT PRIMARY KEY, name TEXT, age BIGINT);
CREATE INDEX users_age ON users (age);
INSERT INTO users (_id, name, age) VALUES ('u1', 'Ayu', 28);
SELECT _id, name, age FROM users WHERE age >= $1 ORDER BY age DESC LIMIT 20;
UPDATE users SET age = $1 WHERE _id = $2;
DELETE FROM users WHERE _id = $1;
BEGIN;
UPDATE users SET age = 30 WHERE _id = 'u1';
COMMIT;
```

Equivalent VartaQL read: `users.where(age >= $min_age).sort(age desc).take(20).select(_id, name, age)`.

### S1 semantic and syntax boundaries
- One SQL statement per API request; optional terminal semicolon. Use $1, $2 positional bindings supplied separately. No string interpolation or automatic language detection. Reject stacked statements, unsupported clauses, excessive depth and ambiguous bindings.
- SELECT supports explicit column list or *, one collection/table, predicates using comparison, AND/OR/NOT/IS NULL/IS NOT NULL, optional single-key ORDER BY ASC/DESC and LIMIT; no joins, aggregates, OFFSET, DISTINCT, expressions beyond supported predicates or SELECT aliases in S1.
- CREATE TABLE supports _id TEXT PRIMARY KEY (required for explicit SQL DDL), TEXT, BIGINT, BOOLEAN, DOUBLE PRECISION, BYTEA and JSON-like values through a documented JSON type mapping; optional NOT NULL for fields. Reject other constraints/defaults and incompatible names/types. CREATE INDEX is a single non-unique scalar index; reject unsupported index modifiers. SQL DDL uses the same catalog locking and schema validation as VartaQL.
- SQL table maps to collection, column to top-level field, row to document. SQL-created tables have strict schema; VartaQL collections may remain flexible. SQL SELECT on flexible collections projects declared fields or a bounded deterministic snapshot-derived column set for *; unknown explicit fields return a binding error for strict schemas, NULL for missing fields in flexible schemas. Structured values require explicit typed JSON representation and deterministic result metadata. Specify projection and metadata fixtures during P0.
- SQL NULL and missing-as-NULL use three-valued logic; WHERE retains TRUE only. VartaQL uses three-valued predicate logic with distinct null/missing tests. NOT, nullable comparisons and sort defaults can differ. SQL IS NULL includes missing; VartaQL is_null and is_missing distinguish them. Normalize to distinct shared IR operations or explicit semantic modes, never assume equivalence. SQL sorting uses documented PostgreSQL-inspired NULLS LAST for ASC and NULLS FIRST for DESC; stable ID tie-break.
- P1 SQL INSERT supports one row with explicit columns and literal/parameter values; UPDATE SET supports literal/parameter patches only; DELETE/UPDATE require WHERE and affected-row cap, as VartaQL. No UPSERT, expressions in SET, or RETURNING in S1. SQL transaction control maps to session transaction; snapshot isolation is the only P1 isolation level.
- Unsupported syntax returns structured UNSUPPORTED_FEATURE; malformed syntax returns INVALID_QUERY. Never accept a clause while ignoring it. Keep public compatibility table and positive/negative fixtures for every accepted construct.

### Interoperability roadmap
PostgreSQL wire protocol starts P3 (or a separately approved P2 preview). Design startup, TLS, authentication, simple/extended query, prepared statements, bind/describe/execute/sync, type OIDs, row metadata, error states, transaction status and cancellation before claiming support. Validate with actual PostgreSQL drivers, JDBC/ODBC, ORM and BI tools; every supported tool/version needs a tested profile. Do not assume syntax compatibility implies protocol compatibility. Never impersonate PostgreSQL or advertise unsupported capabilities.

### Dual-language acceptance requirements
- SQL-01: all S1 grammar fixtures pass; unsupported dialect features rejected.
- SQL-02: SQL insert → VartaQL read/update → SQL read → VartaQL delete → SQL read verifies shared state.
- SQL-03: mixed SQL/VartaQL transaction uses identical snapshot, rollback and conflict semantics; test crash recovery of mixed-language committed writes.
- SQL-04: equivalent queries on non-null typed data return equal results; validate explicit differences for null, missing, type and ordering. Compare normalized plans diagnostically; require semantic/effect equivalence, not identical physical plans.
- SQL-05: identical RBAC, quotas, deadlines, audit and affected-row protections; SQL injection, malformed inputs and parser fuzz tests included.
- SQL-06: report VartaQL vs SQL parse/bind overhead separately from execution throughput; no unsupported performance claims.
- SQL-07: SDK and CLI select language explicitly (default VartaQL); documentation includes side-by-side tutorial and support matrix.

## 7B. Phase 2.6 — VartaQL Language Stabilization (mandatory pre-P3 gate, v1.6)

### Purpose and authority

Stabilize the native language and its shared SQL execution foundation before enterprise expansion. This phase follows the existing Phase 2.5 S01–S12 acceptance gate; it does not defer, weaken, or replace any P1/P2 requirement. Existing passing evidence may be reused only where unchanged and revalidated against the new semantics. Specification work may begin during P2.5, but P2.6 qualification requires all S01–S12 gates passed. P3 implementation requires both gates and explicit owner authorization. All later EP/TD/AI/UP/RD/FMC work remains in its existing scope.

Inputs: VartaQL v0.3-draft (2026-12-10), VartaQL_Spec_v0.3_Redline.md, the technical review of both, and this PRD. Produce an integrated VartaQL_Language_Specification_v0.4.md, formal grammar, conformance suite, SQL matrix and ADRs before implementing affected behavior. The following decisions supersede conflicting language proposals; unresolved implementation details require versioned ADRs and review. Do not treat the redline itself as normative.

### Mandatory design resolutions

| ID | Requirement and acceptance criterion |
|---|---|
| LS01 | One transport request = one complete statement. Whitespace/newlines insignificant in P1; no stacked statements. REPL parser completeness or explicit execute; future scripts/block grammar separately specified (no blank-line delimiter). |
| LS02 | P1 grammar supports true/false predicates, not literal-to-literal predicates until general expressions. Remove where(1 == 1) from P1 examples. Keep explicit filtered mutation and affected-row cap. |
| LS03 | Canonical take/group/aggregate. Legacy dialect explicitly negotiated; preserve old stage order/results or reject with migration diagnostic. Formatter converts only semantically equivalent syntax. Contextual P2+ keywords may be field names outside reserved positions; formal lexer and golden roundtrips required. |
| LS04 | Explicit bytes encoding (hex/base64, no guessing), validated lengths; date/timestamp/decimal are P2 feature-gated. Define date/calendar validity, UTC microsecond timestamps and offsets, decimal precision/scale and checked arithmetic. Proposed decimal maximum 38 digits subject to ADR; no binary float for exact monetary arithmetic. Explicit rounding and casts; no silent precision loss. |
| LS05 | i64/f64 comparisons use exact mathematical ordering of represented finite values without lossy integer-to-float conversion; align equality, index order and hashing. No implicit mixed arithmetic; specify explicit conversions, result types and errors. Strict schema validates all segments; distinguish optional (missing) from nullable (null); schema syntax and catalog persistence require ADR. |
| LS06 | Preserve three-valued logic, ordered short-circuit, error preservation and null/missing distinction. Unauthorized reference must fail closed before evaluation, never be substituted with missing; opaque external diagnostics must not distinguish inaccessible names from nonexistent names where feasible. Flexible visible paths retain normal missing semantics; policy namespace and restricted audit reason must be specified and tested. |
| LS07 | Typed pipeline relation/ordered relation/grouped relation with visible field shape. Any legal relation composition permitted, including take then where; group must be consumed by aggregate. Projection removes dropped fields; aliases visible only to later stages. Parameterized take accepts bounded nonnegative i64; validate per execution. |
| LS08 | Stable ascending UTF-8 _id tie-break for base rows; catalog and storage agree on maximum ID size. Logical identities for projection, joins (composite left/right + unmatched marker), grouped canonical keys and singleton global aggregate. Do not promise order for unsorted results. Cursor requires snapshot and policy binding; keep advanced pagination phase gating. |
| LS09 | Formal P2 join alias declaration and namespace, self-join ambiguity errors, equality joins and left join missing-extension in VartaQL vs SQL NULL-extension. Null/missing join keys never match. Separate null/missing grouping keys. Count() vs count(path); sum/min/max/avg require operands. Define empty global singleton vs empty grouped zero rows, all-null, checked overflow, deterministic result types and decimal rounding. |
| LS10 | P2 computed projections, arithmetic, explicit casts, conditionals and basic string/date predicates/functions with formal precedence, type checking and bounded execution. Preserve P2 SQL subqueries/CTEs and constraints; implement corresponding native equivalents only if specified and approved, otherwise explicit unsupported. Window functions, UDFs, procedures/triggers remain P3. |
| LS11 | P1 mutations remain filtered, bounded, atomic snapshot operations; no select/sort/take/get mutation chain. P2 ordered bounded writes may use fully specified sort/take and deterministic snapshot target (never add newly matching rows on commit); no partial commits. Get-addressed P2 write requires exactly one record or NOT_FOUND. Update replaces top-level values, null stores null; unset is P2 only after grammar/schema ADR. |
| LS12 | Versioned immutable query contracts: authenticated registration, explicit invocation with version and typed bindings, validated result shape, optional vs nullable, strict validation before publishing any bytes where contract requires complete validation, provisional stream only when explicitly declared; terminal errors never success. Intersect server/tenant/principal/contract limits for admission, time, RAM, scanned rows, output rows/bytes, join expansion and spill. |
| LS13 | Protected data policy owned by authorized server/tenant admin, never query definer. Enforce through every write entry point (SQL, VartaQL, embedded SDK, API, bulk/import and cascade paths); guards only tighten policy. Define write operation coverage including insert, DDL/restore and privileged maintenance with explicit authorized exceptions; no bypass via alternate frontend. |
| LS14 | Guarded mutation atomicity: authenticated preview binds intent version, parameter digest, subject/tenant/branch, policy/catalog epoch, expiry, target IDs/versions and collection mutation epoch. Distinct authorized approval, separation of duties where configured. Under serialized single-node commit coordinator, reauthorize, compare epoch, re-evaluate target/diff and guards against current state, reject stale preview; consume approval and idempotency outcome atomically with durable mutation commit. Crash/replay/expiry/concurrent insert tests mandatory. |
| LS15 | Record-local P2 assertions read own buffered writes, fail on F/U, validate constraints/conflicts before atomic commit. Multi-record predicate invariants require P3 serializable or equivalent protected read sets. Transfer examples require both accounts, positive amount, distinct IDs, currency and exact checked arithmetic; no external side effects. |
| LS16 | Distinct ASTs lower to shared bound logical IR and execution operators. Preserve dialect-specific missing/null, sort, type, ordered evaluation and errors. IR tracks effects, may-error, nullability, missingness, determinism and policy obligations. Optimizer must prove equivalence for rewrites and index access; fallback scan/validated access when unsure. No blanket all-row index requirement or global privilege cache. |
| LS17 | Structured safe diagnostic codes: INVALID_QUERY, TYPE_ERROR, UNKNOWN_FIELD, RESOURCE_LIMIT, FORBIDDEN, UNSUPPORTED_FEATURE, CONFLICT, UNKNOWN_COMMIT, ALREADY_EXISTS, NOT_FOUND, DEADLINE_EXCEEDED, CANCELLED, UNAUTHENTICATED, AMBIGUOUS_REFERENCE, CONSTRAINT_VIOLATION, ASSERTION_FAILED, CONTRACT_VIOLATION, SNAPSHOT_EXPIRED, NUMERIC_OVERFLOW, INVALID_CURSOR. Define phase availability, precedence, safe byte spans and retry semantics; UNKNOWN_COMMIT requires outcome lookup, not blind replay. |
| LS18 | Version/feature negotiation, formatter/diagnostics, SDK and CLI compatibility; Studio integration via supported metadata and query APIs (test actual available clients, distinguish absent external project). No stable 1.0 or production-ready claim solely from this gate. |

### Execution milestones (supplement, do not renumber S01–S12 or M0–M21)

| ID | Deliverable | Depends on | Evidence required |
|---|---|---|---|
| VQL01 | Consolidated v0.4 specification and traceability | P2.5 baseline inventory | Reviewer-approved resolutions LS01–18, existing redline mapped |
| VQL02 | Formal grammar and lexical fixtures | VQL01 | Positive/negative grammar, version gates, no ambiguities |
| VQL03 | Parser and ordered typed AST | VQL02 | Golden AST, roundtrip and fuzz |
| VQL04 | Type system, schema, numeric/decimal/temporal | VQL03 | Boundary, overflow, exact comparisons, persisted roundtrip |
| VQL05 | Expressions and computed projections | VQL04 | Precedence, type and short-circuit/errors |
| VQL06 | Typed pipeline and logical row identity | VQL03–05 | Visibility, composition, ordering, grouping state |
| VQL07 | Joins, aggregation, aliases | VQL06 | Self/left/global/empty groups, deterministic types/results |
| VQL08 | Shared SQL IR and compatibility | VQL04–07 | SQL-01–07, S2 supported matrix, equivalent results/effects |
| VQL09 | Typed query contracts | VQL06, VQL08 | Versioning, bindings, strict/provisional streaming, limits |
| VQL10 | Guarded mutations and assertions | VQL08–09, VQL11 policy design | Atomic preview consumption, stale/replay/crash and rollback |
| VQL11 | Protected data and authorization | VQL08 | All entry points, field hiding, tenant isolation, policy change |
| VQL12 | Optimizer correctness and performance | VQL07–11 | Differential/property/index tests and reproducible regression report |
| VQL13 | Developer tooling and clients | VQL08–12 | Formatter, diagnostics, SDK/CLI and Studio integration evidence |
| VQL14 | Full conformance, security and recovery | VQL01–13 | All mandatory tests, supported OS/feature matrix, CI artifacts |
| VQL15 | Qualification and owner review | S01–S12, VQL14 | Signed evidence matrix, unresolved risks, explicit P3 authorization |

VQL10 and VQL11 may be implemented iteratively, but policy semantics must be frozen before guarded mutation implementation and both must pass before VQL12. Do not implement unbounded general scripting or P3/P4 features here.

### Conformance and exit gate

Preserve existing L01–L24 IDs and correct their expected outcomes: L11 opaque authorization failure; L12 explicitly ordered starting relation and divergent outcomes; L14 equal semantics, not compulsory physical plan identity; L15 sorted scan/index equivalence including errors; L20 split into a–d replay/expired CONFLICT, cross-tenant/bypass FORBIDDEN; L21 P1 streaming; L22 strict status declared; L23 valid Boolean predicate with fixture exceeding cap. M4a covers L01–L13, L15–L17, L21–L24; M4b owns L14. Assign separate new test IDs (no reused legacy IDs), with strict/flexible fixtures, feature gates, exact inputs, expected results/errors, no-effect assertions and evidence.

Mandatory new test families: Boolean and literal gating; encoding and type boundaries; optional/nullable; arithmetic and decimal; typed stage compositions; join ambiguity and row identity; aggregate arity/empty/all-null; authorization non-enumeration and no masked mutation; ordered bounded writes and missing target rollback; preview/approval epoch, replay, expiry, policy changes, bypass and crash recovery; idempotency/unknown commit; contract invocation, output validation and spill; cross-language result/effect/policy equivalence; optimizer error preservation; SDK/CLI compatibility; parser fuzz and concurrent transactions.

Phase 2.6 exit requires:
- S01–S12 remain PASS, with revalidation where touched. All mandatory VQL01–VQL15 and relevant P1/P2 gates PASS; no FAIL/BLOCKED/NOT RUN counted as passing.
- Canonical grammar, documented phase-specific support, version negotiation, reviewable ADRs and migration diagnostics.
- No known critical/high security defects, data loss, partial commits, policy bypass, or silent semantic drift. Independent security/correctness review before release qualification.
- Run standard workspace fmt/clippy/test/build, supported feature and OS profiles, fuzz/property/concurrency/crash tests; record actual results and artifacts.
- Establish reproducible pre-change baseline; compare same data/hardware/durability/concurrency; report parse/bind overhead, execution throughput and p50/p95/p99, RAM/CPU, errors. Proposed regression alarm >10% median throughput decrease or >10% p99 increase on repeated representative workloads; investigate and obtain owner-approved exception with evidence, never weaken correctness to meet it.
- Developer usability study target remains 15+ participants and 20% lower median task time without lower correctness; report actual evidence or NOT RUN, never claim proven developer simplicity. Usability study is a product validation target, not a substitute for technical gates.
- Updated docs/IMPLEMENTATION_PLAN.md, docs/STATUS.md, support matrix, changelog, migration guidance and qualification report with explicit owner sign-off. No P3 implementation or publication without authorization.


## 8. Interfaces and deployment

### Embedded Rust API (shape; finalize in P0 ADR)
```rust
let db = Engine::open(config).await?;
let session = db.authenticate(credentials).await?;
let result = session.query("users.where(age >= $min).take(20)", params).await?;
let tx = session.begin().await?;
// tx.query(...).await?; tx.commit().await?;
```
Use explicit Session and Transaction types, bounded streaming results, no public unauthenticated superuser path. Embedded mode defines host application as trusted OS principal; protect against untrusted inputs, not hostile code inside the same process.

### Network API
- HTTP JSON over TLS, versioned /v1, loopback default. Transport-independent request ID, explicit language (vartaql default or sql) and language version, parameters, session/transaction handle, pagination/streaming, error code. No secrets in URL. No plaintext remote bind; development-only loopback plaintext requires explicit opt-in and warning.
- Endpoints: POST /v1/auth/login, /v1/query, /v1/transactions, /v1/transactions/{id}/query, /commit, /rollback; GET /v1/health and /v1/ready (minimal public metadata); privileged /v1/admin routes separately authorized. Document request/response and OpenAPI or equivalent schema in P1.
- Transaction IDs are unguessable, bound to principal/session, expired and quotas enforced. Authentication token expiry/revocation checked per request.
- Stable error codes: INVALID_QUERY, TYPE_ERROR, UNKNOWN_FIELD, NOT_FOUND, ALREADY_EXISTS, UNAUTHENTICATED, FORBIDDEN, CONFLICT, RESOURCE_LIMIT, DEADLINE_EXCEEDED, STORAGE_ERROR, CORRUPTION, UNKNOWN_COMMIT, UNSUPPORTED_VERSION, UNSUPPORTED_FEATURE, INTERNAL. Redact stack traces and internals from clients.
- CLI commands: `vartadb init`, `serve`, `query`, `backup`, `restore`, `inspect`; credentials via protected interactive input or secure file, never command arguments. CLI query supports --language vartaql|sql; SDK exposes equivalent typed language selection. Rust SDK P1, Python/JS SDK P2, other languages later. Admin GUI not P1 requirement.

## 9. Security requirements — mandatory, not optional polish

Threat model: untrusted network users, credential theft, malicious queries, denial of service, unauthorized cross-principal access, hostile file modification and stolen disk/backup. A compromised OS, process memory or privileged host administrator is outside P1 protection; clarify key exposure and metadata leakage.

| ID | Requirement | Minimum test |
|---|---|---|
| SEC-01 | TLS using vetted implementation, TLS 1.3 default, certificate validation, no insecure client bypass by default | Invalid/expired certificate rejected; plaintext remote startup rejected |
| SEC-02 | No default passwords; one-time owner bootstrap; password hashing Argon2id using reviewed cost parameters and unique salts | No plaintext passwords in files/logs; login throttling |
| SEC-03 | Least-privilege RBAC, deny by default, collection-level permissions for read/write/DDL/backup/admin | Negative access matrix; session/transaction ownership |
| SEC-04 | Auth credentials/tokens cryptographically random; expiry, logout/revocation; avoid logging any bearer token | Expired/revoked token denied; redaction test |
| SEC-05 | At-rest encryption for disk profile enabled by default with vetted AEAD; unique nonce per key, authenticated format/version/record context, integrity verification | Wrong key/tamper fails closed; WAL/checkpoints/backups do not contain plaintext test sentinel |
| SEC-06 | Encryption keys from protected user-provided key file or OS secret integration; never store raw key beside encrypted data by default; backup keys are separate | Missing key fails startup; restrictive file permissions or OS ACL verified |
| SEC-07 | Query authorization before execution and at commit for writes; parameterized VartaQL and SQL parsers, bounded token/depth/size | Injection/fuzz tests; revoked writer cannot commit |
| SEC-08 | Resource quotas, rate limits, timeout/cancellation, response caps, bounded queues | Oversized/slow/malicious request cannot exhaust configured resources |
| SEC-09 | Structured security audit: principal, operation, collection, decision, request ID, time and outcome; redact data, passwords, tokens; restrict access | Failed and successful privileged action audited |
| SEC-10 | Dependency audits, secret scanning, fuzzing, secure release pipeline; signed artifacts for production candidate | CI evidence and documented vulnerability handling |
| SEC-11 | Secure file creation, directory ownership, no path traversal; avoid unsafe symlink handling; platform ACL tests | Unauthorized/path-escape access denied |
| SEC-12 | Backup/restore and inspection honor authorization and encryption | Unauthorized restore/backup denied; restored encrypted backup verified |

Encryption algorithm and nonce strategy require a dedicated reviewed ADR before durable encrypted storage lands. Use OS CSPRNG and a vetted AEAD implementation; account for nonce uniqueness across crashes, backup/restore and key changes. Do not claim cryptographic security from checksums. Minimize plaintext exposure in logs and temporary files. Audit is not tamper-proof against host admins; P2 adds tamper-evident chained audit with externally anchored checkpoints.

P2: mTLS/service identities, OIDC integration, key rotation/KMS envelope encryption, tenant-specific quotas and isolation, row/field-level authorization and masking, attribute policy, secure online backup, encrypted temporary spill. P3/P4: residency-aware placements, policy-aware graph/vector queries, delegated AI identities, approval workflows, selective erasure/retention and audit export. Do not claim compliance certifications without audits.

## 10. Differentiating capabilities beyond MVP

| Capability | Requirements and eventual acceptance |
|---|---|
| Native CDC | Ordered per-partition committed change events, resume token, at-least-once delivery, bounded retention, explicit expired-offset error, authorization on event payload; no claim of exactly-once |
| Temporal/provenance | System-time versions and later valid-time ranges; as-of query; actor/source lineage; retention limits and privacy-aware erasure |
| Mutation simulation | Explain affected rows and constraints without committing; return plan/version digest, revalidate on actual execution to prevent stale approval; no unauthorized data disclosure |
| AI agent governance | Scoped service identities, read-only default, query budget, approval for destructive operations, audit actor/delegation chain, revoke capability; no autonomous privilege escalation |
| Data branches | Copy-on-write snapshots, isolated writes, reviewed merge/conflict handling, quotas, TTL and identical policy enforcement |
| Intelligent tiering | Durable authoritative data plus RAM/SSD/object tiers where appropriate; policy-driven placement; no acknowledged loss from eviction; report cache hits and rehydration |
| Distributed | Consensus per shard, fencing, durable replication, explicit read consistency and failure semantics; no cross-shard ACID until separately designed and tested |
| Multi-model/HTAP | Relational-style joins, document, KV, graph and vector over unified logical IDs; workload isolation, consistency boundaries, exact vs approximate vector semantics documented |
| Edge sync | Offline operation with explicit conflict policy, encrypted transport, resumable synchronization; no implicit last-write-wins for financial records |
| WASM extensions | Capability-based sandbox, deterministic limits, no ambient network/filesystem, metered CPU/memory; trusted deployment and signature verification |
| Adaptive operations | Index recommendations and query plan feedback; never automatically drop indexes or change durability/security without approved policy |

## 10A. Enterprise programmability and proactive database roadmap (v1.4)

Status: TARGET REQUIREMENTS, not implemented or independently verified capabilities. Working feature names are not trademark-cleared. Novelty lies in the proposed integration, not an assertion that no competing database has these features. Prior-art review and real customer workload validation precede promotion of research features.

### Roadmap and dependencies

Existing M14–M21 identifiers remain unchanged. New EP/TD/AI/UP/RD identifiers supplement them; they do not retroactively change Phase 2.5 acceptance gates. The implementation plan v2.1 remains authoritative for S01–S12. Before P3, reconcile its future backlog with this section through a versioned plan update and owner-approved dependency graph. Sequence by dependency rather than numeric phase labels.

| Track | Scope | Dependency / milestone linkage |
|---|---|---|
| P3A Enterprise programmability (mandatory) | EP01–EP06; views, SQL analytics, procedures, triggers, constraints, scheduler | P2.5 and P2.6 exit; M15 serializability before guarantees requiring it |
| P3B Trusted database (mandatory differentiation) | TD01–TD07; history, guarded writes, rules, undo, lineage, SLA, governance | M14 local history first; M15 for cross-record invariants; existing S06/S07 |
| P3C Distributed enterprise | Existing M14–M17; branching, replication, sharding, failover, PG wire | Local correctness first; M16 distributed guarantees separately validated |
| P4A Intelligent database | AI01–AI05; simulation, governed agents, explainable results, advisor | M14 branches, TD controls, M18 agent identity; no external side effects |
| P4B Unified workloads | M19–M21 and UP01–UP04, graph/vector/search, geo/time series, streaming/HTAP, federation and edge | Shared IR, workload isolation, policy and recovery |
| P5 Research / optional promotion | RD01–RD05 | Evidence, ADR, security review, portable fallback and owner scope approval |

P3A/P3B/P3C may interleave when dependencies permit; e.g. local M14 journal precedes TD01/TD03, M15 precedes EP04/TD02 where serializable behavior is promised. Full distributed deployment is not necessary for local trusted features. Do not implement all tracks concurrently.

### Enterprise programmable objects

| ID | Requirement | Acceptance evidence |
|---|---|---|
| EP01 | Persistent logical views with catalog dependencies, typed output, security invoker by default; read-only initially. Materialized views with explicit freshness and transactional refresh; incremental maintenance under M21. | View/base equivalence, dependency invalidation, schema change, nested views and cycle rejection, row/field policy, refresh crash recovery and stale result handling. |
| EP02 | SQL window functions, recursive CTE (bounded), temporary tables, reusable expressions and complex joins; matching VartaQL capabilities where natural. | Differential tests against reference SQL workloads; recursion, NULL/missing, ordering, overflow, spill, temporary scope and isolation. |
| EP03 | VartaScript (working name), typed procedural DSL inspired by accessible Python-style flow, not a Python interpreter or Oracle PL/SQL clone. Functions, stored procedures, parameters, locals, bounded loops, conditions, typed errors, explicit effects. Packages/namespaces and versioned deployment. | Dedicated approved language spec and grammar first; shared IR for every data access, deterministic expression semantics, cancellation, CPU/memory/recursion limits, rollback, privilege checks and dependency invalidation. No arbitrary OS access, dynamic eval or ambient credentials. |
| EP04 | Transactional BEFORE/AFTER row triggers; statement triggers later. OLD/NEW bounded context. Synchronous triggers execute inside the initiating transaction; no independent commit or external calls. Declarative constraints preferred. | Trigger order, rollback atomicity, deterministic replay without re-executing side effects, recursion/deadlock limits, multi-row conflict and security tests. No hidden privilege elevation. |
| EP05 | Async AFTER COMMIT handlers via durable transactional outbox; persistent scheduling with leases, retry/backoff, idempotency and dead-letter policy. | No event on rollback; recover committed events; duplicate delivery tolerated, crash between delivery and acknowledgment, lease fencing, missed-run and timezone policies. Never claim exactly-once external effects. |
| EP06 | Programmable-object lifecycle: CREATE/ALTER/DROP/CALL or documented supported alternatives, grants, dependency graph, versioning, audit, migration and rollback. SQL compatibility by tested dialect profile, not full PL/SQL compatibility. | Authorization on create/execute/alter, revocation during execution, schema migration, backup/restore and cross-language contract tests. |

Procedural transactions use caller context; functions read-only by default, write procedures declare effects and obey guard/idempotency rules. SECURITY DEFINER, if later supported, requires explicit approval, hardened name resolution, tightly scoped privileges and independent escalation review. No arbitrary external side effects from synchronous procedures or triggers. WASM extensions remain separately capability-gated under M21.

### Trusted database capabilities

| ID / working name | Real-world need and product requirement | Acceptance gate |
|---|---|---|
| TD01 — VartaGuard | Extend S07 guarded mutations with redacted impact graph (relationships, derived objects, triggers, policies), bounded preview and approval tied to intent, snapshot, policy and catalog versions. Unknown impact is explicit; never imply completeness when capped. | Test stale preview, concurrent changes, hidden rows, trigger cascades, approval replay and SQL/procedure bypass. |
| TD02 — VartaRules | Versioned declarative cross-record business invariants, e.g. balance or stock constraints, enforced atomically at commit. Validate rules on existing data before activation; no arbitrary code/network effects. | M15 or equivalent proven locking/serialization for relevant predicate conflicts; concurrent write-skew counterexamples, constraint races, rollback and rule migration. |
| TD03 — VartaUndo | Selective compensating transaction from retained before/after history, actor and dependencies; preview conflict with later updates and irreversible external effects. Never rewrite committed audit history or silently restore expired/deleted data. | M14 durable provenance prerequisite; conflict detection, approvals, authorization, retention/erasure policy, compensation idempotency and crash recovery; refuse unsafe undo. |
| TD04 — Data Passport | Typed catalog metadata for origin, owner, classification, purpose, retention, transformations and traceable record/field lineage where captured. Track completeness and unknown origins. | Propagation through joins/derived objects, redaction, audit access, retention across indexes/cache/backups and branches, restore policy. Avoid collecting sensitive payloads unnecessarily. |
| TD05 — Query SLA Contract | Extend query contracts with tenant workload classes, admission control, fair scheduling, quotas, deadlines and resource reservation; explicit best-effort or validated service targets. | Mixed load, noisy tenant, backpressure, starvation, cancellation, limit enforcement, p99 by class; no unconditional deadline promise. |
| TD06 — Purpose-based access | Require declared purpose and independently authorized context for sensitive data; policy intersection with RBAC/ABAC, row/field controls and retention. | Purpose spoofing, revoked policy, derived aggregates, errors/timing leakage review, policy simulation with redacted output; fail closed. |
| TD07 — Behavioral database firewall | Detect unusual query patterns, dangerous effects and resource abuse with explainable policy rules; observe-only baseline, then explicitly approved blocking modes. | False-positive/negative evaluation, bypass attempts across SQL/VartaQL/procedures, protected audit, load overhead, emergency recovery; never replace authorization. |

### Intelligent database differentiators

| ID / working name | Requirement | Acceptance evidence |
|---|---|---|
| AI01 — VartaSim | Isolated what-if execution on a quota-bound copy-on-write branch; compare data, invariants and plans with base snapshot. No production writes or external event delivery. | M14 + TD01/TD02; branch isolation, identical deterministic semantics, policy enforcement, merge conflict review, TTL cleanup, disabled outbound effects. Simulation cannot predict unmodeled future events. |
| AI02 — VartaAgent | M18 delegated agent identity plus isolated transaction workspace, typed contracts, budgets, read-only default, proposed changes and reviewed merge. Treat prompts, records and model output as untrusted. | Adversarial prompt/data tests, no ambient credentials/network, revocation, stale approvals, cross-tenant leakage, merge conflict, audit and budget tests. |
| AI03 — Explainable query results | Optional bounded provenance identifying source records/operators and rule version for supported queries; distinguish exact evidence from approximate results and unsupported lineage. | Reconstruct supported results from authorized lineage; aggregation, join, missing/null and policy leakage tests. No exposure of hidden records. |
| AI04 — Autonomous advisor | Recommend indexes, query rewrites and placement using telemetry and shadow evaluation; measure benefits against baseline, approval for risky changes, versioned rollback. | Reproducible A/B replay, regression threshold, workload drift and rollback tests; no autonomous privilege/durability changes or destructive DDL. |
| AI05 — Policy/schema simulation | Preview policy and schema migrations against authorized snapshots, affected objects, compatibility and estimated cost; require approval and version binding. | Detect invalid dependencies, policy regressions, privacy leakage and stale inputs, crash-safe migration and rollback. |

### Unified platform and research

| ID | Requirement | Promotion or acceptance gate |
|---|---|---|
| UP01 | Geo and time-series operators/indexes, retention and downsampling. | Reference correctness, boundary cases, timezones, precision, retention and index recovery. |
| UP02 | Continuous queries, streaming windows and incremental materialized views / HTAP (M21). | Recompute equivalence, late/out-of-order events, watermarks, freshness, crash recovery and OLTP isolation. |
| UP03 | Federation with typed contracts, explicit remote consistency and credential scopes. | Pushdown equivalence, timeout, partial failure, data residency, secret management; no implied distributed atomicity. |
| UP04 | Offline edge sync and adaptive memory/disk placement. | Explicit merge/conflict semantics, interrupted sync, bounded cache, unchanged durability, no unauthorized export. |
| RD01 | Self-healing infrastructure: health detection, replica repair and safe recovery recommendations. | Fault injection and verified backup; no autonomous destructive repair; fencing and rollback. |
| RD02 | Confidential computing, privacy budgets and verifiable query receipts. | Separate threat model, privacy accounting, key/attestation review, proof scope and portable fallback. |
| RD03 | Semantic catalog/cache, data-quality rules and approximate query processing. | Policy/version-bound cache invalidation; quality/error bounds and reference comparisons. |
| RD04 | Schema time travel, historical event replay and residency automation. | Version-aware schemas, privacy/erasure limits, deterministic replay, no historical access bypass. |
| RD05 | Disaggregated storage, adaptive indexing and hardware acceleration. | Durable protocol, fault tests, measurable economics, safe fallback and benchmark parity. |

### Cross-feature architectural contracts

- One Rust codebase, one semantic binder/shared IR and common policy/transaction coordinator across SQL, VartaQL, VartaScript, triggers, scheduler, branches, indexes, CDC and future APIs. No alternate privileged path. Proposed modules only after ADR; avoid duplicate engines.
- Versioned catalog stores programmable objects, dependencies, contracts, policy and provenance metadata. Plan cache includes schema/policy/object versions and security context. Recovery applies committed effects, not arbitrary user code.
- Async orchestration uses bounded queues, cancellation, fair workers and explicit deadlines. Synchronous invariants remain inside the atomic commit protocol; never await uncontrolled network calls under commit locks. Outbox is committed atomically with business writes.
- Historical reads, branch snapshots, preview, explain, logs, metrics, backups and derived results remain subject to authorization and retention; consider covert channels and cross-tenant timing/error leakage.
- Publish capability introspection for SDK/Studio: feature status, supported syntax, version, limits and permission-aware catalog. Unsupported operation returns explicit error, not silent degradation.
- Each milestone requires ADR, threat model delta, format/version migration, positive/negative tests, property/concurrency tests, crash/recovery tests, benchmark comparison with feature disabled, full relevant native OS matrix and user documentation. Record p50/p95/p99, throughput, RSS, CPU, IO, errors, storage overhead and recovery time.
- Run full-cycle validation per VartaDB_Testing_Validation_Protocol.md if present; if absent, draft and obtain owner review before using it as a permanent release gate. Never loosen existing gates. Record PASS/FAIL/NOT RUN/BLOCKED with exact evidence; required NOT RUN/BLOCKED prevents acceptance. Require independent review and owner approval at phase boundaries.
- Design targets are hypotheses. Validate real workloads (financial ledger, inventory/ERP, multi-tenant SaaS, migration, operational analytics, AI-assisted workflows). Compare equivalent security/durability configurations and explicitly state test limits. Never market planned features as shipped or universally unique.

## 10B. Financial Mission-Critical & National Infrastructure roadmap (v1.5)

Status: mandatory target roadmap for the optional FMC deployment profile; not shipped, certified, or approved by any financial institution. VartaDB remains a general-purpose database. BI-FAST-like interparticipant settlement is a reference workload, not a reproduction of Bank Indonesia's internal system. Existing P0–P5, M0–M21, EP/TD/AI/UP/RD identifiers and S01–S12 gates are preserved. FMC does not block ordinary developer releases unless a shared prerequisite is affected; no FMC production claim before all gates pass.

### Dependency-driven execution backlog

| ID | Deliverable | Dependencies | Mandatory acceptance evidence |
|---|---|---|---|
| FMC01 | Financial correctness contract: fixed-point decimal/integer monetary types, overflow, currency/rounding policy, strict serializability, explicit isolation/durability introspection | P2.5; M15; TD02 | reference arithmetic, write skew, predicate conflicts, real-time ordering, concurrent debit, property tests; no float for monetary accounting |
| FMC02 | Durable request/outcome registry: scoped idempotency keys, canonical payload digest, atomic result with commit, authenticated status inquiry, retention and retry contract | P2 idempotency; FMC01 | same-key replay same effect; changed payload rejected; timeout before/after commit, restart, concurrent duplicates, expiry and reconciliation |
| FMC03 | Native financial primitives: append-only ledger, balanced postings per currency, account constraints, atomic transfer, compensating entries, transactional outbox | FMC01–02; TD02; EP05; M14 | total debit equals credit; no unauthorized mutation; no overdraft where prohibited; rollback, reversal, CDC deduplication, cross-language parity |
| FMC04 | Shared-nothing consensus replication: vetted Raft implementation/library, durable WAL majority acknowledgment, replicated catalog, leader fencing, snapshots and membership changes | M16; FMC01–02 | model-check protocol; partition, stale leader, power loss, torn write, disk full, snapshot transfer, joint membership, crash during acknowledgment; no acknowledged loss within declared fault model |
| FMC05 | Multi-site HA: 5 data-bearing voters distributed 2/2/1, topology-aware placement, verified read routing, failover and failback | FMC04 | each single-site loss, asymmetric network partition, minority write rejection, RPO/RTO measured, capacity under N-1, latency with remote quorum; no silent durability downgrade |
| FMC06 | Cross-shard transactions: replicated coordinator decisions, durable prepare/commit, strict serializability, deadlock/retry handling, recovery of in-doubt transactions, atomic CDC visibility | FMC01–05; M16 | crash at each prepare and decision boundary, coordinator failover, retry, reconfiguration during transaction, no partial transfer or inconsistent reads |
| FMC07 | Secure operations: key-provider/HSM integration, encryption, least privilege, dual control, signed releases, SBOM, supply-chain checks, tamper-evident audit with external anchors | existing section 9; TD04/06/07; FMC04 | key rotation/revocation, restore with keys, compromised admin drills, audit truncation detection, independent security review, no bypass through SQL/VartaQL/VartaScript |
| FMC08 | Resilience and cyber recovery: independent immutable backup, PITR, verified restore, deterministic logical recovery, integrity scrubbing and reconciliation, guarded rolling upgrade | FMC03–07; M14; RD01 where qualified | restore to isolated cluster, recovery drill, silent corruption, incompatible versions, restore/replay correctness, failback, reconciliation; backup is not replication |
| FMC09 | Financial Benchmark Suite and operational readiness: synthetic payment workload, topology-aware load generator, fault injection, performance and correctness reports | FMC01–08; TD05 | 72-hour soak, peak/stress, hot accounts, bulk credit, duplicate storms, mixed CDC, overload recovery, all invariants and resource bounds |
| FMC10 | Independent validation and staged deployment: reporting pilot, CDC shadow, isolated parallel settlement simulation, controlled approved production pilot, final go/no-go | FMC01–09 | independent security/correctness review, service SLO evidence, operational runbooks, 24/7 support, reconciliation, rollback rehearsal and institutional approval; required FAIL/BLOCKED/NOT RUN prevents promotion |

FMC01–03 extend local enterprise work under P3A/P3B (M15/TD02); FMC04–06 extend P3C/M16. FMC07–08 harden the shared platform; FMC09–10 form a dedicated P3-FMC qualification gate after dependencies, not a renumbering of existing releases. P4/P5 experiments are not prerequisites unless explicitly promoted through an ADR. Execution is incremental and must not bypass P2.5 or P2.6.

### Reference deployment

```mermaid
flowchart TD
    P["Participant connectors"] --> G["Redundant secure gateways"]
    G --> A["Active-active payment applications"]
    A --> R["Redundant VartaDB routers"]
    R --> L["Settlement leader / transaction coordinator"]
    L --> X["Site A: 2 data-bearing voters"]
    L --> Y["Site B: 2 data-bearing voters"]
    L --> Z["Site C: 1 data-bearing voter"]
    L --> O["Committed outbox / CDC"]
    O --> D["Independent analytics and audit consumers"]
    L --> B["Isolated verified recovery vault"]
```

Each consensus group has one writable leader, five durable voting replicas with majority 3/5 and independent storage; multiple groups may have different leaders. All replicas maintain their own persistent state, not a shared SAN. Start with one settlement group, separately scale proxy directory, reporting and audit. Introduce sharding only after FMC06 and performance evidence. Routers and metadata services must be redundant; catalog/control-plane consensus must not create a single point of failure. Protect against correlated site, power, network and credential failures; site geography and RTT are owner decisions. A single site loss leaves at least three voters, conditional on remaining connectivity and health. Loss of quorum stops authoritative writes. No automatic fail-open, asynchronous financial commit, or promotion of stale replicas. Strong reads must use a proven linearizable mechanism; stale follower reads are opt-in only for non-authoritative workloads.

### Transaction and security contracts

- Acknowledge only after complete transaction effects and outcome are durably committed by the required quorum and visible according to strict serializability. Replication and transaction layers must agree on ordering; use a reviewed ADR, never a bespoke unreviewed consensus protocol. Raft alone does not provide cross-shard atomicity.
- Ledger, balances, reference registry and outbox participate in the same atomic transaction. External delivery remains at-least-once with consumer deduplication. No external calls inside commit locks; fraud approval and participant authentication remain application responsibilities. No claim of end-to-end exactly-once messaging.
- Canonical keyed outcome binds tenant, operation and payload; reject mismatches; retain outcome for the approved retry/reconciliation horizon; never silently accept expired keys as new payments.
- Ledger corrections are compensating postings, not rewriting history. Rule changes require versioning, validation against existing data, authorization and audit. Independent reconciliation checks conservation and duplicate financial effects. Tamper evidence does not imply absolute immutability against all administrators.
- Strictly separate OLTP and analytics resource budgets; use admission control, bounded queues, priority classes and backpressure; never sacrifice integrity for throughput. Explicitly reject unsupported profile combinations from all interfaces through the shared IR/policy path.
- Recovery vault uses independent credentials/failure domains; encrypt, verify restore and preserve audit evidence. Maintain residency policies, operational separation, privileged access controls and safe key rotation.
- Portable core remains one Rust codebase; initial multi-site qualified deployment may be Linux-only with explicit supported matrix; other platforms must not be advertised as qualified until tested.

### Benchmark and qualification targets (proposed, not measured or regulatory requirements)

| Metric | Initial PoC target / condition |
|---|---|
| Sustained committed business transfers | 5,000 TPS for 72 hours |
| Peak | 15,000 TPS; initial 15-minute burst, benchmark ADR to refine |
| Stress | 30,000 offered TPS; bounded rejection and recovery rather than promise all commit |
| Database settlement latency | p99 <= 20 ms in normal declared metro topology; separately report remote quorum latency |
| Availability | 99.999% end-to-end service objective, not inferred from database or a short test |
| RPO | 0 acknowledged commits within declared durability and single-site failure model |
| RTO | target <= 30 seconds single-site failure including routing/recovery; regional and cyber recovery measured separately |
| Correctness | zero lost acknowledged commits, duplicate financial effects, unbalanced postings, unauthorized writes or split-brain in tested model |

Use synthetic realistic interparticipant transfers with exact amounts, hot-account skew, mixed reads/writes, bulk payments, duplicate requests, fraud-decision stubs, status inquiries and CDC. Measure completed business transfers separately from SQL statements, WAL records and offered load. Report p50/p95/p99/p99.9, errors/aborts, retries, queue depth, memory, CPU, fsync, network RTT, replication lag, disk and recovery time; publish topology, seed, workload, security settings and build commit. Benchmark durable security-enabled configurations only for qualification. Validate data size beyond RAM, N-1 capacity and noisy-neighbor isolation. Model-based tests and independent reconciliation must compare acknowledged outcomes with ledger state after every injected failure. A short benchmark cannot establish annual availability.

### Promotion, migration and governance
- FMC profile requires all ten gates, independent review, service-level acceptance by deployment owner, verified support lifecycle and operational approval. No claim of BI certification. Evaluate applicable BI requirements with authorized institution/legal specialists before any production use.
- Pilot: non-critical reports -> read-only CDC shadow -> isolated settlement simulation -> approved limited production with a single authoritative writer -> separately authorized cutover. No dual independent authoritative settlement. Compare counts, balances, postings, reference outcomes and lag; define cutover, rollback, reconciliation and evidence preservation before migration. Never use actual payment data without authorization.
- ADRs required for consensus, storage durability, isolation, distributed commit, idempotency, ledger semantics, topology, recovery and threat model. Reuse existing core components; no competing engine or bypass of shared typed IR. Update VartaQL/SQL/VartaScript specs before exposing any new syntax; examples are not normative until approved.
- Before P3 starts, merge FMC IDs into docs/IMPLEMENTATION_PLAN.md with exact dependencies, evidence and status; retain S01–S12 unchanged. Track planned/implemented/verified independently. All required NOT RUN, FAIL or BLOCKED gates block the relevant qualification.
- Public references for the use case: BI infrastructure https://www.bi.go.id/en/fungsi-utama/sistem-pembayaran/ritel/infrastruktur/default.aspx ; PADG 3/2026 https://www.bi.go.id/id/publikasi/peraturan/Pages/PADG_032026.aspx . These do not prescribe the VartaDB topology or benchmark targets.

## 11. Performance, reliability and portability

### Proposed targets, not measured results
Reference P1 host: 8 logical CPU cores, 16 GiB RAM, local NVMe, release build; test on declared actual hardware. 1 million documents, approximately 1 KiB each, uniform and skewed access. Warm up 60s, measure 180s, repeat three times. Report all trials and errors. Embedded and loopback TLS server separately; clients 1, 8, 32, 64; distinguish read/write mixes, cold/warm caches and synchronous vs memory mode. Never publish incomparable memory/durable figures as equivalent.

| Workload | P1 provisional target |
|---|---|
| Memory primary-key read, 32 clients | ≥ 50k ops/s, p99 ≤ 5 ms |
| Disk-profile warm primary-key read, 32 clients | ≥ 20k ops/s, p99 ≤ 10 ms |
| Disk synchronous single-record write, 8 clients | ≥ 500 ops/s, p99 ≤ 50 ms |
| Indexed range, 100 results | p99 ≤ 30 ms |
| Replay 100k post-checkpoint ~1 KiB records | ≤ 30 s on reference host |
| 60-minute mixed workload | No crash, unexpected errors or unbounded growth |

Targets are engineering budgets; report misses honestly, investigate and record tradeoffs. Never relax durability or authorization to meet numbers. P2 benchmark target: dataset at least 4× configured cache size, without loading full dataset into RAM; P3 scale target 1 TB+ only after measured validation. Compare against appropriately configured PostgreSQL/document/KV systems for compatible workloads and publish methodology.

### Portability matrix
P1: Linux x86_64 and aarch64, macOS aarch64, Windows x86_64. macOS x86_64 and Windows ARM64 as CI capacity allows, without claiming tested support. Linux/macOS/Windows native CI checks for filesystem locking, path handling, atomic replacement, synchronization and graceful shutdown. P2 consider FreeBSD and mobile/embedded targets separately. Cross-compilation alone is not evidence of runtime support. Single Rust codebase with small platform adapters; documented hardware/OS minimums chosen during Phase 0.

## 12. Observability and operations

- Structured tracing, request IDs, query duration and status, active snapshots, queue depth, WAL bytes/sync latency, recovery progress, cache usage, memory/connection quotas.
- Health vs readiness separate; disk corruption or unavailable key prevents readiness; graceful shutdown stops admissions, drains bounded operations, completes/aborts work correctly.
- Document config precedence (explicit CLI/config/environment; no secrets in routine logs), secure defaults, data directory layout, upgrade and rollback limitations.
- P1 manual backup/restore and inspect. P2 metrics endpoint, online backups/PITR, compaction controls and alerts. Operator runbook for disk full, key loss, corruption, timeout and unknown commit.
- P1 no telemetry sent externally by default.

## 13. Acceptance tests and milestones (agent backlog)

| ID | Deliverable | Gate |
|---|---|---|
| M0 | Workspace, CI, ADRs, threat model, protocol/VartaQL/SQL fixtures, shared IR ADR, README | fmt, clippy, tests pass; design review; no fake features |
| M1 | Values, catalog and memory storage | CRUD/property tests; duplicate/missing/type errors; bounded sizes |
| M2 | MVCC and transaction coordinator | Read-own-writes, snapshot visibility, conflict/rollback, atomic concurrent visibility, model-based tests |
| M3 | WAL/manifest/checkpoint/recovery and encryption | Kill/restart tests before/after sync/publication; frame truncation/corruption; disk-full injection; encrypted sentinel test; no lost acknowledged commit |
| M4a | VartaQL, shared IR and executor | Language specification L01–L13, L15–L17, L21–L24 (see section 7B), grammar fixtures, parser fuzz, plan equivalence scan vs index, typed parameters, resource limits and cancellation |
| M4b | SQL S1 frontend over shared IR | L14, SQL-01–SQL-04 and SQL-06; no duplicate execution path |
| M5 | Secure sessions, server, SDK, CLI | TLS/auth/RBAC tests and e2e examples, unauthorized transaction access denied; remote secure defaults |
| M6 | Backup/restore, limits, audit, benchmarks, portability | Restore checksums/logical equivalence, overload tests, actual OS matrix, benchmark reports |
| M7 | P1 release candidate | All required gates pass; docs, known limitations, security review, artifact reproducibility; label developer preview |

M1–M4b may be subdivided; integrate incrementally. Internal test-only bypasses must not be reachable in production builds. At each milestone test first or alongside implementation. Explicitly test negative and adversarial cases. M3 requires a reviewed encryption ADR; M5 requires all P1 security requirements before network release; M6/M7 require SQL-01 through SQL-07 including cross-language security and SDK/CLI tests.

### Standard verification
```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test --workspace --no-default-features
cargo build --workspace --release
```
Add dependency audit/deny, fuzz, property and concurrency model tests (e.g. proptest, Loom where appropriate), CI integration and crash harness. Record exact commands and outcomes, not just “tested”. If feature combinations are mutually exclusive, document and independently test supported configurations. Do not fake benchmark outputs or call a test passing without running it.

## 14. Instructions for coding agents

Treat this document as product and architecture direction. Create an AGENTS.md in the project containing the following persistent rules and link to this PRD. Preserve the original PRD; record changes as ADRs and propose material scope changes.

1. Inspect repository first. If empty, initialize M0; if existing, inventory and preserve user changes. Never overwrite unrelated files or delete data. Never publish or push without owner authorization.
2. Create docs/IMPLEMENTATION_PLAN.md with task IDs, dependencies and completion status; docs/adr/ with decision records; docs/STATUS.md with current baseline, tests, risks, next step. Keep these updated in each iteration.
3. Resolve routine reversible design details independently and write them down. Escalate irreversible format/security changes, license choice and significant scope changes. Do not implement a later phase just to fill a checklist.
4. For an empty repository begin M0 → M1 → M2 → M3 → M4a → M4b → M5. For the current repository resume the first incomplete Phase 2.5 gate from Development Plan v2.1; reuse evidenced passing work and close missing requirements in dependency order. After S01–S12 pass, execute VQL01–VQL15 in section 7B; do not start P3 until both gates and owner approval. Each milestone must compile and contain runnable tests; do not replace unfinished functions with misleading success or production TODO stubs. Explicit UNSUPPORTED errors are allowed for future-phase features.
5. Work in small coherent changes. Use isolated temporary test databases. Add regression tests for failures. Never log secrets, weaken auth, disable fsync, suppress tests or invent results to pass.
6. For every task report: changed files, requirements covered, commands/results, known gaps, security/correctness implications and next task. Prefer concise diffs, stable APIs and deterministic fixtures.
7. Track token/time usage when the environment exposes it; stop at a safe checkpoint if budget is exhausted. Preserve actionable handoff notes. Agent output does not substitute for independent security and correctness review.
8. Acceptance precedence: security and data integrity > compatibility > correctness of supported semantics > performance > feature count. Any contradiction in PRD gets an explicit ADR and conservative behavior.

### Current kickoff for Codex / Antigravity
Use VartaDB_Antigravity_Phase_2_6_Master_Prompt.md for v1.6 stabilization. Use VartaDB_Antigravity_Roadmap_Update_Prompt.md for the v1.4 reconciliation and VartaDB_FMC_Roadmap_Integration_Prompt.md for the v1.5 integration. Section 10B governs FMC target requirements. The older kickoff in section 10 of Development Plan v2.1 remains applicable only to unfinished Phase 2.5 tasks. Do not restart M0 or treat repo milestone completion as PRD acceptance. The plan controls remediation execution; this PRD controls product requirements, and the reconciled language specification v0.4 controls language semantics consistent with section 7B. Material conflicts require an ADR and owner review.

### Definition of Done
A feature is done only when its supported behavior is implemented, documented, covered by positive and negative automated tests, validated by actual CI/local results, and has no known violation of durability/security guarantees. A release requires independent review and a documented supported-platform/feature matrix. Prototype, developer preview, production candidate and enterprise readiness must never be conflated.

## 15. Open owner decisions
- FMC deployment topology, fault model, data retention, settlement SLO, benchmark hardware, independent reviewers and pilot owner; no actual BI-FAST deployment is assumed.
- License and commercial/open-source strategy (no final license assumed).
- VartaQL trademark/domain availability and formal prior-art review not yet evaluated; no first-in-world claim.
- Initial target customer and real workload to validate benchmark targets.
- Available engineering budget, hardware and review resources.
- Production security certification, availability requirements and geographic deployment needs.
- Which PostgreSQL drivers, ORM and BI tools should be prioritized for P3 interoperability; which migration dialects are required thereafter. Basic SQL S1 is already decided and mandatory.

These do not prevent starting Phase 2.5 with provisional internal defaults. Do not claim external validation of the product name, market, performance or security.

**End of PRD**
