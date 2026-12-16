# M16 Raft-rs Architecture Assessment & Reconciliation Checkpoint

- **Branch / Worktree:** `p3/m16-a-raft-rs-foundation` (`/Users/daniel/DEV/VartaDB-wt-m16a-raftrs`, forked from `phase-3-dev` `0e6ab25703e1aaaa09cc1bbef50d8bfff422a977`)
- **Status:** `ARCHITECTURE_RECONCILIATION_CHECKPOINT` (no production `Raft-rs` adapter implemented yet; awaiting detailed Raft-rs test-first master prompt)

---

## 1. Dependency & Version Assessment (`raft-rs`)

| Dimension | Finding | Action Required Before Production Adoption |
|---|---|---|
| Published crate (`crates.io`) | `raft = "0.7.0"` (released March 2023) | Pin exact version (`=0.7.0`) or evaluate pinned `tikv/raft-rs` git revision |
| TiKV upstream divergence | `tikv/tikv` patches `raft` & `raft-proto` via `[patch.crates-io]` against `tikv/raft-rs` `master` | Decide crates.io `0.7.0` vs pinned `tikv/raft-rs` commit SHA in `M16-A` test-first prompt |
| Codec & build deps | Default uses `protobuf` v2; `prost-codec` feature uses `prost 0.11`; `fxhash` transitive dep | Run `cargo-deny` & `cargo-audit` against `deny.toml` (document any advisory exceptions) |
| Execution model | Synchronous state machine (`RawNode<S>` + `Storage` trait), runtime-agnostic | Drive via bounded async actor/task + `spawn_blocking` for `fsync` storage |
| VartaDB safety boundary | `#![forbid(unsafe_code)]` on all VartaDB-owned crates | Enforced in `crates/varta-consensus`; `raft` crate isolated behind `VartaConsensus` |

---

## 2. Reusable Components from `p3/m16-a-consensus-foundation` (`02f487f` / `77236526`)

All backend-agnostic consensus infrastructure implemented and verified on `02f487f` is directly reusable for `Raft-rs`:
1. **`HlcClock` & 7 HLC unit tests (`crates/varta-consensus/src/hlc.rs`):** Monotonicity, rollback resistance, remote timestamp, skew rejection, restart persistence, counter overflow, invalid timestamp rejection.
2. **`DiskFaultController` & storage contract tests:** Write/sync fault injection, torn WAL/CRC corruption handling, fail-closed disk-full behavior.
3. **`ConsensusBudgets` & backpressure model:** Bounded in-flight proposals/bytes, queue limits, election/heartbeat timing, HLC skew bounds.
4. **Command & Idempotency Types:** `ConsensusCommand`, `CommandOp`, `ConsensusResponse`, `ApplyOutcome` (`Applied` / `IdempotencyConflict`), `ReconciliationStatus` (`UnknownCommit`).
5. **15-Scenario Fault-Injection Matrix & Banking Integrity Suite (`CBE-04`, `CBE-06`):** Reusable 100% through the `VartaConsensus` trait.
6. **Formal Model (`tools/m16_consensus_spike/`):** 250,000-state explicit-state model checker + `M16Consensus.tla`.

---

## 3. Impact on Existing Roadmap (`M16-A..E`)

- **`M16-A`:** Re-targeted to single-backend `Raft-rs` test-first implementation (`VartaConsensus` + `RawNode`/`Ready`/`LightReady` adapter + durable WAL/snapshot storage). No dual production backends.
- **`M16-B` (Multi-Raft / Replication):** Reconciled to drive multiple `RawNode` groups over shared network/storage workers (`tikv/raft-rs` multi-group `Ready` batching pattern) instead of OpenRaft `Raft` task-per-group.
- **`M16-C..E` (`2PC`, Distributed SSI/VartaRules/VartaUndo):** Unchanged governance boundary; remains gated until `M16-A` and `M16-B` pass qualification.
- **Unrelated Tracks:** `EP03-B` (`fbb4ed6` / code `9b6afdd`, PR #5), `EP03-C` (`acd7cdc`), and Distributed Qual Prep (`5489b58`) continue independently without interruption.
