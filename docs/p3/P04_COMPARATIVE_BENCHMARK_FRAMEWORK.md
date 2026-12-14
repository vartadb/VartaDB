# Track P04 — Comparative Benchmark Framework (VartaDB vs PostgreSQL vs Oracle)

- **Status:** `PREPARATION_COMPLETE` (`NO benchmarks executed on active soak runner`)
- **Branch:** `p3/parallel-prep`

## 1. Scope & Non-Certification Policy
- Covers **YCSB (A/B/C/E/F)**, **TPC-C-inspired** (multi-warehouse order-entry), **TPC-H-inspired** (analytical aggregations & joins), **Bank Transfers (SI vs SSI)**, **CDC Lag**, and **Crash Recovery**.
- **Strict Policy:** Never claim certified TPC-C or TPC-H results; all workloads are labeled *TPC-C-inspired* / *TPC-H-inspired* synthetic benchmarks.

## 2. Equivalence Policy
- Identical hardware/OS, CPU core pinning, dataset seed (`seed=42`), durability (`fsync` on commit / `synchronous_commit=on`), encryption at rest enabled where supported, warmup (`60s`) + steady-state (`300s`), `>= 3` repetitions, reporting attempted & committed TPS, abort/retry rates, p50/p95/p99/p99.9, peak RSS, CPU%, WAL/disk KiB, and 0-error verification.
- Standalone Python/Rust orchestrator design: `tools/bench_compare/` (isolated from engine crates, outputs canonical JSON + Markdown comparison tables).
