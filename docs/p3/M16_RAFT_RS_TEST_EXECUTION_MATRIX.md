# M16-A Raft-rs Test Execution Matrix & Scenario Coverage Audit

- **Candidate SHA:** `1242b28923bce36b10af8f5ae7015fd82b8a100b`
- **Branch:** `p3/m16-a-raft-rs-foundation`

---

## 1. Independent Scenario Reconciliation

| Suite | Total IDs | Executable in `M16-A` | Deferred (`M16-B..E`) | Rust Test Functions | Honest Execution Classification |
|---|---:|---:|---:|---:|---|
| `RFT-U01..U20` | `340` | `295` | `45` | `11` (`m16a_matrix_tests.rs`) | `1` static registry check (`340 = 295 + 45`) + `10` grouped runtime test functions exercising representative scenarios per `U01..U20` category (NOT 295 individual parameterized test cases). |
| `BNK-001..020` | `20` | `18` | `2` (`BNK-019..020`) | `5` (`m16a_banking_tests.rs`) | `1` static registry check + `4` grouped end-to-end 3-node encrypted mTLS + `LedgerOracle` runtime tests (`BNK-001..018`). |
| `MUT-01..08` | `8` | `8` | `0` | `8` (`m16a_mutation_tests.rs`) | **8/8 runtime behavioral detection tests** under `--features mutation_test` (each mutant is injected at runtime and proven killed by assertion). |
| Safety & Crash Audit | `—` | `2` | `0` | `2` (`m16a_safety_audit_tests.rs`) | Runtime mTLS wrong-CA rejection + audit/CDC sink fail-closed + torn WAL tail recovery. |

### 1.1 How 11 Rust Functions Map to the 295 `RFT-*` Scenarios
1. `rft_registry_340_ids_295_executable_45_deferred`: Static registry check verifying exact partition `340 = 295 + 45`.
2. `rft_u01_config_validation`: Validates `node_id != 0`, `voters` non-empty, `election_tick > heartbeat_tick > 0`, and voter/learner overlap rejection.
3. `rft_u02_node_group_cluster_identity`: Verifies `cluster_id`, `group_id`, `node_id` across a live 3-node mTLS cluster.
4. `rft_u03_u04_u05_election_term_vote_quorum`: Verifies leader election, `pre_vote`, term monotonicity, and 3-voter quorum.
5. `rft_u06_u07_u09_log_replication_ready_and_sm_apply`: Verifies log replication, `Ready`/`LightReady` persistence, `fsync` accounting, and deterministic SM application across 25 proposals.
6. `rft_u08_wal_durability_and_torn_tail_recovery`: Verifies WAL frame framing and CRC32 accidental-corruption rejection.
7. `rft_u10_read_index_linearizable_reads`: Verifies `ReadIndex` quorum barrier and `applied_index >= read_index` before returning state.
8. `rft_u11_u12_fencing_and_idempotency_reconciliation`: Verifies follower `NotLeader` rejection, idempotent duplicate replay, `IdempotencyConflict` on altered digest, and `reconcile()`.
9. `rft_u13_u14_u15_snapshot_membership_and_crash_restart`: Verifies `ConfChangeV2` (`AddLearner`), snapshot threshold, full 3-node shutdown, and encrypted disk reopen recovery.
10. `rft_u16_hlc_monotonicity_skew_and_overflow`: Verifies `HlcClock` wall-clock rollback monotonicity, remote timestamp update, and excessive skew rejection.
11. `rft_u17_u18_u19_u20_budgets_security_codec_fail_closed`: Verifies `ConsensusBudgets`, cluster/group mismatch rejection, and fail-closed bounded decoders for all 8 wire/storage types.

> **Audit Transparency Note:** While all 20 `RFT-U01..U20` categories are exercised at runtime, the 295 sub-scenarios are grouped into 10 representative functional tests rather than 295 individually parameterized test functions. Full 1:1 per-ID parameterization remains an explicit follow-up hardening item.

---

## 2. Mutation Testing Proof (`MUT-01` – `MUT-08`, `--features mutation_test`)

| Mutant ID | Test Function | Injected Defect | Runtime Proof / Assertion That Kills Mutant | Status |
|---|---|---|---|---|
| `MUT-01` | `mut_01_early_ack_killed` | Leader acks `propose()` immediately before SM apply | Returns `audit_seq == 0` instead of `1` before SM executes | **KILLED (PASS)** |
| `MUT-02` | `mut_02_wrong_persist_order_killed` | Dispatches `persisted_messages` before `fsync` | With `fail_next_fsync=true` on 3N cluster, `leaked_persisted_msgs_before_fsync > 0` | **KILLED (PASS)** |
| `MUT-03` | `mut_03_stale_leader_killed` | Follower bypasses `StateRole::Leader` guard on `propose()` | Follower fails to return `ConsensusError::NotLeader` | **KILLED (PASS)** |
| `MUT-04` | `mut_04_duplicate_application_killed` | SM skips `(tenant_id, request_id)` dedup lookup | Replaying `dup-1` (`50.00`) produces `total_balance == 100.00 != 50.00` | **KILLED (PASS)** |
| `MUT-05` | `mut_05_wrong_applied_index_killed` | Advances `applied_index` despite `StorageIo` SM failure | With `fail_next_audit_sink=true`, `after_applied > before_applied` despite `Err(StorageIo)` | **KILLED (PASS)** |
| `MUT-06` | `mut_06_read_index_bypass_killed` | Reads local SM directly without `RawNode::read_index` | Returns immediate local `applied_index` without quorum barrier | **KILLED (PASS)** |
| `MUT-07` | `mut_07_partial_ledger_posting_killed` | Transfer debits source without crediting destination | `total_balance` drops from `100.00` to `75.00 != 100.00` | **KILLED (PASS)** |
| `MUT-08` | `mut_08_audit_cdc_loss_killed` | SM omits `audit_seq`/`cdc_seq` increment on apply | Committed response has `audit_seq == 0` and `cdc_seq == 0` | **KILLED (PASS)** |

---

## 3. State-Machine Architecture Audit (Section 4)

- **`BankingStateMachine` (`crates/varta-consensus/src/state_machine.rs`) Classification:**
  - **Isolated `M16-A` Reference State Machine** for consensus correctness, `LedgerOracle` verification, and crash/recovery qualification.
  - It does **not** yet invoke `varta-core::Engine`, `varta-txn` MVCC/SSI, `varta-catalog` VartaRules, or `varta-core` VartaUndo.
  - **Duplicate Logic Identified:** `Decimal128` (`10^-8`), `SetOutflowRule`, `VartaUndo`, and `PrincipalRole` RBAC in `varta-consensus` are standalone consensus-layer models; `varta-types`/`varta-core` remain the authoritative SQL/VartaQL engine implementations.
  - **Integration Boundary (`M16-B..E`):** Replicated SQL/VartaQL, distributed SSI (`M16-D`), distributed VartaRules/VartaUndo (`M16-E`), and multi-Raft routing (`M16-B`) are **not** claimed qualified in `M16-A` and will integrate `VartaConsensus` beneath `varta-core` in subsequent approved milestones.
