#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use clap::Parser;
use m16_raft_rs_eval::{
    BackendKind, ClusterRole, OpenRaftAdapter, RaftRsAdapter, RaftRsDiskFaults,
    RaftRsNetworkRouter, VartaConsensus,
};
use openraft::BasicNode;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use varta_consensus::{
    ClusterId, CommandOp, ConsensusBudgets, ConsensusCommand, DiskFaultController, GroupId, NodeId,
    SimulatedNetworkRouter,
};

#[derive(Parser, Debug)]
struct Args {
    #[arg(long, default_value = "openraft")]
    backend: String,
    #[arg(long, default_value = "stable")]
    mode: String,
    #[arg(long)]
    secs: Option<u64>,
}

fn rss_kb() -> u64 {
    let pid = std::process::id().to_string();
    if let Ok(out) = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
    {
        if let Ok(s) = String::from_utf8(out.stdout) {
            if let Ok(kb) = s.trim().parse::<u64>() {
                return kb;
            }
        }
    }
    0
}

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

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let kind = match args.backend.as_str() {
        "openraft" => BackendKind::OpenRaft,
        "raftrs" => BackendKind::RaftRs,
        other => panic!("unknown backend: {other} (expected openraft|raftrs)"),
    };
    let disrupted = match args.mode.as_str() {
        "stable" => false,
        "disrupted" => true,
        other => panic!("unknown mode: {other} (expected stable|disrupted)"),
    };
    let duration_secs = args.secs.unwrap_or(if disrupted { 900 } else { 3600 });

    println!(
        "=== CBE-07 Soak Start: backend={} mode={} secs={} ===",
        kind, args.mode, duration_secs
    );

    let tmp = tempfile::tempdir().unwrap();
    let budgets = ConsensusBudgets::default();
    let node_ids = vec![1, 2, 3];
    let or_router = SimulatedNetworkRouter::new();
    let rrs_router = RaftRsNetworkRouter::new();
    let mut nodes: BTreeMap<NodeId, NodeHandle> = BTreeMap::new();

    for &id in &node_ids {
        let dir = tmp.path().join(format!("n{id}"));
        match kind {
            BackendKind::OpenRaft => {
                let n = OpenRaftAdapter::start(
                    id,
                    ClusterId("cbe07".into()),
                    GroupId("soak".into()),
                    &dir,
                    budgets.clone(),
                    or_router.clone(),
                    DiskFaultController::new(),
                )
                .await
                .unwrap();
                nodes.insert(id, NodeHandle::OpenRaft(n));
            }
            BackendKind::RaftRs => {
                let n = RaftRsAdapter::start(
                    id,
                    ClusterId("cbe07".into()),
                    GroupId("soak".into()),
                    &dir,
                    &node_ids,
                    budgets.clone(),
                    rrs_router.clone(),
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
            members.insert(id, BasicNode::new(format!("127.0.0.1:{}", 19400 + id)));
        }
        if let Some(NodeHandle::OpenRaft(first)) = nodes.get(&1) {
            first.initialize_cluster(members).await.unwrap();
        }
    }

    let find_leader = |nodes: &BTreeMap<NodeId, NodeHandle>| -> Option<NodeId> {
        for (&id, h) in nodes {
            if h.as_trait().metrics().role == ClusterRole::Leader {
                return Some(id);
            }
        }
        None
    };

    let deadline_init = Instant::now() + Duration::from_secs(6);
    while find_leader(&nodes).is_none() && Instant::now() < deadline_init {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let start = Instant::now();
    let end = start + Duration::from_secs(duration_secs);
    let mut next_log = start + Duration::from_secs(2);
    let mut next_fault = start + Duration::from_secs(3);

    let mut commits = 0u64;
    let mut reads = 0u64;
    let mut errors = 0u64;
    let mut seq = 0u64;
    let mut last_key = String::new();
    let mut last_val = Vec::new();
    let mut isolated_node: Option<NodeId> = None;

    while Instant::now() < end {
        if disrupted && Instant::now() >= next_fault {
            if let Some(iso) = isolated_node.take() {
                match kind {
                    BackendKind::OpenRaft => or_router.heal_all(),
                    BackendKind::RaftRs => rrs_router.heal_all(),
                }
                println!("SOAK_FAULT | healed node {iso}");
            } else if let Some(lid) = find_leader(&nodes) {
                match kind {
                    BackendKind::OpenRaft => or_router.isolate_node(lid, &node_ids),
                    BackendKind::RaftRs => rrs_router.isolate_node(lid, &node_ids),
                }
                isolated_node = Some(lid);
                println!("SOAK_FAULT | isolated leader node {lid}");
            }
            next_fault = Instant::now() + Duration::from_secs(3);
        }

        let Some(lid) = find_leader(&nodes) else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let leader = nodes.get(&lid).unwrap().as_trait();

        seq += 1;
        let key = format!("soak-k-{}", seq % 100);
        let val = format!("soak-v-{seq}").into_bytes();
        let cmd = ConsensusCommand {
            request_id: format!("soak-{seq}"),
            client_id: "cbe07".into(),
            hlc: None,
            op: CommandOp::Put {
                key: key.clone(),
                value: val.clone(),
            },
        };
        match leader.propose(cmd).await {
            Ok(_) => {
                commits += 1;
                last_key = key.clone();
                last_val = val;
            }
            Err(_) => {
                errors += 1;
            }
        }

        if !last_key.is_empty() {
            match leader.read_linearizable(&last_key).await {
                Ok(_) => reads += 1,
                Err(_) => errors += 1,
            }
        }

        if Instant::now() >= next_log {
            let m = leader.metrics();
            println!(
                "SOAK_STAT | t={}s | commits={} reads={} errors={} fsync={} rss={}KB",
                start.elapsed().as_secs(),
                commits,
                reads,
                errors,
                m.fsync_count,
                rss_kb()
            );
            next_log = Instant::now() + Duration::from_secs(2);
        }
    }

    if isolated_node.is_some() {
        match kind {
            BackendKind::OpenRaft => or_router.heal_all(),
            BackendKind::RaftRs => rrs_router.heal_all(),
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    // Post-soak recovery & linearizable read verification
    let mut final_leader = None;
    let dl = Instant::now() + Duration::from_secs(6);
    while Instant::now() < dl {
        if let Some(lid) = find_leader(&nodes) {
            final_leader = Some(lid);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let fl = final_leader.expect("post-soak leader must exist");
    if !last_key.is_empty() {
        let got = nodes
            .get(&fl)
            .unwrap()
            .as_trait()
            .read_linearizable(&last_key)
            .await
            .expect("post-soak linearizable read must succeed");
        assert_eq!(got, Some(last_val));
    }

    let final_m = nodes.get(&fl).unwrap().as_trait().metrics();
    println!(
        "=== CBE-07 Soak Complete: backend={} commits={} reads={} errors={} fsync={} rss={}KB applied={} ===",
        kind,
        commits,
        reads,
        errors,
        final_m.fsync_count,
        rss_kb(),
        final_m.applied_index
    );

    for (_, h) in nodes {
        let _ = h.as_trait().shutdown().await;
    }
}
