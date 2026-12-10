# VartaDB `FMC09` Financial Benchmark & Qualification Harness Plan

- **Status:** `PLANNED / NOT_RUN` (Proposed PoC Methodology — NOT measured results, NOT institutional/regulatory BI requirements)
- **Reference Spec:** [VartaDB_PRD_V4.md §10B](plan/VartaDB_PRD_V4.md), [ADR-0012](../adr/0012-fmc-shared-nothing-consensus-topology.md)
- **Gate Dependencies:** Requires `FMC01–FMC08` + `TD05` (`Query SLA Contract`) + `M15`/`M16` before execution.

---

## 1. Strict Governance Rules & Data Boundaries

1. **Synthetic Data ONLY:** Workloads MUST generate deterministic synthetic interparticipant transfers, synthetic account IDs, and fixed-point decimal/integer monetary values using seeded PRNGs. **Never use actual Bank Indonesia, customer, or production payment data or connect to external institutional systems.**
2. **Provisional PoC Budgets Only:** Numeric targets listed below are engineering PoC budgets from PRD §10B, **never claimed results** and **never official Bank Indonesia SLA/PADG mandates**.
3. **Full Security & Durability Always On:** All qualification benchmarks MUST run with at-rest AEAD encryption, TLS 1.3 (+ mTLS where applicable), synchronous WAL `fsync`, majority `3/5` quorum replication, RBAC/contracts, and tamper-evident audit active. Benchmarks disabling durability or security are invalid for qualification.
4. **Separate Business vs Engine Metrics:** Committed **business transfers TPS** MUST be reported separately from raw SQL/VartaQL statements/s, internal WAL frames/s, and client offered load.

---

## 2. Provisional PoC Target Budgets (Hypotheses to Validate)

| Metric | Provisional PoC Budget / Condition |
|---|---|
| Sustained committed business transfers | `5,000 TPS` sustained across a **72-hour continuous soak** (`0` unrecovered errors) |
| Peak burst | `15,000 TPS` (`15-minute` sustained burst; refine final burst window in benchmark ADR) |
| Stress / overload | `30,000 offered TPS`; must demonstrate bounded admission control, backpressure, clean rejection, and graceful recovery without OOM or queue collapse |
| Settlement commit latency | `p99 <= 20 ms` in declared normal metro `2/2/1` topology; remote/wide-area quorum latency reported separately |
| Availability objective | `99.999%` end-to-end service objective (explicitly CANNOT be claimed from a short benchmark run; requires multi-cycle N-1, upgrade, and fault evidence) |
| RPO | `0` lost acknowledged commits within declared single-site / consensus fault model |
| RTO | `<= 30s` target on single-site loss including router failover & leader re-election; regional/cyber recovery measured separately |
| Financial correctness invariants | `0` lost acknowledged commits, `0` duplicate financial effects, `0` unbalanced postings, `0` unauthorized writes, `0` split-brain |

---

## 3. Topology-Aware Harness & Synthetic Workload Scenarios

1. **Topology Under Test:** `2/2/1` shared-nothing 5-voter deployment across 3 simulated/physical failure domains (with controlled metro `1–5 ms` RTT and remote RTT profiles), redundant VartaDB routers, outbox CDC sink, and isolated recovery vault.
2. **Synthetic Workload Mix:**
   - **Canonical Transfers (`debit + credit + ledger append + idempotency key + outbox event`):** Atomic multi-account transfer in exact fixed-point integer/decimal currency units (no floats).
   - **Hot-Account Skew:** Zipfian/concentrated contention on hub settlement/clearing accounts (testing serialization conflicts, retries, and commit lock behavior).
   - **Bulk Credit / Batch Fan-out:** Multi-recipient settlement batches exercising bounded queues and transaction limits.
   - **Retry & Duplicate Storms:** High-rate replay of identical `idempotency_key` + matching/mismatched payloads during timeouts and leader failover (`FMC02` verification).
   - **Status Inquiry & Mixed Reads:** Concurrent read queries + authenticated payment status lookups (`FMC02`).
   - **OLTP + Analytics / CDC Noisy-Neighbor (`TD05`):** Concurrent CDC consumers and read-only reporting queries exercising admission control & workload isolation without starving settlement TPS.
   - **Cross-Shard Transfers (`FMC06`):** Multi-group coordinator prepare/commit workload (tested after `FMC06` lands).
   - **Larger-Than-RAM Dataset:** Active working set `>= 4x` configured `HybridBlockCache` RAM budget to verify zero unbounded memory growth over 72h.

---

## 4. Fault Injection & `N-1` Qualification Matrix

Every injected fault run MUST finish with an **automated independent reconciliation pass** verifying ledger conservation (`sum(debits) == sum(credits)` per currency) and `client_acked_outcomes == committed_ledger_state`:

- **Single-Site Loss (`N-1`):** Kill Site A (2 voters), Site B (2 voters), and Site C (1 voter) independently under sustained load; measure leader failover RTO (`<= 30s`), remaining `N-1` throughput/latency, and failback rebuild impact.
- **Asymmetric Partitions & Stale Leader Fencing:** Isolate old leader on minority side; verify stale writes are fenced/rejected (`0` split-brain), while majority (`3/5`) continues cleanly.
- **Quorum Loss (`<= 2/5` surviving):** Verify authoritative writes fail closed (`RPO=0`), recover cleanly when `3/5` quorum returns.
- **Torn WAL / Power Loss / Crash at Prepare & Commit Boundaries (`FMC04`/`FMC06`):** Crash voters mid-batch, coordinator between prepare/commit, and replicas during snapshot transfer.
- **Overload & Recovery (`30,000 offered TPS`):** Verify queue bounds hold, no panic/OOM, and latency/throughput returns to baseline after load drops.
- **72-Hour Mixed Soak:** Monitor p50/p95/p99/p99.9 stability per 15-minute window, RSS stability, WAL rotation/compaction checkpoints, disk usage, and CDC lag.

---

## 5. Required Evidence Artifact Schema (`docs/benchmarks/`)

Each execution MUST publish raw logs and a JSON/Markdown manifest recording:
- Build commit SHA, binary profile (`--release`, Linux kernel/OS, Rust version, vetted Raft crate version).
- Topology, site RTT/bandwidth, CPU/RAM/NVMe hardware, dataset size (`> RAM`), cache size, and deterministic PRNG seed.
- Encryption/durability/RBAC/audit configuration (always enabled).
- Committed **business TPS** (separate from SQL/WAL ops/s and offered TPS), latency (`p50`, `p95`, `p99`, `p99.9`), errors/aborts, serialization retries, idempotency hits/rejections, queue depth, RSS, CPU, disk IOPS/`fsync` latency, network RTT/replication lag, and measured RPO/RTO.
- Independent reconciliation script exit status (`0` discrepancies).
