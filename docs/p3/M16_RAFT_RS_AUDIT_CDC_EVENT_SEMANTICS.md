# M16-A Track C — Audit, CDC & Internal Consensus Event Semantics

- **Historical Mismatch SHA:** `fc91351d3b63a01cf38b137a22d7f0b9f3780354`
- **Remediated Candidate SHA:** `6886159ee622fa6974544c4de00f1b90e231cbca`

## 1. Root Cause of Historical Counter Discrepancies

### Disrupted Soak (`m16a_bench_soak.rs:457`: `5915` vs `5913`)
- During quorum loss (2 of 3 nodes stopped), `m16a_bench_soak` proposed 2 `CommandOp::Noop` quorum-loss probes (`quorum-probe-0`, `quorum-probe-1`) to verify fail-closed behavior (`ProposalTimeout`).
- Those 2 `Noop` entries remained in the leader's uncommitted Raft log and were committed and applied when quorum was restored.
- **Engine Defect (`crates/varta-consensus/src/state_machine.rs:403-413`):** `BankingStateMachine::apply()` previously incremented `self.audit_seq += 1` and `self.cdc_seq += 1` for **every** `CommandOp` returning `ApplyOutcome::Applied`, including `CommandOp::Noop`. Thus 2 internal quorum-recovery `Noop` probes were emitted as 2 business audit events and 2 business CDC events (`10 seed + 5903 transfers + 2 Noop = 5915`).

### Stable Soak (`audit_count = 11997`, `cdc_count = 11997` vs `committed_unique = 11987`)
- Event-level reconciliation confirms the exact 10-event difference:
  - `10` initial `CommandOp::FundAccount` seed transactions (`acct-0`..`acct-9`, `$100,000.00` each = `$1,000,000.00` total capital)
  - `+ 11,987` unique `CommandOp::Transfer` business transactions (`committed_unique`)
  - `+ 0` `CommandOp::Noop` probes
  - `= 11,997` business audit & business CDC events (`duplicate_replays = 0`).

## 2. Canonical Event Stream Semantics

| Event Category | `audit_seq` (Business Audit) | `cdc_seq` (Business CDC) | `diagnostic_audit_seq` (Internal Diagnostic) | Notes |
|---|---|---|---|---|
| Raft internal entries (e.g., leader election barrier empty entry) | No | No | No | Handled in `node.rs` before SM apply |
| `CommandOp::Noop` / Quorum recovery probes | **No** | **No** | **Yes (+1)** | Never misrepresented as business txns |
| Business mutations (`FundAccount`, `Transfer`, `SetOutflowRule`, `VartaUndo`, `Put`, `Delete`, `AccrueInterest`) when `Applied` | **Yes (+1)** | **Yes (+1)** | No | 1 logical business effect per unique commit |
| Duplicate request replays (`dedup` hit) | No | No | No | Returns cached `ConsensusResponse` idempotently |
| Business rejections (`InsufficientFunds`, `RuleRejected`, `Unauthorized`, `RetentionWindowExpired`) | No (current M16-A) | No | No | Noted in Track H review for future M16-B security audit stream |

## 3. Remediation & Verification

- **Engine Fix (`state_machine.rs`, `types.rs`, `node.rs`):** Added `diagnostic_audit_seq: u64` (persisted in `SerializableState` with `#[serde(default)]` and exposed via `ConsensusMetrics.diagnostic_audit_count`). `CommandOp::Noop` now increments `diagnostic_audit_seq` only, leaving `audit_seq` and `cdc_seq` strictly reserved for committed business mutations.
- **Oracle Alignment (`tests/common/mod.rs`):** Updated `LedgerOracle` so `CommandOp::Noop` does not increment `oracle.audit_count` / `oracle.cdc_count`.
- **Regression Test (`m16a_safety_audit_tests.rs::safety_track_c_noop_diagnostic_vs_business_audit_cdc`):** Verified on `6886159ee6` (**PASS**): 1 `FundAccount` + 2 `Noop` + 1 duplicate `FundAccount` yields `audit_count = 1`, `cdc_count = 1`, `diagnostic_audit_count = 2`.
