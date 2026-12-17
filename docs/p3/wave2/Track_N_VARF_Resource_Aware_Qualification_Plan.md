# Track N — `VARF` Resource-Aware Qualification & Cloud Runner Plan

**Document ID:** `WAVE2-TRACK-N-001`  
**Status:** `RESOURCE_PLAN_COMPLETE` | **Local Heavy Execution:** `NO_GO` (`2.6 GiB` free disk) | **Paid Infra:** `NOT_PROVISIONED`  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. Fresh Host Preflight (`aarch64-apple-darwin`)

Observed directly on this host:
- **CPU:** `8` cores
- **RAM:** `8 GiB`
- **Free Disk:** **`2.6 GiB`** (`/dev/disk3s5`, `99%` capacity — down from `6.8 GiB` in Wave 1)
- **Toolchain Availability:**
  - Installed: `python3` (`/usr/bin/python3`), `java` (`/usr/bin/java`), `cargo` (`/Users/daniel/.cargo/bin/cargo`)
  - **NOT_INSTALLED:** `psql`, `mysql`, `redis-cli`, `go`, `php`, `node`
- **Local Rules:**
  - **Zero** `cargo build` or `cargo test` in `/Users/daniel/DEV/VartaDB-p3-parallel`.
  - **Zero** modifications to `M16-A` worktrees or `/Users/daniel/DEV/target-m16a-raftrs`.
  - Only governance/doc/SVG/JSON validation (`validate_governance.py --ci`) runs locally on `p3/parallel-prep`.

---

## 2. Dedicated Cloud Runner Specifications & Estimated Costs (Design Only — Zero Provisioned)

*All costs below are reference spot/on-demand cloud estimates (USD). **Zero** paid cloud infrastructure has been provisioned.*

| Workload Tier | Target Suite | Runner Topology & Hardware Spec | Est. Per-Run Cost | Est. Monthly Budget (2x/wk or CI) |
|---|---|---|---|---|
| **CI-Ecosystem (6-SDK + Fuzz)** | 6-SDK live E2E (`Rust`/`Py`/`Go`/`Java`/`PHP`/`TS`) + 900s ASan fuzz | `1 × 8 vCPU, 32 GiB RAM, 100 GiB NVMe` (Ubuntu 24.04 with `go`, `php`, `node`, `jdk`, `python3`, `psql`, `mysql`, `redis-cli`) | `~$0.30–$0.60 / run` | `~$15–$30 / mo` (ephemeral) |
| **Scale `10 GB` (`S-10G`)** | Single-node NVMe `VartaLab` + YCSB + TPC-C/H-inspired + PG parity | `1 × 8 vCPU, 32 GiB RAM, 150 GiB local NVMe` | `~$0.40–$0.80 / run` (1–2h) | `~$10–$20 / mo` |
| **Scale `100 GB` (`S-100G`)** | 1–3 node NVMe + `EncryptedSpillSorter` + PITR + `VartaVault` restore | `3 × (16 vCPU, 64 GiB RAM, 600 GiB NVMe)` | `~$4–$8 / run` (2–3h) | `~$35–$65 / mo` |
| **Scale `1 TB` (`S-1T`)** | `M16-B` Multi-Raft `2/2/1` + `MRFT-01..14` + `elle` | `5 × (16 vCPU, 64 GiB RAM, 1.5 TB NVMe)` | `~$18–$35 / run` (3–4h) | `~$75–$140 / mo` (owner approval) |
| **Multi-Host `24h` Soak** | 5-node `2/2/1` chaos (`SIGKILL`, partition, snapshot storm, compaction) | `5 × (8 vCPU, 32 GiB RAM, 500 GiB NVMe)` | `~$40–$60 / 24h run` | `~$80–$120 / mo` |
| **Multi-Host `72h` Endurance** | Release-candidate `72h` continuous soak + `VartaSentinel` + `elle` | `5 × (8 vCPU, 32 GiB RAM, 500 GiB NVMe)` | `~$120–$180 / 72h run` | Release gate only |

---

## 3. Strict Evidence Separation Policy

1. **`PHYSICAL`:** Executed on real NVMe/network hardware with `fsync` enabled, `seed=42`, warmup + steady-state, p50/p95/p99, RSS, CPU, disk, `0` unexpected errors, and raw logs.
   - Currently `PASS`: `S-1G` (`s08_raw_results.log`), `EP03-B` 15-min soak (`ep03_b_soak_7933d715.log`).
   - Currently **`NOT_RUN`**: `S-10G`, `S-100G`, `S-1T`, `24h`, `72h`, 6-SDK live E2E.
2. **`SIMULATED`:** Deterministic virtual-clock / in-memory fault injection (`M16-A` sim, `MRFT-01..14` sim, `S-10T`/`S-100T`/`S-1P` routing). Never labeled `PHYSICAL`.
3. **`ANALYTICAL` (`PROJECTED`):** Extrapolated capacity/bandwidth/cost models from `S-1G`/`S-10G` curves. Never reported as measured benchmarks.

---

## 4. Certification & Governance Blockers
- **`SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`** (requires owner ISO/IEC 9075:2023 access or formal scope waiver).
- **`Independent Human Reviewer = PENDING`** (required for `P07`/`T11` and release certification).
- **Local Disk (`2.6 GiB` free):** Blocks all local Rust builds on `p3/parallel-prep` and all `>=10 GB` runs.
