#![forbid(unsafe_code)]

//! M16-A Single-Group Consensus Benchmark (`A06` prep — do not run until coordinated).

use openraft::BasicNode;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use varta_consensus::{
    ClusterId, CommandOp, ConsensusBudgets, ConsensusCommand, ConsensusNode, DiskFaultController,
    GroupId, SimulatedNetworkRouter,
};

fn percentile_us(sorted_us: &[u128], pct: usize) -> u128 {
    if sorted_us.is_empty() {
        return 0;
    }
    let idx = ((sorted_us.len() - 1) * pct) / 100;
    sorted_us[idx]
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ops: usize = std::env::var("M16A_BENCH_OPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    let reps: usize = std::env::var("M16A_BENCH_REPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);

    for rep in 1..=reps {
        let mut base_dir = std::env::temp_dir();
        base_dir.push(format!("varta_m16a_bench_{rep}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base_dir);
        std::fs::create_dir_all(&base_dir)?;

        let router = SimulatedNetworkRouter::new();
        let budgets = ConsensusBudgets::default();
        let mut nodes = BTreeMap::new();
        for id in [1_u64, 2, 3] {
            let node = ConsensusNode::start(
                id,
                ClusterId("m16a-bench".to_string()),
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
        members.insert(1, BasicNode::new("127.0.0.1:9101"));
        members.insert(2, BasicNode::new("127.0.0.1:9102"));
        members.insert(3, BasicNode::new("127.0.0.1:9103"));
        if let Some(n1) = nodes.get(&1) {
            n1.initialize_cluster(members).await?;
        }

        let mut leader_id = None;
        for _ in 0..100 {
            for (&id, node) in &nodes {
                let m = node.metrics();
                if m.current_leader == Some(id) && m.state == openraft::ServerState::Leader {
                    leader_id = Some(id);
                    break;
                }
            }
            if leader_id.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let leader_id = leader_id.ok_or("timed out waiting for leader")?;
        let leader = nodes.get(&leader_id).ok_or("missing leader")?;

        let mut write_lat_us = Vec::with_capacity(ops);
        let write_start = Instant::now();
        for i in 0..ops {
            let t0 = Instant::now();
            let _ = leader
                .propose(ConsensusCommand {
                    request_id: format!("bench-w-{rep}-{i}"),
                    client_id: "bench".to_string(),
                    hlc: None,
                    op: CommandOp::Put {
                        key: format!("k-{}", i % 64),
                        value: vec![0xAB; 64],
                    },
                })
                .await?;
            write_lat_us.push(t0.elapsed().as_micros());
        }
        let write_total_s = write_start.elapsed().as_secs_f64().max(1e-9);

        let mut read_lat_us = Vec::with_capacity(ops);
        let read_start = Instant::now();
        for i in 0..ops {
            let t0 = Instant::now();
            let _ = leader.read_linearizable(&format!("k-{}", i % 64)).await?;
            read_lat_us.push(t0.elapsed().as_micros());
        }
        let read_total_s = read_start.elapsed().as_secs_f64().max(1e-9);

        write_lat_us.sort_unstable();
        read_lat_us.sort_unstable();
        println!(
            "rep={rep} ops={ops} write_ops_s={:.1} write_p50_us={} write_p95_us={} write_p99_us={} read_ops_s={:.1} read_p50_us={} read_p95_us={} read_p99_us={}",
            ops as f64 / write_total_s,
            percentile_us(&write_lat_us, 50),
            percentile_us(&write_lat_us, 95),
            percentile_us(&write_lat_us, 99),
            ops as f64 / read_total_s,
            percentile_us(&read_lat_us, 50),
            percentile_us(&read_lat_us, 95),
            percentile_us(&read_lat_us, 99),
        );

        for (_, node) in nodes {
            let _ = node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(&base_dir);
    }

    Ok(())
}
