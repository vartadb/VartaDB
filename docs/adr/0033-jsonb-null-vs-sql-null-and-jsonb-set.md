# ADR-0033: JSONB Null vs. SQL NULL Representation & `jsonb_set()` Semantics

- **Status:** `PROPOSED` (Implemented in part on `p3/wave65-pg-compat-p2`; `Value::JsonNull` variant deferred)
- **Wave:** Wave 65 Track E (PostgreSQL Compatibility Phase 2 & JSONB Hardening)
- **Base Baseline:** `0df95cb` (PR #29 native JSONB merged onto RC5 `9e0d268418`)
- **Crates Affected:** `varta-types`, `varta-vql`, `varta-query`, `varta-sql`, `varta-pgwire-proto`

---

## 1. Context

In PR #29 (`33e498f78e`), native PostgreSQL `JSONB` support was introduced using the existing `varta_types::Value` enum without adding a separate `Value::JsonNull` variant:

- `Value::Object(BTreeMap<String, Value>)` stores `{"a": null}` as key `"a"` mapped to `Value::Null`.
- `payload ? 'a'` returns `true` and `payload @> CAST('{"a":null}' AS JSONB)` returns `true` because the map contains key `"a"`.
- `payload -> 'a'` returns `Value::Null`, which is indistinguishable from SQL `NULL` (missing key or `CAST(NULL AS JSONB)`).

Two additional semantic gaps were identified during Wave 65 audit:

1. **`?` (`jsonb_exists`) on scalar JSON strings:** PR #29 returned `false` for all non-object/non-array values. In PostgreSQL, `'"foo"'::jsonb ? 'foo'` evaluates to `true` (while non-string scalars such as `42`, `true`, and `null` evaluate to `false`).
2. **`jsonb_set()`:** PostgreSQL applications frequently update nested JSONB paths using `jsonb_set(target, path, new_value [, create_if_missing])`.

## 2. Decision

1. **Defer `Value::JsonNull` enum variant (preserve RC5 storage compatibility):**
   - Adding `Value::JsonNull` modifies the core `varta_types::Value` enum, canonical JSON tags (`$varta_json_null`), WAL/checkpoint serde compatibility with RC5 (`9e0d268418`), `IndexKey` total ordering, and 3VL predicates (`IS NULL` / `IS NOT NULL` / `jsonb_typeof`).
   - That value-model & storage-format change is **explicitly deferred** to a dedicated milestone with forward/backward snapshot migration tests and owner sign-off.
   - **Known interim limitations while `Value::JsonNull` is deferred:**
     - `CAST('null' AS JSONB) IS NULL` evaluates to `true` (PostgreSQL: `false`).
     - `(CAST('{"a":null}' AS JSONB) -> 'a') IS NULL` evaluates to `true` (PostgreSQL: `false`).
     - `jsonb_set(doc, '{a}', CAST('null' AS JSONB))` propagates SQL `NULL` and returns `NULL` rather than storing `{"a": null}` (PostgreSQL distinguishes SQL `NULL` argument from JSON `'null'::jsonb`).
   - **Future migration plan when `Value::JsonNull` is approved:**
     1. Add `Value::JsonNull` and canonical tag `{"$varta_json_null": true}` in `varta-types/src/json.rs` (accepting both legacy `null` and tagged `$varta_json_null` during read).
     2. Keep `eval_json_get_text` (`->>`) returning SQL `Value::Null` for `Value::JsonNull`, while `eval_json_get` (`->`) returns `Value::JsonNull`.
     3. Make `IS NULL` evaluate `false` for `Value::JsonNull`, and update `jsonb_set` to propagate only `Value::Null` (SQL `NULL`), not `Value::JsonNull`.
     4. Verify checkpoint/WAL reopen parity across RC5 snapshots and new snapshots containing `Value::JsonNull`.

2. **Fix `?` on scalar string immediately:**
   - Update `eval_json_key_exists` in `crates/varta-query/src/eval.rs` so `Value::String(s) => s == key`.
   - Note: Because VartaDB represents JSONB string scalars as `Value::String` (without a `Value::Jsonb` wrapper), SQL `NULL` continues to propagate via 3VL before `eval_binary`, while non-string scalars (`Int`, `Float`, `Bool`, `Decimal`, `Timestamp`, `Bytes`) return `false`.

3. **Implement native `jsonb_set()` through `varta-sql -> varta-vql -> varta-query`:**
   - `ScalarFunc::JsonbSet` accepts 3 or 4 arguments: `(target, path, new_value [, create_if_missing])`.
   - `path` accepts either a `Value::Array` of `Value::String` or a PostgreSQL text-array literal (`'{a,b}'`, `'{"a,b","c\\d"}'`, `'{}'`). Empty/unquoted-`NULL` elements and malformed array literals fail closed with `InvalidQuery`.
   - Matches PostgreSQL semantics: empty path returns `target` unchanged; intermediate objects are never auto-created; `create_if_missing` defaults to `true`; negative array indices count from end; out-of-bounds leaf index prepends/appends when `create_if_missing = true` and leaves unchanged when `false`; non-integer array subscripts and non-container targets leave the value unchanged; output is validated against `Limits`.

## 3. Consequences

- Zero breaking changes to RC5 WAL/checkpoint formats or `varta_types::Value`.
- Eliminates a real PostgreSQL divergence in `jsonb ? text` on scalar strings and enables native nested JSONB updates via `jsonb_set()`.
- Explicitly tracks the remaining `Value::JsonNull` gap honestly until a storage-versioned migration ADR is approved.
