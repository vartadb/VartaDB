# VartaDB Wave 1 Resource & CI Plan (Track L)

**Document ID:** `WAVE1-TRACK-L-001`  
**Status:** `RESOURCE_PLAN_COMPLETE` | `CERTIFICATION_GATES_BLOCKED` (`Independent Human Reviewer = PENDING`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`)  
**Scope:** Local MacBook preflight vs. external CI/cloud runners, `1 GB`–`1 PB` capacity profiles, and strict separation of `PHYSICAL`, `SIMULATED`, and `ANALYTICAL` tiers (**no paid infrastructure provisioned**).

---

## 1. MacBook Local Preflight Envelope (`aarch64-apple-darwin`)

- **Hardware:** `8` cores (`hw.ncpu = 8`), `8 GiB` RAM, `~6.8 GiB` free APFS disk.
- **Permitted Locally:**
  - Governance & schema validation (`python3 scripts/validate_governance.py --ci`).
  - Documentation, SVG, JSON, and spec authoring (`p3/parallel-prep` — **zero** `cargo build`/`cargo test` executed here).
  - **Single-slot** Rust builds/tests only in the designated active worktree (`M16-A` currently owns `/Users/daniel/DEV/target-m16a-raftrs`).
  - Unit tests, `proptest`, and `S-1G` (`1 GB` / 1M-doc) single-node runs only after `target-m16a-raftrs` disk slot is reclaimed.
- **Prohibited Locally (`NO_GO`):**
  - Concurrent Rust builds across multiple worktrees (triggers `ENOSPC` and swap thrashing).
  - Any `>= 10 GB` physical dataset (`S-10G`, `S-100G`, `S-1T`), 900s ASan fuzzing (use Linux GNU CI runners), or multi-node `M16-B` cluster soak.

---

## 2. External CI & Cloud Runner Specifications (Design Spec Only — Not Provisioned)

| Runner Profile | Target Workloads | Recommended Spec | Estimated Spot/On-Demand Envelope (Reference Only) |
|---|---|---|---|
| **CI-Standard (GitHub Actions)** | `fmt`, `clippy`, `validate_governance.py`, `--all-features`, `--no-default-features`, `cargo-deny`, `cargo-audit`, `tsc` | `ubuntu-latest` / `macos-latest` / `windows-latest` (`4c / 16 GiB`) | Standard repo CI minutes |
| **CI-Fuzz (ASan/libFuzzer)** | `vscript_parser`, `vscript_pir_decode`, `vscript_pure_runtime`, `vql_sql_decoder`, `raft_frame_decode` (900s–3600s) | Linux x86_64 GNU (`8c / 16–32 GiB RAM`, `50 GiB` SSD) | Ephemeral self-hosted / GHA runner |
| **Scale-S10G (`10 GB`)** | Single-node NVMe YCSB/TPC-C-inspired/TPC-H-inspired + PG/Oracle parity | `8 vCPU`, `32 GiB RAM`, `150 GiB` local NVMe | `~$0.35–$0.50/hr` (ephemeral, auto-destroy) |
| **Scale-S100G (`100 GB`)** | 1–3 node NVMe `M16-A`/`M16-B` + `EncryptedSpillSorter` + PITR | `16 vCPU`, `64 GiB RAM`, `600 GiB` local NVMe | `~$0.80–$1.20/hr` per node (ephemeral) |
| **Scale-S1T (`1 TB`)** | `M16-B` Multi-Raft `2/2/1` (`3+` shards × 3 replicas) + `MRFT-01..07` + `elle` | `3–9 × (16 vCPU, 64 GiB RAM, 1.5 TB NVMe)` | `~$3.50–$9.00/hr` cluster (owner budget required) |
| **Scale-S10T..S1P (`10 TB`–`1 PB`)** | `S-10T`/`S-100T` `SIMULATED` + `ANALYTICAL`; `S-1P` metadata/routing `SIMULATED` (`1,000+` Raft groups) | `32 vCPU`, `128 GiB RAM` simulation host (no 1 PB raw disk needed for `SIMULATED`/`ANALYTICAL`) | Simulation-only until `M16-B` + object-store tiering exist |

---

## 3. Physical vs. Simulation vs. Analytical Separation Policy

1. **`PHYSICAL`:** Actually executed on real NVMe/network hardware with raw logs (`seed=42`, `fsync` on, warmup + steady-state, p50/p95/p99, RSS, CPU, disk, `0` errors). Current status: `S-1G` (`s08_raw_results.log`) = `PASS`; `S-10G..S-1T` = `NOT_RUN` (`NO_GO` locally).
2. **`SIMULATED`:** Deterministic in-memory/virtual-clock fault-injection (`M16-A`/`M16-B` `sim`, `1,000+` Raft group metadata routing). Explicitly labeled `SIMULATED`, never `PHYSICAL`.
3. **`ANALYTICAL`:** Capacity, WAL bandwidth, and latency projections derived from measured `S-1G`/`S-10G` curves. Never reported as measured benchmark results.
4. **No Audited TPC Claims:** All OLTP/OLAP suites remain **TPC-C-inspired** and **TPC-H-inspired** synthetic workloads.

---

## 4. Governance & Certification Blockers (`Track L`)

- **`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`:** Owner must supply ISO/IEC 9075:2023 normative table or issue a formal scope waiver before any SQL:2023 conformance claim.
- **`Independent Human Reviewer = PENDING`:** Required for `P07`/`T11` and enterprise/stable release sign-off.
