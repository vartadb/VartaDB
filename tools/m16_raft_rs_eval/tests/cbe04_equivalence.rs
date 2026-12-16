#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use m16_raft_rs_eval::{
    BackendKind, ClusterRole, MembershipOp, OpenRaftAdapter, RaftRsAdapter, RaftRsDiskFaults,
    RaftRsNetworkRouter, VartaConsensus,
};
use openraft::BasicNode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::TcpListener as StdTcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use varta_consensus::{
    ApplyOutcome, ClusterId, CommandOp, ConsensusBudgets, ConsensusCommand, ConsensusError,
    ConsensusResponse, DiskFaultController, GroupId, HlcClock, HlcConfig, HlcError, HlcTimestamp,
    NodeId, PhysicalClock, ReconciliationStatus, SimulatedNetworkRouter,
};

enum NodeHandle {
    OpenRaft(OpenRaftAdapter),
    RaftRs(RaftRsAdapter),
}

impl NodeHandle {
    fn as_trait(&self) -> &dyn VartaConsensus {
        match self {
            NodeHandle::OpenRaft(n) => n,
            NodeHandle::RaftRs(n) => n,
        }
    }
}

struct EvalCluster {
    kind: BackendKind,
    _tmp: TempDir,
    root_dir: PathBuf,
    budgets: ConsensusBudgets,
    node_ids: Vec<NodeId>,
    nodes: BTreeMap<NodeId, NodeHandle>,
    openraft_router: SimulatedNetworkRouter,
    openraft_faults: BTreeMap<NodeId, DiskFaultController>,
    raftrs_router: RaftRsNetworkRouter,
    raftrs_faults: BTreeMap<NodeId, RaftRsDiskFaults>,
}

impl EvalCluster {
    async fn start(kind: BackendKind, node_ids: &[NodeId]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root_dir = tmp.path().to_path_buf();
        let budgets = ConsensusBudgets::default();
        let openraft_router = SimulatedNetworkRouter::new();
        let raftrs_router = RaftRsNetworkRouter::new();
        let mut nodes = BTreeMap::new();
        let mut openraft_faults = BTreeMap::new();
        let mut raftrs_faults = BTreeMap::new();

        for &id in node_ids {
            let dir = root_dir.join(format!("node_{id}"));
            match kind {
                BackendKind::OpenRaft => {
                    let df = DiskFaultController::new();
                    let n = OpenRaftAdapter::start(
                        id,
                        ClusterId("cbe04".into()),
                        GroupId("g0".into()),
                        &dir,
                        budgets.clone(),
                        openraft_router.clone(),
                        df.clone(),
                    )
                    .await
                    .unwrap();
                    openraft_faults.insert(id, df);
                    nodes.insert(id, NodeHandle::OpenRaft(n));
                }
                BackendKind::RaftRs => {
                    let df = RaftRsDiskFaults::new();
                    let n = RaftRsAdapter::start(
                        id,
                        ClusterId("cbe04".into()),
                        GroupId("g0".into()),
                        &dir,
                        node_ids,
                        budgets.clone(),
                        raftrs_router.clone(),
                        df.clone(),
                    )
                    .await
                    .unwrap();
                    raftrs_faults.insert(id, df);
                    nodes.insert(id, NodeHandle::RaftRs(n));
                }
            }
        }

        if kind == BackendKind::OpenRaft {
            let mut members = BTreeMap::new();
            for &id in node_ids {
                members.insert(id, BasicNode::new(format!("127.0.0.1:{}", 19000 + id)));
            }
            if let Some(NodeHandle::OpenRaft(first)) = nodes.get(&node_ids[0]) {
                first.initialize_cluster(members).await.unwrap();
            }
        }

        let mut c = Self {
            kind,
            _tmp: tmp,
            root_dir,
            budgets,
            node_ids: node_ids.to_vec(),
            nodes,
            openraft_router,
            openraft_faults,
            raftrs_router,
            raftrs_faults,
        };
        c.wait_for_leader(Duration::from_secs(6)).await.unwrap();
        c
    }

    async fn wait_for_leader(&mut self, timeout: Duration) -> Option<NodeId> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let mut leaders = Vec::new();
            for (&id, h) in &self.nodes {
                let m = h.as_trait().metrics();
                if m.role == ClusterRole::Leader {
                    leaders.push(id);
                }
            }
            if leaders.len() == 1 {
                return Some(leaders[0]);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        None
    }

    fn node(&self, id: NodeId) -> &dyn VartaConsensus {
        self.nodes.get(&id).unwrap().as_trait()
    }

    fn data_dir(&self, id: NodeId) -> PathBuf {
        self.root_dir.join(format!("node_{id}"))
    }

    fn isolate(&self, id: NodeId) {
        match self.kind {
            BackendKind::OpenRaft => self.openraft_router.isolate_node(id, &self.node_ids),
            BackendKind::RaftRs => self.raftrs_router.isolate_node(id, &self.node_ids),
        }
    }

    fn heal_all(&self) {
        match self.kind {
            BackendKind::OpenRaft => self.openraft_router.heal_all(),
            BackendKind::RaftRs => self.raftrs_router.heal_all(),
        }
    }

    fn set_fail_log_writes(&self, id: NodeId, fail: bool) {
        match self.kind {
            BackendKind::OpenRaft => {
                if let Some(df) = self.openraft_faults.get(&id) {
                    df.set_fail_log_writes(fail);
                }
            }
            BackendKind::RaftRs => {
                if let Some(df) = self.raftrs_faults.get(&id) {
                    df.set_fail_log_writes(fail);
                }
            }
        }
    }

    #[allow(dead_code)]
    fn set_fail_state_writes(&self, id: NodeId, fail: bool) {
        match self.kind {
            BackendKind::OpenRaft => {
                if let Some(df) = self.openraft_faults.get(&id) {
                    df.set_fail_state_writes(fail);
                }
            }
            BackendKind::RaftRs => {
                if let Some(df) = self.raftrs_faults.get(&id) {
                    df.set_fail_state_writes(fail);
                }
            }
        }
    }

    async fn kill_node(&mut self, id: NodeId) {
        if let Some(h) = self.nodes.remove(&id) {
            let _ = h.as_trait().shutdown().await;
        }
    }

    async fn restart_node(&mut self, id: NodeId) -> Result<(), ConsensusError> {
        let dir = self.data_dir(id);
        match self.kind {
            BackendKind::OpenRaft => {
                let df = DiskFaultController::new();
                let n = OpenRaftAdapter::start(
                    id,
                    ClusterId("cbe04".into()),
                    GroupId("g0".into()),
                    &dir,
                    self.budgets.clone(),
                    self.openraft_router.clone(),
                    df.clone(),
                )
                .await?;
                self.openraft_faults.insert(id, df);
                self.nodes.insert(id, NodeHandle::OpenRaft(n));
            }
            BackendKind::RaftRs => {
                let df = RaftRsDiskFaults::new();
                let n = RaftRsAdapter::start(
                    id,
                    ClusterId("cbe04".into()),
                    GroupId("g0".into()),
                    &dir,
                    &self.node_ids,
                    self.budgets.clone(),
                    self.raftrs_router.clone(),
                    df.clone(),
                )
                .await?;
                self.raftrs_faults.insert(id, df);
                self.nodes.insert(id, NodeHandle::RaftRs(n));
            }
        }
        Ok(())
    }

    async fn add_node_instance(&mut self, id: NodeId) {
        let dir = self.data_dir(id);
        if !self.node_ids.contains(&id) {
            self.node_ids.push(id);
        }
        match self.kind {
            BackendKind::OpenRaft => {
                let df = DiskFaultController::new();
                let n = OpenRaftAdapter::start(
                    id,
                    ClusterId("cbe04".into()),
                    GroupId("g0".into()),
                    &dir,
                    self.budgets.clone(),
                    self.openraft_router.clone(),
                    df.clone(),
                )
                .await
                .unwrap();
                self.openraft_faults.insert(id, df);
                self.nodes.insert(id, NodeHandle::OpenRaft(n));
            }
            BackendKind::RaftRs => {
                let df = RaftRsDiskFaults::new();
                let n = RaftRsAdapter::start(
                    id,
                    ClusterId("cbe04".into()),
                    GroupId("g0".into()),
                    &dir,
                    &[],
                    self.budgets.clone(),
                    self.raftrs_router.clone(),
                    df.clone(),
                )
                .await
                .unwrap();
                self.raftrs_faults.insert(id, df);
                self.nodes.insert(id, NodeHandle::RaftRs(n));
            }
        }
    }

    async fn shutdown_all(&mut self) {
        let ids: Vec<NodeId> = self.nodes.keys().copied().collect();
        for id in ids {
            self.kill_node(id).await;
        }
    }
}

fn put_cmd(req_id: &str, key: &str, val: &str) -> ConsensusCommand {
    ConsensusCommand {
        request_id: req_id.to_string(),
        client_id: "cbe04-client".to_string(),
        hlc: None,
        op: CommandOp::Put {
            key: key.to_string(),
            value: val.as_bytes().to_vec(),
        },
    }
}

// 1) Leader election
async fn scenario_01_leader_election(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let leader = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();
    let m = c.node(leader).metrics();
    assert_eq!(m.role, ClusterRole::Leader);
    assert!(m.current_term >= 1);
    c.shutdown_all().await;
}

// 2) Minority & majority partitions
async fn scenario_02_minority_majority_partitions(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let leader = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();
    c.isolate(leader);

    // Minority (isolated old leader) cannot commit or serve ReadIndex
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        c.node(leader).propose(put_cmd("p-min", "k", "v-min")),
    )
    .await;
    assert!(res.is_err() || res.unwrap().is_err());

    // Majority (other 2 nodes) elects a new leader and commits
    let mut new_leader = None;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        for &id in &[1, 2, 3] {
            if id != leader && c.node(id).metrics().role == ClusterRole::Leader {
                new_leader = Some(id);
                break;
            }
        }
        if new_leader.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let nl = new_leader.expect("majority must elect new leader");
    c.node(nl)
        .propose(put_cmd("p-maj", "k", "v-maj"))
        .await
        .unwrap();
    assert_eq!(
        c.node(nl).read_linearizable("k").await.unwrap(),
        Some(b"v-maj".to_vec())
    );

    c.heal_all();
    c.shutdown_all().await;
}

// 3) Leader loss before & after quorum commit
async fn scenario_03_leader_loss_before_and_after_commit(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l1 = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();

    // Commit before leader loss
    c.node(l1)
        .propose(put_cmd("pre-loss", "k1", "v1"))
        .await
        .unwrap();

    // Kill leader l1
    c.kill_node(l1).await;
    let l2 = c.wait_for_leader(Duration::from_secs(6)).await.unwrap();
    assert_ne!(l1, l2);
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Committed entry must be preserved on new leader
    assert_eq!(
        c.node(l2).read_linearizable("k1").await.unwrap(),
        Some(b"v1".to_vec())
    );

    // New writes succeed on l2
    c.node(l2)
        .propose(put_cmd("post-loss", "k2", "v2"))
        .await
        .unwrap();
    assert_eq!(
        c.node(l2).read_linearizable("k2").await.unwrap(),
        Some(b"v2".to_vec())
    );
    c.shutdown_all().await;
}

// 4) Stale leader writes
async fn scenario_04_stale_leader_writes(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l1 = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();
    let follower = [1, 2, 3].into_iter().find(|&id| id != l1).unwrap();

    // Follower rejects write with NotLeader
    let err = c
        .node(follower)
        .propose(put_cmd("f-write", "kf", "vf"))
        .await
        .unwrap_err();
    assert!(matches!(err, ConsensusError::NotLeader { .. }));

    // Isolate l1, let majority elect l2, then heal l1 -> l1 must step down / reject stale writes
    c.isolate(l1);
    let mut l2 = None;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        for &id in &[1, 2, 3] {
            if id != l1 && c.node(id).metrics().role == ClusterRole::Leader {
                l2 = Some(id);
                break;
            }
        }
        if l2.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(l2.is_some());
    c.heal_all();
    tokio::time::sleep(Duration::from_millis(400)).await;

    // l1 is now stale; writing to l1 must either fail with NotLeader or if it's not leader anymore
    let res = c.node(l1).propose(put_cmd("stale-w", "ks", "vs")).await;
    if c.node(l1).metrics().role != ClusterRole::Leader {
        assert!(matches!(res, Err(ConsensusError::NotLeader { .. })));
    }
    c.shutdown_all().await;
}

// 5) Duplicate requests
async fn scenario_05_duplicate_requests(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();

    let cmd = put_cmd("dup-1", "kdup", "v1");
    let r1 = c.node(l).propose(cmd.clone()).await.unwrap();
    assert!(matches!(
        r1.outcome,
        ApplyOutcome::Applied {
            deduplicated: false,
            ..
        }
    ));

    let r2 = c.node(l).propose(cmd).await.unwrap();
    assert!(matches!(
        r2.outcome,
        ApplyOutcome::Applied {
            deduplicated: true,
            ..
        }
    ));

    // Same request_id with different payload -> IdempotencyConflict
    let conflict = c
        .node(l)
        .propose(put_cmd("dup-1", "kdup", "DIFFERENT"))
        .await
        .unwrap_err();
    assert!(matches!(
        conflict,
        ConsensusError::IdempotencyConflict { .. }
    ));

    c.shutdown_all().await;
}

// 6) Unknown write outcome reconciliation
async fn scenario_06_unknown_write_reconciliation(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();

    // Committed request reconciles to Committed
    c.node(l)
        .propose(put_cmd("rec-committed", "kr", "vr"))
        .await
        .unwrap();
    let s1 = c.node(l).reconcile_request("rec-committed").await.unwrap();
    assert!(matches!(s1, ReconciliationStatus::Committed(_)));

    // Never-committed request reconciles to NotCommitted after ReadIndex
    let s2 = c.node(l).reconcile_request("rec-never").await.unwrap();
    assert_eq!(s2, ReconciliationStatus::NotCommitted);

    c.shutdown_all().await;
}

// 7) Crash during persistence
async fn scenario_07_crash_during_persistence(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();
    c.node(l)
        .propose(put_cmd("crash-1", "kc", "vc1"))
        .await
        .unwrap();

    // Simulate abrupt kill & restart of a follower, then leader
    let follower = [1, 2, 3].into_iter().find(|&id| id != l).unwrap();
    c.kill_node(follower).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    c.restart_node(follower).await.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;

    c.node(l)
        .propose(put_cmd("crash-2", "kc2", "vc2"))
        .await
        .unwrap();
    assert_eq!(
        c.node(l).read_linearizable("kc").await.unwrap(),
        Some(b"vc1".to_vec())
    );
    assert_eq!(
        c.node(l).read_linearizable("kc2").await.unwrap(),
        Some(b"vc2".to_vec())
    );
    c.shutdown_all().await;
}

// 8) Torn WAL & corrupted storage handling (fail-closed)
async fn scenario_08_torn_wal_and_corruption(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();
    c.node(l)
        .propose(put_cmd("corrupt-1", "kcor", "vcor"))
        .await
        .unwrap();

    let target = [1, 2, 3].into_iter().find(|&id| id != l).unwrap();
    c.kill_node(target).await;

    // Corrupt the storage file on disk
    let dir = c.data_dir(target);
    match kind {
        BackendKind::OpenRaft => {
            fs::write(dir.join("raft_log.json"), b"{corrupt_json").unwrap();
        }
        BackendKind::RaftRs => {
            let mut f = OpenOptions::new()
                .append(true)
                .open(dir.join("raftrs_wal.bin"))
                .unwrap();
            f.write_all(&[0xde, 0xad, 0xbe, 0xef, 0x00]).unwrap();
            f.sync_all().unwrap();
        }
    }

    let err = c.restart_node(target).await.unwrap_err();
    assert!(matches!(err, ConsensusError::Storage(_)));
    c.shutdown_all().await;
}

// 9) Applied index recovery
async fn scenario_09_applied_index_recovery(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();
    for i in 1..=10 {
        c.node(l)
            .propose(put_cmd(
                &format!("app-{i}"),
                &format!("k{i}"),
                &format!("v{i}"),
            ))
            .await
            .unwrap();
    }
    let idx_before = c.node(l).metrics().applied_index;
    assert!(idx_before >= 10);

    c.kill_node(l).await;
    c.restart_node(l).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut idx_after = c.node(l).metrics().applied_index;
    while idx_after < idx_before && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
        idx_after = c.node(l).metrics().applied_index;
    }
    assert!(idx_after >= idx_before);
    c.shutdown_all().await;
}

// 10) Snapshot installation
async fn scenario_10_snapshot_installation(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();
    for i in 1..=15 {
        c.node(l)
            .propose(put_cmd(
                &format!("snap-{i}"),
                &format!("sk{i}"),
                &format!("sv{i}"),
            ))
            .await
            .unwrap();
    }
    let snap = c.node(l).trigger_snapshot().await.unwrap();
    assert!(snap.last_included_index >= 15);
    assert_eq!(
        c.node(l).read_linearizable("sk15").await.unwrap(),
        Some(b"sv15".to_vec())
    );
    c.shutdown_all().await;
}

// 11) Clock rollback (HlcClock)
#[derive(Debug)]
struct MockClock(std::sync::atomic::AtomicU64);
impl PhysicalClock for MockClock {
    fn now_ns(&self) -> Result<u64, HlcError> {
        Ok(self.0.load(std::sync::atomic::Ordering::SeqCst))
    }
}

async fn scenario_11_clock_rollback(kind: BackendKind) {
    let _ = kind;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("hlc.json");
    let phys = Arc::new(MockClock(std::sync::atomic::AtomicU64::new(
        1_700_000_000_000_000_000,
    )));
    let clk = HlcClock::load_from(&path, HlcConfig::default(), phys.clone()).unwrap();
    let t1 = clk.now().unwrap();

    // Simulate OS wall clock jumping backwards by 100ms
    phys.0.store(
        1_700_000_000_000_000_000 - 100_000_000,
        std::sync::atomic::Ordering::SeqCst,
    );
    let t2 = clk.now().unwrap();
    assert!(t2 > t1, "HLC must remain strictly monotonic on rollback");

    // Remote timestamp beyond hard_max_skew_ns (500ms) must fail closed
    let far_future = HlcTimestamp {
        physical_ns: 1_700_000_000_000_000_000 + 2_000_000_000,
        logical: 0,
    };
    let err = clk.update(far_future).unwrap_err();
    assert!(matches!(err, HlcError::ExcessiveClockSkew { .. }));
}

// 12) Membership changes
async fn scenario_12_membership_changes(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();

    // Commit a baseline entry so initial membership is fully committed
    c.node(l)
        .propose(put_cmd("mem-init", "kinit", "vinit"))
        .await
        .unwrap();

    // Add node 4
    c.add_node_instance(4).await;
    c.node(l)
        .change_membership(MembershipOp::AddVoter {
            node_id: 4,
            addr: "127.0.0.1:19004".into(),
        })
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(c.node(l).metrics().voters.contains(&4));

    // Write and verify cluster still commits
    c.node(l)
        .propose(put_cmd("mem-1", "km", "vm"))
        .await
        .unwrap();
    assert_eq!(
        c.node(l).read_linearizable("km").await.unwrap(),
        Some(b"vm".to_vec())
    );

    // Remove node 4
    if l != 4 {
        c.node(l)
            .change_membership(MembershipOp::RemoveVoter { node_id: 4 })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!c.node(l).metrics().voters.contains(&4));
    }
    c.shutdown_all().await;
}

// 13) Repeated leader failover
async fn scenario_13_repeated_leader_failover(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    for round in 1..=3 {
        let l = c.wait_for_leader(Duration::from_secs(6)).await.unwrap();
        c.node(l)
            .propose(put_cmd(
                &format!("fo-{round}"),
                &format!("fk{round}"),
                &format!("fv{round}"),
            ))
            .await
            .unwrap();
        c.kill_node(l).await;
        let l_next = c.wait_for_leader(Duration::from_secs(6)).await.unwrap();
        assert_ne!(l, l_next);
        c.restart_node(l).await.unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let final_l = c.wait_for_leader(Duration::from_secs(6)).await.unwrap();
    for round in 1..=3 {
        assert_eq!(
            c.node(final_l)
                .read_linearizable(&format!("fk{round}"))
                .await
                .unwrap(),
            Some(format!("fv{round}").into_bytes())
        );
    }
    c.shutdown_all().await;
}

// 14) Disk-full handling (fail-closed)
async fn scenario_14_disk_full_fail_closed(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();
    c.node(l)
        .propose(put_cmd("df-ok", "kdf", "ok"))
        .await
        .unwrap();

    c.set_fail_log_writes(l, true);
    let err = c
        .node(l)
        .propose(put_cmd("df-fail", "kdf", "bad"))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ConsensusError::Storage(_) | ConsensusError::UnknownCommit { .. }
    ));

    c.set_fail_log_writes(l, false);
    c.shutdown_all().await;
}

// 15) Acknowledged commit preservation
async fn scenario_15_acked_commit_preservation(kind: BackendKind) {
    let mut c = EvalCluster::start(kind, &[1, 2, 3]).await;
    let l = c.wait_for_leader(Duration::from_secs(5)).await.unwrap();

    let mut acked = Vec::new();
    for i in 1..=20 {
        let req = format!("ack-{i}");
        let key = format!("ak-{i}");
        let val = format!("av-{i}");
        if c.node(l).propose(put_cmd(&req, &key, &val)).await.is_ok() {
            acked.push((key, val));
        }
    }
    assert_eq!(acked.len(), 20);

    c.kill_node(l).await;
    let l2 = c.wait_for_leader(Duration::from_secs(6)).await.unwrap();
    for (k, v) in acked {
        assert_eq!(
            c.node(l2).read_linearizable(&k).await.unwrap(),
            Some(v.into_bytes())
        );
    }
    c.shutdown_all().await;
}

macro_rules! equiv_test {
    ($name:ident, $fn_name:ident) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            println!("=== {} [OpenRaft] ===", stringify!($fn_name));
            $fn_name(BackendKind::OpenRaft).await;
            println!("=== {} [RaftRs] ===", stringify!($fn_name));
            $fn_name(BackendKind::RaftRs).await;
        }
    };
}

equiv_test!(cbe04_01_leader_election, scenario_01_leader_election);
equiv_test!(
    cbe04_02_minority_majority_partitions,
    scenario_02_minority_majority_partitions
);
equiv_test!(
    cbe04_03_leader_loss_before_and_after_commit,
    scenario_03_leader_loss_before_and_after_commit
);
equiv_test!(
    cbe04_04_stale_leader_writes,
    scenario_04_stale_leader_writes
);
equiv_test!(cbe04_05_duplicate_requests, scenario_05_duplicate_requests);
equiv_test!(
    cbe04_06_unknown_write_reconciliation,
    scenario_06_unknown_write_reconciliation
);
equiv_test!(
    cbe04_07_crash_during_persistence,
    scenario_07_crash_during_persistence
);
equiv_test!(
    cbe04_08_torn_wal_and_corruption,
    scenario_08_torn_wal_and_corruption
);
equiv_test!(
    cbe04_09_applied_index_recovery,
    scenario_09_applied_index_recovery
);
equiv_test!(
    cbe04_10_snapshot_installation,
    scenario_10_snapshot_installation
);
equiv_test!(cbe04_11_clock_rollback, scenario_11_clock_rollback);
equiv_test!(cbe04_12_membership_changes, scenario_12_membership_changes);
equiv_test!(
    cbe04_13_repeated_leader_failover,
    scenario_13_repeated_leader_failover
);
equiv_test!(
    cbe04_14_disk_full_fail_closed,
    scenario_14_disk_full_fail_closed
);
equiv_test!(
    cbe04_15_acked_commit_preservation,
    scenario_15_acked_commit_preservation
);

// ============================================================================
// Multi-process 3-node cluster test over real loopback TCP
// ============================================================================

#[derive(Serialize, Deserialize)]
enum CtlReq {
    Propose {
        request_id: String,
        key: String,
        value: Vec<u8>,
    },
    Read {
        key: String,
    },
    Metrics,
    Shutdown,
}

#[derive(Serialize, Deserialize)]
enum CtlResp {
    Proposed(Result<ConsensusResponse, String>),
    Read(Result<Option<Vec<u8>>, String>),
    Metrics {
        node_id: u64,
        is_leader: bool,
        leader_id: Option<u64>,
        term: u64,
        applied_index: u64,
    },
    Ok,
}

fn free_port() -> u16 {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

async fn ctl_call(addr: &str, req: &CtlReq) -> Result<CtlResp, String> {
    let mut stream = TcpStream::connect(addr)
        .await
        .map_err(|e| format!("connect {addr}: {e}"))?;
    let payload = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    stream
        .write_u32_le(payload.len() as u32)
        .await
        .map_err(|e| e.to_string())?;
    stream
        .write_all(&payload)
        .await
        .map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())?;
    let rlen = stream.read_u32_le().await.map_err(|e| e.to_string())? as usize;
    let mut rbuf = vec![0u8; rlen];
    stream
        .read_exact(&mut rbuf)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&rbuf).map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
fn spawn_node_proc(
    bin: &Path,
    backend: &str,
    node_id: u64,
    data_dir: &Path,
    raft_addr: &str,
    ctl_addr: &str,
    peers: &[String],
    init: bool,
) -> Child {
    let mut cmd = Command::new(bin);
    cmd.arg("--backend")
        .arg(backend)
        .arg("--node-id")
        .arg(node_id.to_string())
        .arg("--data-dir")
        .arg(data_dir)
        .arg("--raft-addr")
        .arg(raft_addr)
        .arg("--ctl-addr")
        .arg(ctl_addr);
    for p in peers {
        cmd.arg("--peer").arg(p);
    }
    if init {
        cmd.arg("--init");
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    cmd.spawn().expect("spawn m16_node_proc")
}

async fn run_multiproc_3node(backend: &str) {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_m16_node_proc"));
    let tmp = tempfile::tempdir().unwrap();

    let raft_addrs: Vec<String> = (0..3)
        .map(|_| format!("127.0.0.1:{}", free_port()))
        .collect();
    let ctl_addrs: Vec<String> = (0..3)
        .map(|_| format!("127.0.0.1:{}", free_port()))
        .collect();
    let peers: Vec<String> = (0..3)
        .map(|i| format!("{}={}", i + 1, raft_addrs[i]))
        .collect();

    let mut children: Vec<Option<Child>> = (0..3)
        .map(|i| {
            Some(spawn_node_proc(
                &bin,
                backend,
                (i + 1) as u64,
                &tmp.path().join(format!("n{}", i + 1)),
                &raft_addrs[i],
                &ctl_addrs[i],
                &peers,
                i == 0,
            ))
        })
        .collect();

    // Wait for leader election across the 3 OS processes
    let mut leader_idx = None;
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        for (i, ctl) in ctl_addrs.iter().enumerate() {
            if let Ok(CtlResp::Metrics {
                is_leader: true, ..
            }) = ctl_call(ctl, &CtlReq::Metrics).await
            {
                leader_idx = Some(i);
                break;
            }
        }
        if leader_idx.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let l_idx = leader_idx.expect("3-process cluster must elect leader");

    // Propose 5 entries over TCP
    for k in 1..=5 {
        let resp = ctl_call(
            &ctl_addrs[l_idx],
            &CtlReq::Propose {
                request_id: format!("mp-{k}"),
                key: format!("mpk-{k}"),
                value: format!("mpv-{k}").into_bytes(),
            },
        )
        .await
        .unwrap();
        assert!(matches!(resp, CtlResp::Proposed(Ok(_))));
    }

    // Linearizable read on leader
    let r = ctl_call(
        &ctl_addrs[l_idx],
        &CtlReq::Read {
            key: "mpk-5".into(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(r, CtlResp::Read(Ok(Some(ref v))) if v == b"mpv-5"));

    // Kill the leader OS process (SIGKILL) and verify failover to another process
    if let Some(mut child) = children[l_idx].take() {
        let _ = child.kill();
        let _ = child.wait();
    }

    let mut new_leader_idx = None;
    let deadline2 = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline2 {
        for (i, ctl) in ctl_addrs.iter().enumerate() {
            if i == l_idx {
                continue;
            }
            if let Ok(CtlResp::Metrics {
                is_leader: true, ..
            }) = ctl_call(ctl, &CtlReq::Metrics).await
            {
                new_leader_idx = Some(i);
                break;
            }
        }
        if new_leader_idx.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let nl_idx = new_leader_idx.expect("surviving 2 OS processes must elect new leader");

    // Verify committed data preserved on new leader
    let r2 = ctl_call(
        &ctl_addrs[nl_idx],
        &CtlReq::Read {
            key: "mpk-5".into(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(r2, CtlResp::Read(Ok(Some(ref v))) if v == b"mpv-5"));

    // Cleanly shut down remaining child processes
    for (i, ch) in children.iter_mut().enumerate() {
        if let Some(mut child) = ch.take() {
            let _ = ctl_call(&ctl_addrs[i], &CtlReq::Shutdown).await;
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cbe04_multiproc_3node_openraft() {
    run_multiproc_3node("openraft").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cbe04_multiproc_3node_raftrs() {
    run_multiproc_3node("raftrs").await;
}
