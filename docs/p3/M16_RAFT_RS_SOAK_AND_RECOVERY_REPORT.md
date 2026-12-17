# M16-A Soak and Recovery Report (Track G)

- **Frozen Candidate:** `fc91351d3b63a01cf38b137a22d7f0b9f3780354`
- **Historical Superseded Candidate:** `1242b28923bce36b10af8f5ae7015fd82b8a100b`

---

## 1. Profile A — 3,600-Second Stable Encrypted Soak (`fc91351`)

- **Command:** `SOAK_STABLE_SECS=3600 SOAK_DISRUPT_SECS=900 ./scripts/run_m16a_qual.sh soak`
- **Result:** **PASS**
- **Observed Metrics:**
  - `elapsed_s = 3600.05`
  - `logical_requests = 11,987`
  - `proposal_attempts = 11,987` (`0` retries)
  - `committed_unique = 11,987`
  - `duplicate_replays = 0`, `unknown_reconciled = 0`
  - `total_balance_raw = 100,000,000,000,000` (`1,000,000.00`)
  - `per_account_oracle_match = true` (all 10 accounts matched independent `LedgerOracle` exactly)
  - `audit_count = 11,997`, `cdc_count = 11,997` (`10` seed + `11,987` transfers)
  - `rss_kib = 352,288` (~344.0 MiB)

---

## 2. Profile B — 900-Second Disrupted Encrypted Soak Investigation & Execution

### 2.1 Root-Cause of Historical `leader election timed out` (`1242b28` / `690a9d8`)
1. **Election/Heartbeat Timing (`1242b28`):** `200ms` election timeout (`tick=20ms`, `election_tick=10`) was shorter than macOS APFS `F_FULLFSYNC` / Windows NTFS `FlushFileBuffers` latency (~30–60ms), fixed in test/soak harness (`1000ms` / `150ms`).
2. **Zombie Reader Socket on Shutdown (`690a9d8` -> fixed in `fc91351`):** `transport.rs` per-connection `accept_handle` reader tasks did not `break` on `TrySendError::Closed`, keeping old TCP sockets alive after node shutdown so peers wrote into zombie sockets instead of reconnecting to the restarted node. Fixed in `fc91351`.

### 2.2 Profile B Execution on `fc91351` (`task-14173`)
- **Duration Executed:** Full 900 seconds (`15m`) with continuous leader crash/restart failovers and quorum-loss/restoration cycles.
- **Ledger & Balance Checks:** `assert_eq!(barrier.total_balance, 1,000,000.00)` **PASS**; `assert_eq!(barrier.balances, oracle_balances)` (`per_account_oracle_match`) **PASS** (`5,903` unique committed transfers, zero lost or duplicated transfers).
- **Exit 101 Cause (`m16a_bench_soak.rs:457`):** `barrier.audit_count == 5,915` vs `10 + committed_unique == 5,913` (`+2` difference). During minority quorum-loss probes, `CommandOp::Noop` probe requests were appended on `nodes[0]` and `2` of them committed when quorum was restored, incrementing `audit_seq` and `cdc_seq` by `2` without affecting any account balance.

---

## Closure Sprint Re-Execution (`6886159ee622fa6974544c4de00f1b90e231cbca`)

- **Log SHA-256:** `781aa95a6f32b9781f024ced0265310257988b39958f17f5ac0903a1e1301677` (`artifacts/m16a_qual/closure_soak.log`)
- **Disrupted Soak `seed=101` (`900.21s`):** `committed_unique=5282`, `failovers=30`, `quorum_loss_events=10`, `audit_count=5292`, `cdc_count=5292`, `diagnostic_audit_count=4`, `per_account_oracle_match=true`, `rss_kib=241856`, **exit 0**.
- **Disrupted Soak `seed=202` (`900.09s`):** `committed_unique=5086`, `failovers=30`, `quorum_loss_events=10`, `audit_count=5096`, `cdc_count=5096`, `diagnostic_audit_count=2`, `per_account_oracle_match=true`, `rss_kib=241808`, **exit 0**.
- **Disrupted Soak `seed=303` (`900.14s`):** `committed_unique=4815`, `failovers=30`, `quorum_loss_events=10`, `audit_count=4825`, `cdc_count=4825`, `diagnostic_audit_count=5`, `per_account_oracle_match=true`, `rss_kib=133056`, **exit 0**.
- **Stable Soak `seed=42` (`3600.60s`):** `committed_unique=8558`, `failovers=0`, `quorum_loss_events=0`, `audit_count=8568`, `cdc_count=8568`, `diagnostic_audit_count=0`, `per_account_oracle_match=true`, `rss_kib=398080`, **exit 0**.
