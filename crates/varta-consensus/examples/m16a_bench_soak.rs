#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::inconsistent_digit_grouping
)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use varta_consensus::types::{
    ApplyOutcome, CommandOp, ConsensusBudgets, ConsensusCommand, ConsensusError, Decimal128,
    DiskFaultController, HlcTimestamp, NodeRole, PrincipalRole, ReadContext, ReconciliationStatus,
};
use varta_consensus::{ConsensusNodeConfig, RaftRsConsensusNode, VartaConsensus};

fn make_cfg(
    base: &std::path::Path,
    node_id: u64,
    voters: Vec<u64>,
    addrs: BTreeMap<u64, String>,
) -> ConsensusNodeConfig {
    ConsensusNodeConfig {
        cluster_id: 2001,
        group_id: 1,
        node_id,
        epoch: 1,
        voters,
        learners: vec![],
        data_dir: base.join(format!("node-{node_id}")),
        encryption_key: [0x77u8; 32],
        peer_addrs: addrs,
        election_tick: 20,
        heartbeat_tick: 3,
        tick_interval_ms: 50,
        proposal_timeout_ms: 10000,
        budgets: ConsensusBudgets::default(),
    }
}

fn make_cmd(tenant: &str, req: &str, seq: u64, op: CommandOp) -> ConsensusCommand {
    ConsensusCommand {
        request_id: req.to_string(),
        tenant_id: tenant.to_string(),
        principal: PrincipalRole::Admin,
        hlc_ts: HlcTimestamp {
            physical_ms: 1_700_000_000_000 + seq,
            logical: 0,
        },
        op,
    }
}

fn current_rss_kib() -> u64 {
    let pid = std::process::id().to_string();
    if let Ok(out) = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
    {
        if let Ok(s) = String::from_utf8(out.stdout) {
            if let Ok(v) = s.trim().parse::<u64>() {
                return v;
            }
        }
    }
    0
}

async fn start_cluster(
    base: &std::path::Path,
    voter_count: u64,
) -> (
    Vec<u64>,
    BTreeMap<u64, String>,
    Vec<(u64, Arc<RaftRsConsensusNode>, Arc<DiskFaultController>)>,
) {
    let voters: Vec<u64> = (1..=voter_count).collect();
    let mut addrs = BTreeMap::new();
    for &id in &voters {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        addrs.insert(id, format!("127.0.0.1:{}", l.local_addr().unwrap().port()));
    }
    let mut nodes = Vec::new();
    for &id in &voters {
        let faults = Arc::new(DiskFaultController::default());
        let n = Arc::new(
            RaftRsConsensusNode::open(
                make_cfg(base, id, voters.clone(), addrs.clone()),
                Arc::clone(&faults),
            )
            .await
            .unwrap(),
        );
        nodes.push((id, n, faults));
    }
    (voters, addrs, nodes)
}

async fn wait_leader(nodes: &[(u64, Arc<RaftRsConsensusNode>, Arc<DiskFaultController>)]) -> usize {
    for _ in 0..600 {
        for (i, (_, n, _)) in nodes.iter().enumerate() {
            if let Ok(m) = n.status().await {
                if m.role == NodeRole::Leader {
                    return i;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for (i, (id, n, _)) in nodes.iter().enumerate() {
        eprintln!(
            "wait_leader timeout node[{i}] id={id}: {:?}",
            n.status().await
        );
    }
    panic!("leader election timed out");
}

async fn run_bench_profile(voters: u64, clients: usize, ops_per_client: usize, workload: &str) {
    let dir = tempfile::tempdir().unwrap();
    let (_voters_vec, _addrs, nodes) = start_cluster(dir.path(), voters).await;
    let leader_idx = wait_leader(&nodes).await;
    let leader = Arc::clone(&nodes[leader_idx].1);
    let leader_faults = Arc::clone(&nodes[leader_idx].2);

    for a in 0..10 {
        let r = leader
            .propose(make_cmd(
                "bench",
                &format!("seed-{a}"),
                a as u64,
                CommandOp::FundAccount {
                    account: format!("acct-{a}"),
                    amount: Decimal128::from_cents(100_000_00),
                },
            ))
            .await
            .unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
    }

    let fsync_before = leader_faults.fsync_calls.load(Ordering::SeqCst);
    let wal_us_before = leader_faults.wal_persist_us_total.load(Ordering::SeqCst);
    let apply_us_before = leader_faults.sm_apply_us_total.load(Ordering::SeqCst);

    let t0 = Instant::now();
    let mut handles = Vec::with_capacity(clients);
    for c in 0..clients {
        let l = Arc::clone(&leader);
        let wl = workload.to_string();
        handles.push(tokio::spawn(async move {
            let mut lats = Vec::with_capacity(ops_per_client);
            let mut ok = 0usize;
            let mut err = 0usize;
            for k in 0..ops_per_client {
                let op_t0 = Instant::now();
                if wl == "read" {
                    match l
                        .read_index(ReadContext {
                            tenant_id: "bench".into(),
                            principal: PrincipalRole::Auditor,
                            request_id: format!("r-{c}-{k}"),
                        })
                        .await
                    {
                        Ok(_) => ok += 1,
                        Err(_) => err += 1,
                    }
                } else {
                    let from = format!("acct-{}", (c + k) % 10);
                    let to = format!("acct-{}", (c + k + 1) % 10);
                    match l
                        .propose(make_cmd(
                            "bench",
                            &format!("w-{c}-{k}"),
                            100 + (c * ops_per_client + k) as u64,
                            CommandOp::Transfer {
                                from,
                                to,
                                amount: Decimal128::from_cents(1_00),
                                fee_account: None,
                                fee_amount: Decimal128::ZERO,
                            },
                        ))
                        .await
                    {
                        Ok(r) if r.outcome == ApplyOutcome::Applied => ok += 1,
                        _ => err += 1,
                    }
                }
                lats.push(op_t0.elapsed().as_micros() as u64);
            }
            (lats, ok, err)
        }));
    }

    let mut all_lats = Vec::with_capacity(clients * ops_per_client);
    let mut total_ok = 0usize;
    let mut total_err = 0usize;
    for h in handles {
        let (lats, ok, err) = h.await.unwrap();
        all_lats.extend(lats);
        total_ok += ok;
        total_err += err;
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let fsync_delta = leader_faults.fsync_calls.load(Ordering::SeqCst) - fsync_before;
    let wal_us_delta = leader_faults.wal_persist_us_total.load(Ordering::SeqCst) - wal_us_before;
    let apply_us_delta = leader_faults.sm_apply_us_total.load(Ordering::SeqCst) - apply_us_before;

    all_lats.sort_unstable();
    let n = all_lats.len().max(1);
    let p50 = all_lats[n / 2];
    let p95 = all_lats[(n * 95) / 100];
    let p99 = all_lats[(n * 99) / 100];
    let p999 = all_lats[(n * 999) / 1000];
    let rss = current_rss_kib();

    println!(
        "M16A_BENCH voters={voters} workload={workload} clients={clients} ok={total_ok} err={total_err} elapsed_s={elapsed:.3} tps={:.2} p50_us={p50} p95_us={p95} p99_us={p99} p999_us={p999} leader_fsyncs={fsync_delta} wal_persist_us={wal_us_delta} sm_apply_us={apply_us_delta} rss_kib={rss}",
        total_ok as f64 / elapsed
    );

    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = "bench".to_string();
    let mut duration_secs: u64 = 10;
    let mut disrupt = false;
    let mut ops: usize = 100;
    let mut voters: u64 = 3;
    let mut clients: usize = 1;
    let mut workload = "write".to_string();
    let mut seed: u64 = 42;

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
                ops = args[i + 1].parse().unwrap_or(100);
                i += 2;
            }
            "--voters" if i + 1 < args.len() => {
                voters = args[i + 1].parse().unwrap_or(3);
                i += 2;
            }
            "--clients" if i + 1 < args.len() => {
                clients = args[i + 1].parse().unwrap_or(1);
                i += 2;
            }
            "--workload" if i + 1 < args.len() => {
                workload = args[i + 1].clone();
                i += 2;
            }
            "--disrupt" => {
                disrupt = true;
                i += 1;
            }
            "--seed" if i + 1 < args.len() => {
                seed = args[i + 1].parse().unwrap_or(42);
                i += 2;
            }
            _ => i += 1,
        }
    }

    if mode == "bench" {
        run_bench_profile(voters, clients, ops, &workload).await;
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let (voters_vec, addrs, mut nodes) = start_cluster(dir.path(), voters).await;
    let mut leader_idx = wait_leader(&nodes).await;

    // Independent per-account LedgerOracle
    let mut oracle_balances: BTreeMap<String, Decimal128> = BTreeMap::new();
    let mut applied_ids: BTreeSet<String> = BTreeSet::new();

    for a in 0..10 {
        let acct = format!("acct-{a}");
        let r = nodes[leader_idx]
            .1
            .propose(make_cmd(
                "bench",
                &format!("seed-{a}"),
                a as u64,
                CommandOp::FundAccount {
                    account: acct.clone(),
                    amount: Decimal128::from_cents(100_000_00),
                },
            ))
            .await
            .unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
        oracle_balances.insert(acct, Decimal128::from_cents(100_000_00));
        applied_ids.insert(format!("seed-{a}"));
    }

    let start = Instant::now();
    let target = Duration::from_secs(duration_secs);
    let mut seq = 0u64;
    let mut proposal_attempts = 0u64;
    let mut committed_unique = 0u64;
    let mut duplicate_replays = 0u64;
    let mut unknown_reconciled = 0u64;
    let mut failovers = 0u64;
    let mut quorum_loss_events = 0u64;
    let mut next_disrupt = Duration::from_secs(15);
    let mut next_quorum_loss = Duration::from_secs(45);

    while start.elapsed() < target {
        if disrupt && start.elapsed() >= next_disrupt && nodes.len() == voters_vec.len() {
            let crashed_id = nodes[leader_idx].0;
            let crashed = nodes.remove(leader_idx);
            crashed.1.shutdown().await.unwrap();
            leader_idx = wait_leader(&nodes).await;
            let faults = Arc::new(DiskFaultController::default());
            let restarted = Arc::new(
                RaftRsConsensusNode::open(
                    make_cfg(dir.path(), crashed_id, voters_vec.clone(), addrs.clone()),
                    Arc::clone(&faults),
                )
                .await
                .unwrap(),
            );
            nodes.push((crashed_id, restarted, faults));
            failovers += 1;
            next_disrupt += Duration::from_secs(30);
        }

        if disrupt && start.elapsed() >= next_quorum_loss && nodes.len() == 3 {
            // Induce temporary quorum loss by shutting down 2 nodes, verify reject, then restore!
            let n_a = nodes.pop().unwrap();
            let n_b = nodes.pop().unwrap();
            n_a.1.shutdown().await.unwrap();
            n_b.1.shutdown().await.unwrap();

            let probe_res = nodes[0]
                .1
                .propose(make_cmd(
                    "bench",
                    &format!("quorum-probe-{quorum_loss_events}"),
                    9_000_000 + quorum_loss_events,
                    CommandOp::Noop,
                ))
                .await;
            assert!(
                matches!(
                    probe_res,
                    Err(ConsensusError::NotLeader { .. })
                        | Err(ConsensusError::UnknownCommit)
                        | Err(ConsensusError::ProposalTimeout)
                ),
                "quorum loss must fail closed, got {probe_res:?}"
            );

            for (nid, _, _) in [n_a, n_b] {
                let faults = Arc::new(DiskFaultController::default());
                let restored = Arc::new(
                    RaftRsConsensusNode::open(
                        make_cfg(dir.path(), nid, voters_vec.clone(), addrs.clone()),
                        Arc::clone(&faults),
                    )
                    .await
                    .unwrap(),
                );
                nodes.push((nid, restored, faults));
            }
            leader_idx = wait_leader(&nodes).await;
            quorum_loss_events += 1;
            next_quorum_loss += Duration::from_secs(90);
        }

        seq += 1;
        let req_id = format!("soak-{seed}-{seq}");
        let from_idx = (seq + seed) % 10;
        let step = 1 + ((seq + seed) % 9);
        let to_idx = (from_idx + step) % 10;
        let from = format!("acct-{from_idx}");
        let to = format!("acct-{to_idx}");
        let amt = Decimal128::from_cents(1_00);
        let cmd = make_cmd(
            "bench",
            &req_id,
            100 + seq,
            CommandOp::Transfer {
                from: from.clone(),
                to: to.clone(),
                amount: amt,
                fee_account: None,
                fee_amount: Decimal128::ZERO,
            },
        );

        let mut done = false;
        while !done {
            proposal_attempts += 1;
            match nodes[leader_idx].1.propose(cmd.clone()).await {
                Ok(r) if r.outcome == ApplyOutcome::Applied => {
                    if applied_ids.insert(req_id.clone()) {
                        committed_unique += 1;
                        *oracle_balances.get_mut(&from).unwrap() =
                            oracle_balances[&from].checked_sub(amt).unwrap();
                        *oracle_balances.get_mut(&to).unwrap() =
                            oracle_balances[&to].checked_add(amt).unwrap();
                    } else {
                        duplicate_replays += 1;
                    }
                    done = true;
                }
                Ok(other) => panic!("unexpected soak apply outcome: {other:?}"),
                Err(ConsensusError::UnknownCommit)
                | Err(ConsensusError::NotLeader { .. })
                | Err(ConsensusError::ProposalTimeout) => {
                    leader_idx = wait_leader(&nodes).await;
                    if let Ok(ReconciliationStatus::Committed(_)) = nodes[leader_idx]
                        .1
                        .reconcile("bench".into(), req_id.clone())
                        .await
                    {
                        unknown_reconciled += 1;
                        if applied_ids.insert(req_id.clone()) {
                            committed_unique += 1;
                            *oracle_balances.get_mut(&from).unwrap() =
                                oracle_balances[&from].checked_sub(amt).unwrap();
                            *oracle_balances.get_mut(&to).unwrap() =
                                oracle_balances[&to].checked_add(amt).unwrap();
                        }
                        done = true;
                    }
                }
                Err(e) => panic!("unexpected error during soak: {e:?}"),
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
    assert_eq!(
        barrier.balances, oracle_balances,
        "per-account LedgerOracle mismatch!"
    );
    assert_eq!(barrier.audit_count, 10 + committed_unique);
    assert_eq!(barrier.cdc_count, 10 + committed_unique);
    let final_metrics = nodes[leader_idx].1.status().await.unwrap();

    println!(
        "M16A_SOAK voters={voters} disrupt={disrupt} seed={seed} elapsed_s={:.2} logical_requests={seq} proposal_attempts={proposal_attempts} committed_unique={committed_unique} duplicate_replays={duplicate_replays} unknown_reconciled={unknown_reconciled} failovers={failovers} quorum_loss_events={quorum_loss_events} total_balance_raw={} per_account_oracle_match=true audit_count={} cdc_count={} diagnostic_audit_count={} rss_kib={}",
        start.elapsed().as_secs_f64(),
        barrier.total_balance.0,
        barrier.audit_count,
        barrier.cdc_count,
        final_metrics.diagnostic_audit_count,
        current_rss_kib()
    );

    for (_, n, _) in nodes {
        let _ = n.shutdown().await;
    }
}
