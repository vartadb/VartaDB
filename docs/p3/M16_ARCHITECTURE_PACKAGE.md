# M16 Architecture & Approval Package (`ADR-0023` — Distributed Database)

- **Status:** `PROPOSED` (`ARCHITECTURE_HARDENING_COMPLETE` — `STOP` at `PHASE_3_M16_A_IMPLEMENTATION_APPROVAL_GATE`; NO `M16` production code authorized)
- **Date:** 2026-12-16
- **Governing ADR:** [ADR-0023: M16 Distributed Database — Sharded Raft Consensus, HLC MVCC & Cross-Shard 2PC](../adr/0023-m16-distributed-database.md)
- **Dependency Assessment:** [M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md](M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md)
- **Aligned Topology ADR:** [ADR-0012: FMC Shared-Nothing Consensus, 2/2/1 Multi-Site Topology & Isolated Recovery](../adr/0012-fmc-shared-nothing-consensus-topology.md)
- **Baseline:** `0e6ab25703e1aaaa09cc1bbef50d8bfff422a977`, workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`

> **Scope & Certification Guardrail:** `M16` delivers general-purpose distributed Raft consensus, horizontal sharding, and cross-shard atomic commit (`2PC + Raft`). It aligns with `ADR-0012` shared-nothing `2/2/1` and `3/5` quorum primitives but does **NOT** claim `FMC01–FMC10` qualification or Bank Indonesia / financial institutional certification.

---

## 1. Exact `M16` Scope & Upstream Prerequisites

- **Milestone ID:** `M16` (`P3C` — Vetted consensus replication, fencing, failover, partition tolerance; `no cross-shard ACID` unless separately validated in `M16-D`).
- **Upstream Prerequisites:**
  - `S01–S12` (`VERIFIED`)
  - `M15` (`M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` at `cab81fe` — SSI & SIREAD predicate tracking)
  - `M14` (`M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` at `310b1fb` — temporal `as_of` & CoW branches)
  - `TD02` (`OWNER_APPROVED` at `40bcb8e` — `VartaRules` commit-time cross-record invariants)
  - `TD03` (`VartaUndo` — merged via PR #1 `63fa101`, `Independent Human Reviewer = PENDING`)
- **Single-Engine Invariant:** One Rust engine (`#![forbid(unsafe_code)]`), one `varta-ir` semantic binder, and shared `varta-txn` / `varta-security` / `varta-storage` pipelines across embedded, single-node server, and `M16` distributed nodes.

---

## 2. Shard, Partition Topology & Routing Boundaries

1. **Logical Shards (`ShardGroup`):** Collections are partitioned into disjoint range or hash shards keyed by primary/shard key, each backed by an independent Raft consensus group.
2. **Metadata & Membership Consensus (`MetaGroup`):** Cluster membership, `ShardMap` (`ShardId -> {range, replicas, shard_epoch}`), tenant placement policies, and catalog schema epochs are managed by a dedicated replicated **Metadata Raft Group** (`MetaGroup`), eliminating any single-node catalog SPOF.
3. **Shared-Nothing Storage (`ADR-0012`):** Every voting replica owns an independent local encrypted storage directory (`DiskJournal` WAL + `VDBS` segments + checkpoints + manifest + key material). Shared-SAN/shared-disk active-active mounts and logless tie-breakers are prohibited.
4. **No Auto Rebalancing or Branch Merging Initially:** Automatic shard splitting/rebalancing and cross-shard CoW branch merging are **disabled** in `M16-A..C`. Requests carrying stale `shard_epoch` fail closed with retryable `StaleShardEpoch`.

---

## 3. Consensus, `ReadIndex`, Fencing & Single Authoritative Commit (`A02`)

- **Pinned Rust Raft Adapter (`openraft` `0.9.x`):** Per [M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md](M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md), `varta-cluster` wraps `openraft` `0.9.x` (`#![forbid(unsafe_code)]`). `async-raft` is rejected (unmaintained); `tikv/raft` `0.7.x` is fallback only.
- **Quorum Profiles:**
  - **Default (`3` voters):** Tolerates 1 node outage (`2/3` `fsync` majority).
  - **Enterprise Multi-Site (`2/2/1`, `5` voters):** 2 Site A + 2 Site B + 1 durable data-bearing Site C (`3/5` `fsync` majority); **separately qualified** in `M16-E`.
- **Linearizable Reads (`ReadIndex` ONLY):** Authoritative/OLTP reads MUST use Raft `ReadIndex` (`ensure_linearizable` quorum heartbeat + `applied_index >= read_index`). **Leader-lease reads and follower reads are prohibited** for authoritative ops.
- **Single Authoritative Commit Decision (`A02`):**
  - `Propose` -> Leader WAL `DiskJournal` append (`fsync`) -> Quorum `AppendEntries` (`fsync` majority) -> `commit_index` advances -> Sequential state-machine apply (`VDBS`/MVCC) + atomic durable `applied_index` (`fsync`) -> **Client Ack ONLY AFTER `applied_index >= entry.index`**.
  - **Idempotent Replay:** On restart, entries `<= applied_index` are skipped or idempotently re-applied; entries in `(applied_index + 1)..=commit_index` are replayed before serving.
  - **Crash Windows & `UnknownCommit`:** Crashes before quorum commit or after apply before ack return `ErrorCode::UnknownCommit` (never `Ok`); client retries with `(client_id, idempotency_key)` hit the bounded replicated deduplication table.
  - **Atomic Snapshot Install:** Encrypted chunks (`AeadCipher` `XChaCha20-Poly1305`) are staged to temp storage, verified (AEAD tag + SHA-256 + `last_included_(term, index)`), atomically swapped into the manifest (`fsync`), and only then advance `applied_index`.

---

## 4. Single-Shard SSI vs Distributed Serializability (`A03`)

- **Explicit Boundary:** **Local `M15` SSI + `HLC` + `2PC` != global strict serializability.** `SsiTracker` is shard-local.
- **Single-Shard (`M16-C`):** Fenced leader + `ReadIndex` + local `SsiTracker` + single Raft batch provides **single-shard strict serializability**.
- **Cross-Shard (`M16-D`):**
  - Requires `2PC + Raft` replicated coordinator log + **fail-closed `Prepared` participant durability** (participant replicates `Prepared` state, `SIREAD` locks, and `write_set` intents via its shard Raft quorum before voting `Prepared`; surviving/failover leaders restore `Prepared` locks before serving).
  - Distributed strict serializability requires cross-shard `HLC` commit-timestamp ordering validation + `SIREAD` retention across `Prepared` state.
  - Cross-shard `TD02` `VartaRules`, cross-shard `M14` CoW branch merge, and cross-shard `TD03` `VartaUndo` fail closed with `UNSUPPORTED_FEATURE` in `M16-A..C`.

---

## 5. Tenant Isolation, Encrypted Transport & Numeric Budgets (`A06`)

- **mTLS & Identity:** All Raft RPCs, `ReadIndex`, `2PC`, and snapshot streams require mTLS with authenticated node/cluster identity (or `XChaCha20-Poly1305` AEAD framing).
- **Tenant Isolation:** Router `authorize_ir_and_acquire_tenant` + shard-level `(tenant_id, database_id, branch_id, principal)` verification.
- **Numeric Budgets (Full Table in `ADR-0023 §2 D7`):**
  - Timing: `heartbeat_interval_ms = 100`, `election_timeout = 500..1000 ms`, `read_index_timeout_ms = 1000`, `max_clock_skew_ms = 250` (hard fail-closed `500 ms`).
  - Queues & In-Flight: `max_replication_queue_entries = 4096`, `max_replication_queue_bytes = 64 MiB`, `max_inflight_raft_bytes = 32 MiB`, `max_inflight_proposals = 1024`.
  - Log & Snapshots: `raft_log_compaction_threshold = 50,000 entries / 256 MiB`, `max_snapshot_chunk_bytes = 4 MiB`, `max_snapshot_bandwidth_bps = 128 MiB/s`, `max_concurrent_snapshot_transfers = 2`.
  - 2PC & Retries: `max_pending_2pc_txns = 256` per shard, `prepare_timeout_ms = 5000`, `in_doubt_recovery_interval_ms = 500`, `max_client_idempotency_retries = 3` (`25..1000 ms` backoff).
  - Overload: Any budget exceeded fails closed with `ErrorCode::Busy` / `ResourceLimit` (zero unbounded buffering).

---

## 6. Failure Modes & Network Partition Handling

| Failure Mode | Detection & System Behavior | Invariant Preserved |
|---|---|---|
| **Stale Leader / Split-Brain** | `(term, leader_epoch)` + quorum `ReadIndex` / append check; old leader fenced immediately. | Zero divergent/uncommitted reads or writes (`RPO = 0`). |
| **Asymmetric Partition / Quorum Loss** | Majority unreachable -> writes/reads fail closed (`Unavailable` / `UnknownCommit`). | No split-brain commits. |
| **Coordinator Crash Mid-2PC** | New Coordinator Raft leader replays decision log; resolves `Prepared` shards deterministically. | Atomicity (all-commit or all-abort). |
| **Participant Crash While `Prepared`** | New shard Raft leader restores `Prepared` locks from Raft WAL before serving. | Locks & SSI guarantees survive failover. |
| **Snapshot Transfer Corruption** | AEAD/SHA-256 verification fails; temp staging discarded and retried. | Zero corrupt state activation. |
| **Clock Skew Excursion** | `\|physical - hlc_phys\| > 500 ms` -> node fails closed for authoritative ops. | HLC causal & snapshot consistency. |

---

## 7. Staged `M16-A..E` Implementation & VARF Qualification Plan

| Stage | Scope | Mandatory Exit Evidence (`T00–T13` / `VARF`) |
|---|---|---|
| **`M16-A`** | `varta-cluster` (`openraft` 0.9.x), `MetaGroup`, `HLC`, unified `A02` WAL+apply pipeline | Formal model + 3-voter fault-injection harness, unit/integration tests, `#![forbid(unsafe_code)]` |
| **`M16-B`** | Leader fencing, `ReadIndex`-only reads, fail-closed quorum, atomic encrypted snapshot install, joint config | Partition/kill/crash-at-snapshot-install tests, torn-WAL recovery |
| **`M16-C`** | Partition-aware `varta-ir` router, single-shard `M15` SSI + `M14` CoW branches + `TD02` VartaRules | Single-shard Elle/Hermitage SSI suite over 3-node Raft, cross-shard `RuleDef` rejection test |
| **`M16-D`** | Cross-shard `2PC + Raft` replicated coordinator, fail-closed `Prepared` durability, distributed SSI, atomic CDC | Coordinator/participant crash at every 2PC boundary, distributed write-skew & deadlock tests |
| **`M16-E`** | Full `VARF` distributed qualification | Jepsen/Elle linearizability+SSI fault injection, 5-node `2/2/1` qualification, 60m+ encrypted soak, multi-OS CI, `validate_governance.py --ci` |
