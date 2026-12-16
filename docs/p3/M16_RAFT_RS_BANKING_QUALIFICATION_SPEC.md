# M16 Raft-rs Banking Qualification Specification (`C02`–`C05`)

- **Document ID:** `M16-RAFT-RS-BANKING-QUALIFICATION-SPEC`
- **Track / Tasks:** Track C — `C02` (Banking Suite), `C03` (Negative Controls & Mutation Testing), `C04` (Fuzzing Specification), `C05` (Performance & Soak Specification)
- **Branch / Worktree:** `p3/m16-a-raft-rs-foundation`
- **Status:** `SPECIFICATION_DEFINED`
- **Companion Matrix:** [M16_RAFT_RS_CONSENSUS_TEST_MATRIX.md](file:///Users/daniel/DEV/VartaDB-wt-m16a-raftrs/docs/p3/M16_RAFT_RS_CONSENSUS_TEST_MATRIX.md) (`C01`)

> [!IMPORTANT]
> **Qualification Caveat:** Passing 2/2 prototype banking tests (e.g., `CBE-04` and `CBE-06` from the earlier `M16` consensus spike) does **NOT** constitute full banking correctness, production readiness, or `FMC01–FMC10` compliance. Full qualification requires passing all applicable `C01`–`C05` gates across `M16-A` through `M16-E`, independent human review, and zero unresolved critical defects.

---

## 1. `C02`: Banking Correctness Suite (`BNK-001` – `BNK-020`)

### 1.1 Independent Reference Oracle (`LedgerOracle`)

Every banking scenario (`BNK-001`..`BNK-020`) MUST be verified against an **independent, sequentialized reference oracle** (`LedgerOracle`) that is implemented separately from the replicated state machine:
- **Exact Arithmetic:** Uses fixed-point exact `Decimal` (no IEEE-754 `f32`/`f64` anywhere in balances, fees, or interest).
- **Double-Entry Conservation:** For every committed transfer/posting, $\sum \text{debits} = \sum \text{credits}$ and total system balance across all accounts + clearing/suspense accounts equals the initial funded capital at every log index $i$.
- **Idempotency & Reconciliation Semantics:**
  - Every `Applied` outcome maps 1:1 to a single logical state transition in `LedgerOracle` keyed by `(tenant_id, idempotency_key)`.
  - Every `UnknownCommit` outcome returned to a client during leader crash/partition is tracked as *ambiguous* until reconciled; `LedgerOracle` verifies that post-recovery state matches **either** 0 executions (if uncommitted) **or** 1 execution (if committed), never 2+.
- **Linearizability:** Concurrent reads via `ReadIndex` must observe a state $\ge$ the latest acknowledged commit prior to read invocation.

### 1.2 Banking Scenarios (`BNK-001` – `BNK-020`)

| Test ID | Scenario | Preconditions & Topology | Workload & Faults | Banking Invariants & Oracle Checks | Milestone | `M16-A` Status |
|---|---|---|---|---|---|---|
| `BNK-001` | **Account Transfers** | `3N`, 100 accounts funded with `10,000.00` IDR/USD each | 1,000 sequential double-entry transfers `A -> B` | Sum of all balances invariant (`1,000,000.00`); exact `Decimal` match with `LedgerOracle` | `M16-A` | Executable |
| `BNK-002` | **Concurrent Withdrawals** | `3N`, single account `A` with balance `100.00` | 20 concurrent clients attempt `withdraw(15.00)` | At most 6 succeed (`balance == 10.00`), 14 fail with `InsufficientFunds`; balance never `< 0` | `M16-A` | Executable |
| `BNK-003` | **Concurrent Transfers** | `3N`, 10 accounts, cyclic graph `A->B`, `B->C`, `C->A` | 500 concurrent transfers across 16 client tasks | Zero deadlocks, zero lost updates, total balance conserved | `M16-A` | Executable |
| `BNK-004` | **Double-Entry Accounting** | `3N`, Chart of Accounts (Assets, Liabilities, Clearing, Fee) | Mixed deposits, withdrawals, transfers, fee splits | Every journal entry balanced ($\sum D = \sum C$); trial balance nets to `0.00` | `M16-A` | Executable |
| `BNK-005` | **Duplicate Payments** | `3N`, funded accounts | Each payment `idempotency_key` submitted 5x (sequential + concurrent); plus 1x with altered amount | Same `(key, hash)` applied once; altered amount returns `IdempotencyConflict`; `LedgerOracle` matches | `M16-A` | Executable |
| `BNK-006` | **Retry / Timeout Handling** | `3N`, 150ms artificial network delay + 10% packet drop | Clients retry on `ProposalTimeout` using same `idempotency_key` | Zero double-debits; all eventually-committed ops reflected once | `M16-A` | Executable |
| `BNK-007` | **Leader Crashes** | `3N`, sustained 200 TPS transfer workload | Kill/restart leader 5 times mid-workload (`SIGKILL` / actor drop) | Zero lost committed transfers; `LedgerOracle` matches final state | `M16-A` | Executable |
| `BNK-008` | **Unknown Commit Outcomes** | `3N`, Leader `1` isolated/crashed after `propose` pre-ack | Client gets `UnknownCommit`, reconciles via `reconcile(key)` on new leader `2` | Client never assumes abort on `UnknownCommit`; retry/reconcile converges to 0 or 1 execution | `M16-A` | Executable |
| `BNK-009` | **VartaRules Enforcement** | `3N`, AML/velocity rule (`max_daily_outflow = 5,000.00`) | Attempt transfer exceeding rule + normal transfers | Rule violation deterministically rejected across all 3 replicas; state unchanged | `M16-A` (local) / `M16-E` (dist) | Executable (single-group) |
| `BNK-010` | **VartaUndo Compensation** | `3N`, committed transfer `T1` | Execute compensating `VartaUndo(T1)` with linked `orig_idempotency_key` | Reverses `T1` via explicit compensating journal entry (never mutating history); audit trail preserved | `M16-A` (local) / `M16-E` (dist) | Executable (single-group) |
| `BNK-011` | **Exact `Decimal` Precision** | `3N`, accounts with `0.00000001` sub-unit precision | 1,000 micro-transfers (`0.00000001`) + banker's rounding (`HalfEven`) | Zero rounding drift; `0.1 + 0.2 == 0.3`; exact match with `LedgerOracle` | `M16-A` | Executable |
| `BNK-012` | **Interest Calculation** | `3N`, 500 savings accounts with tiered APR | Apply deterministic EOD interest accrual batch using replicated `hlc_ts` | Identical interest postings across all 3 nodes; deterministic rounding | `M16-A` | Executable |
| `BNK-013` | **EOD Reconciliation** | `3N`, full day workload (10,000 txns + undos + rejections) | Run End-of-Day reconciliation query via `ReadIndex` | Trial balance = `0`, ledger sum == journal sum == `LedgerOracle` sum | `M16-A` | Executable |
| `BNK-014` | **Audit & CDC Completeness** | `3N`, audit & CDC sinks enabled | 1,000 committed + 100 rejected banking ops + 2 leader failovers | Every committed op has 1:1 durable audit + CDC event with `hlc_ts` & `log_index`; zero gaps | `M16-A` | Executable |
| `BNK-015` | **Hot-Account Contention** | `3N`, 1 central treasury account `T` + 100 user accounts | 1,000 concurrent transfers all debiting/crediting `T` | No starvation, bounded p99 latency, exact balance on `T` | `M16-A` | Executable |
| `BNK-016` | **Tenant Isolation** | `3N`, Tenant A and Tenant B with overlapping account IDs (`acct-1`) | Concurrent transfers & reads across both tenants | Tenant A cannot read, debit, or collide idempotency keys with Tenant B | `M16-A` | Executable |
| `BNK-017` | **Authorization & RBAC** | `3N`, `Teller`, `Auditor` (read-only), `Admin` principals | `Auditor` attempts transfer; `Teller` attempts `ConfChange`; unauthenticated attempts | All unauthorized ops rejected before Raft propose with `Unauthorized`; audit logged | `M16-A` | Executable |
| `BNK-018` | **Encrypted Recovery** | `3N` with AEAD WAL + snapshot encryption enabled | Write 1,000 transfers, snapshot, crash all 3 nodes, restart with valid key (and test wrong key) | Valid key recovers 100% of balances; wrong key fails closed; raw disk has zero plaintext PII | `M16-A` | Executable |
| `BNK-019` | **Cross-Shard 2PC Transfer** | `2S` (Shard 1: Account A, Shard 2: Account B) | 500 cross-shard transfers + coordinator crash mid-`Prepare` | Atomic cross-shard commit/abort; sum `A + B` conserved | `M16-C` | **`NOT_RUN` until `M16-C+`** |
| `BNK-020` | **Cross-Shard EOD & SSI Read** | `2S` multi-shard cluster | Global EOD trial balance across shards during active transfers | Consistent SSI snapshot across shards; zero phantom/skewed balances | `M16-C` / `M16-D` | **`NOT_RUN` until `M16-C+`** |

---

## 2. `C03`: Negative Controls & Mutation Testing (8 Injected Defects)

To prove the test suite (`C01` + `C02`) has real defect-detection power, all **8 mandatory negative-control mutations** MUST be executed (under `#[cfg(feature = "mutation_test")]` or dedicated fault-injection hooks) against the test suite. **Acceptance criterion:** Every single mutant MUST cause at least one target test to **FAIL** (mutant killed). Any mutant that survives (test suite passes despite the defect) is a **blocking test-suite gap**.

| Mutant ID | Injected Defect | Exact Behavioral Mutation | Target Catching Tests | Expected Failure Mode (Mutant Killed) | Evidence Artifact |
|---|---|---|---|---|---|
| `MUT-01` | **Early Client Ack** | Leader resolves client proposal `Committed` immediately after local `propose()` before quorum replication & `fsync` | `RFT-U11-01`, `RFT-U11-06`, `BNK-007`, `BNK-008` | Leader crash loses "committed" transfer; `LedgerOracle` detects missing transfer or `UnknownCommit` contract violated | `mutation_mut01_early_ack.log` |
| `MUT-02` | **Wrong Persistence Ordering** | Driver dispatches `Ready.messages` and `Ready.persisted_messages` BEFORE `WAL::append` + `fsync` | `RFT-U04-01`, `RFT-U04-11`, `RFT-U07-03`, `RFT-U07-04` | Ordering spy / crash-after-send detects unpersisted vote or append ack transmitted | `mutation_mut02_persist_order.log` |
| `MUT-03` | **Stale Leader Acceptance** | Partitioned old leader ignores `check_quorum` step-down or accepts proposals with stale `term` | `RFT-U03-04`, `RFT-U11-01`, `RFT-U11-02`, `RFT-U11-04` | Stale leader fails to step down or accepts fenced write | `mutation_mut03_stale_leader.log` |
| `MUT-04` | **Duplicate Application** | SM skips `idempotency_key` check or fails to deduplicate replay on crash recovery (`applied < commit`) | `RFT-U09-03`, `RFT-U12-02`, `BNK-005`, `BNK-006` | Account debited twice; `LedgerOracle` balance mismatch detected | `mutation_mut04_dup_apply.log` |
| `MUT-05` | **Wrong `applied_index`** | SM advances `applied_index` even when an entry fails with a transient `StorageIo` error, or skips `LightReady` entries | `RFT-U07-07`, `RFT-U07-13`, `RFT-U09-07`, `RFT-U09-08` | `applied_index` advances past failed entry; missing state transition caught | `mutation_mut05_wrong_applied.log` |
| `MUT-06` | **`ReadIndex` Bypass** | Linearizable read path reads local SM directly without waiting for `ReadIndex` heartbeat quorum or `applied >= rs.index` | `RFT-U10-02`, `RFT-U10-05`, `RFT-U10-11`, `BNK-013` | Partitioned leader serves stale balance; linearizability oracle fails | `mutation_mut06_readindex_bypass.log` |
| `MUT-07` | **Partial Ledger Posting** | Double-entry transfer posts debit to source account without posting matching credit (or vice versa) | `BNK-001`, `BNK-004`, `BNK-013` | Trial balance $\ne 0$; `LedgerOracle` conservation check fails | `mutation_mut07_partial_posting.log` |
| `MUT-08` | **Audit / CDC Loss** | SM commits balance mutation even when audit/CDC sink fails, or omits audit/CDC record for applied entry | `RFT-U20-10`, `BNK-014` | Missing audit/CDC event or non-fail-closed commit detected | `mutation_mut08_audit_cdc_loss.log` |

---

## 3. `C04`: Dedicated Fuzzing Specification (9 Targets)

All 9 fuzz targets MUST be implemented under `fuzz/fuzz_targets/` (note: `fuzz/` is **NOT** modified during this `C01–C05` documentation task; targets are implemented during `M16-A` implementation).

### 3.1 Global Fuzzing Standards

- **Toolchain & Sanitizers:** `cargo +nightly fuzz run <target>` with **AddressSanitizer (ASan)** and **UndefinedBehaviorSanitizer (UBSan)** enabled (`RUSTFLAGS="-Zsanitizer=address,undefined"` or `cargo-fuzz` default ASan + UBSan flags).
- **Minimum Runtime:** **`>= 900` seconds (15 minutes)** per target in qualification runs (CI PR smoke may run 60s, but `M16-A` release qualification requires `>= 900s` per target).
- **Corpus Reuse & Minimization:** Seed corpora stored in `fuzz/corpus/<target>/`; after each run, run `cargo fuzz cmin <target>` and preserve regression crash inputs in `fuzz/artifacts/<target>/`.
- **Zero-Crash Gate:** 0 panics, 0 ASan/UBSan violations, 0 OOMs, 0 timeouts across all 9 targets.

### 3.2 Per-Target Resource Limits & Specifications

| # | Target Name | Input Domain | Resource Limits (`libFuzzer` flags) | Sanitizers | Min Runtime | Key Invariants Checked |
|---|---|---|---|---|---|---|
| 1 | `raft_message_decode` | Arbitrary bytes -> `eraftpb::Message` + envelope validation | `-max_len=65536 -rss_limit_mb=2048 -timeout=10 -jobs=4` | ASan + UBSan | `>= 900s` | No panic, no OOM on varint bombs, invalid `msg_type` rejected |
| 2 | `raft_log_entry_decode` | Arbitrary bytes -> `eraftpb::Entry` + WAL frame CRC/header | `-max_len=131072 -rss_limit_mb=2048 -timeout=10 -jobs=4` | ASan + UBSan | `>= 900s` | Torn/corrupt WAL frames rejected cleanly; no panic |
| 3 | `raft_hardstate_decode` | Arbitrary bytes -> `eraftpb::HardState` + persisted meta | `-max_len=4096 -rss_limit_mb=1024 -timeout=5 -jobs=4` | ASan + UBSan | `>= 900s` | Monotonicity/CRC checks never panic on arbitrary bytes |
| 4 | `raft_snapshot_decode` | Arbitrary bytes -> `eraftpb::Snapshot` + SM state header | `-max_len=1048576 -rss_limit_mb=4096 -timeout=15 -jobs=2` | ASan + UBSan | `>= 900s` | Corrupt snapshot metadata/`ConfState`/CRC rejected fail-closed |
| 5 | `raft_membership_decode` | Arbitrary bytes -> `ConfState` / `ConfChangeV2` | `-max_len=16384 -rss_limit_mb=1024 -timeout=5 -jobs=4` | ASan + UBSan | `>= 900s` | Duplicate/zero IDs, overlapping voter/learner rejected cleanly |
| 6 | `raft_transport_frame_decode` | Arbitrary bytes -> length-prefixed `VartaConsensus` wire frame | `-max_len=262144 -rss_limit_mb=2048 -timeout=10 -jobs=4` | ASan + UBSan | `>= 900s` | Length-prefix attacks, version mismatch, cluster/group mismatch safe |
| 7 | `raft_sm_command_decode` | Arbitrary bytes -> `ConsensusCommand` (`Transfer`, `Decimal`, `VartaUndo`) | `-max_len=65536 -rss_limit_mb=2048 -timeout=10 -jobs=4` | ASan + UBSan | `>= 900s` | Invalid `Decimal` bits, empty keys, oversized payloads rejected |
| 8 | `raft_hlc_decode` | Arbitrary bytes -> `HlcTimestamp` + `HlcClock::update` | `-max_len=1024 -rss_limit_mb=1024 -timeout=5 -jobs=4` | ASan + UBSan | `>= 900s` | Skew/overflow/invalid-ts invariants never panic |
| 9 | `raft_event_sequence` | `Arbitrary` sequence of `Tick`, `Propose`, `Step`, `Partition`, `Heal`, `Crash`, `Restart` on `3N` `RawNode`s | `-max_len=32768 -rss_limit_mb=4096 -timeout=20 -jobs=4` | ASan + UBSan | `>= 900s` | `ElectionSafety`, `LogMatching`, `StateMachineSafety` hold after every step |

### 3.3 Evidence Requirements (`C04`)

Each target's qualification evidence bundle MUST include:
1. Exact command line & `RUSTFLAGS` used.
2. Raw `libFuzzer` output log showing `DONE` after `>= 900s`, `stat::number_of_executed_units`, `cov:` edge count, and `0` crashes/timeouts.
3. Minimized corpus count and SHA-256 manifest of `fuzz/corpus/<target>/`.

---

## 4. `C05`: Performance & Soak Specification

### 4.1 Scope & Topology Rules

- **`M16-A` (Single-Host / Simulated Network):** Benchmarks in `M16-A` measure single-group `RawNode` + WAL `fsync` + SM apply throughput and latency on local NVMe/SSD. They MUST be labeled `SINGLE_HOST_LOCAL` and MUST NOT be reported as multi-host cluster performance.
- **`M16-B+` (3-Node & 5-Node Multi-Host):** Real multi-host benchmarks (separate VMs/bare-metal hosts over real TCP/mTLS) are **gated to `M16-B+`** and remain `NOT_RUN` during `M16-A`.

### 4.2 Required Benchmark & Soak Profiles

| Profile | Duration | Topology | Workload & Fault Profile | Key Metrics & Pass Criteria | Milestone |
|---|---|---|---|---|---|
| **Baseline Stable** | **60 minutes** | `3N` & `5N` | Fixed-rate controlled transfers (e.g. 1k / 5k / 10k attempted TPS), AEAD + `fsync` enabled | p50, p95, p99, p99.9 latency; committed vs attempted TPS; RSS stability (`<= 1.2x` warmup); 0 errors | `M16-A` (local sim) / `M16-B` (multi-host) |
| **Disrupted Chaos** | **15 minutes** | `3N` & `5N` | Controlled transfers + periodic leader kill (every 3m), 10% packet drop, 50ms `fsync` jitter | Recovery time `< 2 * election_timeout`; 0 lost committed txns; `LedgerOracle` 100% match; accurate `UnknownCommit` | `M16-A` (local sim) / `M16-B` (multi-host) |
| **Enterprise Soak** | **24 hours** | `3N` multi-host | Sustained mixed read/write banking workload + periodic snapshots + WAL compaction | 0 OOM, 0 FD leaks, bounded disk growth, 0 ledger drift, 0 `assert` failures | `M16-B+` |
| **Mission-Critical Soak** | **72 hours** | `5N` multi-host | Sustained mixed workload + scheduled rolling restarts + hourly fault injections + EOD reconciliations | 0 OOM, 0 FD leaks, RSS plateau, 100% `LedgerOracle` & audit/CDC parity | `M16-B+` |

### 4.3 Committed vs Attempted TPS Accounting

Every performance report MUST report all four counters separately (never conflating attempted load with committed throughput):
1. **Attempted TPS:** Total client requests submitted per second.
2. **Committed & Applied TPS:** Requests durably committed by Raft quorum, applied to SM, and acknowledged `Applied`.
3. **Rejected / Backpressured TPS:** Requests cleanly rejected (`Busy`, `BudgetExceeded`, `InsufficientFunds`, `IdempotencyConflict`).
4. **Ambiguous (`UnknownCommit`) Count:** Requests encountering leader loss/timeout before client ack, with post-reconciliation resolution rate (`100%` reconciled).

### 4.4 Explicit `RPO=0` Disaster Claim Prohibition

> [!CAUTION]
> **Zero `RPO=0` Claims Under Arbitrary Disaster:** VartaDB MUST **NOT** claim `RPO=0` under arbitrary disaster scenarios (e.g., simultaneous loss of quorum $\ge \lceil (N+1)/2 \rceil$ nodes, total datacenter/region destruction without synchronous cross-region quorum, or un-replicated storage controller corruption).
> - **What IS guaranteed:** Within a healthy $N$-node Raft group ($N \in \{3, 5\}$), any transaction acknowledged `Committed` to the client survives up to $f = \lfloor (N-1)/2 \rfloor$ simultaneous node/disk failures (`RPO=0` **strictly bounded to $\le f$ failures**).
> - **What is NOT guaranteed:** Transactions in `UnknownCommit` state or failures exceeding $f$ nodes are explicitly outside `RPO=0` and must be reconciled or recovered from backups/snapshots.

### 4.5 Mandatory Benchmark Parity & Environment Record

Every benchmark/soak report MUST record:
- Hardware/OS (CPU model, cores, RAM, NVMe/SSD model, filesystem, kernel/OS version)
- Dataset size, seed, and account count
- Encryption (`AEAD` on/off) and durability (`fsync` on/off — production profile requires both ON)
- Concurrency level, p50/p95/p99/p99.9 latencies, committed vs attempted TPS, peak/steady RSS, CPU%, disk write MB/s, error counts, and raw log paths.
