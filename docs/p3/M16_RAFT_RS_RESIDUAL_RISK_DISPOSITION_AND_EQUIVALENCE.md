# M16-A Residual Risk Disposition & macOS Equivalence Package (`0ae07a9e46`)

- **M16-A Final Candidate SHA:** `0ae07a9e46ff0bf3d5704e37cf09e54763e3d100`
- **Production Engine Frozen Baseline:** `6886159ee622fa6974544c4de00f1b90e231cbca` (`git diff 6886159..0ae07a9` is test-only)
- **Independent Human Reviewer:** `PENDING`

---

## 1. Detailed Residual Risk Disposition (`RR-M16A-ADV-01` .. `03`)

### `RR-M16A-ADV-01` — `raft_wal.enc` Disk Compaction
- **Severity:** **HIGH** (Non-Blocking for M16-A Static 3N/5N Development Qualification; Mandatory for `M16-B` Production Promotion)
- **Failure Mechanism:** `EncryptedRaftStorage::compact()` (`crates/varta-consensus/src/storage.rs:467`) prunes entries from the in-memory `BTreeMap` only; `raft_wal.enc` on disk remains append-only and is replayed in full during `EncryptedRaftStorage::open()`.
- **Resource Growth:** Linear O(total committed + uncommitted entries over node lifetime) on disk and O(N) replay memory/CPU on restart.
- **Supported Operational Envelope (M16-A):** Static 3N/5N voters, bounded development/soak lifetimes (`<= 3,600s`, verified `<= 398 MB` RSS, clean reopen).
- **Safety Implications:** None (RPO=0, AEAD integrity, suffix truncation, and torn-tail truncation remain intact).
- **Availability Implications:** Prolonged multi-day uptime without restart/rotation increases `open()` restart recovery duration linearly.
- **Monitoring Requirements:** Track `raft_wal.enc` file size on disk, `wal_fsync_count`, and node reopen duration.
- **Recovery Behavior:** Deterministic replay + suffix truncation + torn-tail truncation; fails closed on AEAD corruption.
- **M16-B Remediation Requirement:** Implement segmented WAL rotation + rewrite/purge of segments strictly below `snapshot_index` (`ADR-0025`).

### `RR-M16A-ADV-02` — `BankingStateMachine::applied_ops` Bounding
- **Severity:** **HIGH** (Non-Blocking for M16-A; Mandatory for `M16-B`)
- **Failure Mechanism:** `BankingStateMachine::applied_ops` (`crates/varta-consensus/src/state_machine.rs`) retains all historical `CommandOp` entries for `VartaUndo` lookup and is JSON-serialized inside `raft_meta.enc` and `raft_snap.enc` on every applied batch.
- **Resource Growth:** Linear O(total committed unique operations) in RAM and `raft_meta.enc` size; directly drives `sm_apply_us` (~40% of single-client write p50 latency in Track G).
- **Supported Operational Envelope (M16-A):** Bounded workloads up to `<= 100,000` `max_dedup_entries` / M16-A soak scale (`8,558–11,987` unique txns).
- **Safety Implications:** None on correctness or conservation; `VartaUndo` remains exact within the retained set.
- **Availability Implications:** Gradual write-latency degradation as `applied_ops` grows (`O(N)` JSON serialization per batch).
- **Monitoring Requirements:** Monitor `sm_apply_us`, `raft_meta.enc` byte size, and process RSS.
- **Recovery Behavior:** Full deterministic reload via `BankingStateMachine::from_bytes()`.
- **M16-B Remediation Requirement:** Align `applied_ops` retention window with `dedup` (`max_dedup_entries` + `evicted_before_hlc_ms`) and decouple incremental `applied_index` persistence from full-SM snapshots.

### `RR-M16A-ADV-03` — Static `peer_txs` on Dynamic `ConfChange` & Exact `max_in_flight_bytes`
- **Severity:** **HIGH** (Non-Blocking for M16-A Static 3N/5N; Mandatory for `M16-B`)
- **Failure Mechanism:** `transport.rs` creates per-peer outbound `mpsc(256)` workers once at startup from `config.peer_addrs`; `node.rs` enforces `max_in_flight_proposals` (`1024`) and `max_command_bytes` (`64 KiB`) rather than exact `max_in_flight_bytes` (`16 MiB`).
- **Resource Growth:** Bounded implicitly to `1024 * 64 KiB = 64 MiB` max queued proposal payload.
- **Supported Operational Envelope (M16-A):** Static 3N/5N clusters with preconfigured `peer_addrs` (all `ConfChange` membership tests use peers present in initial `peer_addrs`).
- **Safety Implications:** None on static 3N/5N clusters; newly added dynamic nodes outside `peer_addrs` cannot receive outbound Raft RPCs until registered.
- **Availability Implications:** Dynamic scale-out beyond startup `peer_addrs` requires transport peer-map reload/dynamic channel registration.
- **Monitoring Requirements:** Monitor `in_flight_proposals`, `persisted_ready_count`, and per-peer `try_send` drop counters.
- **Recovery Behavior:** Restarting with updated `peer_addrs` restores full connectivity.
- **M16-B Remediation Requirement:** Dynamic `peer_txs` registration/removal on `apply_conf_change` and exact byte-level `in_flight_bytes` accounting.

---

## 2. macOS Native-Runner Equivalence Approval Package (`Track A5`)

- **Hosted `macos-latest` CI Status:** Strictly preserved as **`CANCELLED`** (Runs `50028107877`, `50076878189`; Run `50176995168` queued/cancelled by GitHub Actions hosted macOS runner limits). Never reclassified as `PASS`.
- **Native `aarch64-apple-darwin` Evidence (`rustc 1.100.1`, `6886159ee6` / `0ae07a9e46`):**
  - `cargo fmt --all -- --check`: **PASS**
  - `cargo clippy -p varta-consensus --all-targets --all-features -- -D warnings`: **PASS**
  - `cargo test -p varta-consensus --all-features --tests`: **41/41 PASS** (`5` banking, `11` matrix, `8` mutation, `13` safety_audit, `3` scenario_closure, `1` transport_backpressure)
  - `python3 scripts/validate_governance.py --ci`: **PASS**
  - `closure_soak.log` (`sha256: 781aa95a6f32b9781f024ced0265310257988b39958f17f5ac0903a1e1301677`): `3/3` 900s disrupted soaks + `3600.60s` stable soak **PASS (exit 0)**
- **Owner Decision Requested:** Approve native `aarch64-apple-darwin` evidence as development qualification equivalent for the `CANCELLED` hosted `macos-latest` CI job while preserving `CANCELLED` in CI records.
