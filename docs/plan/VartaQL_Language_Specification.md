# VartaQL Language Specification

Version 0.2-draft | Companion to VartaDB PRD v1.3 and Development Plan v2.1 | 2026-12-09

Normative for P1 unless explicitly marked P2+. This is a proposed design, not an implemented language or a claim of global novelty. VartaQL replaces the working name VQL; use .vql extension and protocol identifier vartaql. Retain existing working legacy syntax where safely equivalent; do not silently change results. No permanent compatibility promise before the first public release. VartaQL is a declarative DSL, not executable Python. Keywords and identifiers are case-sensitive.

## 0. Implementation reconciliation (Phase 2.5)

Baseline commit `39cd6264e955128cb667a9671904440ec603b98d`. This spec defines the target, not a claim of implementation. Keep crate `varta-vql` and extension `.vql`; use VartaQL in public documentation. Accept legacy protocol identifier only via explicitly documented version negotiation. Do not silently rename public APIs.

| Observed legacy surface | Normative target | Migration obligation |
|---|---|---|
| `.limit(n)` | `.take(n)` | Alias only with identical ordered semantics; fixtures for both |
| Fixed-slot QueryStmt fields | Ordered, typed pipeline IR | Preserve stage order; reject unsupported composition rather than reorder |
| `.group_by(...)` / `.agg(...)` | `.group(...)` / `.aggregate(...)` | Keep compatible aliases; verify group keys, empty/null/overflow, naming |
| Inner equality join | Explicit typed joins and aliases | Preserve existing inner form; add left join only with correct semantics |
| Legacy select field list | Projection with aliases and nested paths | Bind only visible fields; reject ambiguous identifiers |
| Existing VQL-only parser/executor | VartaQL and SQL S1 on same policy-aware IR | Shared binder, authorization, plan and execution; language-specific null/missing rules |

Before changing parser behavior, capture existing fixture outputs under a legacy dialect/version. If fixed-slot execution conflicts with ordered stages, do not silently map it; either explicitly retain a versioned legacy execution profile or reject unsupported order with migration guidance. Add normalized IR golden tests and cross-language semantic tests. Contracts and guarded changes must be server-enforced and not parser-only. Section 6 syntax remains provisional until ADR and grammar fixtures; semantics are required. New features must return explicit unsupported errors until truly implemented.

## 1. Design goals

- Left-to-right, composable transformations; each stage sees only the output of its predecessor.
- Simple CRUD without mandatory ceremony; optional typed contracts for reusable production queries.
- Shared typed IR and executor with SQL, preserving explicit differences in semantics.
- No ambient filesystem, shell, network, arbitrary code evaluation or unbounded recursion.
- Distinguish read, write, catalog, transaction and streaming effects. Compile and authorize effects rather than trust caller declarations.
- Future differentiator: combine enforceable contracts, guarded mutation intents, snapshot context and multi-model operations. Individual ideas have precedents; validate usability and novelty independently.

## 2. P1 examples

```vql
create collection users
create index users.age
users.insert({"_id": "u1", "name": "Ayu", "age": 28})
users.get($id)
users.where(age >= $min_age).sort(age desc).take(10).select(name, age)
users.where(address.city == "Surabaya").select(name, city = address.city)
users.where(_id == $id).update({"age": 29})
users.where(_id == $id).delete()
```

Each line is a separate request; multiline whitespace within one query is allowed. A bare collection is a read query. An unsorted query has unspecified order. get returns zero or one record in the common result envelope. No silent upsert. Update patches top-level fields; _id immutable. Mutations require a nonempty where expression, authorization and a server-side affected-row cap; tautological filters do not bypass the cap. No mutation after projection, sort or take in P1.

## 3. Core grammar (EBNF)

Quoted terminals are literal tokens; braces mean repetition, brackets optional. EOF mandatory. Lexer longest-match operators; ASCII identifiers [A-Za-z_][A-Za-z0-9_]* excluding reserved keywords, JSON double-quoted strings and JSON numeric lexical syntax. Backtick-quoted identifiers support arbitrary nonempty UTF-8 names with doubled backticks for escaping; identifier matching is exact, never silently normalize. Whitespace insignificant; // comments until newline outside strings; no semicolon or multiple statements.

```ebnf
request = statement EOF ;
statement = ddl | txn | read | insert | update | delete ;
ddl = "create" "collection" name | "create" "index" name "." name ;
txn = "begin" | "commit" | "rollback" ;
read = name { stage } | name "." "get" "(" value ")" ;
stage = "." ("where" "(" expr ")" | "select" "(" projection {"," projection} ")" |
              "sort" "(" order {"," order} ")" | "take" "(" uint ")") ;
projection = path | name "=" path ;
order = path ["asc" | "desc"] ;
insert = name "." "insert" "(" object ")" ;
update = name filter {filter} "." "update" "(" object ")" ;
delete = name filter {filter} "." "delete" "(" ")" ;
filter = "." "where" "(" expr ")" ;
expr = disjunction ;
disjunction = conjunction {"or" conjunction} ;
conjunction = negation {"and" negation} ;
negation = "not" negation | predicate ;
predicate = "(" expr ")" | path cmp value |
            "is_null" "(" path ")" | "is_missing" "(" path ")" ;
cmp = "==" | "!=" | "<" | "<=" | ">" | ">=" ;
path = name {"." name} ;
value = scalar | object | array | parameter ;
scalar = string | number | "true" | "false" | "null" ;
object = "{" [string ":" value {"," string ":" value}] "}" ;
array = "[" [value {"," value}] "]" ;
parameter = "$" identifier ;
name = identifier | quoted_identifier ;
```

Parser dispatches on method tokens; read and mutation share prefixes, classified by terminal effect. Reserved words include all literal keywords and stage names above; quoted names permit collisions. uint is nonnegative decimal integer within configured limit. Repeated object keys, duplicate projection output names and duplicate parameter definitions are errors. Projection of nested path without alias uses last component as output name. One canonical spelling per operator: take, not limit; group and aggregate (P2), not group_by/agg. No arbitrary user-defined method names.

## 4. Type and value semantics

Types P1: bool, i64, f64 (finite), string UTF-8, bytes (bound typed value), null, arrays and objects. Missing is an internal absence marker, not a storable value. Static checking where catalog schema known; flexible collections receive runtime checks. No implicit int/float or string/numeric conversion. Numeric literal with decimal/exponent is f64; integer literal must fit i64. Reject overflow, nonfinite floats, malformed UTF-8; normalize negative zero for equality and indexing. Structured value comparisons rejected P1 except null/missing tests. Strings compare by UTF-8 byte order; no locale collation until separately specified. Bool equality only, no relational bool comparison.

Field paths resolve object keys in order; missing intermediate or null intermediate yields missing; non-object non-null intermediate raises TYPE_ERROR. A present null leaf is null. Strict schema unknown top-level field fails bind. Flexible unknown field produces missing. All referenced fields, including hidden filters/order keys, must be authorized.

### Predicate logic
Use three-valued predicate truth T/F/U. Comparisons involving null or missing yield U; is_null true only for present null; is_missing true only for absence. WHERE keeps T only. NOT U = U. AND: F dominates, T AND T is T, otherwise U. OR: T dominates, F OR F is F, otherwise U. Both operands must be valid predicates; dynamic type mismatches fail when evaluated, not silently false. Evaluate operands left-to-right with logical short-circuit for decisive F AND / T OR; optimizer must not introduce or erase observable runtime errors. This replaces the previous false-on-null design.

### Pipeline semantics
- Each stage transforms the previous result; projection removes unselected fields. A later reference to a removed field is a bind error even on flexible source. Alias is visible only to subsequent stages. Example: users.select(name).sort(age desc) is invalid.
- Sort supports multiple keys; null/missing last for both directions, missing after null; type-incompatible present keys fail. Equal keys break ties using internal stable record ID (not returned unless selected). Sort comparator and index comparator must agree for optimized scans.
- take(0) yields empty; negative or excessive values reject. Repeated take is allowed. take before sort differs from sort before take. Optimizer cannot move a filter across take unless equivalence including errors is proven.
- Projection omits missing fields, preserves explicit null. Result metadata describes known types or dynamic types. SQL maps missing to NULL and has its own sorting defaults.
- Pagination beyond P1 requires snapshot-bound cursor, sort keys and ID, authorization revalidation, expiration. No implicit stable order for unsorted results.

## 5. Effects, parameters and execution

Represent each compiled statement as typed IR plus effect, schema/catalog version, parameter signature and policy obligations. Never serialize executable host code. Parameters supplied separately as typed values, not interpolated; reject missing or extra bindings. Cache plans by language version, catalog version, normalized AST, parameter types and relevant policy fingerprint; revalidate identity and permissions per execution, never cache privileges globally.

Read returns a bounded stream with explicit terminal status. On timeout/resource error, already delivered chunks are provisional, not a successful complete result. A contract requiring complete validation must buffer or use encrypted bounded spill before publishing a successful result. No partial mutation commits. Mutation outcomes include affected count and commit status; cancellation after irrevocable commit is handled by PRD UNKNOWN_COMMIT rules.

P1 default server policy applies to both SQL and VartaQL: statement size, depth, memory, deadlines, concurrency, rows scanned/returned, write cap. Request overrides only tighten policy. EXPLAIN is read-only metadata and must not execute mutation or disclose unauthorized fields. Error codes include INVALID_QUERY, TYPE_ERROR, UNKNOWN_FIELD, RESOURCE_LIMIT, FORBIDDEN, UNSUPPORTED_FEATURE, CONFLICT; return byte offsets and safe suggestions. No secrets in messages.

## 6. P2+ extension designs (not P1 grammar)

The following are proposed syntax and semantic requirements; implement extensions only after a dedicated ADR and conformance fixtures. P2 contracts are mandatory release features; advanced cross-model features are gated by PRD phases.

### Typed reusable query and execution contract (P2)
```vql
query get_customers(min_age: int) -> List<{name: string, age: int}>:
    contract:
        access = read_only
        timeout = 200ms
        memory = 64MiB
        max_rows = 1000
    customers.where(age >= $min_age).take(100).select(name, age)
```
Register immutable versioned definitions through authorized administrative API; no registration side effect of ordinary reads. Invocation binds typed inputs and validates output shape; catalog changes invalidate plans. List denotes bounded result sequence, not unbounded allocation. Optional fields and nullable fields must be distinct types; define formal grammar before implementation. Effective policy is intersection of server, tenant, principal and contract; permissions never broaden. Count returned rows separately from scanned rows; deadline includes admission and execution; bounded allocation accounts for all operators. A deadline is cooperative before irrevocable commit, not a guarantee of hard real-time interruption. Include audit fingerprint and actual resource counters.

### Joins, aggregates and nested shapes (P2)
```vql
orders.where(status == "paid")
      .group(customer_id)
      .aggregate(revenue = sum(amount), transactions = count())
      .where(revenue > 1000000)
      .sort(revenue desc)

orders.join(customers, on = orders.customer_id == customers._id, type = "left")
      .select(customer = customers.name, amount = orders.amount)
```
Group yields grouped relation consumed by aggregate; keys retained in output. Define empty input, nulls, overflow and decimal rounding; count() counts rows, sum ignores null/missing and returns null on empty group. Explicit aliases disambiguate self joins; SQL and native join use same physical operators. Nested shapes require declared relationship, explicit cardinality, correlated binding and limits; no implicit Cartesian products.

### Guarded mutations (P2 single node; P3+ distributed only after review)
```vql
change deactivate_customers:
    target:
        customers.where(last_login < date("2025-01-01"))
    action:
        update(status = "inactive")
    guard:
        max_affected = 500
        require_preview = true
        require_approval = true

preview deactivate_customers
```
Definition registers intent only; preview never commits, sends events or consumes external side effects. Produce bounded redacted diff/count and opaque server-issued preview ID. Approval is a distinct authenticated action by an authorized approver; enforce separation of duties where configured. Server stores expiry, principal/tenant/branch, intent version and canonical parameter digest, policy/catalog epoch, exact target IDs and versions or equivalent validated snapshot dependency, approved guards. Execution by ID requires reauthorization, one-use consumption atomic with durable mutation commit, idempotency key and outcome lookup. Any changed target, added matching row, schema/policy change or expired approval causes stale-preview rejection and requires new preview. P2 conservative single-node approach: compare collection mutation epoch under serialized commit coordinator, re-evaluate target/diff and guards, reject any epoch mismatch. No time-of-check/time-of-use gap. SQL and VartaQL both pass through the same mutation policy; raw SQL cannot bypass required preview. Approval artifacts are sensitive and must be protected and expired.

### Assertions and context (P2/P3)
```vql
transaction:
    accounts.get($sender).decrement(balance, $amount)
    accounts.get($receiver).increment(balance, $amount)
    ensure accounts.get($sender).balance >= 0
```
P2 only record-local invariants with conflict protection; cross-record/predicate invariants require serializable validation or equivalent protected read sets (P3). Guard positive amount, distinct accounts, currency and overflow. No arbitrary loops. Assertions fail atomically; U is failure. Read-result assertions require full validation before successful terminal status.

```vql
context(snapshot = $timestamp, branch = "production", timeout = 500ms):
    orders.where(status == "paid").aggregate(total = sum(amount))
```
P3 historical snapshots read-only, explicit retention and unavailable snapshot errors; branch authorization independent of source; consistency names only when supported and tested. Context cannot weaken policy or change transaction snapshot mid-transaction.

### Multi-model and agent governance (P2–P4)
- P2: orders.watch(from=$cursor) concept, committed CDC at-least-once, bounded backlog, explicit expired offset, reauthorize on delivery.
- P3: orders.as_of($timestamp), temporal retention, branching and snapshot provenance.
- P4: users.traverse(friends, depth=3) with visited/cycle and expansion budgets; products.nearest($embedding, k=10) with dimensions, metric, exact/approximate mode and deterministic ties; no unauthorized candidate leakage.
- P4: delegated AI identities, registered read-only contracts, approvals and audit. AI-generated declarations cannot grant privileges; tool output and stored data are untrusted. Apply the same obligations to all frontends.

## 7. Conformance and release gates

Fixture dataset users: u1 age 28, u2 age null, u3 age absent, u4 age 35, u5 age 28; names equal IDs. Strict/flexible separate fixtures.
| ID | Input / scenario | Expected |
|---|---|---|
| L01 | users.where(age >= 25).sort(age desc).take(2).select(_id) | u4, u1 |
| L02 | users.where(not age == 28).sort(_id) | u4 only |
| L03 | users.where(is_null(age)) | u2 only |
| L04 | users.where(is_missing(age)) | u3 only |
| L05 | users.select(name).sort(age desc) | UNKNOWN_FIELD |
| L06 | users.where(age > "twenty") | TYPE_ERROR |
| L07 | users.take(0) | empty success |
| L08 | users.where(_id == $id).delete() without binding | invalid parameter error, no mutation |
| L09 | users.delete() | INVALID_QUERY, no mutation |
| L10 | users.select(x = age, x = name) | invalid duplicate projection |
| L11 | unauthorized filter or sort field | FORBIDDEN, no disclosure |
| L12 | sorted take before/after filtering | distinct results per pipeline |
| L13 | two statements in one request | INVALID_QUERY |
| L14 | equivalent SQL/VartaQL non-null query | same result and equivalent plan |
| L15 | scan vs index, same snapshot | same ordered result or same error |
| L16 | cancellation and write conflict | atomic rollback or documented unknown commit |
| L17 | oversized nesting/literal/array | bounded error, no panic |
| L18 P2 | declared contract exceeds tenant policy | tighter policy enforced |
| L19 P2 | preview then concurrent matching insert | stale preview, no writes |
| L20 P2 | approval replay, expiry, different tenant, SQL bypass | denied |
| L21 P2 | stream terminal error | never reported as complete success |

Automated grammar golden tests, formatter roundtrip AST, fuzz parser and evaluator, property test optimizer equivalence, negative security tests, mixed-language transactions and crash recovery. Maintain semantic version and feature manifest; version negotiation explicit; reject unsupported versions. Stable 1.0 language only after compatibility tests, reference docs, formatter and LSP diagnostics. No silent semantic changes.

Usability gate: test 15+ developers (include SQL and Python backgrounds), counterbalanced tasks in SQL and VartaQL using same schemas/datasets; measure correct completion rate, time, errors, perceived ease. Proposed goal: median task time 20% lower on CRUD/nested tasks without lower correctness; report actual results and uncertainty, not fabricated scores.

## 8. Agent implementation order
Phase 2.5 S02/S04: inventory existing parser/AST and golden fixtures; review grammar, lexer ambiguity, typed IR and policy ADRs, fixture schema and version manifest. Do not reinitialize the repository.
M4a: implement P1 parser, binder, evaluator and read stages, then mutations; run L01–L17.
M4b: SQL S1 adapter and cross-language conformance; no second execution engine.
P2: registered typed contracts, guarded mutation and join/aggregate, with separate threat review and L18–L21.
P3/P4: context, temporal, graph/vector and agent governance only after phase gates.
This document supersedes old VQL grammar as the target; preserve explicitly versioned legacy behavior or provide migration diagnostics; PRD controls release scope and storage/security guarantees. Any unresolved extension syntax is not accepted until specified.
