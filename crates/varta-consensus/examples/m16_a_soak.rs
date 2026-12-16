#![forbid(unsafe_code)]

//! M16-A Single-Group Consensus Soak Runner (`A06` prep — 3,600s default via `M16A_SOAK_SECS`).

use openraft::BasicNode;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use varta_consensus::{
    ClusterId, CommandOp, ConsensusBudgets, ConsensusCommand, ConsensusNode, DiskFaultController,
    GroupId, NodeId, SimulatedNetworkRouter,
};

async fn find_leader(nodes: &BTreeMap<NodeId, ConsensusNode>) -> Option<NodeId> {
    for _ in 0..80 {
        for (&id, node) in nodes {
            let m = node.metrics();
            if m.current_leader == Some(id) && m.state == openraft::ServerState::Leader {
                return Some(id);
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let soak_secs: u64 = std::env::var("M16A_SOAK_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3600);

    let mut base_dir = std::env::temp_dir();
    base_dir.push(format!("varta_m16a_soak_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base_dir);
    std::fs::create_dir_all(&base_dir)?;

    let router = SimulatedNetworkRouter::new();
    let budgets = ConsensusBudgets::default();
    let mut nodes = BTreeMap::new();

    for id in [1_u64, 2, 3] {
        let node = ConsensusNode::start(
            id,
            ClusterId("m16a-soak".to_string()),
            GroupId("group-0".to_string()),
            base_dir.join(format!("node-{id}")),
            budgets.clone(),
            router.clone(),
            DiskFaultController::new(),
        )
        .await?;
        nodes.insert(id, node);
    }

    let mut members = BTreeMap::new();
    members.insert(1, BasicNode::new("127.0.0.1:9201"));
    members.insert(2, BasicNode::new("127.0.0.1:9202"));
    members.insert(3, BasicNode::new("127.0.0.1:9203"));
    if let Some(n1) = nodes.get(&1) {
        n1.initialize_cluster(members).await?;
    }

    let start = Instant::now();
    let deadline = start + Duration::from_secs(soak_secs);
    let mut seq: u64 = 0;
    let mut commits: u64 = 0;
    let mut reads: u64 = 0;
    let mut errors: u64 = 0;

    while Instant::now() < deadline {
        let Some(leader_id) = find_leader(&nodes).await else {
            errors += 1;
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };

        if let Some(leader) = nodes.get(&leader_id) {
            seq += 1;
            let key = format!("soak-k-{}", seq % 128);
            let val = format!("v-{seq}").into_bytes();
            let cmd = ConsensusCommand {
                request_id: format!("soak-req-{seq}"),
                client_id: "soak-client".to_string(),
                hlc: None,
                op: CommandOp::Put {
                    key: key.clone(),
                    value: val.clone(),
                },
            };

            match leader.propose(cmd).await {
                Ok(_) => {
                    commits += 1;
                    match leader.read_linearizable(&key).await {
                        Ok(Some(got)) if got == val => {
                            reads += 1;
                        }
                        Ok(other) => {
                            errors += 1;
                            eprintln!("linearizability mismatch at seq={seq}: got={other:?}");
                        }
                        Err(e) => {
                            errors += 1;
                            eprintln!("read_linearizable error at seq={seq}: {e}");
                        }
                    }
                }
                Err(e) => {
                    errors += 1;
                    eprintln!("propose error at seq={seq}: {e}");
                }
            }
        }

        // Periodic minority partition/heal every 250 ops.
        if seq.is_multiple_of(250) {
            if let Some(leader_id) = find_leader(&nodes).await {
                let target = if leader_id == 1 { 2 } else { 1 };
                router.isolate_node(target, &[1, 2, 3]);
                tokio::time::sleep(Duration::from_millis(150)).await;
                router.heal_all();
            }
        }
    }

    println!(
        "soak_secs={soak_secs} elapsed_s={:.2} commits={commits} reads={reads} errors={errors}",
        start.elapsed().as_secs_f64()
    );

    for (_, node) in nodes {
        let _ = node.shutdown().await;
    }
    let _ = std::fs::remove_dir_all(&base_dir);

    if errors > 0 {
        return Err(format!("soak completed with {errors} errors").into());
    }
    Ok(())
}
