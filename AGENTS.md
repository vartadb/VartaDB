# AGENTS.md — VartaDB Engineering Governance

This repository implements **VartaDB** (`vartadb`, native query language **VartaQL**, extension `.vql`, plus **SQL S1/S2** compatibility, extension `.sql`) governed by:
- [docs/plan/VartaDB_PRD_V4.md](docs/plan/VartaDB_PRD_V4.md) (**Version 1.5** — canonical product & architecture requirements including Section 10A & Section 10B `FMC01–FMC10`; earlier [docs/plan/VartaDB_PRD_V3.md](docs/plan/VartaDB_PRD_V3.md) v1.4, [docs/plan/VartaDB_PRD.md](docs/plan/VartaDB_PRD.md) v1.3, and root [VartaDB_PRD.md](VartaDB_PRD.md) preserved for history)
- [docs/plan/VartaQL_Language_Specification.md](docs/plan/VartaQL_Language_Specification.md) (**Version 0.2-draft** — normative VartaQL grammar & semantics)
- [docs/plan/VartaDB_Development_Plan.md](docs/plan/VartaDB_Development_Plan.md) (**Version 2.3** — Phase 2.5 stabilization queue `S01–S12` plus reconciled `P3A/P3B/P3C/P3-FMC/P4A/P4B/P5` dependency graph & changelog)
- [VartaDB_Testing_Validation_Protocol.md](VartaDB_Testing_Validation_Protocol.md) (**Mandatory Full-Cycle Testing, Security, Performance & Release Validation Protocol**)

**Every coding agent — including Antigravity, Codex, and all future engineering agents — MUST read and comply with [VartaDB_Testing_Validation_Protocol.md](VartaDB_Testing_Validation_Protocol.md) before modifying code or reporting completion.**

Record architectural changes as ADRs under `docs/adr/` and propose material scope changes to the owner.

## Mandatory Testing & Validation Rules

1. Every implemented feature must include **positive, negative, and regression tests**.
2. Every completed milestone must pass its applicable validation gates (`L1` + `L2` in [VartaDB_Testing_Validation_Protocol.md](VartaDB_Testing_Validation_Protocol.md)).
3. Every completed phase must undergo **full-cycle validation** (`L3`).
4. Every new phase must include **regression testing of all previously implemented phases**.
5. **No agent may declare a milestone or phase complete based solely on code implementation.**
6. **No agent may advance to the next phase without passing all mandatory acceptance gates and receiving project owner approval.**

## Persistent Engineering Rules

1. **Inspect First & Preserve Work:** Never overwrite unrelated user files or delete data. Never publish, push, tag, or release without explicit owner authorization.
2. **Track Progress:** Keep `docs/IMPLEMENTATION_PLAN.md` (task IDs, dependencies, status: `TODO`/`IN_PROGRESS`/`BLOCKED`/`VERIFIED`), `docs/adr/`, `docs/STATUS.md`, `docs/KNOWN_LIMITATIONS.md`, `docs/TEST_MATRIX.md`, and `docs/validation_manifest.json` updated on every iteration. Never erase historical milestone records (`M0–M13`).
3. **Escalation Boundary:** Resolve routine reversible design details independently and document them. Escalate irreversible format/security changes, license changes, and significant scope changes. **Do not start Phase 3 (`P3A`/`P3B`/`P3C`/`P3-FMC`, `M14–M17`, `EP01–EP06`, `TD01–TD07`, `FMC01–FMC10`)** until all mandatory Phase 2.5 (`S01–S12`) acceptance gates pass and the owner approves advancement. PRD v1.4 Section 10A and v1.5 Section 10B do **not** relax any Phase 2.5 gate and never imply financial-grade readiness or Bank Indonesia certification prior to full `FMC01–FMC10` qualification.
4. **Incremental Vertical Slices (Phase 2.5 Queue):** Execute `S01 + S02 → S04 → S03 → S05/S09 → S06 → S07 → S08/S10 → S11 → S12`. Every task must compile and include runnable positive and negative tests. Never replace unfinished functions with misleading success or production `TODO` stubs; return explicit `UnsupportedVersion` / `UNSUPPORTED_FEATURE` errors for unimplemented features.
5. **Security & Durability Invariants:**
   - `#![forbid(unsafe_code)]` is enforced by default across all first-party crates. Exceptions require an ADR, review, and tests.
   - Never block Tokio reactor threads or hold synchronous locks across `.await`.
   - Never log secrets, weaken authentication, disable `fsync`, suppress tests, or invent test/benchmark results.
   - Use isolated temporary directories for all tests.
6. **Acceptance Precedence:** Security & data integrity > correctness of supported semantics > compatibility > performance > feature count.

## Permanent Implementation Rules for Subsequent Approved Milestones (Phase 3+)

1. **One Dependency-Ready Milestone at a Time:** Follow `design/ADR and threat model → tests and feature → full validation → remediation/retest → documentation and evidence → owner phase approval`. Respect dependency order across `P3A`/`P3B`/`P3C`/`P4A`/`P4B` (never let track labels override hard prerequisites such as `M14` before `TD03`/`AI01`/`AI02`, `M15` before cross-record `TD02`, or `TD` + `M18` before autonomous `AI02`).
2. **Single Engine & Shared Policy:** Preserve one Rust engine, one `varta-ir` semantic binder, and shared transaction/authorization pipelines across embedded, server, SQL, VartaQL, future VartaScript, triggers, and branches. Never silently drop unsupported clauses, assume exactly-once external events, or weaken `fsync`/AEAD/auth.
3. **Full Validation & Benchmark Parity:** Every new milestone requires positive/negative tests, cross-language and security checks, bounded queues/workers/resources, cancellation, migration/rollback, crash/recovery, and equivalent-config before/after benchmarks (dataset/seed, hardware/OS, encryption/durability, concurrency, p50/p95/p99, throughput, RSS, CPU, disk, errors, raw logs). Unavailable tools/runners are `NOT RUN` (blocking acceptance when mandatory), never `PASS`.
4. **Release Discipline:** Never market `PLANNED` features as available. Never push, tag, release, or claim production readiness without independent review and explicit owner authorization.

## Standard Verification Commands

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test --workspace --no-default-features
cargo build --workspace --release
python3 scripts/validate_governance.py --ci
```

When available in CI or locally, also run `cargo deny check`, `cargo audit`, and fuzz/property suites. Record unavailable tools as `NOT RUN`, never `PASS`.
