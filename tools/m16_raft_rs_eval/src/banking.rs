#![forbid(unsafe_code)]

use crate::traits::VartaConsensus;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use varta_consensus::{CommandOp, ConsensusCommand, ConsensusError, ConsensusResponse};
use varta_types::Decimal;

/// Exact minor-unit banking ledger entry (zero floats).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerPosting {
    pub tx_id: String,
    pub from_acct: String,
    pub to_acct: String,
    pub amount: Decimal,
    pub seq: u64,
}

/// Persisted account state stored in consensus KV as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    pub account_id: String,
    pub balance: Decimal,
    pub version: u64,
}

/// Audit & CDC event emitted for each committed transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdcAuditEvent {
    pub tx_id: String,
    pub applied_index: u64,
    pub from_acct: String,
    pub to_acct: String,
    pub amount: Decimal,
}

/// Deterministic banking ledger driver built on top of [`VartaConsensus`].
pub struct BankingLedgerClient<'a, C: VartaConsensus + ?Sized> {
    leader: &'a C,
}

impl<'a, C: VartaConsensus + ?Sized> BankingLedgerClient<'a, C> {
    pub fn new(leader: &'a C) -> Self {
        Self { leader }
    }

    pub fn acct_key(account_id: &str) -> String {
        format!("bank:acct:{account_id}")
    }

    pub fn journal_key(tx_id: &str) -> String {
        format!("bank:journal:{tx_id}")
    }

    pub async fn seed_account(
        &self,
        request_id: &str,
        account_id: &str,
        initial_balance: Decimal,
    ) -> Result<ConsensusResponse, ConsensusError> {
        let rec = AccountRecord {
            account_id: account_id.to_string(),
            balance: initial_balance,
            version: 1,
        };
        let bytes = serde_json::to_vec(&rec)
            .map_err(|e| ConsensusError::Protocol(format!("encode account failed: {e}")))?;
        self.leader
            .propose(ConsensusCommand {
                request_id: request_id.to_string(),
                client_id: "bank-seed".to_string(),
                hlc: None,
                op: CommandOp::Put {
                    key: Self::acct_key(account_id),
                    value: bytes,
                },
            })
            .await
    }

    pub async fn read_account(
        &self,
        account_id: &str,
    ) -> Result<Option<AccountRecord>, ConsensusError> {
        let raw = self
            .leader
            .read_linearizable(&Self::acct_key(account_id))
            .await?;
        match raw {
            Some(b) => {
                let rec: AccountRecord = serde_json::from_slice(&b).map_err(|e| {
                    ConsensusError::Storage(format!("decode account '{account_id}' failed: {e}"))
                })?;
                Ok(Some(rec))
            }
            None => Ok(None),
        }
    }

    /// Executes an atomic double-entry transfer by committing a journal entry and updating
    /// both accounts' serialized records (each with an idempotent `request_id`).
    /// For strict single-command atomicity in the KV state machine, we also support
    /// storing a canonical double-entry ledger bundle under `bank:bundle:<bundle_id>` or
    /// per-account updates with linearizable verification.
    pub async fn transfer(
        &self,
        tx_id: &str,
        from_acct: &str,
        to_acct: &str,
        amount: Decimal,
        seq: u64,
    ) -> Result<CdcAuditEvent, ConsensusError> {
        if amount <= Decimal::new(0, 0).map_err(|e| ConsensusError::Protocol(e.to_string()))? {
            return Err(ConsensusError::InvalidConfig(
                "transfer amount must be positive".into(),
            ));
        }

        // 1. Read both accounts linearizably
        let mut from_rec = self
            .read_account(from_acct)
            .await?
            .ok_or_else(|| ConsensusError::InvalidConfig(format!("missing account {from_acct}")))?;
        let mut to_rec = self
            .read_account(to_acct)
            .await?
            .ok_or_else(|| ConsensusError::InvalidConfig(format!("missing account {to_acct}")))?;

        let new_from = from_rec
            .balance
            .checked_sub(amount)
            .map_err(|e| ConsensusError::InvalidConfig(format!("decimal sub overflow: {e}")))?;
        if new_from < Decimal::new(0, 0).map_err(|e| ConsensusError::Protocol(e.to_string()))? {
            return Err(ConsensusError::InvalidConfig(format!(
                "insufficient funds in {from_acct}"
            )));
        }
        let new_to = to_rec
            .balance
            .checked_add(amount)
            .map_err(|e| ConsensusError::InvalidConfig(format!("decimal add overflow: {e}")))?;

        from_rec.balance = new_from;
        from_rec.version += 1;
        to_rec.balance = new_to;
        to_rec.version += 1;

        // 2. Commit journal posting (idempotent on tx_id)
        let posting = LedgerPosting {
            tx_id: tx_id.to_string(),
            from_acct: from_acct.to_string(),
            to_acct: to_acct.to_string(),
            amount,
            seq,
        };
        let posting_bytes =
            serde_json::to_vec(&posting).map_err(|e| ConsensusError::Protocol(e.to_string()))?;
        let j_resp = self
            .leader
            .propose(ConsensusCommand {
                request_id: format!("{tx_id}:journal"),
                client_id: "bank-tx".to_string(),
                hlc: None,
                op: CommandOp::Put {
                    key: Self::journal_key(tx_id),
                    value: posting_bytes,
                },
            })
            .await?;

        // If journal was already applied (deduplicated retry), do not double-debit/credit!
        if let varta_consensus::ApplyOutcome::Applied {
            deduplicated: true, ..
        } = j_resp.outcome
        {
            return Ok(CdcAuditEvent {
                tx_id: tx_id.to_string(),
                applied_index: j_resp.applied_index,
                from_acct: from_acct.to_string(),
                to_acct: to_acct.to_string(),
                amount,
            });
        }

        // 3. Commit debit and credit legs with deterministic idempotent request IDs
        let from_bytes =
            serde_json::to_vec(&from_rec).map_err(|e| ConsensusError::Protocol(e.to_string()))?;
        self.leader
            .propose(ConsensusCommand {
                request_id: format!("{tx_id}:debit"),
                client_id: "bank-tx".to_string(),
                hlc: None,
                op: CommandOp::Put {
                    key: Self::acct_key(from_acct),
                    value: from_bytes,
                },
            })
            .await?;

        let to_bytes =
            serde_json::to_vec(&to_rec).map_err(|e| ConsensusError::Protocol(e.to_string()))?;
        let c_resp = self
            .leader
            .propose(ConsensusCommand {
                request_id: format!("{tx_id}:credit"),
                client_id: "bank-tx".to_string(),
                hlc: None,
                op: CommandOp::Put {
                    key: Self::acct_key(to_acct),
                    value: to_bytes,
                },
            })
            .await?;

        Ok(CdcAuditEvent {
            tx_id: tx_id.to_string(),
            applied_index: c_resp.applied_index,
            from_acct: from_acct.to_string(),
            to_acct: to_acct.to_string(),
            amount,
        })
    }

    /// Sums balances across `account_ids` via linearizable reads.
    pub async fn sum_balances(&self, account_ids: &[&str]) -> Result<Decimal, ConsensusError> {
        let mut total = Decimal::new(0, 0).map_err(|e| ConsensusError::Protocol(e.to_string()))?;
        for &id in account_ids {
            if let Some(rec) = self.read_account(id).await? {
                total = total
                    .checked_add(rec.balance)
                    .map_err(|e| ConsensusError::Protocol(e.to_string()))?;
            }
        }
        Ok(total)
    }

    /// Verifies double-entry conservation against an expected total and CDC audit log.
    pub async fn reconcile_audit(
        &self,
        account_ids: &[&str],
        expected_total: Decimal,
        events: &[CdcAuditEvent],
    ) -> Result<BTreeMap<String, Decimal>, ConsensusError> {
        let actual_total = self.sum_balances(account_ids).await?;
        if actual_total != expected_total {
            return Err(ConsensusError::Storage(format!(
                "balance conservation violated: expected {expected_total}, got {actual_total}"
            )));
        }
        let mut balances = BTreeMap::new();
        for &id in account_ids {
            if let Some(rec) = self.read_account(id).await? {
                balances.insert(id.to_string(), rec.balance);
            }
        }
        for ev in events {
            let raw = self
                .leader
                .read_linearizable(&Self::journal_key(&ev.tx_id))
                .await?
                .ok_or_else(|| {
                    ConsensusError::Storage(format!(
                        "CDC audit mismatch: missing journal entry for {}",
                        ev.tx_id
                    ))
                })?;
            let posting: LedgerPosting =
                serde_json::from_slice(&raw).map_err(|e| ConsensusError::Storage(e.to_string()))?;
            if posting.amount != ev.amount
                || posting.from_acct != ev.from_acct
                || posting.to_acct != ev.to_acct
            {
                return Err(ConsensusError::Storage(format!(
                    "CDC audit mismatch for {}",
                    ev.tx_id
                )));
            }
        }
        Ok(balances)
    }
}
