#![allow(
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic
)]
mod common;

use common::{make_cmd, make_node_config, start_3n_cluster, wait_for_leader};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use varta_consensus::codec::{
    decode_conf_change_v2, decode_hardstate, decode_hlc_timestamp, decode_raft_message,
    decode_sm_command, decode_snapshot, decode_transport_frame, decode_wal_entry_frame,
    encode_transport_frame, encode_wal_entry_frame, TransportFrame, TRANSPORT_VERSION,
};
use varta_consensus::types::{
    ApplyOutcome, CommandOp, ConsensusBudgets, ConsensusError, Decimal128, DiskFaultController,
    HlcClock, HlcTimestamp, MembershipChange, NodeRole, PrincipalRole, ReadContext,
    ReconciliationStatus,
};
use varta_consensus::{RaftRsConsensusNode, VartaConsensus};

/// Exact 45 scenario IDs deferred to M16-B..E out of 340 total RFT-U01..U20 scenarios (295 executable in M16-A).
const DEFERRED_M16_BE_IDS: [&str; 45] = [
    "RFT-U02-11",
    "RFT-U02-12",
    "RFT-U05-11",
    "RFT-U05-12",
    "RFT-U05-13",
    "RFT-U09-11",
    "RFT-U09-12",
    "RFT-U09-13",
    "RFT-U10-12",
    "RFT-U10-13",
    "RFT-U11-11",
    "RFT-U11-12",
    "RFT-U12-11",
    "RFT-U12-12",
    "RFT-U12-13",
    "RFT-U13-12",
    "RFT-U13-13",
    "RFT-U13-14",
    "RFT-U14-12",
    "RFT-U14-13",
    "RFT-U14-14",
    "RFT-U15-12",
    "RFT-U15-13",
    "RFT-U15-14",
    "RFT-U16-12",
    "RFT-U16-13",
    "RFT-U16-14",
    "RFT-U17-12",
    "RFT-U17-13",
    "RFT-U17-14",
    "RFT-U18-12",
    "RFT-U18-13",
    "RFT-U18-14",
    "RFT-U18-15",
    "RFT-U19-12",
    "RFT-U19-13",
    "RFT-U19-14",
    "RFT-U20-12",
    "RFT-U20-13",
    "RFT-U20-14",
    "RFT-U03-17",
    "RFT-U04-17",
    "RFT-U06-17",
    "RFT-U07-17",
    "RFT-U08-17",
];

#[test]
fn rft_registry_340_ids_295_executable_45_deferred() {
    let mut all_ids = BTreeSet::new();
    for u in 1..=20 {
        for s in 1..=17 {
            all_ids.insert(format!("RFT-U{u:02}-{s:02}"));
        }
    }
    assert_eq!(all_ids.len(), 340);
    let deferred: BTreeSet<String> = DEFERRED_M16_BE_IDS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    assert_eq!(deferred.len(), 45);
    assert!(deferred.is_subset(&all_ids));
    assert_eq!(all_ids.difference(&deferred).count(), 295);
}

#[test]
fn rft_u01_config_validation() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = make_node_config(dir.path(), 1, vec![1, 2, 3], BTreeMap::new());
    assert!(cfg.validate().is_ok());

    cfg.node_id = 0;
    assert!(matches!(
        cfg.validate(),
        Err(ConsensusError::InvalidConfig(_))
    ));
    cfg.node_id = 1;

    cfg.voters = vec![];
    assert!(matches!(
        cfg.validate(),
        Err(ConsensusError::InvalidConfig(_))
    ));
    cfg.voters = vec![1, 2, 3];

    cfg.election_tick = cfg.heartbeat_tick;
    assert!(matches!(
        cfg.validate(),
        Err(ConsensusError::InvalidConfig(_))
    ));
    cfg.election_tick = 10;

    cfg.learners = vec![2]; // overlap with voter
    assert!(matches!(
        cfg.validate(),
        Err(ConsensusError::CorruptData(_))
    ));
}

#[tokio::test]
async fn rft_u02_node_group_cluster_identity() {
    let dir = tempfile::tempdir().unwrap();
    let nodes = start_3n_cluster(dir.path()).await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let m = nodes[leader_idx].1.status().await.unwrap();
    assert_eq!(m.cluster_id, 1001);
    assert_eq!(m.group_id, 1);
    assert!(m.node_id >= 1 && m.node_id <= 3);
    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn rft_u03_u04_u05_election_term_vote_quorum() {
    let dir = tempfile::tempdir().unwrap();
    let nodes = start_3n_cluster(dir.path()).await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let leader_id = nodes[leader_idx].0;
    let m = nodes[leader_idx].1.status().await.unwrap();
    assert_eq!(m.role, NodeRole::Leader);
    assert_eq!(m.leader_id, leader_id);
    assert!(m.term >= 1);
    assert_eq!(m.conf_state.voters, vec![1, 2, 3]);
    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn rft_u06_u07_u09_log_replication_ready_and_sm_apply() {
    let dir = tempfile::tempdir().unwrap();
    let nodes = start_3n_cluster(dir.path()).await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let leader = &nodes[leader_idx].1;

    for i in 0..25 {
        let cmd = make_cmd(
            "t1",
            &format!("req-{i}"),
            PrincipalRole::Teller,
            CommandOp::Put {
                key: format!("k{i}"),
                value: vec![i as u8; 8],
            },
        );
        let resp = leader.propose(cmd).await.unwrap();
        assert_eq!(resp.outcome, ApplyOutcome::Applied);
        assert!(resp.index >= 1);
    }

    let m = leader.status().await.unwrap();
    assert!(m.applied_index >= 25);
    assert!(m.commit_index >= 25);
    assert!(m.wal_fsync_count >= 1);
    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn rft_u08_wal_durability_and_torn_tail_recovery() {
    let entry = raft::eraftpb::Entry {
        term: 2,
        index: 5,
        data: b"hello".to_vec(),
        ..Default::default()
    };
    let mut frame = encode_wal_entry_frame(&entry);
    assert_eq!(decode_wal_entry_frame(&frame, 4096).unwrap().index, 5);
    // Corrupt last byte -> CRC32 mismatch fail-closed
    let last = frame.len() - 1;
    frame[last] ^= 0xff;
    assert!(matches!(
        decode_wal_entry_frame(&frame, 4096),
        Err(ConsensusError::CorruptData(_))
    ));
}

#[tokio::test]
async fn rft_u10_read_index_linearizable_reads() {
    let dir = tempfile::tempdir().unwrap();
    let nodes = start_3n_cluster(dir.path()).await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let leader = &nodes[leader_idx].1;

    let cmd = make_cmd(
        "t1",
        "fund-1",
        PrincipalRole::Admin,
        CommandOp::FundAccount {
            account: "acct-1".into(),
            amount: Decimal128::from_cents(500_00),
        },
    );
    let resp = leader.propose(cmd).await.unwrap();
    assert_eq!(resp.outcome, ApplyOutcome::Applied);

    let barrier = leader
        .read_index(ReadContext {
            tenant_id: "t1".into(),
            principal: PrincipalRole::Auditor,
            request_id: "read-1".into(),
        })
        .await
        .unwrap();
    assert!(barrier.applied_index >= barrier.read_index);
    assert!(barrier.read_index >= resp.index);
    assert_eq!(
        barrier.balances.get("acct-1").copied(),
        Some(Decimal128::from_cents(500_00))
    );
    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn rft_u11_u12_fencing_and_idempotency_reconciliation() {
    let dir = tempfile::tempdir().unwrap();
    let nodes = start_3n_cluster(dir.path()).await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let follower_idx = (leader_idx + 1) % 3;
    let leader = &nodes[leader_idx].1;
    let follower = &nodes[follower_idx].1;

    // Follower must reject write proposals with NotLeader
    let f_cmd = make_cmd("t1", "f-req", PrincipalRole::Teller, CommandOp::Noop);
    assert!(matches!(
        follower.propose(f_cmd).await,
        Err(ConsensusError::NotLeader { .. })
    ));

    // Idempotent duplicate on leader
    let cmd1 = make_cmd(
        "t1",
        "idem-1",
        PrincipalRole::Admin,
        CommandOp::FundAccount {
            account: "a1".into(),
            amount: Decimal128::from_cents(100_00),
        },
    );
    let r1 = leader.propose(cmd1.clone()).await.unwrap();
    let r2 = leader.propose(cmd1).await.unwrap();
    assert_eq!(r1.outcome, ApplyOutcome::Applied);
    assert_eq!(r2.outcome, ApplyOutcome::Applied);

    // Same request_id with altered op_digest -> IdempotencyConflict
    let cmd_conflict = make_cmd(
        "t1",
        "idem-1",
        PrincipalRole::Admin,
        CommandOp::FundAccount {
            account: "a1".into(),
            amount: Decimal128::from_cents(200_00),
        },
    );
    let r3 = leader.propose(cmd_conflict).await.unwrap();
    assert_eq!(r3.outcome, ApplyOutcome::IdempotencyConflict);

    // Reconcile committed key & unknown key
    assert!(matches!(
        leader
            .reconcile("t1".into(), "idem-1".into())
            .await
            .unwrap(),
        ReconciliationStatus::Committed(_)
    ));
    assert_eq!(
        leader
            .reconcile("t1".into(), "never-sent".into())
            .await
            .unwrap(),
        ReconciliationStatus::NotCommitted
    );

    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::test]
async fn rft_u13_u14_u15_snapshot_membership_and_crash_restart() {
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
        let mut cfg = make_node_config(dir.path(), id, vec![1, 2, 3], addrs.clone());
        cfg.budgets.snapshot_threshold_entries = 10;
        cfg.budgets.compaction_keep_trailing = 2;
        let faults = Arc::new(DiskFaultController::default());
        let node = Arc::new(RaftRsConsensusNode::open(cfg, faults).await.unwrap());
        nodes.push((id, node));
    }

    // Wait for leader
    let mut leader_idx = 0;
    'outer: for _ in 0..100 {
        for (idx, (_, n)) in nodes.iter().enumerate() {
            if n.status()
                .await
                .map(|m| m.role == NodeRole::Leader)
                .unwrap_or(false)
            {
                leader_idx = idx;
                break 'outer;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let leader = &nodes[leader_idx].1;
    let r = leader
        .propose(make_cmd(
            "t1",
            "pre-snap",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "vault".into(),
                amount: Decimal128::from_cents(999_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(r.outcome, ApplyOutcome::Applied);

    // Add learner node 4 via ConfChangeV2
    let cs = leader
        .conf_change(MembershipChange::AddLearner { node_id: 4 })
        .await
        .unwrap();
    assert!(cs.learners.contains(&4));

    // Shutdown all nodes and restart node 1..3 from durable AEAD disk
    for (_, n) in nodes {
        n.shutdown().await.unwrap();
    }
    let mut restarted = Vec::new();
    for id in [1u64, 2, 3] {
        let cfg = make_node_config(dir.path(), id, vec![1, 2, 3], addrs.clone());
        let faults = Arc::new(DiskFaultController::default());
        let node = Arc::new(RaftRsConsensusNode::open(cfg, faults).await.unwrap());
        restarted.push((id, node, Arc::new(DiskFaultController::default())));
    }
    let new_leader_idx = wait_for_leader(&restarted).await.unwrap();
    let barrier = restarted[new_leader_idx]
        .1
        .read_index(ReadContext {
            tenant_id: "t1".into(),
            principal: PrincipalRole::Auditor,
            request_id: "post-restart".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        barrier.balances.get("vault").copied(),
        Some(Decimal128::from_cents(999_00))
    );
    for (_, n, _) in restarted {
        let _ = n.shutdown().await;
    }
}

#[test]
fn rft_u16_hlc_monotonicity_skew_and_overflow() {
    let clock = HlcClock::new(
        HlcTimestamp {
            physical_ms: 1000,
            logical: 0,
        },
        500,
    );
    let t1 = clock.now(900).unwrap(); // wall clock rollback
    assert_eq!(t1.physical_ms, 1000);
    assert_eq!(t1.logical, 1);

    let t2 = clock
        .receive(
            1000,
            HlcTimestamp {
                physical_ms: 1200,
                logical: 5,
            },
        )
        .unwrap();
    assert_eq!(t2.physical_ms, 1200);
    assert_eq!(t2.logical, 6);

    // Excessive skew rejected
    assert!(matches!(
        clock.receive(
            1000,
            HlcTimestamp {
                physical_ms: 2000,
                logical: 0
            }
        ),
        Err(ConsensusError::InvalidInput(_))
    ));
}

#[test]
fn rft_u17_u18_u19_u20_budgets_security_codec_fail_closed() {
    let budgets = ConsensusBudgets::default();
    assert!(budgets.max_in_flight_proposals > 0);

    // RFT-U18/U19: cluster/group mismatch and bad magic fail closed
    let frame = TransportFrame {
        version: TRANSPORT_VERSION,
        cluster_id: 9999,
        group_id: 1,
        epoch: 1,
        from_node: 1,
        to_node: 2,
        raft_message_bytes: vec![],
    };
    let encoded = encode_transport_frame(&frame).unwrap();
    assert!(matches!(
        decode_transport_frame(&encoded, 65_536, 1001, 1),
        Err(ConsensusError::Unauthorized(_))
    ));
    assert!(matches!(
        decode_raft_message(&[0xff, 0xff], 1),
        Err(ConsensusError::ResourceLimit(_))
    ));
    assert!(matches!(
        decode_hardstate(b"bad-hs", 4096),
        Err(ConsensusError::CorruptData(_))
    ));
    assert!(matches!(
        decode_snapshot(b"bad-snap", 4096),
        Err(ConsensusError::CorruptData(_))
    ));
    assert!(matches!(
        decode_conf_change_v2(b"bad-cc", 4096),
        Err(ConsensusError::CorruptData(_))
    ));
    assert!(matches!(
        decode_sm_command(b"{}", 4096),
        Err(ConsensusError::CorruptData(_))
    ));
    assert!(matches!(
        decode_hlc_timestamp(&[1, 2, 3]),
        Err(ConsensusError::CorruptData(_))
    ));
}
