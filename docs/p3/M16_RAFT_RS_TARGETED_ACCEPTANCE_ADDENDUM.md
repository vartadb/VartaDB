# M16-A Targeted Acceptance Closure Addendum (`0ae07a9e46ff0bf3d5704e37cf09e54763e3d100`)

- **Production Engine Frozen Baseline:** `6886159ee622fa6974544c4de00f1b90e231cbca`
- **Final Candidate (with Track A3 test-only addition):** `0ae07a9e46ff0bf3d5704e37cf09e54763e3d100` (`git diff 6886159..0ae07a9` touches ONLY `crates/varta-consensus/tests/m16a_transport_backpressure_tests.rs`).

## A1. Remaining Adversarial Review Findings (Full Risk Assessment)

1. **`RR-M16A-ADV-01` (`raft_wal.enc` unbounded disk growth — Severity: HIGH, Non-Blocking for M16-A Static 3N/5N Profile):**
   - *Requirement & Failure Mechanism:* `EncryptedRaftStorage::compact()` (`storage.rs:467`) prunes in-memory `BTreeMap` entries only; `raft_wal.enc` on disk is append-only and replayed in full on `open()`.
   - *Impact:* Bounded in `M16-A` short-lived/soak workloads (verified `<= 398 MB` RSS and clean reopen after 3,600s soak), but causes O(N) disk growth and restart replay latency over multi-day production uptime.
   - *Mitigation & Disposition:* Tracked as mandatory `M16-B` WAL segment rotation & rewrite compaction requirement; does **not** weaken `M16-A` crash-safety or RPO=0 invariants.
2. **`RR-M16A-ADV-02` (`BankingStateMachine::applied_ops` unbounded growth — Severity: HIGH, Non-Blocking for M16-A):**
   - *Requirement & Failure Mechanism:* `applied_ops` (`state_machine.rs`) retains all historical ops for `VartaUndo` lookup and is JSON-serialized in `raft_meta.enc`/`raft_snap.enc`.
   - *Impact:* Contributes to O(N) `sm_apply_us` (~40% of single-client write latency in Track G) and state growth over long runs.
   - *Mitigation & Disposition:* Tracked for `M16-B` retention-window pruning aligned with `dedup` (`evicted_before_hlc_ms`).
3. **`RR-M16A-ADV-03` (Static `peer_txs` on dynamic `ConfChange` & unenforced `max_in_flight_bytes` — Severity: HIGH, Non-Blocking for M16-A Static 3N/5N):**
   - *Requirement & Failure Mechanism:* `transport.rs` builds `peer_txs` once from `config.peer_addrs` at startup; `node.rs` enforces `max_in_flight_proposals` (1024) and `max_command_bytes` (64 KiB, implicitly bounding total <= 64 MiB) rather than exact 16 MiB `max_in_flight_bytes`.
   - *Mitigation & Disposition:* M16-A production scope is static 3N/5N voters with preconfigured `peer_addrs`; dynamic `ConfChange` peer registration & byte-accurate accounting are scheduled for `M16-B`.

## A2. Scenario Evidence Reconciliation (`321 / 47 / 2`)

- **`321 PASS_EXECUTED` (100% of applicable mandatory M16-A scope):** `295 RFT + 18 BNK + 8 MUT`, each individually traced in `M16_RAFT_RS_PER_SCENARIO_MANIFEST.json` and `M16_RAFT_RS_SCENARIO_COVERAGE_CLOSURE.json`.
- **`47 DEFERRED_BY_APPROVED_SCOPE`:** `45 RFT` (`DEFERRED_M16_BE_IDS`) + `2 BNK` (`BNK-019`, `BNK-020` Multi-Raft/cross-shard), explicitly deferred to `M16-B..E`.
- **`2 REGISTRY_ONLY` (`REGISTRY-RFT-340`, `REGISTRY-BNK-20`):** Meta-accounting tests (`rft_registry_340_ids_295_executable_45_deferred`, `bnk_registry_20_scenarios_18_executable_2_deferred`) that verify `BTreeSet` cardinality and disjointness of the scenario ID registries; they are structural manifest invariants, **outside** runtime behavioral qualification scope.
- **Bounded BFS Model Checking (`RFT-U03-15` — `safety_rft_u03_15_bounded_bfs_election_safety_250k`):**
  - *Bounds:* 3 nodes, `max_term = 16`, `target_states = 250,000` reachable states (`roles` Follower/Candidate/Leader, `terms`, `voted_for`, `isolated` partition bitmask).
  - *Scope Disclaimer:* Bounded BFS verifies `ElectionSafety` (`<= 1` leader per term) across `>= 250,000` reachable abstract states; it is **NOT** unrestricted formal verification or an unbounded TLA+ proof of `tikv/raft-rs` internals.

## A3. Transport Backpressure Qualification

- **Executed Test:** `crates/varta-consensus/tests/m16a_transport_backpressure_tests.rs::a3_transport_backpressure_saturation_isolation_and_snapshot_recovery` (**PASS**, `9.62s` on `0ae07a9e46`).
- **Verified Behaviors:** Blackhole slow-peer TLS handshake timeout (`500ms`) + per-peer bounded `mpsc(256)` queue saturation (`try_send` drop) while 2/3 live quorum commits `120` writes, triggers snapshot compaction (`snapshot_index >= 40`), reconnects node 3 for snapshot transfer catch-up, and restores quorum after shutting down another voter.
- **Windows Stability:** Preserved `Windows Election 30x Stability (bnk_007_008_018)` **30/30 PASS** in Run `50076878189` (`6886159ee6`).

## A4. Current Candidate Fuzzing (`0ae07a9e46`)

- **Dispatched Run:** `50176984119` (`qualify-fuzz.yml`, `only_raft_rs_targets: true`, `seconds_per_target: 900`, `ref=0ae07a9e46ff0bf3d5704e37cf09e54763e3d100`) — **IN_PROGRESS** (all 9 `raft_*` targets on Linux GNU ASan).
- **Historical Equivalence:** Run `50028101291` (`9/9` `raft_*` targets, `901s` each, `1,216,763,903` runs, 0 crashes) on `fc91351`; `codec.rs` & `fuzz/` unchanged.
- **UBSan:** `NOT_RUN` (unsupported by `cargo-fuzz`); complementary controls: `#![forbid(unsafe_code)]`, `overflow-checks`, `checked_*` arithmetic.

## A5. macOS Qualification & Native-Runner Equivalence Request

- **Remote Hosted `macos-latest` CI:** Repeatedly `CANCELLED` by GitHub Actions runner/queue limits in Runs `50028107877` and `50076878189` (status strictly preserved as `CANCELLED`, never reclassified as `PASS`).
- **Formal Native-Runner Equivalence Request:** Submitted for Owner approval based on native `aarch64-apple-darwin` (`rustc 1.100.1`) execution of `40/40` `varta-consensus` tests + `a3_transport_backpressure` (`PASS`), `cargo fmt --check`, `cargo clippy -- -D warnings`, `validate_governance.py --ci`, 3x 900s disrupted soaks (`PASS`), and 3,600s stable soak (`PASS`).

## A6–A7. Human Review & Change Impact

- **`Independent Human Reviewer`:** **`PENDING`** (AI adversarial review does not satisfy human review).
- **Gate:** Stopped at **`PHASE_3_M16_A_RAFT_RS_OWNER_ACCEPTANCE_GATE`**.
