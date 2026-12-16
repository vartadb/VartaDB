# EP03-C Conformance & Security Matrix

**Document:** `EP03-C-MATRIX-001`  
**Status:** `PROPOSED` (Documentation-Only Architecture Preparation — all `VST-*` cases are `NOT_RUN` / planned)  
**Branch:** `p3/ep03-c-db-architecture-prep`  
**References:**
- [VartaScript_Conformance_and_Testing_Specification.md](../plan/VartaScript_Conformance_and_Testing_Specification.md)
- [VARTASCRIPT_TRACEABILITY_AND_VARF_PLAN.md](VARTASCRIPT_TRACEABILITY_AND_VARF_PLAN.md)
- [EP03_C_ARCHITECTURE_PACKAGE.md](EP03_C_ARCHITECTURE_PACKAGE.md)

---

## 1. Requirements & Golden Fixture Traceability (`VS07–VS09`, `VS11`, `VS13`, `VS14`, `G05–G06`)

All `VS*` and `VST-*` identifiers are subordinate to `VARF` (`VF-001–032`) without renumbering existing `VF-*` IDs.

| Requirement / Fixture | Slice Ownership | VARF Domains (`VF-*`) | Mapped `VST-*` Groups | Security / Integrity Control |
|---|---|---|---|---|
| `VS07` (Static SQL integration) | `EP03-C` | `VF-004`, `VF-005`, `VF-020` | `VST-Q01`, `VST-Q03`, `VST-Q04`, `VST-Q06`, `VST-Q07` | Token-aware `:name` → `$1..$n` via `varta-sql` lexer; no string interpolation; streaming caps. |
| `VS08` (Static VartaQL integration) | `EP03-C` | `VF-004`, `VF-013` | `VST-Q02`, `VST-Q03`, `VST-Q05` | Token-aware `:name` → `$name` via `varta-vql` lexer; single-statement allowlist; SQL parity. |
| `VS09` (Transaction contract) | `EP03-C` (read) / `EP03-D` (write) | `VF-002`, `VF-003`, `VF-006..009`, `VF-026` | `VST-X01..X10` (`EP03-D`; `X10` gated on `TD03`) | Caller txn inheritance; no nested `COMMIT`/`ROLLBACK`; `M15` SSI + `TD02` VartaRules; fail-closed SI. |
| `VS11` (Security, RBAC, masking, audit/CDC) | `EP03-C` / `EP03-D` | `VF-015`, `VF-016`, `VF-018`, `VF-020` | `VST-S01..S08` | Security Invoker Only; `SEC-03`/`SEC-04`/`VQL11` non-enumerating masking; `ADR-0016` audit; `ADR-0017` CDC. |
| `VS13` (Deploy/catalog boundary) | `GATED (EP06)` | `VF-004`, `VF-012`, `VF-016` | `VST-D01..D06` (**DEFERRED**) | Persistent catalog DDL, `EXECUTE` grants, and backup/upgrade migration remain gated on `EP06`. |
| `VS14` (Resource, durability & branch/recovery) | `EP03-C` (caps/cancel) / `EP03-D` (recovery) | `VF-010`, `VF-011`, `VF-019`, `VF-022` | `VST-Q06`, `VST-S06`, `VST-S07`, `VST-X07..X09` | Streaming 1k rows / 4 MiB bytes; 5s deadline; `M14` branch isolation; no WAL code replay. |
| `G05` (`lookup` parameter binding) | `EP03-C` | `VF-004`, `VF-020` | `VST-Q03` | Quotes/SQL metacharacters/comments in `name: Text` bound out-of-band; missing/extra/dup keys rejected. |
| `G06` (`transfer` atomic write) | `EP03-D` (designed in `EP03-C`) | `VF-002`, `VF-003`, `VF-006..011` | `VST-X02`, `VST-X04`, `VST-X05` | Atomic rollback on debit/credit failure; `M15` SSI; `TD02` nonnegative rule; `ADR-0016`/`0017` parity. |

---

## 2. `VST-Q01..Q07` & `VST-S01..S08` Conformance & Security Mitigation Matrix

| Test ID | VARF (`VF-*`) | Threat / Failure Mode | Architectural Mitigation (`EP03-C`) | Verification Criteria (`NOT_RUN`) |
|---|---|---|---|---|
| `VST-Q01` | `VF-004`, `VF-005` | Typed SQL `SELECT`/CRUD mismatch or wrong affected count | `CompileBinder` checks `RecordDescriptor` vs `varta-ir` output; actual affected count from `varta-query`. | Exact typed rows returned; `affected_rows` matches actual mutations. |
| `VST-Q02` | `VF-004`, `VF-005` | VartaQL syntax drift or SQL/VartaQL semantic divergence | Pinned VartaQL v0.4 fixtures bound through shared `varta-ir` pipeline. | Identical data/outcomes between SQL and VartaQL fixtures. |
| `VST-Q03` | `VF-004`, `VF-020` | SQL/VartaQL injection via `:name` values or dynamic templates | Token-aware `:name` → `$1..$n` / `$name` translation; non-literal templates & dynamic identifiers rejected. | `G05` payloads with `'`, `--`, `/*`, `;` match literally without altering AST. |
| `VST-Q04` | `VF-004`, `VF-005` | Unsafe coercion (`NULL` → non-`Option`, `Missing`, `Date` vs `Timestamp`) | Strict `Option[T]` mapping; VartaQL `Missing` rejected; explicit `Date` vs `Timestamp` descriptor check. | `NULL` into `T` fails with `TypeError`; `Missing` fails; `Date`/`Timestamp` mismatch fails. |
| `VST-Q05` | `VF-004`, `VF-013` | Effect escalation or DDL/multi-stmt/txn control smuggling | `CompileBinder` allowlist rejects `;`, DDL, `BEGIN`/`COMMIT`/`ROLLBACK`, `BRANCH`, `RULE`, `UNDO`. | All disallowed statements fail at bind time before any execution. |
| `VST-Q06` | `VF-013`, `VF-020` | OOM via unbounded query result materialization | Streaming iterator in `ScriptHost::execute_bound` aborts at `1,000` rows or `4 MiB` bytes. | Oversized result fails with `ResourceLimit`; no silent truncation. |
| `VST-Q07` | `VF-004`, `VF-013` | Stale cached plan bypassing DDL, RBAC, masking, or `TD02` rules | Cache key includes schema + policy generation; `ScriptHost` validates generation before execution. | Concurrent DDL/policy change forces rebind or fails closed before side effects. |
| `VST-S01` | `VF-015`, `VF-016` | Privilege escalation via routine invocation (`SECURITY DEFINER` abuse) | Security Invoker Only; routine invoke permission separate from table/collection `READ`/`WRITE`. | Caller without table `SELECT` receives `Forbidden` even if routine compiles. |
| `VST-S02` | `VF-015`, `VF-016` | Cross-tenant, cross-database, or cross-branch data access | `SecurityContext` pins tenant/db/branch; cross-namespace literals/handles rejected. | Cross-tenant/db/branch query or handle attempt returns `Forbidden`. |
| `VST-S03` | `VF-016`, `VF-020` | Masked-field inference via predicates, aggregates, joins, or errors | `varta-security` filters/masks before materialization; `VQL11` non-enumerating `"access denied"`. | Masked column predicates/aggregates/errors leak zero masked values. |
| `VST-S04` | `VF-016`, `VF-018` | TOCTOU privilege revocation between compile, invoke, query, and commit | Deterministic revocation barrier checked in `ScriptHost` at query and commit boundaries. | Revoked caller fails closed at next barrier with `Forbidden`. |
| `VST-S05` | `VF-015`, `VF-018` | Sandbox escape (filesystem, network, shell, `eval`, FFI, clock, RNG) | `#![forbid(unsafe_code)]`; closed intrinsic whitelist (`VS-LANG-001` §10); no ambient host I/O. | Disallowed intrinsics/imports rejected at compile time; zero ambient access. |
| `VST-S06` | `VF-017`, `VF-024` | DoS via CPU, memory, recursion, or aggregate tenant exhaustion | Unified non-resettable budgets (`1M` fuel, `16 MiB` live values, `32` call depth, `100` queries, `5s` deadline). | Exhaustion triggers noncatchable `ResourceLimit` and marks txn rollback-only. |
| `VST-S07` | `VF-017`, `VF-019` | Hung Tokio worker, lock across `.await`, or post-commit cancel misreport | Safe-point `check_cancelled()`; bounded blocking pool/yield; `UnknownCommit` on post-commit cancel. | Cancel during loop/query/commit terminates promptly; committed write not reported as rollback. |
| `VST-S08` | `VF-015`, `VF-018` | Audit log secret leakage, missing audit, or aborted CDC emission | `ADR-0016` sanitized metadata only (fail-closed); `ADR-0017` committed-only main CDC. | Raw args/secrets absent from audit; aborted txn emits 0 CDC events. |
