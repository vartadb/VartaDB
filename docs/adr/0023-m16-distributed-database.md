# ADR-0023: M16 Distributed Database — Sharded Raft Consensus, HLC MVCC & Cross-Shard 2PC

- **Status:** `PROPOSED` (Architecture Preparation — no `M16` production code authorized)
- **Date:** 2026-12-16
- **Milestone:** `M16` (`P3C` Distributed Consensus & Sharding; prerequisite to `P3-FMC` `FMC04–FMC06`)
- **Baseline:** `phase-3-dev` (`bfd62972d784ce280a625a9e2dda6aa39cf15d2c`, includes `EP03-A` PR #2 and `TD03` PR #1), workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`
- **Companions:** [ADR-0012](0012-fmc-shared-nothing-consensus-topology.md), [ADR-0018](0018-serializable-snapshot-isolation.md), [ADR-0019](0019-temporal-snapshots-and-cow-branches.md), [ADR-0020](0020-td02-vartarules-cross-record-invariants.md), [ADR-0021](0021-td03-vartaundo-selective-compensation.md), [M16_ARCHITECTURE_PACKAGE.md](../p3/M16_ARCHITECTURE_PACKAGE.md)

---

## 1. Context & Problem Statement

VartaDB's single-node engine now has qualified `M15` Serializable Snapshot Isolation (`ADR-0018`), `M14` temporal snapshots & CoW branches (`ADR-0019`), `TD02` VartaRules (`ADR-0020`), and local `TD03` VartaUndo (`ADR-0021`). To scale beyond a single node and survive host/rack/site outages without acknowledged data loss (`RPO = 0`), `M16` introduces distributed consensus replication and horizontal sharding.

This ADR establishes the concrete `M16` distributed database architecture extending [ADR-0012](0012-fmc-shared-nothing-consensus-topology.md) while strictly preserving single-engine invariants (`varta-ir`, `varta-txn`, `varta-security`), `#![forbid(unsafe_code)]`, and governance boundaries:
- **No Premature Certification Claims:** `M16` is general-purpose distributed consensus and sharding. It does **not** claim `FMC01–FMC10` qualification or Bank Indonesia / institutional certification.
- **Explicit Consensus vs Atomic Commit Boundary:** Per `ADR-0012 §2.5`, **Raft alone is NOT distributed atomic commit**. Multi-shard transactions require an explicit replicated `2PC + Raft` protocol (`M16-D`).

---

## 2. Proposed Architecture Decisions

### D1. Shared-Nothing Sharded Consensus Topology (`ADR-0012` Aligned)
- **Shard / Partition Model:** Collections are partitioned into logical **shards** (range- or hash-partitioned by primary/shard key). Each shard is an independent Raft consensus group with its own local encrypted storage (`DiskJournal` WAL, `VDBS` segments, checkpoints, manifest, and key material). Shared-SAN/shared-disk active-active storage is prohibited.
- **Metadata Consensus Group:** Cluster membership, shard map (`ShardId -> {KeyRange/HashBucket, Replicas, LeaderEpoch}`), tenant placement, and catalog schema epochs are managed by a dedicated replicated **Metadata Raft Group** (no single-node catalog SPOF).
- **Quorum & Multi-Site Alignment:** Each consensus group supports `2n+1` durable voters (default 3 voters for general HA; `2/2/1` 5-voter across 3 independent failure domains with `3/5` majority `fsync` quorum for `ADR-0012` multi-site deployments). Every voter stores full WAL + snapshot state (no logless tie-breakers).

### D2. Vetted Rust Raft Adapter & Fail-Closed Leader Fencing
- **No Bespoke Consensus:** Wrap a vetted, maintained Rust Raft library behind a `varta-cluster` / `varta-storage` adapter (`#![forbid(unsafe_code)]`). Never implement an unverified custom consensus protocol.
- **Fencing:** Every shard leader carries a monotonically increasing `(term, leader_epoch)` lease token validated on every replicated WAL append and read-index check. Stale leaders step down immediately and fail closed (`ErrorCode::Conflict` / `Unavailable`).
- **Quorum Loss:** Loss of majority quorum halts authoritative writes immediately (`fail-closed`). No async fallback, no stale replica promotion.
- **Linearizable Reads:** Authoritative reads use Raft `ReadIndex` (or quorum-validated leader lease with clock-skew bound). Stale follower / `as_of` snapshot reads are opt-in and explicitly marked non-authoritative for OLTP mutation decisions.

### D3. Hybrid Logical Clock (HLC) & Distributed MVCC
- **HLC Timestamping:** Replace single-node `CommitSeq`-only ordering across shards with a **Hybrid Logical Clock (`HLC = (physical_ns, logical)`)** paired with per-shard Raft `(term, index)`.
- **Bounded Clock Skew:** Nodes enforce a configurable `max_clock_skew_ms` bound (e.g., NTP/PTP health check + HLC drift rejection). If physical clock drift exceeds `max_clock_skew_ms`, the node fails closed rather than serving inconsistent snapshots.
- **Snapshot Reads (`M14` `as_of`):** Point-in-time `as_of(hlc_ts)` reads execute deterministically against retained MVCC versions pinned above `min_retained_hlc` across participating shards.

### D4. Coordination Boundaries (`M15` SSI, `TD02` VartaRules, `M14` CoW Branches, `TD03` VartaUndo)
- **Explicit Serializability Boundary:** **Single-node `M15` SSI does NOT automatically provide distributed strict serializability across shards or across unsynchronized Raft leaders.** Each shard's `SsiTracker` only observes local read/write/SIREAD predicate sets.
- **Single-Shard Fast Path (`M16-C`):** Transactions touching keys within a single shard run `M15` `SsiTracker` (`SIREAD` predicate locks), `TD02` `RuleDef` evaluation, `M14` CoW branch overlays, and `ADR-0015` FK checks locally on the fenced shard leader before appending a single `WalMutation` batch to the shard's Raft log. Linearizable `ReadIndex` + leader fencing ensures single-shard strict serializability.
- **Cross-Shard Transactions (`M16-D`):**
  - Cross-shard `M15` SSI requires coordinated `2PC + Raft` prepare/commit validation (preserving `SIREAD` locks across `Prepared` state and validating commit-HLC ordering to prevent distributed write-skew and external-consistency inversions).
  - Cross-shard `TD02` `VartaRules` (rules whose `scope_collections` span multiple shards) are **explicitly rejected (`UNSUPPORTED_FEATURE`)** in `M16-A..C` and enabled only in `M16-D` once cross-shard `2PC + Raft` SSI validation is qualified.
  - `M14` CoW branches are scoped per-database/shard-group; cross-shard branch merge requires `M16-D` `2PC + Raft`.
  - `TD03` `VartaUndo` compensation remains gated on `TD03` owner acceptance; single-shard compensation replicates as normal forward `WalRecord`s, while cross-shard compensation requires `M16-D`.

### D5. Cross-Shard Atomic Commit (`2PC + Raft`)
- **Replicated Coordinator Log:** Coordinator decisions (`Prepare`, `Commit`, `Abort`) are persisted in a Raft-replicated coordinator log (no unreplicated coordinator SPOF).
- **Protocol:**
  1. **Prepare Phase:** Coordinator sends `Prepare(txn_id, read_set, write_set, hlc_bound)` to each participant shard leader. Each shard runs local `M15` SSI / `TD02` / constraint checks, acquires durable `Prepared` locks, and replicates a `Prepare` record via its shard Raft quorum.
  2. **Decision Phase:** If all shards vote `Prepared`, coordinator replicates `Commit(txn_id, commit_hlc)` via its Raft quorum and responds to client only after coordinator commit ack. On any `Abort` vote, timeout, or conflict (`40001`), coordinator replicates `Abort` and notifies participants.
  3. **In-Doubt Recovery:** On coordinator or participant leader failover, the new leader replays replicated `Prepared` / `Commit` / `Abort` logs and resolves in-doubt transactions deterministically without losing locks or leaving partial commits.
- **Atomic CDC (`ADR-0017`):** Participant shards emit CDC events only upon applying the final `Commit` decision, tagged with `commit_hlc` and `txn_id`.

### D6. Encrypted Transport, Replication & Tenant Isolation
- **Transport Security:** All inter-node Raft RPCs, `ReadIndex` checks, `2PC` messages, and snapshot streams MUST use mutually authenticated TLS (mTLS) or AEAD-authenticated framing (`XChaCha20-Poly1305`), rejecting unauthenticated peers.
- **Encrypted Storage & Snapshots:** WAL entries and Raft snapshot chunks remain encrypted at rest (`AeadCipher`) and in transit; snapshot installation verifies integrity tags before activation.
- **Tenant Isolation:** Every RPC carries `tenant_id`, `database_id`, and `branch_id` context; shard leaders re-verify authorization/placement boundaries (`authorize_ir_and_acquire_tenant` at router + shard-level tenant fence) and never mix tenant data in shared caches or error messages.

---

## 3. Staged Implementation & Qualification Plan (`M16-A`..`M16-E`)

1. **`M16-A` (Single-Shard Raft & HLC Foundation):** `varta-cluster` Raft adapter + `HLC` + Metadata Raft group + `TLA+` model check of leader fencing & WAL replication.
2. **`M16-B` (Fencing, Linearizable Reads & Snapshots):** `ReadIndex`, fail-closed quorum loss, encrypted Raft snapshot transfer, joint membership reconfiguration.
3. **`M16-C` (Sharded Routing & Single-Shard `M15`/`M14`/`TD02`):** Partition-aware `varta-ir` planner/router, single-shard SSI + CoW branches + VartaRules over Raft.
4. **`M16-D` (Cross-Shard `2PC + Raft`):** Replicated coordinator log, distributed `2PC` prepare/commit/abort, in-doubt recovery, distributed SSI & cross-shard CDC.
5. **`M16-E` (VARF Distributed Qualification):** Partition/kill/power-loss fault injection, Jepsen/Elle linearizability & serializability checks, multi-OS CI, encrypted soak, and formal `M16` qualification manifest.

---

## 4. Consequences & Prerequisites

- **Prerequisites:** `M15` (`QUALIFIED`), `M14` (`QUALIFIED`), `TD02` (`OWNER_APPROVED`), `S01–S12` (`VERIFIED`), and explicit owner approval of this ADR and [M16_ARCHITECTURE_PACKAGE.md](../p3/M16_ARCHITECTURE_PACKAGE.md).
- **Trade-offs:** `3/5` or `2/3` synchronous Raft quorum adds `1x` inter-node RTT to single-shard commits; cross-shard `2PC + Raft` adds `2x` consensus RTTs and requires careful deadlock/retry tuning.
- **Non-Goals in `M16`:** `FMC01–FMC10` institutional certification, multi-region active-active conflict-free writes, and `VartaCache`/`VartaRESP` remain out of scope.
