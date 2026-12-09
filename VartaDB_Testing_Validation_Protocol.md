# VartaDB — Full-Cycle Testing & Validation Protocol

**Status:** Canonical Mandatory Engineering Governance  
**Applies to:** All phases (`P0–P4`), all milestones (`M0–M21`, `S01–S12`), all releases, and all engineering agents (Antigravity, Codex, human maintainers)  
**Aligned Specifications:**
- [VartaDB PRD v1.3](docs/plan/VartaDB_PRD.md) (and historical [VartaDB_PRD.md](VartaDB_PRD.md))
- [VartaQL Language Specification v0.2-draft](docs/plan/VartaQL_Language_Specification.md)
- [VartaDB Development Plan v2.1](docs/plan/VartaDB_Development_Plan.md)
- Architecture Decision Records ([docs/adr/](docs/adr/))
- Governance Rules ([AGENTS.md](AGENTS.md))

---

## 1. Purpose & Authority

This protocol is the authoritative testing, security, performance, reliability, compatibility, and release validation specification for VartaDB. No milestone, phase, or release may be declared complete based solely on code implementation or partial local checks.

Where a conflict arises between convenience and correctness/security:
**Security & Data Integrity > Correctness of Supported Semantics > Compatibility > Performance > Feature Count.**

---

## 2. Continuous Validation Levels (`L1–L4`)

### Level 1 (`L1`) — Per Change
Executed before completing any code or configuration edit:
1. Formatting: `cargo fmt --all -- --check`
2. Static analysis & lints: `cargo clippy --workspace --all-targets --all-features -- -D warnings`
3. Targeted unit, negative, security, and regression tests covering the modified crate(s)
4. Governance & invariant check: `python3 scripts/validate_governance.py --ci` (`#![forbid(unsafe_code)]`, acyclic workspace DAG, valid manifest)

### Level 2 (`L2`) — Per Milestone
Executed before marking any milestone (`S01–S12`, `M8–M21`) as `VERIFIED`:
1. Full `L1` suite
2. Full workspace test suites (`--all-features` and `--no-default-features`)
3. Milestone-applicable integration, end-to-end, property-based (`proptest`), fuzzing, crash/failpoint recovery, and security negative tests
4. Milestone-applicable performance regression comparison against the previous verified baseline
5. Updated [docs/STATUS.md](docs/STATUS.md), [docs/IMPLEMENTATION_PLAN.md](docs/IMPLEMENTATION_PLAN.md), [docs/TEST_MATRIX.md](docs/TEST_MATRIX.md), and [docs/validation_manifest.json](docs/validation_manifest.json)

### Level 3 (`L3`) — Per Phase
Executed before recommending phase exit (e.g., Phase 2.5 → Phase 3):
1. Complete `L2` suite across all crates and SDKs
2. Regression suite covering **all** previously implemented phases
3. Cross-language conformance (`L01–L21`, `SQL-01–07`), mixed-language transactions, and security matrix (`SEC-01–12`)
4. Durability & fault-injection suite (WAL sync/truncation, corruption, disk-full, checkpoint replacement, PITR, CDC resume, idempotency)
5. Multi-OS native validation (`ubuntu-latest`, `macos-latest`, `windows-latest`)
6. Performance & bounded-memory validation against PRD targets (including dataset ≥ 4× cache RAM and 60-minute soak where required by the phase gate)

### Level 4 (`L4`) — Per Release
Executed before recommending `GO` for any public alpha, beta, or production release:
1. Complete `L3` validation on the exact release commit
2. Extended soak & stress runs
3. Dependency & vulnerability audit (`cargo deny check`, `cargo audit`)
4. Reproducible release build (`cargo build --workspace --release`), checksums, and SBOM generation
5. Clean-OS installation, upgrade, backup/restore, and migration/rollback verification
6. Independent engineering/security review (agent self-review must be explicitly labeled `SELF-REVIEW`, never independent certification)
7. Explicit owner approval (no external push, tag, or publish without authorization)

---

## 3. Evidence, Classification & Reproducibility

Every validation report (in [docs/STATUS.md](docs/STATUS.md) or `docs/benchmarks/`) must record:
- Git commit hash and branch
- Date and test environment
- Operating system and CPU architecture
- Rust toolchain and testing tool versions
- Hardware configuration (CPU cores, RAM, storage type)
- Exact commands and configuration flags
- Test results and raw logs/artifacts
- Security findings and severity (`CRITICAL`, `HIGH`, `MEDIUM`, `LOW`)
- Benchmark methodology, dataset size, distribution, and seeds
- Comparison against previous verified baselines
- Remediation history and remaining limitations

**Classification Rules:**
Every requirement and gate must be classified strictly as one of:
- `PASS` — Executed on the current uninvalidated commit and observed passing all assertions.
- `FAIL` — Executed and failed; blocks milestone/phase completion.
- `NOT RUN` — Not executed in the environment (e.g., unavailable tool or runner). **Never** report as `PASS`.
- `BLOCKED` — Cannot execute due to an explicit upstream dependency or environment defect.
- `NOT APPLICABLE` — Explicitly excluded by the current phase scope with documented justification.

**Staleness Rule:** A validation report becomes **stale** whenever subsequent source, dependency, or configuration changes invalidate its evidence. Affected checks must be re-run before acceptance.

---

## 4. Performance Regression Protection

1. Store reproducible benchmark runs, commands, hardware metadata, seeds, and raw outputs under `docs/benchmarks/`.
2. Compare against equivalent previous baselines and PRD v1.3 / Plan v2.1 targets:
   - Throughput (`ops/s`)
   - Latency (`p50`, `p95`, `p99`)
   - Memory usage (`RSS` vs configured cache/sort budgets)
   - CPU utilization and Disk I/O (`fsync` count/latency)
   - Recovery time (e.g., 100k post-checkpoint replay)
   - Write and space amplification
3. Use repeated runs (3× trials after warmup for formal phase gates) and investigate regressions > 10% on repeatable runs.
4. **Never** relax durability (`fsync`), weaken AEAD/auth, or silently alter PRD targets to pass a benchmark.

---

## 5. Security & Integrity Gate

Milestone, phase, or release acceptance is **automatically blocked** by any:
- Unresolved `CRITICAL` or `HIGH` security vulnerability
- Known data corruption or silent data loss
- Acknowledged durable transaction loss within the supported crash model
- Authentication, RBAC, or row/field authorization bypass
- Cross-tenant isolation failure

All security/fuzz/fault testing must run against **isolated temporary test environments**.

---

## 6. Automated Phase Acceptance & Release Governance (`GO` / `NO-GO`)

1. [docs/validation_manifest.json](docs/validation_manifest.json) is the machine-readable source of truth mapping requirements, commands, evidence, and gate statuses.
2. [scripts/validate_governance.py](scripts/validate_governance.py) enforces fail-closed checks:
   - `--ci`: Runs on every push/PR in GitHub Actions (`.github/workflows/ci.yml`); verifies governance files, manifest schema, `#![forbid(unsafe_code)]`, and acyclic crate dependencies.
   - `--phase-gate`: Fails non-zero if any mandatory gate in `docs/validation_manifest.json` is `FAIL`, `BLOCKED`, `NOT_RUN`, or stale.
3. **GO Criteria:** Recommend `GO` **only** when all mandatory `L3`/`L4` gates are `PASS`, performance budgets are met, zero unresolved `CRITICAL`/`HIGH` security or integrity defects exist, native OS matrix passes, required independent reviews are complete, documentation matches implementation, and release/migration artifacts are verified.
4. **Owner Authority:** The project owner retains final phase advancement and release approval.
