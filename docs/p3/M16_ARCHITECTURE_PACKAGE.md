# M16 Architecture & Approval Package (`ADR-0023` — Distributed Database)

- **Status:** `PROPOSED` (`ARCHITECTURE_PREPARATION_ONLY` — NO `M16` production code implemented or authorized)
- **Date:** 2026-12-16
- **Governing ADR:** [ADR-0023: M16 Distributed Database — Sharded Raft Consensus, HLC MVCC & Cross-Shard 2PC](../adr/0023-m16-distributed-database.md)
- **Aligned Topology ADR:** [ADR-0012: FMC Shared-Nothing Consensus, 2/2/1 Multi-Site Topology & Isolated Recovery](../adr/0012-fmc-shared-nothing-consensus-topology.md)
- **Baseline:** `phase-3-dev` (`63fa101bbf0b4fe8f913ed07ee4d92761931b8b6`), workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`

> **Scope & Certification Guardrail:** `M16` delivers general-purpose distributed Raft consensus, horizontal sharding, and cross-shard atomic commit (`2PC + Raft`). It aligns with `ADR-0012` shared-nothing `2/2/1` and `3/5` quorum primitives but does **NOT** claim `FMC01–FMC10` qualification or Bank Indonesia / financial institutional certification.

---

## 1. M16 Requirement Inventory & Dependency Boundaries

- **Upstream Prerequisites:**
  - `S01–S12` (`VERIFIED`)
  - `M15` (`M15_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` at `cab81fe` — SSI & SIREAD predicate tracking)
  - `M14` (`M14_QUALIFIED_FOR_PHASE_3_DEVELOPMENT` at `310b1fb` — temporal `as_of` & CoW branches)
  - `TD02` (`OWNER_APPROVED` at `40bcb8e` — `VartaRules` commit-time cross-record invariants)
  - `TD03` (`VartaUndo` — local qualification on `p3/td03-vartaundo`; cross-shard undo remains gated on `TD03` acceptance + `M16-D`)
- **Single-Engine Invariant:** One Rust engine (`#![forbid(unsafe_code)]`), one `varta-ir` semantic binder, and shared `varta-txn` / `varta-security` / `varta-storage` pipelines across embedded, single-node server, and `M16` distributed nodes.

---

## 2. Shard & Partition Topology

1. **Logical Shards:**
   - Collections are partitioned into contiguous **range shards** or **hash shards** keyed by primary/shard key.
   - Each shard `ShardId` owns a disjoint key-range/bucket `[start, end)` and maps to an independent Raft consensus group (`ShardGroup`).
2. **Metadata Consensus Group (`MetaGroup`):**
   - Cluster membership, `ShardMap` (`ShardId -> {range, replicas, epoch}`), tenant-to-shard placement policies, and catalog schema epochs are stored in a dedicated replicated Raft group (`MetaGroup`) so routing and catalog metadata have zero single-node SPOF.
3. **Shared-Nothing Storage (`ADR-0012`):**
   - Every voting replica owns an independent local encrypted storage directory (`DiskJournal` WAL + `VDBS` segments + checkpoints + manifest + key material). Shared-SAN/shared-disk active-active mounts are prohibited.
4. **Rebalancing & Shard Splits:**
   - Shard split/move uses joint consensus / atomic `ShardMap` epoch transitions coordinated via `MetaGroup`. Transactions referencing stale `shard_epoch` fail closed with retryable routing-refresh errors (`StaleShardEpoch`) before mutation.

---

## 3. Raft Consensus Integration (`ADR-0012` Aligned)

- **Vetted Library Adapter (`varta-cluster`):** Wraps a maintained Rust Raft crate behind `varta-cluster` / `varta-storage` adapters (`#![forbid(unsafe_code)]`). Bespoke unreviewed consensus protocols are prohibited.
- **Quorum Profiles:**
  - **General HA (`3` voters):** Tolerates 1 node outage (`2/3` `fsync` majority).
  - **Multi-Site `ADR-0012` (`2/2/1`, `5` voters):** 2 voters at Site A, 2 at Site B, 1 durable data-bearing voter at Site C (`3/5` `fsync` majority; survives any single-site outage with `N-1` capacity).
- **Leader Epoch & Lease Fencing:** Every Raft term/leader change increments a monotonic `leader_epoch`. Replicated WAL appends and `ReadIndex` operations verify `(term, leader_epoch)` ownership; stale leaders step down immediately and reject writes.
- **Fail-Closed Quorum Loss:** Loss of majority quorum halts authoritative writes immediately. No async commit fallback, no stale replica promotion.
- **Linearizable Reads:** Authoritative reads execute via Raft `ReadIndex` (or quorum-validated leader lease bounded by `max_clock_skew_ms`). Follower/stale reads are opt-in only for non-authoritative `as_of` / analytics queries.

---

## 4. Distributed MVCC & Coordination Boundaries (`M15`, `TD02`, `M14`, `TD03`)

| Subsystem | Single-Shard (`M16-C`) | Cross-Shard (`M16-D`) | Fail-Closed Guardrail |
|---|---|---|---|
| **`M15` SSI (`SsiTracker`)** | Runs locally on shard leader; `SIREAD` predicate locks + `rw-antidependency` validated before Raft WAL append. | Coordinated via `2PC + Raft`: participant shards retain `SIREAD` locks across `Prepared` state and validate commit-HLC ordering (`40001` on cycle). | Never downgrade `Serializable` to `SnapshotIsolation` silently. |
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
2. **Durable `Prepared` State:** Participant shard leaders replicate `Prepared(txn_id, write_intents, siread_locks, hlc_bound)` to their Raft quorum before voting `Prepared`. If a participant leader crashes while `Prepared`, the newly elected leader reconstructs `Prepared` locks from the Raft log and queries the Coordinator Raft Group.
3. **Deadlock & Timeout Resolution:** Bounded `prepare_timeout_ms` + HLC-ordered wait-die / abort prevents distributed deadlocks; aborted transactions release `Prepared` intents cleanly.
4. **Atomic Cross-Shard CDC (`ADR-0017`):** Participant shards emit `CdcEvent`s only upon applying the final `Commit` record, stamped with the coordinator's `commit_hlc` and `txn_id`.

---

## 6. Clock / HLC & Snapshot Reads

- **Hybrid Logical Clock (`HLC`):** Each node maintains `HLC { physical_ns, logical }`, advancing monotonically on local events and incoming Raft/2PC RPCs (`max(local_phys, msg_phys, now_ns)`).
- **Bounded Clock Skew:** Nodes monitor physical clock offset against peers/NTP; if skew exceeds `max_clock_skew_ms`, the node transitions to fail-closed (`Unavailable`) for authoritative reads/writes.
- **Snapshot & `as_of` Reads:** Point-in-time reads choose a safe `read_hlc <= safe_ts` (min active `Prepared` / `closed_timestamp` across target shards) to guarantee causal consistency without blocking writers.

---

## 7. Tenant Isolation, Encrypted Transport & Replication

- **Tenant Isolation:** Every client request enters via `authorize_ir_and_acquire_tenant` on the router and carries `(tenant_id, database_id, branch_id, principal)` metadata to shard leaders, which enforce tenant-scoped shard placement, quotas (`ExecutionLimits`, `max_branch_bytes`), and `RowFieldPolicy` masking.
- **Encrypted Transport:** All inter-node Raft RPCs, `ReadIndex`, `2PC`, and snapshot streams require **mTLS** or **AEAD-authenticated channels (`XChaCha20-Poly1305`)** with peer identity verification (`SEC-06`).
- **Encrypted WAL & Snapshots:** Disk WALs (`DiskJournal` + `AeadCipher`) and Raft snapshot chunks remain encrypted at rest and in transit; snapshot install verifies AEAD tags and manifest checksums before replacing local state.

---

## 8. Failure Modes & Mitigations

| Failure Mode | Detection & System Behavior | Invariant Preserved |
|---|---|---|
| **Stale Leader / Split-Brain** | `(term, leader_epoch)` + quorum `ReadIndex` / append check; old leader fenced immediately. | Zero divergent/uncommitted reads or writes (`RPO = 0`). |
| **Asymmetric Partition / Quorum Loss** | Majority unreachable -> writes fail closed (`Unavailable`); minority side cannot elect or commit. | No split-brain commits. |
| **Coordinator Crash Mid-2PC** | New Coordinator Raft leader replays decision log; resolves `Prepared` shards deterministically. | Atomicity (all-commit or all-abort). |
| **Participant Crash While `Prepared`** | New shard Raft leader restores `Prepared` locks from Raft WAL and polls Coordinator Raft Group. | Locks & SSI guarantees survive failover. |
| **Torn WAL / Disk Full on Minority** | Checksum/AEAD mismatch or `ENOSPC` halts local node; majority quorum continues unaffected. | Corrupted node never serves or acks. |
| **Snapshot Transfer Corruption** | AEAD/SHA-256 verification fails; transfer aborted and retried from healthy leader. | Zero corrupt state activation. |
| **Clock Skew Excursion** | `|physical - hlc_phys| > max_clock_skew_ms` -> node fails closed for authoritative ops. | HLC causal & snapshot consistency. |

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

## 10. Required Owner Decisions

1. Approve **`ADR-0023`** and this **`M16_ARCHITECTURE_PACKAGE.md`** (`Status: PROPOSED -> ACCEPTED` upon owner sign-off).
2. Confirm vetted Rust Raft crate selection (license, advisory, MSRV, `#![forbid(unsafe_code)]` compatibility) prior to `M16-A` implementation.
3. Authorize **`M16-A`** on an isolated feature branch only after `M16` prerequisites and owner priority scheduling are confirmed.
