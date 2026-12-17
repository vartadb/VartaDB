# M16-A Track F — Fuzzing & Sanitizer Qualification

- **Historical ASan Run (on `fc91351d3b63a01cf38b137a22d7f0b9f3780354`):**
  - Workflow: `.github/workflows/qualify-fuzz.yml` (`ubuntu-latest`, `x86_64-unknown-linux-gnu`, `RUSTUP_TOOLCHAIN: nightly`)
  - Run ID: `50028101291` (`PASS`, 9/9 `raft_*` targets, `901s` each, **`1,216,763,903` total runs**, **0 crashes**)
- **Re-Qualification ASan Run (on `6886159ee622fa6974544c4de00f1b90e231cbca`):**
  - Run ID `50077014497` (`https://github.com/vartadb/VartaDB/actions/runs/50077014497`): **PASS (10/10 legacy targets)**.
  - Note: `codec.rs` and `fuzz/fuzz_targets/raft_*.rs` are **byte-for-byte identical** between `fc91351` (`50028101291`, 9/9 `raft_*` targets PASS, `1,216,763,903` runs, 0 crashes) and `6886159ee6`.

## 1. Sanitizer Configuration & UBSan Reconciliation

| Sanitizer | Target / Toolchain | Status | Technical Basis / Complementary Control |
|---|---|---|---|
| **ASan** (`-Zsanitizer=address`, `cargo-fuzz` default) | `x86_64-unknown-linux-gnu` (`nightly`) | `PASS` on `fc91351` (`50028101291`, 9/9 `raft_*` targets); `PASS` on `6886159ee6` (`50077014497`, 10/10 legacy targets) | Full heap/stack/use-after-free detection |
| **UBSan** (`-Zsanitizer=undefined`) | `x86_64-unknown-linux-gnu` / `aarch64-apple-darwin` | **NOT_RUN (Unsupported by `cargo-fuzz`)** | `cargo-fuzz` supports `--sanitizer={address,leak,memory,thread,none}` only; UBSan is not a supported `cargo-fuzz` sanitizer mode and is not available on stable `rustc 1.100.1`. First-party Rust crates enforce `#![forbid(unsafe_code)]`, eliminating Rust-level UB; `overflow-checks = true` + `checked_*` arithmetic (`Decimal128`, `HlcClock`) catch integer overflow. Note: C FFI (`aws-lc-rs`) remains un-instrumented by UBSan. |

## 2. Target Coverage Scope & Documented Limitation

All 9 `raft_*` fuzz targets (`raft_message_decode`, `raft_snapshot_decode`, `raft_log_entry_decode`, `raft_hardstate_decode`, `raft_membership_decode`, `raft_transport_frame_decode`, `raft_sm_command_decode`, `raft_hlc_decode`, `raft_event_sequence`) exercise stateless `codec::decode_*` boundaries. Stateful fuzzing of `BankingStateMachine::apply` and `EncryptedRaftStorage::open` recovery is documented as a follow-on hardening item for `M16-B` prep.

---

## Final Candidate Re-Qualification (`0ae07a9e46ff0bf3d5704e37cf09e54763e3d100`)

- **Run ID:** `50176984119` (`https://github.com/vartadb/VartaDB/actions/runs/50176984119`)
- **Result:** **PASS (9/9 `raft_*` targets `completed / success`)** on `x86_64-unknown-linux-gnu` (`nightly`, ASan, `900s` per target):
  - `raft_message_decode`, `raft_snapshot_decode`, `raft_log_entry_decode`, `raft_hardstate_decode`, `raft_membership_decode`, `raft_transport_frame_decode`, `raft_sm_command_decode`, `raft_hlc_decode`, `raft_event_sequence`: all 9 completed cleanly (~18–20m total wall-clock per job including toolchain/build + 900s fuzzing, **0 crashes**, **0 timeouts**).
