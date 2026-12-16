# M16-A Implementation & Qualification Report (`A01`–`A08`)

- **Date:** 2026-12-16
- **Milestone:** `M16-A` (`P3C` Single-Group Consensus Foundation)
- **Branch:** `p3/m16-a-consensus-foundation`
- **Frozen Code SHA:** `772365268d58022a61ace37764bfe312b5beb031`
- **Baseline:** `0e6ab25703e1aaaa09cc1bbef50d8bfff422a977` (workspace `0.2.0-dev`)
- **Governing ADR:** [ADR-0023](../adr/0023-m16-distributed-database.md) (`ACCEPTED (M16-A Single-Group Consensus Foundation Only; M16-B..E Gated)`)
- **Gate Verdict:** **`CONDITIONAL_GO`** at `PHASE_3_M16_A_QUALIFICATION_GATE` (pending clean uninterrupted 3,600s soak retry without host sleep/wake and inspection of remote `VartaDB CI` PR #6 run `49843583270` per-job logs once online).

---

## 1. Scope & Architecture Isolation (`A01`, `A02`, `A03`, `A07`)

- **`crates/varta-consensus` (`0.2.0-dev`):** Isolated from `varta-core` and `varta-server` public query execution per `A07` (no public distributed SQL/VartaQL, no live cross-shard txns, no distributed SSI, no auto shard rebalancing, no distributed VartaRules/VartaUndo, no branch merging, and no follower/lease reads).
- **Pinned Dependency:** `openraft = "=0.9.26"` (`features = ["serde", "storage-v2"]`), license `MIT OR Apache-2.0` (compatible with `deny.toml`).
- **Safety & Durability Invariants:**
  - `#![forbid(unsafe_code)]` enforced in `crates/varta-consensus` (`lib.rs`, modules, tests, and examples).
  - Durable file-backed `FileLogStorage` and `FileStateMachine` using atomic temp-file + `sync_all()` + `rename` inside `tokio::task::spawn_blocking`.
  - Linearizable reads exclusively via `ReadIndex` (`Raft::ensure_linearizable()`); follower/lease reads prohibited.
  - Idempotent `request_id` deduplication table (`max_dedup_entries = 10,000`) and `reconcile_request()` for `UnknownCommit` reconciliation.
  - Bounded in-flight budgets (`max_inflight_proposals = 1024`, `max_inflight_raft_bytes = 32 MiB`) failing closed with `ConsensusError::Busy`.
  - Bounded `HlcClock` (`src/hlc.rs`) with monotonicity, rollback resistance, remote timestamp update, skew rejection (`250 ms` soft / `500 ms` hard), restart persistence (`fsync`), counter overflow handling, and invalid timestamp rejection.

---

## 2. Deterministic Verification Results (Frozen Code SHA `772365268d58022a61ace37764bfe312b5beb031`)

| Check | Scope | Result |
|---|---|---|
| `cargo test -p varta-consensus --all-features` (`hlc::tests`) | 7/7 HLC unit tests | **PASS** (7 passed, 0 failed) |
| `cargo test -p varta-consensus --all-features` (`m16a_openraft_fault_injection`) | 15/15 OpenRaft-backed 3-voter fault-injection tests (`t01`–`t15`) | **PASS** (15 passed, 0 failed) |
| `cargo fmt --all -- --check` | Workspace formatting | **PASS** |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings` | Full workspace lints | **PASS** |
| `cargo test --workspace --no-default-features` | Full workspace without default features | **PASS** |
| `cargo build --workspace --release` | Full workspace release build | **PASS** |
| `python3 scripts/validate_governance.py --ci` | Governance & manifest check | **PASS** |
| `cargo-deny` / `cargo-audit` (local) | License & advisory audit | **`NOT RUN`** (tools not installed locally) |

---

## 3. Formal Model-Checker Evidence (`A05`)

- **Rust Explicit-State Model Checker (`tools/m16_consensus_spike`):** `250,000` states explored, `3,428,800` transitions, `max_depth=8`, cap reached (`max_states=250000`), **`0` invariant violations** (`ElectionSafety`, `LogMatching`, `LeaderCompleteness`, `StateMachineSafety`, `AcknowledgedCommitPreserved`). See [M16_A_FORMAL_MODEL_EVIDENCE.md](M16_A_FORMAL_MODEL_EVIDENCE.md).
- **TLC (`M16Consensus.tla`):** **`NOT RUN`** (`tlc` binary not installed in environment).

---

## 4. Benchmark & 60-Minute Consensus Soak (`A06`)

### Benchmark (`docs/benchmarks/m16_a_bench.log`)
```text
rep=1 ops=200 write_ops_s=14.0 write_p50_us=71393 write_p95_us=84876 write_p99_us=88086 read_ops_s=23771.2 read_p50_us=38 read_p95_us=60 read_p99_us=66
```
- Writes include full 3-node quorum `fsync` + durable state-machine `fsync` per proposal; `ReadIndex` linearizable reads achieved `23,771.2 ops/s` (`p50=38 us`, `p95=60 us`, `p99=66 us`).

### 60-Minute Consensus Soak (`docs/benchmarks/m16_a_soak_77236526.log`)
```text
soak_secs=3600 elapsed_s=3600.15 commits=21930 reads=21929 errors=1
```
- **Exit Code:** `1`
- **Observed Error:** Single fail-closed error at `seq=20480`: `read_linearizable error at seq=20480: not leader; current known leader: None` following a host sleep/wake election stepdown. Leadership re-elected automatically and all `1,450` subsequent commits/reads succeeded with zero data loss or linearizability mismatch.

---

## 5. Remote CI Status

- **Remote `VartaDB CI` PR #6 (`https://github.com/vartadb/VartaDB/actions/runs/49843583270`):** `status=completed`, `conclusion=failure`.
- Per-job breakdown is currently **`UNAVAILABLE`** because `api.github.com` is offline/unreachable from this host.

---

## 6. Gate Decision: `PHASE_3_M16_A_QUALIFICATION_GATE`

- **Verdict:** **`CONDITIONAL_GO`**
- **Conditions to Clear Before `M16-B` Promotion / Merge:**
  1. Re-run `m16_a_soak` for an uninterrupted `3,600s` without host sleep/wake (`errors=0`, exit code `0`).
  2. Inspect remote `VartaDB CI` run `49843583270` per-job logs (including `cargo-deny` / `cargo-audit` / multi-OS) once online and remediate any CI failure.
