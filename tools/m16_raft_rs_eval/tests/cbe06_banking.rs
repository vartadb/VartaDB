#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use m16_raft_rs_eval::{
    BackendKind, BankingLedgerClient, CdcAuditEvent, ClusterRole, OpenRaftAdapter, RaftRsAdapter,
    RaftRsDiskFaults, RaftRsNetworkRouter, VartaConsensus,
};
use openraft::BasicNode;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use varta_consensus::{
    ClusterId, ConsensusBudgets, ConsensusError, DiskFaultController, GroupId, NodeId,
    ReconciliationStatus, SimulatedNetworkRouter,
};
use varta_types::Decimal;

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

struct BankCluster {
    kind: BackendKind,
    _tmp: TempDir,
    root_dir: PathBuf,
    budgets: ConsensusBudgets,
    node_ids: Vec<NodeId>,
    nodes: BTreeMap<NodeId, NodeHandle>,
    openraft_router: SimulatedNetworkRouter,
    raftrs_router: RaftRsNetworkRouter,
}

impl BankCluster {
    async fn start(kind: BackendKind) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root_dir = tmp.path().to_path_buf();
        let budgets = ConsensusBudgets::default();
        let node_ids = vec![1, 2, 3];
        let openraft_router = SimulatedNetworkRouter::new();
        let raftrs_router = RaftRsNetworkRouter::new();
        let mut nodes = BTreeMap::new();

        for &id in &node_ids {
            let dir = root_dir.join(format!("node_{id}"));
            match kind {
                BackendKind::OpenRaft => {
                    let n = OpenRaftAdapter::start(
                        id,
                        ClusterId("cbe06-bank".into()),
                        GroupId("bank-g0".into()),
                        &dir,
                        budgets.clone(),
                        openraft_router.clone(),
                        DiskFaultController::new(),
                    )
                    .await
                    .unwrap();
                    nodes.insert(id, NodeHandle::OpenRaft(n));
                }
                BackendKind::RaftRs => {
                    let n = RaftRsAdapter::start(
                        id,
                        ClusterId("cbe06-bank".into()),
                        GroupId("bank-g0".into()),
                        &dir,
                        &node_ids,
                        budgets.clone(),
                        raftrs_router.clone(),
                        RaftRsDiskFaults::new(),
                    )
                    .await
                    .unwrap();
                    nodes.insert(id, NodeHandle::RaftRs(n));
                }
            }
        }

        if kind == BackendKind::OpenRaft {
            let mut members = BTreeMap::new();
            for &id in &node_ids {
                members.insert(id, BasicNode::new(format!("127.0.0.1:{}", 19100 + id)));
            }
            if let Some(NodeHandle::OpenRaft(first)) = nodes.get(&1) {
                first.initialize_cluster(members).await.unwrap();
            }
        }

        let c = Self {
            kind,
            _tmp: tmp,
            root_dir,
            budgets,
            node_ids,
            nodes,
            openraft_router,
            raftrs_router,
        };
        c.wait_for_leader(Duration::from_secs(6)).await.unwrap();
        c
    }

    async fn wait_for_leader(&self, timeout: Duration) -> Option<NodeId> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            for (&id, h) in &self.nodes {
                if h.as_trait().metrics().role == ClusterRole::Leader {
                    return Some(id);
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        None
    }

    fn node(&self, id: NodeId) -> &dyn VartaConsensus {
        self.nodes.get(&id).unwrap().as_trait()
    }

    async fn kill_node(&mut self, id: NodeId) {
        if let Some(h) = self.nodes.remove(&id) {
            let _ = h.as_trait().shutdown().await;
        }
    }

    async fn restart_node(&mut self, id: NodeId) {
        let dir = self.root_dir.join(format!("node_{id}"));
        match self.kind {
            BackendKind::OpenRaft => {
                let n = OpenRaftAdapter::start(
                    id,
                    ClusterId("cbe06-bank".into()),
                    GroupId("bank-g0".into()),
                    &dir,
                    self.budgets.clone(),
                    self.openraft_router.clone(),
                    DiskFaultController::new(),
                )
                .await
                .unwrap();
                self.nodes.insert(id, NodeHandle::OpenRaft(n));
            }
            BackendKind::RaftRs => {
                let n = RaftRsAdapter::start(
                    id,
                    ClusterId("cbe06-bank".into()),
                    GroupId("bank-g0".into()),
                    &dir,
                    &self.node_ids,
                    self.budgets.clone(),
                    self.raftrs_router.clone(),
                    RaftRsDiskFaults::new(),
                )
                .await
                .unwrap();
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

fn dec(cents: i128) -> Decimal {
    Decimal::new(cents, 2).unwrap()
}

async fn run_banking_suite(kind: BackendKind) {
    let mut c = BankCluster::start(kind).await;
    let l = c.wait_for_leader(Duration::from_secs(6)).await.unwrap();
    let ledger = BankingLedgerClient::new(c.node(l));

    // 1. Double-entry ledger + Seed accounts (exact Decimal minor units)
    let accts = ["acct_A", "acct_B", "acct_C", "acct_HOT"];
    for (idx, &a) in accts.iter().enumerate() {
        ledger
            .seed_account(&format!("seed-{idx}"), a, dec(100_000)) // $1,000.00 each
            .await
            .unwrap();
    }
    let expected_total = dec(400_000); // $4,000.00 invariant
    assert_eq!(ledger.sum_balances(&accts).await.unwrap(), expected_total);

    let mut events: Vec<CdcAuditEvent> = Vec::new();

    // 2. Account-to-account transfers
    for i in 1..=10 {
        let ev = ledger
            .transfer(&format!("tx-xfer-{i}"), "acct_A", "acct_B", dec(1_250), i)
            .await
            .unwrap();
        events.push(ev);
    }
    assert_eq!(
        ledger
            .read_account("acct_A")
            .await
            .unwrap()
            .unwrap()
            .balance,
        dec(87_500)
    );
    assert_eq!(
        ledger
            .read_account("acct_B")
            .await
            .unwrap()
            .unwrap()
            .balance,
        dec(112_500)
    );
    assert_eq!(ledger.sum_balances(&accts).await.unwrap(), expected_total);

    // 3. Duplicate payment submission (must be idempotent, zero double-posting)
    let dup_ev = ledger
        .transfer("tx-xfer-1", "acct_A", "acct_B", dec(1_250), 1)
        .await
        .unwrap();
    assert_eq!(dup_ev.tx_id, "tx-xfer-1");
    assert_eq!(
        ledger
            .read_account("acct_A")
            .await
            .unwrap()
            .unwrap()
            .balance,
        dec(87_500)
    );
    assert_eq!(
        ledger
            .read_account("acct_B")
            .await
            .unwrap()
            .unwrap()
            .balance,
        dec(112_500)
    );

    // 4. Concurrent account modifications (disjoint pairs concurrently)
    let l_arc: Arc<dyn VartaConsensus> = match kind {
        BackendKind::OpenRaft => {
            if let NodeHandle::OpenRaft(n) = c.nodes.get(&l).unwrap() {
                Arc::new(n.clone())
            } else {
                unreachable!()
            }
        }
        BackendKind::RaftRs => {
            if let NodeHandle::RaftRs(n) = c.nodes.get(&l).unwrap() {
                Arc::new(n.clone())
            } else {
                unreachable!()
            }
        }
    };

    let (r1, r2) = tokio::join!(
        async {
            let cli = BankingLedgerClient::new(l_arc.as_ref());
            cli.transfer("tx-conc-1", "acct_A", "acct_C", dec(500), 11)
                .await
        },
        async {
            let cli = BankingLedgerClient::new(l_arc.as_ref());
            cli.transfer("tx-conc-2", "acct_B", "acct_HOT", dec(750), 12)
                .await
        }
    );
    events.push(r1.unwrap());
    events.push(r2.unwrap());
    assert_eq!(ledger.sum_balances(&accts).await.unwrap(), expected_total);

    // 5. Hot-account contention (20 sequential/serialized postings into acct_HOT)
    for i in 1..=20 {
        let ev = ledger
            .transfer(
                &format!("tx-hot-{i}"),
                "acct_C",
                "acct_HOT",
                dec(100),
                20 + i,
            )
            .await
            .unwrap();
        events.push(ev);
    }
    assert_eq!(ledger.sum_balances(&accts).await.unwrap(), expected_total);

    // 6. Unknown transaction outcomes (reconcile committed vs never-committed)
    let rec_ok = c
        .node(l)
        .reconcile_request("tx-hot-20:journal")
        .await
        .unwrap();
    assert!(matches!(rec_ok, ReconciliationStatus::Committed(_)));
    let rec_none = c
        .node(l)
        .reconcile_request("tx-never-submitted:journal")
        .await
        .unwrap();
    assert_eq!(rec_none, ReconciliationStatus::NotCommitted);

    // Insufficient funds must be rejected without mutating balances
    let insuff = ledger
        .transfer("tx-insuff", "acct_A", "acct_B", dec(999_999_999), 99)
        .await
        .unwrap_err();
    assert!(matches!(insuff, ConsensusError::InvalidConfig(_)));
    assert_eq!(ledger.sum_balances(&accts).await.unwrap(), expected_total);

    // 7. Crash after durable commit: kill leader, elect new leader, restart old leader
    c.kill_node(l).await;
    let l2 = c.wait_for_leader(Duration::from_secs(6)).await.unwrap();
    assert_ne!(l, l2);

    // 8. Audit & CDC reconciliation on surviving leader
    {
        let ledger2 = BankingLedgerClient::new(c.node(l2));
        let balances = ledger2
            .reconcile_audit(&accts, expected_total, &events)
            .await
            .unwrap();
        assert_eq!(balances.len(), 4);
    }

    // Restart old leader and verify it recovers cleanly
    c.restart_node(l).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ledger2_after = BankingLedgerClient::new(c.node(l2));
    assert_eq!(
        ledger2_after.sum_balances(&accts).await.unwrap(),
        expected_total
    );

    c.shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cbe06_banking_openraft() {
    println!("=== CBE-06 Banking Workloads [OpenRaft] ===");
    run_banking_suite(BackendKind::OpenRaft).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cbe06_banking_raftrs() {
    println!("=== CBE-06 Banking Workloads [RaftRs] ===");
    run_banking_suite(BackendKind::RaftRs).await;
}
