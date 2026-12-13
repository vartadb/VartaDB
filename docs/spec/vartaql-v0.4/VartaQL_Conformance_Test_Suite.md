# VartaQL v0.4 Conformance & Test Suite (`L01–L24` + `VL26-001..030`)

**Governing Resolutions:** PRD v1.6 §7B & §13 | **Owner Crates:** `varta-vql`, `varta-ir`, `varta-sql`, `varta-query`, `varta-core`, `varta-server`

---

## 1. Preserved Legacy Conformance Matrix (`L01–L24`, Reconciled per PRD §7B)

All historical IDs `L01–L24` are preserved without erasing prior evidence (`docs/TEST_MATRIX.md`). `M4a` owns `L01–L13, L15–L17, L21–L24`; `M4b` owns `L14`.

| ID | Milestone | Normative Input / Scenario | Reconciled Expected Outcome (v0.4 §7B) | Status in Current HEAD |
|---|---|---|---|---|
| `L01` | `M4a` | `users.where(age >= 25).sort(age desc).take(2).select(_id)` | Ordered `["u4", "u1"]` | `PASS` (`s04`) |
| `L02` | `M4a` | `users.where(not age == 28).sort(_id)` | `["u4"]` (Kleene 3VL: `null`/`missing` yield `U`, excluded) | `PASS` (`s04`) |
| `L03` | `M4a` | `users.where(is_null(age))` | `["u2"]` only (`u3` missing excluded) | `PASS` (`s04`) |
| `L04` | `M4a` | `users.where(is_missing(age))` | `["u3"]` only (`u2` null excluded) | `PASS` (`s04`) |
| `L05` | `M4a` | `users.select(name).sort(age desc)` | `UNKNOWN_FIELD` (projection removed `age` from scope) | `PASS` (`s04`) |
| `L06` | `M4a` | `users.where(age > "twenty")` | `TYPE_ERROR` (no silent false on incompatible types) | `PASS` (`s04`) |
| `L07` | `M4a` | `users.take(0)` | Empty rows `[]`, success (`Ok`) | `PASS` (`s04`) |
| `L08` | `M4a` | `users.where(_id == $id).delete()` without `$id` | `INVALID_QUERY`, zero mutations | `PASS` (`s04`) |
| `L09` | `M4a` | `users.delete()` | `INVALID_QUERY`, zero mutations | `PASS` (`s04`) |
| `L10` | `M4a` | `users.select(x = age, x = name)` | `INVALID_QUERY` (duplicate projection output name) | `PASS` (`s04`) |
| `L11` | `M4a` | Reference unauthorized filter or sort field (opaque check) | `FORBIDDEN` with opaque diagnostic (must not distinguish inaccessible vs missing name; no leak to client) | `PASS` (`vql11_protected_policy`) |
| `L12` | `M4a` | Sorted starting relation: `sort(age desc).take(2)` vs `take(2).sort(age desc)` | Distinct outputs (`u4, u1` vs ordered first-2 then sorted) | `PASS` (`s04`) |
| `L13` | `M4a` | Two statements in one request (`users.get("u1") users.delete()`) | `INVALID_QUERY` | `PASS` (`s04`) |
| `L14` | `M4b` | Equivalent SQL vs VartaQL non-null typed query | Equal logical results & semantics (physical plan equality NOT required) | `PASS` (`s03`) |
| `L15` | `M4a` | Scan vs index plan equivalence on same snapshot (incl. sorted & error cases) | Equal ordered results (with `_id` tie-break) OR identical `TYPE_ERROR` | `PASS` (`s04`) |
| `L16` | `M4a` | Cancellation before irrevocable commit & SI write-write conflict | Atomic rollback (`CANCELLED`/`CONFLICT`) or documented `UNKNOWN_COMMIT` | `PASS` (`varta-query`/`s09`) |
| `L17` | `M4a` | Oversized nesting/literal/array | `RESOURCE_LIMIT`, zero panic | `PASS` (`s04`) |
| `L18` | `P2/S06` | Contract exceeds tenant/server policy | Tighter intersected policy enforced (`CONTRACT_VIOLATION` / `RESOURCE_LIMIT`) | `PASS` (`s06`) |
| `L19` | `P2/S07` | Preview then concurrent matching insert before execute | Stale preview rejected (`CONFLICT`), zero writes | `PASS` (`s07`) |
| `L20a–d` | `P2/S07` | Split: `L20a` approval replay (`CONFLICT`), `L20b` expired preview (`CONFLICT`), `L20c` cross-tenant (`FORBIDDEN`), `L20d` raw SQL/SDK bypass (`FORBIDDEN`) | Exact code per sub-case (`a/b`: `CONFLICT`; `c/d`: `FORBIDDEN`) | `PASS` (`s07` + `vql10_mutations_and_assertions`) |
| `L21` | `P1/P2` | Stream error mid-execution (`DEADLINE_EXCEEDED`/`RESOURCE_LIMIT`) | Terminal failure never reported as complete success (moved to P1 for streaming reads + P2 strict contracts) | `PASS` (`s06` `VQL09` provisional stream & strict pre-publish) |
| `L22` | `M4a` | Strict schema with declared `status` vs undeclared column | Unknown field fails with `UNKNOWN_FIELD`; declared `status` succeeds | `PASS` (`s04` / `VQL04` `vql04_l22_and_vl26_011_strict_schema_vartaql_and_nested_paths`) |
| `L23` | `M4a` | Filtered write with valid Boolean predicate `users.where(true).delete()` where matched rows > `max_affected_rows` | `RESOURCE_LIMIT` and **entire** batch rolled back (`0` mutations) | `PASS` (`s04` / `VQL03` `vql03_vl26_001_003_004_bool_predicates_and_l23_cap_rollback`) |
| `L24` | `M4a` | Unsupported P2/P3 syntax recognized by parser | `UNSUPPORTED_FEATURE` (never silently ignored) | `PASS` (`varta-vql`) |

---

## 2. New VartaQL v0.4 Conformance Cases (`VL26-001 .. VL26-030`)

Base fixture collections: `users` (`u1..u5`), strict `accounts`, nested `orders` (`items`, `address.city`). Every test asserts zero unintended side effects on errors.

| ID | VQL Milestone / Phase | Setup & Query / Inputs | Bindings | Expected Result / Error & Side Effects | Owning Crate |
|---|---|---|---|---|---|
| `VL26-001` | `VQL03 / P1` | `users.where(true).take(2).select(_id)` | `{}` | 2 ordered rows; validates `true` predicate without `1 == 1` (`PASS`: `s04` + `varta-vql`) | `varta-query` |
| `VL26-002` | `VQL03 / P1` | `users.where(1 == 1)` in `0.4` P1 mode | `{}` | `INVALID_QUERY` (literal comparison gated until P2) (`PASS`: `varta-vql`) | `varta-vql` |
| `VL26-003` | `VQL03 / P1` | `users.where(false).update({"name": "x"})` | `{}` | `Ok(Mutated { affected: 0 })`; `0` versions bumped (`PASS`: `s04` + `varta-vql`) | `varta-core` |
| `VL26-004` | `VQL03 / P1` | `users.where(true).delete()` when collection has `max_affected_rows + 1` docs | `{}` | `RESOURCE_LIMIT`; count remains `max_affected_rows + 1` (zero partial delete) (`PASS`: `s04`) | `varta-query` |
| `VL26-005` | `VQL03 / P1` | Contextual keyword as unquoted field: `users.where(select >= 1).select(take = select)` | `{}` | Valid parse & execution (`select` & `take` allowed outside stage dot positions) (`PASS`: `varta-vql` + `s04`) | `varta-vql` |
| `VL26-006` | `VQL03 / P1` | Escaped backtick identifier: `` users.select(`user``id`, `a.b`) `` | `{}` | Identifier unescapes cleanly to ``user`id`` and `a.b`; formatter roundtrip exact (`PASS`: `varta-vql`) | `varta-vql` |
| `VL26-007` | `VQL04 / P1` | Bytes invalid/ambiguous: `bytes("not_prefixed_raw")` vs `bytes("hex:00ff")` | `{}` | Unprefixed -> `INVALID_QUERY`/`TYPE_ERROR`; `"hex:00ff"` -> `[0x00, 0xFF]` (`PASS`: `varta-types`) | `varta-types` |
| `VL26-008` | `VQL04 / P1` | Numeric extremes: `9007199254740993 == 9007199254740992.0`, `-0.0 == 0.0`, `i64::MIN`, subnormal `f64` | `{}` | `9007199254740993 == 9007199254740992.0` -> `False` (exact); `-0.0 == 0.0` -> `True` (`PASS`: `varta-types`) | `varta-types` |
| `VL26-009` | `VQL04 / P2` | `Decimal` precision/scale/rounding/overflow: `decimal("999...38_digits") + decimal("1")` | `{}` | `NUMERIC_OVERFLOW`; valid decimal `round(decimal("1.005"), 2, "half_even") == decimal("1.00")` (`PASS`: `varta-types`) | `varta-types` |
| `VL26-010` | `VQL04 / P2` | `date("2025-02-29")`, `timestamp("2026-12-10T10:00:00+07:00")`, feature gate off -> on | `{}` | Invalid leap date -> `TYPE_ERROR`; `+07:00` normalizes UTC; disabled gate -> `UNSUPPORTED_FEATURE` (`PASS`: `varta-types`) | `varta-types` |
| `VL26-011` | `VQL04 / P1` | Strict vs flexible nested paths & `Optional`/`Nullable` matrix | `{}` | Strict undeclared nested field -> `UNKNOWN_FIELD`; missing required -> `CONSTRAINT_VIOLATION`; `Optional<T>` rejects `null` (`PASS`: `varta-catalog` + `s04`) | `varta-catalog` |
| `VL26-012` | `VQL05 / P2` | Precedence & short-circuit error preservation: `False and 10 / 0 == 1`, `True or 10 / 0 == 1`, `Unknown and 10 / 0 == 1` vs `(10 / 0 == 1)` | `{}` | Non-null `False and Error` / `True or Error` short-circuit safely; `Unknown and Error` (`u2` null `age`) & unguarded `10 / 0` -> `NUMERIC_OVERFLOW` (`PASS`: `s04`) | `varta-query` |
| `VL26-013` | `VQL05 / P2` | Computed projection & explicit cast vs forbidden mixed arithmetic (`1 + 2.5`) | `{}` | `1 + 2.5` -> `TYPE_ERROR`; `cast(1 as float) + 2.5` -> `3.5`; checked `i64::MAX + 1` / `i64::MIN / -1` -> `NUMERIC_OVERFLOW` (`PASS`: `s04` + `varta-vql`) | `varta-query` |
| `VL26-014` | `VQL06 / P2` | Parameterized `.take($n)` (`n = 2`, `n = -1`, `n = "two"`) & composition `.take(3).where(age >= 28)` | `n` | `n=2` ok; `n=-1` -> `INVALID_QUERY`; `"two"` -> `TYPE_ERROR`; `.take(3).where(...)` applies limit before filter (`PASS`: `s04` + `varta-vql`) | `varta-query` |
| `VL26-015` | `VQL06 / P2` | Post-projection scope & logical identity tie-break across equal sort keys | `{}` | `users.select(age).sort(_id)` -> `UNKNOWN_FIELD`; `sort(age asc).select(name)` & `select(name, age).sort(age asc)` tie-break by hidden `_id` (`u1`, `u5`); `KeysetCursor::validate` (`PASS`: `s04` + `varta-ir`) | `varta-query` |
| `VL26-016` | `VQL07 / P2` | Self-join ambiguity vs valid alias: `users.join(users, on = users._id == users.mgr_id)` vs `as u1 / as u2` | `{}` | Missing alias -> `AMBIGUOUS_REFERENCE`; aliased join succeeds with composite identity (`PASS`: `varta-ir` + `varta-query`) | `varta-query` |
| `VL26-017` | `VQL07 / P2` | Left join `Missing` (VartaQL) vs `NULL` (SQL); null/missing join keys never match | `{}` | Unmatched right fields omitted (`is_missing` = true) in VartaQL, SQL `NULL` in SQL; null keys produce 0 join pairs (`PASS`: `s04` + `s03`) | `varta-ir`/`varta-query` |
| `VL26-018` | `VQL07 / P2` | Aggregate arity (`sum()`, `count(a, b)`), `count(age)` vs `count()`, empty global/grouped, all-null, overflow | `{}` | Invalid arity -> `INVALID_QUERY`; `count(age)` skips null & missing; empty global -> 1 row; empty grouped -> 0 rows; overflow -> `NUMERIC_OVERFLOW` (`PASS`: `varta-vql` + `s04`) | `varta-query` |
| `VL26-019` | `VQL08 / P2` | Shared SQL/VartaQL state, mixed txn commit & crash recovery, distinct null/missing sort parity | `{}` | Committed writes survive WAL replay identically across VartaQL and SQL; sort & group null ordering adheres to dialect mode (`PASS`: `s03`) | `varta-core` |
| `VL26-020` | `VQL09 / P2` | Contract lifecycle: immutable `(name, 1)`, strict invalid output blocked, provisional terminal error (`L21`), encrypted spill & deadline | `$min` | Complete output violation blocks any byte release (`CONTRACT_VIOLATION`); provisional error aborts stream; spill cleaned up (`PASS`: `s06`) | `varta-core` |
| `VL26-021` | `VQL11 / P1` | Hidden field authorization in `.where`, `.sort`, nested paths, and `EXPLAIN`; never masks into `missing` | `{}` | Identical opaque `FORBIDDEN` diagnostic (zero schema enumeration); restricted `ChainedAuditLog` records exact hidden field (`PASS`: `vql11_protected_policy`) | `varta-security`/`varta-core` |
| `VL26-022` | `VQL11 / P2` | Cross-tenant isolation, mid-session privilege revocation & admin-owned policy enforcement across SQL/API/embedded/drop | `{}` | Denied (`FORBIDDEN`); non-admin cannot bypass or drop protected collection policy; mid-session grant revocation & logout immediately reject active `Session` & `SessionTransaction` (`PASS`: `vql11_protected_policy` incl. `vql14_vl26_022_mid_session_privilege_revocation`) | `varta-security`/`varta-server` |
| `VL26-023` | `VQL10 / P2` | Ordered bounded mutation `users.where(age >= 28).sort(age desc).take(1).update(...)` + concurrent insert during txn | `{}` | Targets snapshot-selected ID only; never mutates newly inserted matching record on commit (`CONFLICT` if target modified) (`PASS`: `vql10_mutations_and_assertions`) | `varta-core`/`varta-txn` |
| `VL26-024` | `VQL10 / P2` | `get`-addressed write `users.get("nonexistent").update(...)` & `delete()` | `{}` | `NOT_FOUND` (never inserts new record); entire multi-op txn rolls back (`PASS`: `vql10_mutations_and_assertions`) | `varta-core` |
| `VL26-025` | `VQL10 / P2` | Record-local `ensure` reads buffered writes, fails atomically on `False` / `Unknown`; unsafe multi-record assertion rejected | `{}` | `ASSERTION_FAILED`, zero partial writes committed (`PASS`: `vql10_mutations_and_assertions`) | `varta-core` |
| `VL26-026` | `VQL10 / P2` | Guarded mutation lifecycle: stale catalog/policy/epoch/param-digest/expiry/replay/SoD/SQL bypass + crash pre/post sync | `$id` | Pre-sync crash + post-sync crash recover deterministically via `lookup_request_id` / `/v1/idempotency/{request_id}` (`UNKNOWN_COMMIT` lookup) (`PASS`: `s07` + `vql10_mutations_and_assertions`) | `varta-core`/`varta-server` |
| `VL26-027` | `VQL12 / P1` | Optimizer differential: `CollectionScan` vs `PrimaryKeyLookup`/`IndexRangeScan` with errors & short-circuiting | `{}` | 100% identical outputs & identical `ErrorCode` across generated random queries/snapshots (`PASS`: `varta-query` lib + `s04`) | `varta-query` |
| `VL26-028` | `VQL13 / P1` | Legacy dialect negotiation (`0.2-legacy`) vs `0.4` diagnostic, formatter roundtrip, CLI `--language` & HTTP `/v1` `language_version` | `{}` | Unsupported version -> `UNSUPPORTED_VERSION`; formatter rejects semantically inequivalent rewrites (`PASS`: `s10_sdk_cli_interop` + `varta-cli`) | `varta-server`/`varta-cli` |
| `VL26-029` | `VQL14 / P1` | Parser/lexer fuzz corpus & extreme depth/token exhaustion | fuzz bytes | Zero panics across arbitrary UTF-8/binary inputs; bounded `INVALID_QUERY`/`RESOURCE_LIMIT` (`PASS`: `varta-vql` + `varta-sql` exhaustion & 512-case `proptest` suites) | `varta-vql`/`varta-sql` |
| `VL26-030` | `VQL14 / P2` | Concurrent multi-writer MVCC transactions under GroupCommit + disk failpoints | workers=8 | Zero dirty/partial reads; valid write-write `CONFLICT`; exact durable WAL recovery (`PASS`: `vql14_concurrency_and_recovery`) | `varta-txn`/`varta-core` |
