#![allow(
    clippy::unwrap_used,
    clippy::inconsistent_digit_grouping,
    clippy::panic
)]
mod common;

use common::{make_cmd, make_node_config, wait_for_leader, LedgerOracle};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::task::JoinSet;
use varta_consensus::types::{
    ApplyOutcome, CommandOp, ConsensusCommand, ConsensusError, Decimal128, DiskFaultController,
    NodeRole, PrincipalRole, ReadBarrier, ReadContext, ReconciliationStatus,
};
use varta_consensus::{RaftRsConsensusNode, VartaConsensus};

type ClusterNode = (u64, Arc<RaftRsConsensusNode>, Arc<DiskFaultController>);

const FAULT_SCHEDULE_SEED_LABEL: &str = "0x5EED_W601";

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn from_label(label: &str) -> Self {
        Self {
            state: fnv1a_64(label.as_bytes()),
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, upper: usize) -> usize {
        (self.next_u64() % (upper as u64)) as usize
    }
}

fn alloc_3_addrs() -> BTreeMap<u64, String> {
    let mut addrs = BTreeMap::new();
    for id in [1u64, 2, 3] {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        addrs.insert(id, format!("127.0.0.1:{}", l.local_addr().unwrap().port()));
    }
    addrs
}

async fn open_cluster(
    base_dir: &Path,
    addrs: &BTreeMap<u64, String>,
    snapshot_threshold_entries: u64,
    compaction_keep_trailing: u64,
    proposal_timeout_ms: u64,
) -> Vec<ClusterNode> {
    let mut nodes = Vec::new();
    for id in [1u64, 2, 3] {
        let mut cfg = make_node_config(base_dir, id, vec![1, 2, 3], addrs.clone());
        cfg.budgets.snapshot_threshold_entries = snapshot_threshold_entries;
        cfg.budgets.compaction_keep_trailing = compaction_keep_trailing;
        cfg.proposal_timeout_ms = proposal_timeout_ms;
        let faults = Arc::new(DiskFaultController::default());
        let node = Arc::new(
            RaftRsConsensusNode::open(cfg, Arc::clone(&faults))
                .await
                .unwrap(),
        );
        nodes.push((id, node, faults));
    }
    nodes
}

async fn open_single_node(
    base_dir: &Path,
    id: u64,
    addrs: &BTreeMap<u64, String>,
    snapshot_threshold_entries: u64,
    compaction_keep_trailing: u64,
    proposal_timeout_ms: u64,
) -> ClusterNode {
    let mut cfg = make_node_config(base_dir, id, vec![1, 2, 3], addrs.clone());
    cfg.budgets.snapshot_threshold_entries = snapshot_threshold_entries;
    cfg.budgets.compaction_keep_trailing = compaction_keep_trailing;
    cfg.proposal_timeout_ms = proposal_timeout_ms;
    let faults = Arc::new(DiskFaultController::default());
    let node = Arc::new(
        RaftRsConsensusNode::open(cfg, Arc::clone(&faults))
            .await
            .unwrap(),
    );
    (id, node, faults)
}

async fn shutdown_all(nodes: Vec<ClusterNode>) {
    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

async fn commit_barrier_and_read(
    leader: &RaftRsConsensusNode,
    tenant_id: &str,
    tag: &str,
) -> ReadBarrier {
    let _ = leader
        .propose(make_cmd(
            tenant_id,
            &format!("barrier-{tag}"),
            PrincipalRole::Admin,
            CommandOp::Noop,
        ))
        .await
        .unwrap();
    leader
        .read_index(ReadContext {
            tenant_id: tenant_id.into(),
            principal: PrincipalRole::Auditor,
            request_id: format!("read-{tag}"),
        })
        .await
        .unwrap()
}

/// Invariant 01: Election safety — at most one leader may be elected in any given term,
/// both initially and after leader failover.
#[tokio::test]
async fn inv_01_election_safety() {
    let dir = tempfile::tempdir().unwrap();
    let addrs = alloc_3_addrs();
    let mut nodes = open_cluster(dir.path(), &addrs, 100, 10, 5000).await;

    let leader1_idx = wait_for_leader(&nodes).await.unwrap();
    let m1 = nodes[leader1_idx].1.status().await.unwrap();
    let mut leaders_in_term1 = BTreeSet::new();
    for (id, n, _) in &nodes {
        let st = n.status().await.unwrap();
        if st.role == NodeRole::Leader && st.term == m1.term {
            leaders_in_term1.insert(*id);
        } else if st.term == m1.term {
            assert_ne!(st.role, NodeRole::Leader);
        }
    }
    assert_eq!(leaders_in_term1.len(), 1);

    // Shut down leader1 and verify at most one leader is elected in the new higher term.
    let crashed_id = nodes[leader1_idx].0;
    nodes.remove(leader1_idx).1.shutdown().await.unwrap();
    let leader2_idx = wait_for_leader(&nodes).await.unwrap();
    let m2 = nodes[leader2_idx].1.status().await.unwrap();
    assert_ne!(nodes[leader2_idx].0, crashed_id);
    assert!(m2.term > m1.term);

    let mut leaders_in_term2 = BTreeSet::new();
    for (id, n, _) in &nodes {
        let st = n.status().await.unwrap();
        if st.role == NodeRole::Leader && st.term == m2.term {
            leaders_in_term2.insert(*id);
        }
    }
    assert_eq!(leaders_in_term2.len(), 1);

    shutdown_all(nodes).await;
}

/// Invariant 02: Leader completeness — every entry committed in term T is present
/// in the logs/state of any leader elected in term T' > T.
#[tokio::test]
async fn inv_02_leader_completeness() {
    let dir = tempfile::tempdir().unwrap();
    let addrs = alloc_3_addrs();
    let mut nodes = open_cluster(dir.path(), &addrs, 100, 10, 5000).await;

    let leader1_idx = wait_for_leader(&nodes).await.unwrap();
    let mut expected_cents = 0i64;
    for i in 0..10u64 {
        let r = nodes[leader1_idx]
            .1
            .propose(make_cmd(
                "lc",
                &format!("lc-fund-{i}"),
                PrincipalRole::Admin,
                CommandOp::FundAccount {
                    account: "acct-a".into(),
                    amount: Decimal128::from_cents(25_00),
                },
            ))
            .await
            .unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
        expected_cents += 25_00;
    }

    let leader1_id = nodes[leader1_idx].0;
    let term1 = nodes[leader1_idx].1.status().await.unwrap().term;
    nodes.remove(leader1_idx).1.shutdown().await.unwrap();

    let leader2_idx = wait_for_leader(&nodes).await.unwrap();
    let m2 = nodes[leader2_idx].1.status().await.unwrap();
    assert_ne!(nodes[leader2_idx].0, leader1_id);
    assert!(m2.term > term1);

    let barrier = commit_barrier_and_read(&nodes[leader2_idx].1, "lc", "after-failover").await;
    assert_eq!(
        barrier.total_balance,
        Decimal128::from_cents(expected_cents)
    );
    assert_eq!(
        barrier.balances.get("acct-a").copied(),
        Some(Decimal128::from_cents(expected_cents))
    );
    assert_eq!(barrier.audit_count, 10);

    shutdown_all(nodes).await;
}

/// Invariant 03: Log matching — committed prefix and replicated indices match across
/// all surviving nodes and across full cluster restart.
#[tokio::test]
async fn inv_03_log_matching() {
    let dir = tempfile::tempdir().unwrap();
    let addrs = alloc_3_addrs();
    let nodes = open_cluster(dir.path(), &addrs, 100, 10, 5000).await;

    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    for i in 0..8u64 {
        let r = nodes[leader_idx]
            .1
            .propose(make_cmd(
                "lm",
                &format!("lm-{i}"),
                PrincipalRole::Admin,
                CommandOp::FundAccount {
                    account: format!("acct-{}", i % 2),
                    amount: Decimal128::from_cents(10_00),
                },
            ))
            .await
            .unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
    }

    let b1 = commit_barrier_and_read(&nodes[leader_idx].1, "lm", "pre-restart").await;
    // Allow followers a brief tick to advance applied_index to the committed barrier.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let mut last_indices = BTreeSet::new();
    for (_, n, _) in &nodes {
        let st = n.status().await.unwrap();
        assert!(st.commit_index >= b1.read_index);
        last_indices.insert(st.last_index);
    }
    assert_eq!(last_indices.len(), 1);

    shutdown_all(nodes).await;

    let restarted = open_cluster(dir.path(), &addrs, 100, 10, 5000).await;
    let leader2_idx = wait_for_leader(&restarted).await.unwrap();
    let b2 = commit_barrier_and_read(&restarted[leader2_idx].1, "lm", "post-restart").await;
    assert_eq!(b2.total_balance, Decimal128::from_cents(80_00));
    assert_eq!(b2.audit_count, 8);

    shutdown_all(restarted).await;
}

/// Invariant 04: State-machine safety — deterministic execution across nodes and failover
/// matches the sequential reference `LedgerOracle`.
#[tokio::test]
async fn inv_04_state_machine_safety() {
    let dir = tempfile::tempdir().unwrap();
    let addrs = alloc_3_addrs();
    let mut nodes = open_cluster(dir.path(), &addrs, 100, 10, 5000).await;
    let mut oracle = LedgerOracle::default();

    let leader1_idx = wait_for_leader(&nodes).await.unwrap();
    let phase1_cmds = vec![
        make_cmd(
            "sm",
            "sm-1",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "alice".into(),
                amount: Decimal128::from_cents(100_00),
            },
        ),
        make_cmd(
            "sm",
            "sm-2",
            PrincipalRole::Admin,
            CommandOp::SetOutflowRule {
                max_daily_outflow: Decimal128::from_cents(60_00),
            },
        ),
        make_cmd(
            "sm",
            "sm-3",
            PrincipalRole::Admin,
            CommandOp::Transfer {
                from: "alice".into(),
                to: "bob".into(),
                amount: Decimal128::from_cents(40_00),
                fee_account: Some("fees".into()),
                fee_amount: Decimal128::from_cents(2_00),
            },
        ),
        make_cmd(
            "sm",
            "sm-4",
            PrincipalRole::Admin,
            CommandOp::Transfer {
                from: "alice".into(),
                to: "bob".into(),
                amount: Decimal128::from_cents(30_00),
                fee_account: None,
                fee_amount: Decimal128::ZERO,
            },
        ),
    ];

    for cmd in phase1_cmds {
        let expected = oracle.apply(&cmd);
        let resp = nodes[leader1_idx].1.propose(cmd).await.unwrap();
        assert_eq!(resp.outcome, expected);
    }

    // Fail over to a new leader and execute VartaUndo + Withdraw.
    nodes.remove(leader1_idx).1.shutdown().await.unwrap();
    let leader2_idx = wait_for_leader(&nodes).await.unwrap();

    let phase2_cmds = vec![
        make_cmd(
            "sm",
            "sm-5",
            PrincipalRole::Admin,
            CommandOp::VartaUndo {
                orig_request_id: "sm-3".into(),
            },
        ),
        make_cmd(
            "sm",
            "sm-6",
            PrincipalRole::Admin,
            CommandOp::Withdraw {
                account: "alice".into(),
                amount: Decimal128::from_cents(25_00),
            },
        ),
    ];
    for cmd in phase2_cmds {
        let expected = oracle.apply(&cmd);
        let resp = nodes[leader2_idx].1.propose(cmd).await.unwrap();
        assert_eq!(resp.outcome, expected);
    }

    let barrier = commit_barrier_and_read(&nodes[leader2_idx].1, "sm", "oracle-check").await;
    assert_eq!(barrier.total_balance, oracle.tenant_sum("sm"));
    assert_eq!(barrier.audit_count, oracle.audit_count);
    assert_eq!(barrier.cdc_count, oracle.cdc_count);
    assert_eq!(
        barrier.balances.get("alice").copied(),
        Some(Decimal128::from_cents(75_00))
    );

    shutdown_all(nodes).await;
}

/// Invariant 05: Committed-entry durability — all acknowledged commits survive full
/// cluster shutdown and restart from persisted encrypted WAL/snapshots.
#[tokio::test]
async fn inv_05_committed_entry_durability() {
    let dir = tempfile::tempdir().unwrap();
    let addrs = alloc_3_addrs();
    let nodes = open_cluster(dir.path(), &addrs, 100, 10, 5000).await;

    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let mut expected_cents = 0i64;
    for i in 0..12u64 {
        let r = nodes[leader_idx]
            .1
            .propose(make_cmd(
                "dur",
                &format!("dur-{i}"),
                PrincipalRole::Admin,
                CommandOp::FundAccount {
                    account: "vault".into(),
                    amount: Decimal128::from_cents(15_00),
                },
            ))
            .await
            .unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
        expected_cents += 15_00;
    }

    let mut total_fsyncs = 0u64;
    for (_, n, _) in &nodes {
        total_fsyncs += n.status().await.unwrap().wal_fsync_count;
    }
    assert!(total_fsyncs > 0);

    shutdown_all(nodes).await;

    let reopened = open_cluster(dir.path(), &addrs, 100, 10, 5000).await;
    let leader2_idx = wait_for_leader(&reopened).await.unwrap();
    let barrier = commit_barrier_and_read(&reopened[leader2_idx].1, "dur", "post-reopen").await;
    assert_eq!(
        barrier.total_balance,
        Decimal128::from_cents(expected_cents)
    );
    assert_eq!(barrier.audit_count, 12);

    shutdown_all(reopened).await;
}

/// Invariant 06: Duplicate request idempotency — replaying identical `(tenant_id, request_id)`
/// yields the exact prior outcome/audit_seq without double execution, even across failover;
/// conflicting payloads return `IdempotencyConflict`.
#[tokio::test]
async fn inv_06_duplicate_request_idempotency() {
    let dir = tempfile::tempdir().unwrap();
    let addrs = alloc_3_addrs();
    let mut nodes = open_cluster(dir.path(), &addrs, 100, 10, 5000).await;

    let leader1_idx = wait_for_leader(&nodes).await.unwrap();
    let cmd = make_cmd(
        "dup",
        "dup-req-1",
        PrincipalRole::Admin,
        CommandOp::FundAccount {
            account: "acct-dup".into(),
            amount: Decimal128::from_cents(50_00),
        },
    );

    let r1 = nodes[leader1_idx].1.propose(cmd.clone()).await.unwrap();
    assert_eq!(r1.outcome, ApplyOutcome::Applied);

    let r1_replay = nodes[leader1_idx].1.propose(cmd.clone()).await.unwrap();
    assert_eq!(r1_replay.outcome, ApplyOutcome::Applied);
    assert_eq!(r1_replay.audit_seq, r1.audit_seq);
    assert_eq!(r1_replay.cdc_seq, r1.cdc_seq);

    // Conflicting operation under same request_id must be rejected.
    let conflict_cmd = make_cmd(
        "dup",
        "dup-req-1",
        PrincipalRole::Admin,
        CommandOp::FundAccount {
            account: "acct-dup".into(),
            amount: Decimal128::from_cents(99_00),
        },
    );
    let r_conflict = nodes[leader1_idx].1.propose(conflict_cmd).await.unwrap();
    assert_eq!(r_conflict.outcome, ApplyOutcome::IdempotencyConflict);

    // Fail over to leader2 and replay the original command again.
    nodes.remove(leader1_idx).1.shutdown().await.unwrap();
    let leader2_idx = wait_for_leader(&nodes).await.unwrap();
    let r2_replay = nodes[leader2_idx].1.propose(cmd).await.unwrap();
    assert_eq!(r2_replay.outcome, ApplyOutcome::Applied);
    assert_eq!(r2_replay.audit_seq, r1.audit_seq);

    let barrier = commit_barrier_and_read(&nodes[leader2_idx].1, "dup", "verify-once").await;
    assert_eq!(barrier.total_balance, Decimal128::from_cents(50_00));
    assert_eq!(barrier.audit_count, 1);

    shutdown_all(nodes).await;
}

/// Invariant 07: Snapshot interruption and recovery — an injected snapshot persist failure
/// does not compact away WAL entries or lose state; subsequent snapshots succeed and a lagging
/// restarted follower catches up via snapshot + trailing WAL.
#[tokio::test]
async fn inv_07_snapshot_interruption_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let addrs = alloc_3_addrs();
    let mut nodes = open_cluster(dir.path(), &addrs, 8, 2, 5000).await;

    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    // Inject a snapshot persist failure on the leader before crossing the 8-entry threshold.
    nodes[leader_idx]
        .2
        .fail_next_snapshot_persist
        .store(true, Ordering::SeqCst);

    for i in 0..10u64 {
        let r = nodes[leader_idx]
            .1
            .propose(make_cmd(
                "snap",
                &format!("snap-a-{i}"),
                PrincipalRole::Admin,
                CommandOp::FundAccount {
                    account: "acct-s".into(),
                    amount: Decimal128::from_cents(10_00),
                },
            ))
            .await
            .unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
    }

    // Subsequent snapshot attempt must have succeeded after the single injected failure.
    let st_after = nodes[leader_idx].1.status().await.unwrap();
    assert!(st_after.snapshot_index > 0);

    // Take one follower offline, commit 10 more entries past compaction, then bring it back.
    let follower_idx = (leader_idx + 1) % nodes.len();
    let follower_id = nodes[follower_idx].0;
    nodes.remove(follower_idx).1.shutdown().await.unwrap();
    let leader_idx = wait_for_leader(&nodes).await.unwrap();

    for i in 0..10u64 {
        let r = nodes[leader_idx]
            .1
            .propose(make_cmd(
                "snap",
                &format!("snap-b-{i}"),
                PrincipalRole::Admin,
                CommandOp::FundAccount {
                    account: "acct-s".into(),
                    amount: Decimal128::from_cents(10_00),
                },
            ))
            .await
            .unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
    }

    let recovered = open_single_node(dir.path(), follower_id, &addrs, 8, 2, 5000).await;
    nodes.push(recovered);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    let barrier = commit_barrier_and_read(&nodes[leader_idx].1, "snap", "after-catchup").await;
    assert_eq!(barrier.total_balance, Decimal128::from_cents(200_00));
    assert_eq!(barrier.audit_count, 20);

    shutdown_all(nodes).await;
}

/// Invariant 08: Stale leader fencing — followers and deposed/rejoined old leaders reject
/// proposals with `NotLeader`, while only the current-term leader commits new entries.
#[tokio::test]
async fn inv_08_stale_leader_fencing() {
    let dir = tempfile::tempdir().unwrap();
    let addrs = alloc_3_addrs();
    let mut nodes = open_cluster(dir.path(), &addrs, 100, 10, 5000).await;

    let leader1_idx = wait_for_leader(&nodes).await.unwrap();
    let leader1_id = nodes[leader1_idx].0;
    let term1 = nodes[leader1_idx].1.status().await.unwrap().term;

    // Follower must reject proposals with NotLeader.
    let follower_idx = (leader1_idx + 1) % nodes.len();
    let stale_follower = nodes[follower_idx]
        .1
        .propose(make_cmd(
            "fence",
            "stale-follower",
            PrincipalRole::Admin,
            CommandOp::Noop,
        ))
        .await;
    assert!(matches!(
        stale_follower,
        Err(ConsensusError::NotLeader { .. })
    ));

    // Depose leader1 by shutting it down, elect leader2 in a higher term, then rejoin leader1.
    nodes.remove(leader1_idx).1.shutdown().await.unwrap();
    let leader2_idx = wait_for_leader(&nodes).await.unwrap();
    let term2 = nodes[leader2_idx].1.status().await.unwrap().term;
    assert!(term2 > term1);

    let rejoined = open_single_node(dir.path(), leader1_id, &addrs, 100, 10, 5000).await;
    nodes.push(rejoined);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // Rejoined old leader is fenced as a follower in term2 and must reject proposals.
    let old_leader_node = nodes
        .iter()
        .find(|(id, _, _)| *id == leader1_id)
        .map(|(_, n, _)| Arc::clone(n))
        .unwrap();
    let fenced_res = old_leader_node
        .propose(make_cmd(
            "fence",
            "fenced-old-leader",
            PrincipalRole::Admin,
            CommandOp::Noop,
        ))
        .await;
    assert!(matches!(fenced_res, Err(ConsensusError::NotLeader { .. })));

    let r = nodes[leader2_idx]
        .1
        .propose(make_cmd(
            "fence",
            "new-leader-ok",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "acct-f".into(),
                amount: Decimal128::from_cents(42_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(r.outcome, ApplyOutcome::Applied);

    shutdown_all(nodes).await;
}

/// Invariant 09: Partition / quorum loss and restoration — a 1/3 minority fails closed on
/// both writes and linearizable reads; restoring quorum restores availability without loss.
#[tokio::test]
async fn inv_09_partition_and_quorum_loss_restoration() {
    let dir = tempfile::tempdir().unwrap();
    let addrs = alloc_3_addrs();
    let mut nodes = open_cluster(dir.path(), &addrs, 100, 10, 800).await;

    let leader_idx = wait_for_leader(&nodes).await.unwrap();
    let r0 = nodes[leader_idx]
        .1
        .propose(make_cmd(
            "quorum",
            "q-init",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "acct-q".into(),
                amount: Decimal128::from_cents(77_00),
            },
        ))
        .await
        .unwrap();
    assert_eq!(r0.outcome, ApplyOutcome::Applied);

    // Shut down 2 of 3 nodes so only a 1/3 minority remains.
    let mut down_ids = Vec::new();
    while nodes.len() > 1 {
        let idx = if nodes[0].0 != nodes[leader_idx].0 && nodes.len() > 1 {
            0
        } else {
            nodes.len() - 1
        };
        let (id, node, _) = nodes.remove(idx);
        down_ids.push(id);
        node.shutdown().await.unwrap();
    }

    let minority_write = nodes[0]
        .1
        .propose(make_cmd(
            "quorum",
            "q-minority-write",
            PrincipalRole::Admin,
            CommandOp::FundAccount {
                account: "acct-q".into(),
                amount: Decimal128::from_cents(10_00),
            },
        ))
        .await;
    assert!(minority_write.is_err());

    let minority_read = nodes[0]
        .1
        .read_index(ReadContext {
            tenant_id: "quorum".into(),
            principal: PrincipalRole::Auditor,
            request_id: "q-minority-read".into(),
        })
        .await;
    assert!(minority_read.is_err());

    // Restore the 2 downed nodes and verify quorum & state are restored.
    for id in down_ids {
        nodes.push(open_single_node(dir.path(), id, &addrs, 100, 10, 5000).await);
    }
    let new_leader_idx = wait_for_leader(&nodes).await.unwrap();
    let barrier = commit_barrier_and_read(&nodes[new_leader_idx].1, "quorum", "restored").await;
    assert_eq!(barrier.total_balance, Decimal128::from_cents(77_00));
    assert_eq!(barrier.audit_count, 1);

    shutdown_all(nodes).await;
}

/// Invariant 10: Deterministic randomized fault schedule (`0x5EED_W601`) exercising concurrent
/// writes, leader failover during writes, duplicate replay, and crash/restart recovery.
#[tokio::test]
async fn inv_10_deterministic_randomized_fault_schedule() {
    let mut rng = SplitMix64::from_label(FAULT_SCHEDULE_SEED_LABEL);
    let dir = tempfile::tempdir().unwrap();
    let addrs = alloc_3_addrs();
    let mut nodes = open_cluster(dir.path(), &addrs, 10, 3, 2500).await;
    let mut oracle = LedgerOracle::default();

    let mut committed_cmds: Vec<(ConsensusCommand, ApplyOutcome, u64)> = Vec::new();
    let mut down_ids: Vec<u64> = Vec::new();
    let mut seq = 0u64;

    for step in 0..16usize {
        let leader_idx = wait_for_leader(&nodes).await.unwrap();
        let action = rng.next_usize(4);

        match action {
            // Concurrent write batch
            0 => {
                let batch_size = 2 + rng.next_usize(3);
                let mut set = JoinSet::new();
                for _ in 0..batch_size {
                    seq += 1;
                    let acct = if rng.next_usize(2) == 0 { "a1" } else { "a2" };
                    let op = if seq <= 3 || rng.next_usize(3) != 0 {
                        CommandOp::FundAccount {
                            account: acct.into(),
                            amount: Decimal128::from_cents(
                                10_00 + ((rng.next_usize(5) as i64) * 100),
                            ),
                        }
                    } else {
                        CommandOp::Transfer {
                            from: "a1".into(),
                            to: "a2".into(),
                            amount: Decimal128::from_cents(5_00),
                            fee_account: None,
                            fee_amount: Decimal128::ZERO,
                        }
                    };
                    let cmd = make_cmd("rand", &format!("r-{seq}"), PrincipalRole::Admin, op);
                    let leader = Arc::clone(&nodes[leader_idx].1);
                    set.spawn(async move {
                        let res = leader.propose(cmd.clone()).await;
                        (cmd, res)
                    });
                }

                let mut batch_results = Vec::new();
                while let Some(joined) = set.join_next().await {
                    batch_results.push(joined.unwrap());
                }
                batch_results.sort_by(|a, b| a.0.request_id.cmp(&b.0.request_id));
                for (cmd, res) in batch_results {
                    if let Ok(resp) = res {
                        let expected = oracle.apply(&cmd);
                        assert_eq!(resp.outcome, expected);
                        committed_cmds.push((cmd, resp.outcome, resp.audit_seq));
                    }
                }
            }
            // Leader failover during in-flight concurrent writes + reconciliation
            1 => {
                let mut set = JoinSet::new();
                let mut inflight_cmds = Vec::new();
                for _ in 0..3 {
                    seq += 1;
                    let cmd = make_cmd(
                        "rand",
                        &format!("r-{seq}"),
                        PrincipalRole::Admin,
                        CommandOp::FundAccount {
                            account: "a1".into(),
                            amount: Decimal128::from_cents(10_00),
                        },
                    );
                    inflight_cmds.push(cmd.clone());
                    let leader = Arc::clone(&nodes[leader_idx].1);
                    set.spawn(async move {
                        let res = leader.propose(cmd.clone()).await;
                        (cmd, res)
                    });
                }

                // Kill current leader mid-flight (only if all 3 nodes are currently up).
                if down_ids.is_empty() {
                    let (crashed_id, crashed_node, _) = nodes.remove(leader_idx);
                    let _ = crashed_node.shutdown().await;
                    down_ids.push(crashed_id);
                }

                let mut results = Vec::new();
                while let Some(joined) = set.join_next().await {
                    results.push(joined.unwrap());
                }
                results.sort_by(|a, b| a.0.request_id.cmp(&b.0.request_id));

                let new_leader_idx = wait_for_leader(&nodes).await.unwrap();
                for (cmd, res) in results {
                    match res {
                        Ok(resp) => {
                            let expected = oracle.apply(&cmd);
                            assert_eq!(resp.outcome, expected);
                            committed_cmds.push((cmd, resp.outcome, resp.audit_seq));
                        }
                        Err(_) => {
                            // Reconcile ambiguous / aborted in-flight proposals on the new leader.
                            let rec = nodes[new_leader_idx]
                                .1
                                .reconcile(cmd.tenant_id.clone(), cmd.request_id.clone())
                                .await
                                .unwrap();
                            if let ReconciliationStatus::Committed(resp) = rec {
                                let expected = oracle.apply(&cmd);
                                assert_eq!(resp.outcome, expected);
                                committed_cmds.push((cmd, resp.outcome, resp.audit_seq));
                            }
                        }
                    }
                }
            }
            // Deterministic duplicate replay
            2 => {
                if !committed_cmds.is_empty() {
                    let idx = rng.next_usize(committed_cmds.len());
                    let (cmd, prev_outcome, prev_audit_seq) = committed_cmds[idx].clone();
                    let resp = nodes[leader_idx].1.propose(cmd).await.unwrap();
                    assert_eq!(resp.outcome, prev_outcome);
                    assert_eq!(resp.audit_seq, prev_audit_seq);
                }
            }
            // Crash / restart recovery of any downed node (or full cluster restart on step 15)
            _ => {
                if let Some(id) = down_ids.pop() {
                    nodes.push(open_single_node(dir.path(), id, &addrs, 10, 3, 2500).await);
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                } else if step % 5 == 0 {
                    shutdown_all(nodes).await;
                    nodes = open_cluster(dir.path(), &addrs, 10, 3, 2500).await;
                }
            }
        }
    }

    // Bring all downed nodes back up and perform final restart + oracle verification.
    for id in down_ids.drain(..) {
        nodes.push(open_single_node(dir.path(), id, &addrs, 10, 3, 2500).await);
    }
    shutdown_all(nodes).await;

    let final_nodes = open_cluster(dir.path(), &addrs, 10, 3, 2500).await;
    let final_leader = wait_for_leader(&final_nodes).await.unwrap();
    let barrier = commit_barrier_and_read(&final_nodes[final_leader].1, "rand", "final").await;

    assert_eq!(barrier.total_balance, oracle.tenant_sum("rand"));
    assert_eq!(barrier.audit_count, oracle.audit_count);

    shutdown_all(final_nodes).await;
}
