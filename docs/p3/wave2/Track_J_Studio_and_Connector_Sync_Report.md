# Track J — `VartaDB-Studio` & `VartaDB-Connector` Synchronization Report

**Document ID:** `WAVE2-TRACK-J-001`  
**Status:** `AUDIT_COMPLETE` (`CONDITIONAL_GO` — API/E2E remediation required; **NO heavy builds executed**)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. Repository State Observed (Read-Only Inspection)

| Repository | Branch | HEAD SHA | Working Tree | Notes |
|---|---|---|---|---|
| `/Users/daniel/DEV/VartaDB-Studio` | `p3/td02-studio-vartarules` | `e24ebad` | `M Cargo.lock` (dirty) | Stacks `M15` SSI (`4d8ddcb`), `M14` branches/AS OF (`c9fdb77`), `TD02` VartaRules (`e24ebad`) on top of `phase-2.6-validation`. |
| `/Users/daniel/DEV/VartaDB-Connector` | `p3/m15-connector-ssi` | `b9d27d0` | Clean | Adds `Serializable` isolation, `SQLSTATE 40001` detection, `capabilities()`, and bounded retry across SDKs (`ab5b86e`, `6a311b4`, `b9d27d0`). |

---

## 2. `VartaDB-Studio` Audit (`e24ebad`)

### Verified Findings
1. **`.agg()` vs `.aggregate()` Alignment (Resolved in Studio):**
   - `grep` across `crates/` and `web/src/` confirms **0** occurrences of `.agg(`; Studio already emits `.aggregate(...)` in `crates/studio-model/src/query_ir.rs`, `web/src/query-builder/code-editor/grammar.ts`, `web/src/query-builder/vartaql-adapter/index.ts`, `crates/studio-server/src/ai_assistant.rs`, and `qb_p7_ai_assistant_e2e.rs`.
   - *(Note: Wave 1's assumption that Studio still used `.agg(` is corrected by this direct inspection.)*
2. **Workspace Path Coupling:**
   - `crates/studio-server/Cargo.toml` references `../../../VARTADB/crates/*` (main `VARTADB` checkout), not `VartaDB-p3-parallel` or `phase-3-dev` worktrees.
   - `Cargo.lock` has an uncommitted local modification (`M Cargo.lock`).
3. **API & Feature Alignment Gaps:**
   - `crates/studio-adapter/src/lib.rs` probes `/v1/health`, `/v1/capabilities`, and `/v1/metrics`, including `serializable_isolation` (`M15`), and `query_builder.rs` handles `IrStatement::CreateRule` / `DropRule` / `ListRules` (`TD02`) and `M14` branches.
   - **Gaps:**
     - `TD03` (`VartaUndo`), `EP03` (`VartaScript` editor/executor), `M16-A`/`M16-B` cluster topology, and Enterprise services (`VartaSentinel`, `VartaShield`, `VartaVault`) have **no** Studio UI/adapter support yet.
     - `Studio` has **not** been compiled or E2E-tested against `p3/parallel-prep` or `M16-A` in this session (blocked by host `2.6 GiB` free disk constraint).

### Required Fixes (`VartaDB-Studio`)
1. Cleanly resolve or commit/revert the dirty `Cargo.lock` on `p3/td02-studio-vartarules`.
2. Add capability negotiation flags for `temporal_branches` (`M14`), `varta_rules` (`TD02`), `varta_undo` (`TD03`), and `varta_script` (`EP03`) in `CapabilityMatrix` (`studio-adapter`).
3. Run full `cargo test` + Playwright/Web E2E against a live `varta-server` on a runner with sufficient disk (`> 20 GiB` free).

---

## 3. `VartaDB-Connector` Audit (`b9d27d0`) & 6-SDK E2E Status

`VartaDB-Connector` contains 10 SDKs (`cpp`, `dotnet`, `go`, `java`, `jdbc`, `odbc`, `php`, `python`, `ruby`, `typescript`) and 5 data connectors (`airflow`, `flink`, `kafka`, `powerbi`, `tableau`).

### 6-SDK Status Matrix (Honest Reporting — Compile-Only != E2E)

| SDK | Location / Version | `M15` SSI (`40001` + `RunSerializable`) | `M14` Branches / `AS OF` / `TD02` Rules | Host Toolchain | E2E Status Against Live Server |
|---|---|---|---|---|---|
| **Rust (`varta-client`)** | `VARTADB/crates/varta-client` (`0.2.0-dev`) | Implemented in core | Tracks `varta-protocol` | `cargo` installed (build **prohibited** on `p3/parallel-prep`) | **`NOT_RUN`** on `p3/parallel-prep` (2.6 GiB disk) |
| **Python** | `VartaDB-Connector/sdks/python` (`0.2.0`) | Implemented (`capabilities()`, `begin_transaction(isolation_level=...)`, `40001` retry) | Not yet surfaced as typed helpers | `python3` installed | **`NOT_RUN`** (mock unit tests exist; live server E2E not run) |
| **Go** | `VartaDB-Connector/sdks/go` | Implemented (`VartaError.SQLState`, `RunSerializable`, `idempotencyKey`) | Not yet surfaced | `go = NOT_INSTALLED` | **`NOT_RUN`** (blocked on missing Go toolchain + server) |
| **Java** | `VartaDB-Connector/sdks/java` (`0.1.0-alpha`) | Implemented (`VartaException.getSqlstate`, `isSerializationFailure`) | Not yet surfaced | `java` installed (`mvn` not checked/used) | **`NOT_RUN`** (mock unit tests exist; live server E2E not run) |
| **PHP** | `VartaDB-Connector/sdks/php` | Implemented (`isSerializationFailure`, `supportsSerializableIsolation`) | Not yet surfaced | `php = NOT_INSTALLED` | **`NOT_RUN`** (blocked on missing PHP CLI + server) |
| **TypeScript** | `VartaDB-Connector/sdks/typescript` (`0.2.0`) | Implemented (`runSerializable`, `isSerializationFailure`) | Not yet surfaced | `node = NOT_INSTALLED` | **`NOT_RUN`** (blocked on missing Node.js + `tsc` + server) |

### Required Fixes (`VartaDB-Connector`)
1. **SDK Version Parity:** Align `sdks/java/pom.xml` (`0.1.0-alpha`) and unversioned `go`/`php` metadata with `0.2.0` / `v0.2.0-alpha.1` server protocol.
2. **Phase 3 Feature Parity:** Add typed helpers for `M14` (`branch`, `AS OF`), `TD02` (`VartaRules`), and `EP03` (`VartaScript` call) across all 6 target SDKs once server APIs stabilize.
3. **True Live-Server E2E Matrix:** Execute live-server E2E (not HTTP mock tests) for all 6 SDKs on a CI runner with `cargo`, `python3`, `go`, `jdk/maven`, `php`, and `node` installed.

---

## 4. Track J Recommendation
**`CONDITIONAL_GO`** — Studio `.aggregate(` alignment is verified, and `M15` SSI is implemented across the target SDKs, but **live 6-SDK E2E is `NOT_RUN`** due to missing local toolchains (`go`, `php`, `node`) and the `2.6 GiB` disk limit.
