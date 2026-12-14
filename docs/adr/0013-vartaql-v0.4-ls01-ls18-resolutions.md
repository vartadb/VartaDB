# ADR-0013: VartaQL v0.4 Language Consolidation (`LS01–LS18` & Redline Mapping)

- **Status:** `ACCEPTED` *(2026-12-11 — Owner approved `"oke. jalankan fase 2.6"`; PRD v1.6 §7B defaults adopted: 38-digit `Decimal` cap, `0.2-legacy` opt-in dialect negotiation with immediate migration error in `0.4`, P2 `update({ ... }, unset([...]))` syntax, and absent `v0.3-draft`/`redline` inputs waived as superseded by PRD v1.6 §7B + v0.4 spec)*
- **Date:** `2026-12-10`
- **Governing Authority:** [VartaDB_PRD_V5.md §7B](../../plan/VartaDB_PRD_V5.md) (**v1.6**)

---

## 1. Context

PRD v1.6 adds mandatory **Phase 2.6 (`VQL01–VQL15`)** VartaQL Language Stabilization prior to Phase 3 expansion, defining 18 normative design resolutions (`LS01–LS18`). This ADR records the disposition (`ACCEPTED` / `REVISED` / `DEFERRED` / `PENDING_INPUT`) of each resolution, architectural impacts on existing Rust crates, and unresolved decisions requiring explicit owner approval before `VQL03+` code changes begin.

**Missing Reference Inputs Recorded:**
- `VartaQL Language Specification (Revised).md` (`v0.3-draft`) — **Absent from repository** on `2026-12-10`.
- `VartaQL_Spec_v0.3_Redline.md` — **Absent from repository** on `2026-12-10`.

---

## 2. `LS01–LS18` Decision Table

| ID | Decision | Disposition | Implementation Delta Required from Current `HEAD` (`511edc7`) | Affected Crates |
|---|---|---|---|---|
| `LS01` | Single statement per transport request; multiline allowed; no blank-line block terminators | `ACCEPTED` | Preserve strict EOF check in `varta-vql`; ensure `varta-cli` REPL checks parser completeness (`parse_statement` error recovery for multiline continue) without blank-line delimiters | `varta-vql`, `varta-cli` |
| `LS02` | `true`/`false` predicates in P1; remove `where(1 == 1)`; keep filtered writes + cap | `ACCEPTED` | Gate literal-to-literal comparisons (`1 == 1`) behind P2 general expressions; confirm `where(true)`/`where(false)` works cleanly with `max_affected_rows` atomic cap (`L23`) | `varta-vql`, `varta-query` |
| `LS03` | Canonical `.take()`/`.group()`/`.aggregate()`, negotiated legacy mode, contextual keywords, backtick escaping | `ACCEPTED` *(2026-12-11: `0.2-legacy` opt-in; immediate migration error in `0.4`)* | Currently `varta-vql` accepts `.limit`/`.group_by`/`.agg` unconditionally in the same lexer tokens. Add explicit dialect/version negotiation (`0.4` vs `0.2-legacy`) + actionable migration diagnostics; convert stage keywords (`take`, `select`, `sort`, etc.) to contextual identifiers; add formatter roundtrip | `varta-vql`, `varta-protocol`, `varta-server`, `varta-cli` |
| `LS04` | Explicit `hex:`/`base64:` bytes encoding; feature-gated P2 `date`/`timestamp`/`decimal` (max 38 digits, checked arithmetic, explicit rounding, no `f64` money) | `ACCEPTED` *(2026-12-11: fixed 38-digit cap adopted)* | Tighten `Bytes` JSON/literal decoding to reject ambiguous unprefixed strings; verify `Decimal` precision cap (`<= 38`), explicit rounding (`half_even` default), calendar/UTC µs validation, and persisted disk/segment compatibility (`ADR-0006`) | `varta-types`, `varta-catalog`, `varta-storage`, `varta-vql`, `varta-query` |
| `LS05` | Exact mathematical `i64`/`f64` comparisons; no implicit mixed arithmetic; `Optional` ≠ `Nullable`; strict nested-path schema validation | `ACCEPTED` | Replace any lossy `as f64` integer comparison with exact mathematical ordering in `varta-types`; add nested object field validation in `varta-catalog` + persisted strict optional/nullable schema serialization | `varta-types`, `varta-catalog`, `varta-query`, `varta-sql` |
| `LS06` | Preserve 3VL, ordered short-circuit error preservation, no substituting unauthorized fields with `Missing`, opaque `FORBIDDEN` + audit | `ACCEPTED` | Enforce field/path authorization before evaluation (`varta-core`/`varta-query`) for predicates, sort keys, joins, aggregates, nested paths, & `EXPLAIN`; verify opaque external messages (`L11`) | `varta-query`, `varta-security`, `varta-core` |
| `LS07` | Typed `Relation`/`OrderedRelation`/`GroupedRelation`, `.take().where()` legal, projection drops unlisted fields, parameterized `.take($n)` | `ACCEPTED` | Already ordered `Vec<IrStage>` in `varta-ir`; add formal relation-type validator (`.group()` must precede `.aggregate()`) and P2 `$param` support in `.take($n)` | `varta-ir`, `varta-vql`, `varta-query` |
| `LS08` | Ascending UTF-8 `_id` tie-break (`256B` agreed limit), composite join/group/projection logical identities, cursor binding | `ACCEPTED` | Confirm `Limits.max_id_bytes` parity in `varta-catalog` & `varta-storage`; define keyset cursor struct (`P2+`) bound to snapshot/policy/fingerprint | `varta-types`, `varta-catalog`, `varta-storage`, `varta-query` |
| `LS09` | Join aliases, self-join `AMBIGUOUS_REFERENCE`, left join `Missing` (VartaQL) vs `NULL` (SQL), aggregate arity & empty/all-null rules | `ACCEPTED` | Currently `varta-vql` parses basic inner join; add `as <alias>`, outer left join (`Missing` vs SQL `NULL`), explicit `AMBIGUOUS_REFERENCE` on colliding fields, `count(path)` vs `count()`, empty global singleton vs grouped empty, and checked `sum` overflow | `varta-vql`, `varta-sql`, `varta-ir`, `varta-query` |
| `LS10` | P2 computed projections, checked `+ - * / %`, explicit casts, conditionals & basic string/date funcs; window/UDFs stay P3 | `ACCEPTED` | Extend `varta-ir`/`varta-query` expression evaluator (`Expr`/`ValueExpr`) with binary arithmetic, explicit `cast()`, `if()`, string/date helpers, bounded resource checks | `varta-vql`, `varta-ir`, `varta-query` |
| `LS11` | P1 filtered snapshot writes; P2 ordered bounded `.sort().take()` writes + `.get()` writes (`NOT_FOUND`); `unset` gated on grammar/schema ADR | `ACCEPTED` *(2026-12-11: P2 `update({ ... }, unset([...]))` adopted)* | Keep P1 writes filtered & bounded; implement P2 snapshot-fixed target list for `.sort().take().update/delete` (no new matching rows on commit) and `.get($id)` single-record `NOT_FOUND` writes | `varta-vql`, `varta-ir`, `varta-query`, `varta-core` |
| `LS12` | Versioned immutable contracts, strict pre-publish validation vs explicit provisional stream, intersected resource/spill limits | `ACCEPTED` | Audit `crates/varta-core/src/contracts.rs` (`S06`) to add streaming mode flag (`strict` vs `provisional`), verify bounded spill cleanup & terminal error behavior (`L21`) | `varta-core`, `varta-query`, `varta-server` |
| `LS13` | Admin-owned protected data policy across all entry points (VartaQL/SQL/SDK/embedded/API/bulk/cascade/drop) | `ACCEPTED` | Freeze protected collection policy rules across DDL/backup/restore/SQL/native before expanding `VQL10`; verify zero alternate bypasses | `varta-core`, `varta-security`, `varta-server` |
| `LS14` | Guarded mutation preview/approval/atomic consume under serialized commit coordinator; `UNKNOWN_COMMIT` reconciliation | `ACCEPTED` | Audit `crates/varta-core/src/guarded_mutations.rs` (`S07`) for subject/tenant/branch/param-digest/policy-epoch/target-version binding and crash/replay tests (`L19`, `L20a–d`) | `varta-core`, `varta-txn`, `varta-server` |
| `LS15` | Record-local `ensure` assertions (RYOW, atomic rollback on F/U); cross-record invariants deferred to P3 `M15` | `ACCEPTED` | Add `transaction: ... ensure ...` block lowering & execution in `VQL10` strictly bounded to record-local buffered writes (`UNSUPPORTED_FEATURE` for cross-record invariants before `M15`) | `varta-vql`, `varta-ir`, `varta-core` |
| `LS16` | Shared bound IR with dialect modes, short-circuit/error equivalence, safe scan fallback when optimizer unsure | `ACCEPTED` | Maintain `SemanticMode::{VartaQl, Sql}` across `varta-ir` & optimizer; expand differential scan vs index property tests (`VQL12`) | `varta-ir`, `varta-query`, `varta-sql` |
| `LS17` | Unified diagnostic codes (`LS17` table), precedence, safe byte spans, `UNKNOWN_COMMIT` outcome lookup | `ACCEPTED` | Add missing enum variants (`AmbiguousReference`, `ConstraintViolation`, `AssertionFailed`, `ContractViolation`, `SnapshotExpired`, `NumericOverflow`, `InvalidCursor`, `Cancelled`) to `varta_types::ErrorCode` | `varta-types`, `varta-protocol`, `varta-server` |
| `LS18` | Version/feature negotiation, CLI/SDK compat, Studio checklist (`VartaDB-Connector` separate repo) | `ACCEPTED` | Add `language_version` negotiation to `/v1` `QueryRequest` & `/v1/capabilities`; keep `vartadb/VartaDB-Connector` synchronized; mark Studio external verification explicitly until tested | `varta-protocol`, `varta-server`, `varta-cli` |

---

## 3. Redline Crosswalk (`A1–A7`, `B1–B6`, `C1–C5`)

> **Status: `PENDING_INPUT`** — Both `VartaQL Language Specification (Revised).md` (`v0.3-draft`) and `VartaQL_Spec_v0.3_Redline.md` were absent from `/Users/daniel/DEV/VARTADB`. Specific `A1–A7`, `B1–B6`, and `C1–C5` proposal mappings will be populated without guessing as soon as those two files are supplied by the owner (no implementation of any disputed redline proposal will proceed prior to review).

---

## 4. Material Unresolved Decisions Requiring Owner Review Before `VQL03–VQL15`

1. **Supply Missing `v0.3-draft` & `Redline` Inputs:** Provide `VartaQL Language Specification (Revised).md` and `VartaQL_Spec_v0.3_Redline.md` (or confirm PRD v1.6 §7B `LS01–LS18` + `v0.4` draft supersedes them directly without needing redline crosswalk).
2. **`Decimal` Maximum Precision & Storage Format (`LS04`):** Confirm fixed 38-digit maximum (`i128` + `scale: u8`) and on-disk VDBS v2 / canonical JSON representation (`{"$decimal":"123.45"}`) for `VQL04`.
3. **Legacy Dialect Horizon (`LS03`):** Confirm whether legacy aliases (`.limit`, `.group_by`, `.agg`) remain accepted behind explicit `language_version = "0.2-legacy"` during `v0.4` or emit an immediate migration warning/error on `v0.4`.
4. **P2 `.unset([...])` Syntax (`LS11`):** Approve exact method syntax (`update({ ... }, unset([field1, ...]))` vs standalone `.unset(...)`) before implementing `VQL03`/`VQL10`.
