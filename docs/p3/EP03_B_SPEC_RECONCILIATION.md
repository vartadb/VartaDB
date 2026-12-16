# EP03-B Specification Reconciliation (`B01`)

- **Date:** 2026-12-16
- **Scope:** `EP03-B` (`VS-CORE` semantic compiler, typed PIR + verifier, and bounded pure runtime in `crates/varta-script` + `RoundingMode::Down` in `crates/varta-types`)
- **Normative Sources:** `VS-LANG-001` ([`VartaScript_Language_Specification_V1.md`](../plan/VartaScript_Language_Specification_V1.md)), `VS-ARCH-001` ([`VartaScript_Compiler_Architecture.md`](../plan/VartaScript_Compiler_Architecture.md)), `VS-TEST-001` ([`VartaScript_Conformance_and_Testing_Specification.md`](../plan/VartaScript_Conformance_and_Testing_Specification.md)), [`ADR-0022`](../adr/0022-ep03-vartascript-compiler-and-runtime.md), and `EP03-A` parser (`crates/varta-script/src/parser.rs`).

---

## 1. Text Indexing & Unicode Semantics

- **Normative Rule:** `Text` is an immutable UTF-8 scalar string (`VS-LANG-001` §5).
  - `core.len(t: Text) -> Int` returns the **Unicode scalar count** (`t.chars().count()`), **not** byte length and **not** grapheme cluster count (`VS-LANG-001` §10).
  - `Text` supports binary scalar-order comparisons (`==`, `!=`, `<`, `<=`, `>`, `>=`) and concatenation (`+`) checked against the runtime string/memory byte cap (`max_string_bytes`, default `256 KiB`, and live VM memory cap `16 MiB`).
  - **Indexing (`t[i]`):** `Text` indexing (`Text[...]`) and character-index mutation are **disallowed** in `VS-CORE` (`EP03-B`). Only `List[T]` supports `list[index]` with `Int >= 0` (`VS-LANG-001` §5: *"List indexing Int >= 0; no negative index, slicing or Python duck typing"*). Indexing a `Text` value is rejected at type-check time with a deterministic `VS02xx` diagnostic.

## 2. Record and List Equality

- **Normative Rule (`VS-LANG-001` §5):**
  - Scalar equality (`==`, `!=`) is supported **only** for identical types: `Bool`, `Int`, `Decimal` (ignores trailing zero scale, e.g. `1.50 == 1.5`), `Text`, `Bytes`, `Date`, `Timestamp`.
  - `Option[T]` equality (`==`, `!=`) is supported **if and only if** `T` itself is equality-comparable (i.e., scalar `T` or nested `Option[U]` where `U` is comparable). `None == None` is `True`; `Some(x) == None` is `False`. Ordering (`<`, `<=`, `>`, `>=`) and arithmetic on `Option[T]` are disallowed.
  - **List and Record Equality:** `List[T]` equality and nominal `record` equality (`==`, `!=`) are **initially unsupported** in `VS-CORE` (`VS-LANG-001` §5: *"list/record equality initially unsupported"*). Comparing two `List[T]` or two `record` values is rejected explicitly at type-check time with a deterministic `VS02xx` diagnostic.
  - `Unit` and `Error` values do not support equality or ordering operators.

## 3. Option Function Names & Signatures

- **Reconciliation of `VS-LANG-001` §10 vs `core.require` Arity:**
  - `VS-LANG-001` §10 specifies:
    - `core.some(x: T) -> Option[T]` (wraps `x` in `Some(x)`)
    - `core.require(opt: Option[T]) -> T` (unwraps `Some(v)` or raises a **noncatchable** missing-value runtime error)
    - `core.or_else(opt: Option[T], default: T) -> T` (returns contained value or `default`; both arguments evaluated eagerly left-to-right)
  - To accommodate explicit diagnostic context while preserving `VS-LANG-001` §10 compatibility, `EP03-B` supports:
    - `core.some(x: T) -> Option[T]` (arity 1; `T` may be any non-`Unit`, non-`Error` value type)
    - `core.require(opt: Option[T]) -> T` (arity 1) **and** `core.require(opt: Option[T], msg: Text) -> T` (arity 2, where `msg` is a sanitized `Text` expression)
    - `core.or_else(opt: Option[T], default: T) -> T` (arity 2; `default` must have exact type `T`)
  - **Panic-free / Error Semantics:** On `None`, `core.require` fails with a **noncatchable** runtime error (`OptionMissing`), never a Rust panic and never caught by `except UserError`. `None` literal itself requires a contextual `Option[T]` type (e.g., `let x: Option[Int] = None`, `return None` in `-> Option[T]`, `core.require(None)` is rejected because `T` cannot be inferred without context, or `f(None)` where parameter type is `Option[T]`).

## 4. Explicit Return Types & `Unit`

- **Normative Rule (`VS-LANG-001` §4 & §5):**
  - All `def` and `procedure` declarations require an explicit `-> ReturnType` annotation (enforced by `EP03-A` parser).
  - For `-> Unit` routines:
    - Bare `return` (no expression) and implicit fall-through at the end of the routine body are both valid.
    - `return expr` in a `-> Unit` routine is **rejected** at type-check time (even if `expr` has type `Unit`, because `Unit` has no data value).
  - For non-`Unit` routines (`-> T` where `T != Unit`):
    - Bare `return` (without an expression) is **rejected** at type-check time.
    - Every reachable control-flow path MUST terminate with `return expr` (of type `T`) or `raise error(...)` (all-path return analysis). Falling off the end of a non-`Unit` routine is rejected at compile time.

## 5. Error Declaration & `raise` Syntax

- **Normative Rule (`VS-LANG-001` §4 & §9):**
  - `raise error(code, message)` is parsed as `Stmt::RaiseError` (`EP03-A` parser already enforces `raise error("<string>", "<string>")`, rejecting non-literal arguments and triple-quoted templates).
  - **Compile-time validation (`EP03-B`):**
    - `code` must be non-empty, ASCII identifier characters `[A-Za-z0-9_]+` (or `[A-Za-z_][A-Za-z0-9_]*`), and `<= 64` bytes.
    - `message` must be `<= 256` UTF-8 bytes and contain no control characters (`\0`, etc.; sanitized public text).
  - **`try ... except UserError as e:`:**
    - The caught error type identifier MUST be `UserError`; any other identifier is rejected at compile time.
    - `try ... except UserError as e:` is **permitted ONLY in `PURE` routines** (and `raise error(...)` inside `READ`/`WRITE` routines escapes directly without being catchable; in `EP03-B` `READ`/`WRITE` routines are rejected/gated anyway).
    - Inside the `except` block, `e` has immutable type `Error` (block-scoped to `except_body`), exposing read-only fields `e.code: Text` and `e.message: Text`.
    - All resource limits, arithmetic overflows, division by zero, OOB indexing, and `core.require(None)` are **noncatchable** and bypass `except UserError`.

## 6. Variable Shadowing & Lexical Scope

- **Normative Rule (`VS-LANG-001` §4, `EP03_B_ARCHITECTURE_PACKAGE.md` §2):**
  - Module-level `record` and `def`/`procedure` names are collected in Pass 1 (two-pass resolution), allowing forward calls between routines while rejecting duplicate top-level declarations and recursive record field cycles.
  - Within a routine:
    - Parameters are immutable and routine-scoped.
    - Locals (`let` immutable, `var` mutable) are **block-scoped** to their enclosing suite (`if`/`elif`/`else`/`for`/`while`/`try`/`except`), and **cannot shadow** any outer local, parameter, loop variable, or module-level symbol in scope (`VS-LANG-001` §4: *"Locals cannot be redeclared in the same routine; nested locals are block-scoped, loop variable is immutable and body-scoped"*). To avoid ambiguity, `EP03-B` rejects redeclaration of any local name already visible in an enclosing lexical scope **or** previously declared in the same routine (`no-reuse` within a routine).
    - Loop variables (`for x in ...`) are immutable and scoped to the loop body.
    - `except UserError as e:` binding `e` is immutable and scoped to the `except` body.
    - Assignment (`x = expr`) targets only a declared `var` in scope (not `let`, not parameters, not loop variables, not `e`, not fields, not list elements).
    - Reserved type names and intrinsic namespaces (`sql`, `vartaql`, `core`, `range`, `error`, `decimal`, `catalog`, `Bool`, `Int`, `Decimal`, `Text`, `Bytes`, `Date`, `Timestamp`, `List`, `Option`, `Unit`, `Error`, `UserError`) cannot be shadowed (`VS0112` / `VS02xx`).

## 7. `PURE`, `READ`, `WRITE` Effects & `EP03-B` Pure Boundary

- **Normative Rule (`VS-LANG-001` §6, `VS-ARCH-001` §5.4):**
  - Effect lattice: `PURE < READ < WRITE`.
  - Default `def` effect = `PURE`. `def ... read:` = `READ`. `procedure ... read:` = `READ`. `procedure ... write:` = `WRITE`.
  - **Transitive Effect Inference & Call DAG:**
    - Direct and indirect recursion (cycles in the call graph) are rejected at compile time.
    - A routine's inferred effect is the join (`max`) of all callees and intrinsics it invokes.
    - Any routine whose inferred effect exceeds its `declared_effect` is rejected at compile time (e.g., `PURE` calling `READ` or `WRITE`, `READ` calling `WRITE`).
  - **`EP03-B` Pure Runtime Boundary:**
    - `EP03-B` implements **only** `VS-CORE` (pure compilation & pure execution).
    - `sql.query`, `sql.exec`, `vartaql.query`, `vartaql.exec` (and `READ`/`WRITE` host execution) are **out of scope** in `EP03-B` (`EP03-C`/`EP03-D` gated). Attempting to compile or execute `READ`/`WRITE` database intrinsics or `READ`/`WRITE` routines in `EP03-B` fails closed with explicit `UNSUPPORTED_FEATURE` / `VS03xx` diagnostics, while effect-lattice violation tests (e.g. `PURE` calling `WRITE` `procedure` — `G03`) are still caught by the effect checker with the specific effect diagnostic before any host check!
