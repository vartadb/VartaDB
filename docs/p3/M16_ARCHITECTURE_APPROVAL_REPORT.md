# M16 Architecture Approval Report (`ADR-0023`)

- **Date:** 2026-12-16
- **Branch:** `p3/arch-m16-ep03b-prep` (documentation-only; zero `crates/`, `Cargo.*`, or `fuzz/` edits)
- **Baseline:** `phase-3-dev` (`bfd62972d784ce280a625a9e2dda6aa39cf15d2c`), workspace `0.2.0-dev`, immutable `v0.2.0-alpha.1`
- **Preserved Invariants:** `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`, zero `FMC01–10` certification claims.
- **Mode:** `ARCHITECTURE_PREPARATION_ONLY` (`STOP` at **`M16_ARCHITECTURE_APPROVAL_GATE`**)

---

## 1. Deliverables Inventory

| # | Deliverable | Path | Status |
|---|---|---|---|
| 1 | Proposed M16 Architecture ADR (`ADR-0023`) | [0023-m16-distributed-database.md](../adr/0023-m16-distributed-database.md) | `PROPOSED` |
| 2 | M16 Architecture & Approval Package | [M16_ARCHITECTURE_PACKAGE.md](M16_ARCHITECTURE_PACKAGE.md) | `PROPOSED` |
| 3 | M16 Architecture Approval Report (this file) | [M16_ARCHITECTURE_APPROVAL_REPORT.md](M16_ARCHITECTURE_APPROVAL_REPORT.md) | `COMPLETE` |

---

## 2. Architecture & Risk Summary

1. **Consensus & Sharding (`ADR-0012` Aligned):** Shared-nothing `ShardGroup`s + `MetaGroup` (eliminating catalog/routing SPOF) backed by a vetted Rust Raft adapter (`#![forbid(unsafe_code)]`), `(term, leader_epoch)` fencing, fail-closed quorum loss, and encrypted `DiskJournal` + `AeadCipher` WAL/snapshot replication.
2. **Serializability Boundary:** Explicitly states that single-node `M15` SSI does **not** provide distributed strict serializability on its own. Single-shard strict serializability (`M16-C`) relies on fenced `ReadIndex` + local `SsiTracker`; cross-shard strict serializability (`M16-D`) requires `2PC + Raft` replicated coordinator logs + retained `SIREAD` locks across `Prepared` state + `HLC` ordering.
3. **Parallel Execution Risk:** `M16-A`/`M16-B` should isolate Raft adapter logic in a dedicated `varta-cluster` crate to avoid colliding with `EP03-B` (`crates/varta-script`) or `EP03-C` (`varta-core` adapters).

---

## 3. Unresolved Owner Decisions (`M16_ARCHITECTURE_APPROVAL_GATE`)

1. **Approve `ADR-0023` & `M16_ARCHITECTURE_PACKAGE.md`**.
2. **Approve Vetted Rust Raft Crate** (audit license, advisories, MSRV, zero-`unsafe` boundary).
3. **Confirm Default Quorum & Clock Budgets** (`3`-voter vs `2/2/1` `5`-voter, `max_clock_skew_ms`, `prepare_timeout_ms`).
4. **Authorize `M16-A` Start** (and priority relative to `EP03-B`/`EP03-C`).
