# ADR-0012: FMC Shared-Nothing Consensus, 2/2/1 Multi-Site Topology & Isolated Recovery (Proposal)

- **Status:** Proposed (`PLANNED` — gated on Phase 2.5 exit, `M15`, and `M16`; NOT implemented)
- **Date:** 2026-12-10
- **Deciders:** VartaDB Architecture & Owner Review (requires security/formal review before implementation)
- **Linked Requirements:** [VartaDB_PRD_V4.md §10B](plan/VartaDB_PRD_V4.md) (`FMC04`, `FMC05`, `FMC06`, `FMC07`, `FMC08`), [ADR-0006](0006-disk-segments-v2-and-migration.md), [ADR-0007](0007-enterprise-security-and-tenancy.md)

---

## 1. Context & Problem Statement

To support an optional **Financial Mission-Critical (`P3-FMC`)** deployment profile for workloads analogous to real-time interparticipant retail settlement (without reproducing or claiming Bank Indonesia certification), VartaDB needs a high-availability, durable, fail-closed replication and recovery architecture that survives single-site outages, network partitions, storage corruption, and operator/cyber incidents while maintaining zero acknowledged data loss (`RPO = 0`) within the declared fault model.

---

## 2. Proposed Architecture Decisions

### 2.1 Shared-Nothing Durable State (No Shared SAN)
- Every voting replica MUST own its own independent local encrypted storage directory (`WAL`, `VDBS` segments, checkpoints, manifest, key material), reusing VartaDB's `DiskJournal` + `AeadCipher` (`XChaCha20-Poly1305`) + `GroupCommitter` pipeline.
- Shared-disk/shared-SAN active-active configurations are explicitly **prohibited** to eliminate correlated storage controller/SAN failure domains and split-brain volume mounts.

### 2.2 Five Durable Voters (`2/2/1`) & Majority Quorum (`3/5`)
- Each consensus group deploys **5 durable voting replicas** across **3 independent failure domains / sites**:
  - **Site A:** 2 durable voters
  - **Site B:** 2 durable voters
  - **Site C (tie-breaker / witness+storage):** 1 durable data-bearing voter (full WAL + snapshot state, not logless tie-breaker)
- Write quorum and leader election require strict majority (**3 of 5** voters `fsync`-acknowledged before commit ack).
- **Single writable leader per consensus group** with mandatory epoch/lease fencing (`FMC04`). Multiple independent groups may have different leaders.
- Loss of any single site (2 voters at Site A or B, or 1 voter at Site C) leaves 3 or 4 healthy voters across the remaining 2 sites, allowing quorum to continue (`N-1` site capacity), **conditional on healthy inter-remaining-site connectivity**.

### 2.3 Fail-Closed Writes & Linearizable Strong Reads
- **Quorum loss stops authoritative writes immediately (`fail-closed`).** No automatic fail-open, no asynchronous financial commit fallback, and no promotion of stale or lagging replicas.
- Strong/authoritative reads MUST use a proven linearizable mechanism (`ReadIndex` / quorum lease validation with leader fencing). Stale follower reads are opt-in ONLY for explicitly non-authoritative reporting/analytics workloads (`TD05` budget-isolated).

### 2.4 Redundant Control Plane & Routers (No SPOF)
- Participant gateways, VartaDB query routers, authentication/OIDC verifiers, and catalog/metadata services MUST be deployed redundantly.
- Catalog and cluster-membership metadata consensus MUST NOT rely on an unreplicated single instance or share fate with one site.

### 2.5 Incremental Scaling: Single Settlement Group First, Optional Sharding After `FMC06`
- Initial FMC topology operates as **one authoritative settlement consensus group** while separately offloading read-only reporting, analytics, proxy directories, and CDC outbox consumers (`EP05`) so OLTP settlement commit paths remain deterministic and uncontended.
- Horizontal sharding is introduced **ONLY after `FMC06` (cross-shard distributed atomic commit) is formally validated and benchmarked**, never earlier.
- **Explicit Consensus Boundary:** **Raft alone is NOT distributed atomic commit.** Multi-shard atomic settlement requires `FMC06`: replicated coordinator decision logs, durable `prepare`/`commit`/`abort` state machines, strict serializability (`M15`), deadlock/retry handling, and automatic recovery of in-doubt transactions.

### 2.6 Consensus Implementation & Validation Discipline
- Reuse a **vetted, maintained Rust Raft library** wrapped behind `varta-storage`/cluster adapters; **never write a bespoke unreviewed consensus protocol**.
- Validate Raft safety, leader fencing, joint membership changes, snapshot transfer, and `FMC06` 2PC recovery using **formal/model-based verification** (`TLA+` specification + deterministic simulation/fault-injection testing) prior to code promotion.

### 2.7 Isolated Cyber Recovery Vault (Backup != Replication)
- Replicas replicate corrupted/logical deletions; replication is **not** cyber backup.
- Maintain an **isolated immutable recovery vault** (`FMC08`) using independent credentials, separate encryption keys (`SEC-06`), offline/logical isolation where required, deterministic logical recovery + PITR, periodic restore drills, and independent ledger reconciliation (`debit == credit`).

---

## 3. Tradeoffs, Latency, Capacity & Failure Assumptions

| Dimension | Architectural Tradeoff & Explicit Assumption |
|---|---|
| **Geographic Latency (RTT)** | Synchronous `3/5` commit incurs minimum `1x` WAN/metro RTT between the leader's site and the nearest quorum partner(s) (`2+1` across A–B or A–C). Metro dark-fiber (`~1–5 ms` RTT) keeps `p99 <= 20 ms` feasible; inter-regional distances (`30–80+ ms` RTT) will raise settlement p99 linearly and must be benchmarked/reported separately. Site placement and RTT budgets are owner decisions. |
| **N-1 Capacity Sizing** | Under `N-1` (full loss of Site A or Site B), Site C (`1` voter) + surviving Site B/A (`2` voters) carries **100% of offered settlement traffic**. Every voting node and inter-site link between all three site pairs MUST be provisioned for full peak load plus catch-up/snapshot rebuild bandwidth. |
| **Correlated Failures** | Fault model assumes independent site/power/network failures and distinct OS/admin credential domains across sites (`SEC-01..12`, `FMC07`). Dual simultaneous site outages, correlated root-CA/HSM compromise across all 3 sites, or asymmetric double-partition breaking every `3`-voter path intentionally halt authoritative writes cleanly rather than risking split-brain (`RPO=0` preserved). |
| **Platform Matrix** | While the core Rust engine remains portable across Linux/macOS/Windows (`P1/P2`), initial multi-site `P3-FMC` qualified deployment may declare **Linux-only** support with an explicit verified kernel/filesystem matrix; unqualified OS targets must never be advertised for FMC. |

---

## 4. Consequences & Prerequisites Before Implementation

1. Cannot begin implementation until Phase 2.5 (`S01–S12`) completes, owner approves Phase 3, `M15` (serializability), `M16` (consensus), and `FMC01–FMC02` pass.
2. Subsequent ADRs required before coding each boundary:
   - Storage durability & replicated WAL framing (`FMC04`),
   - Strict serializability & `FMC01` monetary arithmetic (`M15`/`FMC01`),
   - Replicated coordinator 2PC / cross-shard atomicity (`FMC06`),
   - HSM/KMS key-provider & dual-control operations (`FMC07`),
   - Synthetic financial benchmark methodology & hardware profile (`FMC09`).
