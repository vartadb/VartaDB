# VartaScript Language Specification V1

**Document:** VS-LANG-001 · **Revision:** 1.0-draft.1 · **Date:** 2026-12-16  
**Project:** VartaDB · **Milestone:** EP03, with EP01/02/04/05/06 integration boundaries  
**Status:** PROPOSED — owner and architecture approval required; not an implemented language.  
**Initiator:** Daniel Hendrawan · **Implementation language:** Rust  
**Companion documents:** VartaScript_Compiler_Architecture.md; VartaScript_Conformance_and_Testing_Specification.md.

## 1. Purpose

VartaScript is a statically typed procedural database language inspired by Python's readable syntax. Its purpose is to express reusable business logic, functions and procedures close to data, without duplicating the VartaDB transaction, query or policy engine.

Design statement: **Python-inspired simplicity, database-native programmability, Rust-powered execution.**

It is neither a Python interpreter nor a PL/SQL implementation. No CPython, Python package compatibility, arbitrary OS calls or ambient credentials are promised. VartaScript complements SQL (declarative) and VartaQL (fluent query); it does not replace either. The same catalog, semantic binder, varta-ir, transaction coordinator, security policies, audit and CDC remain authoritative.

### Evidence and baseline

This proposal is reconciled against the active Phase 3 repository baseline (`phase-3-dev` at `fc7197b`, `0.2.0-dev` workspace, immutable `v0.2.0-alpha.1` preserved). M15 SSI (`cab81fe`), M14 temporal/branches (`310b1fb`) and TD02 VartaRules (`40bcb8e`) are `OWNER_APPROVED` for Phase 3 development; TD03 VartaUndo is in local qualification on `p3/td03-vartaundo` (`ede2a10`) and awaiting final owner acceptance. EP03 is not implemented (`PLAN_AND_DRAFT` only). `SQLC01` remains `UNRESOLVED_NORMATIVE_ACCESS`; `Independent Human Reviewer` remains `PENDING`.

Source references available to the project owner:
- VartaDB_PRD_V5.md, §10A EP01–EP06 and cross-feature architectural contracts (Library item libfile_149735f7bf34819194447ccf15eead11).
- VartaDB_PRD_V6_Integration_Plan.md (Library item libfile_f6aaab9aa7788191a242dc74a62e9601).
- PRD V6 final, VartaQL v0.4 specification, SQL conformance matrix, ADR-0015 through ADR-0021 and latest Phase 3 qualification reports: reconcile with repository when implementation is authorized.

No normative ISO SQL conformance or Python compatibility is claimed. Exact Rust type and API names, SQL and VartaQL feature subsets must be verified on the approved implementation base.

## 2. Normative vocabulary and release profiles

MUST/MUST NOT define proposed mandatory contracts; SHOULD identifies recommendations; MAY identifies optional behavior only when explicitly supported. All examples below are **proposed VartaScript syntax**, not executable today. The language ID is proposed as `vartascript`, version `1.0`, source extension `.vts`. Language version is independent of DBMS version.

| Profile | Scope | Gate |
|---|---|---|
| VS-CORE | Lexer, parser, types, expressions, functions, bounded loops, diagnostics; no live DB capability | EP03-A/B |
| VS-DB | Typed static SQL/VartaQL templates, read/write procedures, common binder, caller transaction, quotas | EP03-C/D |
| VS-DEPLOY | Persistent modules, privileges, versioned activation, dependency invalidation and recovery | EP03 integration with EP06 |
| VS-TRIGGER | BEFORE/AFTER row context, one transaction, deterministic order | EP04 separately approved |
| VS-ASYNC | Durable after-commit events; scheduling, retries, leases and dead-letter | EP05 separately approved |

VS-CORE and VS-DB are the recommended initial EP03 scope; persistent deployment semantics are specified as a required contract before production exposure, not authorization to implement EP06. All profiles require qualification before capability flags advertise support. No dynamic code, imports from arbitrary files, package manager, external network, native FFI, unbounded recursion, asynchronous syntax or JIT in initial scope.

## 3. Lexical structure (VS01)

Source MUST be UTF-8. Identifiers are ASCII [A-Za-z_][A-Za-z0-9_]*, case-sensitive; identifiers in embedded queries are interpreted according to their own dialect. Unicode is allowed inside string literals and comments, not initial identifiers. Reserved keywords cannot be used as identifiers. CRLF is normalized to LF; a final newline is optional. Indentation is exactly four spaces per level. Tabs outside string literals, inconsistent dedentation or extra indentation fail at compile time. Empty lines and comment-only lines do not alter indentation. Lexer emits NEWLINE, INDENT, DEDENT, EOF; closing delimiter continuation suppresses NEWLINE only while balanced parentheses or brackets are open. Curly braces delimit named bindings and records, not statement suites. Semicolons are not statement separators.

Line comments begin with # outside strings. Double-quoted string literals support `\"`, `\\`, `\n`, `\r`, `\t`, `\u{hex}` (valid Unicode scalar only); unknown escapes fail. Triple double-quoted text is allowed for static query templates; its contents are literal, line endings normalized, no interpolation; delimiter sequence cannot appear inside such literal. Source string escapes are not SQL escapes. Integer literals are decimal digits with optional interior underscore separators; decimal literals require digits on both sides of a dot. Minus is an operator. Boolean literals `True`, `False`; null literal `None`. No implicit string concatenation, f-strings, hex integer, exponent literal, Python truthiness or Python dunder hooks.

Reserved keywords: module, record, def, procedure, read, write, let, var, if, elif, else, for, in, while, limit, break, continue, return, try, except, raise, pass, and, or, not, True, False, None. Initial type names and intrinsic namespaces are reserved. No shadowing of sql, vartaql, core, range, error, decimal or catalog namespaces.

## 4. Grammar (VS01, VS04–06, VS07–08)

EBNF; quoted tokens literal, [] optional, {} repetition; NL = NEWLINE. INDENT/DEDENT generated by lexer. Grammar below is the initial source profile, not a grammar for embedded SQL/VartaQL. Lexer and parser MUST enforce limits in companion compiler document.

```ebnf
file          = "module" qualified NL { declaration } EOF ;
qualified     = IDENT { "." IDENT } ;
declaration   = record_decl | function_decl | procedure_decl ;
record_decl   = "record" IDENT ":" NL INDENT field { field } DEDENT ;
field         = IDENT ":" type NL ;
function_decl = "def" IDENT "(" [ params ] ")" "->" type
                [ "read" ] ":" suite ;
procedure_decl = "procedure" IDENT "(" [ params ] ")" "->" type
                 ("read" | "write") ":" suite ;
params        = param { "," param } ;
param         = IDENT ":" type ;
type          = IDENT [ "[" type { "," type } "]" ] ;
suite         = NL INDENT stmt { stmt } DEDENT ;
stmt          = local NL | assignment NL | return_stmt NL | raise_stmt NL
                | "break" NL | "continue" NL | "pass" NL | call NL
                | if_stmt | for_stmt | while_stmt | try_stmt ;
local         = ("let" | "var") IDENT [ ":" type ] "=" expr ;
assignment    = IDENT "=" expr ;
return_stmt   = "return" [ expr ] ;
raise_stmt    = "raise" "error" "(" STRING "," STRING ")" ;
if_stmt       = "if" expr ":" suite { "elif" expr ":" suite }
                [ "else" ":" suite ] ;
for_stmt      = "for" IDENT "in" expr ":" suite ;
while_stmt    = "while" expr "limit" INTEGER ":" suite ;
try_stmt      = "try" ":" suite "except" IDENT "as" IDENT ":" suite ;
expr          = or_expr ;
or_expr       = and_expr { "or" and_expr } ;
and_expr      = not_expr { "and" not_expr } ;
not_expr      = "not" not_expr | comparison ;
comparison    = additive [ ("=="|"!="|"<"|"<="|">"|">=") additive ] ;
additive      = multiplicative { ("+"|"-") multiplicative } ;
multiplicative = unary { ("*"|"/"|"%") unary } ;
unary         = "-" unary | postfix ;
postfix       = primary { "." IDENT | "[" expr "]" } ;
primary       = literal | call | IDENT | list | record_value | "(" expr ")" ;
literal       = INTEGER | DECIMAL | STRING | "True" | "False" | "None" ;
call          = qualified [ "[" type "]" ] "(" [ args ] ")" ;
args          = expr { "," expr } ;
list          = "[" [ args ] "]" ;
record_value  = "{" [ binding { "," binding } ] "}" ;
binding       = IDENT ":" expr ;
```

Resolution notes: IDENT is a lexical name token; reserved type/intrinsic names are accepted only in type or intrinsic positions, never as user-defined declarations or shadowing bindings. Explicit quoted keywords in the grammar are recognized as keyword tokens. Parser distinguishes qualified calls with generic type syntax from indexed expressions by lookahead (only identifier paths followed by [type](...)); generic call syntax is reserved for documented intrinsics. No arbitrary callable expressions. Standalone call statements discard result intentionally; compiler SHOULD warn for discarded non-Unit results. No chained comparison. Record literal needs a known contextual record type or is a binding map in a query intrinsic. No trailing comma in initial grammar. Blank lines may appear between statements/declarations. Locals cannot be redeclared in the same routine; nested locals are block-scoped, loop variable is immutable and body-scoped. No mutable global variables. Function parameters and fields are immutable. Assignment targets only a declared var in scope (not field or array element). Unit permits bare return or fall-through; other routines MUST return on all reachable paths. No nested declarations, inheritance, lambdas or closures in initial version.

## 5. Type system (VS02–03)

Static type checking at deployment/compile time with conservative local type inference for let/var initializers. Public routine parameter, result and record field types required. No coercion to/from strings or boolean. Type errors must not be deferred into DB calls.

| Type | Semantics |
|---|---|
| Bool | Strict True/False; conditions must be Bool |
| Int | signed 64-bit, checked arithmetic, no wraparound |
| Decimal | Exact base-10, coefficient up to 38 digits, scale 0–18 proposed (compatible with `varta_types::Decimal` `MAX_PRECISION=38`, `MAX_SCALE=38`; `VS-DB` rejects scale > 18 if constrained by profile) |
| Text | UTF-8 immutable scalar string, byte and scalar limits; binary scalar-order comparison, no locale claim |
| Bytes | immutable byte sequence, obtained through typed bindings; no byte literal initially |
| Date | validated Gregorian calendar date, no implicit timezone |
| Timestamp | UTC instant, nanosecond precision target if shared type supports it |
| List[T] | immutable bounded collection; homogeneous type; zero-based checked indexing |
| Option[T] | explicit optional value; None is valid only with contextual Option type |
| record name | immutable named fields, structural construction with exact field set, nominal type identity |
| Unit | no data result; only return type |
| Error | immutable sanitized error metadata in handlers; no arbitrary construction except error intrinsic |

No Float, arbitrary JSON/dynamic object, map, nullable coercion, union, generic user type or reference type in initial language. A query field whose nullability cannot be proved MUST bind to Option[T]. SQL NULL maps to None for Option; VartaQL missing is NOT silently merged with SQL NULL. Initial typed bridge rejects missing unless query explicitly projects a supported normalized value via verified dialect operations. No assignment from Option[T] to T without explicit core.require or core.or_else. Option equality supported for comparable contained types; ordering/arithmetic on Option disallowed. Empty list requires contextual List type. Record literal cannot include missing or extra fields. Date/Timestamp/Bytes require explicit typed host conversions or query results; no speculative literal formats.

Integer to Decimal conversion is explicit via decimal.from_int. Int division is checked truncation toward zero; modulo has dividend sign; zero divisor is error. Int min / -1 and unary negation overflow fail; literal -9223372036854775808 accepted as special signed constant. Decimal addition/subtraction align scale; multiplication uses full precision then requires exact representability within supported precision/scale. Decimal / is prohibited: use decimal.divide(a,b,scale,mode). Rounding must be explicit; modes `HALF_EVEN`, `HALF_UP`, and `DOWN` (toward zero; mapped explicitly in `varta-script` since `varta_types::RoundingMode` currently defines `HalfEven`, `HalfUp`, and `Floor` — `DOWN` must be implemented cleanly without conflating negative `Floor` with toward-zero truncation) via constant Text argument. No implicit rounding or binary floats for financial arithmetic. Decimal equality ignores trailing zero scale. Do not emulate with Float.

Evaluation order: left-to-right operand/argument evaluation; and/or short-circuit; checked overflow/division/index errors. Scalar equality is same-type; list/record equality initially unsupported. Int/Text/Decimal/Date/Timestamp ordered; ordering across types forbidden. Text + concatenation checked against byte cap; lists not concatenated implicitly. No power operator. List indexing Int >= 0; no negative index, slicing or Python duck typing.

## 6. Functions, effects, procedures (VS06, VS09)

Routine default `def` effect = PURE. `def ... read:` may read only. `procedure ... read:` read-only; `procedure ... write:` may perform approved mutations and reads. Effect lattice PURE < READ < WRITE; routine may call only equal-or-lower-effect routines. Infer transitive actual effects and reject any declaration that understates them. No direct/indirect recursion in initial profile. Call DAG checked at compilation/deployment. No hidden write from read function, trigger callback, operator or conversion.

```python
module billing

def discount(amount: Decimal) -> Decimal:
    if amount >= 1000000.00:
        return amount * 0.10
    return amount * 0.05
```

```python
module inventory

def sum_quantities(values: List[Int]) -> Int:
    var total: Int = 0
    for item in values:
        total = total + item
    return total

def bounded_counter(n: Int) -> Int:
    var i = 0
    while i < n limit 1000:
        i = i + 1
    return i
```

For accepts List[T] or a bounded `range(start: Int, stop: Int)` yielding List[Int] with exclusive stop; no negative step in initial profile. Range materialization and iteration are charged and capped. While requires positive integer literal limit, checked against admin cap at compile time; if condition remains true after allowed body iterations, raise noncatchable resource-limit failure (not silent truncation). Each iteration additionally consumes execution fuel, including nested loops and calls. Break/continue target innermost loop only. All execution shares one deadline/budget. Pure functions cannot read clock, randomness, host environment or network. Caller must pass explicit time/seed as data where required; no implicit nondeterminism.

## 7. Database integration (VS07–08)

Only static query literals, parsed and semantically bound to shared `varta-ir` at deployment or invocation validation. Template parameters in VartaScript source use `:name` syntax (e.g., `WHERE id = :id`) with an exact named binding map (`{id: account_id}`). Because `crates/varta-sql` currently tokenizes positional `$1..$n` parameters (`SqlTokenKind::Param`) and `varta-vql` uses `$name` bindings, the `EP03-C` compile-time binder adapter MUST perform token-aware translation (preserving string/comment boundaries, never raw string interpolation) from `:name` placeholders into `varta-ir` `ValueExpr::Param` / dialect positional slots, supporting repeated `:name` occurrences cleanly. Typed values are bound through existing query APIs. A binding map contains exact parameter names, no extras/duplicates. Literal identifiers only; no dynamic identifier construction or interpolation. SQL/VartaQL syntax accepted only if supported by pinned dialect capability matrix (`varta-sql` DDL `DATE` currently maps to `FieldType::Timestamp`, so `VS-DB` projection binding must explicitly distinguish `Value::Date` vs `Value::Timestamp`). No raw query-string host intrinsic.

| Intrinsic | Effect | Contract |
|---|---|---|
| sql.query[T](literal, bindings) | READ | SELECT-only, bounded List[T], exact typed projection; T named record |
| sql.exec(literal, bindings) | WRITE | one INSERT, UPDATE or DELETE; Int affected rows |
| vartaql.query[T](literal, bindings) | READ | supported read-only VartaQL statement, same typed projection |
| vartaql.exec(literal, bindings) | WRITE | supported one mutation, Int affected rows |

Strict execution: reject multi-statements, DDL, branch control, transaction control, audit/CDC direct access, administrative commands, dynamic dispatch and unsupported statement effects. SQL/VartaQL parse/bind once through existing frontends, no duplicate query engine, no bypass through embedded text. Enforce result cap on rows and bytes *during materialization*, fail if exceeded; no silent truncation. Use explicit query LIMIT for intentional restriction. Affected-row count comes from actual statement result, not estimated plan rows. Cross-database access not in initial profile.

Example SQL (proposed placeholder syntax; verify against approved engine):

```python
module accounts

record Account:
    id: Int
    balance: Decimal

def get_account(account_id: Int) -> Option[Account] read:
    let rows = sql.query[Account](
        "SELECT id, balance FROM accounts WHERE id = :id",
        {id: account_id}
    )
    if core.len(rows) == 0:
        return None
    if core.len(rows) != 1:
        raise error("NON_UNIQUE_ACCOUNT", "Account is not unique")
    return core.some(rows[0])
```

VartaQL uses the same intrinsic contract; exact example templates must be imported from verified VartaQL v0.4 fixtures during EP03-A. Do not invent alternative method syntax now.

## 8. Transaction contract (VS09)

Every data-access invocation uses the authenticated caller's transaction/session, database, tenant and branch. Read own staged writes; consistent snapshot according to selected isolation. Routines never independently COMMIT/ROLLBACK, begin nested transactions, open another client or emit external side effects. Host standalone invocation, if approved, opens one transaction via existing engine APIs, commits only when all validations succeed, and returns a successful outcome only after commit according to configured durability. Managed invocation joins caller transaction; return is provisional until caller commits. Any noncatchable failure aborts/marks transaction rollback-only through existing coordinator. Host must not report a committed side effect on failure.

Write procedures must support Serializable when required by VartaRules or approved policy. Auto-commit isolation selection follows existing engine rules; explicit SnapshotIsolation incompatible with governing rules fails closed; do not silently upgrade an existing transaction. M15 SSI tracks the same reads/writes, including point/predicate/composite access and FK checks. Serialization conflict maps via existing Conflict/SQLSTATE 40001 contract; no hidden retry inside VM. Replay a whole invocation only under authorized host retry semantics, fresh transaction and durable request/outcome contract. No external action in retryable execution.

Transaction examples assume accounts schema with id unique and balance exact Decimal supported by engine, and active TD02 nonnegative invariant. They are not financial-production certification.

```python
module transfers

procedure transfer(sender: Int, receiver: Int, amount: Decimal) -> Unit write:
    if amount <= 0.00 or sender == receiver:
        raise error("BAD_TRANSFER", "Invalid transfer")
    let debited = sql.exec(
        "UPDATE accounts SET balance = balance - :amount WHERE id = :id AND balance >= :amount",
        {amount: amount, id: sender}
    )
    if debited != 1:
        raise error("DEBIT_REJECTED", "Debit rejected")
    let credited = sql.exec(
        "UPDATE accounts SET balance = balance + :amount WHERE id = :id",
        {amount: amount, id: receiver}
    )
    if credited != 1:
        raise error("CREDIT_REJECTED", "Credit rejected")
    return
```

If credit fails, debit MUST NOT persist. Constraint checks and VartaRules run on the same governing commit paths, including guarded mutations and query contracts. No automatic privilege elevation. VartaUndo remains a separately authorized compensation workflow; no script builtin approving or bypassing undo. Temporal read and branch capabilities use current policy and retention pins; no branch merge or historical write. DDL/rule mutation/undo execution not expressible through VS-DB write templates.

## 9. Errors (VS10)

Proposed intrinsic `raise error(code: Text, message: Text)` produces UserError. Codes are literal ASCII identifiers up to 64 characters; messages must be literal sanitized public text up to 256 bytes. Compile check; no user data in error text. `except UserError as e` is the only catchable class in initial profile, allowed only in PURE routines (including their transitive callees). e.code and e.message available as Text. No bare except, finally, rethrow or generic exception swallowing. All numeric, index, resource, cancellation, authentication, authorization, SQL/parser, transaction/rule, I/O and corruption errors are noncatchable in V1. In write/read routines any UserError also escapes; caller transaction is not partially committed. This intentionally conservative contract avoids ambiguous partial effects.

```python
module validation

def positive(n: Int) -> Int:
    if n <= 0:
        raise error("NOT_POSITIVE", "Must be positive")
    return n

def safe_positive(n: Int) -> Int:
    try:
        return positive(n)
    except UserError as e:
        return 0
```

Compile diagnostics contain stable VS code, source byte span, line/column, safe message and suggestions. Runtime errors carry VS code and correlation ID; underlying shared ErrorCode/SQLSTATE preserved where applicable. No invented ISO SQLSTATE assignment: use existing mapping and documented extension policy approved by project. Debug detail restricted/redacted; never expose masked rows or credentials.

## 10. Standard intrinsics (initial whitelist)

| Signature | Contract |
|---|---|
| core.len(List[T]) -> Int | item count |
| core.len(Text) -> Int | Unicode scalar count, not grapheme count |
| range(Int,Int) -> List[Int] | capped exclusive upper bound; empty if stop <= start |
| core.some(T) -> Option[T] | wrap value |
| core.require(Option[T]) -> T | noncatchable missing error |
| core.or_else(Option[T], T) -> T | returns contained value or default; arguments eager |
| decimal.from_int(Int) -> Decimal | exact conversion |
| decimal.divide(Decimal,Decimal,Int,Text) -> Decimal | explicit scale and rounding |

No implicit builtin file, sleep, logging, HTTP, shell, time, eval, dynamic import or random access. Future deterministic libraries require spec, effect metadata and review.

## 11. Modules and deployment (VS12, VS19; EP06)

One module path per source file, named routines unique within module; fully qualified routines allowed only for approved catalog dependencies. No file imports. Initial VS-CORE/DB qualification may use compile/test harness, not production catalog DDL. Persistent activation requires approved EP06 adapter: versioned immutable source hash, language/profile/ABI, effect metadata, dependency versions, authorization grants, atomic activation and previous version rollback by activation pointer. Existing invocations pin exact code version while rechecking execution authorization and compatible catalog version. New invocations resolve current activation. Invalid dependencies fail before side effects. Schema/policy/rule changes cannot be bypassed using stale bytecode. Export capability metadata with safe visibility; no production syntax CREATE SCRIPT/CALL asserted until separate SQL integration decision.

## 12. Resource and security contract (VS13–14)

Invoker security only; routine creation/execution permission is separate from underlying query permissions and does not convey privileges. Recheck authorization through engine at execution/commit as required by security policy. No SECURITY DEFINER in V1. All query outputs respect tenant/branch isolation, row policies and field masking. Masked data may not influence returned results, errors or profiling beyond engine policy; test predicate and aggregate leakage. Use engine policy semantics, not a second evaluator.

Proposed default caps (owner to approve; effective limit = minimum of tenant, admin, session, routine and transaction limits): source 256 KiB, AST nodes 50,000, parse depth 128, call depth 32, list/loop bound 10,000, instruction fuel 1,000,000, VM live value bytes 16 MiB, result rows 1,000, result bytes 4 MiB, query calls 100, deadline 5 seconds. No cap is a measured performance guarantee. Charge nested calls, string/list creation, host inputs/outputs and query work; enforce existing engine scan/write/transaction limits separately. Actual allocation accounting includes metadata and checked sizing, not just nominal payload. Cancellation at safe points; no indefinite wait during planning, query execution or commit. Writer cancellation after durable commit reports outcome via existing idempotent status inquiry rather than pretending rollback.

## 13. Triggers and async extensions (VS11, VS15; separately gated)

EP04 proposed trigger profile: BEFORE and AFTER row event, bounded OLD/NEW context, deterministic order, cycle/recursion and row limits, same initiating transaction. V1 language does not define trigger installation syntax or NEW field mutation rules until EP04 ADR. Recovery replays committed effects, not trigger code. EP05 proposed transactional outbox atomically records after-commit event; leased scheduler, retry/backoff, idempotency and dead-letter behavior. No event from aborted transactions. Delivery is at-least-once within documented retention, never promise exactly-once external effects. No arbitrary network/filesystem from synchronous code. Trigger scheduling is outside initial VS-CORE/VS-DB.

## 14. Debugging and compatibility (VS18–19)

Source span trace with routine/version/correlation IDs, effect class, counts, elapsed time, fuel and budget outcomes (no raw secrets or sensitive values). Explain/query plans subject to existing permissions. Stable language version, strict feature negotiation; unknown version/profile returns explicit unsupported error. Bytecode format version independent of source version; recompile from verified source on ABI change. Additive features behind capability flags; incompatible grammar/semantics requires version bump and migration tests. Do not advertise Python compatibility or SQL:2023 Core.

## 15. Requirement register and owner decisions

| ID | Topic | Initial scope |
|---|---|---|
| VS01–06 | Grammar, types, expressions, control flow, bounded loops, routines | VS-CORE |
| VS07–10 | SQL/VartaQL, transaction and error integration | VS-DB |
| VS11 | Triggers | EP04 deferred |
| VS12 | Modules/catalog | Logical module CORE; durable deployment EP06 gate |
| VS13–14 | Security and quotas | All |
| VS15 | Scheduler/outbox | EP05 deferred |
| VS16 | Rules/guard/undo interoperability | No bypass, tests; no new undo/guard APIs |
| VS17 | Compiler/VM | Companion architecture |
| VS18–19 | Diagnostics, versioning | All |
| VS20 | Conformance and qualification | Companion testing spec |

Owner decisions before implementation: approve Python-like indent grammar and effect declarations; approve exact Decimal range and mapping; approve parameter placeholder contract; approve VS-CORE then VS-DB rollout and catalog handoff; approve caps and performance budget; designate reviewer and test runners; approve exact dependency bases and ADR ID. No production implementation, merge, release or later milestone authorization is conveyed by this draft.

**Exit gate:** VARTASCRIPT_ARCHITECTURE_APPROVAL_GATE, followed by approved EP03 implementation plan. See companion architecture and testing documents.
