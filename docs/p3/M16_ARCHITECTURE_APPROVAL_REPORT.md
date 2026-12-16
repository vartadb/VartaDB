# M16 Architecture Approval Report (`ADR-0023`)

- **Date:** 2026-12-16
- **Branch:** `p3/m16-a-architecture-spike` (documentation + isolated non-production spike in `tools/m16_consensus_spike/`; zero `crates/`, workspace `Cargo.*`, or `fuzz/` edits)
- **Baseline:** `0e6ab25703e1aaaa09cc1bbef50d8bfff422a977`, workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`
- **Preserved Invariants:** `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`, zero `FMC01–10` certification claims.
- **Mode:** `ARCHITECTURE_HARDENING_AND_SPIKE` (`STOP` at **`PHASE_3_M16_A_IMPLEMENTATION_APPROVAL_GATE`**)

---

## 1. Deliverables Inventory

| # | Deliverable | Path | Status |
|---|---|---|---|
| 1 | Hardened M16 Architecture ADR (`ADR-0023`) | [0023-m16-distributed-database.md](../adr/0023-m16-distributed-database.md) | `PROPOSED` |
| 2 | M16 Architecture & Approval Package | [M16_ARCHITECTURE_PACKAGE.md](M16_ARCHITECTURE_PACKAGE.md) | `PROPOSED` |
| 3 | M16 Consensus Dependency Assessment (`A04`) | [M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md](M16_CONSENSUS_DEPENDENCY_ASSESSMENT.md) | `COMPLETE` |
| 4 | TLA+ Spec & Isolated 3-Voter Consensus Spike (`A05`) | `tools/m16_consensus_spike/` + [m16_a0_spike.log](../benchmarks/m16_a0_spike.log) | `VERIFIED` |
| 5 | M16-A0 Architecture Hardening Report (`A07`) | [M16_A0_ARCHITECTURE_HARDENING_REPORT.md](M16_A0_ARCHITECTURE_HARDENING_REPORT.md) | `COMPLETE` |
| 6 | M16 Architecture Approval Report (this file) | [M16_ARCHITECTURE_APPROVAL_REPORT.md](M16_ARCHITECTURE_APPROVAL_REPORT.md) | `COMPLETE` |

---

## 2. Architecture & Hardening Summary

1. **Consensus & Topology (`ADR-0012` Aligned):** Default **3-voter** consensus groups (`2/3` `fsync` quorum) with **5-voter `2/2/1`** separately qualified in `M16-E`; shared-nothing encrypted storage; dedicated `MetaGroup`; no auto shard rebalancing or cross-shard branch merging initially.
2. **Pinned Dependency (`A04`):** `openraft` (`0.9.x`) pinned for `varta-cluster` (`#![forbid(unsafe_code)]`), `tikv/raft` (`0.7.x`) fallback only, `async-raft` rejected.
3. **Single Authoritative Commit (`A02`) & `ReadIndex`-Only Reads:** Leader WAL `fsync` -> majority `AppendEntries` `fsync` -> sequential apply + durable `applied_index` -> client ack; `ReadIndex` only (no lease/follower reads); explicit `UnknownCommit` and atomic snapshot install.
4. **Serializability Boundary (`A03`):** Single-shard `M15` SSI (`M16-C`) explicitly separated from cross-shard `2PC + Raft` + distributed SSI (`M16-D`) with fail-closed `Prepared` participant durability.
5. **Numeric Budgets (`A06`):** Bounded queues, in-flight bytes/proposals, snapshot bandwidth/concurrency, HLC skew (`250 ms` / `500 ms` fail-closed), 2PC pending txns, and `Busy` backpressure.

---

## 3. Unresolved Owner Decisions (`PHASE_3_M16_A_IMPLEMENTATION_APPROVAL_GATE`)

1. **Approve `ADR-0023` & `M16_ARCHITECTURE_PACKAGE.md`**.
2. **Approve Pinned `openraft` (`0.9.x`) Dependency** (subject to `cargo audit` / `cargo deny check` when added to `varta-cluster` in `M16-A`).
3. **Confirm Default 3-Voter Quorum & Numeric Budgets (`A06`)**.
4. **Authorize `M16-A` Implementation Start** (isolated in `crates/varta-cluster`).
