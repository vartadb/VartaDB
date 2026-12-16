# M16 Architecture & Approval Package (`ADR-0023` — Distributed Database)

- **Status:** `PROPOSED` (`ARCHITECTURE_PREPARATION_ONLY` — NO `M16` production code implemented or authorized)
- **Date:** 2026-12-16
- **Governing ADR:** [ADR-0023: M16 Distributed Database — Sharded Raft Consensus, HLC MVCC & Cross-Shard 2PC](../adr/0023-m16-distributed-database.md)
- **Aligned Topology ADR:** [ADR-0012: FMC Shared-Nothing Consensus, 2/2/1 Multi-Site Topology & Isolated Recovery](../adr/0012-fmc-shared-nothing-consensus-topology.md)
- **Baseline:** `phase-3-dev` (`bfd62972d784ce280a625a9e2dda6aa39cf15d2c`), workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`

> **Scope & Certification Guardrail:** `M16` delivers general-purpose distributed Raft consensus, horizontal sharding, and cross-shard atomic commit (`2PC + Raft`). It aligns with `ADR-0012` shared-nothing `2/2/1` and `3/5` quorum primitives but does **NOT** claim `FMC01–FMC10` qualification or Bank Indonesia / financial institutional certification.

---

## 1. Exact `M16` Scope from Governed PRD (`VartaDB_PRD_V6.md`)

Per [VartaDB_PRD_V6.md](../plan/VartaDB_PRD_V6.md) §10/§10A/§10B and [IMPLEMENTATION_PLAN.md](../IMPLEMENTATION_PLAN.md):
- **Milestone ID:** `M16` (`P3C` — Vetted consensus replication, fencing, failover, partition tolerance; `no cross-shard ACID` unless separately validated in `M16-D`).
- **Upstream Prerequisites:**
  - `S01–S12` (`VERIFIED`)
  - `M15` (`M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` at `cab81fe` — SSI & SIREAD predicate tracking)
  - `M14` (`M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` at `310b1fb` — temporal `as_of` & CoW branches)
  - `TD02` (`OWNER_APPROVED` at `40bcb8e` — `VartaRules` commit-time cross-record invariants)
  - `TD03` (`VartaUndo` — merged to `phase-3-dev` via PR #1 `63fa101`, `Independent Human Reviewer = PENDING`)
- **Single-Engine Invariant:** One Rust engine (`#![forbid(unsafe_code)]`), one `varta-ir` semantic binder, and shared `varta-txn` / `varta-security` / `varta-storage` pipelines across embedded, single-node server, and `M16` distributed nodes.

---

## 2. Shard, Partition Topology & Routing Boundaries

1. **Logical Shards (`ShardGroup`):**
   - Collections are partitioned into contiguous **range shards** or **hash shards** keyed by primary/shard key.
   - Each `ShardId` owns a disjoint key-range/bucket `[start, end)` and maps to an independent Raft consensus group.
2. **Metadata & Membership Consensus (`MetaGroup`):**
   - Cluster membership, `ShardMap` (`ShardId -> {range, replicas, shard_epoch}`), tenant placement policies, and catalog schema epochs are managed by a dedicated replicated **Metadata Raft Group** (`MetaGroup`), eliminating any single-node catalog SPOF.
3. **Shared-Nothing Storage (`ADR-0012`):**
   - Every voting replica owns an independent local encrypted storage directory (`DiskJournal` WAL + `VDBS` segments + checkpoints + manifest + key material). Shared-SAN/shared-disk active-active mounts are prohibited.
4. **Routing & Rebalancing Boundaries:**
   - Query routers / coordinators resolve `(tenant_id, database_id, collection, key_range)` against cached `MetaGroup` `ShardMap` entries.
   - Shard splits and replica moves execute via joint consensus / atomic `shard_epoch` transitions; requests carrying stale `shard_epoch` fail closed with retryable `StaleShardEpoch` before mutation.

---

## 3. Consensus, Leader Election, Fencing, WAL & Snapshot Replication

- **Vetted Rust Raft Adapter (`varta-cluster`):** Wraps a maintained Rust Raft library behind `varta-cluster` / `varta-storage` adapters (`#![forbid(unsafe_code)]`). Bespoke unreviewed consensus protocols are prohibited.
- **Quorum Profiles:**
  - **General HA (`3` voters):** Tolerates 1 node outage (`2/3` `fsync` majority).
  - **Multi-Site `ADR-0012` (`2/2/1`, `5` voters):** 2 voters at Site A, 2 at Site B, 1 durable data-bearing voter at Site C (`3/5` `fsync` majority; survives any single-site outage with `N-1` capacity).
- **Leader Election & Fencing:** Every Raft term/leader change increments a monotonic `(term, leader_epoch)` lease token. Every replicated WAL append and `ReadIndex` check verifies `(term, leader_epoch)` ownership; stale leaders step down immediately and fail closed.
- **WAL & Snapshot Replication:**
  - Leaders batch committed `WalMutation` frames through `GroupCommitter` -> Raft `AppendEntries` -> majority `fsync` ack before client commit acknowledgment.
  - Lagging/rebuilt followers receive encrypted Raft snapshots (`AeadCipher` `XChaCha20-Poly1305` chunks + manifest SHA-256 verification) without pausing leader writes.

---

## 4. Transaction Isolation, Consistency & Coordination (`M14`, `M15`, `TD02`, `TD03`)

> **Critical Consistency Invariant:** **Single-node `M15` SSI does NOT automatically provide distributed strict serializability.** Each shard's `SsiTracker` observes only local read/write/`SIREAD` predicate sets; without cross-shard coordination, concurrent multi-shard transactions can commit write-skew or external-consistency inversions.

| Subsystem | Single-Shard (`M16-C`) | Cross-Shard (`M16-D`) | Fail-Closed Guardrail |
|---|---|---|---|
| **`M15` SSI (`SsiTracker`)** | Runs locally on fenced shard leader; `SIREAD` predicate locks + `rw-antidependency` validated before Raft WAL append. Linearizable `ReadIndex` preserves single-shard strict serializability. | Coordinated via `2PC + Raft`: participant shards retain `SIREAD` locks across `Prepared` state and validate commit-HLC ordering (`40001` on cycle). | Never downgrade `Serializable` to `SnapshotIsolation` silently. |
| **`TD02` `VartaRules`** | Single-shard `RuleDef`s evaluate atomically on shard leader under `Serializable` before Raft append. | Cross-shard `RuleDef`s require `2PC + Raft` coordinated read-set/SIREAD validation across scoped shards. | `M16-A..C` reject cross-shard `RuleDef`s with `UNSUPPORTED_FEATURE`. |
| **`M14` CoW Branches & `as_of`** | Branch metadata in `MetaGroup`; shard-local CoW overlay MVCC deltas replicated in shard Raft log; `as_of(hlc)` reads pinned above `min_retained_hlc`. | Cross-shard branch merge executes atomically via `2PC + Raft` with `ADR-0015` FK + `M15` SSI checks. | Reject `as_of` below `min_retained_hlc` (`ErrorCode::ResourceLimit` / `InvalidArgument`). |
| **`TD03` `VartaUndo`** | Single-shard compensating transactions replicate as normal forward `WalRecord`s through Raft. | Cross-shard compensation requires `M16-D` `2PC + Raft` and remains **gated on `TD03` owner acceptance**. | Never rewrite committed Raft WAL or `ChainedAuditLog` history. |

---

## 5. Cross-Shard Atomic Commit (`2PC + Raft`)

Per `ADR-0012 §2.5`, Raft provides single-group durability, **not** multi-shard atomicity. `M16-D` implements `2PC` over Raft-replicated participants and a Raft-replicated coordinator:

```text
Client ─▶ Router/Coord ─(Prepare)─▶ Shard Leaders (validate M15 SSI / TD02 / FK, replicate Prepared WAL)
               │                                │
         (All Prepared?) ◀──(Votes)─────────────┘
               │
        Replicate Commit/Abort in Coordinator Raft Group
               │
               ├──▶ Client Ack (only after Coordinator Raft quorum fsync)
               └──▶ Async Apply Commit/Abort to Participant Shards + Atomic CDC Emit
```

1. **Replicated Coordinator Log:** Coordinator `Prepare` / `Commit` / `Abort` decisions are persisted in a Raft consensus group (eliminating coordinator SPOF).
2. **Durable `Prepared` State:** Participant shard leaders replicate `Prepared(txn_id, write_intents, siread_locks, hlc_bound)` to their Raft quorum before voting `Prepared`. If a participant leader crashes while `Prepared`, the new leader reconstructs `Prepared` locks from the Raft log and queries the Coordinator Raft Group.
3. **Deadlock & Timeout Resolution:** Bounded `prepare_timeout_ms` + HLC-ordered wait-die / abort prevents distributed deadlocks; aborted transactions release `Prepared` intents cleanly.

---

## 6. Clock / HLC, Snapshot Reads, Audit, CDC & Idempotency Semantics

- **Hybrid Logical Clock (`HLC`):** Each node maintains `HLC { physical_ns, logical }`, advancing monotonically on local events and incoming Raft/2PC RPCs (`max(local_phys, msg_phys, now_ns)`). If physical clock drift exceeds `max_clock_skew_ms`, the node fails closed (`Unavailable`).
- **Linearizable vs Snapshot Reads:** Authoritative reads use Raft `ReadIndex`; `as_of(hlc)` reads choose `read_hlc <= safe_ts` (min active `Prepared` / `closed_timestamp` across target shards).
- **Audit (`ADR-0016`):** Each shard and coordinator maintains its own tamper-evident `ChainedAuditLog` recording leader elections, membership changes, 2PC decisions, and authorized mutations without logging secrets or raw arguments.
- **CDC (`ADR-0017`):** Participant shards emit `CdcEvent`s **only upon applying the final `Commit` decision**, tagged with `(commit_hlc, txn_id, shard_id)` so cross-shard consumers observe atomic visibility.
- **Idempotency:** Client requests with `(client_id, idempotency_key)` are deduplicated within the shard/coordinator replicated log for a bounded retention window; payload mismatches reject with `Conflict` / `InvalidArgument`.

---

## 7. Tenant Isolation, Encrypted Transport & Resource Budgets

- **Tenant Isolation:** Every request enters via `authorize_ir_and_acquire_tenant` on the router and carries `(tenant_id, database_id, branch_id, principal)` metadata to shard leaders, which enforce tenant-scoped shard placement, quotas, and `RowFieldPolicy` masking.
- **Encrypted Transport & Storage:** All inter-node Raft RPCs, `ReadIndex`, `2PC`, and snapshot streams require **mTLS** or **AEAD-authenticated channels (`XChaCha20-Poly1305`)** (`SEC-06`). Disk WALs (`DiskJournal` + `AeadCipher`) and Raft snapshots remain encrypted at rest and in transit.
- **Bounded Resource Budgets:** Bounded `max_inflight_raft_bytes`, `max_pending_2pc_txns`, `max_snapshot_bandwidth_bps`, `prepare_timeout_ms`, and `max_clock_skew_ms`; overload fails closed with backpressure (`ResourceLimit` / `Busy`), never unbounded memory growth.

---

## 8. Failure Modes & Network Partition Handling

| Failure Mode | Detection & System Behavior | Invariant Preserved |
|---|---|---|
| **Stale Leader / Split-Brain** | `(term, leader_epoch)` + quorum `ReadIndex` / append check; old leader fenced immediately. | Zero divergent/uncommitted reads or writes (`RPO = 0`). |
| **Asymmetric Partition / Quorum Loss** | Majority unreachable -> writes fail closed (`Unavailable`); minority side cannot elect or commit. | No split-brain commits. |
| **Coordinator Crash Mid-2PC** | New Coordinator Raft leader replays decision log; resolves `Prepared` shards deterministically. | Atomicity (all-commit or all-abort). |
| **Participant Crash While `Prepared`** | New shard Raft leader restores `Prepared` locks from Raft WAL and polls Coordinator Raft Group. | Locks & SSI guarantees survive failover. |
| **Torn WAL / Disk Full on Minority** | Checksum/AEAD mismatch or `ENOSPC` halts local node; majority quorum continues unaffected. | Corrupted node never serves or acks. |
| **Snapshot Transfer Corruption** | AEAD/SHA-256 verification fails; transfer aborted and retried from healthy leader. | Zero corrupt state activation. |
| **Clock Skew Excursion** | `\|physical - hlc_phys\| > max_clock_skew_ms` -> node fails closed for authoritative ops. | HLC causal & snapshot consistency. |

---

## 9. Staged `M16-A..E` Implementation & VARF Qualification Plan

| Stage | Scope | Mandatory Exit Evidence (`T00–T13` / `VARF`) |
|---|---|---|
| **`M16-A`** | `varta-cluster` Raft adapter, `MetaGroup`, `HLC`, single-shard WAL replication | `TLA+` spec for fencing + WAL safety, unit/integration tests, `#![forbid(unsafe_code)]` |
| **`M16-B`** | Leader fencing, `ReadIndex`, fail-closed quorum, encrypted Raft snapshot install, joint config change | Partition/kill/crash-at-snapshot-install tests, torn-WAL recovery |
| **`M16-C`** | Partition-aware `varta-ir` router, single-shard `M15` SSI + `M14` CoW branches + `TD02` VartaRules | Single-shard Elle/Hermitage SSI suite over 3-node & 5-node Raft, cross-shard `RuleDef` rejection test |
| **`M16-D`** | Cross-shard `2PC + Raft` replicated coordinator, distributed SSI, in-doubt recovery, atomic CDC | Coordinator/participant crash at every 2PC boundary, distributed write-skew tests, deadlock/timeout tests |
| **`M16-E`** | Full `VARF` distributed qualification | Jepsen/Elle linearizability+SSI fault injection, 60m+ encrypted cluster soak, multi-OS CI, `validate_governance.py --ci`, `M16` qualification manifest |

---

## 10. Explicit Non-Goals, Parallel Execution Risks & Unresolved Owner Decisions

- **Explicit Non-Goals:** `FMC01–FMC10` institutional certification, multi-region active-active conflict-free writes, and `VartaCache`/`VartaRESP` (`PRD V7` unapproved proposals).
- **Dependency & Parallel Execution Risks:**
  - `M16` touches `varta-storage`, `varta-txn`, `varta-core`, and `varta-catalog`—parallel execution with `EP03-C`/`EP03-D` (which also touch `varta-core`/`varta-txn`) risks merge conflicts unless `M16-A`/`M16-B` are isolated in a new `varta-cluster` crate first.
  - Cross-shard `TD03` `VartaUndo` remains blocked until `TD03` receives independent human review and owner acceptance.
- **Unresolved Owner Decisions Required Before `M16-A`:**
  1. Approve **`ADR-0023`** and **`M16_ARCHITECTURE_PACKAGE.md`**.
  2. Select and approve the vetted Rust Raft dependency (license, advisory, MSRV, `#![forbid(unsafe_code)]` compatibility).
  3. Confirm default HA topology (`3`-voter vs `2/2/1` `5`-voter) and `max_clock_skew_ms` / `prepare_timeout_ms` defaults.
  4. Authorize **`M16-A`** implementation branch and execution schedule relative to `EP03-B`/`EP03-C`.
