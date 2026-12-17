# Track Q — Remote CI & Scale Qualification Plan

**Document ID:** `WAVE3-TRACK-Q-001`  
**Status:** `REMOTE_PLAN_COMPLETE_PAID_INFRA_NOT_PROVISIONED` (`CONDITIONAL_GO`)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. Purpose & Local Offload Mandate

Because the local development host (`aarch64-apple-darwin`, `8c / 8 GiB RAM`, `~2.3–2.4 GiB` free disk) is at `99%` disk capacity and lacks `psql`, `mysql`, `redis-cli`, `go`, `php`, and `node`, **all** heavy compilation, fuzzing, 6-SDK/wire live E2E, `VartaLab`, and `>=10 GB` / `24h` / `72h` runs are offloaded to Remote CI. **Zero paid infrastructure has been provisioned in Wave 3.**

---

## 2. Remote CI Workflow Matrix (GitHub Actions + Ephemeral Cloud Runners)

| Workflow ID | Trigger | Runner OS / Toolchains | Suites Executed |
|---|---|---|---|
| `ci-core-gate.yml` | PR / push | `ubuntu-latest`, `macos-latest`, `windows-latest` | `cargo fmt --check`, `clippy -D warnings`, `cargo test --all-features`, `--no-default-features`, `--release`, `validate_governance.py --ci`, `cargo deny`, `cargo audit` |
| `ci-fuzz-asan.yml` | Nightly / PR label | Linux x86_64 GNU (`8c / 32 GiB RAM / 50 GiB SSD`) | `900s–3600s` ASan/libFuzzer: `vscript_parser`, `vscript_pir_decode`, `vscript_pure_runtime`, `vql_sql_decoder`, `raft_frame_decode` |
| `ci-ecosystem-6sdk-wire.yml` | Nightly / Track F-K | Ubuntu 24.04 (`8c / 32 GiB RAM / 100 GiB NVMe`) + `go`, `php`, `node`, `jdk`/`maven`, `python3`, `psql`, `mysql`, `redis-cli` | Live `varta-server` E2E for **Rust, Python, Go, Java, PHP, TS** SDKs + `VartaDB-Studio` Playwright + `pgwire`/`mysqlwire`/`VartaCache` + `VartaMigrate` live PG/MySQL |
| `ci-vartalab-farm.yml` | Weekly / Release | Ubuntu 24.04 (`8c / 32 GiB RAM / 150 GiB NVMe`) | `VartaLab` `VL-01..VL-09` (`S-1G` + `S-10G`), `Odoo` (PG profile), `WordPress` (MySQL profile) |

---

## 3. Scale & Endurance Runner Specifications & Cost Estimates (Design Only — Not Provisioned)

*All costs are reference spot/on-demand USD estimates. Zero paid cloud resources are active or provisioned.*

| Scale / Soak Tier | Target Workload | Runner Topology & Hardware Spec | Est. Per-Run Cost | Est. Monthly Budget |
|---|---|---|---|---|
| **CI-Ecosystem (6-SDK + Wire + `VartaMigrate`)** | Live 6-SDK + PG/MySQL/Redis + `VartaLab` `S-1G` | `1 × (8 vCPU, 32 GiB RAM, 100 GiB NVMe)` | `~$0.30–$0.60 / run` | `~$15–$30 / mo` |
| **`10 GB` (`S-10G`)** | Single-node NVMe `VartaLab` + YCSB + TPC-C/H-inspired + PG parity | `1 × (8 vCPU, 32 GiB RAM, 150 GiB NVMe)` | `~$0.40–$0.80 / run` (1–2h) | `~$10–$20 / mo` |
| **`100 GB` (`S-100G`)** | 1–3 node NVMe + `EncryptedSpillSorter` + PITR + `VartaVault` restore | `3 × (16 vCPU, 64 GiB RAM, 600 GiB NVMe)` | `~$4–$8 / run` (2–3h) | `~$35–$65 / mo` |
| **`1 TB` (`S-1T`)** | `M16-B` Multi-Raft `2/2/1` + `MRFT-01..14` + `elle` | `5 × (16 vCPU, 64 GiB RAM, 1.5 TB NVMe)` | `~$18–$35 / run` (3–4h) | `~$75–$140 / mo` (owner approval) |
| **Multi-Host `24h` Soak** | 5-node `2/2/1` chaos (`SIGKILL`, partition, snapshot storm, compaction) | `5 × (8 vCPU, 32 GiB RAM, 500 GiB NVMe)` | `~$40–$60 / 24h` | `~$80–$120 / mo` |
| **Multi-Host `72h` Endurance** | Release-candidate `72h` continuous soak + `VartaSentinel` + `elle` | `5 × (8 vCPU, 32 GiB RAM, 500 GiB NVMe)` | `~$120–$180 / 72h` | Release gate only |

---

## 4. Evidence Separation & Acceptance Rules
- **`PHYSICAL`:** Real NVMe/network runs (`seed=42`, `fsync` on, warmup + steady-state, p50/p95/p99, RSS, CPU, disk, `0` errors, raw logs). Currently `S-10G`, `S-100G`, `S-1T`, `24h`, `72h`, and `6-SDK live E2E` are all **`NOT_RUN`**.
- **`SIMULATED` / `ANALYTICAL`:** Virtual-clock fault injection and capacity extrapolations are never labeled `PHYSICAL`.
- **Recommendation:** **`CONDITIONAL_GO`** — Ready to provision ephemeral runners upon owner budget approval.
