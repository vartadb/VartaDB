# VartaQL Execution Semantics (v0.4)

**Governing Resolutions:** PRD v1.6 §7B (`LS01–LS03`, `LS06–LS12`, `LS15`, `LS16`) | **Crates:** `varta-ir`, `varta-query`, `varta-txn`, `varta-core`

---

## 1. Kleene Three-Valued Logic & Short-Circuit Error Preservation (`LS06`)

All predicates evaluate to `TruthValue::{True, False, Unknown}`:
- Comparisons (`==`, `!=`, `<`, `<=`, `>`, `>=`) where either operand is `Null` or `Missing` yield `Unknown`.
- `is_null(path)` returns `True` **iff** resolved value is present `Value::Null`; `False` otherwise (including `Missing`!).
- `is_missing(path)` returns `True` **iff** path is absent (`Missing`); `False` otherwise (including present `Null`!).
- **Strict Short-Circuit (`LS06`):**
  - Evaluate `a and b` left-to-right: if `a` returns `Err(e)` -> propagate `Err(e)`; if `a == False` -> return `False` **without** evaluating `b`; otherwise evaluate `b`.
  - Evaluate `a or b` left-to-right: if `a` returns `Err(e)` -> propagate `Err(e)`; if `a == True` -> return `True` **without** evaluating `b`; otherwise evaluate `b`.
  - `.where(expr)` retains a row **iff** `expr == TruthValue::True`.
  - Any runtime error (`TYPE_ERROR`, `NUMERIC_OVERFLOW`) during `expr` evaluation fails the query atomically — **never** coerce runtime errors to `False` or `Unknown`.

---

## 2. Typed Pipeline Relation Model & Row Identity (`LS07`, `LS08`)

Every pipeline stage has a formal typed input/output signature:
- `Relation` (unordered set/bag of rows with visible field schema)
- `OrderedRelation` (sequence ordered by `OrderSpec` + deterministic tie-break)
- `GroupedRelation` (keyed groups, **MUST be immediately consumed by `.aggregate(...)`**; bare `.group(...)` at end of query or followed by non-aggregate stage is `INVALID_QUERY`)

### Composition & Projection Scope
- Legal compositions include **any** valid stage order on relations, including `.take(N).where(...)` (bounds first, filters subset) vs `.where(...).take(N)` (`L12`), `.select(...)` dropping all unlisted fields from downstream visibility (`L05`), and aliases (`x = a.b`) becoming visible **only** to subsequent stages.
- Parameterized `.take($n)` (`P2`) validates `$n` as finite `i64 >= 0` (`INVALID_QUERY` if `< 0` or exceeding `Limits.max_result_rows`, `TYPE_ERROR` if not `Int`). `take(0)` returns empty success (`L07`).

### Deterministic Logical Row Identity (`LS08`)
- **Base collection rows:** Unique UTF-8 `_id` (`max_id_bytes = 256` across both `varta-catalog` and `varta-storage`). Sorting ties always break by ascending UTF-8 `_id`. Unsorted queries guarantee **no order**; callers MUST NOT rely on physical storage order.
- **Projected rows:** Retain internal logical row identity through `.select(...)` for tie-breaking even if `_id` is not projected.
- **Joined rows:** Composite identity `(left_identity, right_identity_or_Unmatched)`.
- **Grouped / Global aggregate rows:** Canonical tuple of grouping keys (`IndexKey`, preserving `Missing` vs `Null` distinction!), or singleton empty identity `()` for ungrouped `.aggregate(...)`.
- **Pagination (`P2+`):** Keyset/cursor pagination binds `(snapshot_seq, query_fingerprint, policy_epoch, sort_key_tuple, last_row_identity, expires_at)`. Mismatched principal/policy or malformed token returns `INVALID_CURSOR` / `FORBIDDEN`.

---

## 3. Joins, Grouping & Aggregates (`LS09`)

### Joins (`P2`)
- Explicit aliases (`orders.join(customers as c, on = orders.customer_id == c._id, type = "left")`) place joined columns under the right alias (defaulting to collection name when unambiguous). Self-joins **require** explicit aliases (`AMBIGUOUS_REFERENCE` if omitted).
- **Null/Missing Join Keys:** Two `Null` or `Missing` keys **never match** in equality `on` conditions.
- **Outer Join Semantics:** VartaQL `left` join leaves unmatched right-side fields **`Missing`** (omitted), whereas SQL `LEFT JOIN` yields SQL **`NULL`** (`VartaQL_SQL_Compatibility_Matrix.md`).

### Grouping & Aggregates (`P2`)
- `.group(k1, k2)` keeps `Missing` and `Null` in **distinct** groups in VartaQL (SQL `GROUP BY` merges both into SQL `NULL`).
- **Arity rules (`INVALID_QUERY` on violation):**
  - `count()` takes `0` arguments (counts all rows in group, including null/missing).
  - `count(path)` takes `1` argument (counts rows where `path` is **neither `Null` nor `Missing`**).
  - `sum(path)`, `min(path)`, `max(path)`, `avg(path)` require **exactly `1`** argument (`INVALID_QUERY` if `0` or `>1`).
- **Empty & All-Null Inputs:**
  - Empty **grouped** relation (`where(false).group(k).aggregate(...)`) returns **0 rows**.
  - Empty **global** relation (`where(false).aggregate(total = count(), s = sum(x))`) returns **1 singleton row** (`{ "total": 0, "s": null }` — all non-count aggregates yield `null`, `count` yields `0`).
  - All-null/all-missing values inside a non-empty group: `count()` = row count, `count(path)` = `0`, `sum`/`min`/`max`/`avg` = `null`.
- **Result types & Overflow:** `count` returns `i64`; `sum(i64)` returns `i64` (`NUMERIC_OVERFLOW` on overflow); `sum(Decimal)` returns `Decimal`; `avg(...)` returns `f64` (or `Decimal` for `Decimal` inputs with explicit rounding).

---

## 4. Mutation Semantics & Record-Local Assertions (`LS11`, `LS15`)

- **P1 Writes (`LS11`):** Only filtered `.where(expr).update(obj)` / `.where(expr).delete()` and `.insert(obj)` allowed. No `.select`/`.sort`/`.take`/`.get` prefix on writes in P1 (`INVALID_QUERY` / `UNSUPPORTED_FEATURE`). Must have a non-empty `where` predicate (`L09`) and obey `max_affected_rows` (if count exceeds cap -> `RESOURCE_LIMIT` and **entire** write aborts with zero partial writes). False predicate updates/deletes `0` rows (`Ok(affected: 0)`).
- **P2 Ordered Bounded & `get`-Addressed Writes (`LS11`):**
  - `coll.where(expr).sort(...).take(K).update(...)` fixes the target ID set at snapshot read time; on commit, re-validates each target ID (`CONFLICT` if modified/deleted concurrently) and **never inserts/updates newly matching rows**.
  - `coll.get($id).update(...)` / `.delete()` / `.increment(field, amt)`: requires **exact match of 1 live record** (`NOT_FOUND` if missing — **no silent upsert!**).
  - `update(...)` replaces top-level specified keys (`"k": null` stores `Value::Null`); `unset([path, ...])` removes keys explicitly (P2 grammar gated on ADR).
- **Record-Local Assertions (`LS15`):** Inside `transaction: ... ensure expr`, buffered writes in `write_set` are visible immediately (read-your-own-writes). If `expr` evaluates to `False`, `Unknown`, or error -> `ASSERTION_FAILED` / atomic rollback of the entire transaction. Cross-record invariants (e.g. two-account transfer conservation) are **unsafe under P1/P2 Snapshot Isolation** (`write skew`) and require P3 Serializability (`M15` / `TD02`) unless explicitly protected by write-set disjointness / conflict keys on both target records.

---

## 5. Query Contracts (`LS12`) & Shared IR Optimizer Equivalence (`LS16`)

- **Query Contracts (`P2`):** Pre-registered, immutable `(name, version)` definitions. Invocation binds typed inputs, intersects caller/tenant/contract resource limits (`timeout`, `max_memory_bytes`, `max_scanned_rows`, `max_result_rows`, `max_affected_rows`), tracks output schema strictly (`Optional` vs `Nullable`).
  - Default mode buffers or uses encrypted bounded spill (`EncryptedSpillSorter`) and validates **complete** output conformance before publishing any result (`strict`).
  - Terminal errors (`DEADLINE_EXCEEDED`, `RESOURCE_LIMIT`) on `provisional` streaming emit terminal error chunk and MUST never signal complete success (`L21`).
- **Optimizer Rules (`LS16`):** Rewrites (`PrimaryKeyLookup`, `IndexRangeScan` with `Sort`/`Limit` pushdown) MUST preserve exact observable errors (including `L06` incompatible-type errors), short-circuit behavior, and ascending `_id` tie-breaks; whenever proof of equivalence is unavailable, planner falls back safely to `CollectionScan`.
