# VartaQL Language Specification

Version 0.3-draft | Companion to VartaDB PRD v1.3 and Development Plan v2.1 | 2026-12-10

Normative for P1 unless explicitly marked P2+. This is a proposed design, not an implemented language or a claim of global novelty. VartaQL replaces the working name VQL; use `.vql` extension and protocol identifier `vartaql`. Retain existing working legacy syntax where safely equivalent; do not silently change results. No permanent compatibility promise before the first public release. VartaQL is a declarative DSL, not executable Python. Keywords and identifiers are case-sensitive.

---

## 0. Implementation reconciliation (Phase 2.5)

Baseline commit `39cd6264e955128cb667a9671904440ec603b98d`. This spec defines the target, not a claim of implementation. Keep crate `varta-vql` and extension `.vql`; use VartaQL in public documentation. Accept legacy protocol identifier only via explicitly documented version negotiation. Do not silently rename public APIs.

| Observed legacy surface | Normative target | Migration obligation |
|---|---|---|
| `.limit(n)` | `.take(n)` | Alias only with identical ordered semantics; fixtures for both |
| Fixed-slot `QueryStmt` fields | Ordered, typed pipeline IR | Preserve stage order; reject unsupported composition rather than reorder |
| `.group_by(...)` / `.agg(...)` | `.group(...)` / `.aggregate(...)` | Keep compatible aliases; verify group keys, empty/null/overflow, naming |
| Inner equality join | Explicit typed joins and aliases | Preserve existing inner form; add left join only with correct semantics |
| Legacy select field list | Projection with aliases and nested paths | Bind only visible fields; reject ambiguous identifiers |
| Existing VQL-only parser/executor | VartaQL and SQL S1 on same policy-aware IR | Shared binder, authorization, plan and execution; language-specific null/missing rules |

Before changing parser behavior, capture existing fixture outputs under a legacy dialect/version. If fixed-slot execution conflicts with ordered stages, do not silently map it; either explicitly retain a versioned legacy execution profile or reject unsupported order with migration guidance. Add normalized IR golden tests and cross-language semantic tests. Contracts and guarded changes must be server-enforced and not parser-only. Section 6 syntax remains provisional until ADR and grammar fixtures; semantics are required. New features must return explicit unsupported errors until truly implemented.

---

## 1. Design goals

- **Left-to-right, composable transformations:** Each stage sees only the output shape of its predecessor.
- **Simple CRUD without mandatory ceremony:** Concise syntax for everyday operations, paired with optional typed contracts for reusable production queries.
- **Shared typed IR and executor with SQL:** Unified planning, authorization, and execution with SQL S1 while preserving explicit semantic differences at the frontend lowering layer.
- **Hermetic & bounded by default:** No ambient filesystem, shell, network, arbitrary code evaluation, or unbounded recursion.
- **Explicit effect separation:** Distinguish read, write, catalog, transaction, and streaming effects. Compile and authorize effects rather than trust caller declarations.
- **Phased multi-model differentiation:** Combine enforceable contracts, guarded mutation intents, snapshot context, and multi-model operations across P2–P4 after each phase gate passes.

---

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

### P1 operational rules
- Each line is a separate request; multiline whitespace within one query is allowed.
- A bare collection (`users`) is a read query; an unsorted query has unspecified order.
- `get` returns zero or one record in the common result envelope.
- No silent upsert. `update` patches top-level fields; `_id` is immutable.
- Mutations (`update` and `delete`) require at least one nonempty `.where(...)` expression, authorization, and a server-side affected-row cap; tautological filters (e.g., `where(true)` or `where(1 == 1)`) do not bypass the cap.
- No mutation after `select`, `sort`, or `take` in P1.

---

## 3. Core grammar (EBNF)

Quoted terminals are literal tokens; braces `{ ... }` mean zero-or-more repetition, brackets `[ ... ]` optional. `EOF` is mandatory. Lexer uses longest-match operators; ASCII identifiers `[A-Za-z_][A-Za-z0-9_]*` excluding reserved keywords, JSON double-quoted strings, and JSON numeric lexical syntax. Backtick-quoted identifiers support arbitrary nonempty UTF-8 names with doubled backticks for escaping; identifier matching is exact and never silently normalized. Whitespace is insignificant; `//` comments run until newline outside strings; no semicolons or multiple statements per request.

```ebnf
request     = statement EOF ;
statement   = ddl | txn | read | insert | update | delete ;

ddl         = "create" "collection" name
            | "create" "index" name "." name ;

txn         = "begin" | "commit" | "rollback" ;

(* P1 Read & Stage Pipeline *)
read        = name { read_stage }
            | name "." "get" "(" value ")" ;

read_stage  = "." "where" "(" expr ")"
            | "." "select" "(" projection { "," projection } ")"
            | "." "sort" "(" order { "," order } ")"
            | "." "take" "(" uint ")"
            | p2_stage ;

(* P2 Relational & Aggregation Stages — gated by P2 release *)
p2_stage    = "." "group" "(" path { "," path } ")"
            | "." "aggregate" "(" agg_item { "," agg_item } ")"
            | "." "join" "(" name "," "on" "=" join_cond [ "," "type" "=" string ] ")" ;

agg_item    = name "=" agg_func "(" [ path ] ")" ;
agg_func    = "count" | "sum" | "min" | "max" | "avg" ;
join_cond   = path "==" path ;

projection  = path | name "=" path ;
order       = path [ "asc" | "desc" ] ;

(* P1 Mutations *)
insert      = name "." "insert" "(" object ")" ;
update      = name filter { filter } "." "update" "(" object ")" ;
delete      = name filter { filter } "." "delete" "(" ")" ;
filter      = "." "where" "(" expr ")" ;

(* Expressions & Three-Valued Logic *)
expr        = disjunction ;
disjunction = conjunction { "or" conjunction } ;
conjunction = negation { "and" negation } ;
negation    = "not" negation | predicate ;

predicate   = "(" expr ")"
            | path cmp value
            | "is_null" "(" path ")"
            | "is_missing" "(" path ")" ;

cmp         = "==" | "!=" | "<" | "<=" | ">" | ">=" ;
path        = name { "." name } ;

value       = scalar | object | array | parameter | typed_lit ;
scalar      = string | number | "true" | "false" | "null" ;
typed_lit   = "bytes" "(" string ")" | "date" "(" string ")" ;
object      = "{" [ string ":" value { "," string ":" value } ] "}" ;
array       = "[" [ value { "," value } ] "]" ;
parameter   = "$" identifier ;
name        = identifier | quoted_identifier ;
```

### Grammar constraints
- Parser dispatches on method tokens; read and mutation share prefixes and are classified by terminal effect.
- Reserved words include all literal keywords and stage names above; backtick-quoted names permit collisions.
- `uint` is a nonnegative decimal integer within the configured limit.
- Repeated object keys, duplicate projection output names, and duplicate parameter definitions are errors (`INVALID_QUERY`).
- Projection of a nested path without an alias uses its last component as the output name.
- One canonical spelling per operator: `take` (not `limit`), `group` and `aggregate` in P2 (not `group_by`/`agg`). No arbitrary user-defined method names.

---

## 4. Type, path, and value semantics

### Core types (P1)
- Supported types: `bool`, `i64`, `f64` (finite), `string` (UTF-8), `bytes` (bound parameter or `bytes(...)` hex/base64 literal), `null`, `arrays`, and `objects`. `date(...)` parses ISO-8601 date strings when temporal schema support is active.
- `missing` is an internal absence marker, never a storable value.
- Static type checking applies where catalog schema is known; flexible collections receive runtime checks.
- No implicit `int`/`float` or `string`/`numeric` conversion. Numeric literals with decimal/exponent are `f64`; integer literals must fit `i64`.
- Reject integer overflow, nonfinite floats (`NaN`, `Inf`), and malformed UTF-8; normalize `-0.0` to `0.0` for equality and indexing.
- Structured value (`array`/`object`) equality/relational comparisons are rejected in P1 except `is_null` / `is_missing` tests.
- Strings compare by UTF-8 byte order; no locale collation until separately specified. `bool` supports equality (`==`, `!=`) only, no relational comparison.

### Path resolution & schema rules
- Field paths resolve object keys left-to-right:
  - **Strict schema:** All segments of `path` are validated against the collection schema at bind time. Unknown top-level or nested fields fail with `UNKNOWN_FIELD`; traversing through a non-object field fails with `TYPE_ERROR`.
  - **Flexible collection:** An absent field evaluates to `missing` (not a bind error). Traversing through a `missing` or `null` intermediate segment yields `missing`. Traversing through a non-object, non-null intermediate segment raises `TYPE_ERROR`.
- A present `null` leaf evaluates to `null`.
- All referenced fields, including hidden filter or sort keys, must pass authorization checks.

### Three-valued predicate logic (`T / F / U`)
- Truth values: `true` $\rightarrow$ `T`, `false` $\rightarrow$ `F`, comparisons involving `null` or `missing` $\rightarrow$ `U`.
- `is_null(path)` returns `T` only for a present `null` value (and `F` for `missing` or non-null).
- `is_missing(path)` returns `T` only for `missing` (and `F` for present `null` or non-null).
- `NOT` truth table: `not T = F`, `not F = T`, `not U = U`.
- `AND` truth table: `F` dominates (`F and U = F`), `T and T = T`, otherwise `U`.
- `OR` truth table: `T` dominates (`T or U = T`), `F or F = F`, otherwise `U`.
- Both operands must be valid predicates; dynamic type mismatches raise `TYPE_ERROR` when evaluated rather than returning `F`.
- Evaluate operands left-to-right with logical short-circuit for decisive `F and ...` and `T or ...`. Optimizer transformations must never introduce or erase observable runtime errors.
- **Filter & mutation rule:** `where(...)` keeps rows where the predicate evaluates to `T` only (`F` and `U` are excluded). For `update` and `delete`, only rows evaluating to `T` are mutated; rows yielding `F` or `U` remain untouched.

### Pipeline semantics
- **Stage visibility:** Each stage transforms the output shape of its predecessor. `select(...)` projects a new shape containing only selected fields/aliases; referencing any dropped field in a subsequent stage (e.g., `users.select(name).sort(age desc)`) fails at bind time with `UNKNOWN_FIELD` on both strict and flexible collections. Aliases are visible only to subsequent stages.
- **Sorting:** `sort` supports multiple keys; `null` and `missing` sort last in both `asc` and `desc` directions, with `missing` ordered after `null`. Type-incompatible present keys raise `TYPE_ERROR`. Equal keys break ties using the internal stable record ID (not emitted unless selected). Sort comparator and index comparator must agree for optimized scans.
- **Take:** `take(0)` yields an empty result; negative or excessive values reject with `INVALID_QUERY` / `RESOURCE_LIMIT`. Repeated `take` is allowed. `take` before `sort` differs semantically from `sort` before `take`; the optimizer cannot commute a filter or sort across `take` unless full equivalence (including errors) is proven.
- **Projection:** Omits `missing` fields from output objects while preserving explicit `null`. Result metadata describes known static types or dynamic types.
- **Pagination:** Beyond P1 requires a snapshot-bound cursor encoding sort keys + record ID, authorization revalidation, and expiration. No implicit stable order exists for unsorted queries.

---

## 5. Shared IR, effects, parameters, and execution

### Shared IR boundary with SQL S1
To prevent silent semantic drift between VartaQL and SQL S1 over a unified execution engine:
- **Shared Typed IR & Executor responsibilities:** Physical scan/index selection, physical join/aggregation operators, resource enforcement (timeouts, memory budgets, `max_rows`, `affected-row cap`), per-execution authorization, and atomic transaction commit/rollback.
- **Frontend Lowering & Normalization responsibilities:** Dialect-specific handling of `missing` vs `NULL` (`is_missing` vs `is_null`), default null/missing sort ordering, and canonicalization of literals/types into IR primitives.

### Execution & security invariants
- Represent each compiled statement as typed IR plus effect classification, schema/catalog version, parameter signature, and policy obligations. Never serialize executable host code.
- Parameters are supplied separately as typed values, never string-interpolated; reject missing or extra bindings.
- Cache plans by language version, catalog version, normalized AST, parameter types, and relevant policy fingerprint; revalidate caller identity and permissions on every execution—never cache privileges globally.
- Read returns a bounded stream with explicit terminal status. On timeout or resource error, already delivered chunks are provisional and must never be reported as a successful complete result. Contracts requiring complete validation must buffer or use encrypted bounded spill before emitting terminal success.
- No partial mutation commits. Mutation outcomes include affected count and commit status; cancellation after irrevocable commit follows PRD `UNKNOWN_COMMIT` rules.
- P1 default server policy applies identically to SQL and VartaQL: statement size, nesting depth, memory, deadlines, concurrency, scanned/returned row limits, and write cap. Request overrides may only tighten policy, never broaden it.
- `EXPLAIN` is read-only metadata and must neither execute mutations nor disclose unauthorized field names/statistics.
- Canonical error codes: `INVALID_QUERY`, `TYPE_ERROR`, `UNKNOWN_FIELD`, `RESOURCE_LIMIT`, `FORBIDDEN`, `UNSUPPORTED_FEATURE`, `CONFLICT`. Return byte offsets and safe suggestions without leaking secrets.

---

## 6. P2+ extension designs (provisional syntax; normative semantics)

Implement extensions only after a dedicated ADR and conformance fixtures. P2 contracts and guarded mutations are mandatory release features; P3–P4 cross-model features are gated by PRD phases.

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
- Register immutable versioned definitions via authorized administrative API; ordinary reads have no registration side effects.
- Invocation binds typed inputs and validates output shape; catalog changes invalidate cached plans.
- `List<...>` denotes a bounded result sequence. Optional fields and nullable fields must be distinct types in the formal P2 contract grammar.
- Effective policy is the strict intersection of server, tenant, principal, and contract policies; permissions never broaden.
- Count returned rows separately from scanned rows; deadlines include admission and execution time and are cooperative prior to irrevocable commit. Emit audit fingerprint and actual resource counters.

### Joins, aggregates, and nested shapes (P2)
```vql
orders.where(status == "paid")
      .group(customer_id)
      .aggregate(revenue = sum(amount), transactions = count())
      .where(revenue > 1000000)
      .sort(revenue desc)

orders.join(customers, on = orders.customer_id == customers._id, type = "left")
      .select(customer = customers.name, amount = orders.amount)
```
- `group` yields a grouped relation consumed by `aggregate`; grouping keys are retained in output.
- `count()` counts all rows in the group; `sum` ignores `null`/`missing` and returns `null` on an empty group. Overflow and decimal rounding rules must be deterministic across SQL and VartaQL.
- Explicit aliases disambiguate self-joins; SQL and VartaQL share physical join operators. Nested shapes require declared relationships, explicit cardinality, correlated binding, and bounded limits (no implicit Cartesian products).

### Guarded mutations (P2 single node; P3+ distributed after review)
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
- Definition registers intent only; `preview` never commits, emits external events, or triggers side effects. Produces a bounded redacted diff/count and an opaque server-issued preview ID.
- Approval is a distinct authenticated action by an authorized approver, enforcing separation of duties where configured.
- Server persists expiry, principal/tenant/branch, intent version, canonical parameter digest, policy/catalog epoch, exact target IDs/versions (or validated snapshot dependency), and approved guards.
- Execution by preview ID requires reauthorization, one-use consumption atomic with durable mutation commit, idempotency key, and outcome lookup. Any modified target, newly matching row, schema/policy change, or expired approval triggers stale-preview rejection (`CONFLICT`) and requires a fresh preview (preventing TOCTOU gaps).
- SQL and VartaQL pass through the identical mutation policy engine; raw SQL cannot bypass required preview/approval.

### Assertions and context (P2/P3)
```vql
transaction:
    accounts.get($sender).decrement(balance, $amount)
    accounts.get($receiver).increment(balance, $amount)
    ensure accounts.get($sender).balance >= 0
```
- P2 supports record-local invariants with conflict protection; cross-record or predicate invariants require serializable validation or protected read sets in P3.
- Guard positive amounts, distinct accounts, currency matching, and arithmetic overflow. No arbitrary loops. Assertions fail atomically; `U` evaluates as assertion failure.

```vql
context(snapshot = $timestamp, branch = "production", timeout = 500ms):
    orders.where(status == "paid").aggregate(total = sum(amount))
```
- P3 historical snapshots are read-only with explicit retention bounds and unavailable-snapshot errors; branch authorization is evaluated independently of source. `context` cannot weaken policy or mutate transaction snapshots mid-transaction.

### Multi-model and agent governance (P2–P4)
- **P2 (CDC):** `orders.watch(from=$cursor)` — committed CDC at-least-once delivery, bounded backlog, explicit expired-offset error, per-delivery reauthorization.
- **P3 (Temporal & Branching):** `orders.as_of($timestamp)`, temporal retention policies, copy-on-write branching, and mutation provenance.
- **P4 (Graph & Vector):** `users.traverse(friends, depth=3)` with visited/cycle detection and expansion budgets; `products.nearest($embedding, k=10)` with explicit dimensions, distance metric, exact/ANN mode, deterministic tie-breaking, and pre-filtering authorization so unauthorized candidates never leak.
- **P4 (Agent Governance):** Delegated AI identities restricted to registered read-only contracts, guarded approvals, and full audit trails. AI-generated declarations cannot grant privileges; tool outputs and stored data are treated as untrusted inputs across all frontends.

---

## 7. Conformance and release gates

### Conformance fixture matrix (`L01–L24`)
Base fixture dataset `users`: `u1` (`age: 28`), `u2` (`age: null`), `u3` (`age` absent/`missing`), `u4` (`age: 35`), `u5` (`age: 28`), with `name == _id`. Run against separate strict-schema and flexible-collection fixtures.

| ID | Phase | Input / scenario | Expected outcome |
|---|---|---|---|
| L01 | P1 | `users.where(age >= 25).sort(age desc).take(2).select(_id)` | `u4`, `u1` |
| L02 | P1 | `users.where(not age == 28).sort(_id)` | `u4` only (`u2`, `u3` yield `U`) |
| L03 | P1 | `users.where(is_null(age))` | `u2` only |
| L04 | P1 | `users.where(is_missing(age))` | `u3` only |
| L05 | P1 | `users.select(name).sort(age desc)` | `UNKNOWN_FIELD` |
| L06 | P1 | `users.where(age > "twenty")` | `TYPE_ERROR` |
| L07 | P1 | `users.take(0)` | Empty success |
| L08 | P1 | `users.where(_id == $id).delete()` without parameter binding | `INVALID_QUERY`, no mutation |
| L09 | P1 | `users.delete()` | `INVALID_QUERY`, no mutation |
| L10 | P1 | `users.select(x = age, x = name)` | `INVALID_QUERY` (duplicate output name) |
| L11 | P1 | Unauthorized field in `where` or `sort` | `FORBIDDEN`, no field/value disclosure |
| L12 | P1 | `sort` before `take` vs `take` before `sort` | Distinct results matching pipeline order |
| L13 | P1 | Two statements in a single request | `INVALID_QUERY` |
| L14 | P1 | Equivalent SQL S1 and VartaQL non-null query | Identical result and equivalent physical plan |
| L15 | P1 | Collection scan vs index scan on same snapshot | Identical ordered result or identical error |
| L16 | P1 | Client cancellation and concurrent write conflict | Atomic rollback or documented `UNKNOWN_COMMIT` |
| L17 | P1 | Oversized nesting, literal, or array | `RESOURCE_LIMIT` / bounded error, no panic |
| L18 | P2 | Declared contract exceeds tenant policy | Tighter tenant policy enforced |
| L19 | P2 | `preview` followed by concurrent matching `insert` | Stale preview (`CONFLICT`), zero writes |
| L20 | P2 | Approval replay, expiry, cross-tenant use, or SQL bypass | Denied (`FORBIDDEN` / `CONFLICT`) |
| L21 | P2 | Stream encounters terminal error mid-transfer | Never reported as complete success |
| L22 | P1 | `users.where(age == 28).update({"status": "ok"})` with `null`/`missing` rows | Mutates `u1`, `u5` only; `u2`, `u3` (`U`) untouched |
| L23 | P1 | `users.where(true).delete()` exceeding server `affected-row cap` | `RESOURCE_LIMIT`, zero rows deleted |
| L24 | P1 | `users.select(name).where(age > 20)` on flexible collection | `UNKNOWN_FIELD` (post-projection drop enforced) |

### Verification & usability gates
- **Automated verification:** Grammar golden tests, formatter roundtrip AST tests, parser and evaluator fuzzing, optimizer equivalence property tests (including error preservation), negative security tests, mixed SQL/VartaQL transactions, and crash recovery tests.
- **Versioning:** Maintain semantic version and feature manifest; require explicit version negotiation and reject unsupported versions. Declare `1.0` stable only after full compatibility tests, reference documentation, formatter, and LSP diagnostics are complete.
- **Usability gate:** Test 15+ developers (spanning SQL and Python backgrounds) using counterbalanced tasks in SQL and VartaQL over identical schemas and datasets. Measure correct completion rate, task completion time, error rate, and perceived ease. Target goal: $\ge 20\%$ lower median task time on CRUD and nested-path tasks without reduced correctness; report empirical results and uncertainty honestly.

---

## 8. Agent implementation order

1. **Phase 2.5 (`S02` / `S04`):** Inventory existing parser/AST and golden fixtures; review grammar, lexer ambiguity, typed IR, policy ADRs, fixture schema, and version manifest. Do not reinitialize the repository.
2. **M4a (P1 Core):** Implement P1 lexer/parser, binder, three-valued evaluator, and read stages, followed by bounded mutations; pass `L01–L17` and `L22–L24`.
3. **M4b (SQL Convergence):** Implement SQL S1 frontend adapter lowering into the shared typed IR and pass cross-language conformance (`L14`); maintain a single execution engine.
4. **P2 (Contracts & Guarded Writes):** Implement registered typed contracts, guarded mutations (`change`/`preview`/`approval`), `group`/`aggregate`/`join`, and `watch` CDC after dedicated threat review; pass `L18–L21`.
5. **P3 / P4 (Temporal, Graph/Vector, Governance):** Implement `context`, `as_of`, `traverse`, `nearest`, and delegated agent governance only after prior phase gates are signed off.

This specification supersedes legacy VQL grammar as the normative target. Preserve explicitly versioned legacy behavior or emit actionable migration diagnostics; PRD controls release scope and storage/security guarantees.