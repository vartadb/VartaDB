# ADR-0024: M16 Single-Backend Raft-rs Consensus Architecture

- **Status:** `PROPOSED` (Architecture Reconciliation Checkpoint — no production Raft-rs adapter implemented yet)
- **Date:** 2026-12-17
- **Supersedes:** OpenRaft backend selection in `ADR-0023` (`SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`, preserved on `p3/m16-a-consensus-foundation` @ `02f487f518fa22d377040514eb02f19ec0dd6108` / code `772365268d58022a61ace37764bfe312b5beb031`)
- **Preserves:** All `ADR-0023` safety principles (`A01`–`A03`, `A06`), `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`

---

## 1. Context & Owner Architecture Decision

Effective 2026-12-17, the Project Owner selected **`Raft-rs`** (`tikv/raft-rs`) as the **single intended production consensus engine** for VartaDB (`M16`), superseding the prior `OpenRaft` (`0.9.26`) selection.

- **Single Production Backend Policy:** VartaDB will preserve the implementation-independent `VartaConsensus` abstraction boundary for clean testing and architectural decoupling, **without** introducing configurable dual production consensus backends or mixed-library consensus groups.
- **Preserved Historical Evidence:** `p3/m16-a-consensus-foundation` (`02f487f` / code `77236526`, PR #6 NOT merged into `phase-3-dev`) and `p3/m16-consensus-backend-evaluation` remain preserved as historical evidence (`SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`).

---

## 2. Core Architectural Contracts (Preserved from `ADR-0023` + Adapted for `Raft-rs`)

1. **Quorum & Topology:** Default 3 voting nodes per consensus group; 5-voter (`2/2/1`) enterprise profile separately qualified. No automatic shard rebalancing, branch merging, or follower/lease reads in `M16-A`.
2. **Synchronous `RawNode` / `Ready` / `LightReady` Persistence Ordering:**
   - Persist `Ready::entries()` and `Ready::hs()` (term/vote/commit) with `fsync` **before** calling `RawNode::advance(ready)`.
   - Never apply entries to the durable state machine until committed; persist `applied_index` sequentially after application and invoke `advance_apply()`.
   - Zero speculative or uncommitted mutations exposed as committed.
3. **Linearizable Reads (`ReadIndex`):** All strongly consistent reads go through `Raft-rs` `read_index(ctx)` quorum confirmation and wait until `applied_index >= read_index` before reading state.
4. **Fencing, Idempotency & Crash Recovery:** Re-use `HlcClock`, `DiskFaultController`, `ConsensusBudgets`, `ConsensusCommand`, `ApplyOutcome`, and `ReconciliationStatus` (`UnknownCommit` reconciliation via `ReadIndex` + dedup table).
5. **Distributed Isolation (`M16-B..E` Boundary):** Local SSI (`M15`) + HLC + `2PC` over `Raft-rs` does **not** automatically yield global serializability; cross-shard `M15` SSI, `TD02` VartaRules, and `TD03` VartaUndo remain separately gated in `M16-B..E`.
6. **Memory Safety:** `#![forbid(unsafe_code)]` remains enforced across all VartaDB-owned crates.
