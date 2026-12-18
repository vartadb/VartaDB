# ADR-0024: M16 Single-Backend Raft-rs Consensus Architecture

- **Status:** `ACCEPTED_FOR_M16_A_FOUNDATION` (Owner-approved `Raft-rs` single-backend architecture; Stage 0 supply-chain closure complete on pinned fork `vartadb/raft-rs@b0ab5ee60116a8c3ebddf4a484f6316087a17e09` from upstream `tikv/raft-rs@b7a2521ac2fb5a68fab382eb62145f29ae1f4163`)
- **Date:** 2026-12-17
- **Supersedes:** OpenRaft backend selection in `ADR-0023` (`SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`, preserved on `p3/m16-a-consensus-foundation` @ `02f487f518fa22d377040514eb02f19ec0dd6108` / code `772365268d58022a61ace37764bfe312b5beb031`)
- **Preserves:** All `ADR-0023` safety principles (`A01`–`A03`, `A06`), `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`
- **Linked Specifications:**
  - [M16_RAFT_RS_ARCHITECTURE_SPECIFICATION.md](../p3/M16_RAFT_RS_ARCHITECTURE_SPECIFICATION.md) (normative `M16-A` technical architecture, security boundaries, and `M16-B..E` exclusions)
  - [M16_RAFT_RS_ARCHITECTURE_ASSESSMENT.md](../p3/M16_RAFT_RS_ARCHITECTURE_ASSESSMENT.md) (crate/version assessment & reusable `02f487f` components)
  - [ADR-0012](0012-fmc-shared-nothing-consensus-topology.md) (FMC shared-nothing `2/2/1` consensus topology)
  - [ADR-0005](0005-encryption.md) & [ADR-0007](0007-enterprise-security-and-tenancy.md) (AEAD encryption, key hierarchy, mTLS, multi-tenancy)

---

## 1. Context & Owner Architecture Decision

Effective 2026-12-17, the Project Owner selected **`Raft-rs`** (`tikv/raft-rs`) as the **single intended production consensus engine** for VartaDB (`M16`), superseding the prior `OpenRaft` (`0.9.26`) backend choice recorded in `ADR-0023`.

- **ADR Numbering Confirmation:** `docs/adr/0001` through `docs/adr/0022` exist on `phase-3-dev`, `ADR-0023` is preserved on `p3/m16-a-consensus-foundation` (`02f487f`), and `ADR-0024` is the next sequential ADR identifier.
- **Single Production Backend Policy:** VartaDB preserves the implementation-independent `VartaConsensus` abstraction boundary for clean testing, deterministic fault injection, and architectural decoupling, **without** introducing configurable dual production consensus backends or mixed-library consensus groups.
- **Preserved Historical Evidence:** `p3/m16-a-consensus-foundation` (`02f487f` / code `77236526`, PR #6 NOT merged into `phase-3-dev`) and `p3/m16-consensus-backend-evaluation` remain preserved as historical evidence (`SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`).

---

## 2. Explicit Reconciliation with `ADR-0023`

| `ADR-0023` Element | Disposition in `ADR-0024` | Notes |
|---|---|---|
| OpenRaft (`0.9.26`) runtime & `Raft` task-per-group | `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION` | Replaced by `Raft-rs` (`RawNode<S>` + `Ready`/`LightReady` actor loop). |
| `A01`: Single authoritative commit decision & durable quorum | **PRESERVED** | `RawNode` quorum (`2/3` default, `3/5` FMC) is the sole commit authority after `fsync`. |
| `A02`: Linearizable reads & leader fencing | **PRESERVED** | `RawNode::read_index(ctx)` quorum confirmation + `applied_index >= read_index` wait; no follower/lease reads in `M16-A`. |
| `A03`: Deterministic idempotency & `UnknownCommit` reconciliation | **PRESERVED** | `request_id` deduplication table (`Applied` / `IdempotencyConflict`) + `ReadIndex` reconciliation. |
| `A06`: `#![forbid(unsafe_code)]` & fail-closed storage/transport | **PRESERVED** | Enforced across all VartaDB-owned crates; `raft` crate isolated behind `VartaConsensus`. |
| Release & governance baselines | **PRESERVED** | `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`. |

---

## 3. Core Architectural Contracts (Adapted for `Raft-rs`)

1. **Quorum & Topology:** Default 3 voting nodes per consensus group; 5-voter (`2/2/1`) enterprise profile separately qualified (`ADR-0012`). Shared-nothing local encrypted storage per voter; no shared SAN.
2. **Synchronous `RawNode` / `Ready` / `LightReady` Persistence Ordering:**
   - Persist `Ready::entries()` and `Ready::hs()` (term/vote/commit) with `fsync` **before** calling `RawNode::advance(ready)`.
   - When `Ready::snapshot()` is non-empty, persist and atomically install the snapshot (`temp -> fsync -> rename`) before persisting post-snapshot `entries()` and `HardState`.
   - Never apply entries to the durable state machine until committed; persist `applied_index` sequentially after application and invoke `RawNode::advance_apply()`.
   - Zero speculative or uncommitted mutations exposed as committed.
3. **Linearizable Reads (`ReadIndex`):** All strongly consistent reads go through `Raft-rs` `read_index(ctx)` quorum confirmation and wait until `applied_index >= read_state.index` before reading state.
4. **Fencing, Idempotency & Crash Recovery:** Re-use `HlcClock`, `DiskFaultController`, `ConsensusBudgets`, `ConsensusCommand`, `ApplyOutcome`, and `ReconciliationStatus` (`UnknownCommit` reconciliation via `ReadIndex` + dedup table).
5. **Security Boundaries:** mTLS node identity (`rustls` + `WebPkiClientVerifier`), `cluster_id`/`group_id`/`epoch` verification, `XChaCha20-Poly1305` AEAD at-rest encryption with AAD-bound headers, explicit distinction that **CRC32 is accidental-corruption detection ONLY and NOT cryptographic authentication**, bounded protobuf/frame decoding before `RawNode::step()`, and tenant isolation at the command/apply boundary.
6. **Distributed Isolation (`M16-A` vs `M16-B..E` Boundary):** `M16-A` is strictly scoped to the single-group consensus foundation. Multi-Raft orchestration (`M16-B`), cross-shard SQL transactions / `2PC` (`M16-C`), distributed SSI (`M16-D`), distributed `TD02` VartaRules / `TD03` VartaUndo (`M16-E`), automatic rebalancing, and branch merging remain excluded from `M16-A` and separately gated.
7. **Memory Safety:** `#![forbid(unsafe_code)]` remains enforced across all VartaDB-owned crates; Tokio reactor threads are never blocked on `fsync` (`spawn_blocking` isolation).

---

## 4. Consequences & Prerequisites Before Implementation

1. **Pinned Upstream & Security-Patched Fork:** Upstream `tikv/raft-rs@b7a2521ac2fb5a68fab382eb62145f29ae1f4163` with `default-features = false, features = ["prost-codec"]` (`protobuf` v2 `RUSTSEC-2024-0437` absent) plus minimal 4-line `fxhash -> rustc-hash 1.1.0` (`RUSTSEC-2025-0057`) patch on `vartadb/raft-rs@b0ab5ee60116a8c3ebddf4a484f6316087a17e09`.
2. **Supply-Chain & Test-Matrix Gates:** `cargo-deny` / `cargo-audit` executed on Linux CI; `M16-A` test-first harness (`295` `RFT-*`, `BNK-001..018`, `MUT-01..08`, 9 fuzz targets) executed before production implementation.
3. **Human Review:** `Independent Human Reviewer = PENDING` remains in force until an independent reviewer signs off on the `M16-A` architecture and qualification package.
