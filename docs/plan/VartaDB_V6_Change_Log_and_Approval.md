# VartaDB PRD V6 — Change Log, Conflict Resolution & Owner Approval Checklist

**Version:** 1.1 | **Date:** 2026-12-13 | **Mode:** `IMPLEMENT_APPROVED_SCOPE` (**Stage A `T00` & Stage B `T01` ONLY** per `OD-01..OD-05`; `T02+` & Phase 3 remain gated)

---

## 1. V5 (`v1.6`) / VARF / SQL / CLI / Redline Conflict & Gap Table

| Source Conflict / Gap | Resolution in PRD V6 (`v1.7`) |
|---|---|
| **VartaQL `v0.3-draft` & `v0.3_Redline.md` vs PRD §7B (`B1` opaque vs `missing`, `A3` blank-line delimiter)** | Preserved PRD v1.6 §7B (`LS01`, `LS06`) and [ADR-0013](../adr/0013-vartaql-v0.4-ls01-ls18-resolutions.md): no blank-line delimiters (`LS01`), and unauthorized fields fail closed with opaque `FORBIDDEN` before evaluation (`LS06`, never masked into `Missing`). |
| **CLI `.language`/`.format` (`VQL13` & `VartaQL_CLI_Development_Plan.md`) vs PRD V6 `\language`/`\format` backslash meta-commands** | Adopted `\...` backslash meta-commands as canonical in [VartaDB_CLI_Technical_Specification.md](VartaDB_CLI_Technical_Specification.md), keeping `.`-prefixed commands as transitional aliases until owner-approved removal. |
| **ISO/IEC 9075:2023 Parts 1, 2, 11 normative texts absent from repo** | Marked unverified ISO Feature IDs as `UNRESOLVED_NORMATIVE_ACCESS` (`SQLC01`) in [VartaDB_SQL2023_Feature_Matrix.md](VartaDB_SQL2023_Feature_Matrix.md); zero fabricated Core IDs or Core conformance claims. |
| **Guarded mutations / `WHERE`-required DML vs permissive ISO SQL** | Preserved VartaDB security & `max_affected_rows` policies; documented restrictions explicitly as `NONCONFORMING_BY_POLICY` in [VartaDB_SQL2023_Conformance_Specification.md](VartaDB_SQL2023_Conformance_Specification.md). |
| **VARF `T11`/`VF-001..027` external to PRD vs `S12`/`VQL15` gates** | Integrated VARF into PRD V6 §2, §3, §13 as permanent validation framework (`VF-001–032`); `T11` feeds evidence into `S12`/`VQL15` without creating a competing approval gate. |
| **24–72h soak & `>10%` perf thresholds across P1/P2 vs FMC** | Preserved P1/P2 budgets (`S08`, `VQL12`) unchanged; reserved 24–72h soaks for explicitly approved release profiles (`FMC09`, `T08`). |
| **External `VartaDB-Studio` (`NOT VERIFIED` in CI) & legacy `.agg(`** | Kept Studio compatibility explicitly `NOT VERIFIED` in engine CI; documented `.agg(` -> `.aggregate(` action item in Studio repo without modifying external repo or fabricating `PASS`. |

---

## 2. Dependency-Ordered Draft Execution Plan (Post-Approval Only)

| Stage | Work Packages | Phase Boundary | Indicative Effort |
|---|---|---|---|
| **A** | `T00` fresh baseline + freeze owner-approved V6 docs | `P2.6` Prep | 1–2 days |
| **B** | `T01`/`T02` `varf` runner, `VF-030` manifest validator, `VF-032` canaries, CI jobs | `P2.6` Infra | 3–6 days |
| **C** | `SQLC01–04` (S2 closure: `HAVING`, `DISTINCT`, `OFFSET`, CTEs, subqueries, `CHECK`/`FK`), `T03`/`T04` | `P2.6` Core SQL | 6–12 days |
| **D** | `SQLC05` (`INFORMATION_SCHEMA`, `SQLSTATE`) + `CLI01–10` (`\meta`, profiles, table/CSV, `stdout`/`stderr`, PTY `VF-028`) | `P2.6` Tooling | 5–10 days |
| **E** | `T05`–`T09` (concurrency, failpoints, security, controlled YCSB/soak, fuzz/mutation) + `T10` (`VF-031` connectors) | `P2.6` Hardening | 6–12 days |
| **F** | `SQLC06–07` (`VF-029`), `T11` consolidated evidence, independent review & owner `GO` gate | `P2.6` Exit | 3–5 days |
| **G** | `T12` continuous ops; **`P3` (`M14–17`, `EP01–06`, `TD01–07`, `SQLC08–10`, `T13`) ONLY after explicit owner `GO`** | `P3+` Gated | Separate |

---

## 3. Owner Decision Record (`OD-01` .. `OD-05`, Approved `2026-12-13`) & Connector/Studio Inventory

| Decision ID | Scope & Disposition |
|---|---|
| `OD-01` | **APPROVED:** Phase 2.6 targets SQL S2 closure, scoped SQL:2023 baseline, traceable feature matrix, and conformance runner (`VF-029`); full Core remains Phase 3 (`SQLC08`). Absent ISO texts marked `BLOCKED`/`UNVERIFIED`. |
| `OD-02` | **APPROVED WITH DEFINED SCOPE:** Unified CLI (`CLI01–10`, backslash meta-commands canonical, gradual `.`-command deprecation, `VF-028` PTY/noninteractive) mandatory pre-P3; advanced context autocomplete/TUI dashboards staged. |
| `OD-03` | **APPROVED WITH RESOURCE LIMITATIONS:** VARF permanent; use local/CI resources first (no paid cloud without separate approval); 60m soak mandatory for P2.6, 24h for designated enterprise release, 72h for FMC; Owner `Daniel Hendrawan`, Primary Dev `Antigravity`, Secondary AI Review `Codex`, QA `VARF`, Independent Human Reviewer TBD pre-enterprise. |
| `OD-04` | **APPROVED WITH VERSION PINNING:** P2.6 mandatory interop targets: Rust, Python, TS/JS, Go, Java, PHP, `vartadb` CLI, `VartaDB-Studio` (PG wire/JDBC/ODBC/ORMs/BI remain P3+). |
| `OD-05` | **APPROVED FOR STAGE A/B ONLY (`T00` + `T01`):** No production engine/SQL/VartaQL/txn/security rewrites; stop after Stage A/B for owner review before `T02`. |

### Verified Connector & Studio Repository Inventory (`OD-04`, Inspected `2026-12-13`)

| Target | Repository & Branch | Commit SHA | Package / Version | API | Platforms |
|---|---|---|---|---|---|
| **Rust SDK (`varta-client`)** | `vartadb/VartaDB` (`main`) | `511edc7599aa32ece7c9d1182c377b4e8017f697` | `varta-client 0.1.0-dev` | `/v1` | Linux/macOS/Windows |
| **`vartadb` CLI (`varta-cli`)** | `vartadb/VartaDB` (`main`) | `511edc7599aa32ece7c9d1182c377b4e8017f697` | `varta-cli 0.1.0-dev` | `/v1` + embedded | Linux/macOS/Windows |
| **Python SDK** | `vartadb/VartaDB-Connector` (`main`, `/Users/daniel/DEV/VartaDB-Connector/sdks/python`) | `319a271a7b6e230e06ccb10e863cb12772a01c84` | `vartadb 0.2.0` (`Python >=3.10`) | `/v1` | Cross-platform |
| **TypeScript/JS SDK** | `vartadb/VartaDB-Connector` (`main`, `sdks/typescript`) | `319a271a7b6e230e06ccb10e863cb12772a01c84` | `@vartadb/client 0.2.0` | `/v1` | Node/ESM |
| **Go SDK** | `vartadb/VartaDB-Connector` (`main`, `sdks/go`) | `319a271a7b6e230e06ccb10e863cb12772a01c84` | `github.com/vartadb/VartaDB-Connector/sdks/go` (`go 1.22`) | `/v1` | Cross-platform |
| **Java SDK** | `vartadb/VartaDB-Connector` (`main`, `sdks/java`) | `319a271a7b6e230e06ccb10e863cb12772a01c84` | `io.vartadb:vartadb-client 0.1.0-alpha` (`Java 17`) | `/v1` | JVM 17+ |
| **PHP SDK** | `vartadb/VartaDB-Connector` (`main`, `sdks/php`) | `319a271a7b6e230e06ccb10e863cb12772a01c84` | `vartadb/vartadb-php` (`PHP ^8.1`) | `/v1` | Cross-platform |
| **VartaDB Studio** | `vartadb/VartaDB-Studio` (`main`, `/Users/daniel/DEV/VARTADB/studio`) | `cd0f4c2312b59e9de572931d54899c435807a2e9` | `studio-server 0.1.0-dev` / `vartadb-studio-web 0.1.0-dev` | `/v1` | Desktop/Web |

*(Note: `VartaDB-Connector` also contains `dotnet`, `cpp`, `ruby`, `jdbc`, `odbc`, and BI/streaming `airflow`/`flink`/`kafka`/`powerbi`/`tableau`, which remain outside mandatory P2.6 `OD-04` targets unless promoted later.)*
