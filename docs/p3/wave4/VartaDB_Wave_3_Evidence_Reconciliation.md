# VartaDB Wave 3 Evidence Reconciliation

**Document ID:** `WAVE4-RECON-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs`  
**Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | **License:** `Apache-2.0` (preserved)

---

## 1. Reconciled Commit & CI Run Ledger

Wave 4 reconciles all four primary Wave 3 / M16-A commits and remote CI runs without altering any isolated worktree or reclassifying incomplete runs:

| Artifact / Commit | Branch / Scope | Verified Evidence | Disposition |
|---|---|---|---|
| `0ae07a9e46` (`0ae07a9e46ff0bf3d5704e37cf09e54763e3d100`) | `p3/m16-a-raft-rs-foundation` | Added Track A3 `m16a_transport_backpressure_tests.rs` (`41/41` `varta-consensus` tests PASS; `9.62s` on `a3_transport_backpressure_saturation_isolation_and_snapshot_recovery`) | `EXPERIMENTAL_VERIFIED` |
| `a1f19890a6` (`a1f19890a69d4007504e28d23c6a3d794020f51b`) | `p3/m16-a-evidence-hardening` | Recorded Run `50176984119` (**9/9 PASS** `raft_*` ASan fuzz targets, 900s each, 0 crashes) and Run `50176995168` (`6/8` PASS + `2` macOS `cancelled`) | `EXPERIMENTAL_VERIFIED` |
| `3a78af8a7d` (`3a78af8a7d42048899ebb82af1328d3977142493`) | `p3/wave4-qualification` / `p3/wave1-prototypes` | Real `varta-engine-adapter` (`1,075` LOC), E–I proto integration, `vartalab` 9 profiles, `varta-observability-proto`, `deploy/experimental/` (`58/58` Wave 3 proto tests) | `EXPERIMENTAL_VERIFIED` |
| `1447ceee14` (`1447ceee1445b6e7d7a0f30d75fe2fdb9c87e906`) | `p3/parallel-prep` / `p3/wave4-docs` | Wave 3 architecture, governance, remote CI plans, and all 15 Wave 3 deliverables | `COMPLETE` |

---

## 2. CI Run Reconciliation (`50176984119` & `50176995168`)

### Run `50176984119` (`qualify-fuzz.yml` on `0ae07a9e46`) — **9/9 PASS**
- **Platform:** `x86_64-unknown-linux-gnu` (`nightly`, ASan, `900s` per target).
- **Targets (9/9 `completed / success`, 0 crashes, 0 timeouts):**
  1. `raft_message_decode`
  2. `raft_snapshot_decode`
  3. `raft_log_entry_decode`
  4. `raft_hardstate_decode`
  5. `raft_membership_decode`
  6. `raft_transport_frame_decode`
  7. `raft_sm_command_decode`
  8. `raft_hlc_decode`
  9. `raft_event_sequence`
- **Preserved Limitation:** Fuzz targets exercise stateless `codec::decode_*` boundaries; stateful fuzzing of `BankingStateMachine::apply` and `EncryptedRaftStorage::open` recovery remains a follow-on `M16-B` hardening item.

### Run `50176995168` (Multi-OS CI on `0ae07a9e46`) — **6/8 PASS + 2 `cancelled`**
- **PASS (6/8):** Lint/audit, Ubuntu suite, Windows suite (preserving `30/30` `windows-election-30x` stability).
- **`CANCELLED` (2/8):** Hosted `macos-latest` jobs (`cancelled` by GitHub Actions runner limits). **Strictly preserved as `CANCELLED`**—never rewritten as `PASS`. Native `aarch64-apple-darwin` equivalence (`41/41` `varta-consensus` PASS, `3600s` soak PASS) is submitted for Owner sign-off in [VartaDB_M16A_Residual_Qualification_Report.md](VartaDB_M16A_Residual_Qualification_Report.md).

---

## 3. Wave 3 Prototype Suite Reconciliation (`58/58` Tests + `9` VartaLab Profiles)

Verified from commit `3a78af8a7d`:

| Crate | Verified Test Count | Scope |
|---|---|---|
| `varta-pgwire-proto` | `11` | Startup/auth, simple/extended query, `varta-engine-adapter` SQL bridge |
| `varta-mysqlwire-proto` | `10` | Handshake, `mysql_native_password`, prepared statements, SQL bridge |
| `varta-cache-proto` | `10` | RESP2 commands, TTL, LRU eviction, persistence, strict DB isolation |
| `varta-opt-proto` | `13` | Plan rules & semantic equivalence against `varta_core` |
| `varta-migrate` | `8` | Synthetic PG/MySQL schema/row import, SHA-256 parity, rollback |
| `varta-observability-proto` | `3` | Cardinality-capped `MetricRegistry`, PII/secret redaction, non-blocking sink |
| `varta-engine-adapter` | `2` | Real `varta-core` execution adapter & session isolation |
| `vartalab` | `1` (executes `9` profiles) | `GoRestApi`, `DigitalSignage`, `SocialPlatform`, `Ecommerce`, `BankingLedger`, `PostgresOrm`, `PhpMysql`, `BiReporting`, `RedisCache` |
| **Total** | **`58/58`** | **All `EXPERIMENTAL_VERIFIED` in isolated Wave 3 proto branch** |

---

## 4. Preserved Governance Invariants

- `raft-rs` (`vartadb/raft-rs@b0ab5ee`) is the sole consensus backend; OpenRaft remains `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`.
- `KL-02 = TARGET_MET`.
- `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`.
- `Independent Human Reviewer = PENDING`.
- `Apache-2.0` core license preserved.
