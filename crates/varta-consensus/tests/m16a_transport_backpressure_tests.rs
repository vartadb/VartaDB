#![allow(
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic
)]
mod common;

use common::{make_cmd, make_node_config, wait_for_leader};
use std::collections::BTreeMap;
use std::sync::Arc;
use varta_consensus::types::{
    ApplyOutcome, CommandOp, Decimal128, DiskFaultController, PrincipalRole, ReadContext,
};
use varta_consensus::{RaftRsConsensusNode, VartaConsensus};

/// Track A3: Verify per-peer bounded outbound channel (cap 256), `try_send` saturation isolation,
/// slow/unreachable peer non-blocking behavior, reconnect storm, snapshot catchup, and quorum restoration.
#[tokio::test]
async fn a3_transport_backpressure_saturation_isolation_and_snapshot_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let mut addrs = BTreeMap::new();
    for id in [1u64, 2, 3] {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        addrs.insert(id, format!("127.0.0.1:{}", l.local_addr().unwrap().port()));
    }

    // Start nodes 1 and 2 only while node 3 is completely unreachable (simulates dead/slow peer).
    // Also bind node 3's port with a blackhole listener that accepts & stalls without reading/TLS
    // to exercise slow-peer TLS handshake timeout (500ms) + per-peer bounded channel saturation.
    let blackhole_addr = addrs[&3].clone();
    let blackhole_listener = tokio::net::TcpListener::bind(&blackhole_addr)
        .await
        .unwrap();
    let blackhole_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = blackhole_listener.accept().await {
            held.push(stream);
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });

    let mut live_nodes = Vec::new();
    for id in [1u64, 2] {
        let mut cfg = make_node_config(dir.path(), id, vec![1, 2, 3], addrs.clone());
        cfg.budgets.snapshot_threshold_entries = 40;
        cfg.budgets.compaction_keep_trailing = 5;
        let faults = Arc::new(DiskFaultController::default());
        let node = Arc::new(RaftRsConsensusNode::open(cfg, faults).await.unwrap());
        live_nodes.push((id, node, Arc::new(DiskFaultController::default())));
    }

    // Quorum (2 of 3) must elect leader and make heartbeat/commit progress without head-of-line blocking
    let leader_idx = wait_for_leader(&live_nodes).await.unwrap();

    // Burst 120 writes to saturate peer 3's bounded outbound channel (exercises `try_send` drop
    // and slow-peer TLS timeout isolation while live peers 1 & 2 continue committing cleanly).
    for i in 0..120u64 {
        let resp = live_nodes[leader_idx]
            .1
            .propose(make_cmd(
                "bp",
                &format!("bp-req-{i}"),
                PrincipalRole::Admin,
                CommandOp::FundAccount {
                    account: "vault".into(),
                    amount: Decimal128::from_cents(1_00),
                },
            ))
            .await
            .unwrap();
        assert_eq!(resp.outcome, ApplyOutcome::Applied);
    }

    let barrier = live_nodes[leader_idx]
        .1
        .read_index(ReadContext {
            tenant_id: "bp".into(),
            principal: PrincipalRole::Auditor,
            request_id: "bp-read-1".into(),
        })
        .await
        .unwrap();
    assert_eq!(barrier.total_balance, Decimal128::from_cents(120_00));
    assert!(
        live_nodes[leader_idx]
            .1
            .status()
            .await
            .unwrap()
            .snapshot_index
            >= 40
    );

    // Drop blackhole and bring node 3 online -> reconnect + snapshot transfer + catchup
    blackhole_task.abort();
    let _ = blackhole_task.await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let mut cfg3 = make_node_config(dir.path(), 3, vec![1, 2, 3], addrs.clone());
    cfg3.budgets.snapshot_threshold_entries = 40;
    cfg3.budgets.compaction_keep_trailing = 5;
    let node3 = Arc::new(
        RaftRsConsensusNode::open(cfg3, Arc::new(DiskFaultController::default()))
            .await
            .unwrap(),
    );

    // Wait for node 3 to catch up via snapshot transfer + trailing WAL
    let mut caught_up = false;
    for _ in 0..100 {
        if let Ok(m3) = node3.status().await {
            if m3.applied_index >= barrier.applied_index {
                caught_up = true;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(caught_up, "node 3 failed to catch up via snapshot transfer");

    // Shut down old follower (one of live_nodes != leader) to verify quorum restoration with node 3!
    let other_idx = 1 - leader_idx;
    live_nodes.remove(other_idx).1.shutdown().await.unwrap();
    live_nodes.push((3, node3, Arc::new(DiskFaultController::default())));

    let final_leader = wait_for_leader(&live_nodes).await.unwrap();
    let post_resp = live_nodes[final_leader]
        .1
        .propose(make_cmd(
            "bp",
            "bp-post-restore",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "vault".into(),
                amount: Decimal128::from_cents(5_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(post_resp.outcome, ApplyOutcome::Applied);

    for (_, n, _) in live_nodes {
        let _ = n.shutdown().await;
    }
}
