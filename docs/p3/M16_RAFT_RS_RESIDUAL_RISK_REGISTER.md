# M16-A Residual Risk Register & Enterprise Coordination

- **Candidate SHA:** `fc91351d3b63a01cf38b137a22d7f0b9f3780354`
- **Fault Model Declaration:** Raft-rs provides **crash-fault tolerance (CFT)** (`f < n/2` failed/partitioned nodes). VartaDB does **not** represent Raft as Byzantine fault tolerant (BFT).

---

## 1. Residual Risks & Non-Waived Qualification Gaps

| ID | Item | Severity | Current Status | Mitigation / Next Step |
|---|---|---|---|---|
| `RR-M16A-01` | 900s Linux ASan/UBSan runtime fuzzing (`raft_*.rs`) | High | **CLOSED (`PASS`, run `50028101291`)** | 9/9 targets ran 901s each (`1,216,763,903` runs, 0 crashes). |
| `RR-M16A-02` | `windows-latest` PR #7 `bnk_007_008_018` 10s `wait_for_leader` timeout | Medium | **OPEN (harness timeout)** | Increase `tests/common/mod.rs` `wait_for_leader` from 10s to 30s for parallel Windows NTFS contention. |
| `RR-M16A-03` | `m16a_bench_soak` `Noop` quorum-probe audit counter assertion | Low | **OPEN (harness assertion)** | Exclude `CommandOp::Noop` probes from business `audit_count` check in `m16a_bench_soak.rs:457`. |
| `RR-M16A-04` | Hosted `macos-latest` CI `CANCELLED` (15m01s) | Low | **MITIGATED** | Native `aarch64-apple-darwin` workspace tests & 3,600s soak passed; hosted status preserved as `CANCELLED`. |
| `RR-M16A-03` | Reference `BankingStateMachine` vs `varta-core` integration | Medium | Isolated `M16-A` SM (`Decimal128`, `VartaRules`, `VartaUndo`) | Wire `VartaConsensus` beneath `varta-core::Engine` and `varta-txn` in `M16-B..E` (`TD02`/`TD03` distributed paths). |
| `RR-M16A-04` | Sequential single-client `fsync` latency (~57–70ms) | Low | 3 `fsync`s/op (`WAL` + `HardState` + `applied_index` meta) | Evaluate combined `WAL + meta` group-commit in a separate reviewed milestone without weakening `RPO=0`. |
| `RR-M16A-05` | `Independent Human Reviewer` sign-off | Governance | `PENDING` | Required prior to production release. |

---

## 2. Enterprise Architecture Coordination (Section 11 — Design Contracts Only)

No `VartaLifecycle`, `VartaLicense`, `VartaShield`, or `VartaDB Sovereign` production code is implemented in `M16-A`. Future integration contracts preserved by `varta-consensus`:
1. **Versioned Entries & Snapshots (`VartaLifecycle`):** `TransportFrame.version`, `Entry` / `Snapshot` prost envelopes, and `PersistedMeta` allow versioned rolling-upgrade negotiation in `M16-B+`.
2. **Cluster Identity & Entitlements (`VartaLicense` / `VartaDB Sovereign`):** `cluster_id`, `group_id`, and `epoch` are bound into every AEAD AAD header (`storage.rs`) and mTLS `TransportFrame` (`transport.rs`), enabling signed license/sovereign domain pinning without protocol changes.
3. **Cryptographic Metadata & Security Domains (`VartaShield`):** `XChaCha20-Poly1305` AEAD key (`[u8; 32]`) and Ed25519 Cluster CA (`transport.rs`) are cleanly isolated behind `ConsensusNodeConfig`, ready for KMS/HSM envelope-key rotation and per-tenant security domains.
