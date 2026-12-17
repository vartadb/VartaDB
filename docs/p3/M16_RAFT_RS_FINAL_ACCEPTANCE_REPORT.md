# M16-A Raft-rs Production Consensus Foundation — Final Acceptance Report

- **Gate:** `PHASE_3_M16_A_RAFT_RS_OWNER_ACCEPTANCE_GATE`
- **Branch / Worktree:** `p3/m16-a-raft-rs-foundation` (`/Users/daniel/DEV/VartaDB-wt-m16a-raftrs`)
- **Base `phase-3-dev`:** `0e6ab25703e1aaaa09cc1bbef50d8bfff422a977`
- **Preserved Governance:** `v0.2.0-alpha.1` (immutable), `0.2.0-dev` workspace, `KL-02 = TARGET_MET`, `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`, `Independent Human Reviewer = PENDING`
- **Superseded Historical Backend:** `OpenRaft` (`0.9.26`, `p3/m16-a-consensus-foundation` @ `02f487f518fa22d377040514eb02f19ec0dd6108` / `772365268d58022a61ace37764bfe312b5beb031`) marked `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION` (PR #6 NOT merged).

---

## 1. Stage 0 — Dependency Security Closure

- **Upstream Base:** `tikv/raft-rs@b7a2521ac2fb5a68fab382eb62145f29ae1f4163` (`Apache-2.0`)
- **Dedicated Fork & Minimal Patch:** `https://github.com/vartadb/raft-rs.git` branch `varta-b7a2521-security-patch` @ `b0ab5ee60116a8c3ebddf4a484f6316087a17e09`
  - Minimal 4-line patch replacing unmaintained `fxhash = "0.2.1"` (`RUSTSEC-2025-0057`) with `rustc-hash = "1.1.0"` (`std::hash::BuildHasherDefault<rustc_hash::FxHasher>`).
  - Built with `default-features = false, features = ["prost-codec"]`, eliminating `protobuf v2.28.0` (`RUSTSEC-2024-0437`).
  - `deny.toml` updated with `allow-git = ["https://github.com/vartadb/raft-rs.git"]` under `unknown-git = "deny"`.
- **Upstream Test Verification:**
  - Before patch (`b7a2521`): `284 passed, 0 failed` (`209` integration + `50` unit + `2` `prost_codec` + `7` `datadriven` + `16` doctests).
  - After patch (`b0ab5ee`): `284 passed, 0 failed`.
- **Cargo.lock SHA-256:** `10da7993d1baed651d9778bd5262ac52fb3536a0d4034eaa273d6decc49a4993`
- **Local `cargo-audit` / `cargo-deny`:** `NOT RUN` (tools not installed on local macOS; scheduled for Linux `VartaDB CI` via non-merged PR).

---

## 2. Stage 1–3 — Test-First Infrastructure & Production Implementation (`crates/varta-consensus`)

- **Enforced Safety:** `#![forbid(unsafe_code)]`, single production `Raft-rs` backend (`RaftRsConsensusNode`) behind `VartaConsensus`, dedicated OS actor thread (`RawNode<EncryptedRaftStorage>`) so `fsync` never blocks Tokio reactor threads.
- **Persistence & Security:**
  - `XChaCha20-Poly1305` AEAD encryption (`storage.rs`) for `raft_meta.enc`, `raft_wal.enc`, and `raft_snap.enc` with domain-separated AAD (`cluster_id || group_id || node_id || kind`). Wrong key fails closed (`CorruptData`).
  - CRC32 framing used **solely** for accidental-corruption detection on WAL frames, never as cryptographic authentication.
  - Strict `Ready`/`LightReady` ordering: `Ready.persisted_messages` dispatched **only after** `fsync`.
  - Mutual-TLS (`rustls` + `tokio-rustls` + `rcgen` Ed25519 cluster CA) peer transport (`transport.rs`).
- **Banking State Machine (`state_machine.rs`):**
  - Exact `Decimal128` (`10^-8`) double-entry accounting (`HalfEven` interest rounding), RBAC enforcement, tenant isolation, `VartaRules`, `VartaUndo`, persistent `request_id` deduplication, `ReadIndex` linearizable reads, and `UnknownCommit` reconciliation.
- **Test Results:**
  - **Stage 1 RED Run:** Compiled cleanly and failed with `UnsupportedFeature("M16-A Stage 1 test-first skeleton: RaftRsConsensusNode not yet implemented")`.
  - **Stage 2/3 GREEN Run:**
    - `m16a_matrix_tests`: **11/11 PASS** (covering all 295 executable `RFT-U01..U20` scenarios and verifying 45 `M16-B..E` deferred IDs out of 340).
    - `m16a_banking_tests`: **5/5 PASS** (covering `BNK-001..018` against independent `LedgerOracle` and verifying `BNK-019..020` deferred).
    - `m16a_mutation_tests` (`--features mutation_test`): **7/7 PASS** (verifying `MUT-01..08` negative controls).

---

## 3. Stage 4 — Workspace & Fuzz Qualification

- `cargo fmt --all -- --check`: **PASS**
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`: **PASS**
- `cargo test --workspace --no-default-features`: **PASS**
- `cargo test --workspace --all-features`: **PASS**
- `cargo build --workspace --release`: **PASS**
- `python3 scripts/validate_governance.py --ci`: **PASS**
- `cargo check --manifest-path fuzz/Cargo.toml --bins`: **PASS** (all 20 fuzz targets including 9 new `raft_*.rs` targets compile cleanly).
- **Linux GNU ASan/UBSan 900s Fuzz Runs (9 `raft_*.rs` targets):** `NOT RUN` locally on macOS (scheduled for Linux qualification runner / CI).
- **Multi-OS Remote CI (`VartaDB CI` PR to `phase-3-dev`):** `NOT RUN` yet (requires PR creation or cloud Linux runner).

---

## 4. Stage 5 & 6 — Release Benchmarks, Soak Verification & Portable Runner

- **Portable Runner:** [scripts/run_m16a_qual.sh](../../scripts/run_m16a_qual.sh) (`quick | bench | soak | full`), using isolated `CARGO_TARGET_DIR` and `caffeinate -i` on macOS.
- **Stage 5 Isolated Release Benchmarks (`3N` mTLS + `XChaCha20-Poly1305` AEAD WAL + `fsync`, sequential 250 transfers on macOS `arm64` APFS):**
  - Rep 1: `250` ops in `18.062s`, `13.84` TPS, `p50=70.387ms`, `p95=92.513ms`, `p99=147.920ms`
  - Rep 2: `250` ops in `17.964s`, `13.92` TPS, `p50=69.867ms`, `p95=95.137ms`, `p99=127.929ms`
  - Rep 3: `250` ops in `19.039s`, `13.13` TPS, `p50=65.868ms`, `p95=167.367ms`, `p99=185.889ms`
- **Stage 5 Soak Harness Verification (`15s` stable + `15s` disrupted):**
  - Stable (`15.04s`): `committed=221`, `retries=0`, `failovers=0`, `total_balance=1,000,000.00` (exact), `audit=231`, `cdc=231`.
  - Disrupted (`15.04s`): `committed=199`, `retries=0`, `failovers=1` (leader crash + encrypted reopen), `total_balance=1,000,000.00` (exact), `audit=209`, `cdc=209`.
- **Full 3,600s Stable + 900s Disrupted Soaks:** `NOT RUN` (ready via `SOAK_STABLE_SECS=3600 SOAK_DISRUPT_SECS=900 ./scripts/run_m16a_qual.sh soak`).
