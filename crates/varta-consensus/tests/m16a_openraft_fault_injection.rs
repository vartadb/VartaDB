#![forbid(unsafe_code)]

//! M16-A Actual OpenRaft-Backed 3-Voter Fault-Injection Suite (`A04`, 15 tests).

use openraft::BasicNode;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use varta_consensus::{
    ApplyOutcome, ClusterId, CommandOp, ConsensusBudgets, ConsensusCommand, ConsensusError,
    ConsensusNode, DiskFaultController, GroupId, NodeId, ReconciliationStatus,
    SimulatedNetworkRouter,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn test_budgets() -> ConsensusBudgets {
    ConsensusBudgets {
        heartbeat_interval_ms: 80,
        election_timeout_min_ms: 400,
        election_timeout_max_ms: 700,
        read_index_timeout_ms: 1500,
        ..ConsensusBudgets::default()
    }
}

fn three_members() -> BTreeMap<NodeId, BasicNode> {
    let mut m = BTreeMap::new();
    m.insert(1, BasicNode::new("127.0.0.1:9001"));
    m.insert(2, BasicNode::new("127.0.0.1:9002"));
    m.insert(3, BasicNode::new("127.0.0.1:9003"));
    m
}

struct TestCluster {
    base_dir: PathBuf,
    router: SimulatedNetworkRouter,
    faults: BTreeMap<NodeId, DiskFaultController>,
    nodes: BTreeMap<NodeId, ConsensusNode>,
    budgets: ConsensusBudgets,
}

impl TestCluster {
    async fn start_3_nodes(name: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let mut base_dir = std::env::temp_dir();
        base_dir.push(format!("varta_m16a_{}_{}", name, uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base_dir)?;

        let router = SimulatedNetworkRouter::new();
        let budgets = test_budgets();
        let mut faults = BTreeMap::new();
        let mut nodes = BTreeMap::new();

        for id in [1_u64, 2, 3] {
            let fc = DiskFaultController::new();
            let node_dir = base_dir.join(format!("node-{id}"));
            let node = ConsensusNode::start(
                id,
                ClusterId("m16a-test-cluster".to_string()),
                GroupId("group-0".to_string()),
                &node_dir,
                budgets.clone(),
                router.clone(),
                fc.clone(),
            )
            .await?;
            faults.insert(id, fc);
            nodes.insert(id, node);
        }

        if let Some(n1) = nodes.get(&1) {
            n1.initialize_cluster(three_members()).await?;
        }

        let cluster = Self {
            base_dir,
            router,
            faults,
            nodes,
            budgets,
        };
        let _ = cluster.wait_for_leader(&[1, 2, 3]).await?;
        Ok(cluster)
    }

    async fn wait_for_leader(
        &self,
        candidates: &[NodeId],
    ) -> Result<NodeId, Box<dyn std::error::Error>> {
        for _ in 0..160 {
            for &id in candidates {
                if let Some(node) = self.nodes.get(&id) {
                    let m = node.metrics();
                    if m.current_leader == Some(id)
                        && m.state == openraft::ServerState::Leader
                        && m.last_applied.is_some()
                    {
                        if node.read_linearizable("__leader_probe__").await.is_ok() {
                            return Ok(id);
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(format!("timed out waiting for leader among {candidates:?}").into())
    }

    async fn wait_for_applied(
        &self,
        id: NodeId,
        min_index: u64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let node = self
            .nodes
            .get(&id)
            .ok_or_else(|| format!("missing node {id}"))?;
        for _ in 0..80 {
            if node.state_machine().applied_index().await? >= min_index {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Err(format!("node {id} did not reach applied_index {min_index}").into())
    }

    async fn restart_node(&mut self, id: NodeId) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(old) = self.nodes.remove(&id) {
            let _ = old.shutdown().await;
        }
        let fc = self
            .faults
            .get(&id)
            .cloned()
            .unwrap_or_else(DiskFaultController::new);
        let node_dir = self.base_dir.join(format!("node-{id}"));
        let node = ConsensusNode::start(
            id,
            ClusterId("m16a-test-cluster".to_string()),
            GroupId("group-0".to_string()),
            &node_dir,
            self.budgets.clone(),
            self.router.clone(),
            fc,
        )
        .await?;
        self.nodes.insert(id, node);
        Ok(())
    }

    async fn shutdown_all(self) {
        for (_, node) in self.nodes {
            let _ = node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(&self.base_dir);
    }
}

fn put_cmd(req_id: &str, key: &str, val: &[u8]) -> ConsensusCommand {
    ConsensusCommand {
        request_id: req_id.to_string(),
        client_id: "client-1".to_string(),
        hlc: None,
        op: CommandOp::Put {
            key: key.to_string(),
            value: val.to_vec(),
        },
    }
}

#[tokio::test]
async fn t01_three_node_initial_election() -> TestResult {
    let cluster = TestCluster::start_3_nodes("t01").await?;
    let leader_id = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let leader = cluster.nodes.get(&leader_id).ok_or("missing leader")?;

    // Linearizable ReadIndex succeeds on leader.
    let val = leader.read_linearizable("missing-key").await?;
    assert_eq!(val, None);

    // Followers reject proposals and ReadIndex with NotLeader.
    for id in [1_u64, 2, 3] {
        if id != leader_id {
            let follower = cluster.nodes.get(&id).ok_or("missing follower")?;
            let read_res = follower.read_linearizable("missing-key").await;
            assert!(matches!(read_res, Err(ConsensusError::NotLeader { .. })));
            let write_res = follower.propose(put_cmd("req-f", "k", b"v")).await;
            assert!(matches!(write_res, Err(ConsensusError::NotLeader { .. })));
        }
    }

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t02_leader_crash_before_durable_quorum() -> TestResult {
    let mut cluster = TestCluster::start_3_nodes("t02").await?;
    let l1 = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let others: Vec<NodeId> = [1_u64, 2, 3].into_iter().filter(|&x| x != l1).collect();

    // Isolate l1 before proposing so it cannot reach quorum.
    cluster.router.isolate_node(l1, &[1, 2, 3]);
    let l1_node = cluster.nodes.get(&l1).ok_or("missing l1")?;
    let propose_fut = l1_node.propose(put_cmd("req-uncommitted", "k_unc", b"v_unc"));
    let res = tokio::time::timeout(Duration::from_millis(700), propose_fut).await;
    if let Ok(inner) = res {
        assert!(
            matches!(
                inner,
                Err(ConsensusError::UnknownCommit { .. } | ConsensusError::NotLeader { .. })
            ),
            "unexpected outcome on isolated leader: {inner:?}"
        );
    }

    // Crash/remove l1; remaining 2 nodes elect a new leader.
    if let Some(old) = cluster.nodes.remove(&l1) {
        let _ = old.shutdown().await;
    }
    let l2 = cluster.wait_for_leader(&others).await?;
    let l2_node = cluster.nodes.get(&l2).ok_or("missing l2")?;

    assert_eq!(l2_node.read_linearizable("k_unc").await?, None);
    let recon = l2_node.reconcile_request("req-uncommitted").await?;
    assert_eq!(recon, ReconciliationStatus::NotCommitted);

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t03_leader_crash_after_durable_quorum() -> TestResult {
    let mut cluster = TestCluster::start_3_nodes("t03").await?;
    let l1 = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let others: Vec<NodeId> = [1_u64, 2, 3].into_iter().filter(|&x| x != l1).collect();

    let l1_node = cluster.nodes.get(&l1).ok_or("missing l1")?;
    let resp = l1_node
        .propose(put_cmd("req-dur", "k_dur", b"v_dur"))
        .await?;
    assert!(resp.applied_index >= 1);

    // Immediately crash l1.
    if let Some(old) = cluster.nodes.remove(&l1) {
        let _ = old.shutdown().await;
    }

    let l2 = cluster.wait_for_leader(&others).await?;
    let l2_node = cluster.nodes.get(&l2).ok_or("missing l2")?;
    assert_eq!(
        l2_node.read_linearizable("k_dur").await?,
        Some(b"v_dur".to_vec())
    );

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t04_minority_network_partition() -> TestResult {
    let cluster = TestCluster::start_3_nodes("t04").await?;
    let l1 = cluster.wait_for_leader(&[1, 2, 3]).await?;

    // Isolate l1 into a 1-node minority.
    cluster.router.isolate_node(l1, &[1, 2, 3]);
    let l1_node = cluster.nodes.get(&l1).ok_or("missing l1")?;

    // Wait past election/heartbeat window so l1 loses quorum.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let read_res = l1_node.read_linearizable("any").await;
    assert!(
        matches!(
            read_res,
            Err(ConsensusError::Unavailable(_) | ConsensusError::NotLeader { .. })
        ),
        "minority node must fail closed on ReadIndex: {read_res:?}"
    );

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t05_majority_availability() -> TestResult {
    let cluster = TestCluster::start_3_nodes("t05").await?;
    let l1 = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let others: Vec<NodeId> = [1_u64, 2, 3].into_iter().filter(|&x| x != l1).collect();

    cluster.router.isolate_node(l1, &[1, 2, 3]);
    let l2 = cluster.wait_for_leader(&others).await?;
    let l2_node = cluster.nodes.get(&l2).ok_or("missing l2")?;

    let resp = l2_node
        .propose(put_cmd("req-maj", "k_maj", b"v_maj"))
        .await?;
    assert!(resp.applied_index >= 1);
    assert_eq!(
        l2_node.read_linearizable("k_maj").await?,
        Some(b"v_maj".to_vec())
    );

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t06_stale_leader_proposals() -> TestResult {
    let cluster = TestCluster::start_3_nodes("t06").await?;
    let l1 = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let others: Vec<NodeId> = [1_u64, 2, 3].into_iter().filter(|&x| x != l1).collect();

    cluster.router.isolate_node(l1, &[1, 2, 3]);
    let l2 = cluster.wait_for_leader(&others).await?;
    let l2_term = cluster
        .nodes
        .get(&l2)
        .ok_or("missing l2")?
        .metrics()
        .current_term;

    // Stale leader proposal must fail closed.
    let l1_node = cluster.nodes.get(&l1).ok_or("missing l1")?;
    let stale_res = tokio::time::timeout(
        Duration::from_millis(700),
        l1_node.propose(put_cmd("req-stale", "k_stale", b"v_stale")),
    )
    .await;
    if let Ok(inner) = stale_res {
        assert!(inner.is_err(), "stale leader must not succeed: {inner:?}");
    }

    // Heal partition: l1 must step down and adopt >= l2_term.
    cluster.router.heal_all();
    for _ in 0..40 {
        let m = l1_node.metrics();
        if m.current_term >= l2_term && m.state != openraft::ServerState::Leader {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let l1_metrics = l1_node.metrics();
    assert!(l1_metrics.current_term >= l2_term);
    assert_ne!(l1_metrics.state, openraft::ServerState::Leader);

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t07_conflicting_uncommitted_log_entries() -> TestResult {
    let cluster = TestCluster::start_3_nodes("t07").await?;
    let l1 = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let others: Vec<NodeId> = [1_u64, 2, 3].into_iter().filter(|&x| x != l1).collect();

    // Isolate l1 and attempt an uncommitted write (enters l1's local log only).
    cluster.router.isolate_node(l1, &[1, 2, 3]);
    let l1_node = cluster.nodes.get(&l1).ok_or("missing l1")?;
    let _ = tokio::time::timeout(
        Duration::from_millis(300),
        l1_node.propose(put_cmd("req-conflict-1", "k_conf", b"stale_val")),
    )
    .await;

    // Majority elects l2 and commits a different value for k_conf.
    let l2 = cluster.wait_for_leader(&others).await?;
    let l2_node = cluster.nodes.get(&l2).ok_or("missing l2")?;
    let committed = l2_node
        .propose(put_cmd("req-conflict-2", "k_conf", b"authoritative_val"))
        .await?;

    // Heal partition and verify l1 truncates conflict and converges.
    cluster.router.heal_all();
    cluster
        .wait_for_applied(l1, committed.applied_index)
        .await?;
    assert_eq!(
        l1_node.state_machine().get_value("k_conf").await?,
        Some(b"authoritative_val".to_vec())
    );

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t08_duplicate_network_messages() -> TestResult {
    let cluster = TestCluster::start_3_nodes("t08").await?;
    let leader_id = cluster.wait_for_leader(&[1, 2, 3]).await?;

    for from in [1_u64, 2, 3] {
        for to in [1_u64, 2, 3] {
            if from != to {
                cluster.router.set_duplicate_link(from, to, true);
            }
        }
    }

    let leader = cluster.nodes.get(&leader_id).ok_or("missing leader")?;
    let mut last_idx = 0;
    for i in 0..5 {
        let resp = leader
            .propose(put_cmd(
                &format!("req-dup-net-{i}"),
                &format!("k-{i}"),
                format!("v-{i}").as_bytes(),
            ))
            .await?;
        last_idx = resp.applied_index;
    }

    for id in [1_u64, 2, 3] {
        cluster.wait_for_applied(id, last_idx).await?;
        let n = cluster.nodes.get(&id).ok_or("missing node")?;
        assert_eq!(
            n.state_machine().get_value("k-4").await?,
            Some(b"v-4".to_vec())
        );
    }

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t09_out_of_order_delivery() -> TestResult {
    let cluster = TestCluster::start_3_nodes("t09").await?;
    let leader_id = cluster.wait_for_leader(&[1, 2, 3]).await?;

    // Asymmetric delays cause out-of-order RPC arrival across followers.
    for from in [1_u64, 2, 3] {
        for to in [1_u64, 2, 3] {
            if from != to {
                let delay = if to == 2 { 35 } else { 5 };
                cluster.router.set_link_delay_ms(from, to, delay);
            }
        }
    }

    let leader = cluster.nodes.get(&leader_id).ok_or("missing leader")?;
    let mut last_idx = 0;
    for i in 0..5 {
        let resp = leader
            .propose(put_cmd(
                &format!("req-ooo-{i}"),
                &format!("ooo-{i}"),
                format!("val-{i}").as_bytes(),
            ))
            .await?;
        last_idx = resp.applied_index;
    }

    for id in [1_u64, 2, 3] {
        cluster.wait_for_applied(id, last_idx).await?;
    }
    assert_eq!(
        leader.read_linearizable("ooo-4").await?,
        Some(b"val-4".to_vec())
    );

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t10_node_restart() -> TestResult {
    let mut cluster = TestCluster::start_3_nodes("t10").await?;
    let leader_id = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let follower_id = [1_u64, 2, 3]
        .into_iter()
        .find(|&x| x != leader_id)
        .ok_or("missing follower")?;

    let leader = cluster.nodes.get(&leader_id).ok_or("missing leader")?;
    let resp = leader
        .propose(put_cmd("req-rst-1", "k_rst", b"v_rst"))
        .await?;
    cluster
        .wait_for_applied(follower_id, resp.applied_index)
        .await?;

    // Restart follower from durable disk.
    cluster.restart_node(follower_id).await?;
    let leader = cluster.nodes.get(&leader_id).ok_or("missing leader")?;
    let resp2 = leader
        .propose(put_cmd("req-rst-2", "k_rst2", b"v_rst2"))
        .await?;
    cluster
        .wait_for_applied(follower_id, resp2.applied_index)
        .await?;

    let restarted = cluster.nodes.get(&follower_id).ok_or("missing restarted")?;
    assert_eq!(
        restarted.state_machine().get_value("k_rst").await?,
        Some(b"v_rst".to_vec())
    );
    assert_eq!(
        restarted.state_machine().get_value("k_rst2").await?,
        Some(b"v_rst2".to_vec())
    );

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t11_disk_write_failures() -> TestResult {
    let mut cluster = TestCluster::start_3_nodes("t11").await?;
    let leader_id = cluster.wait_for_leader(&[1, 2, 3]).await?;

    // Inject disk write failure on both followers so quorum cannot durably fsync.
    let followers: Vec<NodeId> = [1_u64, 2, 3]
        .into_iter()
        .filter(|&id| id != leader_id)
        .collect();
    for &id in &followers {
        if let Some(fc) = cluster.faults.get(&id) {
            fc.set_fail_log_writes(true);
        }
    }

    let leader = cluster.nodes.get(&leader_id).ok_or("missing leader")?;
    let fail_res = tokio::time::timeout(
        Duration::from_millis(600),
        leader.propose(put_cmd("req-disk-fail", "k_df", b"v_df")),
    )
    .await;
    if let Ok(inner) = fail_res {
        assert!(
            inner.is_err(),
            "write must fail closed when quorum cannot fsync"
        );
    }

    // Clear disk fault and restart the faulted followers so they recover from fatal StorageError.
    for fc in cluster.faults.values() {
        fc.set_fail_log_writes(false);
    }
    for id in followers {
        cluster.restart_node(id).await?;
    }
    let leader_id2 = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let leader2 = cluster.nodes.get(&leader_id2).ok_or("missing leader2")?;
    let ok_resp = leader2
        .propose(put_cmd("req-disk-ok", "k_ok", b"v_ok"))
        .await?;
    assert!(ok_resp.applied_index >= 1);
    assert_eq!(
        leader2.read_linearizable("k_ok").await?,
        Some(b"v_ok".to_vec())
    );

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t12_applied_index_recovery() -> TestResult {
    let mut cluster = TestCluster::start_3_nodes("t12").await?;
    let leader_id = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let follower_id = [1_u64, 2, 3]
        .into_iter()
        .find(|&x| x != leader_id)
        .ok_or("missing follower")?;

    let leader = cluster.nodes.get(&leader_id).ok_or("missing leader")?;
    let mut last_idx = 0;
    for i in 0..4 {
        let r = leader
            .propose(put_cmd(&format!("req-app-{i}"), &format!("ka-{i}"), b"val"))
            .await?;
        last_idx = r.applied_index;
    }
    cluster.wait_for_applied(follower_id, last_idx).await?;

    // Restart follower and verify durable applied_index and dedup table survive.
    cluster.restart_node(follower_id).await?;
    let restarted = cluster.nodes.get(&follower_id).ok_or("missing restarted")?;
    let recovered_idx = restarted.state_machine().applied_index().await?;
    assert!(recovered_idx >= last_idx);
    assert!(restarted
        .state_machine()
        .lookup_dedup("req-app-3")
        .await?
        .is_some());

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t13_repeated_failover() -> TestResult {
    let mut cluster = TestCluster::start_3_nodes("t13").await?;

    for round in 0..3_u64 {
        let l = cluster.wait_for_leader(&[1, 2, 3]).await?;
        let node = cluster.nodes.get(&l).ok_or("missing leader")?;
        let r = node
            .propose(put_cmd(
                &format!("req-fo-{round}"),
                &format!("kfo-{round}"),
                format!("vfo-{round}").as_bytes(),
            ))
            .await?;
        assert!(r.applied_index >= 1);

        // Restart the current leader to force failover to another node.
        cluster.restart_node(l).await?;
    }

    let final_leader_id = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let final_leader = cluster
        .nodes
        .get(&final_leader_id)
        .ok_or("missing final leader")?;
    for round in 0..3_u64 {
        let got = final_leader
            .read_linearizable(&format!("kfo-{round}"))
            .await?;
        assert_eq!(got, Some(format!("vfo-{round}").into_bytes()));
    }

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t14_duplicate_client_requests() -> TestResult {
    let cluster = TestCluster::start_3_nodes("t14").await?;
    let leader_id = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let leader = cluster.nodes.get(&leader_id).ok_or("missing leader")?;

    let first = leader.propose(put_cmd("req-idem-1", "k_id", b"v1")).await?;
    assert!(matches!(
        first.outcome,
        ApplyOutcome::Applied {
            deduplicated: false,
            ..
        }
    ));

    // Exact replay returns original applied_index with deduplicated = true.
    let replay = leader.propose(put_cmd("req-idem-1", "k_id", b"v1")).await?;
    assert_eq!(replay.applied_index, first.applied_index);
    assert!(matches!(
        replay.outcome,
        ApplyOutcome::Applied {
            deduplicated: true,
            ..
        }
    ));

    // Conflicting payload with same request_id fails closed.
    let conflict = leader.propose(put_cmd("req-idem-1", "k_id", b"v2")).await;
    assert!(matches!(
        conflict,
        Err(ConsensusError::IdempotencyConflict { .. })
    ));
    assert_eq!(
        leader.read_linearizable("k_id").await?,
        Some(b"v1".to_vec())
    );

    cluster.shutdown_all().await;
    Ok(())
}

#[tokio::test]
async fn t15_unknown_commit_outcome_reconciliation() -> TestResult {
    let mut cluster = TestCluster::start_3_nodes("t15").await?;
    let l1 = cluster.wait_for_leader(&[1, 2, 3]).await?;
    let others: Vec<NodeId> = [1_u64, 2, 3].into_iter().filter(|&x| x != l1).collect();

    // Case A: Committed request reconciled after failover.
    let l1_node = cluster.nodes.get(&l1).ok_or("missing l1")?;
    let committed_resp = l1_node
        .propose(put_cmd("req-known-commit", "k_rec", b"v_rec"))
        .await?;

    // Isolate l1 and propose an uncommittable request -> UnknownCommit.
    cluster.router.isolate_node(l1, &[1, 2, 3]);
    let _ = tokio::time::timeout(
        Duration::from_millis(400),
        l1_node.propose(put_cmd("req-uncertain", "k_unc2", b"v_unc2")),
    )
    .await;

    // Fail over to remaining majority and reconcile both requests via ReadIndex.
    if let Some(old) = cluster.nodes.remove(&l1) {
        let _ = old.shutdown().await;
    }
    let l2 = cluster.wait_for_leader(&others).await?;
    let l2_node = cluster.nodes.get(&l2).ok_or("missing l2")?;

    let status_committed = l2_node.reconcile_request("req-known-commit").await?;
    match status_committed {
        ReconciliationStatus::Committed(r) => {
            assert_eq!(r.applied_index, committed_resp.applied_index);
        }
        ReconciliationStatus::NotCommitted => {
            return Err("expected req-known-commit to be Committed".into());
        }
    }

    let status_not_committed = l2_node.reconcile_request("req-uncertain").await?;
    assert_eq!(status_not_committed, ReconciliationStatus::NotCommitted);

    cluster.shutdown_all().await;
    Ok(())
}
