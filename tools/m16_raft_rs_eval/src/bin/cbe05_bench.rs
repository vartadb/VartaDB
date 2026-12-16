#![forbid(unsafe_code)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::manual_checked_ops
)]

use m16_raft_rs_eval::{
    BackendKind, BankingLedgerClient, ClusterRole, OpenRaftAdapter, OpenRaftWalNode, RaftRsAdapter,
    RaftRsDiskFaults, RaftRsNetworkRouter, VartaConsensus,
};
use openraft::BasicNode;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use varta_consensus::{
    ClusterId, CommandOp, ConsensusBudgets, ConsensusCommand, DiskFaultController, GroupId, NodeId,
    SimulatedNetworkRouter,
};
use varta_types::Decimal;

fn percentile_us(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() as f64 * pct / 100.0).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total += dir_size_bytes(&p);
            } else if let Ok(meta) = entry.metadata() {
                total += meta.len();
            }
        }
    }
    total
}

fn rss_kb() -> u64 {
    // Portable macOS/Linux RSS check via `ps -o rss= -p <pid>`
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

struct BenchResult {
    name: String,
    backend: String,
    attempted: u64,
    succeeded: u64,
    aborts_retries: u64,
    elapsed: Duration,
    p50_us: u64,
    p95_us: u64,
    p99_us: u64,
    p999_us: u64,
    fsync_count: u64,
    fsync_avg_us: u64,
    disk_bytes: u64,
    rss_kb: u64,
}

impl BenchResult {
    fn print(&self) {
        let secs = self.elapsed.as_secs_f64().max(1e-6);
        let tps = self.succeeded as f64 / secs;
        let att_ps = self.attempted as f64 / secs;
        println!(
            "BENCH | {:<28} | {:<18} | tps={:>8.1} | att/s={:>8.1} | ok={}/{} | err={} | p50={:>6}us p95={:>6}us p99={:>6}us p99.9={:>6}us | fsync={} (avg {}us) | disk={}B | rss={}KB",
            self.name,
            self.backend,
            tps,
            att_ps,
            self.succeeded,
            self.attempted,
            self.aborts_retries,
            self.p50_us,
            self.p95_us,
            self.p99_us,
            self.p999_us,
            self.fsync_count,
            self.fsync_avg_us,
            self.disk_bytes,
            self.rss_kb
        );
    }
}

fn put_cmd(req_id: String, key: String, val: Vec<u8>) -> ConsensusCommand {
    ConsensusCommand {
        request_id: req_id,
        client_id: "cbe05".into(),
        hlc: None,
        op: CommandOp::Put { key, value: val },
    }
}

struct OpenRaftCluster {
    _tmp: TempDir,
    nodes: BTreeMap<NodeId, OpenRaftAdapter>,
}

impl OpenRaftCluster {
    async fn start(n_nodes: u64) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let budgets = ConsensusBudgets::default();
        let router = SimulatedNetworkRouter::new();
        let mut nodes = BTreeMap::new();
        for id in 1..=n_nodes {
            let n = OpenRaftAdapter::start(
                id,
                ClusterId("cbe05".into()),
                GroupId("g0".into()),
                tmp.path().join(format!("n{id}")),
                budgets.clone(),
                router.clone(),
                DiskFaultController::new(),
            )
            .await
            .unwrap();
            nodes.insert(id, n);
        }
        let mut members = BTreeMap::new();
        for id in 1..=n_nodes {
            members.insert(id, BasicNode::new(format!("127.0.0.1:{}", 19200 + id)));
        }
        nodes
            .get(&1)
            .unwrap()
            .initialize_cluster(members)
            .await
            .unwrap();
        let c = Self { _tmp: tmp, nodes };
        c.wait_leader().await;
        c
    }

    async fn wait_leader(&self) -> NodeId {
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            for (&id, n) in &self.nodes {
                if n.metrics().role == ClusterRole::Leader {
                    return id;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no openraft leader elected");
    }

    async fn shutdown(self) {
        for (_, n) in self.nodes {
            let _ = n.shutdown().await;
        }
    }
}

struct OpenRaftWalCluster {
    _tmp: TempDir,
    nodes: BTreeMap<NodeId, OpenRaftWalNode>,
}

impl OpenRaftWalCluster {
    async fn start(n_nodes: u64) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let budgets = ConsensusBudgets::default();
        let router = SimulatedNetworkRouter::new();
        let mut nodes = BTreeMap::new();
        for id in 1..=n_nodes {
            let n = OpenRaftWalNode::start(
                id,
                ClusterId("cbe05-wal".into()),
                tmp.path().join(format!("n{id}")),
                budgets.clone(),
                router.clone(),
            )
            .await
            .unwrap();
            nodes.insert(id, n);
        }
        let mut members = BTreeMap::new();
        for id in 1..=n_nodes {
            members.insert(id, BasicNode::new(format!("127.0.0.1:{}", 19300 + id)));
        }
        nodes
            .get(&1)
            .unwrap()
            .raft
            .initialize(members)
            .await
            .unwrap();
        let c = Self { _tmp: tmp, nodes };
        c.wait_leader().await;
        c
    }

    async fn wait_leader(&self) -> NodeId {
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            for (&id, n) in &self.nodes {
                let m = n.raft.metrics().borrow().clone();
                if m.state == openraft::ServerState::Leader {
                    return id;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no openraft-wal leader elected");
    }

    async fn shutdown(self) {
        for (_, n) in self.nodes {
            let _ = n.shutdown().await;
        }
    }
}

struct RaftRsCluster {
    _tmp: TempDir,
    nodes: BTreeMap<NodeId, RaftRsAdapter>,
}

impl RaftRsCluster {
    async fn start(n_nodes: u64) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let budgets = ConsensusBudgets::default();
        let router = RaftRsNetworkRouter::new();
        let voters: Vec<NodeId> = (1..=n_nodes).collect();
        let mut nodes = BTreeMap::new();
        for &id in &voters {
            let n = RaftRsAdapter::start(
                id,
                ClusterId("cbe05-rrs".into()),
                GroupId("g0".into()),
                tmp.path().join(format!("n{id}")),
                &voters,
                budgets.clone(),
                router.clone(),
                RaftRsDiskFaults::new(),
            )
            .await
            .unwrap();
            nodes.insert(id, n);
        }
        let c = Self { _tmp: tmp, nodes };
        c.wait_leader().await;
        c
    }

    async fn wait_leader(&self) -> NodeId {
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            for (&id, n) in &self.nodes {
                if n.metrics().role == ClusterRole::Leader {
                    return id;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no raftrs leader elected");
    }

    async fn shutdown(self) {
        for (_, n) in self.nodes {
            let _ = n.shutdown().await;
        }
    }
}

async fn bench_single_client(kind: BackendKind, n_nodes: u64, ops: u64) -> BenchResult {
    let payload = vec![b'x'; 128];
    let mut lats = Vec::with_capacity(ops as usize);
    let mut ok = 0u64;
    let mut err = 0u64;

    match kind {
        BackendKind::OpenRaft => {
            let c = OpenRaftCluster::start(n_nodes).await;
            let lid = c.wait_leader().await;
            let leader = c.nodes.get(&lid).unwrap();
            let t0 = Instant::now();
            for i in 0..ops {
                let op_t0 = Instant::now();
                match leader
                    .propose(put_cmd(
                        format!("sc-{i}"),
                        format!("k-{i}"),
                        payload.clone(),
                    ))
                    .await
                {
                    Ok(_) => ok += 1,
                    Err(_) => err += 1,
                }
                lats.push(op_t0.elapsed().as_micros() as u64);
            }
            let elapsed = t0.elapsed();
            let disk = dir_size_bytes(c._tmp.path());
            c.shutdown().await;
            lats.sort_unstable();
            BenchResult {
                name: format!("single_client_{n_nodes}node"),
                backend: "openraft-file".into(),
                attempted: ops,
                succeeded: ok,
                aborts_retries: err,
                elapsed,
                p50_us: percentile_us(&lats, 50.0),
                p95_us: percentile_us(&lats, 95.0),
                p99_us: percentile_us(&lats, 99.0),
                p999_us: percentile_us(&lats, 99.9),
                fsync_count: ok * 2 * n_nodes,
                fsync_avg_us: 0,
                disk_bytes: disk,
                rss_kb: rss_kb(),
            }
        }
        BackendKind::RaftRs => {
            let c = RaftRsCluster::start(n_nodes).await;
            let lid = c.wait_leader().await;
            let leader = c.nodes.get(&lid).unwrap();
            let t0 = Instant::now();
            for i in 0..ops {
                let op_t0 = Instant::now();
                match leader
                    .propose(put_cmd(
                        format!("sc-{i}"),
                        format!("k-{i}"),
                        payload.clone(),
                    ))
                    .await
                {
                    Ok(_) => ok += 1,
                    Err(_) => err += 1,
                }
                lats.push(op_t0.elapsed().as_micros() as u64);
            }
            let elapsed = t0.elapsed();
            let m = leader.metrics();
            let fsync_avg = if m.fsync_count > 0 {
                m.fsync_total_us / m.fsync_count
            } else {
                0
            };
            let disk = dir_size_bytes(c._tmp.path());
            c.shutdown().await;
            lats.sort_unstable();
            BenchResult {
                name: format!("single_client_{n_nodes}node"),
                backend: "raft-rs-wal".into(),
                attempted: ops,
                succeeded: ok,
                aborts_retries: err,
                elapsed,
                p50_us: percentile_us(&lats, 50.0),
                p95_us: percentile_us(&lats, 95.0),
                p99_us: percentile_us(&lats, 99.0),
                p999_us: percentile_us(&lats, 99.9),
                fsync_count: m.fsync_count,
                fsync_avg_us: fsync_avg,
                disk_bytes: disk,
                rss_kb: rss_kb(),
            }
        }
    }
}

async fn bench_openraft_wal_single_client(n_nodes: u64, ops: u64) -> BenchResult {
    let payload = vec![b'x'; 128];
    let mut lats = Vec::with_capacity(ops as usize);
    let mut ok = 0u64;
    let mut err = 0u64;

    let c = OpenRaftWalCluster::start(n_nodes).await;
    let lid = c.wait_leader().await;
    let leader = c.nodes.get(&lid).unwrap();
    let t0 = Instant::now();
    for i in 0..ops {
        let op_t0 = Instant::now();
        match leader
            .propose(put_cmd(
                format!("wal-{i}"),
                format!("k-{i}"),
                payload.clone(),
            ))
            .await
        {
            Ok(_) => ok += 1,
            Err(_) => err += 1,
        }
        lats.push(op_t0.elapsed().as_micros() as u64);
    }
    let elapsed = t0.elapsed();
    let fc = leader.fsync_stats.count.load(Ordering::Relaxed);
    let fus = leader.fsync_stats.total_us.load(Ordering::Relaxed);
    let disk = dir_size_bytes(c._tmp.path());
    c.shutdown().await;
    lats.sort_unstable();
    BenchResult {
        name: format!("single_client_{n_nodes}node"),
        backend: "openraft-wal".into(),
        attempted: ops,
        succeeded: ok,
        aborts_retries: err,
        elapsed,
        p50_us: percentile_us(&lats, 50.0),
        p95_us: percentile_us(&lats, 95.0),
        p99_us: percentile_us(&lats, 99.0),
        p999_us: percentile_us(&lats, 99.9),
        fsync_count: fc,
        fsync_avg_us: if fc > 0 { fus / fc } else { 0 },
        disk_bytes: disk,
        rss_kb: rss_kb(),
    }
}

async fn bench_concurrent_writes(
    kind: BackendKind,
    concurrency: usize,
    ops_per_worker: u64,
    label: &str,
) -> BenchResult {
    let payload = vec![b'y'; 128];
    let total_ops = concurrency as u64 * ops_per_worker;

    match kind {
        BackendKind::OpenRaft => {
            let c = OpenRaftCluster::start(3).await;
            let lid = c.wait_leader().await;
            let leader = Arc::new(c.nodes.get(&lid).unwrap().clone());
            let ok = Arc::new(AtomicU64::new(0));
            let err = Arc::new(AtomicU64::new(0));
            let t0 = Instant::now();
            let mut handles = Vec::new();
            for w in 0..concurrency {
                let l = leader.clone();
                let ok_c = ok.clone();
                let err_c = err.clone();
                let p = payload.clone();
                handles.push(tokio::spawn(async move {
                    let mut wlats = Vec::with_capacity(ops_per_worker as usize);
                    for i in 0..ops_per_worker {
                        let op_t0 = Instant::now();
                        match l
                            .propose(put_cmd(
                                format!("cw-{w}-{i}"),
                                format!("k-{w}-{i}"),
                                p.clone(),
                            ))
                            .await
                        {
                            Ok(_) => {
                                ok_c.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(_) => {
                                err_c.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        wlats.push(op_t0.elapsed().as_micros() as u64);
                    }
                    wlats
                }));
            }
            let mut all_lats = Vec::new();
            for h in handles {
                all_lats.extend(h.await.unwrap());
            }
            let elapsed = t0.elapsed();
            let disk = dir_size_bytes(c._tmp.path());
            c.shutdown().await;
            all_lats.sort_unstable();
            let ok_v = ok.load(Ordering::Relaxed);
            BenchResult {
                name: label.into(),
                backend: "openraft-file".into(),
                attempted: total_ops,
                succeeded: ok_v,
                aborts_retries: err.load(Ordering::Relaxed),
                elapsed,
                p50_us: percentile_us(&all_lats, 50.0),
                p95_us: percentile_us(&all_lats, 95.0),
                p99_us: percentile_us(&all_lats, 99.0),
                p999_us: percentile_us(&all_lats, 99.9),
                fsync_count: 0,
                fsync_avg_us: 0,
                disk_bytes: disk,
                rss_kb: rss_kb(),
            }
        }
        BackendKind::RaftRs => {
            let c = RaftRsCluster::start(3).await;
            let lid = c.wait_leader().await;
            let leader = Arc::new(c.nodes.get(&lid).unwrap().clone());
            let ok = Arc::new(AtomicU64::new(0));
            let err = Arc::new(AtomicU64::new(0));
            let t0 = Instant::now();
            let mut handles = Vec::new();
            for w in 0..concurrency {
                let l = leader.clone();
                let ok_c = ok.clone();
                let err_c = err.clone();
                let p = payload.clone();
                handles.push(tokio::spawn(async move {
                    let mut wlats = Vec::with_capacity(ops_per_worker as usize);
                    for i in 0..ops_per_worker {
                        let op_t0 = Instant::now();
                        match l
                            .propose(put_cmd(
                                format!("cw-{w}-{i}"),
                                format!("k-{w}-{i}"),
                                p.clone(),
                            ))
                            .await
                        {
                            Ok(_) => {
                                ok_c.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(_) => {
                                err_c.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        wlats.push(op_t0.elapsed().as_micros() as u64);
                    }
                    wlats
                }));
            }
            let mut all_lats = Vec::new();
            for h in handles {
                all_lats.extend(h.await.unwrap());
            }
            let elapsed = t0.elapsed();
            let m = leader.metrics();
            let fsync_avg = if m.fsync_count > 0 {
                m.fsync_total_us / m.fsync_count
            } else {
                0
            };
            let disk = dir_size_bytes(c._tmp.path());
            c.shutdown().await;
            all_lats.sort_unstable();
            BenchResult {
                name: label.into(),
                backend: "raft-rs-wal".into(),
                attempted: total_ops,
                succeeded: ok.load(Ordering::Relaxed),
                aborts_retries: err.load(Ordering::Relaxed),
                elapsed,
                p50_us: percentile_us(&all_lats, 50.0),
                p95_us: percentile_us(&all_lats, 95.0),
                p99_us: percentile_us(&all_lats, 99.0),
                p999_us: percentile_us(&all_lats, 99.9),
                fsync_count: m.fsync_count,
                fsync_avg_us: fsync_avg,
                disk_bytes: disk,
                rss_kb: rss_kb(),
            }
        }
    }
}

async fn bench_openraft_wal_concurrent(
    concurrency: usize,
    ops_per_worker: u64,
    label: &str,
) -> BenchResult {
    let payload = vec![b'y'; 128];
    let total_ops = concurrency as u64 * ops_per_worker;
    let c = OpenRaftWalCluster::start(3).await;
    let lid = c.wait_leader().await;
    let leader = Arc::new(c.nodes.get(&lid).unwrap().clone());
    let ok = Arc::new(AtomicU64::new(0));
    let err = Arc::new(AtomicU64::new(0));
    let t0 = Instant::now();
    let mut handles = Vec::new();
    for w in 0..concurrency {
        let l = leader.clone();
        let ok_c = ok.clone();
        let err_c = err.clone();
        let p = payload.clone();
        handles.push(tokio::spawn(async move {
            let mut wlats = Vec::with_capacity(ops_per_worker as usize);
            for i in 0..ops_per_worker {
                let op_t0 = Instant::now();
                match l
                    .propose(put_cmd(
                        format!("walc-{w}-{i}"),
                        format!("k-{w}-{i}"),
                        p.clone(),
                    ))
                    .await
                {
                    Ok(_) => {
                        ok_c.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(_) => {
                        err_c.fetch_add(1, Ordering::Relaxed);
                    }
                }
                wlats.push(op_t0.elapsed().as_micros() as u64);
            }
            wlats
        }));
    }
    let mut all_lats = Vec::new();
    for h in handles {
        all_lats.extend(h.await.unwrap());
    }
    let elapsed = t0.elapsed();
    let fc = leader.fsync_stats.count.load(Ordering::Relaxed);
    let fus = leader.fsync_stats.total_us.load(Ordering::Relaxed);
    let disk = dir_size_bytes(c._tmp.path());
    c.shutdown().await;
    all_lats.sort_unstable();
    BenchResult {
        name: label.into(),
        backend: "openraft-wal".into(),
        attempted: total_ops,
        succeeded: ok.load(Ordering::Relaxed),
        aborts_retries: err.load(Ordering::Relaxed),
        elapsed,
        p50_us: percentile_us(&all_lats, 50.0),
        p95_us: percentile_us(&all_lats, 95.0),
        p99_us: percentile_us(&all_lats, 99.0),
        p999_us: percentile_us(&all_lats, 99.9),
        fsync_count: fc,
        fsync_avg_us: if fc > 0 { fus / fc } else { 0 },
        disk_bytes: disk,
        rss_kb: rss_kb(),
    }
}

async fn bench_mixed_rw(kind: BackendKind, ops: u64) -> BenchResult {
    let payload = vec![b'm'; 64];
    let mut lats = Vec::with_capacity(ops as usize);
    let mut ok = 0u64;
    let mut err = 0u64;

    match kind {
        BackendKind::OpenRaft => {
            let c = OpenRaftCluster::start(3).await;
            let lid = c.wait_leader().await;
            let leader = c.nodes.get(&lid).unwrap();
            leader
                .propose(put_cmd("seed".into(), "k0".into(), payload.clone()))
                .await
                .unwrap();
            let t0 = Instant::now();
            for i in 0..ops {
                let op_t0 = Instant::now();
                let res = if i % 4 == 0 {
                    leader
                        .propose(put_cmd(format!("mw-{i}"), "k0".into(), payload.clone()))
                        .await
                        .map(|_| ())
                } else {
                    leader.read_linearizable("k0").await.map(|_| ())
                };
                match res {
                    Ok(_) => ok += 1,
                    Err(_) => err += 1,
                }
                lats.push(op_t0.elapsed().as_micros() as u64);
            }
            let elapsed = t0.elapsed();
            let disk = dir_size_bytes(c._tmp.path());
            c.shutdown().await;
            lats.sort_unstable();
            BenchResult {
                name: "mixed_rw_25w_75r".into(),
                backend: "openraft-file".into(),
                attempted: ops,
                succeeded: ok,
                aborts_retries: err,
                elapsed,
                p50_us: percentile_us(&lats, 50.0),
                p95_us: percentile_us(&lats, 95.0),
                p99_us: percentile_us(&lats, 99.0),
                p999_us: percentile_us(&lats, 99.9),
                fsync_count: 0,
                fsync_avg_us: 0,
                disk_bytes: disk,
                rss_kb: rss_kb(),
            }
        }
        BackendKind::RaftRs => {
            let c = RaftRsCluster::start(3).await;
            let lid = c.wait_leader().await;
            let leader = c.nodes.get(&lid).unwrap();
            leader
                .propose(put_cmd("seed".into(), "k0".into(), payload.clone()))
                .await
                .unwrap();
            let t0 = Instant::now();
            for i in 0..ops {
                let op_t0 = Instant::now();
                let res = if i % 4 == 0 {
                    leader
                        .propose(put_cmd(format!("mw-{i}"), "k0".into(), payload.clone()))
                        .await
                        .map(|_| ())
                } else {
                    leader.read_linearizable("k0").await.map(|_| ())
                };
                match res {
                    Ok(_) => ok += 1,
                    Err(_) => err += 1,
                }
                lats.push(op_t0.elapsed().as_micros() as u64);
            }
            let elapsed = t0.elapsed();
            let m = leader.metrics();
            let disk = dir_size_bytes(c._tmp.path());
            c.shutdown().await;
            lats.sort_unstable();
            BenchResult {
                name: "mixed_rw_25w_75r".into(),
                backend: "raft-rs-wal".into(),
                attempted: ops,
                succeeded: ok,
                aborts_retries: err,
                elapsed,
                p50_us: percentile_us(&lats, 50.0),
                p95_us: percentile_us(&lats, 95.0),
                p99_us: percentile_us(&lats, 99.0),
                p999_us: percentile_us(&lats, 99.9),
                fsync_count: m.fsync_count,
                fsync_avg_us: if m.fsync_count > 0 {
                    m.fsync_total_us / m.fsync_count
                } else {
                    0
                },
                disk_bytes: disk,
                rss_kb: rss_kb(),
            }
        }
    }
}

async fn bench_4group_multiraft(kind: BackendKind, ops_per_group: u64) -> BenchResult {
    let payload = vec![b'g'; 64];
    let ok = Arc::new(AtomicU64::new(0));
    let err = Arc::new(AtomicU64::new(0));
    let t0 = Instant::now();
    let mut handles = Vec::new();
    match kind {
        BackendKind::OpenRaft => {
            for g in 0..4 {
                let ok_c = ok.clone();
                let err_c = err.clone();
                let p = payload.clone();
                handles.push(tokio::spawn(async move {
                    let c = OpenRaftCluster::start(3).await;
                    let lid = c.wait_leader().await;
                    let leader = c.nodes.get(&lid).unwrap();
                    let mut lats = Vec::new();
                    for i in 0..ops_per_group {
                        let ot = Instant::now();
                        match leader
                            .propose(put_cmd(format!("g{g}-{i}"), format!("k-{i}"), p.clone()))
                            .await
                        {
                            Ok(_) => {
                                ok_c.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(_) => {
                                err_c.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        lats.push(ot.elapsed().as_micros() as u64);
                    }
                    c.shutdown().await;
                    lats
                }));
            }
        }
        BackendKind::RaftRs => {
            for g in 0..4 {
                let ok_c = ok.clone();
                let err_c = err.clone();
                let p = payload.clone();
                handles.push(tokio::spawn(async move {
                    let c = RaftRsCluster::start(3).await;
                    let lid = c.wait_leader().await;
                    let leader = c.nodes.get(&lid).unwrap();
                    let mut lats = Vec::new();
                    for i in 0..ops_per_group {
                        let ot = Instant::now();
                        match leader
                            .propose(put_cmd(format!("g{g}-{i}"), format!("k-{i}"), p.clone()))
                            .await
                        {
                            Ok(_) => {
                                ok_c.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(_) => {
                                err_c.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        lats.push(ot.elapsed().as_micros() as u64);
                    }
                    c.shutdown().await;
                    lats
                }));
            }
        }
    }
    let mut all_lats = Vec::new();
    for h in handles {
        all_lats.extend(h.await.unwrap());
    }
    let elapsed = t0.elapsed();
    all_lats.sort_unstable();
    BenchResult {
        name: "multiraft_4group".into(),
        backend: kind.to_string(),
        attempted: 4 * ops_per_group,
        succeeded: ok.load(Ordering::Relaxed),
        aborts_retries: err.load(Ordering::Relaxed),
        elapsed,
        p50_us: percentile_us(&all_lats, 50.0),
        p95_us: percentile_us(&all_lats, 95.0),
        p99_us: percentile_us(&all_lats, 99.0),
        p999_us: percentile_us(&all_lats, 99.9),
        fsync_count: 0,
        fsync_avg_us: 0,
        disk_bytes: 0,
        rss_kb: rss_kb(),
    }
}

async fn bench_bank_transfer(kind: BackendKind, transfers: u64) -> BenchResult {
    let mut lats = Vec::with_capacity(transfers as usize);
    let mut ok = 0u64;
    let mut err = 0u64;
    let amt = Decimal::new(100, 2).unwrap();
    let seed_bal = Decimal::new(1_000_000, 2).unwrap();

    match kind {
        BackendKind::OpenRaft => {
            let c = OpenRaftCluster::start(3).await;
            let lid = c.wait_leader().await;
            let ledger = BankingLedgerClient::new(c.nodes.get(&lid).unwrap());
            ledger.seed_account("s1", "A", seed_bal).await.unwrap();
            ledger.seed_account("s2", "B", seed_bal).await.unwrap();
            let t0 = Instant::now();
            for i in 0..transfers {
                let ot = Instant::now();
                match ledger.transfer(&format!("btx-{i}"), "A", "B", amt, i).await {
                    Ok(_) => ok += 1,
                    Err(_) => err += 1,
                }
                lats.push(ot.elapsed().as_micros() as u64);
            }
            let elapsed = t0.elapsed();
            let disk = dir_size_bytes(c._tmp.path());
            c.shutdown().await;
            lats.sort_unstable();
            BenchResult {
                name: "bank_transfer_double_entry".into(),
                backend: "openraft-file".into(),
                attempted: transfers,
                succeeded: ok,
                aborts_retries: err,
                elapsed,
                p50_us: percentile_us(&lats, 50.0),
                p95_us: percentile_us(&lats, 95.0),
                p99_us: percentile_us(&lats, 99.0),
                p999_us: percentile_us(&lats, 99.9),
                fsync_count: 0,
                fsync_avg_us: 0,
                disk_bytes: disk,
                rss_kb: rss_kb(),
            }
        }
        BackendKind::RaftRs => {
            let c = RaftRsCluster::start(3).await;
            let lid = c.wait_leader().await;
            let leader = c.nodes.get(&lid).unwrap();
            let ledger = BankingLedgerClient::new(leader);
            ledger.seed_account("s1", "A", seed_bal).await.unwrap();
            ledger.seed_account("s2", "B", seed_bal).await.unwrap();
            let t0 = Instant::now();
            for i in 0..transfers {
                let ot = Instant::now();
                match ledger.transfer(&format!("btx-{i}"), "A", "B", amt, i).await {
                    Ok(_) => ok += 1,
                    Err(_) => err += 1,
                }
                lats.push(ot.elapsed().as_micros() as u64);
            }
            let elapsed = t0.elapsed();
            let m = leader.metrics();
            let disk = dir_size_bytes(c._tmp.path());
            c.shutdown().await;
            lats.sort_unstable();
            BenchResult {
                name: "bank_transfer_double_entry".into(),
                backend: "raft-rs-wal".into(),
                attempted: transfers,
                succeeded: ok,
                aborts_retries: err,
                elapsed,
                p50_us: percentile_us(&lats, 50.0),
                p95_us: percentile_us(&lats, 95.0),
                p99_us: percentile_us(&lats, 99.0),
                p999_us: percentile_us(&lats, 99.9),
                fsync_count: m.fsync_count,
                fsync_avg_us: if m.fsync_count > 0 {
                    m.fsync_total_us / m.fsync_count
                } else {
                    0
                },
                disk_bytes: disk,
                rss_kb: rss_kb(),
            }
        }
    }
}

async fn bench_failover_and_snapshot(kind: BackendKind) {
    match kind {
        BackendKind::OpenRaft => {
            let mut c = OpenRaftCluster::start(3).await;
            let l1 = c.wait_leader().await;
            let n1 = c.nodes.get(&l1).unwrap();
            for i in 0..50 {
                n1.propose(put_cmd(format!("sn-{i}"), format!("k{i}"), vec![b's'; 64]))
                    .await
                    .unwrap();
            }
            let snap_t0 = Instant::now();
            let snap = n1.trigger_snapshot().await.unwrap();
            let snap_ms = snap_t0.elapsed().as_millis();

            let fo_t0 = Instant::now();
            let killed = c.nodes.remove(&l1).unwrap();
            let _ = killed.shutdown().await;
            let l2 = c.wait_leader().await;
            let fo_ms = fo_t0.elapsed().as_millis();
            println!(
                "LIFECYCLE | backend=openraft-file | snapshot_idx={} snap_ms={}ms | failover_ms={}ms (new_leader={})",
                snap.last_included_index, snap_ms, fo_ms, l2
            );
            c.shutdown().await;
        }
        BackendKind::RaftRs => {
            let mut c = RaftRsCluster::start(3).await;
            let l1 = c.wait_leader().await;
            let n1 = c.nodes.get(&l1).unwrap();
            for i in 0..50 {
                n1.propose(put_cmd(format!("sn-{i}"), format!("k{i}"), vec![b's'; 64]))
                    .await
                    .unwrap();
            }
            let snap_t0 = Instant::now();
            let snap = n1.trigger_snapshot().await.unwrap();
            let snap_ms = snap_t0.elapsed().as_millis();

            let fo_t0 = Instant::now();
            let killed = c.nodes.remove(&l1).unwrap();
            let _ = killed.shutdown().await;
            let l2 = c.wait_leader().await;
            let fo_ms = fo_t0.elapsed().as_millis();
            println!(
                "LIFECYCLE | backend=raft-rs-wal | snapshot_idx={} snap_ms={}ms | failover_ms={}ms (new_leader={})",
                snap.last_included_index, snap_ms, fo_ms, l2
            );
            c.shutdown().await;
        }
    }
}

#[tokio::main]
async fn main() {
    println!("=== VartaDB M16-R01 CBE-05 Comparative Benchmark ===");
    println!("Storage Diagnosis: Comparing OpenRaft (FileLogStorage O(N) JSON rewrite) vs OpenRaft (Append-Only CRC32 WAL + fsync) vs Raft-rs (Append-Only CRC32 WAL + fsync)");

    // 1. 3-node & 5-node single-client durable writes
    bench_single_client(BackendKind::OpenRaft, 3, 60)
        .await
        .print();
    bench_openraft_wal_single_client(3, 120).await.print();
    bench_single_client(BackendKind::RaftRs, 3, 120)
        .await
        .print();

    bench_single_client(BackendKind::OpenRaft, 5, 40)
        .await
        .print();
    bench_openraft_wal_single_client(5, 80).await.print();
    bench_single_client(BackendKind::RaftRs, 5, 80)
        .await
        .print();

    // 2. Concurrent writes (8 clients) & Batched/Group-Commit (32 clients)
    bench_concurrent_writes(BackendKind::OpenRaft, 8, 10, "concurrent_8c")
        .await
        .print();
    bench_openraft_wal_concurrent(8, 25, "concurrent_8c")
        .await
        .print();
    bench_concurrent_writes(BackendKind::RaftRs, 8, 25, "concurrent_8c")
        .await
        .print();

    bench_concurrent_writes(BackendKind::OpenRaft, 32, 5, "group_commit_32c")
        .await
        .print();
    bench_openraft_wal_concurrent(32, 15, "group_commit_32c")
        .await
        .print();
    bench_concurrent_writes(BackendKind::RaftRs, 32, 15, "group_commit_32c")
        .await
        .print();

    // 3. Mixed R/W
    bench_mixed_rw(BackendKind::OpenRaft, 80).await.print();
    bench_mixed_rw(BackendKind::RaftRs, 160).await.print();

    // 4. 4-group Multi-Raft
    bench_4group_multiraft(BackendKind::OpenRaft, 25)
        .await
        .print();
    bench_4group_multiraft(BackendKind::RaftRs, 50)
        .await
        .print();

    // 5. Bank transfer workload
    bench_bank_transfer(BackendKind::OpenRaft, 25).await.print();
    bench_bank_transfer(BackendKind::RaftRs, 60).await.print();

    // 6. Snapshot & leader failover
    bench_failover_and_snapshot(BackendKind::OpenRaft).await;
    bench_failover_and_snapshot(BackendKind::RaftRs).await;
}
