//! Deterministic banking and KV replicated state machine for `M16-A`.

use crate::types::{
    ApplyOutcome, CommandOp, ConsensusCommand, ConsensusError, ConsensusResponse, Decimal128,
    DiskFaultController, LogIndex, PrincipalRole, Term,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::Ordering;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct SerializableState {
    accounts: Vec<(String, String, Decimal128)>,
    kv: Vec<(String, String, Vec<u8>)>,
    dedup: Vec<(String, String, u64, ConsensusResponse)>,
    #[serde(default)]
    dedup_order: Vec<(String, String)>,
    outflow_rules: Vec<(String, Decimal128)>,
    daily_outflow: Vec<(String, String, Decimal128)>,
    applied_ops: Vec<(String, String, CommandOp)>,
    audit_seq: u64,
    cdc_seq: u64,
    #[serde(default)]
    diagnostic_audit_seq: u64,
    #[serde(default)]
    evicted_before_hlc_ms: u64,
}

/// Deterministic replicated state machine with exact `Decimal128` double-entry accounting,
/// tenant isolation, RBAC enforcement, `VartaRules`, `VartaUndo`, and idempotency deduplication.
#[derive(Debug, Default, Clone)]
pub struct BankingStateMachine {
    pub accounts: BTreeMap<(String, String), Decimal128>,
    pub kv: BTreeMap<(String, String), Vec<u8>>,
    pub dedup: BTreeMap<(String, String), (u64, ConsensusResponse)>,
    pub dedup_order: VecDeque<(String, String)>,
    pub outflow_rules: BTreeMap<String, Decimal128>,
    pub daily_outflow: BTreeMap<(String, String), Decimal128>,
    pub applied_ops: BTreeMap<(String, String), CommandOp>,
    pub audit_seq: u64,
    pub cdc_seq: u64,
    pub diagnostic_audit_seq: u64,
    pub evicted_before_hlc_ms: u64,
    pub max_dedup_entries: usize,
    #[cfg(feature = "mutation_test")]
    pub mutations: crate::types::MutationFlags,
}

impl BankingStateMachine {
    pub fn new(max_dedup_entries: usize) -> Self {
        Self {
            max_dedup_entries,
            ..Default::default()
        }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, ConsensusError> {
        let snap = SerializableState {
            accounts: self
                .accounts
                .iter()
                .map(|((t, a), v)| (t.clone(), a.clone(), *v))
                .collect(),
            kv: self
                .kv
                .iter()
                .map(|((t, k), v)| (t.clone(), k.clone(), v.clone()))
                .collect(),
            dedup: self
                .dedup
                .iter()
                .map(|((t, r), (d, resp))| (t.clone(), r.clone(), *d, resp.clone()))
                .collect(),
            dedup_order: self.dedup_order.iter().cloned().collect(),
            outflow_rules: self
                .outflow_rules
                .iter()
                .map(|(t, v)| (t.clone(), *v))
                .collect(),
            daily_outflow: self
                .daily_outflow
                .iter()
                .map(|((t, a), v)| (t.clone(), a.clone(), *v))
                .collect(),
            applied_ops: self
                .applied_ops
                .iter()
                .map(|((t, r), op)| (t.clone(), r.clone(), op.clone()))
                .collect(),
            audit_seq: self.audit_seq,
            cdc_seq: self.cdc_seq,
            diagnostic_audit_seq: self.diagnostic_audit_seq,
            evicted_before_hlc_ms: self.evicted_before_hlc_ms,
        };
        serde_json::to_vec(&snap)
            .map_err(|e| ConsensusError::Internal(format!("serialize SM state: {e}")))
    }

    pub fn from_bytes(bytes: &[u8], max_dedup_entries: usize) -> Result<Self, ConsensusError> {
        if bytes.is_empty() {
            return Ok(Self::new(max_dedup_entries));
        }
        let snap: SerializableState = serde_json::from_slice(bytes)
            .map_err(|e| ConsensusError::CorruptData(format!("deserialize SM state: {e}")))?;
        let mut sm = Self::new(max_dedup_entries);
        for (t, a, v) in snap.accounts {
            sm.accounts.insert((t, a), v);
        }
        for (t, k, v) in snap.kv {
            sm.kv.insert((t, k), v);
        }
        for (t, r, d, resp) in snap.dedup {
            let k = (t, r);
            if snap.dedup_order.is_empty() {
                sm.dedup_order.push_back(k.clone());
            }
            sm.dedup.insert(k, (d, resp));
        }
        for k in snap.dedup_order {
            if sm.dedup.contains_key(&k) {
                sm.dedup_order.push_back(k);
            }
        }
        for (t, v) in snap.outflow_rules {
            sm.outflow_rules.insert(t, v);
        }
        for (t, a, v) in snap.daily_outflow {
            sm.daily_outflow.insert((t, a), v);
        }
        for (t, r, op) in snap.applied_ops {
            sm.applied_ops.insert((t, r), op);
        }
        sm.audit_seq = snap.audit_seq;
        sm.cdc_seq = snap.cdc_seq;
        sm.diagnostic_audit_seq = snap.diagnostic_audit_seq;
        sm.evicted_before_hlc_ms = snap.evicted_before_hlc_ms;
        Ok(sm)
    }

    /// Check RBAC authorization prior to Raft proposal and at state-machine apply.
    pub fn check_rbac(principal: PrincipalRole, op: &CommandOp) -> Result<(), ConsensusError> {
        match (principal, op) {
            (PrincipalRole::Anonymous, _) => Err(ConsensusError::Unauthorized(
                "anonymous principal cannot propose mutations".into(),
            )),
            (PrincipalRole::Auditor, CommandOp::Noop) => Ok(()),
            (PrincipalRole::Auditor, _) => Err(ConsensusError::Unauthorized(
                "auditor role is read-only".into(),
            )),
            _ => Ok(()),
        }
    }

    /// Apply a committed command deterministically at `(index, term)`.
    pub fn apply(
        &mut self,
        index: LogIndex,
        term: Term,
        cmd: &ConsensusCommand,
        faults: &DiskFaultController,
    ) -> Result<ConsensusResponse, ConsensusError> {
        if Self::check_rbac(cmd.principal, &cmd.op).is_err() {
            return Ok(ConsensusResponse {
                index,
                term,
                outcome: ApplyOutcome::Unauthorized,
                hlc_ts: cmd.hlc_ts,
                balances: BTreeMap::new(),
                audit_seq: self.audit_seq,
                cdc_seq: self.cdc_seq,
            });
        }

        let dkey = (cmd.tenant_id.clone(), cmd.request_id.clone());
        let digest = cmd.op_digest();

        #[cfg(feature = "mutation_test")]
        let skip_dedup = self.mutations.mut04_dup_apply;
        #[cfg(not(feature = "mutation_test"))]
        let skip_dedup = false;

        if !skip_dedup {
            if let Some((prev_digest, prev_resp)) = self.dedup.get(&dkey) {
                if *prev_digest != digest {
                    return Ok(ConsensusResponse {
                        index,
                        term,
                        outcome: ApplyOutcome::IdempotencyConflict,
                        hlc_ts: cmd.hlc_ts,
                        balances: BTreeMap::new(),
                        audit_seq: self.audit_seq,
                        cdc_seq: self.cdc_seq,
                    });
                }
                return Ok(prev_resp.clone());
            }
            if self.evicted_before_hlc_ms > 0
                && cmd.hlc_ts.physical_ms <= self.evicted_before_hlc_ms
            {
                return Ok(ConsensusResponse {
                    index,
                    term,
                    outcome: ApplyOutcome::RetentionWindowExpired,
                    hlc_ts: cmd.hlc_ts,
                    balances: BTreeMap::new(),
                    audit_seq: self.audit_seq,
                    cdc_seq: self.cdc_seq,
                });
            }
        }

        if faults.fail_next_audit_sink.swap(false, Ordering::SeqCst) {
            #[cfg(feature = "mutation_test")]
            if self.mutations.mut08_audit_cdc_loss {
                // Mutant swallows audit sink failure
            } else {
                return Err(ConsensusError::StorageIo(
                    "injected audit sink failure".into(),
                ));
            }
            #[cfg(not(feature = "mutation_test"))]
            return Err(ConsensusError::StorageIo(
                "injected audit sink failure".into(),
            ));
        }
        if faults.fail_next_cdc_sink.swap(false, Ordering::SeqCst) {
            #[cfg(feature = "mutation_test")]
            if self.mutations.mut08_audit_cdc_loss {
                // Mutant swallows CDC sink failure
            } else {
                return Err(ConsensusError::StorageIo(
                    "injected cdc sink failure".into(),
                ));
            }
            #[cfg(not(feature = "mutation_test"))]
            return Err(ConsensusError::StorageIo(
                "injected cdc sink failure".into(),
            ));
        }

        let outcome = match &cmd.op {
            CommandOp::Put { key, value } => {
                self.kv
                    .insert((cmd.tenant_id.clone(), key.clone()), value.clone());
                ApplyOutcome::Applied
            }
            CommandOp::Delete { key } => {
                self.kv.remove(&(cmd.tenant_id.clone(), key.clone()));
                ApplyOutcome::Applied
            }
            CommandOp::Noop => ApplyOutcome::Applied,
            CommandOp::FundAccount { account, amount } => {
                if amount.is_negative() {
                    ApplyOutcome::RuleRejected {
                        reason: "negative fund amount".into(),
                    }
                } else {
                    let bal = self
                        .accounts
                        .entry((cmd.tenant_id.clone(), account.clone()))
                        .or_insert(Decimal128::ZERO);
                    *bal = bal.checked_add(*amount)?;
                    ApplyOutcome::Applied
                }
            }
            CommandOp::Withdraw { account, amount } => {
                if !amount.is_positive() {
                    ApplyOutcome::RuleRejected {
                        reason: "withdraw amount must be positive".into(),
                    }
                } else {
                    let bal = self
                        .accounts
                        .get(&(cmd.tenant_id.clone(), account.clone()))
                        .copied()
                        .unwrap_or(Decimal128::ZERO);
                    if bal < *amount {
                        ApplyOutcome::InsufficientFunds
                    } else {
                        self.accounts.insert(
                            (cmd.tenant_id.clone(), account.clone()),
                            bal.checked_sub(*amount)?,
                        );
                        ApplyOutcome::Applied
                    }
                }
            }
            CommandOp::Transfer {
                from,
                to,
                amount,
                fee_account,
                fee_amount,
            } => {
                if !amount.is_positive() || fee_amount.is_negative() {
                    ApplyOutcome::RuleRejected {
                        reason: "invalid transfer or fee amount".into(),
                    }
                } else {
                    let total_debit = amount.checked_add(*fee_amount)?;
                    let rule_violated = if let Some(limit) = self.outflow_rules.get(&cmd.tenant_id)
                    {
                        let used = self
                            .daily_outflow
                            .get(&(cmd.tenant_id.clone(), from.clone()))
                            .copied()
                            .unwrap_or(Decimal128::ZERO);
                        used.checked_add(total_debit)? > *limit
                    } else {
                        false
                    };
                    if rule_violated {
                        ApplyOutcome::RuleRejected {
                            reason: "exceeds max_daily_outflow".into(),
                        }
                    } else {
                        let from_bal = self
                            .accounts
                            .get(&(cmd.tenant_id.clone(), from.clone()))
                            .copied()
                            .unwrap_or(Decimal128::ZERO);
                        if from_bal < total_debit {
                            ApplyOutcome::InsufficientFunds
                        } else {
                            self.accounts.insert(
                                (cmd.tenant_id.clone(), from.clone()),
                                from_bal.checked_sub(total_debit)?,
                            );
                            #[cfg(feature = "mutation_test")]
                            let skip_credit = self.mutations.mut07_partial_ledger_posting;
                            #[cfg(not(feature = "mutation_test"))]
                            let skip_credit = false;

                            if !skip_credit {
                                let to_bal = self
                                    .accounts
                                    .entry((cmd.tenant_id.clone(), to.clone()))
                                    .or_insert(Decimal128::ZERO);
                                *to_bal = to_bal.checked_add(*amount)?;
                            }
                            if fee_amount.is_positive() {
                                let fee_acct = fee_account
                                    .clone()
                                    .unwrap_or_else(|| "fee_clearing".to_string());
                                let fbal = self
                                    .accounts
                                    .entry((cmd.tenant_id.clone(), fee_acct))
                                    .or_insert(Decimal128::ZERO);
                                *fbal = fbal.checked_add(*fee_amount)?;
                            }
                            let used = self
                                .daily_outflow
                                .entry((cmd.tenant_id.clone(), from.clone()))
                                .or_insert(Decimal128::ZERO);
                            *used = used.checked_add(total_debit)?;
                            ApplyOutcome::Applied
                        }
                    }
                }
            }
            CommandOp::SetOutflowRule { max_daily_outflow } => {
                self.outflow_rules
                    .insert(cmd.tenant_id.clone(), *max_daily_outflow);
                ApplyOutcome::Applied
            }
            CommandOp::VartaUndo { orig_request_id } => {
                let orig_key = (cmd.tenant_id.clone(), orig_request_id.clone());
                match self.applied_ops.get(&orig_key).cloned() {
                    Some(CommandOp::Transfer {
                        from,
                        to,
                        amount,
                        fee_account,
                        fee_amount,
                    }) => {
                        let total = amount.checked_add(fee_amount)?;
                        let to_bal = self
                            .accounts
                            .entry((cmd.tenant_id.clone(), to))
                            .or_insert(Decimal128::ZERO);
                        *to_bal = to_bal.checked_sub(amount)?;
                        if fee_amount.is_positive() {
                            let fee_acct =
                                fee_account.unwrap_or_else(|| "fee_clearing".to_string());
                            let fbal = self
                                .accounts
                                .entry((cmd.tenant_id.clone(), fee_acct))
                                .or_insert(Decimal128::ZERO);
                            *fbal = fbal.checked_sub(fee_amount)?;
                        }
                        let from_bal = self
                            .accounts
                            .entry((cmd.tenant_id.clone(), from))
                            .or_insert(Decimal128::ZERO);
                        *from_bal = from_bal.checked_add(total)?;
                        ApplyOutcome::Applied
                    }
                    _ => ApplyOutcome::NotFound,
                }
            }
            CommandOp::AccrueInterest { apr_bps } => {
                let keys: Vec<(String, String)> = self
                    .accounts
                    .keys()
                    .filter(|(t, _)| t == &cmd.tenant_id)
                    .cloned()
                    .collect();
                for k in keys {
                    if let Some(bal) = self.accounts.get_mut(&k) {
                        let interest = bal.interest_daily_half_even(*apr_bps)?;
                        *bal = bal.checked_add(interest)?;
                    }
                }
                ApplyOutcome::Applied
            }
        };

        if outcome == ApplyOutcome::Applied {
            self.applied_ops.insert(dkey.clone(), cmd.op.clone());
            #[cfg(feature = "mutation_test")]
            let omit_audit = self.mutations.mut08_audit_cdc_loss;
            #[cfg(not(feature = "mutation_test"))]
            let omit_audit = false;
            if !omit_audit {
                if matches!(cmd.op, CommandOp::Noop) {
                    // Internal/quorum-probe Noop records only on the diagnostic stream,
                    // never as a business audit or business CDC event.
                    self.diagnostic_audit_seq += 1;
                } else {
                    self.audit_seq += 1;
                    self.cdc_seq += 1;
                }
            }
        }

        let resp = ConsensusResponse {
            index,
            term,
            outcome,
            hlc_ts: cmd.hlc_ts,
            balances: self.tenant_balances(&cmd.tenant_id),
            audit_seq: self.audit_seq,
            cdc_seq: self.cdc_seq,
        };

        // DEF-05(c): Bound dedup table deterministically via FIFO eviction and advance
        // the retention watermark so evicted requests cannot silently execute as new txns.
        while self.dedup.len() >= self.max_dedup_entries {
            if let Some(oldest_key) = self.dedup_order.pop_front() {
                if let Some((_, evicted_resp)) = self.dedup.remove(&oldest_key) {
                    self.evicted_before_hlc_ms = self
                        .evicted_before_hlc_ms
                        .max(evicted_resp.hlc_ts.physical_ms);
                }
            } else {
                break;
            }
        }
        self.dedup_order.push_back(dkey.clone());
        self.dedup.insert(dkey, (digest, resp.clone()));
        Ok(resp)
    }

    pub fn tenant_balances(&self, tenant_id: &str) -> BTreeMap<String, Decimal128> {
        let mut out = BTreeMap::new();
        for ((t, acct), bal) in &self.accounts {
            if t == tenant_id {
                out.insert(acct.clone(), *bal);
            }
        }
        out
    }

    pub fn tenant_sum(&self, tenant_id: &str) -> Decimal128 {
        let mut sum = 0i128;
        for ((t, _), bal) in &self.accounts {
            if t == tenant_id {
                sum += bal.0;
            }
        }
        Decimal128(sum)
    }
}
