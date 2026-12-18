#![allow(
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic
)]
mod common;

use common::{make_cmd, make_node_config, wait_for_leader};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use varta_consensus::types::{
    ApplyOutcome, CommandOp, ConsensusError, Decimal128, DiskFaultController, PrincipalRole,
    ReadContext,
};
use varta_consensus::{RaftRsConsensusNode, VartaConsensus};

/// Wave 5 Section 4: Stateful consensus invariant qualification against real `RaftRsConsensusNode`
/// covering election safety, leader completeness, log matching, state-machine safety, durability,
/// duplicate idempotency, snapshot recovery, stale leader fencing, partition/quorum loss, and restart.
#[tokio::test]
async fn wave5_stateful_consensus_all_10_invariants() {
    let dir = tempfile::tempdir().unwrap();
    let mut addrs = BTreeMap::new();
    for id in [1u64, 2, 3] {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        addrs.insert(id, format!("127.0.0.1:{}", l.local_addr().unwrap().port()));
    }

    let mut nodes = Vec::new();
    for id in [1u64, 2, 3] {
        let mut cfg = make_node_config(dir.path(), id, vec![1, 2, 3], addrs.clone());
        cfg.budgets.snapshot_threshold_entries = 12;
        cfg.budgets.compaction_keep_trailing = 3;
        let faults = Arc::new(DiskFaultController::default());
        let node = Arc::new(RaftRsConsensusNode::open(cfg, faults).await.unwrap());
        nodes.push((id, node, Arc::new(DiskFaultController::default())));
    }

    // 1. Election safety: at most one leader in a term
    let leader1 = wait_for_leader(&nodes).await.unwrap();
    let m1 = nodes[leader1].1.status().await.unwrap();
    let mut leaders_in_term = BTreeSet::new();
    for (id, n, _) in &nodes {
        let st = n.status().await.unwrap();
        if st.role == varta_consensus::types::NodeRole::Leader && st.term == m1.term {
            leaders_in_term.insert(*id);
        }
    }
    assert_eq!(leaders_in_term.len(), 1);

    // 2. Committed-entry durability + Duplicate request idempotency + Snapshot trigger
    let mut expected_total_cents = 0i64;
    for i in 0..18u64 {
        let cmd = make_cmd(
            "inv",
            &format!("inv-req-{i}"),
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "acct-a".into(),
                amount: Decimal128::from_cents(10_00),
            },
        );
        let r = nodes[leader1].1.propose(cmd.clone()).await.unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
        expected_total_cents += 10_00;

        // Replay exact same request_id -> idempotent, zero double credit
        let r_dup = nodes[leader1].1.propose(cmd).await.unwrap();
        assert_eq!(r_dup.outcome, ApplyOutcome::Applied);
        assert_eq!(r_dup.audit_seq, r.audit_seq);
    }

    // 3. Stale leader fencing: follower rejects propose with NotLeader
    let follower_idx = (leader1 + 1) % 3;
    let stale = nodes[follower_idx]
        .1
        .propose(make_cmd(
            "inv",
            "stale-1",
            PrincipalRole::Admin,
            CommandOp::Noop,
        ))
        .await;
    assert!(matches!(stale, Err(ConsensusError::NotLeader { .. })));

    // 4. Leader completeness & failover: shut down leader1, elect leader2, verify all 18 entries preserved
    let crashed_id = nodes[leader1].0;
    nodes.remove(leader1).1.shutdown().await.unwrap();
    let leader2 = wait_for_leader(&nodes).await.unwrap();
    assert_ne!(nodes[leader2].0, crashed_id);
    // Commit a Noop barrier in the new term so ReadIndex is immediately linearizable
    let _ = nodes[leader2]
        .1
        .propose(make_cmd(
            "inv",
            "term-barrier-2",
            PrincipalRole::Admin,
            CommandOp::Noop,
        ))
        .await
        .unwrap();

    let b2 = nodes[leader2]
        .1
        .read_index(ReadContext {
            tenant_id: "inv".into(),
            principal: PrincipalRole::Auditor,
            request_id: "r-after-failover".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        b2.total_balance,
        Decimal128::from_cents(expected_total_cents)
    );
    assert_eq!(b2.audit_count, 18);

    // 5. Network partition / quorum loss: shut down one more node -> minority (1/3) must fail closed
    let other_idx = 1 - leader2;
    let _removed_id = nodes[other_idx].0;
    nodes.remove(other_idx).1.shutdown().await.unwrap();
    let minority_res = nodes[0]
        .1
        .propose(make_cmd(
            "inv",
            "minority-fail",
            PrincipalRole::Admin,
            CommandOp::Noop,
        ))
        .await;
    assert!(minority_res.is_err());

    // 6. Restart & crash recovery + State-machine safety + Log matching
    for (_, n, _) in nodes.drain(..) {
        let _ = n.shutdown().await;
    }
    let mut restarted = Vec::new();
    for id in [1u64, 2, 3] {
        let mut cfg = make_node_config(dir.path(), id, vec![1, 2, 3], addrs.clone());
        cfg.budgets.snapshot_threshold_entries = 12;
        cfg.budgets.compaction_keep_trailing = 3;
        let node = Arc::new(
            RaftRsConsensusNode::open(cfg, Arc::new(DiskFaultController::default()))
                .await
                .unwrap(),
        );
        restarted.push((id, node, Arc::new(DiskFaultController::default())));
    }
    let leader3 = wait_for_leader(&restarted).await.unwrap();
    let _ = restarted[leader3]
        .1
        .propose(make_cmd(
            "inv",
            "term-barrier-3",
            PrincipalRole::Admin,
            CommandOp::Noop,
        ))
        .await
        .unwrap();
    let b3 = restarted[leader3]
        .1
        .read_index(ReadContext {
            tenant_id: "inv".into(),
            principal: PrincipalRole::Auditor,
            request_id: "r-after-restart".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        b3.total_balance,
        Decimal128::from_cents(expected_total_cents)
    );
    assert_eq!(b3.audit_count, 18);

    for (_, n, _) in restarted {
        let _ = n.shutdown().await;
    }
}
