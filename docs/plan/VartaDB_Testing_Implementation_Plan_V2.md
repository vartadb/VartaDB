# VartaDB Testing Implementation Plan (VARF v2.0)

**Version:** 2.0 (PRD V6 Companion; preserves `T00–13` & integrates `VF-001–032`) | **Date:** 2026-12-13 | **Status:** `DRAFT FOR OWNER REVIEW`  
**Governing Authority:** [VartaDB_PRD_V6.md §13](VartaDB_PRD_V6.md) & [VartaDB_Testing_Knowledge_Base_V2.md](VartaDB_Testing_Knowledge_Base_V2.md)

---

## 1. Scope & Crosswalk to Existing Gates

VARF `v2.0` implements the permanent test-control plane (`tools/varf/` or dedicated workspace test-runner crate, separate from production runtime) without duplicating authoritative tests or bypassing `S01–S12` and `VQL01–VQL15`. `T11` supplies consolidated machine-readable evidence to `S12` and `VQL15`.

| VARF Work Package | Depends On | Linked PRD V6 / VQL / SQLC / CLI Scope | Mapped `VF` Domains | Indicative Effort |
|---|---|---|---|---|
| `T00` Discovery & Baseline | None | `S02`, `VQL01`, `SQLC01`, fresh `HEAD` inventory & pre-change perf baseline | `VF-001` | 1–2 days |
| `T01` Reproducible Harness (`varf`) | `T00` | Isolated temp dirs, seed replay, evidence JSON schema, `VF-030` & `VF-032` canaries | `VF-030`, `VF-032` | 2–4 days |
| `T02` Build & Multi-OS CI | `T00`, `T01` | `S01`, `fmt`/`clippy`/feature matrix, Linux/macOS/Windows CI, `cargo-deny`/`audit` | `VF-001`, `VF-021` | 2–4 days |
| `T03` Core Correctness | `T01` | `VQL04`, `SQLC03`, values, catalog, SI MVCC, reference model | `VF-002`, `VF-003`, `VF-007`, `VF-009` | 4–7 days |
| `T04` Language Conformance | `T01` + `VQL`/`SQLC` | `VQL02–08`, `SQLC01–06`, `L01–24`, `SQL-01–07`, `VL26-001..020`, `VF-029` | `VF-004`, `VF-005`, `VF-006`, `VF-007`, `VF-008`, `VF-029` | 5–10 days |
| `T05` Concurrency | `T03` | `VQL10`, `VQL14`, multi-writer SI, `GroupCommitter`, Loom/Shuttle where feasible | `VF-009`, `VF-010`, `VF-018` | 4–7 days |
| `T06` Durable Storage & Recovery | `T03` | `S09`, `VQL14`, WAL/sync/checkpoint failpoints, backup/PITR, upgrade/migration | `VF-011`, `VF-012`, `VF-013`, `VF-024` | 5–10 days |
| `T07` Security & Governance | `T01` + features | `S05–S07`, `VQL09–11`, `CLI09`, RBAC/tenant/hidden fields, guarded mutations, audit | `VF-014`, `VF-015`, `VF-016`, `VF-017`, `VF-018` | 5–10 days |
| `T08` Controlled Performance & Soak | `T01`, `T03` | `S08`, `VQL12`, YCSB A–F, `p2_scale_bench`, `>10%` regression gate | `VF-022`, `VF-023` | 4–7 days |
| `T09` Fuzz & Mutation | `T01`, `T03` | `VQL03`, `VQL14`, parser/protocol/storage `proptest` & `cargo-fuzz`, `cargo-mutants` | `VF-004`, `VF-005`, `VF-012` | 3–7 days |
| `T10` Real Integration, CLI & SDK | `T02` + `VQL13`/`CLI` | `S10`, `VQL13`, `CLI01–10`, `SQLC05`, `VartaClient`, `VartaDB-Connector`, CDC | `VF-019`, `VF-020`, `VF-021`, `VF-028`, `VF-031` | 3–7 days |
| `T11` Qualification Evidence | `T02–T10` | `S12`, `VQL15`, `SQLC07`, consolidated immutable manifest & independent review | `VF-030`, all applicable `VF` | 3–5 days |
| `T12` Continuous Operation | `T11` | Ongoing commit/PR/nightly/weekly CI & regression dashboard handover | All | Ongoing |
| `T13` Approved P3+ Profiles | Owner P3 `GO` | `M14–21`, `EP01–06`, `TD01–07`, `AI01–05`, `UP01–04`, `FMC01–10`, `SQLC08–10` | `VF-025`, `VF-026`, `VF-027`, `VF-031` | Separate estimate |

---

## 2. `varf` Runner Acceptance Contract & Safety Controls (`T01`, `VF-030`, `VF-032`)

- **Proposed CLI:** `varf run --suite smoke|correctness|sql-conformance|cli|security|recovery|performance|full --profile memory|disk|hybrid --seed <N> --out <DIR>` plus `list`, `--dry-run`, `--case <ID>`, `--timeout-secs <N>`, and `varf verify-manifest <DIR>`.
- **Isolation & Safety Guardrails:**
  - Rejects production connection strings, non-temp/non-allowlisted target directories, and unauthorized external network targets.
  - Uses synthetic data only, bounded process/CPU/RAM/disk/time caps, and test-only fault points compiled strictly under test/harness features (unreachable in production `vartadb` builds).
  - Fails closed (`exit != 0`) on any mandatory `FAIL`, `BLOCKED`, `NOT RUN`, canary failure (`VF-032`), or missing/tampered execution metadata (`VF-030`).

---

## 3. CI Cadence & Branch Protection Governance

- **Commit Smoke (`T01/T02`):** `cargo fmt --check`, `clippy -D warnings`, `validate_governance.py --ci`, unit/smoke subset (`5–15 min`).
- **Pull Request:** Full workspace `--all-features` & `--no-default-features`, SQL/VartaQL parity, `VF-028` CLI, short fuzz/property (`15–45 min`).
- **Nightly / Weekly / Pre-Release:** Extended fuzz, crash/concurrency matrices (`1–4 h`), controlled YCSB/scale benchmarks (`4–24 h`), and approved release-profile soaks (verify actual GitHub branch protection rules rather than assuming enforcement).
