#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic
)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use varta_consensus::types::{
    ApplyOutcome, CommandOp, ConsensusBudgets, ConsensusCommand, ConsensusError, Decimal128,
    DiskFaultController, HlcTimestamp, PrincipalRole,
};
use varta_consensus::{ConsensusNodeConfig, RaftRsConsensusNode, VartaConsensus};

/// Independent sequentialized reference oracle for banking correctness (`C02`).
#[derive(Debug, Default, Clone)]
pub struct LedgerOracle {
    /// `(tenant_id, account) -> Decimal128`
    pub accounts: BTreeMap<(String, String), Decimal128>,
    /// `(tenant_id, request_id) -> (op_digest, ApplyOutcome)`
    pub dedup: BTreeMap<(String, String), (u64, ApplyOutcome)>,
    /// `tenant_id -> max_daily_outflow`
    pub outflow_rules: BTreeMap<String, Decimal128>,
    /// `(tenant_id, account) -> cumulative_outflow`
    pub daily_outflow: BTreeMap<(String, String), Decimal128>,
    /// `(tenant_id, request_id) -> CommandOp` for VartaUndo reversal
    pub applied_ops: BTreeMap<(String, String), CommandOp>,
    /// Total funded capital per tenant.
    pub total_capital: BTreeMap<String, Decimal128>,
    pub audit_count: u64,
    pub cdc_count: u64,
}

impl LedgerOracle {
    pub fn apply(&mut self, cmd: &ConsensusCommand) -> ApplyOutcome {
        // RBAC check
        match (&cmd.principal, &cmd.op) {
            (PrincipalRole::Anonymous, _) => return ApplyOutcome::Unauthorized,
            (PrincipalRole::Auditor, CommandOp::Noop) => {}
            (PrincipalRole::Auditor, _) => return ApplyOutcome::Unauthorized,
            _ => {}
        }

        let dkey = (cmd.tenant_id.clone(), cmd.request_id.clone());
        let digest = cmd.op_digest();
        if let Some((prev_digest, prev_outcome)) = self.dedup.get(&dkey) {
            if *prev_digest != digest {
                return ApplyOutcome::IdempotencyConflict;
            }
            return prev_outcome.clone();
        }

        let outcome = match &cmd.op {
            CommandOp::Put { .. } | CommandOp::Delete { .. } | CommandOp::Noop => {
                ApplyOutcome::Applied
            }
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
                    *bal = Decimal128(bal.0 + amount.0);
                    let cap = self
                        .total_capital
                        .entry(cmd.tenant_id.clone())
                        .or_insert(Decimal128::ZERO);
                    *cap = Decimal128(cap.0 + amount.0);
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
                            Decimal128(bal.0 - amount.0),
                        );
                        let cap = self
                            .total_capital
                            .entry(cmd.tenant_id.clone())
                            .or_insert(Decimal128::ZERO);
                        *cap = Decimal128(cap.0 - amount.0);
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
                    let total_debit = Decimal128(amount.0 + fee_amount.0);
                    if let Some(limit) = self.outflow_rules.get(&cmd.tenant_id) {
                        let used = self
                            .daily_outflow
                            .get(&(cmd.tenant_id.clone(), from.clone()))
                            .copied()
                            .unwrap_or(Decimal128::ZERO);
                        if used.0 + total_debit.0 > limit.0 {
                            let res = ApplyOutcome::RuleRejected {
                                reason: "exceeds max_daily_outflow".into(),
                            };
                            self.dedup.insert(dkey, (digest, res.clone()));
                            return res;
                        }
                    }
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
                            Decimal128(from_bal.0 - total_debit.0),
                        );
                        let to_bal = self
                            .accounts
                            .entry((cmd.tenant_id.clone(), to.clone()))
                            .or_insert(Decimal128::ZERO);
                        *to_bal = Decimal128(to_bal.0 + amount.0);
                        if fee_amount.is_positive() {
                            let fee_acct = fee_account
                                .clone()
                                .unwrap_or_else(|| "fee_clearing".to_string());
                            let fbal = self
                                .accounts
                                .entry((cmd.tenant_id.clone(), fee_acct))
                                .or_insert(Decimal128::ZERO);
                            *fbal = Decimal128(fbal.0 + fee_amount.0);
                        }
                        let used = self
                            .daily_outflow
                            .entry((cmd.tenant_id.clone(), from.clone()))
                            .or_insert(Decimal128::ZERO);
                        *used = Decimal128(used.0 + total_debit.0);
                        ApplyOutcome::Applied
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
                        let total = Decimal128(amount.0 + fee_amount.0);
                        let to_bal = self
                            .accounts
                            .entry((cmd.tenant_id.clone(), to))
                            .or_insert(Decimal128::ZERO);
                        *to_bal = Decimal128(to_bal.0 - amount.0);
                        if fee_amount.is_positive() {
                            let fee_acct =
                                fee_account.unwrap_or_else(|| "fee_clearing".to_string());
                            let fbal = self
                                .accounts
                                .entry((cmd.tenant_id.clone(), fee_acct))
                                .or_insert(Decimal128::ZERO);
                            *fbal = Decimal128(fbal.0 - fee_amount.0);
                        }
                        let from_bal = self
                            .accounts
                            .entry((cmd.tenant_id.clone(), from))
                            .or_insert(Decimal128::ZERO);
                        *from_bal = Decimal128(from_bal.0 + total.0);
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
                        if let Ok(interest) = bal.interest_daily_half_even(*apr_bps) {
                            *bal = Decimal128(bal.0 + interest.0);
                            let cap = self
                                .total_capital
                                .entry(cmd.tenant_id.clone())
                                .or_insert(Decimal128::ZERO);
                            *cap = Decimal128(cap.0 + interest.0);
                        }
                    }
                }
                ApplyOutcome::Applied
            }
        };

        self.dedup.insert(dkey.clone(), (digest, outcome.clone()));
        if outcome == ApplyOutcome::Applied {
            self.applied_ops.insert(dkey, cmd.op.clone());
            if !matches!(cmd.op, CommandOp::Noop) {
                self.audit_count += 1;
                self.cdc_count += 1;
            }
        }
        outcome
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

pub fn make_node_config(
    base_dir: &Path,
    node_id: u64,
    voters: Vec<u64>,
    peer_addrs: BTreeMap<u64, String>,
) -> ConsensusNodeConfig {
    ConsensusNodeConfig {
        cluster_id: 1001,
        group_id: 1,
        node_id,
        epoch: 1,
        voters,
        learners: vec![],
        data_dir: base_dir.join(format!("node-{node_id}")),
        encryption_key: [0x42u8; 32],
        peer_addrs,
        election_tick: 20,
        heartbeat_tick: 3,
        tick_interval_ms: 50,
        proposal_timeout_ms: 10000,
        budgets: ConsensusBudgets::default(),
    }
}

pub fn make_cmd(
    tenant_id: &str,
    request_id: &str,
    principal: PrincipalRole,
    op: CommandOp,
) -> ConsensusCommand {
    ConsensusCommand {
        request_id: request_id.to_string(),
        tenant_id: tenant_id.to_string(),
        principal,
        hlc_ts: HlcTimestamp {
            physical_ms: 1_700_000_000_000,
            logical: 0,
        },
        op,
    }
}

pub async fn start_3n_cluster(
    base_dir: &Path,
) -> Result<Vec<(u64, Arc<RaftRsConsensusNode>, Arc<DiskFaultController>)>, ConsensusError> {
    // Allocate 3 ephemeral loopback ports by binding and immediately dropping TcpListeners.
    let mut addrs = BTreeMap::new();
    for id in [1u64, 2, 3] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|e| ConsensusError::Internal(e.to_string()))?;
        let port = listener
            .local_addr()
            .map_err(|e| ConsensusError::Internal(e.to_string()))?
            .port();
        addrs.insert(id, format!("127.0.0.1:{port}"));
    }

    let mut nodes = Vec::new();
    for id in [1u64, 2, 3] {
        let cfg = make_node_config(base_dir, id, vec![1, 2, 3], addrs.clone());
        let faults = Arc::new(DiskFaultController::default());
        let node = Arc::new(RaftRsConsensusNode::open(cfg, Arc::clone(&faults)).await?);
        nodes.push((id, node, faults));
    }
    Ok(nodes)
}

pub async fn wait_for_leader(
    nodes: &[(u64, Arc<RaftRsConsensusNode>, Arc<DiskFaultController>)],
) -> Result<usize, ConsensusError> {
    for _ in 0..400 {
        for (idx, (_, n, _)) in nodes.iter().enumerate() {
            if let Ok(m) = n.status().await {
                if m.role == varta_consensus::types::NodeRole::Leader {
                    return Ok(idx);
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    Err(ConsensusError::ProposalTimeout)
}
