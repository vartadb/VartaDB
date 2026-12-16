# M16 Consensus Dependency Assessment (`A04`)

- **Status:** `PROPOSED` (Architecture Hardening Spike — no production dependency added to workspace `Cargo.toml`)
- **Date:** 2026-12-16
- **Milestone:** `M16` (`P3C` Distributed Consensus & Sharding)
- **Toolchain Baseline:** `rustc 1.100.1 (20ddd0171 2026-11-25)`
- **Governing ADR:** [ADR-0023](../adr/0023-m16-distributed-database.md)

---

## 1. Purpose & Scope

Per `ADR-0012 §2.6` and `ADR-0023 §2 D2`, VartaDB must wrap a **vetted, maintained Rust Raft library** behind a `varta-cluster` adapter (`#![forbid(unsafe_code)]`) rather than implementing a bespoke unreviewed consensus protocol. This document evaluates the three primary Rust Raft candidates across 10 mandatory engineering, security, and operational dimensions and pins the recommended dependency for owner approval at `PHASE_3_M16_A_IMPLEMENTATION_APPROVAL_GATE`.

**Candidates Evaluated:**
1. **`openraft` (`0.9.x`)** — Async-first Rust Raft consensus framework (actively maintained successor to `async-raft`).
2. **`raft` (`tikv/raft` / `raft-rs` `0.7.x`)** — Synchronous state-machine Raft library extracted from TiKV (derived from `etcd/raft`).
3. **`async-raft` (`0.6.x`)** — Early async Rust Raft library (now archived/superseded by `openraft`).

---

## 2. Ten-Dimension Comparison Matrix

| # | Dimension | `openraft` (`0.9.x`) | `raft` / `tikv/raft` (`0.7.x`) | `async-raft` (`0.6.x`) |
|---|---|---|---|---|
| **1** | **Safety & Algorithm** | Full Raft + PreVote + CheckQuorum + Joint Consensus (`C_old,new`) + `ReadIndex` / linearizable read barrier + log/snapshot replication + batching. | Full Raft (`etcd/raft` lineage) + PreVote + CheckQuorum + Joint Consensus + `ReadIndex` + leadership transfer. | Basic Raft + dynamic membership; lacks modern `ReadIndex` hardening and PreVote edge-case fixes present in `openraft`. |
| **2** | **Rust `1.100.1` Compatibility** | Pure Rust, standard `tokio` async runtime support, clean compilation on modern Rust toolchains (`1.75+` / `1.100.1`). | Compiles on modern Rust, but uses synchronous `RawNode` tick/step loop + `protobuf` (`prost`/`protobuf` v2) message structs. | Outdated dependency pins (`tokio` 0.2/1.x transition era, legacy `async-trait`); high risk of bitrot on `1.100.1`. |
| **3** | **Storage Integration** | Clean `RaftStorage` / `RaftLogStorage` + `RaftStateMachine` v2 trait split; maps directly to VartaDB `DiskJournal` (WAL) + `VDBS` + durable `applied_index`. | `Storage` trait is synchronous; requires wrapping `DiskJournal` + `tokio` channels/actors manually to avoid blocking reactor threads. | Monolithic `RaftStorage` trait mixing log and state machine; harder to separate WAL `fsync` from `VDBS` apply. |
| **4** | **Membership Changes** | Built-in **joint consensus** (`change_membership` with `C_old,new` two-phase commit) + learner/non-voter promotion. | Built-in joint consensus (`ConfChangeV2`) + learner roles. | Single-step / older joint config with known edge-case limitations fixed in `openraft`. |
| **5** | **Snapshots** | Streaming/chunked snapshot traits (`RaftSnapshotBuilder`, `install_snapshot`) with explicit `SnapshotMeta` (`last_log_id`, `last_membership`); easy to wrap `AeadCipher` chunks + atomic staging. | Raw `Snapshot` byte/metadata struct; streaming chunking must be built entirely by the application/transport layer. | Basic snapshot streaming; lacks v2 `RaftSnapshotBuilder` separation and atomic install guards. |
| **6** | **License** | `MIT OR Apache-2.0` (compatible with VartaDB). | `Apache-2.0` (compatible with VartaDB). | `MIT OR Apache-2.0`. |
| **7** | **Dependency & Security Audit** | Pure Rust core; no C/C++ FFI; `#![forbid(unsafe_code)]` in `varta-cluster` wrapper is clean; small dependency tree (`tokio`, `serde`, `tracing`). | Pulls in `protobuf` / `slog` / `fxhash` / `rand` legacy ecosystem; requires `prost`/`protobuf` codegen maintenance. | Stale transitive dependencies with unpatched ecosystem churn. |
| **8** | **Maintenance Risk** | **Low:** Actively maintained (`databend`/`openraft`), frequent releases, responsive issue tracker, clear 0.9/0.10 roadmap. | **Medium:** Maintained primarily for TiKV's internal needs; crates.io `0.7.0` release cadence is slow. | **Critical (Eliminated):** Effectively unmaintained/superseded by `openraft`. |
| **9** | **Resource Consumption** | Bounded internal replication pipelines, configurable `max_payload_entries`, `snapshot_policy`, `heartbeat_interval`, and async backpressure. | Very low per-node overhead (`RawNode` is allocation-lean), but requires careful custom actor/queue bounding in the wrapper. | Unbounded or poorly bounded channel assumptions in older versions. |
| **10** | **Test & Fault-Injection Support** | First-class in-memory `RaftNetwork` / `RaftStorage` test harnesses; supports deterministic network/partition/crash simulation. | Proven `RawNode` deterministic step testing (used in TiKV's simulation suite), but requires building the entire async runtime/RPC harness. | Minimal fault-injection tooling; legacy test suite. |

---

## 3. Pinned Recommendation & Rejection Rationale

### Pinned Candidate: `openraft` (`0.9.x`)

**Rationale:**
1. **Native Async & Tokio Alignment:** VartaDB's server and `varta-storage` `GroupCommitter` are built on `tokio`. `openraft` (`0.9.x`) integrates natively with `tokio` without bridging a synchronous `RawNode` tick loop or risking Tokio reactor blocking.
2. **Clean `RaftLogStorage` / `RaftStateMachine` Split (`A02` Alignment):** `openraft` 0.9 separates log persistence (`RaftLogStorage`) from state-machine application (`RaftStateMachine`), directly enforcing `ADR-0023`'s single authoritative commit pipeline (WAL `fsync` -> quorum commit -> idempotent state-machine apply + durable `applied_index` -> client ack).
3. **Zero Protobuf Codegen Overhead:** Unlike `tikv/raft` `0.7.x`, `openraft` uses standard Rust traits and `serde`-serializable types, keeping `varta-cluster` clean, `#![forbid(unsafe_code)]`, and free of `protoc` build-script friction across Linux/macOS/Windows.
4. **Joint Consensus & `ReadIndex` Built-In:** Provides production-grade joint consensus (`C_old,new`), learner staging, and linearizable `ensure_linearizable` (`ReadIndex`) barriers out of the box.

### Rejected Candidates:
- **`async-raft` (`0.6.x`):** **REJECTED** — Unmaintained/superseded by `openraft`; stale transitive dependencies and missing `ReadIndex`/joint-consensus hardening.
- **`raft` (`tikv/raft` `0.7.x`):** **FALLBACK ONLY** — Algorithmically sound, but slower crates.io maintenance cadence, synchronous `RawNode` integration friction with `tokio`, and `protobuf` ecosystem coupling make it secondary to `openraft` `0.9.x`.

---

## 4. Integration Guardrails (Before Adding to `Cargo.toml`)

1. **Isolated Crate:** Wrap `openraft` exclusively inside a dedicated `crates/varta-cluster` crate (`#![forbid(unsafe_code)]`) behind internal VartaDB traits (`ConsensusGroup`, `ReplicatedLog`, `StateMachineApplier`).
2. **Audit Gate:** Before `M16-A` adds `openraft` to workspace `Cargo.toml`, run `cargo audit` and `cargo deny check` on the pinned exact `0.9.x` version.
3. **No Lease/Follower Reads:** Configure `openraft` to use `ReadIndex` (`ensure_linearizable`) for all authoritative reads; disable/forbid leader-lease reads without `ReadIndex` quorum confirmation.
4. **No Auto Rebalancing / Branch Merge:** Disable automatic shard splitting/rebalancing in `M16-A..C`; membership changes require explicit operator/control-plane joint-consensus commands.
