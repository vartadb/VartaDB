# M16-A Residual Risk Register & Enterprise Coordination

- **Candidate SHA:** `1242b28923bce36b10af8f5ae7015fd82b8a100b`
- **Fault Model Declaration:** Raft-rs provides **crash-fault tolerance (CFT)** (`f < n/2` failed/partitioned nodes). VartaDB does **not** represent Raft as Byzantine fault tolerant (BFT).

---

## 1. Residual Risks & Non-Waived Qualification Gaps

| ID | Item | Severity | Current Status | Mitigation / Next Step |
|---|---|---|---|---|
| `RR-M16A-01` | 900s Linux ASan/UBSan runtime fuzzing (`raft_*.rs`) | High | `NOT_RUN` (compiled locally; `qualify-fuzz.yml` on `main` does not yet register `raft_*` targets) | Open CI-only PR to `main` to register 9 targets in `.github/workflows/qualify-fuzz.yml` and run >= 900s each on Linux GNU. |
| `RR-M16A-02` | `RFT-*` 295 scenario 1:1 parameterization | Medium | Grouped into 10 runtime test functions + 1 registry test | Expand `m16a_matrix_tests.rs` into explicit per-ID parameterized cases during `M16-B` hardening. |
| `RR-M16A-03` | Reference `BankingStateMachine` vs `varta-core` integration | Medium | Isolated `M16-A` SM (`Decimal128`, `VartaRules`, `VartaUndo`) | Wire `VartaConsensus` beneath `varta-core::Engine` and `varta-txn` in `M16-B..E` (`TD02`/`TD03` distributed paths). |
| `RR-M16A-04` | Sequential single-client `fsync` latency (~57–70ms) | Low | 3 `fsync`s/op (`WAL` + `HardState` + `applied_index` meta) | Evaluate combined `WAL + meta` group-commit in a separate reviewed milestone without weakening `RPO=0`. |
| `RR-M16A-05` | `Independent Human Reviewer` sign-off | Governance | `PENDING` | Required prior to production release. |

---

## 2. Enterprise Architecture Coordination (Section 11 — Design Contracts Only)

No `VartaLifecycle`, `VartaLicense`, `VartaShield`, or `VartaDB Sovereign` production code is implemented in `M16-A`. Future integration contracts preserved by `varta-consensus`:
1. **Versioned Entries & Snapshots (`VartaLifecycle`):** `TransportFrame.version`, `Entry` / `Snapshot` prost envelopes, and `PersistedMeta` allow versioned rolling-upgrade negotiation in `M16-B+`.
2. **Cluster Identity & Entitlements (`VartaLicense` / `VartaDB Sovereign`):** `cluster_id`, `group_id`, and `epoch` are bound into every AEAD AAD header (`storage.rs`) and mTLS `TransportFrame` (`transport.rs`), enabling signed license/sovereign domain pinning without protocol changes.
3. **Cryptographic Metadata & Security Domains (`VartaShield`):** `XChaCha20-Poly1305` AEAD key (`[u8; 32]`) and Ed25519 Cluster CA (`transport.rs`) are cleanly isolated behind `ConsensusNodeConfig`, ready for KMS/HSM envelope-key rotation and per-tenant security domains.
