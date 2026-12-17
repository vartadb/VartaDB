//! Single-owner `RawNode<EncryptedRaftStorage>` actor and `RaftRsConsensusNode` implementation.

use crate::state_machine::BankingStateMachine;
use crate::storage::EncryptedRaftStorage;
use crate::transport::{start_mtls_transport, OutboundPacket};
#[cfg(feature = "mutation_test")]
use crate::types::ApplyOutcome;
use crate::types::{
    ConfStateView, ConsensusCommand, ConsensusError, ConsensusMetrics, ConsensusResponse,
    DiskFaultController, LogIndex, MembershipChange, NodeRole, PrincipalRole, ReadBarrier,
    ReadContext, ReconciliationStatus,
};
use crate::{BoxFuture, ConsensusNodeConfig, VartaConsensus};
use prost::Message as ProstMessage;
use raft::eraftpb::{
    ConfChangeSingle, ConfChangeTransition, ConfChangeType, ConfChangeV2, Entry, EntryType,
    Message as RaftMessage, Snapshot, SnapshotMetadata,
};
use raft::{Config as RaftConfig, RawNode, ReadOnlyOption, StateRole};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProposedPayload {
    proposal_id: u64,
    cmd: ConsensusCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ConfChangeContext {
    proposal_id: u64,
}

enum ActorReq {
    Propose {
        cmd: ConsensusCommand,
        reply: oneshot::Sender<Result<ConsensusResponse, ConsensusError>>,
    },
    ReadIndex {
        ctx: ReadContext,
        reply: oneshot::Sender<Result<ReadBarrier, ConsensusError>>,
    },
    Reconcile {
        tenant_id: String,
        request_id: String,
        reply: oneshot::Sender<Result<ReconciliationStatus, ConsensusError>>,
    },
    ConfChange {
        change: MembershipChange,
        reply: oneshot::Sender<Result<ConfStateView, ConsensusError>>,
    },
    Status {
        reply: oneshot::Sender<Result<ConsensusMetrics, ConsensusError>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

struct PendingProposal {
    deadline: Instant,
    reply: oneshot::Sender<Result<ConsensusResponse, ConsensusError>>,
}

struct PendingConfChange {
    deadline: Instant,
    reply: oneshot::Sender<Result<ConfStateView, ConsensusError>>,
}

enum ReadTarget {
    Barrier {
        tenant_id: String,
        reply: oneshot::Sender<Result<ReadBarrier, ConsensusError>>,
    },
    Reconcile {
        tenant_id: String,
        request_id: String,
        reply: oneshot::Sender<Result<ReconciliationStatus, ConsensusError>>,
    },
}

struct PendingRead {
    ctx_id: u64,
    read_index: Option<LogIndex>,
    deadline: Instant,
    target: ReadTarget,
}

/// Single production `Raft-rs` consensus node (`M16-A`).
#[derive(Debug)]
pub struct RaftRsConsensusNode {
    req_tx: mpsc::Sender<ActorReq>,
    shutdown_flag: Arc<AtomicBool>,
    accept_handle: tokio::task::JoinHandle<()>,
    transport_handle: tokio::task::JoinHandle<()>,
}

impl RaftRsConsensusNode {
    /// Open or create a durable AEAD-encrypted `RaftRsConsensusNode` with mTLS peer transport.
    pub async fn open(
        config: ConsensusNodeConfig,
        faults: Arc<DiskFaultController>,
    ) -> Result<Self, ConsensusError> {
        Self::open_internal(
            config,
            faults,
            #[cfg(feature = "mutation_test")]
            crate::types::MutationFlags::default(),
        )
        .await
    }

    /// Open a node with explicit `MutationFlags` for negative-control testing (`MUT-01`..`MUT-08`).
    #[cfg(feature = "mutation_test")]
    pub async fn open_with_mutations(
        config: ConsensusNodeConfig,
        faults: Arc<DiskFaultController>,
        mutations: crate::types::MutationFlags,
    ) -> Result<Self, ConsensusError> {
        Self::open_internal(config, faults, mutations).await
    }

    async fn open_internal(
        config: ConsensusNodeConfig,
        faults: Arc<DiskFaultController>,
        #[cfg(feature = "mutation_test")] mutations: crate::types::MutationFlags,
    ) -> Result<Self, ConsensusError> {
        config.validate()?;

        let storage = EncryptedRaftStorage::open(
            config.cluster_id,
            config.group_id,
            config.node_id,
            &config.data_dir,
            config.encryption_key,
            &config.voters,
            &config.learners,
            Arc::clone(&faults),
        )?;

        #[allow(unused_mut)]
        let mut sm = BankingStateMachine::from_bytes(
            &storage.sm_state_bytes(),
            config.budgets.max_dedup_entries,
        )?;
        #[cfg(feature = "mutation_test")]
        {
            sm.mutations = mutations.clone();
        }

        let listen_addr = config
            .peer_addrs
            .get(&config.node_id)
            .cloned()
            .unwrap_or_else(|| "127.0.0.1:0".to_string());

        let (req_tx, req_rx) = mpsc::channel::<ActorReq>(config.budgets.max_in_flight_proposals);
        let (inbound_tx, inbound_rx) = mpsc::channel::<RaftMessage>(2048);
        let (outbound_tx, outbound_rx) = mpsc::channel::<OutboundPacket>(2048);

        let (accept_handle, transport_handle) = start_mtls_transport(
            listen_addr,
            config.cluster_id,
            config.group_id,
            config.node_id,
            config.epoch,
            config.peer_addrs.clone(),
            config.encryption_key,
            config.budgets.max_wal_frame_bytes,
            inbound_tx,
            outbound_rx,
        )
        .await?;

        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let actor_shutdown = Arc::clone(&shutdown_flag);

        let (init_tx, init_rx) = oneshot::channel::<Result<(), ConsensusError>>();

        std::thread::Builder::new()
            .name(format!("varta-raft-{}", config.node_id))
            .spawn(move || {
                run_raft_actor(
                    config,
                    storage,
                    sm,
                    faults,
                    req_rx,
                    inbound_rx,
                    outbound_tx,
                    actor_shutdown,
                    init_tx,
                    #[cfg(feature = "mutation_test")]
                    mutations,
                );
            })
            .map_err(|e| ConsensusError::Internal(format!("spawn raft actor thread: {e}")))?;

        init_rx
            .await
            .map_err(|_| ConsensusError::Internal("raft actor died during init".into()))??;

        Ok(Self {
            req_tx,
            shutdown_flag,
            accept_handle,
            transport_handle,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn run_raft_actor(
    config: ConsensusNodeConfig,
    storage: EncryptedRaftStorage,
    mut sm: BankingStateMachine,
    faults: Arc<DiskFaultController>,
    mut req_rx: mpsc::Receiver<ActorReq>,
    mut inbound_rx: mpsc::Receiver<RaftMessage>,
    outbound_tx: mpsc::Sender<OutboundPacket>,
    shutdown_flag: Arc<AtomicBool>,
    init_tx: oneshot::Sender<Result<(), ConsensusError>>,
    #[cfg(feature = "mutation_test")] mutations: crate::types::MutationFlags,
) {
    let applied = storage.applied_index();
    let raft_cfg = RaftConfig {
        id: config.node_id,
        election_tick: config.election_tick,
        heartbeat_tick: config.heartbeat_tick,
        applied,
        max_size_per_msg: 1024 * 1024,
        max_inflight_msgs: 256,
        check_quorum: true,
        pre_vote: true,
        read_only_option: ReadOnlyOption::Safe,
        ..Default::default()
    };
    if let Err(e) = raft_cfg.validate() {
        let _ = init_tx.send(Err(ConsensusError::InvalidConfig(e.to_string())));
        return;
    }

    let logger = slog::Logger::root(slog::Discard, slog::o!());
    let mut raw_node = match RawNode::new(&raft_cfg, storage.clone(), &logger) {
        Ok(rn) => rn,
        Err(e) => {
            let _ = init_tx.send(Err(ConsensusError::RaftError(e.to_string())));
            return;
        }
    };
    let _ = init_tx.send(Ok(()));

    let tick_interval = Duration::from_millis(config.tick_interval_ms);
    let proposal_timeout = Duration::from_millis(config.proposal_timeout_ms);
    let mut last_tick = Instant::now();
    let next_id = AtomicU64::new(1);

    let mut pending_proposals: BTreeMap<u64, PendingProposal> = BTreeMap::new();
    let mut pending_conf_changes: BTreeMap<u64, PendingConfChange> = BTreeMap::new();
    let mut pending_reads: VecDeque<PendingRead> = VecDeque::new();
    let mut persisted_ready_count: u64 = 0;

    loop {
        if shutdown_flag.load(Ordering::SeqCst) {
            break;
        }

        // 1. Drain inbound peer Raft messages (non-blocking).
        while let Ok(msg) = inbound_rx.try_recv() {
            let _ = raw_node.step(msg);
        }

        // 2. Drain client requests (non-blocking, up to batch of 64).
        for _ in 0..64 {
            match req_rx.try_recv() {
                Ok(ActorReq::Shutdown { reply }) => {
                    shutdown_flag.store(true, Ordering::SeqCst);
                    for (_, p) in std::mem::take(&mut pending_proposals) {
                        let _ = p.reply.send(Err(ConsensusError::Shutdown));
                    }
                    for (_, c) in std::mem::take(&mut pending_conf_changes) {
                        let _ = c.reply.send(Err(ConsensusError::Shutdown));
                    }
                    for r in pending_reads.drain(..) {
                        match r.target {
                            ReadTarget::Barrier { reply, .. } => {
                                let _ = reply.send(Err(ConsensusError::Shutdown));
                            }
                            ReadTarget::Reconcile { reply, .. } => {
                                let _ = reply.send(Err(ConsensusError::Shutdown));
                            }
                        }
                    }
                    let _ = reply.send(());
                    return;
                }
                Ok(ActorReq::Status { reply }) => {
                    let cs = storage.conf_state();
                    let metrics = ConsensusMetrics {
                        cluster_id: config.cluster_id,
                        group_id: config.group_id,
                        node_id: config.node_id,
                        role: map_role(raw_node.raft.state),
                        term: raw_node.raft.term,
                        leader_id: raw_node.raft.leader_id,
                        commit_index: raw_node.raft.raft_log.committed,
                        applied_index: storage.applied_index(),
                        first_index: raft::Storage::first_index(&storage).unwrap_or(1),
                        last_index: raft::Storage::last_index(&storage).unwrap_or(0),
                        snapshot_index: storage.snapshot_index(),
                        conf_state: conf_state_to_view(&cs),
                        in_flight_proposals: pending_proposals.len(),
                        in_flight_bytes: 0,
                        persisted_ready_count,
                        wal_fsync_count: faults.fsync_calls.load(Ordering::SeqCst),
                        diagnostic_audit_count: sm.diagnostic_audit_seq,
                    };
                    let _ = reply.send(Ok(metrics));
                }
                Ok(ActorReq::Reconcile {
                    tenant_id,
                    request_id,
                    reply,
                }) => {
                    if let Some((_, resp)) = sm.dedup.get(&(tenant_id.clone(), request_id.clone()))
                    {
                        let _ = reply.send(Ok(ReconciliationStatus::Committed(resp.clone())));
                    } else if raw_node.raft.state != StateRole::Leader
                        || pending_reads.len() >= config.budgets.max_pending_read_index
                    {
                        let _ = reply.send(Ok(ReconciliationStatus::UnknownCommit));
                    } else {
                        // Issue a linearizable ReadIndex quorum barrier before ever returning NotCommitted.
                        let ctx_id = next_id.fetch_add(1, Ordering::SeqCst);
                        raw_node.read_index(ctx_id.to_le_bytes().to_vec());
                        pending_reads.push_back(PendingRead {
                            ctx_id,
                            read_index: None,
                            deadline: Instant::now() + proposal_timeout,
                            target: ReadTarget::Reconcile {
                                tenant_id,
                                request_id,
                                reply,
                            },
                        });
                    }
                }
                Ok(ActorReq::Propose { cmd, reply }) => {
                    if let Err(e) = BankingStateMachine::check_rbac(cmd.principal, &cmd.op) {
                        let _ = reply.send(Err(e));
                        continue;
                    }
                    #[cfg(feature = "mutation_test")]
                    let bypass_leader = mutations.mut03_stale_leader;
                    #[cfg(not(feature = "mutation_test"))]
                    let bypass_leader = false;
                    if !bypass_leader && raw_node.raft.state != StateRole::Leader {
                        let leader = if raw_node.raft.leader_id == 0 {
                            None
                        } else {
                            Some(raw_node.raft.leader_id)
                        };
                        let _ = reply.send(Err(ConsensusError::NotLeader {
                            leader_id: leader,
                            term: raw_node.raft.term,
                        }));
                        continue;
                    }
                    if pending_proposals.len() >= config.budgets.max_in_flight_proposals {
                        let _ = reply.send(Err(ConsensusError::ResourceLimit(
                            "max_in_flight_proposals reached".into(),
                        )));
                        continue;
                    }
                    let proposal_id = next_id.fetch_add(1, Ordering::SeqCst);
                    let payload = ProposedPayload {
                        proposal_id,
                        cmd: cmd.clone(),
                    };
                    let bytes = match serde_json::to_vec(&payload) {
                        Ok(b) => b,
                        Err(e) => {
                            let _ = reply.send(Err(ConsensusError::Internal(e.to_string())));
                            continue;
                        }
                    };
                    if bytes.len() > config.budgets.max_command_bytes {
                        let _ = reply.send(Err(ConsensusError::ResourceLimit(
                            "command exceeds max_command_bytes".into(),
                        )));
                        continue;
                    }
                    if let Err(e) = raw_node.propose(vec![], bytes) {
                        let _ = reply.send(Err(ConsensusError::RaftError(e.to_string())));
                        continue;
                    }
                    #[cfg(feature = "mutation_test")]
                    if mutations.mut01_early_ack {
                        let _ = reply.send(Ok(ConsensusResponse {
                            index: raw_node.raft.raft_log.last_index(),
                            term: raw_node.raft.term,
                            outcome: ApplyOutcome::Applied,
                            hlc_ts: cmd.hlc_ts,
                            balances: sm.tenant_balances(&cmd.tenant_id),
                            audit_seq: sm.audit_seq,
                            cdc_seq: sm.cdc_seq,
                        }));
                        continue;
                    }
                    pending_proposals.insert(
                        proposal_id,
                        PendingProposal {
                            deadline: Instant::now() + proposal_timeout,
                            reply,
                        },
                    );
                }
                Ok(ActorReq::ReadIndex { ctx, reply }) => {
                    if let PrincipalRole::Anonymous = ctx.principal {
                        let _ = reply.send(Err(ConsensusError::Unauthorized(
                            "anonymous principal cannot read".into(),
                        )));
                        continue;
                    }
                    #[cfg(feature = "mutation_test")]
                    if mutations.mut06_read_index_bypass {
                        let applied_idx = storage.applied_index();
                        let _ = reply.send(Ok(ReadBarrier {
                            read_index: applied_idx,
                            applied_index: applied_idx,
                            term: raw_node.raft.term,
                            balances: sm.tenant_balances(&ctx.tenant_id),
                            total_balance: sm.tenant_sum(&ctx.tenant_id),
                            audit_count: sm.audit_seq,
                            cdc_count: sm.cdc_seq,
                        }));
                        continue;
                    }
                    #[cfg(feature = "mutation_test")]
                    let bypass_leader = mutations.mut03_stale_leader;
                    #[cfg(not(feature = "mutation_test"))]
                    let bypass_leader = false;
                    if !bypass_leader && raw_node.raft.state != StateRole::Leader {
                        let leader = if raw_node.raft.leader_id == 0 {
                            None
                        } else {
                            Some(raw_node.raft.leader_id)
                        };
                        let _ = reply.send(Err(ConsensusError::NotLeader {
                            leader_id: leader,
                            term: raw_node.raft.term,
                        }));
                        continue;
                    }
                    if pending_reads.len() >= config.budgets.max_pending_read_index {
                        let _ = reply.send(Err(ConsensusError::ResourceLimit(
                            "max_pending_read_index reached".into(),
                        )));
                        continue;
                    }
                    let ctx_id = next_id.fetch_add(1, Ordering::SeqCst);
                    raw_node.read_index(ctx_id.to_le_bytes().to_vec());
                    pending_reads.push_back(PendingRead {
                        ctx_id,
                        read_index: None,
                        deadline: Instant::now() + proposal_timeout,
                        target: ReadTarget::Barrier {
                            tenant_id: ctx.tenant_id,
                            reply,
                        },
                    });
                }
                Ok(ActorReq::ConfChange { change, reply }) => {
                    if matches!(
                        change,
                        MembershipChange::AddVoter { node_id: 0 }
                            | MembershipChange::AddLearner { node_id: 0 }
                            | MembershipChange::RemoveNode { node_id: 0 }
                    ) {
                        let _ = reply.send(Err(ConsensusError::InvalidInput(
                            "INVALID_ID: node_id 0 is prohibited in ConfChangeV2".into(),
                        )));
                        continue;
                    }
                    #[cfg(feature = "mutation_test")]
                    let bypass_leader = mutations.mut03_stale_leader;
                    #[cfg(not(feature = "mutation_test"))]
                    let bypass_leader = false;
                    if !bypass_leader && raw_node.raft.state != StateRole::Leader {
                        let leader = if raw_node.raft.leader_id == 0 {
                            None
                        } else {
                            Some(raw_node.raft.leader_id)
                        };
                        let _ = reply.send(Err(ConsensusError::NotLeader {
                            leader_id: leader,
                            term: raw_node.raft.term,
                        }));
                        continue;
                    }
                    let cc = build_conf_change_v2(&change);
                    let proposal_id = next_id.fetch_add(1, Ordering::SeqCst);
                    let ctx =
                        serde_json::to_vec(&ConfChangeContext { proposal_id }).unwrap_or_default();
                    if let Err(e) = raw_node.propose_conf_change(ctx, cc) {
                        let _ = reply.send(Err(ConsensusError::RaftError(e.to_string())));
                        continue;
                    }
                    pending_conf_changes.insert(
                        proposal_id,
                        PendingConfChange {
                            deadline: Instant::now() + proposal_timeout,
                            reply,
                        },
                    );
                }
                Err(_) => break,
            }
        }

        // 3. Periodic tick
        if last_tick.elapsed() >= tick_interval {
            raw_node.tick();
            last_tick = Instant::now();
        }

        // 4. Process Ready / LightReady strictly following b7a2521 persistence ordering
        if raw_node.has_ready() {
            let mut ready = raw_node.ready();

            // 4a. Non-persisted messages can be sent immediately.
            send_messages(ready.take_messages(), &outbound_tx);

            // 4b. Snapshot installation (if any) before entries & HardState
            let mut snap_ok = true;
            if !ready.snapshot().is_empty() {
                if let Err(e) = storage.apply_or_save_snapshot(ready.snapshot().clone(), true) {
                    tracing::error!(error = %e, "failed to install snapshot");
                    snap_ok = false;
                } else if let Ok(restored) = BankingStateMachine::from_bytes(
                    &storage.sm_state_bytes(),
                    config.budgets.max_dedup_entries,
                ) {
                    sm = restored;
                } else {
                    snap_ok = false;
                }
            }

            // 4c. Persist entries + HardState with fsync BEFORE persisted_messages
            #[cfg(feature = "mutation_test")]
            if mutations.mut02_wrong_persist_order {
                let msgs = ready.take_persisted_messages();
                if !msgs.is_empty() {
                    faults
                        .leaked_persisted_msgs_before_fsync
                        .fetch_add(msgs.len() as u64, Ordering::SeqCst);
                    send_messages(msgs, &outbound_tx);
                }
            }
            let persist_t0 = Instant::now();
            let persist_ok = match storage.append_and_persist(ready.entries(), ready.hs()) {
                Err(e) => {
                    tracing::error!(error = %e, "WAL/HardState persist failed");
                    false
                }
                Ok(()) => {
                    persisted_ready_count += 1;
                    true
                }
            };
            faults
                .wal_persist_us_total
                .fetch_add(persist_t0.elapsed().as_micros() as u64, Ordering::SeqCst);

            // 4d. Apply committed entries sequentially (only if persistence succeeded)
            if persist_ok {
                let apply_t0 = Instant::now();
                let committed = ready.take_committed_entries();
                apply_committed_entries(
                    &committed,
                    &mut raw_node,
                    &storage,
                    &mut sm,
                    &faults,
                    &mut pending_proposals,
                    &mut pending_conf_changes,
                );
                faults
                    .sm_apply_us_total
                    .fetch_add(apply_t0.elapsed().as_micros() as u64, Ordering::SeqCst);
            }

            // 4e. Send persisted_messages ONLY AFTER durable fsync
            #[cfg(feature = "mutation_test")]
            let already_sent = mutations.mut02_wrong_persist_order;
            #[cfg(not(feature = "mutation_test"))]
            let already_sent = false;
            if persist_ok && !already_sent {
                send_messages(ready.take_persisted_messages(), &outbound_tx);
            }

            // 4f. Record ReadIndex read_states
            for rs in ready.read_states() {
                if rs.request_ctx.len() == 8 {
                    let cid = u64::from_le_bytes([
                        rs.request_ctx[0],
                        rs.request_ctx[1],
                        rs.request_ctx[2],
                        rs.request_ctx[3],
                        rs.request_ctx[4],
                        rs.request_ctx[5],
                        rs.request_ctx[6],
                        rs.request_ctx[7],
                    ]);
                    for pr in pending_reads.iter_mut() {
                        if pr.ctx_id == cid {
                            pr.read_index = Some(rs.index);
                        }
                    }
                }
            }

            // 4g. Advance Ready -> LightReady ONLY if snapshot and WAL/HardState persisted cleanly (DEF-01)
            if snap_ok && persist_ok {
                let mut light_rd = raw_node.advance(ready);
                send_messages(light_rd.take_messages(), &outbound_tx);
                let light_committed = light_rd.take_committed_entries();
                if !light_committed.is_empty() {
                    apply_committed_entries(
                        &light_committed,
                        &mut raw_node,
                        &storage,
                        &mut sm,
                        &faults,
                        &mut pending_proposals,
                        &mut pending_conf_changes,
                    );
                }
                raw_node.advance_apply();
            } else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }

            // 4h. Automatic snapshot & compaction threshold
            let cur_applied = storage.applied_index();
            let cur_snap = storage.snapshot_index();
            if cur_applied.saturating_sub(cur_snap) >= config.budgets.snapshot_threshold_entries {
                if let Ok(sm_bytes) = sm.to_bytes() {
                    let snap = Snapshot {
                        data: sm_bytes,
                        metadata: Some(SnapshotMetadata {
                            conf_state: Some(storage.conf_state()),
                            index: cur_applied,
                            term: raft::Storage::term(&storage, cur_applied)
                                .unwrap_or(raw_node.raft.term),
                        }),
                    };
                    if storage.apply_or_save_snapshot(snap, false).is_ok() {
                        let compact_to =
                            cur_applied.saturating_sub(config.budgets.compaction_keep_trailing);
                        if compact_to > cur_snap {
                            let _ = storage.compact(compact_to);
                        }
                    }
                }
            }
        }

        // 5. Resolve ReadIndex waiters once applied_index >= read_index
        let cur_applied = storage.applied_index();
        let mut remaining_reads = VecDeque::with_capacity(pending_reads.len());
        while let Some(pr) = pending_reads.pop_front() {
            if let Some(ridx) = pr.read_index {
                if cur_applied >= ridx {
                    match pr.target {
                        ReadTarget::Barrier { tenant_id, reply } => {
                            let _ = reply.send(Ok(ReadBarrier {
                                read_index: ridx,
                                applied_index: cur_applied,
                                term: raw_node.raft.term,
                                balances: sm.tenant_balances(&tenant_id),
                                total_balance: sm.tenant_sum(&tenant_id),
                                audit_count: sm.audit_seq,
                                cdc_count: sm.cdc_seq,
                            }));
                        }
                        ReadTarget::Reconcile {
                            tenant_id,
                            request_id,
                            reply,
                        } => {
                            let status =
                                if let Some((_, resp)) = sm.dedup.get(&(tenant_id, request_id)) {
                                    ReconciliationStatus::Committed(resp.clone())
                                } else {
                                    ReconciliationStatus::NotCommitted
                                };
                            let _ = reply.send(Ok(status));
                        }
                    }
                    continue;
                }
            }
            if Instant::now() >= pr.deadline {
                match pr.target {
                    ReadTarget::Barrier { reply, .. } => {
                        let _ = reply.send(Err(ConsensusError::ProposalTimeout));
                    }
                    ReadTarget::Reconcile { reply, .. } => {
                        let _ = reply.send(Ok(ReconciliationStatus::UnknownCommit));
                    }
                }
            } else {
                remaining_reads.push_back(pr);
            }
        }
        pending_reads = remaining_reads;

        // 6. Timeout expired proposals (return UnknownCommit if leader lost or timed out)
        let now = Instant::now();
        let expired_p: Vec<u64> = pending_proposals
            .iter()
            .filter(|(_, p)| now >= p.deadline)
            .map(|(k, _)| *k)
            .collect();
        for k in expired_p {
            if let Some(p) = pending_proposals.remove(&k) {
                let _ = p.reply.send(Err(ConsensusError::UnknownCommit));
            }
        }
        let expired_c: Vec<u64> = pending_conf_changes
            .iter()
            .filter(|(_, c)| now >= c.deadline)
            .map(|(k, _)| *k)
            .collect();
        for k in expired_c {
            if let Some(c) = pending_conf_changes.remove(&k) {
                let _ = c.reply.send(Err(ConsensusError::ProposalTimeout));
            }
        }

        std::thread::sleep(Duration::from_millis(2));
    }
}

fn send_messages(msgs: Vec<RaftMessage>, outbound_tx: &mpsc::Sender<OutboundPacket>) {
    for msg in msgs {
        let to = msg.to;
        if to != 0 {
            let _ = outbound_tx.try_send(OutboundPacket { to_node: to, msg });
        }
    }
}

fn apply_committed_entries(
    entries: &[Entry],
    raw_node: &mut RawNode<EncryptedRaftStorage>,
    storage: &EncryptedRaftStorage,
    sm: &mut BankingStateMachine,
    faults: &DiskFaultController,
    pending_proposals: &mut BTreeMap<u64, PendingProposal>,
    pending_conf_changes: &mut BTreeMap<u64, PendingConfChange>,
) {
    let mut last_applied = storage.applied_index();
    let mut deferred_proposal_acks: Vec<(u64, ConsensusResponse)> = Vec::new();
    let mut deferred_conf_acks: Vec<(u64, ConfStateView)> = Vec::new();
    for entry in entries {
        if entry.index <= last_applied {
            continue;
        }
        match entry.get_entry_type() {
            EntryType::EntryConfChange => {
                if let Ok(cc) = raft::eraftpb::ConfChange::decode(entry.data.as_slice()) {
                    if let Ok(cs) = raw_node.apply_conf_change(&cc) {
                        let _ = storage.set_conf_state(cs.clone());
                        if let Ok(ctx) = serde_json::from_slice::<ConfChangeContext>(&entry.context)
                        {
                            deferred_conf_acks.push((ctx.proposal_id, conf_state_to_view(&cs)));
                        }
                    }
                }
                last_applied = entry.index;
            }
            EntryType::EntryConfChangeV2 => {
                if let Ok(cc) = ConfChangeV2::decode(entry.data.as_slice()) {
                    if let Ok(cs) = raw_node.apply_conf_change(&cc) {
                        let _ = storage.set_conf_state(cs.clone());
                        if let Ok(ctx) = serde_json::from_slice::<ConfChangeContext>(&entry.context)
                        {
                            deferred_conf_acks.push((ctx.proposal_id, conf_state_to_view(&cs)));
                        }
                    }
                }
                last_applied = entry.index;
            }
            EntryType::EntryNormal => {
                if entry.data.is_empty() {
                    // Leader election barrier no-op entry
                    last_applied = entry.index;
                } else if let Ok(payload) = serde_json::from_slice::<ProposedPayload>(&entry.data) {
                    match sm.apply(entry.index, entry.term, &payload.cmd, faults) {
                        Ok(resp) => {
                            last_applied = entry.index;
                            deferred_proposal_acks.push((payload.proposal_id, resp));
                        }
                        Err(e) => {
                            #[cfg(feature = "mutation_test")]
                            if sm.mutations.mut05_wrong_applied_index {
                                last_applied = entry.index;
                            }
                            if let Some(waiter) = pending_proposals.remove(&payload.proposal_id) {
                                let _ = waiter.reply.send(Err(e));
                            }
                            break;
                        }
                    }
                } else {
                    last_applied = entry.index;
                }
            }
        }
    }

    // DEF-05(b): Persist applied_index + SM state BEFORE acknowledging clients.
    let persist_applied_res: Result<(), ConsensusError> = if last_applied > storage.applied_index()
    {
        match sm.to_bytes() {
            Ok(sm_bytes) => storage.set_applied_and_sm_state(last_applied, sm_bytes),
            Err(e) => Err(e),
        }
    } else {
        Ok(())
    };

    match persist_applied_res {
        Ok(()) => {
            for (pid, resp) in deferred_proposal_acks {
                if let Some(waiter) = pending_proposals.remove(&pid) {
                    let _ = waiter.reply.send(Ok(resp));
                }
            }
            for (cid, cs) in deferred_conf_acks {
                if let Some(waiter) = pending_conf_changes.remove(&cid) {
                    let _ = waiter.reply.send(Ok(cs));
                }
            }
        }
        Err(e) => {
            for (pid, _) in deferred_proposal_acks {
                if let Some(waiter) = pending_proposals.remove(&pid) {
                    let _ = waiter.reply.send(Err(e.clone()));
                }
            }
            for (cid, _) in deferred_conf_acks {
                if let Some(waiter) = pending_conf_changes.remove(&cid) {
                    let _ = waiter.reply.send(Err(e.clone()));
                }
            }
        }
    }
}

fn build_conf_change_v2(change: &MembershipChange) -> ConfChangeV2 {
    let mut cc = ConfChangeV2::default();
    match change {
        MembershipChange::AddVoter { node_id } => {
            cc.changes.push(ConfChangeSingle {
                change_type: ConfChangeType::AddNode as i32,
                node_id: *node_id,
            });
        }
        MembershipChange::AddLearner { node_id } => {
            cc.changes.push(ConfChangeSingle {
                change_type: ConfChangeType::AddLearnerNode as i32,
                node_id: *node_id,
            });
        }
        MembershipChange::RemoveNode { node_id } => {
            cc.changes.push(ConfChangeSingle {
                change_type: ConfChangeType::RemoveNode as i32,
                node_id: *node_id,
            });
        }
        MembershipChange::JointReplace {
            add_voters,
            remove_nodes,
        } => {
            cc.transition = ConfChangeTransition::Auto as i32;
            for id in add_voters {
                cc.changes.push(ConfChangeSingle {
                    change_type: ConfChangeType::AddNode as i32,
                    node_id: *id,
                });
            }
            for id in remove_nodes {
                cc.changes.push(ConfChangeSingle {
                    change_type: ConfChangeType::RemoveNode as i32,
                    node_id: *id,
                });
            }
        }
    }
    cc
}

fn map_role(role: StateRole) -> NodeRole {
    match role {
        StateRole::Leader => NodeRole::Leader,
        StateRole::Follower => NodeRole::Follower,
        StateRole::Candidate => NodeRole::Candidate,
        StateRole::PreCandidate => NodeRole::PreCandidate,
    }
}

fn conf_state_to_view(cs: &raft::eraftpb::ConfState) -> ConfStateView {
    let mut voters = cs.voters.clone();
    let mut learners = cs.learners.clone();
    let mut voters_outgoing = cs.voters_outgoing.clone();
    let mut learners_next = cs.learners_next.clone();
    voters.sort_unstable();
    learners.sort_unstable();
    voters_outgoing.sort_unstable();
    learners_next.sort_unstable();
    ConfStateView {
        voters,
        learners,
        voters_outgoing,
        learners_next,
        auto_leave: cs.auto_leave,
    }
}

impl VartaConsensus for RaftRsConsensusNode {
    fn propose<'a>(
        &'a self,
        cmd: ConsensusCommand,
    ) -> BoxFuture<'a, Result<ConsensusResponse, ConsensusError>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.req_tx
                .send(ActorReq::Propose { cmd, reply: tx })
                .await
                .map_err(|_| ConsensusError::Shutdown)?;
            rx.await.map_err(|_| ConsensusError::Shutdown)?
        })
    }

    fn read_index<'a>(
        &'a self,
        ctx: ReadContext,
    ) -> BoxFuture<'a, Result<ReadBarrier, ConsensusError>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.req_tx
                .send(ActorReq::ReadIndex { ctx, reply: tx })
                .await
                .map_err(|_| ConsensusError::Shutdown)?;
            rx.await.map_err(|_| ConsensusError::Shutdown)?
        })
    }

    fn reconcile<'a>(
        &'a self,
        tenant_id: String,
        request_id: String,
    ) -> BoxFuture<'a, Result<ReconciliationStatus, ConsensusError>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.req_tx
                .send(ActorReq::Reconcile {
                    tenant_id,
                    request_id,
                    reply: tx,
                })
                .await
                .map_err(|_| ConsensusError::Shutdown)?;
            rx.await.map_err(|_| ConsensusError::Shutdown)?
        })
    }

    fn conf_change<'a>(
        &'a self,
        change: MembershipChange,
    ) -> BoxFuture<'a, Result<ConfStateView, ConsensusError>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.req_tx
                .send(ActorReq::ConfChange { change, reply: tx })
                .await
                .map_err(|_| ConsensusError::Shutdown)?;
            rx.await.map_err(|_| ConsensusError::Shutdown)?
        })
    }

    fn status<'a>(&'a self) -> BoxFuture<'a, Result<ConsensusMetrics, ConsensusError>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.req_tx
                .send(ActorReq::Status { reply: tx })
                .await
                .map_err(|_| ConsensusError::Shutdown)?;
            rx.await.map_err(|_| ConsensusError::Shutdown)?
        })
    }

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, Result<(), ConsensusError>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            if self
                .req_tx
                .send(ActorReq::Shutdown { reply: tx })
                .await
                .is_ok()
            {
                let _ = rx.await;
            }
            self.shutdown_flag.store(true, Ordering::SeqCst);
            self.accept_handle.abort();
            self.transport_handle.abort();
            tokio::task::yield_now().await;
            Ok(())
        })
    }
}
