#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::inconsistent_digit_grouping
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use varta_consensus::types::{
    ApplyOutcome, CommandOp, ConsensusBudgets, ConsensusCommand, Decimal128, DiskFaultController,
    HlcTimestamp, NodeRole, PrincipalRole, ReadContext,
};
use varta_consensus::{ConsensusNodeConfig, RaftRsConsensusNode, VartaConsensus};

fn make_cfg(
    base: &std::path::Path,
    node_id: u64,
    addrs: BTreeMap<u64, String>,
) -> ConsensusNodeConfig {
    ConsensusNodeConfig {
        cluster_id: 2001,
        group_id: 1,
        node_id,
        epoch: 1,
        voters: vec![1, 2, 3],
        learners: vec![],
        data_dir: base.join(format!("node-{node_id}")),
        encryption_key: [0x77u8; 32],
        peer_addrs: addrs,
        election_tick: 10,
        heartbeat_tick: 2,
        tick_interval_ms: 20,
        proposal_timeout_ms: 3000,
        budgets: ConsensusBudgets::default(),
    }
}

fn make_cmd(tenant: &str, req: &str, op: CommandOp) -> ConsensusCommand {
    ConsensusCommand {
        request_id: req.to_string(),
        tenant_id: tenant.to_string(),
        principal: PrincipalRole::Admin,
        hlc_ts: HlcTimestamp {
            physical_ms: 1_700_000_000_000,
            logical: 0,
        },
        op,
    }
}

async fn start_cluster(
    base: &std::path::Path,
) -> (
    BTreeMap<u64, String>,
    Vec<(u64, Arc<RaftRsConsensusNode>, Arc<DiskFaultController>)>,
) {
    let mut addrs = BTreeMap::new();
    for id in [1u64, 2, 3] {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        addrs.insert(id, format!("127.0.0.1:{}", l.local_addr().unwrap().port()));
    }
    let mut nodes = Vec::new();
    for id in [1u64, 2, 3] {
        let faults = Arc::new(DiskFaultController::default());
        let n = Arc::new(
            RaftRsConsensusNode::open(make_cfg(base, id, addrs.clone()), Arc::clone(&faults))
                .await
                .unwrap(),
        );
        nodes.push((id, n, faults));
    }
    (addrs, nodes)
}

async fn wait_leader(nodes: &[(u64, Arc<RaftRsConsensusNode>, Arc<DiskFaultController>)]) -> usize {
    for _ in 0..200 {
        for (i, (_, n, _)) in nodes.iter().enumerate() {
            if let Ok(m) = n.status().await {
                if m.role == NodeRole::Leader {
                    return i;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("leader election timed out");
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = "bench".to_string();
    let mut duration_secs: u64 = 10;
    let mut disrupt = false;
    let mut ops: usize = 200;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" if i + 1 < args.len() => {
                mode = args[i + 1].clone();
                i += 2;
            }
            "--duration-secs" if i + 1 < args.len() => {
                duration_secs = args[i + 1].parse().unwrap_or(10);
                i += 2;
            }
            "--ops" if i + 1 < args.len() => {
                ops = args[i + 1].parse().unwrap_or(200);
                i += 2;
            }
            "--disrupt" => {
                disrupt = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let (addrs, mut nodes) = start_cluster(dir.path()).await;
    let mut leader_idx = wait_leader(&nodes).await;

    // Seed 10 accounts with 100,000.00 each (1,000,000.00 total)
    for a in 0..10 {
        let r = nodes[leader_idx]
            .1
            .propose(make_cmd(
                "bench",
                &format!("seed-{a}"),
                CommandOp::FundAccount {
                    account: format!("acct-{a}"),
                    amount: Decimal128::from_cents(100_000_00),
                },
            ))
            .await
            .unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
    }

    if mode == "bench" {
        let mut latencies_us = Vec::with_capacity(ops);
        let t0 = Instant::now();
        let mut committed = 0usize;
        for k in 0..ops {
            let from = format!("acct-{}", k % 10);
            let to = format!("acct-{}", (k + 1) % 10);
            let op_t0 = Instant::now();
            let r = nodes[leader_idx]
                .1
                .propose(make_cmd(
                    "bench",
                    &format!("b-{k}"),
                    CommandOp::Transfer {
                        from,
                        to,
                        amount: Decimal128::from_cents(10_00),
                        fee_account: None,
                        fee_amount: Decimal128::ZERO,
                    },
                ))
                .await
                .unwrap();
            assert_eq!(r.outcome, ApplyOutcome::Applied);
            latencies_us.push(op_t0.elapsed().as_micros());
            committed += 1;
        }
        let elapsed = t0.elapsed().as_secs_f64();
        latencies_us.sort_unstable();
        let p50 = latencies_us[latencies_us.len() / 2];
        let p95 = latencies_us[(latencies_us.len() * 95) / 100];
        let p99 = latencies_us[(latencies_us.len() * 99) / 100];
        println!(
            "M16A_BENCH ops={committed} elapsed_s={elapsed:.3} tps={:.2} p50_us={p50} p95_us={p95} p99_us={p99}",
            committed as f64 / elapsed
        );
    } else {
        let start = Instant::now();
        let target = Duration::from_secs(duration_secs);
        let mut seq = 0u64;
        let mut committed = 0u64;
        let mut unknown_or_retry = 0u64;
        let mut failovers = 0u64;
        let mut next_disrupt = Duration::from_secs(5);

        while start.elapsed() < target {
            if disrupt && start.elapsed() >= next_disrupt && nodes.len() == 3 {
                // Crash & restart current leader to test failover + recovery
                let crashed_id = nodes[leader_idx].0;
                let crashed = nodes.remove(leader_idx);
                crashed.1.shutdown().await.unwrap();
                leader_idx = wait_leader(&nodes).await;
                let faults = Arc::new(DiskFaultController::default());
                let restarted = Arc::new(
                    RaftRsConsensusNode::open(
                        make_cfg(dir.path(), crashed_id, addrs.clone()),
                        Arc::clone(&faults),
                    )
                    .await
                    .unwrap(),
                );
                nodes.push((crashed_id, restarted, faults));
                failovers += 1;
                next_disrupt += Duration::from_secs(10);
            }

            seq += 1;
            let req_id = format!("soak-{seq}");
            let cmd = make_cmd(
                "bench",
                &req_id,
                CommandOp::Transfer {
                    from: format!("acct-{}", seq % 10),
                    to: format!("acct-{}", (seq + 1) % 10),
                    amount: Decimal128::from_cents(1_00),
                    fee_account: None,
                    fee_amount: Decimal128::ZERO,
                },
            );
            match nodes[leader_idx].1.propose(cmd).await {
                Ok(r) if r.outcome == ApplyOutcome::Applied => committed += 1,
                Ok(other) => panic!("unexpected soak apply outcome: {other:?}"),
                Err(_) => {
                    unknown_or_retry += 1;
                    leader_idx = wait_leader(&nodes).await;
                }
            }
        }

        let barrier = nodes[leader_idx]
            .1
            .read_index(ReadContext {
                tenant_id: "bench".into(),
                principal: PrincipalRole::Auditor,
                request_id: "soak-final-eod".into(),
            })
            .await
            .unwrap();
        assert_eq!(barrier.total_balance, Decimal128::from_cents(1_000_000_00));
        println!(
            "M16A_SOAK disrupt={disrupt} elapsed_s={:.2} committed={committed} retries={unknown_or_retry} failovers={failovers} total_balance_raw={} audit_count={} cdc_count={}",
            start.elapsed().as_secs_f64(),
            barrier.total_balance.0,
            barrier.audit_count,
            barrier.cdc_count
        );
    }

    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}
