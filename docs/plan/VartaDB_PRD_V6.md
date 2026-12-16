# VartaDB — Product Requirements & Engineering Specification (PRD V6)

**Version:** 1.7 (PRD V6) | **Date:** 2026-12-13 | **Status:** `APPROVED BASELINE (Stage A/B T00–T01 Authorized via OD-01..OD-05; T02+ & P3 Gated)`  
**Audience:** Maintainers, Codex, Antigravity, QA/Security/Performance Agents  
**Canonical branding:** VartaDB; executable `vartadb`; native query language **VartaQL** (`.vql`, protocol `"vartaql"`); mandatory compatibility interface **SQL** (`.sql`, protocol `"sql"`).

---

## Normative Precedence & Companion Index

**Precedence Order:**
1. **Explicit Owner Decisions & Security/Durability Invariants** (no bypasses, no weakened `fsync`/AEAD/RBAC, no fabricated `PASS`).
2. **This PRD V6 (`internal v1.7`)** — product scope, release boundaries, acceptance gates, and `S01–S12` / `VQL01–15` / `SQLC01–10` / `CLI01–10` / `T00–13` / `FMC01–10`.
3. **Approved Language Specifications & ADRs** — [VartaQL_Language_Specification_v0.4.md](../spec/vartaql-v0.4/VartaQL_Language_Specification_v0.4.md), [VartaQL_Formal_Grammar.ebnf](../spec/vartaql-v0.4/VartaQL_Formal_Grammar.ebnf), [VartaDB_SQL2023_Conformance_Specification.md](VartaDB_SQL2023_Conformance_Specification.md), [VartaDB_CLI_Technical_Specification.md](VartaDB_CLI_Technical_Specification.md), and `docs/adr/0001..0013`.
4. **VARF Evidence & Validation Protocol** — [VartaDB_Testing_Validation_Protocol.md](../../VartaDB_Testing_Validation_Protocol.md), [VartaDB_Testing_Knowledge_Base_V2.md](VartaDB_Testing_Knowledge_Base_V2.md), [VartaDB_Testing_Implementation_Plan_V2.md](VartaDB_Testing_Implementation_Plan_V2.md), and [validation_manifest.json](../validation_manifest.json).

**Companion Document Index:**
- [VartaDB_SQL2023_Conformance_Specification.md](VartaDB_SQL2023_Conformance_Specification.md) & [VartaDB_SQL2023_Feature_Matrix.md](VartaDB_SQL2023_Feature_Matrix.md)
- [VartaDB_CLI_Technical_Specification.md](VartaDB_CLI_Technical_Specification.md)
- [VartaDB_Testing_Knowledge_Base_V2.md](VartaDB_Testing_Knowledge_Base_V2.md) & [VartaDB_Testing_Implementation_Plan_V2.md](VartaDB_Testing_Implementation_Plan_V2.md)
- [VartaDB_V6_Traceability_Matrix.md](VartaDB_V6_Traceability_Matrix.md) & [VartaDB_V6_Change_Log_and_Approval.md](VartaDB_V6_Change_Log_and_Approval.md)
- **Proposed `EP03` VartaScript Package (`PLAN_AND_DRAFT`, `ADR-0022`):** [VartaScript_Language_Specification_V1.md](VartaScript_Language_Specification_V1.md), [VartaScript_Compiler_Architecture.md](VartaScript_Compiler_Architecture.md), [VartaScript_Conformance_and_Testing_Specification.md](VartaScript_Conformance_and_Testing_Specification.md), [EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md](../p3/EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md), [VARTASCRIPT_TRACEABILITY_AND_VARF_PLAN.md](../p3/VARTASCRIPT_TRACEABILITY_AND_VARF_PLAN.md)

---

## Revision History

- **Revision 1.1:** Dual-language architecture mandatory from P0; basic SQL is a P1 exit requirement.
- **Revision 1.2:** VartaQL replaces the working name VQL; companion `VartaQL_Language_Specification.md` defines P1/P2 semantics.
- **Revision 1.3:** Synchronized baseline against `39cd6264e955128cb667a9671904440ec603b98d`; added Phase 2.5 (`S01–S12`) remediation gate.
- **Revision 1.4:** Added enterprise programmability (`EP01–06`), trusted data controls (`TD01–07`), intelligent database (`AI01–05`), unified platform (`UP01–04`), and research (`RD01–05`).
- **Revision 1.5:** Added Financial Mission-Critical (`FMC01–10`, Section 10B) target roadmap.
- **Revision 1.6:** Added mandatory Phase 2.6 VartaQL Language Stabilization (`VQL01–VQL15`, `LS01–LS18`, Section 7B).
- **Revision 1.7 (PRD V6, 2026-12-13):** Full standalone successor to V5 integrating:
  1. **ISO/IEC 9075:2023 SQL Standards Alignment (`SQLC01–10`)** in Section 7A/7B (scoped S2 closure + verifiable standard Feature ID taxonomy; distinct from PostgreSQL wire/syntax).
  2. **Unified `vartadb` CLI Specification (`CLI01–10`)** in Section 8 & `VQL13` (REPL parser-completeness, backslash meta-commands, capability introspection, machine JSON/CSV/table output, secret-safe auth).
  3. **Permanent VARF Validation Framework (`T00–13`, `VF-001–032`)** across P0–P5 in Sections 2, 3, and 13 (adding `VF-028..032`, strict evidence schema, runner isolation, and independent oracle rules).
  4. **Updated Repository Baseline (`511edc75` + local `VQL01–VQL15` qualification)** in Section 0 without altering any prior IDs, budgets, or Phase 3 gates.
- **Revision 1.8-draft (PRD V6 VartaScript Addendum, 2026-12-16, `p3/ep03-vartascript-spec`):** Proposed `EP03` integration (no production code authorized):
  1. **VartaScript Subordinate Requirements (`VS01–VS20`)** integrated under `EP03` in Section 10C, preserving all existing `M0–M21`, `S01–S12`, `VQL01–15`, `SQLC01–10`, `CLI01–10`, `EP01–06`, `TD01–07`, `AI01–05`, `UP01–04`, `RD01–05`, `FMC01–10`, and `VF-001–032` (`T00–13`) IDs without renumbering.
  2. **Explicit Cross-Milestone Boundaries:** Defines `EP03` staged delivery (`EP03-A..E`) and hard boundaries with `EP04` (`VS-TRIGGER`), `EP05` (`VS-ASYNC`), `EP06` (`VS-DEPLOY`), `TD02` (`VartaRules`), `TD03` (`VartaUndo`, gated on `TD03` owner acceptance), `VartaDB-Connector`, and `VartaDB-Studio`.
  3. **Architecture & VARF Alignment:** Links proposed `ADR-0022` (typed PIR + budgeted Rust interpreter over shared `varta-ir` and `varta-types`) and maps all `62` `VST-*` conformance test groups (`G01–G06` fixtures) into `VF-001–032`.
  4. **Reconciled Baseline Note:** Preserves `§0` historical P2.6 baseline while noting Phase 3 development progression (`M15` SSI, `M14` CoW branches, and `TD02` VartaRules `OWNER_APPROVED` at `40bcb8e`/`fc7197b`; `TD03` in local qualification on `p3/td03-vartaundo`; `v0.2.0-alpha.1` immutable; `0.2.0-dev` workspace; `SQLC01` and `Independent Human Reviewer` unchanged).

---

## 0. Current Baseline & Governance State

- **Git HEAD / Branch:** `main` at `511edc7599aa32ece7c9d1182c377b4e8017f697` (tag `v0.1.0-alpha` at `ef3babf`; archive branch `phase-2.5-validation`). Standalone multi-language connectors live in `vartadb/VartaDB-Connector`; `VartaDB-Studio` lives in a separate private repository (`NOT VERIFIED` in engine CI).
- **Workspace Crates (16 verified via `cargo metadata`):** `varta-types`, `varta-catalog`, `varta-storage`, `varta-security`, `varta-txn`, `varta-vql`, `varta-sql`, `varta-ir`, `varta-query`, `varta-core`, `varta-protocol`, `varta-server`, `varta-client`, `varta-cli`, plus examples `varta-admin` and `varta-cms` (all first-party crates enforce `#![forbid(unsafe_code)]`).
- **Toolchain & OS Verified Locally:** `rustc 1.100.1` (`2026-11-25`), `cargo 1.100.1`, `aarch64-apple-darwin` (Apple M1).
- **Phase 2.5 (`S01–S12`) & Phase 2.6 (`VQL01–VQL15`) Status:**
  - `S01–S12` passed (`v0.1.0-alpha` pre-release authorized `2026-12-10`; remote multi-OS CI `48473615185` green on `99687d8b`).
  - `VQL01–VQL15` executed locally in working tree (`2026-12-13`: `fmt`, `clippy -D warnings`, `--all-features` 125/125 across 50 suites, `--no-default-features` 125/125, `--release` build, `validate_governance.py --ci` & `--phase-gate` all `PASS`; see [PHASE_2_6_QUALIFICATION_REPORT.md](../PHASE_2_6_QUALIFICATION_REPORT.md)).
  - **Open Gaps / Unrun Checks:** Local `VQL01–VQL15` changes are unpushed; remote Linux/Windows CI, `cargo-deny`, `cargo-audit`, `cargo-fuzz`, and external `VartaDB-Studio` compatibility re-tests remain `NOT RUN` locally. **SQLC01–10**, **CLI01–10**, and **VARF (`T00–13` / `VF-001–032`)** introduced by PRD V6 are **`PLANNED`** and require owner approval before implementation.
- **Non-Negotiable Invariants:** Preserve existing license files (`Apache-2.0` + Commercial Enterprise), never weaken `fsync`/AEAD/RBAC, never start Phase 3 (`P3A/P3B/P3C/P3-FMC`) or push/release without explicit owner authorization.

---

## 1. Mission & Product Positioning

Build an original, secure-by-default, async-first, portable database engine in Rust combining enterprise relational reliability and complex-query rigor with document-database developer simplicity across embedded and server deployments, memory and durable disk/hybrid modes.

“Oracle-class” is a long-term capability aspiration, not a claim of compatibility, feature parity, certification, or performance. Do not copy proprietary internals. Prove correctness before optimizing throughput.

### Target Users
- Application developers needing schema-flexible CRUD plus trustworthy ACID transactions.
- SaaS teams requiring isolated tenants, predictable resource quotas, and committed CDC streams.
- Edge/embedded applications requiring local encrypted persistence without a separate server.
- Data/AI teams needing governed, auditable operational data access.
- Enterprise teams requiring complex joins, temporal recovery, governance, and later horizontal scaling.

### Key Differentiation Hypotheses
1. One logical data/query model across embedded and client/server deployments with explicit durability profiles.
2. Composable, typed **VartaQL** pipelines with enforceable query contracts and guarded mutation intents, plus an explicitly scoped **SQL:2023-aligned dialect**, both lowered into one shared typed query IR (`varta-ir`).
3. Policy-aware queries shared across human users, services, CLI, and AI agents with preview/approval for risky mutations.
4. Native committed CDC streams with resumable offsets.
5. Temporal provenance and isolated CoW branches (`P3`) for safe simulation.
6. Declarative resource, residency, and latency policies with observable enforcement.

### Success Measurements
- New developer builds an authenticated CRUD + transaction app within 15 minutes via tutorial.
- Acknowledged synchronous durable commits survive the supported crash model with zero partial transactions.
- Identical query semantics across supported OSes and memory/disk modes (except documented durability boundaries).
- Reproducible benchmark reports with latency percentiles (`p50/p95/p99/p99.9`), throughput, RSS, CPU, errors, and dataset size.
- Zero knowingly unresolved critical/high security defects at any release gate.

---

## 2. Release Plan & Cross-Cutting VARF Scope

| Release | Must Deliver | Explicitly Excluded |
|---|---|---|
| `P0` Foundation | Rust workspace, ADRs, CI, spec fixtures, threat model, test harness (`T00–T02`) | Database readiness claims |
| `P1` MVP / Developer Preview | Single process, embedded + server, document + KV access, VartaQL subset & basic SQL S1, primary/secondary indexes, SI transactions, memory & durable disk, WAL/recovery, TLS/auth/RBAC, limits, backup/restore, benchmark | Production certification, cluster, PG wire, advanced SQL, graph/vector, arbitrary scripts |
| `P2` Production Candidate | Hardening, `VDBS` v2 segments/compaction, `HybridBlockCache`, typed query contracts, guarded mutations, shared joins/aggregates, nonrecursive CTEs/subqueries, constraints, tenant isolation, CDC, online index build, PITR, SDKs | Global distribution, full Oracle/SQL:2023 Core parity |
| `P2.5` Remediation Gate (`S01–S12`) | Restore CI, close P1/P2 gaps, validate security/scale/portability, cut `v0.1.0-alpha` | Distributed features or production claims |
| `P2.6` VartaQL, SQL:2023 Baseline, CLI & VARF (`VQL01–15`, `SQLC01–07`, `CLI01–10`, `T01–11`) | Consolidated v0.4 VartaQL, formal grammar, shared IR, contracts, guarded mutations, SQL S2 closure & ISO:2023 baseline matrix (`VF-029`), unified `vartadb` CLI (`VF-028`), permanent `varf` harness & evidence integrity (`VF-030..032`) | P3 programmable objects, PG wire, distributed consensus, full SQL:2023 Core claims |
| `P3A/B/C` Enterprise Expansion | Programmable objects (`EP01–06`), trusted controls (`TD01–07`), temporal/branches (`M14`), serializability (`M15`), consensus/sharding (`M16`), PG wire & SQLC08–10 (`M17`), `T13` | Unverified multi-region guarantees; full PL/SQL compatibility |
| `P3-FMC` Financial Qualification | `FMC01–10`; monetary correctness, `2/2/1` Raft HA, cross-shard 2PC, cyber vault, 72h synthetic bench, staged pilot | Production/BI claims prior to all 10 gates & institutional approval |
| `P4A/B` Intelligent & Unified Platform | `VartaSim`, `VartaAgent`, explainability, advisor, graph/vector, HTAP, WASM sandbox, geo/time-series, federation, edge sync | Universal consistency/latency promises |
| `P5` Research Track | Optional promotion of self-healing, privacy budgets, disaggregated storage (`RD01–05`) | Unvalidated production commitments |

**Cross-Cutting VARF Rule (`T00–T13`):** Validation is permanent from P0 through P5. Routine smoke/regression checks (`T01`/`T02`) run on every commit/PR, not only at `T11`. `T11` supplies consolidated evidence for `S12` and `VQL15` without creating a competing approval authority.

---

## 3. Architecture & Separate Test Control Plane

```mermaid
flowchart TD
    A["Embedded API / Server TLS API / Unified CLI (vartadb)"] --> B["Session, Auth, RBAC & Quotas"]
    B --> C["VartaQL v0.4 / 0.2-legacy Parser"]
    B --> S["SQL:2023 Scoped Parser"]
    C --> U["Shared Typed IR & Semantic Binder (varta-ir)"]
    S --> U
    U --> D["Cost/Rule Planner & Executor (varta-query)"]
    D --> E["Transaction Manager / MVCC (varta-txn)"]
    E --> F["Storage Abstraction (varta-storage)"]
    F --> G["Memory Engine"]
    F --> H["Durable Disk / Hybrid: WAL, VDBS v2 Segments & HybridBlockCache"]
    E --> I["Indexes / Versioned Catalog (varta-catalog)"]
    H --> J["Checkpoint / PITR / Recovery"]

    subgraph VARF["Separate VARF Test Control Plane (Non-Production)"]
        V1["varf Runner (isolated temp dirs, seed, budgets)"] --> V2["Adapters: Embedded / HTTP / CLI / SDK"]
        V1 --> V3["Oracles: Golden VartaQL, Pinned PG Reference, Txn/Crash Journal"]
        V1 --> V4["Immutable Evidence Aggregator + SHA-256 Manifest"]
    end
```

### Engineering Principles (Preserved)
- `#![forbid(unsafe_code)]` across all first-party crates; pinned Rust toolchain (`1.100.1`).
- Tokio async network/session layer; CPU/fsync work offloaded to bounded blocking workers; never block reactor threads or hold `std::sync::Mutex` across `.await`.
- Bounded request sizes, queues, memory, and streaming; cooperative cancellation before irrevocable commit.
- Portable OS filesystem abstractions; one process owns a durable data directory via exclusive lock.
- Separate test-control plane (`varf`) never runs inside production query execution; production builds never expose test-only failpoints or destructive paths.
- Acyclic crate DAG (`varta-types` → storage/catalog/security/txn/vql/sql/ir/query → `varta-core` → `varta-protocol`/`varta-server`/`varta-client`/`varta-cli`).

---

## 4. Data Model & Catalog (Preserved + v0.4 Clarifications)

- Hierarchy: `engine → databases (GAP-09) → collections/tables → records`.
- P1/P2 typed values: `Null`, `Bool`, `Int(i64)`, `Float(f64, finite)`, `String(UTF-8)`, `Bytes` (explicit `hex:`/`base64:` prefix), `Decimal` (38-digit max, P2 feature-gated, checked arithmetic & `HalfEven`/`HalfUp`/`Floor`), `Date` & `Timestamp` (UTC µs, P2 feature-gated), `Array`, `Object`.
- Exact mathematical ordering between `i64` and finite `f64` (`LS05`, no lossy `as f64` cast); `-0.0 == 0.0`.
- `Missing` ≠ `Null`: `Optional<T>` permits absence (`Missing`), `Nullable<T>` permits `Null`; strict nested-path schema validation via `FieldDef.nested_fields`.
- Immutable unique `_id` (max `256` bytes agreed limit, UTF-8 byte order tie-break); secondary indexes preserve snapshot visibility and error parity.

---

## 5. Transaction Requirements (Preserved)

- P1/P2 provides ACID **Snapshot Isolation** (not Serializable until `M15`); write-skew across disjoint keys is documented and possible until `M15`.
- First-committer-wins write-write conflict detection returns retryable `CONFLICT`.
- Durable commit protocol: `validate → assign monotonic commit_seq → append WAL frame → fsync → publish atomically → acknowledge` (with `GroupCommitter` preserving per-writer fsync acknowledgment).
- Read-only transactions do not append WAL. `AfterWalWriteBeforeSync` / uncertain sync transitions to `write_disabled` and returns `UNKNOWN_COMMIT`, reconciled via durable `request_id` idempotency lookup (`/v1/idempotency/{request_id}`).

---

## 6. Storage Modes, Durability & Recovery (Preserved)

| Profile | Semantics | Scope |
|---|---|---|
| Memory | In-memory MVCC; non-durable across restart | P1 |
| Disk | WAL + checkpoints + `VDBS` v2 encrypted segments; synchronous commit | P1/P2 |
| Hybrid | Durable disk authority + bounded `HybridBlockCache`; eviction never loses acked commits | P2 |

All 9 Disk format and recovery invariants from PRD V5 §6 (versioned manifest, exclusive lock, length/checksum/AEAD checks, trailing torn-frame rules, atomic checkpoint rotation, local FS assumptions, consistent backup/PITR to isolated target, config identity check) remain unchanged in force.

---

## 7. VartaQL — Native Query Language (Preserved + v0.4)

Canonical v0.4 pipeline stages: `.where(...)`, `.join(..., as <alias>, on = ..., type = "inner"|"left")`, `.group(...)`, `.aggregate(...)`, `.select(...)`, `.sort(...)`, `.take(...)`, `.union(...)`, plus `.get($id)`, `.insert(...)`, `.update(...)`, `.delete()`, `.ensure(...)`, and `transaction:` blocks. Normalized by [VartaQL_Language_Specification_v0.4.md](../spec/vartaql-v0.4/VartaQL_Language_Specification_v0.4.md) and [ADR-0013](../adr/0013-vartaql-v0.4-ls01-ls18-resolutions.md).

---

## 7A. SQL Compatibility, ISO/IEC 9075:2023 Alignment (`SQLC01–10`) & Unified Architecture

### Product Policy & Standards Distinction
- VartaQL remains the default native language; SQL is a mandatory peer interface lowering into **one shared typed `varta-ir`** (`SemanticMode::Sql` vs `SemanticMode::VartaQl`). Neither language is ever translated into source strings of the other.
- **Three Distinct Compatibility Axes (Never Conflated):**
  1. **ISO/IEC 9075:2023 Conformance** (Parts 1, 2, 11): Evaluated strictly against verified standard Feature IDs in [VartaDB_SQL2023_Feature_Matrix.md](VartaDB_SQL2023_Feature_Matrix.md). Zero full Core conformance claims until every mandatory Core feature passes `VF-029` against authorized normative clauses.
  2. **PostgreSQL Dialect & Wire Protocol (`M17`, P3+):** Separate from ISO Core conformance; PG wire protocol begins in P3 (`M17`).
  3. **Guarded Mutation & Policy Preservation:** Server-enforced guarded mutations, `affected-row` caps, and protected-collection policies are never bypassed for SQL compliance; any resulting restriction against an ISO feature is explicitly documented as `NONCONFORMING_BY_POLICY` rather than weakening security.

### SQL Release Matrix (Preserved + `SQLC` Alignment)

| Level | Release | Supported Scope |
|---|---|---|
| `S0` | `P0` | IR contract, SQL fixtures, parser ADR |
| `S1` | `P1` | `SELECT`, `WHERE`, `ORDER BY`, `LIMIT`, `INSERT`, `UPDATE`, `DELETE`, restricted `CREATE/DROP TABLE/INDEX`, `BEGIN/COMMIT/ROLLBACK`, `$1` params |
| `S2` | `P2 / P2.6` | `INNER`/`LEFT JOIN`, `GROUP BY`, `HAVING`, aggregates, scalar/IN/EXISTS subqueries, nonrecursive `WITH` CTEs, typed `CHECK`/`UNIQUE`/`FK` constraints, `DECIMAL`/`DATE`/`TIMESTAMP`, `INFORMATION_SCHEMA` & `SQLSTATE` mapping (`SQLC01–07`) |
| `S3` | `P3` | Window functions (`EP02`), remaining ISO Core mandatory features (`SQLC08–10`), PostgreSQL wire protocol (`M17`), tested driver/ORM/BI profiles (`VF-031`) |
| `S4` | `P4+` | Selected SQL/JSON, SQL/PGQ, and dialect migration extensions |

### `SQLC01–10` Workstream (Integrated into P2.6 & P3)

| ID | Phase / Gate | Scope & Deliverable |
|---|---|---|
| `SQLC01–02` | `P2.6` (`VQL01–03`) | Inventory exact ISO/IEC 9075:2023 Parts 1, 2, 11 Feature IDs & corrigenda (mark `UNRESOLVED_NORMATIVE_ACCESS` where official ISO text is absent); define explicit SQL dialect/version negotiation |
| `SQLC03` | `P2.6` (`VQL04–05`) | Standard types/expressions, `NULL` vs `Missing` mapping, collation rules, explicit casts, exact numeric/decimal precision/scale/overflow, temporal semantics |
| `SQLC04` | `P2.6` (`VQL07–08`) | Close remaining S2 obligations: `HAVING`, nonrecursive `WITH` CTEs, subqueries, `DISTINCT`, set ops (`UNION`/`INTERSECT`/`EXCEPT`), typed constraints, `DECIMAL`/`TIMESTAMP` SQL literals |
| `SQLC05` | `P2.6` (`VQL08/13`) | Read-only RBAC-filtered `INFORMATION_SCHEMA` views, deterministic `SQLSTATE` mapping alongside `ErrorCode`, and `/v1/capabilities` SQL feature flags |
| `SQLC06–07` | `P2.6` (`VQL14/15`) | `VF-029` ISO SQL conformance runner (SQLLogicTest / pinned PG reference oracle with declared semantic diffs) + scoped conformance report (no full Core claim) |
| `SQLC08–10` | `P3+` (Gated) | Remaining mandatory ISO Core features (`SQLC08`), selected SQL/JSON & SQL/PGQ profiles (`SQLC09`), and driver/ORM/BI interoperability (`SQLC10`, `M17`, `VF-031`) |

Dual-language acceptance criteria **`SQL-01` through `SQL-07`** from PRD V5 §7A remain in full force.

---

## 7B. Phase 2.6 — VartaQL Language Stabilization (Mandatory Pre-P3 Gate)

All 18 mandatory design resolutions **`LS01–LS18`**, execution milestones **`VQL01–VQL15`**, preserved legacy tests **`L01–L24`** (including `L11`, `L12`, `L14`, `L15`, `L20a–d`, `L21`, `L22`, `L23`), and new conformance cases **`VL26-001..030`** from PRD V5 §7B remain unchanged in authority and scope.

---

## 8. Interfaces, Deployment & Unified CLI (`CLI01–10`)

### Embedded Rust & `/v1` Network APIs (Preserved)
- Embedded `Engine` / `Session` / `SessionTransaction` (`varta-core`).
- Network `/v1` TLS 1.3 HTTP JSON (`varta-server`, `varta-protocol`, `varta-client`) with `language_version` negotiation (`0.4`, `0.2-legacy`, `S1/S2`), `/v1/capabilities`, `/v1/databases`, `/v1/contracts`, `/v1/mutations/*`, `/v1/cdc`, `/v1/admin/*`, and all 24 `LS17` `ErrorCode`s.

### Unified `vartadb` CLI Program (`CLI01–10` under `VQL13` / `VQL14`)
Detailed in [VartaDB_CLI_Technical_Specification.md](VartaDB_CLI_Technical_Specification.md):
- **`CLI01–02`:** Single `vartadb` binary (`init`, `serve`, `query`, `shell`, `format`, `admin`, `backup`, `restore`, `inspect`) with explicit `--language vartaql|sql` (default `vartaql`), `--language-version`, interactive parser-completeness REPL, and safe language switching on the same authenticated session/transaction (zero implicit commit or language auto-detection).
- **`CLI03–04`:** Version-aware syntax highlighting, offline/online `format` canonicalization & safe migration diagnostics, and authorized metadata-driven navigation/completion (`\databases`, `\tables`, `\describe`, `\indexes`, `\features`).
- **`CLI05–06`:** Scoped connection profiles (with `X-Varta-Database`), opt-in history with secret redaction, deterministic `table` / `json` / `csv` outputs with explicit encoding, bounded streaming, and strict `stdout` (data) vs `stderr` (diagnostics) separation in machine mode.
- **`CLI07–08`:** Client/server timing (`\timing`), supported `EXPLAIN` (`EXPLAIN ANALYZE` only if safely implemented), capability introspection, fail-fast file scripting (one complete statement per request, explicit txn failure behavior, no stacked SQL bypass), cancellation, and deterministic exit codes (`0..7`).
- **`CLI09–10`:** Secure credential input (prompt/stdin/protected file/`VARTA_PASSWORD_FD`; never CLI argv or history), TLS 1.3 defaults, RBAC & guarded-mutation parity, PTY/noninteractive tests, and Linux/macOS/Windows portability (`VF-028`).
- **Meta-Command Grammar:** Backslash commands (`\help`, `\language`, `\version`, `\databases`, `\use`, `\tables`, `\describe`, `\indexes`, `\timing`, `\format`, `\features`, `\quit`) defined independently of VartaQL/SQL grammar (supporting transitional `.` aliases during deprecation).

---

## 9. Security Requirements (`SEC-01` .. `SEC-12` — Preserved)

All 12 mandatory security requirements (`SEC-01` TLS 1.3, `SEC-02` Argon2id/no defaults, `SEC-03` deny-by-default RBAC, `SEC-04` token revocation/redaction, `SEC-05` AEAD encryption at rest, `SEC-06` protected keys, `SEC-07` pre-exec & commit auth/fuzzing, `SEC-08` quotas/timeouts, `SEC-09` chained audit log, `SEC-10` supply chain/SBOM, `SEC-11` safe paths/ACLs, `SEC-12` authorized encrypted backup/restore) remain mandatory without relaxation.

---

## 10, 10A & 10B. Differentiators, Enterprise Roadmap & Financial Mission-Critical (`FMC01–10`)

All capabilities and dependency rules from PRD V5 Sections 10, 10A (`EP01–06`, `TD01–07`, `AI01–05`, `UP01–04`, `RD01–05`), and 10B (`FMC01–10`, `2/2/1` shared-nothing Raft, `3/5` majority, `5k` sustained / `15k` peak / `30k` stress PoC budgets, `p99 <= 20ms`, zero BI-FAST certification claim) are preserved verbatim in scope and gating.

### 10C. EP03 — VartaScript Language, Compiler & Bounded Runtime (`VS01–VS20`, Proposed)

> **Status:** `PROPOSED` (`PLAN_AND_DRAFT` on `p3/ep03-vartascript-spec`, [ADR-0022](../adr/0022-ep03-vartascript-compiler-and-runtime.md)). No production VartaScript compiler, runtime, or DDL deployment is authorized prior to explicit owner architecture approval and antecedent milestone gates.

1. **Product Vision & Architecture Invariant:** VartaScript (`.vts`, language ID `vartascript` `1.0`) is a statically typed, Python-inspired procedural database language compiled in safe Rust (`#![forbid(unsafe_code)]`) to a verified typed Procedural IR (PIR) and executed by a bounded, fuel- and deadline-metered interpreter. It is **not** a CPython runtime, Python package ecosystem, or Oracle PL/SQL clone. Every `sql.*` and `vartaql.*` data access lowers through the existing `varta-sql`/`varta-vql` frontends and shared `varta-ir` semantic binder into the single `varta-query`/`varta-txn`/`varta-security` engine—never a second query evaluator or storage bypass.
2. **Subordinate Requirements (`VS01–VS20`):**
   - **Language & Type System (`VS01–VS06`):** Four-space indentation, ASCII identifiers, strict `Bool`, checked `Int` (`i64`), exact base-10 `Decimal` (reconciled with `varta-types::Decimal`, max 38 digits, explicit `decimal.from_int` and `decimal.divide` with explicit rounding, no implicit `Float` coercion), `Text`, `Bytes`, `Date`, `Timestamp`, `List[T]`, `Option[T]` (explicit `core.require`/`core.or_else`; SQL `NULL` -> `None`, VartaQL `Missing` rejected unless normalized), nominal `record`, `Unit`, `Error`, explicit `limit` on `while`, bounded `range`, and non-recursive call DAG.
   - **Query Bridge, Transactions & Errors (`VS07–VS10`):** Static query templates only (`sql.query[T]`, `sql.exec`, `vartaql.query[T]`, `vartaql.exec`) with token-aware parameter binding (translating `:name` template bindings to `varta-ir`/`varta-sql` `$1..$n` positional or named parameters without string interpolation); effect lattice `PURE < READ < WRITE`; caller transaction/tenant/branch inheritance (no nested `COMMIT`/`ROLLBACK`); `TD02` `VartaRules` + `M15` SSI + `FK`/`CHECK`/`UNIQUE` commit-time enforcement; `UserError` catchable only in `PURE` routines; all engine/resource/security/transaction errors noncatchable and rollback-forcing.
   - **Security, Durability, Budgets & Qualification (`VS11–VS20`):** Security-invoker-only execution (`SEC-03`/`SEC-04` RBAC, tenant isolation, field masking without hidden-data oracle); default compile/runtime caps (`256 KiB` source, `50k` AST nodes, `128` parse depth, `32` call depth, `10k` loop/list bound, `1M` fuel, `16 MiB` live VM values, `1k` rows / `4 MiB` result bytes, `100` query calls, `5s` deadline); `ADR-0016` audit & `ADR-0017` committed-only CDC; deterministic replay without re-executing procedural side effects; and `62` `VST-*` conformance test groups mapped into `VARF` (`VF-001–032`).
3. **Staged Delivery & Cross-Milestone Boundaries (`EP03-A..E`, `EP04–EP06`, `TD02–03`, Ecosystem):**
   - **`EP03-A`..`EP03-E`:** Staged vertical slices (`EP03-A` ADR/grammar/lexer/parser -> `EP03-B` type/effect/PIR/pure VM -> `EP03-C` read-only SQL/VartaQL bridge -> `EP03-D` write procedures + SSI/rules/durability -> `EP03-E` full VARF/soak/ecosystem qualification).
   - **`EP06` (`VS-DEPLOY`):** Persistent module catalog objects, `CREATE/ALTER/DROP/CALL` lifecycle, `EXECUTE` grants, dependency invalidation, and checkpoint/backup format migration belong to `EP06` and require separate authorization before production persistent module exposure.
   - **`EP04` (`VS-TRIGGER`) & `EP05` (`VS-ASYNC`):** Synchronous `BEFORE`/`AFTER` row triggers (`EP04`) and durable `AFTER COMMIT` transactional outbox/scheduler (`EP05`) remain separately gated milestones; neither is authorized in `EP03`.
   - **`TD02` & `TD03`:** `TD02` (`VartaRules`, `OWNER_APPROVED` at `40bcb8e`) governs all `VS-DB` write procedures at commit; `TD03` (`VartaUndo`, currently in local qualification on `p3/td03-vartaundo`) remains gated on `TD03` acceptance (`VST-X10` cannot pass until `TD03` is accepted).
   - **`VartaDB-Connector` & `VartaDB-Studio`:** Protocol/SDK/Studio capability negotiation, syntax lint, and diagnostics are opt-in and gated behind `EP03-E`/`EP06` approval without breaking existing SQL/VartaQL clients.
   - **Proposed PRD V7 `VartaCache` / `VartaRESP` Forward-Compatibility Boundary (`NOT AUTHORIZED`):** Any future `PRD V7` `VartaCache` / `VartaRESP` (RESP3 in-memory cache/protocol) roadmap remains **strictly `PROPOSED` and `NOT AUTHORIZED`** in `EP03`. VartaScript (`varta-script`) preserves forward compatibility by keeping its compiler/AST/PIR decoupled from transport protocols and cache engines (relying solely on `varta-types` and narrow `ScriptHost` traits in later slices), and no `VartaCache` or `VartaRESP` code, protocol handler, or capability flag is authorized or implemented in `EP03-A`.

---

## 11 & 12. Performance, Portability, Observability & Operations (Preserved)

All P1/P2 provisional engineering budgets (`>= 50k ops/s` memory PK read, `>= 20k ops/s` disk warm PK read, `>= 500 ops/s` & `p99 <= 50ms` durable sync write, `>10%` repeatable regression alarm), portability matrix (Linux `x86_64`/`aarch64`, macOS `aarch64`, Windows `x86_64`), and observability/runbook requirements remain unchanged.

---

## 13. Acceptance Tests, Milestones (`M0–M21`) & Permanent VARF Framework (`T00–13`, `VF-001–032`)

### Preserved Milestones & VARF Work Packages
- Preserved: `M0–M7`, `M8–M13`, `S01–S12`, `VQL01–VQL15`, `M14–M21`, `EP/TD/AI/UP/RD`, `FMC01–10`.
- Integrated VARF Work Packages **`T00–T13`** (per [VartaDB_Testing_Implementation_Plan_V2.md](VartaDB_Testing_Implementation_Plan_V2.md)): `T00` Discovery, `T01` Isolated Reproducible Harness (`varf`), `T02` CI/Build, `T03` Core Correctness, `T04` Language Parity/Conformance, `T05` Concurrency, `T06` Crash/Storage/Backup/Upgrade, `T07` Security/Governance, `T08` Controlled Performance/Soak, `T09` Fuzz/Mutation, `T10` Real Integration, `T11` Qualification Evidence, `T12` Continuous Handover, `T13` Approved P3+ Profiles.
- Integrated Domains **`VF-001–027`** (preserved) + Ratified **`VF-028`** (Unified CLI), **`VF-029`** (ISO/IEC 9075:2023 SQL Conformance), **`VF-030`** (Evidence Integrity), **`VF-031`** (Protocol/Driver/BI Interoperability), and **`VF-032`** (VARF Harness Self-Validation / Canaries).

### Evidence Integrity, Defect Severity & Gate Policy
- **Statuses:** `PASS`, `FAIL`, `BLOCKED`, `NOT RUN`, `NOT APPLICABLE` (with explicit approved reason). Skipped tests and null-placeholder artifacts never count as `PASS`.
- **Mandatory Execution Record Fields:** `schema_version`, `requirements`, `test_id`/`case_id`, `git_commit`/tree state, `tool_versions`, `os`/`hardware`, `profile`, `feature_flags`, `seed`, `fixture_sha256`, `command`, `started_utc`/`duration_ms`, `exit_code`, `expected`/`actual`, `status`, `metrics`, `artifact_paths` + SHA-256, `limitations`, `reviewer_identity`/`status`.
- **Severity (`P0–P3`) & Stop-Release Rule:** Any `P0` (data loss, corruption, auth bypass) or `P1` (critical/high security/correctness/durability defect), flaky mandatory case, or mandatory `NOT RUN`/`BLOCKED` gate halts qualification. No correctness/security/durability waivers.
- **Phase 3 Entry Gate:** `S01–S12` `PASS` + `VQL01–VQL15` `PASS` + mandatory applicable `VARF` (`VF-001–030, VF-032`) `PASS` + independent review + explicit owner `GO`.

---

## 14 & 15. Agent Governance & Open Owner Decisions

All coding agent rules in `AGENTS.md` and PRD V5 §14 remain mandatory. Open owner decisions for PRD V6 ratification are consolidated in [VartaDB_V6_Change_Log_and_Approval.md](VartaDB_V6_Change_Log_and_Approval.md).

---

## Appendix A: V5-to-V6 Crosswalk Summary

| V5 Section / IDs | V6 Location | Disposition |
|---|---|---|
| §0 Baseline | §0 | Updated with `511edc75` + `VQL01–VQL15` local status (`SQLC`/`CLI`/`VARF` marked `PLANNED`) |
| §1–§6 Mission, Release, Arch, Model, Txn, Storage | §1–§6 | Preserved; §2 adds `P2.6` SQLC/CLI/VARF scope; §3 adds separate `VARF` control-plane diagram |
| §7, §7A, §7B (`L01–24`, `LS01–18`, `VQL01–15`, `SQL-01–07`) | §7, §7A, §7B | Preserved 100%; §7A adds `SQLC01–10` ISO:2023 alignment & `VF-029` |
| §10A `EP03` (VartaScript) | §10C (`VS01–VS20`, `EP03-A..E`) | Extended in Rev 1.8-draft with `VS01–VS20`, `EP04`/`EP05`/`EP06` boundaries, `ADR-0022`, `62` `VST-*` groups |
| §8 Interfaces & CLI | §8 | Preserved `/v1` & embedded APIs; integrates `CLI01–10` & `VF-028` |
| §9, §10, §10A, §10B, §11, §12 | §9–§12 | Preserved 100% (`SEC-01..12`, `EP/TD/AI/UP/RD`, `FMC01–10`, PRD budgets) |
| §13–§15 Milestones, Agents, Decisions | §13–§15 | Preserved `M0–M21`; integrates `T00–13` & `VF-001–032` evidence contract |
