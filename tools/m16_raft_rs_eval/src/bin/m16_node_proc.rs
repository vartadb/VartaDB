#![forbid(unsafe_code)]

use clap::Parser;
use m16_raft_rs_eval::RaftRsStorage;
use openraft::network::{RPCOption, RaftNetwork, RaftNetworkFactory};
use openraft::raft::{
    AppendEntriesRequest, AppendEntriesResponse, InstallSnapshotRequest, InstallSnapshotResponse,
    VoteRequest, VoteResponse,
};
use openraft::{BasicNode, Raft};
use protobuf::Message as ProtobufMessage;
use raft::eraftpb::Message as RaftMessage;
use raft::prelude::Config as RaftConfig;
use raft::{RawNode, StateRole};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use varta_consensus::{
    CommandOp, ConsensusBudgets, ConsensusCommand, ConsensusResponse, DiskFaultController,
    FileLogStorage, FileStateMachine, NodeId, TypeConfig,
};

#[derive(Parser, Debug)]
struct Args {
    #[arg(long)]
    backend: String,
    #[arg(long)]
    node_id: u64,
    #[arg(long)]
    data_dir: PathBuf,
    #[arg(long)]
    raft_addr: String,
    #[arg(long)]
    ctl_addr: String,
    #[arg(long = "peer")]
    peers: Vec<String>,
    #[arg(long, default_value_t = false)]
    init: bool,
}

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

#[derive(Serialize, Deserialize)]
enum OpenRaftTcpReq {
    AppendEntries(AppendEntriesRequest<TypeConfig>),
    Vote(VoteRequest<NodeId>),
    InstallSnapshot(InstallSnapshotRequest<TypeConfig>),
}

#[derive(Serialize, Deserialize)]
enum OpenRaftTcpResp {
    AppendEntries(Result<AppendEntriesResponse<NodeId>, String>),
    Vote(Result<VoteResponse<NodeId>, String>),
    InstallSnapshot(Result<InstallSnapshotResponse<NodeId>, String>),
}

#[derive(Clone)]
struct TcpOpenRaftFactory {
    peers: Arc<BTreeMap<NodeId, String>>,
}

struct TcpOpenRaftClient {
    addr: String,
}

impl RaftNetworkFactory<TypeConfig> for TcpOpenRaftFactory {
    type Network = TcpOpenRaftClient;

    async fn new_client(&mut self, target: NodeId, node: &BasicNode) -> Self::Network {
        let addr = self
            .peers
            .get(&target)
            .cloned()
            .unwrap_or_else(|| node.addr.clone());
        TcpOpenRaftClient { addr }
    }
}

async fn send_openraft_tcp(
    addr: &str,
    req: &OpenRaftTcpReq,
) -> Result<OpenRaftTcpResp, std::io::Error> {
    let mut stream = tokio::time::timeout(Duration::from_millis(500), TcpStream::connect(addr))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "connect timeout"))??;
    let payload = serde_json::to_vec(req)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    stream.write_u32_le(payload.len() as u32).await?;
    stream.write_all(&payload).await?;
    stream.flush().await?;
    let rlen = stream.read_u32_le().await? as usize;
    let mut rbuf = vec![0u8; rlen];
    stream.read_exact(&mut rbuf).await?;
    serde_json::from_slice(&rbuf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

impl RaftNetwork<TypeConfig> for TcpOpenRaftClient {
    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<
        AppendEntriesResponse<NodeId>,
        openraft::error::RPCError<NodeId, BasicNode, openraft::error::RaftError<NodeId>>,
    > {
        let resp = send_openraft_tcp(&self.addr, &OpenRaftTcpReq::AppendEntries(rpc))
            .await
            .map_err(|e| {
                openraft::error::RPCError::Unreachable(openraft::error::Unreachable::new(&e))
            })?;
        match resp {
            OpenRaftTcpResp::AppendEntries(Ok(r)) => Ok(r),
            OpenRaftTcpResp::AppendEntries(Err(e)) => Err(openraft::error::RPCError::Network(
                openraft::error::NetworkError::new(&std::io::Error::other(e)),
            )),
            _ => Err(openraft::error::RPCError::Network(
                openraft::error::NetworkError::new(&std::io::Error::other("unexpected resp")),
            )),
        }
    }

    async fn install_snapshot(
        &mut self,
        rpc: InstallSnapshotRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<
        InstallSnapshotResponse<NodeId>,
        openraft::error::RPCError<
            NodeId,
            BasicNode,
            openraft::error::RaftError<NodeId, openraft::error::InstallSnapshotError>,
        >,
    > {
        let resp = send_openraft_tcp(&self.addr, &OpenRaftTcpReq::InstallSnapshot(rpc))
            .await
            .map_err(|e| {
                openraft::error::RPCError::Unreachable(openraft::error::Unreachable::new(&e))
            })?;
        match resp {
            OpenRaftTcpResp::InstallSnapshot(Ok(r)) => Ok(r),
            OpenRaftTcpResp::InstallSnapshot(Err(e)) => Err(openraft::error::RPCError::Network(
                openraft::error::NetworkError::new(&std::io::Error::other(e)),
            )),
            _ => Err(openraft::error::RPCError::Network(
                openraft::error::NetworkError::new(&std::io::Error::other("unexpected resp")),
            )),
        }
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<NodeId>,
        _option: RPCOption,
    ) -> Result<
        VoteResponse<NodeId>,
        openraft::error::RPCError<NodeId, BasicNode, openraft::error::RaftError<NodeId>>,
    > {
        let resp = send_openraft_tcp(&self.addr, &OpenRaftTcpReq::Vote(rpc))
            .await
            .map_err(|e| {
                openraft::error::RPCError::Unreachable(openraft::error::Unreachable::new(&e))
            })?;
        match resp {
            OpenRaftTcpResp::Vote(Ok(r)) => Ok(r),
            OpenRaftTcpResp::Vote(Err(e)) => Err(openraft::error::RPCError::Network(
                openraft::error::NetworkError::new(&std::io::Error::other(e)),
            )),
            _ => Err(openraft::error::RPCError::Network(
                openraft::error::NetworkError::new(&std::io::Error::other("unexpected resp")),
            )),
        }
    }
}

fn parse_peers(peers: &[String]) -> BTreeMap<NodeId, String> {
    let mut map = BTreeMap::new();
    for p in peers {
        if let Some((id_s, addr)) = p.split_once('=') {
            if let Ok(id) = id_s.parse::<u64>() {
                map.insert(id, addr.to_string());
            }
        }
    }
    map
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let peers = parse_peers(&args.peers);
    let budgets = ConsensusBudgets::default();

    match args.backend.as_str() {
        "openraft" => run_openraft(args, peers, budgets).await?,
        "raftrs" => run_raftrs(args, peers, budgets).await?,
        other => return Err(format!("unknown backend: {other}").into()),
    }
    Ok(())
}

async fn run_openraft(
    args: Args,
    peers: BTreeMap<NodeId, String>,
    budgets: ConsensusBudgets,
) -> Result<(), Box<dyn std::error::Error>> {
    let cfg = Arc::new(budgets.to_openraft_config("multiproc-cluster")?);
    let log_store = FileLogStorage::open(&args.data_dir, DiskFaultController::new())?;
    let sm = FileStateMachine::open(
        &args.data_dir,
        budgets.max_dedup_entries,
        DiskFaultController::new(),
    )?;
    let factory = TcpOpenRaftFactory {
        peers: Arc::new(peers.clone()),
    };
    let raft = Raft::new(args.node_id, cfg, factory, log_store, sm.clone()).await?;

    let raft_listener = TcpListener::bind(&args.raft_addr).await?;
    let raft_srv = raft.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = raft_listener.accept().await {
            let r = raft_srv.clone();
            tokio::spawn(async move {
                let Ok(len) = stream.read_u32_le().await else {
                    return;
                };
                let mut buf = vec![0u8; len as usize];
                if stream.read_exact(&mut buf).await.is_err() {
                    return;
                }
                let Ok(req) = serde_json::from_slice::<OpenRaftTcpReq>(&buf) else {
                    return;
                };
                let resp = match req {
                    OpenRaftTcpReq::AppendEntries(ae) => OpenRaftTcpResp::AppendEntries(
                        r.append_entries(ae).await.map_err(|e| e.to_string()),
                    ),
                    OpenRaftTcpReq::Vote(v) => {
                        OpenRaftTcpResp::Vote(r.vote(v).await.map_err(|e| e.to_string()))
                    }
                    OpenRaftTcpReq::InstallSnapshot(is) => OpenRaftTcpResp::InstallSnapshot(
                        r.install_snapshot(is).await.map_err(|e| e.to_string()),
                    ),
                };
                if let Ok(rb) = serde_json::to_vec(&resp) {
                    let _ = stream.write_u32_le(rb.len() as u32).await;
                    let _ = stream.write_all(&rb).await;
                    let _ = stream.flush().await;
                }
            });
        }
    });

    if args.init {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut members = BTreeMap::new();
        for (id, addr) in &peers {
            members.insert(*id, BasicNode::new(addr.clone()));
        }
        let _ = raft.initialize(members).await;
    }

    let ctl_listener = TcpListener::bind(&args.ctl_addr).await?;
    loop {
        let (mut stream, _) = ctl_listener.accept().await?;
        let Ok(len) = stream.read_u32_le().await else {
            continue;
        };
        let mut buf = vec![0u8; len as usize];
        if stream.read_exact(&mut buf).await.is_err() {
            continue;
        }
        let Ok(req) = serde_json::from_slice::<CtlReq>(&buf) else {
            continue;
        };
        let mut should_exit = false;
        let resp = match req {
            CtlReq::Propose {
                request_id,
                key,
                value,
            } => {
                let cmd = ConsensusCommand {
                    request_id,
                    client_id: "multiproc".into(),
                    hlc: None,
                    op: CommandOp::Put { key, value },
                };
                match raft.client_write(cmd).await {
                    Ok(r) => CtlResp::Proposed(Ok(r.data)),
                    Err(e) => CtlResp::Proposed(Err(e.to_string())),
                }
            }
            CtlReq::Read { key } => match raft.ensure_linearizable().await {
                Ok(_) => match sm.get_value(&key).await {
                    Ok(v) => CtlResp::Read(Ok(v)),
                    Err(e) => CtlResp::Read(Err(e.to_string())),
                },
                Err(e) => CtlResp::Read(Err(e.to_string())),
            },
            CtlReq::Metrics => {
                let m = raft.metrics().borrow().clone();
                CtlResp::Metrics {
                    node_id: m.id,
                    is_leader: m.state == openraft::ServerState::Leader,
                    leader_id: m.current_leader,
                    term: m.current_term,
                    applied_index: m.last_applied.map(|l| l.index).unwrap_or(0),
                }
            }
            CtlReq::Shutdown => {
                should_exit = true;
                CtlResp::Ok
            }
        };
        let rb = serde_json::to_vec(&resp)?;
        stream.write_u32_le(rb.len() as u32).await?;
        stream.write_all(&rb).await?;
        stream.flush().await?;
        if should_exit {
            let _ = raft.shutdown().await;
            break;
        }
    }
    Ok(())
}

async fn run_raftrs(
    args: Args,
    peers: BTreeMap<NodeId, String>,
    budgets: ConsensusBudgets,
) -> Result<(), Box<dyn std::error::Error>> {
    let voters: Vec<NodeId> = peers.keys().copied().collect();
    let storage = RaftRsStorage::open(
        &args.data_dir,
        &voters,
        budgets.max_dedup_entries,
        DiskFaultController::new(),
    )?;

    let tick_ms = 10u64;
    let heartbeat_tick = (budgets.heartbeat_interval_ms / tick_ms).max(1) as usize;
    let election_tick =
        ((budgets.election_timeout_min_ms / tick_ms) as usize).max(heartbeat_tick * 5);

    let cfg = RaftConfig {
        id: args.node_id,
        election_tick,
        heartbeat_tick,
        max_size_per_msg: 1024 * 1024,
        max_inflight_msgs: budgets.max_replication_queue_entries,
        check_quorum: true,
        pre_vote: true,
        ..Default::default()
    };
    cfg.validate()?;
    let logger = slog::Logger::root(slog::Discard, slog::o!());
    let mut raw_node = RawNode::new(&cfg, storage.clone(), &logger)?;

    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<RaftMessage>();
    let raft_listener = TcpListener::bind(&args.raft_addr).await?;
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = raft_listener.accept().await {
            let tx = msg_tx.clone();
            tokio::spawn(async move {
                while let Ok(len) = stream.read_u32_le().await {
                    let mut buf = vec![0u8; len as usize];
                    if stream.read_exact(&mut buf).await.is_err() {
                        break;
                    }
                    if let Ok(msg) = RaftMessage::parse_from_bytes(&buf) {
                        let _ = tx.send(msg);
                    }
                }
            });
        }
    });

    let peers_arc = Arc::new(peers);
    let send_msg = move |msg: RaftMessage| {
        let to = msg.to;
        if let Some(addr) = peers_arc.get(&to).cloned() {
            tokio::spawn(async move {
                if let Ok(bytes) = msg.write_to_bytes() {
                    if let Ok(Ok(mut stream)) =
                        tokio::time::timeout(Duration::from_millis(200), TcpStream::connect(&addr))
                            .await
                    {
                        let _ = stream.write_u32_le(bytes.len() as u32).await;
                        let _ = stream.write_all(&bytes).await;
                        let _ = stream.flush().await;
                    }
                }
            });
        }
    };

    enum LocalCmd {
        Ctl(CtlReq, oneshot::Sender<CtlResp>),
    }

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<LocalCmd>();
    let ctl_listener = TcpListener::bind(&args.ctl_addr).await?;
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = ctl_listener.accept().await {
            let ctx = cmd_tx.clone();
            tokio::spawn(async move {
                let Ok(len) = stream.read_u32_le().await else {
                    return;
                };
                let mut buf = vec![0u8; len as usize];
                if stream.read_exact(&mut buf).await.is_err() {
                    return;
                }
                let Ok(req) = serde_json::from_slice::<CtlReq>(&buf) else {
                    return;
                };
                let (tx, rx) = oneshot::channel();
                if ctx.send(LocalCmd::Ctl(req, tx)).is_ok() {
                    if let Ok(resp) = rx.await {
                        if let Ok(rb) = serde_json::to_vec(&resp) {
                            let _ = stream.write_u32_le(rb.len() as u32).await;
                            let _ = stream.write_all(&rb).await;
                            let _ = stream.flush().await;
                        }
                    }
                }
            });
        }
    });

    let mut ticker = tokio::time::interval(Duration::from_millis(tick_ms));
    let mut pending_props: HashMap<String, oneshot::Sender<CtlResp>> = HashMap::new();
    type PendingRead = (
        Vec<u8>,
        u64,
        std::time::Instant,
        String,
        oneshot::Sender<CtlResp>,
    );
    let mut pending_reads: Vec<PendingRead> = Vec::new();
    let mut read_seq = 0u64;

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                raw_node.tick();
            }
            Some(msg) = msg_rx.recv() => {
                let _ = raw_node.step(msg);
                while let Ok(m) = msg_rx.try_recv() {
                    let _ = raw_node.step(m);
                }
            }
            Some(LocalCmd::Ctl(req, tx)) = cmd_rx.recv() => {
                match req {
                    CtlReq::Propose { request_id, key, value } => {
                        if raw_node.raft.state != StateRole::Leader {
                            let _ = tx.send(CtlResp::Proposed(Err(format!("not leader: {:?}", raw_node.raft.leader_id))));
                        } else {
                            let cmd = ConsensusCommand {
                                request_id: request_id.clone(),
                                client_id: "multiproc".into(),
                                hlc: None,
                                op: CommandOp::Put { key, value },
                            };
                            let bytes = serde_json::to_vec(&cmd)?;
                            if let Err(e) = raw_node.propose(vec![], bytes) {
                                let _ = tx.send(CtlResp::Proposed(Err(e.to_string())));
                            } else {
                                pending_props.insert(request_id, tx);
                            }
                        }
                    }
                    CtlReq::Read { key } => {
                        if raw_node.raft.state != StateRole::Leader {
                            let _ = tx.send(CtlResp::Read(Err("not leader".into())));
                        } else {
                            read_seq += 1;
                            let ctx = read_seq.to_le_bytes().to_vec();
                            raw_node.read_index(ctx.clone());
                            pending_reads.push((ctx, 0, std::time::Instant::now(), key, tx));
                        }
                    }
                    CtlReq::Metrics => {
                        let _ = tx.send(CtlResp::Metrics {
                            node_id: args.node_id,
                            is_leader: raw_node.raft.state == StateRole::Leader,
                            leader_id: if raw_node.raft.leader_id == 0 { None } else { Some(raw_node.raft.leader_id) },
                            term: raw_node.raft.term,
                            applied_index: storage.applied_index(),
                        });
                    }
                    CtlReq::Shutdown => {
                        let _ = tx.send(CtlResp::Ok);
                        break;
                    }
                }
            }
        }

        if raw_node.has_ready() {
            let mut ready = raw_node.ready();
            for m in ready.take_messages() {
                send_msg(m);
            }
            if !ready.snapshot().is_empty() {
                let _ = storage.apply_snapshot(ready.snapshot().clone());
            }
            if !ready.entries().is_empty() {
                let _ = storage.append(ready.entries());
            }
            if let Some(hs) = ready.hs() {
                let _ = storage.set_hard_state(hs.clone());
            }
            for m in ready.take_persisted_messages() {
                send_msg(m);
            }
            for rs in ready.read_states() {
                for (ctx, target, _, _, _) in &mut pending_reads {
                    if *ctx == rs.request_ctx {
                        *target = rs.index;
                    }
                }
            }
            for entry in ready.take_committed_entries() {
                if entry.data.is_empty() {
                    let _ = storage.advance_applied_index(entry.index, entry.term);
                } else if let Ok(cmd) = serde_json::from_slice::<ConsensusCommand>(&entry.data) {
                    let req_id = cmd.request_id.clone();
                    let resp = storage.apply_entry_durable(entry.index, entry.term, cmd);
                    if let Some(ptx) = pending_props.remove(&req_id) {
                        let _ = ptx.send(CtlResp::Proposed(resp.map_err(|e| e.to_string())));
                    }
                }
            }
            let mut light_rd = raw_node.advance(ready);
            for m in light_rd.take_messages() {
                send_msg(m);
            }
            for entry in light_rd.take_committed_entries() {
                if entry.data.is_empty() {
                    let _ = storage.advance_applied_index(entry.index, entry.term);
                } else if let Ok(cmd) = serde_json::from_slice::<ConsensusCommand>(&entry.data) {
                    let req_id = cmd.request_id.clone();
                    let resp = storage.apply_entry_durable(entry.index, entry.term, cmd);
                    if let Some(ptx) = pending_props.remove(&req_id) {
                        let _ = ptx.send(CtlResp::Proposed(resp.map_err(|e| e.to_string())));
                    }
                }
            }
            raw_node.advance_apply();
        }

        if !pending_reads.is_empty() {
            let cur_applied = storage.applied_index();
            let mut rem = Vec::new();
            for (ctx, target, mut issued_at, key, tx) in pending_reads.drain(..) {
                if raw_node.raft.state != StateRole::Leader {
                    let _ = tx.send(CtlResp::Read(Err("not leader".into())));
                } else if target > 0 && cur_applied >= target {
                    let _ = tx.send(CtlResp::Read(
                        storage.get_value(&key).map_err(|e| e.to_string()),
                    ));
                } else {
                    if target == 0 && issued_at.elapsed() >= Duration::from_millis(50) {
                        raw_node.read_index(ctx.clone());
                        issued_at = std::time::Instant::now();
                    }
                    rem.push((ctx, target, issued_at, key, tx));
                }
            }
            pending_reads = rem;
        }
    }
    Ok(())
}
