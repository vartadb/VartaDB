#![cfg(feature = "mutation_test")]
#![allow(
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic,
    clippy::field_reassign_with_default
)]

mod common;

use common::{make_cmd, make_node_config};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use varta_consensus::types::{
    CommandOp, ConsensusError, Decimal128, DiskFaultController, MutationFlags, NodeRole,
    PrincipalRole, ReadContext,
};
use varta_consensus::{RaftRsConsensusNode, VartaConsensus};

async fn open_single_node_with_mutation(
    dir: &std::path::Path,
    flags: MutationFlags,
) -> (RaftRsConsensusNode, Arc<DiskFaultController>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut addrs = BTreeMap::new();
    addrs.insert(1u64, format!("127.0.0.1:{port}"));
    let cfg = make_node_config(dir, 1, vec![1], addrs);
    let faults = Arc::new(DiskFaultController::default());
    let node = RaftRsConsensusNode::open_with_mutations(cfg, Arc::clone(&faults), flags)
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
    (node, faults)
}

#[tokio::test]
async fn mut_01_early_ack_killed() {
    let dir = tempfile::tempdir().unwrap();
    let flags = MutationFlags {
        mut01_early_ack: true,
        ..Default::default()
    };
    let (node, _) = open_single_node_with_mutation(dir.path(), flags).await;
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
async fn mut_02_wrong_persist_order_killed() {
    let dir = tempfile::tempdir().unwrap();
    let mut addrs = BTreeMap::new();
    for id in [1u64, 2, 3] {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        addrs.insert(id, format!("127.0.0.1:{}", l.local_addr().unwrap().port()));
    }
    let flags = MutationFlags {
        mut02_wrong_persist_order: true,
        ..Default::default()
    };
    let mut nodes = Vec::new();
    for id in [1u64, 2, 3] {
        let cfg = make_node_config(dir.path(), id, vec![1, 2, 3], addrs.clone());
        let faults = Arc::new(DiskFaultController::default());
        let n = RaftRsConsensusNode::open_with_mutations(cfg, Arc::clone(&faults), flags.clone())
            .await
            .unwrap();
        faults.fail_next_fsync.store(true, Ordering::SeqCst);
        nodes.push((n, faults));
    }
    let mut total_leaked: u64 = 0;
    for _ in 0..60 {
        total_leaked = nodes
            .iter()
            .map(|(_, f)| f.leaked_persisted_msgs_before_fsync.load(Ordering::SeqCst))
            .sum();
        if total_leaked > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // Mutant dispatched persisted_messages before durable fsync!
    assert!(total_leaked > 0);
    for (n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn mut_03_stale_leader_killed() {
    let dir = tempfile::tempdir().unwrap();
    let mut addrs = BTreeMap::new();
    for id in [1u64, 2, 3] {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        addrs.insert(id, format!("127.0.0.1:{}", l.local_addr().unwrap().port()));
    }
    let flags = MutationFlags {
        mut03_stale_leader: true,
        ..Default::default()
    };
    let mut nodes = Vec::new();
    for id in [1u64, 2, 3] {
        let mut cfg = make_node_config(dir.path(), id, vec![1, 2, 3], addrs.clone());
        cfg.proposal_timeout_ms = 250;
        let n = RaftRsConsensusNode::open_with_mutations(
            cfg,
            Arc::new(DiskFaultController::default()),
            flags.clone(),
        )
        .await
        .unwrap();
        nodes.push(n);
    }
    // Wait for a leader, then find a follower
    let mut follower_idx = None;
    for _ in 0..100 {
        for (idx, n) in nodes.iter().enumerate() {
            if let Ok(m) = n.status().await {
                if m.role == NodeRole::Follower {
                    follower_idx = Some(idx);
                    break;
                }
            }
        }
        if follower_idx.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let f = &nodes[follower_idx.unwrap()];
    let res = f
        .propose(make_cmd(
            "mut03",
            "stale-req",
            PrincipalRole::Admin,
            CommandOp::Noop,
        ))
        .await;
    // Healthy engine returns NotLeader immediately; mut03 bypasses leader check and fails with UnknownCommit or RaftError!
    assert!(!matches!(res, Err(ConsensusError::NotLeader { .. })));
    for n in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn mut_04_duplicate_application_killed() {
    let dir = tempfile::tempdir().unwrap();
    let flags = MutationFlags {
        mut04_dup_apply: true,
        ..Default::default()
    };
    let (node, _) = open_single_node_with_mutation(dir.path(), flags).await;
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
async fn mut_05_wrong_applied_index_killed() {
    let dir = tempfile::tempdir().unwrap();
    let flags = MutationFlags {
        mut05_wrong_applied_index: true,
        ..Default::default()
    };
    let (node, faults) = open_single_node_with_mutation(dir.path(), flags).await;
    let before = node.status().await.unwrap().applied_index;
    faults.fail_next_audit_sink.store(true, Ordering::SeqCst);
    let res = node
        .propose(make_cmd(
            "mut05",
            "fail-apply",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "A".into(),
                amount: Decimal128::from_cents(100_00),
            },
        ))
        .await;
    assert!(matches!(res, Err(ConsensusError::StorageIo(_))));
    let after = node.status().await.unwrap().applied_index;
    // Mutant advanced applied_index despite StorageIo failure in SM!
    assert!(after > before);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn mut_06_read_index_bypass_killed() {
    let dir = tempfile::tempdir().unwrap();
    let flags = MutationFlags {
        mut06_read_index_bypass: true,
        ..Default::default()
    };
    let (node, _) = open_single_node_with_mutation(dir.path(), flags).await;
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
    let (node, _) = open_single_node_with_mutation(dir.path(), flags).await;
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
    let (node, _) = open_single_node_with_mutation(dir.path(), flags).await;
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
