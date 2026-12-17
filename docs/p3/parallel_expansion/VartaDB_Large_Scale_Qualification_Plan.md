# VartaDB Large-Scale Qualification Plan (`1 GB` – `1 PB` Staged `VARF`)

**Track:** `J` (`p3/parallel-varf-scale`) | **Status:** `BLOCKED_ON_HARDWARE` locally (`NO_GO` for `>=10 GB` on current 8c/8GB/6.1GB host)  
**Builds On:** `docs/p3/P04_COMPARATIVE_BENCHMARK_FRAMEWORK.md`

---

## 1. Strict Honesty & Non-Certification Policy
- **Physical vs. Simulated vs. Analytical:** Every qualification tier below **explicitly** separates:
  1. **Physical Measured (`PHYSICAL`):** Actually executed on real storage/network hardware with raw logs (`s08_raw_results.log` style).
  2. **Deterministic Simulation (`SIMULATED`):** Multi-node/multi-shard simulation or fault-injection harness.
  3. **Analytical Projection (`ANALYTICAL`):** Capacity/latency modeling derived from measured single-shard curves; **never** reported as measured benchmark results.
- **No Audited TPC Claims:** All OLTP/OLAP comparative suites are labeled **TPC-C-inspired** and **TPC-H-inspired** synthetic benchmarks, never audited TPC-C/TPC-H results.

---

## 2. Staged Scale Profiles (`1 GB` .. `1 PB`)

| Stage | Logical Dataset | Execution Mode | Required Hardware / Cluster | Current Host (`8c / 8 GiB / 6.1 GiB free`) Status |
|---|---|---|---|---|
| **S-1G** | `1 GB` (~1M docs) | `PHYSICAL` | Single node (`>= 4c`, `>= 8 GiB` RAM, `>= 10 GiB` free disk) | `CONDITIONAL_GO` (1M-doc `S08` already `PASS` on `2026-12-10`; re-runs need disk cleanup) |
| **S-10G** | `10 GB` | `PHYSICAL` | Dedicated NVMe runner (`>= 8c`, `>= 16 GiB` RAM, `>= 50 GiB` free) | **`NO_GO` / `BLOCKED`** (6.1 GiB free disk) |
| **S-100G** | `100 GB` | `PHYSICAL` | Single/3-node NVMe (`>= 16c`, `>= 64 GiB` RAM, `>= 400 GiB` NVMe) | **`NO_GO` / `BLOCKED`** |
| **S-1T** | `1 TB` | `PHYSICAL` | Multi-shard `M16-B` cluster (`>= 3` shards × 3 replicas, `>= 3 TB` NVMe) | **`NO_GO` / `BLOCKED`** (requires `M16-B` + cloud cluster) |
| **S-10T / S-100T** | `10 TB` – `100 TB` | `SIMULATED` + `ANALYTICAL` (or cloud `PHYSICAL` spot cluster) | `M16-B` Multi-Raft + object-store tiering (`>= 10` shards) | **`NOT_RUN`** (model + simulation only until `M16-B`) |
| **S-1P** | `1 PB` | `ANALYTICAL` + `SIMULATED` metadata/routing stress | Distributed catalog/routing stress (`1,000+` Raft groups) | **`NOT_RUN`** (analytical & metadata routing simulation only) |

---

## 3. Comparative Methodology (VartaDB vs. PostgreSQL vs. Oracle)
1. **Equivalent Configuration:** Identical OS/hardware/NVMe, CPU pinning, `seed=42`, `fsync` / `synchronous_commit=on` durability enabled, TLS/encryption-at-rest parity documented.
2. **Protocol & Warmup:** `60s` warmup + `300s` steady-state (`>= 3` repetitions) for YCSB A–F, TPC-C-inspired, TPC-H-inspired, Bank Transfer SSI (`40001` retry), and crash-recovery RTO.
3. **Mandatory Metrics:** Attempted TPS, committed TPS, abort/retry rate, `p50`/`p95`/`p99`/`p99.9` latency, peak RSS, CPU%, WAL/disk KiB, and `0`-error invariant check.
