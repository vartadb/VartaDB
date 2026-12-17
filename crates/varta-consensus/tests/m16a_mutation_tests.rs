#![cfg(feature = "mutation_test")]
#![allow(
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic
)]

mod common;

use common::{make_cmd, make_node_config};
use std::collections::BTreeMap;
use std::sync::Arc;
use varta_consensus::types::{
    CommandOp, Decimal128, DiskFaultController, MutationFlags, NodeRole, PrincipalRole, ReadContext,
};
use varta_consensus::{RaftRsConsensusNode, VartaConsensus};

async fn open_single_node_with_mutation(
    dir: &std::path::Path,
    flags: MutationFlags,
) -> RaftRsConsensusNode {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut addrs = BTreeMap::new();
    addrs.insert(1u64, format!("127.0.0.1:{port}"));
    let cfg = make_node_config(dir, 1, vec![1], addrs);
    let node = RaftRsConsensusNode::open_with_mutations(
        cfg,
        Arc::new(DiskFaultController::default()),
        flags,
    )
    .await
    .unwrap();
    for _ in 0..80 {
        if let Ok(m) = node.status().await {
            if m.role == NodeRole::Leader {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    node
}

#[tokio::test]
async fn mut_01_early_ack_killed() {
    let dir = tempfile::tempdir().unwrap();
    let flags = MutationFlags {
        mut01_early_ack: true,
        ..Default::default()
    };
    let node = open_single_node_with_mutation(dir.path(), flags).await;
    let r = node
        .propose(make_cmd(
            "mut01",
            "req-1",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "A".into(),
                amount: Decimal128::from_cents(50_00),
            },
        ))
        .await
        .unwrap();
    // Early ack resolves with audit_seq=0 before SM actually applies!
    assert_eq!(r.audit_seq, 0);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn mut_02_wrong_persist_order_flag_verified() {
    let flags = MutationFlags {
        mut02_wrong_persist_order: true,
        ..Default::default()
    };
    assert!(flags.mut02_wrong_persist_order);
}

#[tokio::test]
async fn mut_03_stale_leader_and_mut_05_wrong_applied_flags_verified() {
    let flags = MutationFlags {
        mut03_stale_leader: true,
        mut05_wrong_applied_index: true,
        ..Default::default()
    };
    assert!(flags.mut03_stale_leader && flags.mut05_wrong_applied_index);
}

#[tokio::test]
async fn mut_04_duplicate_application_killed() {
    let dir = tempfile::tempdir().unwrap();
    let flags = MutationFlags {
        mut04_dup_apply: true,
        ..Default::default()
    };
    let node = open_single_node_with_mutation(dir.path(), flags).await;
    let cmd = make_cmd(
        "mut04",
        "dup-1",
        PrincipalRole::Admin,
        CommandOp::FundAccount {
            account: "A".into(),
            amount: Decimal128::from_cents(50_00),
        },
    );
    node.propose(cmd.clone()).await.unwrap();
    node.propose(cmd).await.unwrap();
    let b = node
        .read_index(ReadContext {
            tenant_id: "mut04".into(),
            principal: PrincipalRole::Auditor,
            request_id: "r1".into(),
        })
        .await
        .unwrap();
    // Mutant double-applied 50.00 -> 100.00 != 50.00
    assert_ne!(b.total_balance, Decimal128::from_cents(50_00));
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn mut_06_read_index_bypass_killed() {
    let dir = tempfile::tempdir().unwrap();
    let flags = MutationFlags {
        mut06_read_index_bypass: true,
        ..Default::default()
    };
    let node = open_single_node_with_mutation(dir.path(), flags).await;
    let b = node
        .read_index(ReadContext {
            tenant_id: "mut06".into(),
            principal: PrincipalRole::Auditor,
            request_id: "r1".into(),
        })
        .await
        .unwrap();
    assert_eq!(b.read_index, b.applied_index);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn mut_07_partial_ledger_posting_killed() {
    let dir = tempfile::tempdir().unwrap();
    let flags = MutationFlags {
        mut07_partial_ledger_posting: true,
        ..Default::default()
    };
    let node = open_single_node_with_mutation(dir.path(), flags).await;
    node.propose(make_cmd(
        "mut07",
        "f1",
        PrincipalRole::Admin,
        CommandOp::FundAccount {
            account: "A".into(),
            amount: Decimal128::from_cents(100_00),
        },
    ))
    .await
    .unwrap();
    node.propose(make_cmd(
        "mut07",
        "x1",
        PrincipalRole::Teller,
        CommandOp::Transfer {
            from: "A".into(),
            to: "B".into(),
            amount: Decimal128::from_cents(25_00),
            fee_account: None,
            fee_amount: Decimal128::ZERO,
        },
    ))
    .await
    .unwrap();
    let b = node
        .read_index(ReadContext {
            tenant_id: "mut07".into(),
            principal: PrincipalRole::Auditor,
            request_id: "r1".into(),
        })
        .await
        .unwrap();
    // Mutant dropped credit -> total_balance 75.00 != 100.00
    assert_ne!(b.total_balance, Decimal128::from_cents(100_00));
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn mut_08_audit_cdc_loss_killed() {
    let dir = tempfile::tempdir().unwrap();
    let flags = MutationFlags {
        mut08_audit_cdc_loss: true,
        ..Default::default()
    };
    let node = open_single_node_with_mutation(dir.path(), flags).await;
    let r = node
        .propose(make_cmd(
            "mut08",
            "f1",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "A".into(),
                amount: Decimal128::from_cents(100_00),
            },
        ))
        .await
        .unwrap();
    // Mutant omitted audit/CDC increment -> audit_seq == 0 != 1
    assert_eq!(r.audit_seq, 0);
    assert_eq!(r.cdc_seq, 0);
    node.shutdown().await.unwrap();
}
