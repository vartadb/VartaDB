# VartaDB — Product Requirements & Engineering Specification

**Version:** 1.0 | **Date:** 2026-12-08 | **Status:** Proposed, implementation-ready for Phase 0–1  
**Audience:** Codex, Antigravity, engineering agents, maintainers  
**Canonical branding:** VartaDB; executable `vartadb`; query language VQL (working name); file extension `.vql`.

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
2. Python-inspired composable, typed VQL pipelines with a predictable execution plan.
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
| P1 MVP / developer preview | Single process, embedded + server, document + KV logical access, VQL subset, primary/secondary indexes, snapshot transactions, memory and disk, WAL/recovery, TLS/auth/RBAC, limits, backup/restore, benchmark | Production certification, cluster, SQL compatibility, graph/vector, arbitrary scripts |
| P2 production candidate | Hardening, scalable storage and compaction, bounded hybrid cache, joins/aggregation, tenant isolation, CDC, online index build, metrics, point-in-time recovery, SDKs | Global distribution, full Oracle compatibility |
| P3 advanced | Replication via consensus, partitioning, failover, optional serializable isolation, temporal queries, branching, SQL interoperability | Unverified multi-region guarantees |
| P4 differentiated platform | Graph/vector, HTAP, policy-governed AI access, WASM sandbox, edge synchronization, residency policies | Universal consistency/latency promises |

P1 is a real working single-node engine, **not production-ready**. Release order is dependency-driven; do not start later phases while earlier correctness gates fail. Timelines and Codex token consumption are not commitments; track work per milestone and revise after P0. For a small team using agents, P1 may take months; enterprise maturity takes substantially longer.

## 3. Architecture

```mermaid
flowchart TD
    A["Embedded API / Server API"] --> B["Session, auth and quotas"]
    B --> C["VQL parser and binder"]
    C --> D["Planner and executor"]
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
  varta-vql/             # tokenizer, parser, AST, validation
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
Dependency direction must remain acyclic: types → lower-level modules → core → server/CLI. Proposed crates include tokio, serde, thiserror, tracing, rustls, argon2, a vetted AEAD library, and axum or equivalent. Select versions and license-compatible dependencies in P0; document why, pin lockfile and run dependency checks. Use a portable native filesystem API first. Avoid a full SQL parser or heavyweight external database engine for P1.

## 4. Data model and catalog

- Hierarchy: engine → databases → collections → records. P1 supports one database per engine, multiple collections, one security domain.
- Document records map unique string field names to typed values: null, bool, signed 64-bit integer, finite float64, UTF-8 string, bytes, array, object. Preserve integer exactness; reject NaN/infinity, duplicate keys, excessive nesting and out-of-range values. JSON transport uses tagged representations for bytes and integers not safely representable in JavaScript; define canonical encoding fixtures.
- Each record has immutable unique string `_id` (client-supplied or generated UUID), reserved system metadata not user-writable. KV is document access by primary key, not an independent consistency domain.
- Optional collection schema: field type, required, nullable; unknown fields allowed unless strict mode enabled. Validate on commit as well as initial input. No silent coercion.
- Missing and null are distinct. Missing field comparisons are false except explicit `is_missing`; null equality is explicit via `is_null`. In P1 ordinary comparisons with null/missing return false; boolean expressions operate on booleans only.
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

## 7. VQL — Varta Query Language

Design a deliberately constrained, declarative Python-inspired DSL, not Python execution. Method pipelines compose operations; bindings are typed; no string interpolation or eval. VQL is the primary native query language. SQL interoperability is a separate future adapter with a documented subset.

### P1 syntax examples (normative intent)
```vql
create collection users
create index users.age

users.insert({ "_id": "u1", "name": "Ayu", "age": 28 })
users.get($id)
users.where(age >= $min_age and name != "Blocked")
     .select(_id, name, age).sort(age desc).limit(20)
users.where(_id == $id).update({ "age": 29 })
users.where(_id == $id).delete()

begin
users.where(_id == $id).update({ "age": 30 })
commit
```
Transaction commands map to a server/embedded session transaction, not a global engine transaction. Every standalone mutation has an implicit single transaction. Insert rejects duplicate ID; update patches fields, no implicit upsert; delete only matches filtered records. Unfiltered mutation is forbidden in P1. Enforce affected-row limits before committing, rather than silently mutating a partial selection. API includes typed parameters separately. No arbitrary Python/UDF, shell calls, network access or filesystem access from VQL.

### Minimum grammar (P1)
```ebnf
statement = create_collection | create_index | insert | get | query | update | delete | "begin" | "commit" | "rollback" ;
create_collection = "create" "collection" identifier ;
create_index = "create" "index" identifier "." identifier ;
insert = identifier "." "insert" "(" object ")" ;
get = identifier "." "get" "(" value ")" ;
query = identifier [where] [select] [sort] [limit] ;
update = identifier where "." "update" "(" object ")" ;
delete = identifier where "." "delete" "(" ")" ;
where = "." "where" "(" expression ")" ;
select = "." "select" "(" identifier {"," identifier} ")" ;
sort = "." "sort" "(" identifier ["asc" | "desc"] ")" ;
limit = "." "limit" "(" integer ")" ;
expression = or_expr ;
or_expr = and_expr {"or" and_expr} ;
and_expr = atom {"and" atom} ;
atom = "(" expression ")" | "not" atom | identifier comparator value | "is_null" "(" identifier ")" | "is_missing" "(" identifier ")" ;
comparator = "==" | "!=" | ">=" | "<=" | ">" | "<" ;
value = literal | parameter ;
parameter = "$" identifier ;
```
Use ASCII identifier tokens for P1 and JSON-style double-quoted strings; object/array literals follow JSON structure, with typed parameters supported as entire values. Newlines/whitespace outside strings are insignificant; one API request contains one statement, no multi-statement injection. CLI may execute separate lines/statements via explicit session. Lexer returns byte spans, structured diagnostics and bounds token/depth limits. Type mismatch raises TYPE_ERROR; define exact numeric comparison semantics in conformance fixtures (P1 no implicit int/float mixing). Sorting uses source fields even when not projected; missing/null ordering documented and ID tie-break deterministic. No implicit result order promised for unsorted reads.

### Query execution
- AST → binder (collection/field/parameter/authorization validation) → logical plan → physical plan → bounded executor. For flexible schemas validate actual value types where needed. Authorize projected and filtered fields.
- P1 scan and index lookup/range, filter, projection, deterministic sort, limit. Query EXPLAIN exposed through API without running mutations.
- Stream pages/chunks with backpressure. Sorting may materialize up to configured memory; return RESOURCE_LIMIT if exceeded. P2 spill-to-disk under encrypted storage policy, joins/grouping/aggregates, cost-based planner and statistics.
- P2 example, not yet accepted by P1 parser: `orders.where(status == "paid").group_by(customer_id).agg(total=sum(amount)).sort(total desc)`.
- P3/P4: temporal, graph traversal, vector nearest-neighbor, analytical pipelines. Any extensions require normative grammar and compatibility tests.

## 8. Interfaces and deployment

### Embedded Rust API (shape; finalize in P0 ADR)
```rust
let db = Engine::open(config).await?;
let session = db.authenticate(credentials).await?;
let result = session.query("users.where(age >= $min).limit(20)", params).await?;
let tx = session.begin().await?;
// tx.query(...).await?; tx.commit().await?;
```
Use explicit Session and Transaction types, bounded streaming results, no public unauthenticated superuser path. Embedded mode defines host application as trusted OS principal; protect against untrusted inputs, not hostile code inside the same process.

### Network API
- HTTP JSON over TLS, versioned /v1, loopback default. Transport-independent request ID, parameters, session/transaction handle, pagination/streaming, error code. No secrets in URL. No plaintext remote bind; development-only loopback plaintext requires explicit opt-in and warning.
- Endpoints: POST /v1/auth/login, /v1/query, /v1/transactions, /v1/transactions/{id}/query, /commit, /rollback; GET /v1/health and /v1/ready (minimal public metadata); privileged /v1/admin routes separately authorized. Document request/response and OpenAPI or equivalent schema in P1.
- Transaction IDs are unguessable, bound to principal/session, expired and quotas enforced. Authentication token expiry/revocation checked per request.
- Stable error codes: INVALID_QUERY, TYPE_ERROR, NOT_FOUND, ALREADY_EXISTS, UNAUTHENTICATED, FORBIDDEN, CONFLICT, RESOURCE_LIMIT, DEADLINE_EXCEEDED, STORAGE_ERROR, CORRUPTION, UNKNOWN_COMMIT, UNSUPPORTED_VERSION, INTERNAL. Redact stack traces and internals from clients.
- CLI commands: `vartadb init`, `serve`, `query`, `backup`, `restore`, `inspect`; credentials via protected interactive input or secure file, never command arguments. Rust SDK P1, Python/JS SDK P2, other languages later. Admin GUI not P1 requirement.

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
| SEC-07 | Query authorization before execution and at commit for writes; parameterized parser, bounded token/depth/size | Injection/fuzz tests; revoked writer cannot commit |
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
| M0 | Workspace, CI, ADRs, threat model, protocol/VQL fixtures, README | fmt, clippy, tests pass; design review; no fake features |
| M1 | Values, catalog and memory storage | CRUD/property tests; duplicate/missing/type errors; bounded sizes |
| M2 | MVCC and transaction coordinator | Read-own-writes, snapshot visibility, conflict/rollback, atomic concurrent visibility, model-based tests |
| M3 | WAL/manifest/checkpoint/recovery and encryption | Kill/restart tests before/after sync/publication; frame truncation/corruption; disk-full injection; encrypted sentinel test; no lost acknowledged commit |
| M4 | VQL and executor | Grammar fixtures, parser fuzz, plan equivalence scan vs index, parameter binding, limit and cancellation tests |
| M5 | Secure sessions, server, SDK, CLI | TLS/auth/RBAC tests and e2e examples, unauthorized transaction access denied; remote secure defaults |
| M6 | Backup/restore, limits, audit, benchmarks, portability | Restore checksums/logical equivalence, overload tests, actual OS matrix, benchmark reports |
| M7 | P1 release candidate | All required gates pass; docs, known limitations, security review, artifact reproducibility; label developer preview |

M1–M4 may be subdivided; integrate incrementally. Internal test-only bypasses must not be reachable in production builds. At each milestone test first or alongside implementation. Explicitly test negative and adversarial cases. M3 requires a reviewed encryption ADR; M5 requires all P1 security requirements before network release.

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
4. Begin with M0 and a minimal vertical slice M1 → basic M2 → M3 → M4 → M5. Each milestone must compile and contain runnable tests; do not replace unfinished functions with misleading success or production TODO stubs. Explicit UNSUPPORTED errors are allowed for future-phase features.
5. Work in small coherent changes. Use isolated temporary test databases. Add regression tests for failures. Never log secrets, weaken auth, disable fsync, suppress tests or invent results to pass.
6. For every task report: changed files, requirements covered, commands/results, known gaps, security/correctness implications and next task. Prefer concise diffs, stable APIs and deterministic fixtures.
7. Track token/time usage when the environment exposes it; stop at a safe checkpoint if budget is exhausted. Preserve actionable handoff notes. Agent output does not substitute for independent security and correctness review.
8. Acceptance precedence: security and data integrity > compatibility > correctness of supported semantics > performance > feature count. Any contradiction in PRD gets an explicit ADR and conservative behavior.

### Initial prompt for Codex / Antigravity
```text
Read VartaDB_PRD.md completely and treat it as the product specification.
Inspect the current repository. Implement milestone M0 first, followed by M1
only if M0 gates pass. Create AGENTS.md and the required implementation plan,
ADRs, threat model and status documents. Use a single portable Rust workspace.
Do not implement future features prematurely or weaken security/durability.
Run the specified verification commands, fix failures within scope, and
report actual results, remaining risks and the next checkpoint. Ask for
owner decisions only for irreversible or material product changes.
```

### Definition of Done
A feature is done only when its supported behavior is implemented, documented, covered by positive and negative automated tests, validated by actual CI/local results, and has no known violation of durability/security guarantees. A release requires independent review and a documented supported-platform/feature matrix. Prototype, developer preview, production candidate and enterprise readiness must never be conflated.

## 15. Open owner decisions
- License and commercial/open-source strategy (no final license assumed).
- Public VQL naming and version policy; trademark/domain availability not yet evaluated.
- Initial target customer and real workload to validate benchmark targets.
- Available engineering budget, hardware and review resources.
- Production security certification, availability requirements and geographic deployment needs.
- Whether SQL compatibility after P2 is needed for migration or only selected connectors.

These do not prevent starting M0/M1 with provisional internal defaults. Do not claim external validation of the product name, market, performance or security.

**End of PRD**
