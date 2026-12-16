# EP03 VartaScript Implementation Plan (`EP03-A` – `EP03-E`)

**Status:** `PROPOSED` (`PLAN_AND_DRAFT` on `p3/ep03-vartascript-spec`, [ADR-0022](../adr/0022-ep03-vartascript-compiler-and-runtime.md))  
**Baseline:** `phase-3-dev` (`fc7197b07b2fea6aba351e328f3bd1e890ad5b49`), workspace `0.2.0-dev`  
**Rule:** One dependency-ready vertical slice at a time; no production code until explicit owner approval.

---

## 1. Staged Vertical Slices

| Slice | Branch | Scope | Exit Evidence (`VST-*` + Governance) |
|---|---|---|---|
| **EP03-A** | `p3/ep03-a-parser` | Add `crates/varta-script` (`#![forbid(unsafe_code)]`, depends on `varta-types`); UTF-8 source loader, 4-space indent lexer, bounded Pratt/iterative parser, arena AST + spans, source/token/depth/error-count caps | `VST-L01..L06`, `VST-S07` (parser bounds), golden AST snapshots, fuzz target `vscript_parser` (`>= 900s`) |
| **EP03-B** | `p3/ep03-b-runtime` | Name resolution, strict type & effect lattice (`PURE < READ < WRITE`), acyclic call DAG, checked `Int`/`Decimal` (`HALF_EVEN`/`HALF_UP`/`DOWN`), `Option`/`List`/`record`, PIR lowering + verifier, budgeted frame interpreter, `UserError` (`PURE` only) | `VST-T01..T07`, `VST-C01..C08`, `G01–G04`, `proptest` vs independent reference evaluator, fuzz target `vscript_pir_decode` |
| **EP03-C** | `p3/ep03-c-query` | `CompileBinder` + `ScriptHost` adapters in `varta-core`; token-aware `:name` -> `$1..$n`/`$name` translation over `varta-sql`/`varta-vql`/`varta-ir`; streaming row/byte cap enforcement; `SEC-03`/`SEC-04` invoker RBAC, tenant isolation, field masking, schema invalidation | `VST-Q01..Q07`, `VST-S01..S06`, `VST-S08`, `G05`, SQL/VartaQL parity & hidden-field oracle tests |
| **EP03-D** | `p3/ep03-d-write` | `WRITE` procedure execution on caller txn; `M15` SSI + `TD02` VartaRules + `FK`/`CHECK`/`UNIQUE`; M14 CoW branch isolation; `ADR-0016` audit & `ADR-0017` committed-only CDC; failpoint crash recovery (`BeforeWalWrite`/`AfterWalWriteBeforeSync`); `VST-X10` only if `TD03` accepted | `VST-X01..X08` (+ `X09` if retry contract approved, `X10` if `TD03` accepted), `G06`, deterministic concurrency barriers |
| **EP03-E** | `p3/ep03-e-qualify` | `/v1/capabilities` negotiation (`vartascript` `1.0`), bounded telemetry, sanitized diagnostics, CLI/SDK/Studio opt-in integration (gated), 60-min encrypted soak, multi-OS CI, VARF manifest | `VST-O01..O06`, 60-min soak + encrypted reopen, `cargo fmt/clippy/test/deny/audit`, `validate_governance.py --ci` |

---

## 2. Hard Integration Boundaries

- **`EP06` (`VS-DEPLOY`):** Persistent catalog objects, `CREATE/ALTER/DROP/CALL`, `EXECUTE` grants, and backup/upgrade format migration require a separate `EP06` ADR and owner authorization. `EP03` compiles and executes explicitly registered/in-memory or authorized session modules without mutating on-disk catalog formats prematurely.
- **`EP04` (`VS-TRIGGER`) & `EP05` (`VS-ASYNC`):** Synchronous row triggers (`OLD`/`NEW` bounded context) and durable `AFTER COMMIT` transactional outbox/scheduler remain separate milestones.
- **`TD02` (`VartaRules`) & `TD03` (`VartaUndo`):** `TD02` (`40bcb8e`) enforces commit-time invariants on all `EP03-D` writes. `TD03` (`p3/td03-vartaundo`) remains gated until owner acceptance.
- **`VartaDB-Connector` & `VartaDB-Studio`:** Opt-in capability negotiation and diagnostics only after `EP03-E` engine qualification; existing SQL/VartaQL clients remain unaffected.
- **Proposed PRD V7 `VartaCache` / `VartaRESP` Boundary (`NOT AUTHORIZED`):** Future `VartaCache` / `VartaRESP` cache-tier and RESP3 protocol proposals in `PRD V7` are **NOT authorized** in `EP03`. `crates/varta-script` maintains a clean forward-compatible boundary by staying transport- and cache-agnostic (no RESP/cache dependencies, no `varta-server`/`varta-protocol` coupling), ensuring `EP03-A`..`E` neither depends on nor prematurely exposes `VartaCache`/`VartaRESP`.

---

## 3. Risk Register

| ID | Risk | Severity | Mitigation |
|---|---|---|---|
| `R-VS-01` | `:name` vs `$1` parameter mismatch causes SQL injection or literal corruption | `P0` | Token-aware dialect lexer translation in `varta-core`; reject dynamic SQL/identifiers; `G05` + `VST-S04` |
| `R-VS-02` | `Decimal` `"DOWN"` conflated with `RoundingMode::Floor` on negatives | `P1` | Implement explicit toward-zero `Down` rounding in `varta-script`/`varta-types`; `G01` negative tests |
| `R-VS-03` | Result row/byte cap checked only after full engine materialization | `P1` | Stream/bound rows inside `ScriptHost` adapter; fail closed on cap (`VST-Q06`) |
| `R-VS-04` | Hidden-field or masking inference via error messages or timing | `P0` | Reuse `VQL11` non-enumerating `FORBIDDEN "access denied"` + sanitized `UserError` |
| `R-VS-05` | Blocking Tokio reactor during CPU-heavy PIR interpretation | `P1` | Cooperative fuel-quantum yields or bounded blocking pool; no locks across `.await` |
| `R-VS-06` | `TD03` not yet accepted when `EP03-D` starts | `P2` | Gate `VST-X10` explicitly on `TD03` owner acceptance |

---

## 4. Explicit Owner Decisions Required at Gate

1. Approve **ADR-0022** (`EP03` typed PIR + budgeted Rust interpreter, `crates/varta-script` crate addition).
2. Approve **Stage A Reconciliations** (`:name` -> `$1..$n` token-aware bridge, explicit `RoundingMode::Down` toward-zero semantics, `Date` vs `Timestamp` projection distinction, `VST-X10` gated on `TD03`).
3. Approve **Initial `EP03` Scope** (`VS-CORE` + `VS-DB` via `EP03-A`..`EP03-E`, keeping `EP06`/`EP04`/`EP05` separately gated) and authorize starting **`EP03-A`** on `p3/ep03-a-parser`.
