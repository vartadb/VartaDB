# VartaQL Language Specification — Version 0.4

**Version:** `0.4-draft` | **Date:** `2026-12-10` | **Phase Gate:** **Phase 2.6 (`VQL01`/`VQL02`)**  
**Governing Product Authority:** [VartaDB_PRD_V5.md](../../plan/VartaDB_PRD_V5.md) (**v1.6**, Section 7, 7A, 7B `LS01–LS18`)  
**Supersedes:** [VartaQL_Language_Specification.md](../../plan/VartaQL_Language_Specification.md) (`0.2-draft`) upon Owner Sign-Off (`VQL01`)  
**Related Spec Suite:** [VartaQL_Formal_Grammar.ebnf](VartaQL_Formal_Grammar.ebnf) · [VartaQL_Type_System.md](VartaQL_Type_System.md) · [VartaQL_Execution_Semantics.md](VartaQL_Execution_Semantics.md) · [VartaQL_Security_Model.md](VartaQL_Security_Model.md) · [VartaQL_SQL_Compatibility_Matrix.md](VartaQL_SQL_Compatibility_Matrix.md) · [VartaQL_Conformance_Test_Suite.md](VartaQL_Conformance_Test_Suite.md) · [ADR-0013](../../adr/0013-vartaql-v0.4-ls01-ls18-resolutions.md)

> **Missing Input Disclosure:** During `VQL01` consolidation (`2026-12-10`), `VartaQL Language Specification (Revised).md` (`v0.3-draft`) and `VartaQL_Spec_v0.3_Redline.md` were absent from the local repository (`/Users/daniel/DEV/VARTADB`). All normative design resolutions `LS01–LS18` from PRD v1.6 Section 7B and existing `0.2-draft` specifications have been consolidated here; the absent `v0.3`/`redline` crosswalk slots in [ADR-0013](../../adr/0013-vartaql-v0.4-ls01-ls18-resolutions.md) remain `PENDING_INPUT` until provided by the owner. No speculative semantics are invented.

---

## 0. Scope, Stability & Phase Gating

VartaQL (`.vql`, protocol language identifier `vartaql`) is a declarative, statically/dynamically typed query and data-manipulation language compiled with **SQL S1/S2** into one shared bound intermediate representation (`varta-ir`). It is **not** a general-purpose scripting runtime (`VartaScript` / `EP03` and all `P3`/`P4` features remain gated until Phase 2.5 + Phase 2.6 exit and explicit owner approval).

- **P1 Core Scope:** Single-statement requests, collection/index/table DDL (`DROP` incl.), transaction control (`begin`/`commit`/`rollback`), KV `.get($id)`, composable typed pipeline stages (`.where`, `.sort`, `.take`, `.select`), `.insert`, filtered bounded snapshot `.update`/`.delete`, Kleene 3-valued logic, `EXPLAIN`, and bounded error-safe streaming.
- **P2 Production Scope:** Explicit aliases, `join` (inner/left), `.group`/`.aggregate`, computed projections/expressions/casts, `decimal`/`date`/`timestamp` (feature-gated), `.where`/ordered bounded `.update`/`.delete` + `get`-addressed writes, record-local `ensure` assertions, immutable versioned `query` contracts, and atomic `change`/`preview`/approval guarded mutations.
- **P3/P4 Proposed Scope (Unimplemented — returns `UNSUPPORTED_FEATURE`):** `context(...)`, temporal `.as_of(...)`, multi-record cross-partition invariants, `.traverse(...)`, `.nearest(...)`, `VartaScript` procedures/triggers, and autonomous agent delegations.

---

## 1. Lexical Structure & Request Framing (`LS01`, `LS02`, `LS03`)

### 1.1. Request Unit (`LS01`)
1. One transport request (`/v1/query`, `Session::query`, CLI batch line) MUST contain **exactly one** complete statement (`statement EOF`).
2. Multiline whitespace inside a single statement is permitted.
3. Stacked or semicolon-separated statements in a single request MUST be rejected with `INVALID_QUERY`.
4. Interactive CLI/REPL (`vartadb shell`) accumulates multiline input until the parser observes a complete statement or explicit execute terminator; future block/script syntax (`VartaScript`) will use explicit `end`/brace delimiters — **never blank lines** as statement terminators.

### 1.2. Whitespace, Comments & Resource Bounds
- Whitespace (`' '`, `'\t'`, `'\r'`, `'\n'`) is insignificant outside string/quoted-identifier literals.
- Line comments `// ...` extend to newline or `EOF`; nested/block comments are rejected or deferred unless explicitly specified in `VQL02`.
- Default lexer/parser resource caps (`VqlLimits`): max query bytes `64 KiB`, max tokens `4096`, max AST nesting depth `64` (`RESOURCE_LIMIT` on exceedance; never panic).

### 1.3. Identifiers, Escaping & Contextual Keywords (`LS03`)
- **Case sensitivity:** Keywords and identifiers are strictly case-sensitive.
- **Unquoted identifiers:** `[A-Za-z_][A-Za-z0-9_]*` excluding hard reserved keywords.
- **Backtick-quoted identifiers:** `` `...` `` permit any nonempty UTF-8 sequence (including spaces, punctuation, or keyword collisions). Literal backticks inside quoted names are escaped by doubling (`` `` `` -> `` ` ``). Identifiers are matched exact byte-for-byte (NFC normalization is **not** performed silently; reject malformed UTF-8).
- **Hard Reserved vs Contextual Keywords (`LS03`):**
  - *Hard reserved keywords (P1):* `create`, `drop`, `collection`, `index`, `begin`, `commit`, `rollback`, `explain`, `true`, `false`, `null`, `and`, `or`, `not`, `is_null`, `is_missing`, `asc`, `desc`.
  - *Contextual method/operator names (valid as unquoted field names in path positions; never ambiguously parsed as stages unless preceded by `.` or statement lead):* `get`, `where`, `select`, `sort`, `take`, `insert`, `update`, `delete`, `join`, `group`, `aggregate`, `union`, `date`, `timestamp`, `decimal`, `bytes`, `cast`, `if`, `else`, `exists`, `in`, `contains`, `as`, `change`, `preview`, `approve`, `query`, `contract`, `ensure`, `transaction`, plus P2 legacy aliases (`limit`, `group_by`, `agg`) only when legacy mode is negotiated.
- **No bare tautology tricks (`LS02`):** Literal booleans `true` and `false` are valid boolean predicates (`users.where(true)`), whereas literal-to-literal comparisons (`1 == 1`) remain rejected in P1 (`INVALID_QUERY` / `UNSUPPORTED_FEATURE` until P2 general expressions). Even `where(true)` remains bounded by server `max_affected_rows` and collection authorization.

### 1.4. Canonical Operators & Legacy Dialect Negotiation (`LS03`, `LS18`)
- Canonical spellings in v0.4: `.take(n)`, `.group(keys...)`, `.aggregate(specs...)`.
- Legacy spellings from `0.1`/`0.2-draft` (`.limit(n)`, `.group_by(...)`, `.agg(...)`) MUST ONLY be accepted when the caller negotiates explicit dialect profile `vartaql/0.2-legacy` (or compatible header/config) OR produces an actionable migration diagnostic (`MIGRATION_DIAGNOSTIC` / `UNSUPPORTED_FEATURE`) explaining the canonical syntax.
- `vartadb format` (formatter) MUST reject or preserve (never silently rewrite) legacy fixed-slot stage orderings unless provably semantically equivalent.

---

## 2. Grammar & Precedence Summary

Normative machine-checked EBNF is defined in [VartaQL_Formal_Grammar.ebnf](VartaQL_Formal_Grammar.ebnf).

### Expression Precedence (lowest → highest)
1. Logical disjunction: `or` (left-associative, short-circuit on `True`)
2. Logical conjunction: `and` (left-associative, short-circuit on `False`)
3. Logical negation: `not` (prefix unary)
4. Predicates & comparisons: `==`, `!=`, `<`, `<=`, `>`, `>=`, `is_null(path)`, `is_missing(path)` (non-associative; no chained `a < b < c`), plus P2 `in`, `contains`
5. Additive (`+`, `-`) *(P2 only — rejected with `UNSUPPORTED_FEATURE` in P1)*
6. Multiplicative (`*`, `/`, `%`) *(P2 only — `UNSUPPORTED_FEATURE` in P1)*
7. Unary prefix (`-`, `+`) *(P2 numeric expressions; P1 allows negative numeric literals `-42`, `-3.14` directly)*
8. Primary expressions: `scalar`, typed constructor (`bytes("hex:...")`, P2 `decimal("...")`, `date(...)`, `timestamp(...)`), `parameter` (`$ident`), `path`, `cast(...)` (P2), parenthesized `( expr )`

---

## 3. Feature & API Version Negotiation (`LS18`)

Clients negotiate protocol and language versions explicitly via `/v1/capabilities` and request fields:
- `language = "vartaql"`, optional `language_version = "0.4"` (defaults to negotiated engine capability; unknown major/minor versions return `UNSUPPORTED_VERSION`).
- `GET /v1/capabilities` exposes truthful runtime status (`VERIFIED` vs `UNSUPPORTED`) for every language level (`vartaql_p1`, `vartaql_p2_expr`, `vartaql_p2_decimal`, `vartaql_p2_temporal`, `sql_s1`, `sql_s2`, `query_contracts`, `guarded_mutations`). Parsers MAY recognize future syntax only to return clear phase-aware `UNSUPPORTED_FEATURE`, never silent success.

---

## 4. Structured Error & Diagnostic Codes (`LS17`)

Every error includes structured `code`, `message` (redacted of secrets/hidden paths), optional safe `span { start_byte, end_byte }`, and server `request_id`.

| Code | Phase | Retryable? | Meaning & Precedence |
|---|---|---|---|
| `UNAUTHENTICATED` | P1 | No | Missing/expired/invalid credentials or bearer token |
| `FORBIDDEN` | P1 | No | Principal lacks permission on collection, DB, contract, hidden field, or policy action (**opaque; must not leak existence of hidden names/rows — `LS06`/`L11`**) |
| `INVALID_QUERY` | P1 | No | Lexical/syntax error, missing/extra param binding, duplicate alias/key, unfiltered write, invalid P1 predicate |
| `UNKNOWN_FIELD` | P1 | No | Field absent in strict schema or dropped by prior `.select(...)` stage (only emitted **after** authorization succeeds!) |
| `AMBIGUOUS_REFERENCE` | P2 | No | Unqualified or colliding column/alias across `join` relations (`LS09`) |
| `TYPE_ERROR` | P1 | No | Incompatible operand/sort/key type, invalid path intermediate (non-object non-null), NaN/infinity, invalid UTF-8 |
| `NUMERIC_OVERFLOW` | P2 | No | Checked `i64` or `Decimal` overflow / division by zero (`LS04`/`LS05`) |
| `CONSTRAINT_VIOLATION` | P2 | No | Unique, `NOT NULL`, FK, or schema `FieldConstraint` failure on commit |
| `ASSERTION_FAILED` | P2 | No | `ensure` predicate evaluated to `False` or `Unknown` (`LS15`) |
| `CONTRACT_VIOLATION` | P2 | No | Contract caller binding, effect, or strict output validation mismatch (`LS12`) |
| `RESOURCE_LIMIT` | P1 | Conditional | Token/depth/memory/scan/`max_affected_rows`/`max_result_rows`/spill budget exceeded |
| `DEADLINE_EXCEEDED` | P1 | Check outcome | Request timeout before irrevocable commit |
| `CANCELLED` | P1 | Check outcome | Client/operator cancellation signal |
| `CONFLICT` | P1 | Yes | Snapshot Isolation write-write conflict, existing resource (`ALREADY_EXISTS` for duplicate DDL), or stale guarded mutation preview/replay (`L19`/`L20a`/`L20b`) |
| `ALREADY_EXISTS` | P1 | No | Duplicate collection/table/index/database/contract `(name, version)` |
| `NOT_FOUND` | P1 | No | Target collection, contract version, or P2 `.get(...)`-addressed mutation record does not exist (`LS11`) |
| `SNAPSHOT_EXPIRED` | P2 | New txn | Snapshot/cursor GC horizon exceeded |
| `INVALID_CURSOR` | P2 | New query | Malformed, tampered, or policy-mismatched pagination cursor (`LS08`) |
| `UNKNOWN_COMMIT` | P1 | **Lookup only** | Transport/disk sync interrupted during commit (**MUST reconcile via `/v1/idempotency/{request_id}`, never blind replay**) |
| `UNSUPPORTED_VERSION` | P1 | No | Negotiated language/protocol version unsupported |
| `UNSUPPORTED_FEATURE` | P1 | No | Valid recognized syntax or P3/P4 feature not implemented in current engine |

**Precedence Rule:** Resource admission bounds (`max_query_bytes`, lexer `max_tokens`, `max_expr_depth`) → Authentication → Syntax/Binding/Schema checks (strict schema fields) → **Authorization (`FORBIDDEN`, before exposing existence/values of hidden fields or data)** → Type/Runtime evaluation (`TYPE_ERROR`, `NUMERIC_OVERFLOW`) → Commit coordinator invariants (`CONFLICT`, `CONSTRAINT_VIOLATION`, `ASSERTION_FAILED`).
