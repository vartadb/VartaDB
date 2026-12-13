# VartaQL Type & Value System (v0.4)

**Governing Resolutions:** PRD v1.6 §4 & §7B (`LS04`, `LS05`) | **Crates:** `varta-types`, `varta-catalog`, `varta-ir`

---

## 1. Supported Data Types & Phase Gates (`LS04`)

| Type | Phase | Wire / Storage Representation | Ordering & Equality Rules |
|---|---|---|---|
| `Missing` | P1 | Internal absent-field sentinel (not storable) | Never equals any scalar; tested only via `is_missing(p)` |
| `Null` | P1 | JSON `null` (`IndexKey::Null`) | `Null == Null` yields `Unknown` in predicates; `is_null(p)` checks presence |
| `Bool` | P1 | `bool` | `false < true` in sort keys; equality `==`/`!=` allowed, `<`/`>` rejected (`TYPE_ERROR`) |
| `Int` | P1 | Signed `i64` (JSON `{"$i64":"..."}` outside JS safe range `±(2^53 - 1)`) | Exact 64-bit integer; reject out-of-range literals (`TYPE_ERROR`) |
| `Float` | P1 | Finite IEEE 754 `f64` (`FiniteF64`) | Reject `NaN`/`±Infinity`; normalize `-0.0` to `+0.0` for equality, hashing, & indexing |
| `String` | P1 | Valid UTF-8 | Strict byte-wise UTF-8 lexical comparison (no implicit locale collation) |
| `Bytes` | P1 | `Vec<u8>`; **explicit encoding only** (`"hex:<even_hex>"` or `"base64:<std>"`, or `bytes(...)` ctor; JSON `{"$bytes":{"encoding":"hex"|"base64","data":"..."}}`) — **no guessing** | Lexicographic byte order; reject malformed hex/base64 (`INVALID_QUERY` / `TYPE_ERROR`) |
| `Decimal` | **P2** *(gated)* | Fixed-point `i128` mantissa + scale `u8`, max **38 total digits** (proposed cap in ADR-0013) | Exact scale-normalized numeric ordering; checked overflow (`NUMERIC_OVERFLOW`); **never convert to `f64` for monetary math** |
| `Date` | **P2** *(gated)* | Proleptic Gregorian calendar `YYYY-MM-DD` (leap-year/month-day validated) | Chronological order |
| `Timestamp` | **P2** *(gated)* | UTC microseconds since Unix epoch `i64` (offset parsed & normalized to UTC) | Exact integer microsecond order |
| `Array` / `Object` | P1 | Bounded depth/size recursive `Value` | Structured values allowed in storage/projection/`insert`/`update`; scalar comparison (`<`, `==`) rejected (`TYPE_ERROR`) |

---

## 2. Exact `i64` vs `f64` Comparison & Indexing (`LS05`)

Previous naive casting of `i64` to `f64` loses precision above `2^53` (e.g. `9007199254740993_i64` silently equals `9007199254740992.0_f64`). VartaQL v0.4 requires **exact mathematical comparison** across finite `i64`, `f64`, and `Decimal`:
- **No lossy integer-to-float cast** in comparisons, index lookups, joins, or sorting.
- Algorithm for exact `cmp(i: i64, f: FiniteF64)`:
  1. If `f` is non-finite -> unreachable (`FiniteF64` guarantees finite).
  2. Truncate `f.trunc()`: if `f < (i64::MIN as f64)` -> `i > f` (`Greater`); if `f >= 9223372036854775808.0` (`2^63`, first float above `i64::MAX`) -> `i < f` (`Less`).
  3. Otherwise convert `f_int = f.trunc() as i64`: compare `i.cmp(&f_int)`; if equal, compare `0.0.total_cmp(&f.fract())` (adjusted for negative fractions).
- **Index & Hash alignment:** In single-type indexes (`IndexKey::Int` vs `IndexKey::Float`), P1 keeps incompatible types as `TYPE_ERROR` (`L06`), while cross-numeric exact ordering (`i64`, `f64`, `Decimal`) governs expressions, explicit casts, and unified numeric columns when configured in P2.
- **No implicit mixed arithmetic:** `i64 + f64` or `Decimal + f64` MUST be rejected with `TYPE_ERROR`; callers use explicit `cast(x as float)` / `cast(x as decimal(p, s))`.

---

## 3. Rounding, Overflow & Casts (`LS04`)

- Checked integer arithmetic (`checked_add`, `checked_sub`, `checked_mul`, `checked_div`, `checked_rem`); `i64::MIN / -1` and division by zero raise `NUMERIC_OVERFLOW` (or `TYPE_ERROR`).
- `Decimal` arithmetic (`+`, `-`, `*`, `/`) tracks precision and scale deterministically; division and narrowing casts require an explicit rounding mode (`round(expr, scale, "half_even" | "half_up" | "floor")` — default `half_even` for financial ledger profiles under P3-FMC, configurable explicitly per contract). **No silent truncation or binary float coercion.**

---

## 4. Schema Optionality (`Missing`) vs Nullability (`Null`) (`LS05`)

Every field in a strict or typed collection schema has two orthogonal flags:

| Schema Declaration | Missing Key Allowed on Insert? | Explicit `null` Value Allowed? | Projection Behavior |
|---|---|---|---|
| `age: int` (`required: true, nullable: false`) | **No** (`INVALID_QUERY` / `CONSTRAINT_VIOLATION`) | **No** | Present `Int` |
| `age: Optional<int>` (`required: false, nullable: false`) | **Yes** (`Missing`) | **No** | Omitted when missing |
| `age: Nullable<int>` (`required: true, nullable: true`) | **No** | **Yes** (`Value::Null`) | Preserves `"age": null` |
| `age: Optional<Nullable<int>>` (`required: false, nullable: true`) | **Yes** | **Yes** | Omitted when missing; `null` when null |

### Strict Nested Path Checks (`LS05`)
- For strict schemas, every path segment referenced in `where`, `select`, `sort`, `group`, or `aggregate` is validated against declared nested object fields at bind time (`UNKNOWN_FIELD` if undeclared — **after** collection/field authorization).
- At runtime on flexible schemas:
  - Missing or `Null` intermediate (`user.address.city` when `address` is `Missing` or `Null`) resolves to `Missing`.
  - Non-object non-null intermediate (e.g. `address = 42`) raises `TYPE_ERROR`.
  - Present `Null` leaf evaluates to `Value::Null`.
