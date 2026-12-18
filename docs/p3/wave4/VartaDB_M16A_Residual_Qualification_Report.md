# VartaDB M16-A Residual Qualification Report

**Document ID:** `WAVE4-M16A-001`  
**Date:** `2026-12-18`  
**Candidate SHA:** `0ae07a9e46ff0bf3d5704e37cf09e54763e3d100` (Frozen Engine Baseline: `6886159ee622fa6974544c4de00f1b90e231cbca`)  
**Consensus Backend:** `raft-rs` (`vartadb/raft-rs@b0ab5ee`, sole backend; OpenRaft = `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`)  
**Gate Status:** `CONDITIONAL_GO` | `Independent Human Reviewer = PENDING`

---

## 1. Section 4 Targeted Acceptance Summary (`A1`–`A7`)

| Section | Focus | Verified Evidence on `0ae07a9e46` | Status |
|---|---|---|---|
| **A1** | Adversarial Review Findings | `RR-M16A-ADV-01..03` documented with severity, operational envelope, monitoring, and `M16-B` remediation | `DISPOSITIONED_NON_BLOCKING_M16A` |
| **A2** | Scenario Evidence (`321/47/2`) | `321 PASS_EXECUTED` (`295 RFT + 18 BNK + 8 MUT`), `47 DEFERRED_BY_APPROVED_SCOPE` (`45 RFT + 2 BNK`), `2 REGISTRY_ONLY` (`REGISTRY-RFT-340`, `REGISTRY-BNK-20`); `RFT-U03-15` bounded BFS (`3` nodes, `max_term=16`, `250k` states) | `VERIFIED_WITH_SCOPE_DISCLAIMER` |
| **A3** | Transport Backpressure | `a3_transport_backpressure_saturation_isolation_and_snapshot_recovery` PASS (`9.62s`); `500ms` TLS timeout, bounded `mpsc(256)` drop isolation, snapshot catch-up; Windows `30/30` election stability preserved (`50076878189`) | `PASS` |
| **A4** | ASan Fuzzing (`0ae07a9e46`) | Run `50176984119`: **9/9 `raft_*` targets PASS** (`900s` each, 0 crashes, 0 timeouts) on `x86_64-unknown-linux-gnu` | `PASS` |
| **A5** | macOS Equivalence Package | Hosted `macos-latest` CI `CANCELLED` (`50176995168`); native `aarch64-apple-darwin` `41/41` `varta-consensus` PASS + `3600.60s` soak PASS (`sha256: 781aa95a...`) submitted for Owner equivalence approval | `PENDING_OWNER_APPROVAL` |
| **A6** | UBSan Disposition | `NOT_RUN` (`cargo-fuzz` does not support UBSan); mitigated by `#![forbid(unsafe_code)]` + Rust `overflow-checks` | `NOT_RUN` (`MITIGATED`) |
| **A7** | Independent Human Reviewer | Required before final `M16-A` production closure | `PENDING` |

---

## 2. Residual Risk Register (`RR-M16A-ADV-01..03`)

1. **`RR-M16A-ADV-01` (`raft_wal.enc` Unbounded Disk Growth — Severity: HIGH, Non-Blocking for M16-A Static 3N/5N):**
   - *Mechanism:* `EncryptedRaftStorage::compact()` prunes in-memory `BTreeMap` entries only; `raft_wal.enc` is append-only on disk and replayed on `open()`.
   - *M16-A Envelope:* Static 3N/5N voters, bounded soak lifetimes (`<= 3,600s`, `<= 398 MB` RSS, clean reopen).
   - *M16-B Remediation:* Segmented WAL rotation + jittered rewrite/purge below `snapshot_index` (`ADR-0025`).
2. **`RR-M16A-ADV-02` (`BankingStateMachine::applied_ops` Unbounded Growth — Severity: HIGH, Non-Blocking for M16-A):**
   - *Mechanism:* `applied_ops` retains historical `CommandOp` entries for `VartaUndo` lookup and is JSON-serialized in `raft_meta.enc`/`raft_snap.enc`.
   - *M16-A Envelope:* Bounded workloads (`<= 100,000` `max_dedup_entries`, `8,558–11,987` soak unique txns).
   - *M16-B Remediation:* Retention-window pruning aligned with `dedup` (`evicted_before_hlc_ms`) + incremental `applied_index` persistence.
3. **`RR-M16A-ADV-03` (Static `peer_txs` & Implicit `max_in_flight_bytes` — Severity: HIGH, Non-Blocking for M16-A):**
   - *Mechanism:* `transport.rs` initializes per-peer `mpsc(256)` workers once from `config.peer_addrs`; `node.rs` enforces `max_in_flight_proposals` (`1024`) and `max_command_bytes` (`64 KiB`, implicit `<= 64 MiB` bound) rather than exact `16 MiB` byte cap.
   - *M16-B Remediation:* Dynamic `peer_txs` registration on `ConfChange` + exact `in_flight_bytes` accounting.

---

## 3. ASan / UBSan & Hosted macOS Honesty Statement

- **ASan:** `PASS` (`9/9` targets on `0ae07a9e46` in Run `50176984119`; historical `50028101291` `1,216,763,903` runs, 0 crashes).
- **UBSan:** `NOT_RUN` (unsupported by `cargo-fuzz`; never reported as `PASS`).
- **Hosted `macos-latest` CI:** `CANCELLED` in Runs `50028107877`, `50076878189`, and `50176995168`. Native `aarch64-apple-darwin` evidence is presented as a **development qualification equivalence candidate** for explicit Owner sign-off, without altering the `CANCELLED` CI record.
- **Independent Human Reviewer:** **`PENDING`** (Stop Gate 1).
