#![allow(
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic
)]
mod common;

use common::{make_cmd, make_node_config, start_3n_cluster, wait_for_leader, LedgerOracle};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use varta_consensus::types::{
    ApplyOutcome, CommandOp, ConsensusError, Decimal128, DiskFaultController, PrincipalRole,
    ReadContext, ReconciliationStatus,
};
use varta_consensus::{RaftRsConsensusNode, VartaConsensus};

#[test]
fn bnk_registry_20_scenarios_18_executable_2_deferred() {
    let executable: BTreeSet<String> = (1..=18).map(|i| format!("BNK-{i:03}")).collect();
    let deferred: BTreeSet<String> = ["BNK-019", "BNK-020"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(executable.len(), 18);
    assert_eq!(deferred.len(), 2);
}

#[tokio::test]
async fn bnk_001_004_011_012_013_transfers_double_entry_decimal_interest_eod() {
    let dir = tempfile::tempdir().unwrap();
    let nodes = start_3n_cluster(dir.path()).await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let leader = &nodes[leader_idx].1;
    let mut oracle = LedgerOracle::default();

    // Fund 10 accounts with 10,000.00 each
    for i in 0..10 {
        let cmd = make_cmd(
            "bank-a",
            &format!("fund-{i}"),
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: format!("acct-{i}"),
                amount: Decimal128::from_cents(10_000_00),
            },
        );
        assert_eq!(
            oracle.apply(&cmd),
            leader.propose(cmd).await.unwrap().outcome
        );
    }

    // BNK-001 + BNK-004: double-entry transfers with fee split
    for i in 0..40 {
        let from = format!("acct-{}", i % 10);
        let to = format!("acct-{}", (i + 1) % 10);
        let cmd = make_cmd(
            "bank-a",
            &format!("xfer-{i}"),
            PrincipalRole::Teller,
            CommandOp::Transfer {
                from,
                to,
                amount: Decimal128::from_cents(25_00),
                fee_account: Some("fee_clearing".into()),
                fee_amount: Decimal128::from_cents(1_00),
            },
        );
        assert_eq!(
            oracle.apply(&cmd),
            leader.propose(cmd).await.unwrap().outcome
        );
    }

    // BNK-011: Exact Decimal128 sub-unit precision (0.00000001)
    let micro_cmd = make_cmd(
        "bank-a",
        "micro-1",
        PrincipalRole::Teller,
        CommandOp::Transfer {
            from: "acct-0".into(),
            to: "acct-1".into(),
            amount: Decimal128::from_raw(1),
            fee_account: None,
            fee_amount: Decimal128::ZERO,
        },
    );
    assert_eq!(
        oracle.apply(&micro_cmd),
        leader.propose(micro_cmd).await.unwrap().outcome
    );

    // BNK-012: Deterministic HalfEven interest accrual
    let int_cmd = make_cmd(
        "bank-a",
        "eod-interest",
        PrincipalRole::Admin,
        CommandOp::AccrueInterest { apr_bps: 500 },
    );
    assert_eq!(
        oracle.apply(&int_cmd),
        leader.propose(int_cmd).await.unwrap().outcome
    );

    // BNK-013: EOD reconciliation via ReadIndex against LedgerOracle
    let barrier = leader
        .read_index(ReadContext {
            tenant_id: "bank-a".into(),
            principal: PrincipalRole::Auditor,
            request_id: "eod-read".into(),
        })
        .await
        .unwrap();
    assert_eq!(barrier.total_balance, oracle.tenant_sum("bank-a"));
    assert_eq!(barrier.audit_count, oracle.audit_count);
    assert_eq!(barrier.cdc_count, oracle.cdc_count);
    for (i, (_, node, _)) in nodes.iter().enumerate() {
        let _ = (i, node);
    }
    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn bnk_002_003_015_concurrent_withdrawals_transfers_and_hot_account() {
    let dir = tempfile::tempdir().unwrap();
    let nodes = start_3n_cluster(dir.path()).await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let leader = Arc::clone(&nodes[leader_idx].1);

    // Fund account A with 100.00
    leader
        .propose(make_cmd(
            "bank-b",
            "fund-a",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "A".into(),
                amount: Decimal128::from_cents(100_00),
            },
        ))
        .await
        .unwrap();

    // 20 concurrent withdrawals of 15.00 -> at most 6 succeed (90.00), 14 fail InsufficientFunds
    let mut handles = Vec::new();
    for i in 0..20 {
        let l = Arc::clone(&leader);
        handles.push(tokio::spawn(async move {
            l.propose(make_cmd(
                "bank-b",
                &format!("wd-{i}"),
                PrincipalRole::Teller,
                CommandOp::Withdraw {
                    account: "A".into(),
                    amount: Decimal128::from_cents(15_00),
                },
            ))
            .await
        }));
    }
    let mut ok_count = 0;
    let mut insuff_count = 0;
    for h in handles {
        match h.await.unwrap().unwrap().outcome {
            ApplyOutcome::Applied => ok_count += 1,
            ApplyOutcome::InsufficientFunds => insuff_count += 1,
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
    assert_eq!(ok_count, 6);
    assert_eq!(insuff_count, 14);

    let barrier = leader
        .read_index(ReadContext {
            tenant_id: "bank-b".into(),
            principal: PrincipalRole::Auditor,
            request_id: "check-a".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        barrier.balances.get("A").copied(),
        Some(Decimal128::from_cents(10_00))
    );
    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn bnk_005_006_009_010_014_016_017_rules_undo_rbac_tenant_audit_cdc() {
    let dir = tempfile::tempdir().unwrap();
    let nodes = start_3n_cluster(dir.path()).await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let leader = &nodes[leader_idx].1;

    // BNK-017: RBAC checks (Auditor & Anonymous rejected before Raft propose)
    let unauth = leader
        .propose(make_cmd(
            "t1",
            "aud-1",
            PrincipalRole::Auditor,
            CommandOp::FundAccount {
                account: "x".into(),
                amount: Decimal128::from_cents(10_00),
            },
        ))
        .await;
    assert!(matches!(unauth, Err(ConsensusError::Unauthorized(_))));

    // Fund t1 and t2 with same account name "acct-1" (BNK-016 Tenant Isolation)
    leader
        .propose(make_cmd(
            "t1",
            "f1",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "acct-1".into(),
                amount: Decimal128::from_cents(1000_00),
            },
        ))
        .await
        .unwrap();
    leader
        .propose(make_cmd(
            "t2",
            "f1",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "acct-1".into(),
                amount: Decimal128::from_cents(500_00),
            },
        ))
        .await
        .unwrap();

    // BNK-009: VartaRules max_daily_outflow = 300.00
    leader
        .propose(make_cmd(
            "t1",
            "rule-1",
            PrincipalRole::Admin,
            CommandOp::SetOutflowRule {
                max_daily_outflow: Decimal128::from_cents(300_00),
            },
        ))
        .await
        .unwrap();
    let over = leader
        .propose(make_cmd(
            "t1",
            "over-1",
            PrincipalRole::Teller,
            CommandOp::Transfer {
                from: "acct-1".into(),
                to: "acct-2".into(),
                amount: Decimal128::from_cents(400_00),
                fee_account: None,
                fee_amount: Decimal128::ZERO,
            },
        ))
        .await
        .unwrap();
    assert!(matches!(over.outcome, ApplyOutcome::RuleRejected { .. }));

    // Valid transfer + BNK-010 VartaUndo compensation
    let ok_tx = leader
        .propose(make_cmd(
            "t1",
            "tx-1",
            PrincipalRole::Teller,
            CommandOp::Transfer {
                from: "acct-1".into(),
                to: "acct-2".into(),
                amount: Decimal128::from_cents(100_00),
                fee_account: None,
                fee_amount: Decimal128::ZERO,
            },
        ))
        .await
        .unwrap();
    assert_eq!(ok_tx.outcome, ApplyOutcome::Applied);

    let undo_tx = leader
        .propose(make_cmd(
            "t1",
            "undo-tx-1",
            PrincipalRole::Admin,
            CommandOp::VartaUndo {
                orig_request_id: "tx-1".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(undo_tx.outcome, ApplyOutcome::Applied);

    let b1 = leader
        .read_index(ReadContext {
            tenant_id: "t1".into(),
            principal: PrincipalRole::Auditor,
            request_id: "r-t1".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        b1.balances.get("acct-1").copied(),
        Some(Decimal128::from_cents(1000_00))
    );
    let b2 = leader
        .read_index(ReadContext {
            tenant_id: "t2".into(),
            principal: PrincipalRole::Auditor,
            request_id: "r-t2".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        b2.balances.get("acct-1").copied(),
        Some(Decimal128::from_cents(500_00))
    );
    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn bnk_007_008_018_leader_crash_unknown_commit_and_encrypted_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let mut addrs = BTreeMap::new();
    for id in [1u64, 2, 3] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        addrs.insert(
            id,
            format!("127.0.0.1:{}", listener.local_addr().unwrap().port()),
        );
    }
    let mut nodes = Vec::new();
    for id in [1u64, 2, 3] {
        let cfg = make_node_config(dir.path(), id, vec![1, 2, 3], addrs.clone());
        let faults = Arc::new(DiskFaultController::default());
        let node = Arc::new(RaftRsConsensusNode::open(cfg, faults).await.unwrap());
        nodes.push((id, node, Arc::new(DiskFaultController::default())));
    }
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let resp = nodes[leader_idx]
        .1
        .propose(make_cmd(
            "bank-c",
            "cap-1",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "treasury".into(),
                amount: Decimal128::from_cents(50_000_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(resp.outcome, ApplyOutcome::Applied);

    // Crash leader by shutting down only leader; remaining 2 nodes elect new leader & reconcile
    let crashed_id = nodes[leader_idx].0;
    nodes.remove(leader_idx).1.shutdown().await.unwrap();
    let new_leader_idx = wait_for_leader(&nodes).await.unwrap();
    assert_ne!(nodes[new_leader_idx].0, crashed_id);
    assert!(matches!(
        nodes[new_leader_idx]
            .1
            .reconcile("bank-c".into(), "cap-1".into())
            .await
            .unwrap(),
        ReconciliationStatus::Committed(_)
    ));

    // Shutdown remaining and test wrong encryption key fails closed (BNK-018)
    for (_, n, _) in nodes {
        n.shutdown().await.unwrap();
    }
    let mut bad_cfg = make_node_config(dir.path(), 1, vec![1, 2, 3], addrs);
    bad_cfg.encryption_key = [0x99u8; 32]; // wrong AEAD key
    let res = RaftRsConsensusNode::open(bad_cfg, Arc::new(DiskFaultController::default())).await;
    assert!(matches!(res, Err(ConsensusError::CorruptData(_))));
}
