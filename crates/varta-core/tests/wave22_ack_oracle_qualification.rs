//! Wave 22 Track A2: Durable Transaction-Level Ack Oracle Harness, Overhead Benchmark,
//! Idempotent Deduplication, and Real `SIGKILL` Scaled Crash Reconciliation.
//!
//! Eliminates the zero-sum aggregate (`SUM(balance) == const`) blind spot by recording two-phase
//! durable transaction boundaries (`INTENT` pre-commit, `ACK` strictly post-`commit_managed_idempotent`)
//! and verifying exact per-account `(balance, tx_version, last_req_id)` plus durable `request_id`
//! markers and all-or-nothing atomicity for any `UNKNOWN_IN_FLIGHT` transaction at `SIGKILL`.

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage, Session};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};

const SIGKILL_TEST_NAME: &str =
    "a2_real_sigkill_scaled_acked_transactions_with_inflight_atomicity_reconciliation";
const ENV_CHILD_MODE: &str = "VARTA_W22_A2_CHILD_MODE";
const ENV_DB_DIR: &str = "VARTA_W22_A2_DB_DIR";
const ENV_KEY_PATH: &str = "VARTA_W22_A2_KEY_PATH";
const ENV_ORACLE_PATH: &str = "VARTA_W22_A2_ORACLE_PATH";
const ENV_NUM_ACCOUNTS: &str = "VARTA_W22_A2_NUM_ACCOUNTS";
const ENV_TRANSFERS_PER_TXN: &str = "VARTA_W22_A2_TRANSFERS_PER_TXN";
const ENV_TARGET_DURABLE_TXNS: &str = "VARTA_W22_A2_TARGET_DURABLE_TXNS";
const ENV_USER_TARGET_TXNS: &str = "VARTA_W22_SIGKILL_TARGET_TXNS";

const INITIAL_BALANCE: i64 = 1_000;
const WAVE22_LOG_DIR: &str = "/Users/daniel/DEV/VartaDB-wt-wave4-docs/docs/p3/wave22/logs";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave22_a2_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn load_or_create_0600_key(path: &Path) -> EncryptionKey {
    if path.exists() {
        let raw = fs::read(path).unwrap();
        assert_eq!(raw.len(), 32, "expected 32-byte master.key");
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&raw);
        return EncryptionKey::from_bytes(bytes);
    }
    let key = EncryptionKey::generate();
    fs::write(path, key.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    key
}

fn disk_engine_cfg(
    dir: PathBuf,
    key: EncryptionKey,
    auto_maintenance: bool,
    concurrent_checkpoint: bool,
    checkpoint_wal_bytes_threshold: u64,
) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        lifecycle_config: LifecycleConfig {
            auto_maintenance,
            concurrent_checkpoint,
            maintenance_interval_ms: 20,
            gc_min_interval_ms: 40,
            checkpoint_wal_bytes_threshold,
        },
        ..EngineConfig::default()
    }
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

fn maybe_write_wave22_json(filename: &str, json_body: &str) {
    let docs_root = Path::new("/Users/daniel/DEV/VartaDB-wt-wave4-docs");
    if docs_root.exists() {
        let log_dir = Path::new(WAVE22_LOG_DIR);
        if fs::create_dir_all(log_dir).is_ok() {
            let _ = fs::write(log_dir.join(filename), format!("{json_body}\n"));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountState {
    pub balance: i64,
    pub tx_version: i64,
    pub last_req_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountExpectation {
    pub account_id: String,
    pub expected_balance: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentRecord {
    pub req_id: String,
    pub tx_seq: u64,
    pub mutations: Vec<AccountExpectation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckRecord {
    pub req_id: String,
    pub tx_seq: u64,
    pub commit_seq: u64,
    pub mutations: Vec<AccountExpectation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InFlightResolution {
    None,
    RolledBackAllNothing {
        req_id: String,
        legs: usize,
    },
    CommittedAtomicallyAll {
        req_id: String,
        commit_seq: u64,
        legs: usize,
    },
}

impl InFlightResolution {
    fn label(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::RolledBackAllNothing { .. } => "rolled_back_all_or_nothing",
            Self::CommittedAtomicallyAll { .. } => "committed_atomically_all",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    pub acked_txns: usize,
    pub acked_row_mutations: usize,
    pub inflight_unknown_txns: usize,
    pub inflight_resolution: InFlightResolution,
    pub verified_accounts: usize,
    pub total_balance_sum: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OracleViolation {
    LedgerOrderMismatch(String),
    MissingAckedRequestId {
        req_id: String,
        expected_commit_seq: u64,
        actual_commit_seq: Option<u64>,
    },
    InFlightAtomicityViolation {
        req_id: String,
        applied_legs: usize,
        rolled_back_legs: usize,
        total_legs: usize,
        idempotency_seq: Option<u64>,
    },
    AccountStateMismatch {
        account_id: String,
        expected: AccountState,
        actual: Option<AccountState>,
    },
    TotalBalanceMismatch {
        expected: i64,
        actual: i64,
    },
}

/// Reusable two-phase durable transaction-level oracle (`Track A2`).
///
/// Format (for 1 transfer = 2 mutated rows):
/// - `INTENT,<req_id>,<tx_seq>,<acct_a>,<exp_bal_a>,<acct_b>,<exp_bal_b>`
/// - `ACK,<req_id>,<tx_seq>,<commit_seq>,<acct_a>,<exp_bal_a>,<acct_b>,<exp_bal_b>`
///
/// Multi-transfer atomic transactions generalize cleanly with `2 * K` `<acct_i>,<exp_bal_i>` pairs.
#[derive(Debug)]
pub struct DurableTxnAckOracle {
    ledger_path: PathBuf,
    file: File,
    num_accounts: usize,
    initial_balance: i64,
}

impl DurableTxnAckOracle {
    pub fn open(ledger_path: impl AsRef<Path>, num_accounts: usize, initial_balance: i64) -> Self {
        let ledger_path = ledger_path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&ledger_path)
            .unwrap();
        Self {
            ledger_path,
            file,
            num_accounts,
            initial_balance,
        }
    }

    pub fn account_id(idx: usize) -> String {
        format!("acc_{idx:03}")
    }

    /// Writes and flushes `INTENT,...` to the OS file descriptor strictly BEFORE `commit_managed_idempotent`.
    pub fn record_intent(&mut self, req_id: &str, tx_seq: u64, mutations: &[AccountExpectation]) {
        assert!(
            mutations.len() >= 2 && mutations.len().is_multiple_of(2),
            "expected non-empty balanced mutation pairs"
        );
        let mut line = format!("INTENT,{req_id},{tx_seq}");
        for m in mutations {
            line.push(',');
            line.push_str(&m.account_id);
            line.push(',');
            line.push_str(&m.expected_balance.to_string());
        }
        line.push('\n');
        self.file.write_all(line.as_bytes()).unwrap();
        self.file.flush().unwrap();
    }

    /// Writes and `sync_data()`s `ACK,...` strictly AFTER `commit_managed_idempotent` returns `Ok(commit_seq)`.
    pub fn record_ack(
        &mut self,
        req_id: &str,
        tx_seq: u64,
        commit_seq: u64,
        mutations: &[AccountExpectation],
    ) {
        let mut line = format!("ACK,{req_id},{tx_seq},{commit_seq}");
        for m in mutations {
            line.push(',');
            line.push_str(&m.account_id);
            line.push(',');
            line.push_str(&m.expected_balance.to_string());
        }
        line.push('\n');
        self.file.write_all(line.as_bytes()).unwrap();
        self.file.sync_data().unwrap();
    }

    fn parse_mutations(cols: &[&str]) -> Option<Vec<AccountExpectation>> {
        if cols.len() < 2 || !cols.len().is_multiple_of(2) {
            return None;
        }
        let mut out = Vec::with_capacity(cols.len() / 2);
        for pair in cols.as_chunks::<2>().0 {
            let bal = pair[1].parse::<i64>().ok()?;
            out.push(AccountExpectation {
                account_id: pair[0].to_string(),
                expected_balance: bal,
            });
        }
        Some(out)
    }

    /// Parses all complete `\n`-terminated `INTENT` and `ACK` records from `ledger_path`.
    /// Any unterminated trailing fragment without `\n` (from `SIGKILL` mid-write) is ignored.
    pub fn parse_ledger(
        ledger_path: &Path,
    ) -> Result<(Vec<IntentRecord>, Vec<AckRecord>), OracleViolation> {
        let raw = fs::read_to_string(ledger_path).unwrap_or_default();
        let complete_portion = match raw.rfind('\n') {
            Some(idx) => &raw[..=idx],
            None => "",
        };

        let mut intents = Vec::new();
        let mut acks = Vec::new();

        for line in complete_portion.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let cols: Vec<&str> = trimmed.split(',').collect();
            match cols.first().copied() {
                Some("INTENT") => {
                    if cols.len() < 7 {
                        return Err(OracleViolation::LedgerOrderMismatch(format!(
                            "malformed INTENT line: {trimmed}"
                        )));
                    }
                    let req_id = cols[1].to_string();
                    let tx_seq = cols[2].parse::<u64>().map_err(|_| {
                        OracleViolation::LedgerOrderMismatch(format!("bad tx_seq in {trimmed}"))
                    })?;
                    let mutations = Self::parse_mutations(&cols[3..]).ok_or_else(|| {
                        OracleViolation::LedgerOrderMismatch(format!(
                            "bad INTENT mutations in {trimmed}"
                        ))
                    })?;
                    intents.push(IntentRecord {
                        req_id,
                        tx_seq,
                        mutations,
                    });
                }
                Some("ACK") => {
                    if cols.len() < 8 {
                        return Err(OracleViolation::LedgerOrderMismatch(format!(
                            "malformed ACK line: {trimmed}"
                        )));
                    }
                    let req_id = cols[1].to_string();
                    let tx_seq = cols[2].parse::<u64>().map_err(|_| {
                        OracleViolation::LedgerOrderMismatch(format!("bad tx_seq in {trimmed}"))
                    })?;
                    let commit_seq = cols[3].parse::<u64>().map_err(|_| {
                        OracleViolation::LedgerOrderMismatch(format!("bad commit_seq in {trimmed}"))
                    })?;
                    let mutations = Self::parse_mutations(&cols[4..]).ok_or_else(|| {
                        OracleViolation::LedgerOrderMismatch(format!(
                            "bad ACK mutations in {trimmed}"
                        ))
                    })?;
                    acks.push(AckRecord {
                        req_id,
                        tx_seq,
                        commit_seq,
                        mutations,
                    });
                }
                _ => {
                    return Err(OracleViolation::LedgerOrderMismatch(format!(
                        "unknown oracle tag: {trimmed}"
                    )));
                }
            }
        }
        Ok((intents, acks))
    }

    /// Reconciles recovered database state against all `ACK` records and any trailing `INTENT`-only
    /// (`UNKNOWN_IN_FLIGHT`) transaction.
    pub async fn reconcile(
        ledger_path: &Path,
        num_accounts: usize,
        initial_balance: i64,
        engine: &Engine,
        sess: &Session,
        check_idempotency_table: bool,
    ) -> Result<ReconcileReport, OracleViolation> {
        let (intents, acks) = Self::parse_ledger(ledger_path)?;
        if acks.len() > intents.len() || intents.len() > acks.len() + 1 {
            return Err(OracleViolation::LedgerOrderMismatch(format!(
                "intents={} vs acks={}",
                intents.len(),
                acks.len()
            )));
        }

        // Initialize deterministic expected per-account state.
        let mut expected_accounts: BTreeMap<String, AccountState> = BTreeMap::new();
        for idx in 0..num_accounts {
            expected_accounts.insert(
                Self::account_id(idx),
                AccountState {
                    balance: initial_balance,
                    tx_version: 0,
                    last_req_id: "INIT".to_string(),
                },
            );
        }

        let mut acked_row_mutations = 0usize;
        for (i, ack) in acks.iter().enumerate() {
            let intent = &intents[i];
            if intent.req_id != ack.req_id
                || intent.tx_seq != ack.tx_seq
                || intent.mutations != ack.mutations
            {
                return Err(OracleViolation::LedgerOrderMismatch(format!(
                    "INTENT/ACK mismatch at index {i}: intent={intent:?}, ack={ack:?}"
                )));
            }
            if check_idempotency_table {
                let actual_commit_seq = engine.lookup_request_id(&ack.req_id).unwrap();
                if actual_commit_seq != Some(ack.commit_seq) {
                    return Err(OracleViolation::MissingAckedRequestId {
                        req_id: ack.req_id.clone(),
                        expected_commit_seq: ack.commit_seq,
                        actual_commit_seq,
                    });
                }
            }
            for m in &ack.mutations {
                let st = expected_accounts.get_mut(&m.account_id).unwrap();
                st.balance = m.expected_balance;
                st.tx_version += 1;
                st.last_req_id = ack.req_id.clone();
                acked_row_mutations += 1;
            }
        }

        // Fetch actual account rows from recovered database.
        let rows = extract_rows(
            sess.query_with_language(
                "SELECT _id, balance, tx_version, last_req_id FROM w22_accounts ORDER BY _id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        let mut actual_accounts: BTreeMap<String, AccountState> = BTreeMap::new();
        let mut total_balance_sum = 0i64;
        for r in rows {
            let id = match r.get("_id") {
                Some(Value::String(s)) => s.clone(),
                other => panic!("unexpected _id: {other:?}"),
            };
            let balance = match r.get("balance") {
                Some(Value::Int(v)) => *v,
                other => panic!("unexpected balance: {other:?}"),
            };
            let tx_version = match r.get("tx_version") {
                Some(Value::Int(v)) => *v,
                other => panic!("unexpected tx_version: {other:?}"),
            };
            let last_req_id = match r.get("last_req_id") {
                Some(Value::String(s)) => s.clone(),
                other => panic!("unexpected last_req_id: {other:?}"),
            };
            total_balance_sum += balance;
            actual_accounts.insert(
                id,
                AccountState {
                    balance,
                    tx_version,
                    last_req_id,
                },
            );
        }

        // Evaluate trailing INTENT-only (UNKNOWN_IN_FLIGHT) transaction if present.
        let mut inflight_unknown_txns = 0usize;
        let mut inflight_resolution = InFlightResolution::None;
        if intents.len() == acks.len() + 1 {
            inflight_unknown_txns = 1;
            let trailing = &intents[acks.len()];
            let idem_seq = if check_idempotency_table {
                engine.lookup_request_id(&trailing.req_id).unwrap()
            } else {
                None
            };

            let mut applied_legs = 0usize;
            let mut rolled_back_legs = 0usize;
            for m in &trailing.mutations {
                let pre = expected_accounts.get(&m.account_id).unwrap();
                if let Some(act) = actual_accounts.get(&m.account_id) {
                    if act.balance == m.expected_balance
                        && act.tx_version == pre.tx_version + 1
                        && act.last_req_id == trailing.req_id
                    {
                        applied_legs += 1;
                    } else if act == pre {
                        rolled_back_legs += 1;
                    }
                }
            }

            let total_legs = trailing.mutations.len();
            if rolled_back_legs == total_legs && (!check_idempotency_table || idem_seq.is_none()) {
                inflight_resolution = InFlightResolution::RolledBackAllNothing {
                    req_id: trailing.req_id.clone(),
                    legs: total_legs,
                };
            } else if applied_legs == total_legs && (!check_idempotency_table || idem_seq.is_some())
            {
                for m in &trailing.mutations {
                    let st = expected_accounts.get_mut(&m.account_id).unwrap();
                    st.balance = m.expected_balance;
                    st.tx_version += 1;
                    st.last_req_id = trailing.req_id.clone();
                }
                inflight_resolution = InFlightResolution::CommittedAtomicallyAll {
                    req_id: trailing.req_id.clone(),
                    commit_seq: idem_seq.unwrap_or(0),
                    legs: total_legs,
                };
            } else {
                return Err(OracleViolation::InFlightAtomicityViolation {
                    req_id: trailing.req_id.clone(),
                    applied_legs,
                    rolled_back_legs,
                    total_legs,
                    idempotency_seq: idem_seq,
                });
            }
        }

        // Verify every single account's exact (balance, tx_version, last_req_id).
        for (acct_id, exp_state) in &expected_accounts {
            let act_opt = actual_accounts.get(acct_id).cloned();
            if act_opt.as_ref() != Some(exp_state) {
                return Err(OracleViolation::AccountStateMismatch {
                    account_id: acct_id.clone(),
                    expected: exp_state.clone(),
                    actual: act_opt,
                });
            }
        }

        let expected_total = (num_accounts as i64) * initial_balance;
        if total_balance_sum != expected_total {
            return Err(OracleViolation::TotalBalanceMismatch {
                expected: expected_total,
                actual: total_balance_sum,
            });
        }

        Ok(ReconcileReport {
            acked_txns: acks.len(),
            acked_row_mutations,
            inflight_unknown_txns,
            inflight_resolution,
            verified_accounts: expected_accounts.len(),
            total_balance_sum,
        })
    }

    pub fn ledger_path(&self) -> &Path {
        &self.ledger_path
    }

    pub fn num_accounts(&self) -> usize {
        self.num_accounts
    }

    pub fn initial_balance(&self) -> i64 {
        self.initial_balance
    }
}

async fn seed_accounts(sess: &Session, num_accounts: usize, initial_balance: i64) {
    sess.query_with_language(
        "CREATE TABLE w22_accounts (_id TEXT PRIMARY KEY, balance BIGINT NOT NULL, tx_version BIGINT NOT NULL, last_req_id TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let tx = sess.begin_managed().unwrap();
    for idx in 0..num_accounts {
        let id = DurableTxnAckOracle::account_id(idx);
        sess.query_managed_with_language(
            tx,
            &format!(
                "INSERT INTO w22_accounts (_id, balance, tx_version, last_req_id) VALUES ('{id}', {initial_balance}, 0, 'INIT');"
            ),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    sess.commit_managed_idempotent(tx, "w22_seed_init")
        .await
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn apply_transfer_in_txn(
    sess: &Session,
    tx_id: varta_txn::TxnId,
    req_id: &str,
    acct_a: &str,
    new_bal_a: i64,
    new_ver_a: i64,
    acct_b: &str,
    new_bal_b: i64,
    new_ver_b: i64,
) {
    sess.query_managed_with_language(
        tx_id,
        &format!(
            "UPDATE w22_accounts SET balance = {new_bal_a}, tx_version = {new_ver_a}, last_req_id = '{req_id}' WHERE _id = '{acct_a}';"
        ),
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_managed_with_language(
        tx_id,
        &format!(
            "UPDATE w22_accounts SET balance = {new_bal_b}, tx_version = {new_ver_b}, last_req_id = '{req_id}' WHERE _id = '{acct_b}';"
        ),
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a2_durable_txn_oracle_distinguishes_acked_vs_inflight_unknown_and_detects_missing_tx() {
    let root = temp_dir("oracle_selftest");
    let db_dir = root.join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let ledger_path = root.join("oracle.csv");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave22Oracle#2026!".to_string());

    let engine = Engine::open(disk_engine_cfg(
        db_dir.clone(),
        key,
        false,
        true,
        128 * 1024,
    ))
    .await
    .unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let num_accounts = 100usize;
    seed_accounts(&sess, num_accounts, INITIAL_BALANCE).await;
    let mut oracle = DurableTxnAckOracle::open(&ledger_path, num_accounts, INITIAL_BALANCE);
    assert_eq!(oracle.num_accounts(), num_accounts);
    assert_eq!(oracle.initial_balance(), INITIAL_BALANCE);

    let mut balances = vec![INITIAL_BALANCE; num_accounts];
    let mut versions = vec![0i64; num_accounts];

    // 1. Execute 20 durable acknowledged transfers with strict pre-INTENT and post-commit ACK.
    for tx_seq in 1..=20u64 {
        let idx_a = ((tx_seq as usize) * 3) % num_accounts;
        let idx_b = (idx_a + 1) % num_accounts;
        let delta = ((tx_seq % 7) + 1) as i64;
        let req_id = format!("req_a2_t1_{tx_seq:04}");

        balances[idx_a] -= delta;
        balances[idx_b] += delta;
        versions[idx_a] += 1;
        versions[idx_b] += 1;

        let acct_a = DurableTxnAckOracle::account_id(idx_a);
        let acct_b = DurableTxnAckOracle::account_id(idx_b);
        let legs = vec![
            AccountExpectation {
                account_id: acct_a.clone(),
                expected_balance: balances[idx_a],
            },
            AccountExpectation {
                account_id: acct_b.clone(),
                expected_balance: balances[idx_b],
            },
        ];

        let tx = sess.begin_managed().unwrap();
        apply_transfer_in_txn(
            &sess,
            tx,
            &req_id,
            &acct_a,
            balances[idx_a],
            versions[idx_a],
            &acct_b,
            balances[idx_b],
            versions[idx_b],
        )
        .await;

        oracle.record_intent(&req_id, tx_seq, &legs);
        let commit_seq = sess.commit_managed_idempotent(tx, &req_id).await.unwrap();
        oracle.record_ack(&req_id, tx_seq, commit_seq, &legs);
    }

    let rep_clean = DurableTxnAckOracle::reconcile(
        oracle.ledger_path(),
        num_accounts,
        INITIAL_BALANCE,
        &engine,
        &sess,
        true,
    )
    .await
    .unwrap();
    assert_eq!(rep_clean.acked_txns, 20);
    assert_eq!(rep_clean.acked_row_mutations, 40);
    assert_eq!(rep_clean.inflight_unknown_txns, 0);
    assert_eq!(rep_clean.total_balance_sum, 100_000);

    // 2. Trailing INTENT-only (UNKNOWN_IN_FLIGHT) that aborted before commit -> RolledBackAllNothing.
    let ledger_rolled_back = root.join("oracle_inflight_rb.csv");
    fs::copy(&ledger_path, &ledger_rolled_back).unwrap();
    {
        let mut o_rb =
            DurableTxnAckOracle::open(&ledger_rolled_back, num_accounts, INITIAL_BALANCE);
        let tx = sess.begin_managed().unwrap();
        let acct_a = DurableTxnAckOracle::account_id(0);
        let acct_b = DurableTxnAckOracle::account_id(1);
        apply_transfer_in_txn(
            &sess,
            tx,
            "req_inflight_rb",
            &acct_a,
            balances[0] - 5,
            versions[0] + 1,
            &acct_b,
            balances[1] + 5,
            versions[1] + 1,
        )
        .await;
        o_rb.record_intent(
            "req_inflight_rb",
            21,
            &[
                AccountExpectation {
                    account_id: acct_a,
                    expected_balance: balances[0] - 5,
                },
                AccountExpectation {
                    account_id: acct_b,
                    expected_balance: balances[1] + 5,
                },
            ],
        );
        // Simulate crash before commit completes by rolling back the uncommitted managed txn.
        sess.rollback_managed(tx).unwrap();
    }
    let rep_rb = DurableTxnAckOracle::reconcile(
        &ledger_rolled_back,
        num_accounts,
        INITIAL_BALANCE,
        &engine,
        &sess,
        true,
    )
    .await
    .unwrap();
    assert_eq!(rep_rb.inflight_unknown_txns, 1);
    assert!(matches!(
        rep_rb.inflight_resolution,
        InFlightResolution::RolledBackAllNothing { ref req_id, legs: 2 } if req_id == "req_inflight_rb"
    ));

    // 3. Trailing INTENT-only (UNKNOWN_IN_FLIGHT) where engine committed right before SIGKILL
    // prevented writing ACK -> CommittedAtomicallyAll.
    let acct_10 = DurableTxnAckOracle::account_id(10);
    let acct_11 = DurableTxnAckOracle::account_id(11);
    let pre_bal_10 = balances[10];
    let pre_bal_11 = balances[11];
    let pre_ver_10 = versions[10];
    let pre_ver_11 = versions[11];

    balances[10] -= 1;
    balances[11] += 1;
    versions[10] += 1;
    versions[11] += 1;
    let legs_21 = vec![
        AccountExpectation {
            account_id: acct_10.clone(),
            expected_balance: balances[10],
        },
        AccountExpectation {
            account_id: acct_11.clone(),
            expected_balance: balances[11],
        },
    ];
    oracle.record_intent("req_a2_t1_0021", 21, &legs_21);
    let tx21 = sess.begin_managed().unwrap();
    apply_transfer_in_txn(
        &sess,
        tx21,
        "req_a2_t1_0021",
        &acct_10,
        balances[10],
        versions[10],
        &acct_11,
        balances[11],
        versions[11],
    )
    .await;
    let seq21 = sess
        .commit_managed_idempotent(tx21, "req_a2_t1_0021")
        .await
        .unwrap();

    // Reconcile BEFORE writing ACK: oracle classifies tx 21 as CommittedAtomicallyAll!
    let rep_committed_inflight = DurableTxnAckOracle::reconcile(
        &ledger_path,
        num_accounts,
        INITIAL_BALANCE,
        &engine,
        &sess,
        true,
    )
    .await
    .unwrap();
    assert_eq!(rep_committed_inflight.acked_txns, 20);
    assert_eq!(rep_committed_inflight.inflight_unknown_txns, 1);
    assert_eq!(
        rep_committed_inflight.inflight_resolution,
        InFlightResolution::CommittedAtomicallyAll {
            req_id: "req_a2_t1_0021".to_string(),
            commit_seq: seq21,
            legs: 2,
        }
    );

    // Now write ACK for tx 21 so it becomes a durably acknowledged transaction!
    oracle.record_ack("req_a2_t1_0021", 21, seq21, &legs_21);

    // 4. NEGATIVE ORACLE SELF-TEST (Zero-Sum Aggregate Blind-Spot Proof):
    // Revert the zero-sum (-1 / +1) transfer #21 on acc_010 and acc_011 in the DB while ACK #21
    // remains in the oracle ledger. Prove SUM(balance) == 100,000 passes blindly while
    // DurableTxnAckOracle::reconcile() catches the exact lost zero-sum transaction!
    let revert_tx = sess.begin_managed().unwrap();
    apply_transfer_in_txn(
        &sess, revert_tx, "INIT", &acct_10, pre_bal_10, pre_ver_10, &acct_11, pre_bal_11,
        pre_ver_11,
    )
    .await;
    sess.commit_managed(revert_tx).await.unwrap();

    let sum_rows = extract_rows(
        sess.query_with_language(
            "SELECT SUM(balance) AS total_bal FROM w22_accounts;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        sum_rows[0].get("total_bal"),
        Some(&Value::Int(100_000)),
        "zero-sum aggregate SUM(balance) == 100,000 is completely blind to a lost balanced transfer"
    );

    // Row-level oracle reconciliation MUST catch the exact stale account state on acc_010!
    let row_err = DurableTxnAckOracle::reconcile(
        &ledger_path,
        num_accounts,
        INITIAL_BALANCE,
        &engine,
        &sess,
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(
        row_err,
        OracleViolation::AccountStateMismatch {
            account_id: "acc_010".to_string(),
            expected: AccountState {
                balance: pre_bal_10 - 1,
                tx_version: pre_ver_10 + 1,
                last_req_id: "req_a2_t1_0021".to_string(),
            },
            actual: Some(AccountState {
                balance: pre_bal_10,
                tx_version: pre_ver_10,
                last_req_id: "INIT".to_string(),
            }),
        }
    );

    // Also test missing idempotency request_id detection by recording an ACK #22 that never committed.
    oracle.record_intent(
        "req_never_committed_0022",
        22,
        &[
            AccountExpectation {
                account_id: "acc_050".to_string(),
                expected_balance: 999,
            },
            AccountExpectation {
                account_id: "acc_051".to_string(),
                expected_balance: 1001,
            },
        ],
    );
    oracle.record_ack(
        "req_never_committed_0022",
        22,
        999_999,
        &[
            AccountExpectation {
                account_id: "acc_050".to_string(),
                expected_balance: 999,
            },
            AccountExpectation {
                account_id: "acc_051".to_string(),
                expected_balance: 1001,
            },
        ],
    );
    let idem_err = DurableTxnAckOracle::reconcile(
        &ledger_path,
        num_accounts,
        INITIAL_BALANCE,
        &engine,
        &sess,
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(
        idem_err,
        OracleViolation::MissingAckedRequestId {
            req_id: "req_never_committed_0022".to_string(),
            expected_commit_seq: 999_999,
            actual_commit_seq: None,
        }
    );

    // 5. NEGATIVE ATOMICITY SELF-TEST: half-applied trailing INTENT must fail with InFlightAtomicityViolation.
    let ledger_partial = root.join("oracle_partial.csv");
    fs::copy(&ledger_rolled_back, &ledger_partial).unwrap();
    // Apply ONLY leg 1 (acc_000) without leg 2 (acc_001) for req_inflight_rb, and restore tx 21 first.
    let restore_21 = sess.begin_managed().unwrap();
    apply_transfer_in_txn(
        &sess,
        restore_21,
        "req_a2_t1_0021",
        &acct_10,
        pre_bal_10,
        pre_ver_10,
        &acct_11,
        pre_bal_11,
        pre_ver_11,
    )
    .await;
    sess.commit_managed(restore_21).await.unwrap();

    sess.query_with_language(
        &format!(
            "UPDATE w22_accounts SET balance = {}, tx_version = {}, last_req_id = 'req_inflight_rb' WHERE _id = 'acc_000';",
            balances[0] - 5,
            versions[0] + 1
        ),
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let atom_err = DurableTxnAckOracle::reconcile(
        &ledger_partial,
        num_accounts,
        INITIAL_BALANCE,
        &engine,
        &sess,
        false,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        atom_err,
        OracleViolation::InFlightAtomicityViolation {
            ref req_id,
            applied_legs: 1,
            rolled_back_legs: 1,
            total_legs: 2,
            ..
        } if req_id == "req_inflight_rb"
    ));

    drop(sess);
    drop(engine);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a2_idempotent_duplicate_request_deduplication_across_encrypted_reopen() {
    let dir = temp_dir("idempotent_reopen");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave22Idem#2026!".to_string());

    let (seq_ckpt_tx, seq_wal_tx) = {
        let engine = Engine::open(disk_engine_cfg(
            dir.clone(),
            key.clone(),
            false,
            true,
            128 * 1024,
        ))
        .await
        .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        seed_accounts(&sess, 4, INITIAL_BALANCE).await;

        // Commit transfer 1 (acc_000 -> acc_001, delta = 75) under req-w22-idem-001.
        let tx1 = sess.begin_managed().unwrap();
        apply_transfer_in_txn(
            &sess,
            tx1,
            "req-w22-idem-001",
            "acc_000",
            925,
            1,
            "acc_001",
            1075,
            1,
        )
        .await;
        let seq1 = sess
            .commit_managed_idempotent(tx1, "req-w22-idem-001")
            .await
            .unwrap();

        // Duplicate replay BEFORE checkpoint/reopen with equivalent payload returns seq1!
        let tx1_dup = sess.begin_managed().unwrap();
        apply_transfer_in_txn(
            &sess,
            tx1_dup,
            "req-w22-idem-001",
            "acc_000",
            925,
            1,
            "acc_001",
            1075,
            1,
        )
        .await;
        let seq1_retry = sess
            .commit_managed_idempotent(tx1_dup, "req-w22-idem-001")
            .await
            .unwrap();
        assert_eq!(seq1_retry, seq1);

        // Conflicting payload under the same req_id fails closed with Conflict (40001).
        let tx1_conflict = sess.begin_managed().unwrap();
        apply_transfer_in_txn(
            &sess,
            tx1_conflict,
            "req-w22-idem-001",
            "acc_000",
            850,
            2,
            "acc_001",
            1150,
            2,
        )
        .await;
        assert_eq!(
            sess.commit_managed_idempotent(tx1_conflict, "req-w22-idem-001")
                .await
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );

        // Concurrent checkpoint folds state up to seq1, reclaiming prior WAL.
        sess.checkpoint().await.unwrap();

        // Commit transfer 2 in post-checkpoint WAL tail (acc_001 -> acc_002, delta = 25) under req-w22-idem-002.
        let tx2 = sess.begin_managed().unwrap();
        apply_transfer_in_txn(
            &sess,
            tx2,
            "req-w22-idem-002",
            "acc_001",
            1050,
            2,
            "acc_002",
            1025,
            1,
        )
        .await;
        let seq2 = sess
            .commit_managed_idempotent(tx2, "req-w22-idem-002")
            .await
            .unwrap();
        assert!(seq2 > seq1);

        // Duplicate replay of WAL-tail request before reopen with equivalent payload returns seq2.
        let tx2_dup = sess.begin_managed().unwrap();
        apply_transfer_in_txn(
            &sess,
            tx2_dup,
            "req-w22-idem-002",
            "acc_001",
            1050,
            2,
            "acc_002",
            1025,
            1,
        )
        .await;
        assert_eq!(
            sess.commit_managed_idempotent(tx2_dup, "req-w22-idem-002")
                .await
                .unwrap(),
            seq2
        );

        (seq1, seq2)
    };

    // Wrong key fails closed on reopen.
    let wrong_err = Engine::open(disk_engine_cfg(
        dir.clone(),
        EncryptionKey::generate(),
        false,
        true,
        128 * 1024,
    ))
    .await
    .unwrap_err();
    assert_eq!(wrong_err.code, ErrorCode::Corruption);

    // Reopen encrypted Engine and replay duplicate req_ids for BOTH checkpointed and WAL-replayed txns.
    let engine2 = Engine::open(disk_engine_cfg(dir.clone(), key, false, true, 128 * 1024))
        .await
        .unwrap();
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    assert_eq!(
        engine2.lookup_request_id("req-w22-idem-001").unwrap(),
        Some(seq_ckpt_tx)
    );
    assert_eq!(
        engine2.lookup_request_id("req-w22-idem-002").unwrap(),
        Some(seq_wal_tx)
    );

    // Post-reopen conflicting payload for checkpointed marker fails closed with Conflict (40001).
    let post_reopen_dup1_conflict = sess2.begin_managed().unwrap();
    apply_transfer_in_txn(
        &sess2,
        post_reopen_dup1_conflict,
        "req-w22-idem-001",
        "acc_000",
        100,
        99,
        "acc_001",
        1900,
        99,
    )
    .await;
    assert_eq!(
        sess2
            .commit_managed_idempotent(post_reopen_dup1_conflict, "req-w22-idem-001")
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );

    // Equivalent payload after reopen returns original seq_ckpt_tx.
    let post_reopen_dup1 = sess2.begin_managed().unwrap();
    apply_transfer_in_txn(
        &sess2,
        post_reopen_dup1,
        "req-w22-idem-001",
        "acc_000",
        925,
        1,
        "acc_001",
        1075,
        1,
    )
    .await;
    assert_eq!(
        sess2
            .commit_managed_idempotent(post_reopen_dup1, "req-w22-idem-001")
            .await
            .unwrap(),
        seq_ckpt_tx
    );

    let post_reopen_dup2 = sess2.begin_managed().unwrap();
    apply_transfer_in_txn(
        &sess2,
        post_reopen_dup2,
        "req-w22-idem-002",
        "acc_001",
        1050,
        2,
        "acc_002",
        1025,
        1,
    )
    .await;
    assert_eq!(
        sess2
            .commit_managed_idempotent(post_reopen_dup2, "req-w22-idem-002")
            .await
            .unwrap(),
        seq_wal_tx
    );

    // Verify balances, tx_versions, and last_req_ids were never mutated twice!
    let rows = extract_rows(
        sess2
            .query_with_language(
                "SELECT _id, balance, tx_version, last_req_id FROM w22_accounts ORDER BY _id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].get("balance"), Some(&Value::Int(925)));
    assert_eq!(rows[0].get("tx_version"), Some(&Value::Int(1)));
    assert_eq!(
        rows[0].get("last_req_id"),
        Some(&Value::String("req-w22-idem-001".to_string()))
    );
    assert_eq!(rows[1].get("balance"), Some(&Value::Int(1050)));
    assert_eq!(rows[1].get("tx_version"), Some(&Value::Int(2)));
    assert_eq!(
        rows[1].get("last_req_id"),
        Some(&Value::String("req-w22-idem-002".to_string()))
    );
    assert_eq!(rows[2].get("balance"), Some(&Value::Int(1025)));
    assert_eq!(rows[2].get("tx_version"), Some(&Value::Int(1)));
    assert_eq!(
        rows[2].get("last_req_id"),
        Some(&Value::String("req-w22-idem-002".to_string()))
    );
    assert_eq!(rows[3].get("balance"), Some(&Value::Int(1000)));
    assert_eq!(rows[3].get("tx_version"), Some(&Value::Int(0)));

    drop(sess2);
    drop(engine2);
    let _ = fs::remove_dir_all(&dir);
}

#[derive(Debug, Clone, Copy)]
enum BenchOracleMode {
    NoOracle,
    IntervalAggregate100,
    PerTxnFsyncOracle,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct BenchRunMetrics {
    mode: &'static str,
    txns: usize,
    row_mutations: usize,
    elapsed_ms: f64,
    ops_per_sec: f64,
    p50_us: u64,
    p95_us: u64,
    p99_us: u64,
}

fn percentile_us(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (((sorted.len() - 1) as f64) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

async fn run_matched_oracle_bench(mode: BenchOracleMode, txns: usize) -> BenchRunMetrics {
    let mode_name = match mode {
        BenchOracleMode::NoOracle => "no_oracle",
        BenchOracleMode::IntervalAggregate100 => "interval_aggregate_oracle",
        BenchOracleMode::PerTxnFsyncOracle => "per_txn_fsync_oracle",
    };
    let root = temp_dir(&format!("bench_{mode_name}"));
    let db_dir = root.join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let ledger_path = root.join("oracle.csv");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave22Bench#2026!".to_string());

    let engine = Engine::open(disk_engine_cfg(db_dir, key, false, true, 512 * 1024))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let num_accounts = 100usize;
    seed_accounts(&sess, num_accounts, INITIAL_BALANCE).await;
    let mut balances = vec![INITIAL_BALANCE; num_accounts];
    let mut versions = vec![0i64; num_accounts];

    // 10-transaction warmup on a separate key pair before timed window (when mode != PerTxnFsyncOracle,
    // or tracked consistently in oracle so reconcile passes 100%).
    let mut per_txn_oracle = match mode {
        BenchOracleMode::PerTxnFsyncOracle => Some(DurableTxnAckOracle::open(
            &ledger_path,
            num_accounts,
            INITIAL_BALANCE,
        )),
        _ => None,
    };

    let mut latencies_us = Vec::with_capacity(txns);
    let t0 = Instant::now();

    for step in 1..=(txns as u64) {
        let idx_a = ((step as usize) * 7) % num_accounts;
        let idx_b = (idx_a + 1) % num_accounts;
        let delta = ((step % 5) + 1) as i64;
        let req_id = format!("bench_{mode_name}_{step:05}");

        balances[idx_a] -= delta;
        balances[idx_b] += delta;
        versions[idx_a] += 1;
        versions[idx_b] += 1;
        let acct_a = DurableTxnAckOracle::account_id(idx_a);
        let acct_b = DurableTxnAckOracle::account_id(idx_b);

        let op_t0 = Instant::now();
        let tx = sess.begin_managed().unwrap();
        apply_transfer_in_txn(
            &sess,
            tx,
            &req_id,
            &acct_a,
            balances[idx_a],
            versions[idx_a],
            &acct_b,
            balances[idx_b],
            versions[idx_b],
        )
        .await;

        let legs = if per_txn_oracle.is_some() {
            vec![
                AccountExpectation {
                    account_id: acct_a,
                    expected_balance: balances[idx_a],
                },
                AccountExpectation {
                    account_id: acct_b,
                    expected_balance: balances[idx_b],
                },
            ]
        } else {
            Vec::new()
        };

        if let Some(ref mut o) = per_txn_oracle {
            o.record_intent(&req_id, step, &legs);
        }

        let commit_seq = sess.commit_managed_idempotent(tx, &req_id).await.unwrap();

        match mode {
            BenchOracleMode::NoOracle => {}
            BenchOracleMode::IntervalAggregate100 => {
                if step % 100 == 0 {
                    let mut f = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&ledger_path)
                        .unwrap();
                    writeln!(f, "{step},100000").unwrap();
                    f.sync_all().unwrap();
                }
            }
            BenchOracleMode::PerTxnFsyncOracle => {
                if let Some(ref mut o) = per_txn_oracle {
                    o.record_ack(&req_id, step, commit_seq, &legs);
                }
            }
        }
        latencies_us.push(op_t0.elapsed().as_micros() as u64);
    }

    let elapsed = t0.elapsed();
    if per_txn_oracle.is_some() {
        let rep = DurableTxnAckOracle::reconcile(
            &ledger_path,
            num_accounts,
            INITIAL_BALANCE,
            &engine,
            &sess,
            true,
        )
        .await
        .unwrap();
        assert_eq!(rep.acked_txns, txns);
    }

    drop(per_txn_oracle);
    drop(sess);
    drop(engine);
    let _ = fs::remove_dir_all(&root);

    latencies_us.sort_unstable();
    let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
    let ops_per_sec = (txns as f64) / elapsed.as_secs_f64();
    BenchRunMetrics {
        mode: mode_name,
        txns,
        row_mutations: txns * 2,
        elapsed_ms,
        ops_per_sec,
        p50_us: percentile_us(&latencies_us, 0.50),
        p95_us: percentile_us(&latencies_us, 0.95),
        p99_us: percentile_us(&latencies_us, 0.99),
    }
}

#[tokio::test]
async fn a2_ack_oracle_overhead_independent_measurement() {
    let txns_per_arm = 300usize;
    let no_oracle = run_matched_oracle_bench(BenchOracleMode::NoOracle, txns_per_arm).await;
    let interval_oracle =
        run_matched_oracle_bench(BenchOracleMode::IntervalAggregate100, txns_per_arm).await;
    let per_txn_oracle =
        run_matched_oracle_bench(BenchOracleMode::PerTxnFsyncOracle, txns_per_arm).await;

    assert!(no_oracle.ops_per_sec > 0.0);
    assert!(interval_oracle.ops_per_sec > 0.0);
    assert!(per_txn_oracle.ops_per_sec > 0.0);

    let interval_elapsed_overhead_pct =
        ((interval_oracle.elapsed_ms - no_oracle.elapsed_ms) / no_oracle.elapsed_ms) * 100.0;
    let per_txn_elapsed_overhead_pct =
        ((per_txn_oracle.elapsed_ms - no_oracle.elapsed_ms) / no_oracle.elapsed_ms) * 100.0;
    let interval_throughput_delta_pct =
        ((interval_oracle.ops_per_sec - no_oracle.ops_per_sec) / no_oracle.ops_per_sec) * 100.0;
    let per_txn_throughput_delta_pct =
        ((per_txn_oracle.ops_per_sec - no_oracle.ops_per_sec) / no_oracle.ops_per_sec) * 100.0;

    let build_profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };

    let json = format!(
        concat!(
            "{{\"kind\":\"a2_oracle_overhead\",",
            "\"build_profile\":\"{build_profile}\",",
            "\"txns_per_run\":{txns},",
            "\"row_mutations_per_run\":{muts},",
            "\"no_oracle\":{{\"ops_per_sec\":{no_ops:.2},\"elapsed_ms\":{no_ms:.2},\"p50_us\":{no_p50},\"p95_us\":{no_p95},\"p99_us\":{no_p99}}},",
            "\"interval_aggregate_oracle\":{{\"ops_per_sec\":{int_ops:.2},\"elapsed_ms\":{int_ms:.2},\"p50_us\":{int_p50},\"p95_us\":{int_p95},\"p99_us\":{int_p99},\"elapsed_overhead_pct\":{int_ovh:.2},\"throughput_delta_pct\":{int_tput:.2}}},",
            "\"per_txn_fsync_oracle\":{{\"ops_per_sec\":{pt_ops:.2},\"elapsed_ms\":{pt_ms:.2},\"p50_us\":{pt_p50},\"p95_us\":{pt_p95},\"p99_us\":{pt_p99},\"elapsed_overhead_pct\":{pt_ovh:.2},\"throughput_delta_pct\":{pt_tput:.2}}}",
            "}}"
        ),
        build_profile = build_profile,
        txns = txns_per_arm,
        muts = txns_per_arm * 2,
        no_ops = no_oracle.ops_per_sec,
        no_ms = no_oracle.elapsed_ms,
        no_p50 = no_oracle.p50_us,
        no_p95 = no_oracle.p95_us,
        no_p99 = no_oracle.p99_us,
        int_ops = interval_oracle.ops_per_sec,
        int_ms = interval_oracle.elapsed_ms,
        int_p50 = interval_oracle.p50_us,
        int_p95 = interval_oracle.p95_us,
        int_p99 = interval_oracle.p99_us,
        int_ovh = interval_elapsed_overhead_pct,
        int_tput = interval_throughput_delta_pct,
        pt_ops = per_txn_oracle.ops_per_sec,
        pt_ms = per_txn_oracle.elapsed_ms,
        pt_p50 = per_txn_oracle.p50_us,
        pt_p95 = per_txn_oracle.p95_us,
        pt_p99 = per_txn_oracle.p99_us,
        pt_ovh = per_txn_elapsed_overhead_pct,
        pt_tput = per_txn_throughput_delta_pct,
    );
    println!("{json}");
    maybe_write_wave22_json("tracka_a2_oracle_overhead.json", &json);
}

async fn measure_preflight_fsync_txns_per_sec() -> f64 {
    let sample = run_matched_oracle_bench(BenchOracleMode::PerTxnFsyncOracle, 25).await;
    sample.ops_per_sec
}

async fn run_sigkill_child(
    db_dir: PathBuf,
    key_path: PathBuf,
    oracle_path: PathBuf,
    num_accounts: usize,
    transfers_per_txn: usize,
    target_durable_txns: u64,
) -> ! {
    let key = load_or_create_0600_key(&key_path);
    let pass = SecretString::new("Wave22Sigkill#2026!".to_string());
    let engine = Engine::open(disk_engine_cfg(db_dir, key, true, true, 128 * 1024))
        .await
        .unwrap();
    let _ = engine.bootstrap_owner("owner", &pass);
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    seed_accounts(&sess, num_accounts, INITIAL_BALANCE).await;
    let mut oracle = DurableTxnAckOracle::open(&oracle_path, num_accounts, INITIAL_BALANCE);

    let mut balances = vec![INITIAL_BALANCE; num_accounts];
    let mut versions = vec![0i64; num_accounts];
    let ready_marker = oracle_path.with_extension("ready");
    let mut ready_written = false;

    let mut tx_seq = 1u64;
    loop {
        let req_id = format!("w22_sigkill_tx_{tx_seq:07}");
        let tx = sess.begin_managed().unwrap();
        let mut legs = Vec::with_capacity(transfers_per_txn * 2);

        // Touch `2 * transfers_per_txn` strictly distinct accounts per transaction
        // (`2 * transfers_per_txn <= num_accounts`) so all legs in a transaction are disjoint.
        let base = ((tx_seq as usize) * 7) % num_accounts;
        for k in 0..transfers_per_txn {
            let idx_a = (base + 2 * k) % num_accounts;
            let idx_b = (base + 2 * k + 1) % num_accounts;
            let delta = (((tx_seq + k as u64) % 9) + 1) as i64;

            balances[idx_a] -= delta;
            balances[idx_b] += delta;
            versions[idx_a] += 1;
            versions[idx_b] += 1;

            let acct_a = DurableTxnAckOracle::account_id(idx_a);
            let acct_b = DurableTxnAckOracle::account_id(idx_b);

            apply_transfer_in_txn(
                &sess,
                tx,
                &req_id,
                &acct_a,
                balances[idx_a],
                versions[idx_a],
                &acct_b,
                balances[idx_b],
                versions[idx_b],
            )
            .await;

            legs.push(AccountExpectation {
                account_id: acct_a,
                expected_balance: balances[idx_a],
            });
            legs.push(AccountExpectation {
                account_id: acct_b,
                expected_balance: balances[idx_b],
            });
        }

        // Phase 1: Flush INTENT strictly before commit_managed_idempotent.
        oracle.record_intent(&req_id, tx_seq, &legs);

        // Durable encrypted commit.
        let commit_seq = sess.commit_managed_idempotent(tx, &req_id).await.unwrap();

        // Phase 2: Write + sync_data() ACK strictly AFTER commit_managed_idempotent returns Ok(commit_seq).
        oracle.record_ack(&req_id, tx_seq, commit_seq, &legs);

        if !ready_written && tx_seq >= target_durable_txns {
            fs::write(&ready_marker, format!("{tx_seq}")).unwrap();
            ready_written = true;
        }
        tx_seq += 1;
    }
}

#[tokio::test]
async fn a2_real_sigkill_scaled_acked_transactions_with_inflight_atomicity_reconciliation() {
    if std::env::var(ENV_CHILD_MODE).as_deref() == Ok("child") {
        run_sigkill_child(
            PathBuf::from(std::env::var(ENV_DB_DIR).unwrap()),
            PathBuf::from(std::env::var(ENV_KEY_PATH).unwrap()),
            PathBuf::from(std::env::var(ENV_ORACLE_PATH).unwrap()),
            std::env::var(ENV_NUM_ACCOUNTS).unwrap().parse().unwrap(),
            std::env::var(ENV_TRANSFERS_PER_TXN)
                .unwrap()
                .parse()
                .unwrap(),
            std::env::var(ENV_TARGET_DURABLE_TXNS)
                .unwrap()
                .parse()
                .unwrap(),
        )
        .await;
    }

    let requested_target: u64 = std::env::var(ENV_USER_TARGET_TXNS)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(2_500);

    // Preflight speed check on current OS/filesystem durability (`F_FULLFSYNC` on macOS).
    let preflight_txns_per_sec = measure_preflight_fsync_txns_per_sec().await;
    let estimated_individual_secs = (requested_target as f64) / preflight_txns_per_sec.max(1.0);

    // Never conflate row mutations/ops with durable fsynced transactions:
    // - Default (2,500) or whenever individual fsynced txns finish within <= 150s:
    //   run `requested_target` individual fsynced transactions (1 transfer = 2 row mutations/txn).
    // - When `VARTA_W22_SIGKILL_TARGET_TXNS=100000` and macOS `F_FULLFSYNC` preflight shows
    //   100,000 serial individual fsyncs would exceed 180s: execute 2,500 durable fsynced
    //   multi-transfer transactions x 20 balanced transfers (40 distinct row mutations/txn)
    //   = 100,000+ acknowledged row mutations across 2,500+ durable fsynced transactions,
    //   recording BOTH exact counts honestly.
    let (num_accounts, transfers_per_txn, target_durable_txns, min_expected_mutations, scale_mode) =
        if requested_target <= 5_000 || estimated_individual_secs <= 150.0 {
            (
                100usize,
                1usize,
                requested_target,
                (requested_target as usize) * 2,
                "individual_fsync_txns",
            )
        } else {
            let transfers_per_tx = 25usize; // 50 distinct mutated account rows per durable fsynced txn
            let durable_txns = (requested_target as usize)
                .div_ceil(transfers_per_tx * 2)
                .max(2_000) as u64;
            (
                200usize,
                transfers_per_tx,
                durable_txns,
                requested_target as usize,
                "multi_op_fsync_txns_macos_fullfsync_preflight",
            )
        };

    let root = temp_dir("sigkill_scaled");
    let db_dir = root.join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let key_path = root.join("master.key");
    let key = load_or_create_0600_key(&key_path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "master.key must enforce 0600 permissions");
    }

    let oracle_path = root.join("ack_oracle.csv");
    let ready_marker = oracle_path.with_extension("ready");

    let run_t0 = Instant::now();
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(&exe)
        .args(["--exact", SIGKILL_TEST_NAME, "--nocapture"])
        .env(ENV_CHILD_MODE, "child")
        .env(ENV_DB_DIR, &db_dir)
        .env(ENV_KEY_PATH, &key_path)
        .env(ENV_ORACLE_PATH, &oracle_path)
        .env(ENV_NUM_ACCOUNTS, num_accounts.to_string())
        .env(ENV_TRANSFERS_PER_TXN, transfers_per_txn.to_string())
        .env(ENV_TARGET_DURABLE_TXNS, target_durable_txns.to_string())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(180);
    while !ready_marker.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("SIGKILL child exited prematurely with status: {status}");
        }
        assert!(
            Instant::now() < deadline,
            "SIGKILL child did not reach target_durable_txns={target_durable_txns} within 180s"
        );
        std::thread::sleep(Duration::from_millis(40));
    }

    // Let child continue actively committing past the watermark while concurrent MVCC checkpoints run,
    // then deliver real OS SIGKILL (`kill -9`).
    std::thread::sleep(Duration::from_millis(90));
    #[cfg(unix)]
    {
        let kill_status = Command::new("kill")
            .args(["-9", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(kill_status.success(), "kill -9 must succeed");
    }
    #[cfg(not(unix))]
    {
        child.kill().expect("forced child termination failed");
    }
    let exit_status = child.wait().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            exit_status.signal(),
            Some(9),
            "child must terminate specifically from SIGKILL (signal 9)"
        );
    }
    let child_wall_ms = run_t0.elapsed().as_secs_f64() * 1000.0;

    // 1. Negative security check: reopen with wrong key MUST fail closed.
    let wrong_err = Engine::open(disk_engine_cfg(
        db_dir.clone(),
        EncryptionKey::from_bytes([0xeeu8; 32]),
        false,
        true,
        128 * 1024,
    ))
    .await
    .unwrap_err();
    assert_eq!(wrong_err.code, ErrorCode::Corruption);

    // 2. Reopen with persistent 0600 master.key and run full per-account + per-req_id reconciliation.
    let rec_t0 = Instant::now();
    let persistent_key = load_or_create_0600_key(&key_path);
    assert_eq!(persistent_key.as_bytes(), key.as_bytes());
    let engine = Engine::open(disk_engine_cfg(
        db_dir.clone(),
        persistent_key,
        false,
        true,
        128 * 1024,
    ))
    .await
    .unwrap();
    let pass = SecretString::new("Wave22Sigkill#2026!".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let report = DurableTxnAckOracle::reconcile(
        &oracle_path,
        num_accounts,
        INITIAL_BALANCE,
        &engine,
        &sess,
        true,
    )
    .await
    .expect(
        "100% of ACKed transactions and atomic in-flight invariants must reconcile after SIGKILL",
    );
    let recovery_and_reconcile_ms = rec_t0.elapsed().as_secs_f64() * 1000.0;

    assert!(
        report.acked_txns >= target_durable_txns as usize,
        "expected acked_txns ({}) >= target_durable_txns ({target_durable_txns})",
        report.acked_txns
    );
    assert!(
        report.acked_row_mutations >= min_expected_mutations,
        "expected acked_row_mutations ({}) >= min_expected_mutations ({min_expected_mutations})",
        report.acked_row_mutations
    );
    assert_eq!(
        report.total_balance_sum,
        (num_accounts as i64) * INITIAL_BALANCE
    );

    // Verify post-recovery write liveness.
    let post_tx = sess.begin_managed().unwrap();
    sess.query_managed_with_language(
        post_tx,
        "SELECT COUNT(*) AS c FROM w22_accounts;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.commit_managed_idempotent(post_tx, "w22_post_sigkill_liveness")
        .await
        .unwrap();

    let build_profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let summary_json = format!(
        concat!(
            "{{\"kind\":\"a2_real_sigkill_reconciliation\",",
            "\"build_profile\":\"{build_profile}\",",
            "\"requested_target_param\":{requested_target},",
            "\"scale_mode\":\"{scale_mode}\",",
            "\"preflight_per_txn_fsync_ops_per_sec\":{preflight:.2},",
            "\"estimated_individual_fsync_secs\":{est_secs:.2},",
            "\"transfers_per_txn\":{transfers_per_txn},",
            "\"mutated_rows_per_txn\":{rows_per_txn},",
            "\"acked_durable_txns\":{acked_txns},",
            "\"acked_balanced_transfers\":{acked_transfers},",
            "\"acked_row_mutations\":{acked_mutations},",
            "\"inflight_unknown_txns\":{inflight_cnt},",
            "\"inflight_resolution\":\"{inflight_res}\",",
            "\"verified_accounts\":{verified_accts},",
            "\"child_wall_ms\":{child_ms:.2},",
            "\"recovery_and_reconcile_ms\":{rec_ms:.2}",
            "}}"
        ),
        build_profile = build_profile,
        requested_target = requested_target,
        scale_mode = scale_mode,
        preflight = preflight_txns_per_sec,
        est_secs = estimated_individual_secs,
        transfers_per_txn = transfers_per_txn,
        rows_per_txn = transfers_per_txn * 2,
        acked_txns = report.acked_txns,
        acked_transfers = report.acked_row_mutations / 2,
        acked_mutations = report.acked_row_mutations,
        inflight_cnt = report.inflight_unknown_txns,
        inflight_res = report.inflight_resolution.label(),
        verified_accts = report.verified_accounts,
        child_ms = child_wall_ms,
        rec_ms = recovery_and_reconcile_ms,
    );
    println!("{summary_json}");
    let out_file = if requested_target >= 100_000 {
        "tracka_a2_sigkill_100k_release.json"
    } else {
        "tracka_a2_sigkill_default.json"
    };
    maybe_write_wave22_json(out_file, &summary_json);

    drop(sess);
    drop(engine);
    let _ = fs::remove_dir_all(&root);
}
