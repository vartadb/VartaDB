# M16-A Raft-rs Production Consensus Foundation — Final Acceptance Report

- **Gate:** `PHASE_3_M16_A_RAFT_RS_OWNER_ACCEPTANCE_GATE`
- **Overall Gate Recommendation:** **`CONDITIONAL_GO`** for advancing to safety-remediated candidate `p3/m16-a-safety-remediation` (`6756cb36cdc9436bbd81d8d64474d12fba29279d`); **`NO_GO` for final M16-A acceptance on `1242b28`** until `DEF-01..05`, `cargo-deny` `bans`, 900s disrupted soak, and 9-target 900s Linux fuzzing pass on the remediated candidate.
- **Preserved Governance:** `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`.
- **Superseded Backend:** `OpenRaft` (`0.9.26`, `02f487f` / `7723652`) remains `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION` (PR #6 NOT merged).

---

## 1. Frozen Revisions & Provenance

| Artifact / Branch | Exact SHA | Status / Role |
|---|---|---|
| `p3/m16-a-raft-rs-foundation` (PR #7) | `1242b28923bce36b10af8f5ae7015fd82b8a100b` | Frozen M16-A production candidate (soak + PR #7 CI target) |
| `p3/m16-a-evidence-hardening` | `6b7d09e926d28173ee972ddf656aa0a3271a1074` (plus this closure commit) | Tracks B, C, D, H deliverables + final reports |
| `p3/m16-a-safety-remediation` | `6756cb36cdc9436bbd81d8d64474d12fba29279d` | Remediates `DEF-01..05` + `cargo-deny` `bans` (`32/32` PASS) |
| `p3/arch-m16b-enterprise-prep` | `6d3da23b2e115be0c8173341df1c3a15c7095fd5` | Tracks E, F, G (`M16-B`, VartaScript, Enterprise docs-only) |
| `ci/qualify-fuzz-m16a-raftrs` (PR #8 to `main`) | `86256ac` | Track A CI-only `.github/workflows/qualify-fuzz.yml` PR (unmerged) |
| `vartadb/raft-rs` (`varta-b7a2521-security-patch`) | `b0ab5ee60116a8c3ebddf4a484f6316087a17e09` | Minimal 4-line `fxhash -> rustc-hash 1.1.0` security fork |
| Upstream `tikv/raft-rs` | `b7a2521ac2fb5a68fab382eb62145f29ae1f4163` | Audited upstream base (`prost-codec`, zero `protobuf` v2) |
| `Cargo.lock` SHA-256 (`1242b28`) | `10da7993d1baed651d9778bd5262ac52fb3536a0d4034eaa273d6decc49a4993` | Verified locked dependency resolution |

---

## 2. Qualification Evidence Summary

### 2.1 Multi-OS PR #7 (`VartaDB CI` on `1242b28`)
- `VartaDB CI / Test (ubuntu-latest)`: **PASS** (`10m29s`, full workspace `--all-features`, `--no-default-features`, `--release`, `varf smoke` & `correctness`)
- `VartaDB CI / Test (windows-latest)`: **PASS** (`16m57s`)
- `VartaDB CI / Test (macos-latest)`: **CANCELLED** (`15m01s`, hosted runner cancellation; native `aarch64-apple-darwin` workspace tests & release build **PASS**)
- `VartaDB CI / Format, Clippy & Dependency Checks`: **FAILED** (`2m46s`) — `cargo-deny` `advisories: ok`, `licenses: ok`, `sources: ok`, **`bans: FAILED`** (`varta-consensus` missing `publish = false` / `raft` missing `version = "0.7.0"`). Fixed on `p3/m16-a-safety-remediation` (`6756cb3`).

### 2.2 Encrypted Soaks on `1242b28` (`scripts/run_m16a_qual.sh soak`)
- **3,600-second Stable Soak:** **PASS** — `elapsed_s=3601.06`, `committed=9,376`, `retries=11`, `failovers=0`, `total_balance=1,000,000.00` (exact), `audit_count=9,387`, `cdc_count=9,387`, `rss_kib=273,120`.
- **900-second Disrupted Soak:** **FAIL** — exited `101` at startup (`leader election timed out` at `m16a_bench_soak.rs:110` during 10s initial election window). Historical 15s disrupted smoke (`a263ba6`) passed (`199` committed, `1` failover).

### 2.3 Scenario Coverage, Safety Audit, Performance & Fuzzing
- **Scenario Manifest (`368` IDs):** [M16_RAFT_RS_PER_SCENARIO_MANIFEST.json](M16_RAFT_RS_PER_SCENARIO_MANIFEST.json) & [M16_RAFT_RS_TEST_EXECUTION_MATRIX.md](M16_RAFT_RS_TEST_EXECUTION_MATRIX.md) (`PASS_EXECUTED: 98`, `PARTIAL_COVERAGE: 212`, `DEFERRED_BY_APPROVED_SCOPE: 47`, `NOT_RUN: 11`, `REGISTRY_ONLY: 2`).
- **Mutation Testing (`MUT-01..08`):** **8/8 KILLED (PASS)** via runtime behavioral assertions.
- **Safety Audit (`DEF-01..05`):** [M16_RAFT_RS_SAFETY_AUDIT.md](M16_RAFT_RS_SAFETY_AUDIT.md) identified 5 defects on `1242b28`; all 5 remediated & verified (`32/32` tests PASS) on `p3/m16-a-safety-remediation` (`6756cb3`).
- **Performance Diagnostics:** [M16_RAFT_RS_PERFORMANCE_DIAGNOSTICS.md](M16_RAFT_RS_PERFORMANCE_DIAGNOSTICS.md) & [M16_RAFT_RS_GROUP_COMMIT_DESIGN.md](M16_RAFT_RS_GROUP_COMMIT_DESIGN.md) (`17.30` TPS 1-client -> `802.40` mean TPS 128-client, `1,171.68` TPS `ReadIndex`).
- **Runtime Fuzzing (9 `raft_*.rs` targets x 900s Linux ASan/UBSan):** **`NOT_RUN`** (compiled cleanly locally; awaiting Owner authorization to merge CI-only PR #8 to `main`).
- **Residual Risks:** [M16_RAFT_RS_RESIDUAL_RISK_REGISTER.md](M16_RAFT_RS_RESIDUAL_RISK_REGISTER.md).

---

## 3. Explicit Owner Decisions Required

1. **Authorize merging CI-only PR #8** (`ci/qualify-fuzz-m16a-raftrs` -> `main`) to enable 900s Linux ASan/UBSan runtime fuzzing of the 9 `raft_*.rs` targets.
2. **Accept `p3/m16-a-safety-remediation` (`6756cb3`) as the updated M16-A candidate** (fixing `DEF-01..05` and `cargo-deny` `bans`) and authorize re-running PR CI, 900s disrupted soak, and 9-target 900s fuzzing against it before `phase-3-dev` integration.
