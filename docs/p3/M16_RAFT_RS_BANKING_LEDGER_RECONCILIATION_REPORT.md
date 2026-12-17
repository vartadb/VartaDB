# M16-A Banking Ledger & Counter Reconciliation Report (Track D & J)

---

## 1. Historical Soak Counter Reconciliation (`1242b28`, 3,600s Stable)

- **Observed:** `committed = 9,376`, `retries = 11`, `audit_count = 9,387`, `cdc_count = 9,387`.
- **Exact Source-Code Derivation:**
  1. `10` initial `FundAccount` seed transactions -> `audit_seq = 10`, `cdc_seq = 10`.
  2. `9,376` `Transfer` transactions acknowledged `Ok(ApplyOutcome::Applied)` to the harness -> `audit_seq += 9,376`, `cdc_seq += 9,376`.
  3. `11` proposals timed out on the client (`Err(ProposalTimeout)` / `Err(UnknownCommit)` -> counted in `retries = 11` without re-submitting the same `request_id`):
     - `10` were never committed (`NotCommitted`).
     - `1` had already been quorum-committed and applied on the Raft leader right after the client timeout fired -> `audit_seq += 1`, `cdc_seq += 1`.
  4. **Total:** `10 + 9,376 + 1 = 9,387` (`audit_count == cdc_count == 9,387`).

---

## 2. Final Candidate `fc91351` Reconciliation

### 2.1 Profile A (3,600s Stable Soak on `fc91351`)
- `logical_requests = 11,987`
- `proposal_attempts = 11,987` (`0` retries, `0` `UnknownCommit`)
- `committed_unique = 11,987`
- `duplicate_replays = 0`
- `seed_ops = 10`
- `audit_count = 11,997`, `cdc_count = 11,997` (`10 + 11,987 = 11,997` exact 1:1 parity)
- `per_account_oracle_match = true` (all 10 accounts matched independent `LedgerOracle`)

### 2.2 Profile B (900s Disrupted Soak on `fc91351`)
- `seed_ops = 10`
- `committed_unique = 5,903` transfers
- `quorum_probe_noop_commits = 2` (`CommandOp::Noop` probes proposed during minority quorum-loss that committed after quorum restoration)
- `audit_count = 5,915`, `cdc_count = 5,915` (`10 + 5,903 + 2 = 5,915`)
- `per_account_oracle_match = true` (zero duplicate transfers, zero lost transfers across all 10 accounts)
