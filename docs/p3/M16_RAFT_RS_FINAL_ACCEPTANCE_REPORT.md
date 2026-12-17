# M16-A Raft-rs Production Consensus Foundation — Final Acceptance Report

- **Gate:** `PHASE_3_M16_A_RAFT_RS_OWNER_ACCEPTANCE_GATE`
- **Gate Recommendation:** **`CONDITIONAL_GO`** for `M16-A` development acceptance on frozen candidate **`fc91351d3b63a01cf38b137a22d7f0b9f3780354`** (`p3/m16-a-raft-rs-foundation`, PR #7), subject to Owner decision on: (a) bumping `tests/common/mod.rs` `wait_for_leader` from 10s to 30s for parallel Windows NTFS CI (`bnk_007_008_018`), and (b) excluding `CommandOp::Noop` quorum-loss probes from business `audit_count` in `m16a_bench_soak.rs` (disrupted soak ran full 900s with `per_account_oracle_match=true`).
- **Preserved Governance:** `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`.
- **Superseded Backend:** `OpenRaft` (`0.9.26`, `02f487f` / `7723652`) remains `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION` (PR #6 NOT merged).
- **Frozen Historical Evidence:** `1242b28923bce36b10af8f5ae7015fd82b8a100b` and its historical test/soak logs are preserved as superseded evidence.

---

## 1. Frozen Revisions & Provenance

| Artifact / Branch | Exact SHA | Status / Role |
|---|---|---|
| `p3/m16-a-raft-rs-foundation` (PR #7) | `fc91351d3b63a01cf38b137a22d7f0b9f3780354` | **Frozen Final M16-A Production Candidate** |
| `p3/m16-a-evidence-hardening` | `e03daf7` -> closure commit on this branch | Track B–J evidence & 9 closure reports |
| `p3/arch-m16b-enterprise-prep` | `6d3da23b2e115be0c8173341df1c3a15c7095fd5` | Track I (`M16-B`, VartaScript, Enterprise docs-only) |
| `ci/qualify-fuzz-m16a-raftrs` (PR #8 -> `main`) | `86256ac` (merged to `main`) | Registered 9 `raft_*` targets in `qualify-fuzz.yml` |
| `vartadb/raft-rs` (`varta-b7a2521-security-patch`) | `b0ab5ee60116a8c3ebddf4a484f6316087a17e09` | Minimal 4-line `fxhash -> rustc-hash 1.1.0` security fork |
| Upstream `tikv/raft-rs` | `b7a2521ac2fb5a68fab382eb62145f29ae1f4163` | Audited upstream base (`prost-codec`, zero `protobuf` v2) |
| `Cargo.lock` SHA-256 (`fc91351`) | `10da7993d1baed651d9778bd5262ac52fb3536a0d4034eaa273d6decc49a4993` | Verified locked dependency resolution |

---

## 2. Qualification Results on Frozen Candidate `fc91351`

- **Supply Chain & Dependency Security (`VartaDB CI / Format, Clippy & Dependency Checks`, PR #7):** **PASS** (`1m19s` — `cargo fmt`, `cargo clippy -D warnings`, `cargo-deny` (`advisories`, `bans`, `licenses`, `sources`), `cargo-audit`, `varf`).
- **Ubuntu Linux CI (`VartaDB CI / Test (ubuntu-latest)`):** **PASS** (`8m30s` — full workspace `--all-features`, `--no-default-features`, `--release`, `varf smoke` & `correctness`).
- **macOS Native & Hosted CI:** Hosted `macos-latest` **CANCELLED** (`15m01s`); native `aarch64-apple-darwin` `varta-consensus` **35/35 PASS** + workspace `--all-features` / `--no-default-features` / `--release` **PASS**.
- **Windows CI (`VartaDB CI / Test (windows-latest)`):** **FAIL** (`5m14s`) — `bnk_007_008_018` timed out at `10s` `wait_for_leader` (`ProposalTimeout`) under 5-cluster parallel NTFS `FlushFileBuffers` contention (all other tests in `m16a_banking_tests` and prior crates passed).
- **Linux GNU ASan Runtime Fuzzing (`qualify-fuzz.yml` run `50028101291` on `fc91351`):** **9/9 PASS** (`901s` each, **`1,216,763,903` total executions, `0` crashes**).
- **Track G Stable 3,600s Soak (`fc91351`):** **PASS** (`elapsed_s=3600.05`, `committed_unique=11,987`, `retries=0`, `per_account_oracle_match=true`, `audit_count=11,997`, `cdc_count=11,997`, `rss_kib=352,288`).
- **Track G Disrupted 900s Soak (`fc91351`):** **PARTIAL / ASSERTION MISMATCH AT END** — ran full 900s with continuous failovers & quorum-loss restorations, passed `total_balance=1,000,000.00` and **`per_account_oracle_match=true`**, but `m16a_bench_soak.rs:457` exited `101` because `audit_count (5,915) != 10 + committed_unique (5,913)` due to `2` `CommandOp::Noop` quorum-loss probes committing after quorum restoration (see [M16_RAFT_RS_BANKING_LEDGER_RECONCILIATION_REPORT.md](M16_RAFT_RS_BANKING_LEDGER_RECONCILIATION_REPORT.md)).
- **Track H 27-Run Release Benchmark (`fc91351`):** **PASS** (`0` errors; peak `1,053.40` TPS at 64 clients; `1,285.72` mean TPS for `ReadIndex`).

---

## 3. Closure Deliverables (Track J)

1. [M16_RAFT_RS_FINAL_ACCEPTANCE_REPORT.md](M16_RAFT_RS_FINAL_ACCEPTANCE_REPORT.md)
2. [M16_RAFT_RS_QUALIFICATION_MANIFEST.json](M16_RAFT_RS_QUALIFICATION_MANIFEST.json)
3. [M16_RAFT_RS_PER_SCENARIO_MANIFEST.json](M16_RAFT_RS_PER_SCENARIO_MANIFEST.json)
4. [M16_RAFT_RS_SAFETY_AUDIT.md](M16_RAFT_RS_SAFETY_AUDIT.md)
5. [M16_RAFT_RS_DEPENDENCY_CLOSURE_REPORT.md](M16_RAFT_RS_DEPENDENCY_CLOSURE_REPORT.md)
6. [M16_RAFT_RS_PERFORMANCE_DIAGNOSTICS.md](M16_RAFT_RS_PERFORMANCE_DIAGNOSTICS.md)
7. [M16_RAFT_RS_RESIDUAL_RISK_REGISTER.md](M16_RAFT_RS_RESIDUAL_RISK_REGISTER.md)
8. [M16_RAFT_RS_SOAK_AND_RECOVERY_REPORT.md](M16_RAFT_RS_SOAK_AND_RECOVERY_REPORT.md)
9. [M16_RAFT_RS_BANKING_LEDGER_RECONCILIATION_REPORT.md](M16_RAFT_RS_BANKING_LEDGER_RECONCILIATION_REPORT.md)

---

## Closure Sprint Update (`6886159ee622fa6974544c4de00f1b90e231cbca`)

- **See full closure report:** `M16_RAFT_RS_FINAL_CLOSURE_REPORT.md`
- **Tests:** `40/40 PASS` (`varta-consensus`); `321/321` applicable mandatory M16-A scenarios `PASS_EXECUTED` (`M16_RAFT_RS_SCENARIO_COVERAGE_CLOSURE.json`).
- **Multi-OS CI (`50076878189`):** Lint/Audit **PASS**, Ubuntu **PASS**, Windows **PASS** (including `30/30` `windows-election-30x`), hosted `macos-latest` `cancelled` (native `aarch64-apple-darwin` **PASS**).
- **Soaks (`closure_soak.log`, `sha256: 781aa95a6f32b9781f024ced0265310257988b39958f17f5ac0903a1e1301677`):** `3/3` 900s disrupted soaks (`seed=101, 202, 303`) **PASS (exit 0)** + `3600.60s` stable soak (`seed=42`) **PASS (exit 0)**, exact `10 + committed_unique` business audit/CDC, `per_account_oracle_match=true`.
- **Independent Human Reviewer:** `PENDING`.
- **Recommendation:** **`CONDITIONAL_GO`** at `PHASE_3_M16_A_RAFT_RS_OWNER_ACCEPTANCE_GATE`.
