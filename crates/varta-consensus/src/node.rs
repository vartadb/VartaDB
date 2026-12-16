#![forbid(unsafe_code)]

//! Single-group OpenRaft consensus node adapter (`A02`).

use crate::budgets::ConsensusBudgets;
use crate::error::ConsensusError;
use crate::hlc::{HlcClock, HlcConfig};
use crate::network::SimulatedNetworkRouter;
use crate::storage::{DiskFaultController, FileLogStorage, FileStateMachine};
use crate::types::{
    ApplyOutcome, ClusterId, ConsensusCommand, ConsensusResponse, GroupId, NodeId,
    ReconciliationStatus, TypeConfig,
};
use openraft::error::{CheckIsLeaderError, ClientWriteError, RaftError};
use openraft::{BasicNode, Raft, RaftMetrics};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

struct InflightBytesGuard {
    counter: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for InflightBytesGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

/// OpenRaft-backed single-group consensus node with durable storage, `ReadIndex`, and backpressure.
#[derive(Clone)]
pub struct ConsensusNode {
    node_id: NodeId,
    cluster_id: ClusterId,
    group_id: GroupId,
    budgets: ConsensusBudgets,
    raft: Raft<TypeConfig>,
    sm: FileStateMachine,
    router: SimulatedNetworkRouter,
    hlc: HlcClock,
    inflight_permits: Arc<Semaphore>,
    inflight_bytes: Arc<AtomicUsize>,
}

impl std::fmt::Debug for ConsensusNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsensusNode")
            .field("node_id", &self.node_id)
            .field("cluster_id", &self.cluster_id)
            .field("group_id", &self.group_id)
            .finish()
    }
}

impl ConsensusNode {
    /// Starts or recovers a durable [`ConsensusNode`] in `data_dir`.
    pub async fn start(
        node_id: NodeId,
        cluster_id: ClusterId,
        group_id: GroupId,
        data_dir: impl AsRef<Path>,
        budgets: ConsensusBudgets,
        router: SimulatedNetworkRouter,
        disk_faults: DiskFaultController,
    ) -> Result<Self, ConsensusError> {
        let cfg = Arc::new(budgets.to_openraft_config(&cluster_id.0)?);
        let dir = data_dir.as_ref().to_path_buf();

        let log_store = FileLogStorage::open(&dir, disk_faults.clone())
            .map_err(|e| ConsensusError::Storage(format!("open log storage failed: {e}")))?;
        let sm = FileStateMachine::open(&dir, budgets.max_dedup_entries, disk_faults)
            .map_err(|e| ConsensusError::Storage(format!("open state machine failed: {e}")))?;

        let network = router.factory_for(node_id);
        let raft = Raft::new(node_id, cfg, network, log_store, sm.clone())
            .await
            .map_err(|e| ConsensusError::Protocol(format!("raft start failed: {e}")))?;

        router.register_node(node_id, raft.clone());

        let hlc_cfg = HlcConfig {
            max_skew_ns: budgets.max_clock_skew_ms.saturating_mul(1_000_000),
            hard_max_skew_ns: budgets.hard_max_clock_skew_ms.saturating_mul(1_000_000),
            max_logical: 65_535,
        };
        let hlc_path = dir.join("hlc.json");
        let hlc = HlcClock::load_from(
            &hlc_path,
            hlc_cfg,
            Arc::new(crate::hlc::SystemPhysicalClock),
        )?;

        let inflight_permits = Arc::new(Semaphore::new(budgets.max_inflight_proposals));
        let inflight_bytes = Arc::new(AtomicUsize::new(0));

        Ok(Self {
            node_id,
            cluster_id,
            group_id,
            budgets,
            raft,
            sm,
            router,
            hlc,
            inflight_permits,
            inflight_bytes,
        })
    }

    /// Initializes a static consensus group membership (e.g., 3 voters).
    pub async fn initialize_cluster(
        &self,
        members: BTreeMap<NodeId, BasicNode>,
    ) -> Result<(), ConsensusError> {
        self.raft
            .initialize(members)
            .await
            .map_err(|e| ConsensusError::Protocol(format!("initialize cluster failed: {e}")))
    }

    /// Proposes a command to the consensus group, enforcing bounded queues and idempotency.
    pub async fn propose(
        &self,
        mut cmd: ConsensusCommand,
    ) -> Result<ConsensusResponse, ConsensusError> {
        let _permit = self.inflight_permits.try_acquire().map_err(|_| {
            ConsensusError::Busy(format!(
                "max_inflight_proposals ({}) exceeded",
                self.budgets.max_inflight_proposals
            ))
        })?;

        let approx_bytes = cmd.approx_bytes();
        let prev_bytes = self
            .inflight_bytes
            .fetch_add(approx_bytes, Ordering::SeqCst);
        if prev_bytes.saturating_add(approx_bytes) > self.budgets.max_inflight_raft_bytes {
            self.inflight_bytes
                .fetch_sub(approx_bytes, Ordering::SeqCst);
            return Err(ConsensusError::Busy(format!(
                "max_inflight_raft_bytes ({}) exceeded",
                self.budgets.max_inflight_raft_bytes
            )));
        }
        let _bytes_guard = InflightBytesGuard {
            counter: self.inflight_bytes.clone(),
            bytes: approx_bytes,
        };

        if cmd.hlc.is_none() {
            cmd.hlc = Some(self.hlc.now()?);
        } else if let Some(remote_hlc) = cmd.hlc {
            let _ = self.hlc.update(remote_hlc)?;
        }

        let request_id = cmd.request_id.clone();
        let write_res = self.raft.client_write(cmd).await;
        match write_res {
            Ok(resp) => match &resp.data.outcome {
                ApplyOutcome::Applied { .. } => Ok(resp.data),
                ApplyOutcome::IdempotencyConflict { request_id } => {
                    Err(ConsensusError::IdempotencyConflict {
                        request_id: request_id.clone(),
                    })
                }
            },
            Err(RaftError::APIError(ClientWriteError::ForwardToLeader(fwd))) => {
                Err(ConsensusError::NotLeader {
                    leader_id: fwd.leader_id,
                })
            }
            Err(err) => Err(ConsensusError::UnknownCommit {
                request_id,
                reason: err.to_string(),
            }),
        }
    }

    /// Executes a linearizable read via Raft `ReadIndex` (`ensure_linearizable`).
    /// Never uses follower reads or clock-dependent leader leases.
    pub async fn read_linearizable(&self, key: &str) -> Result<Option<Vec<u8>>, ConsensusError> {
        self.ensure_read_index().await?;
        self.sm
            .get_value(key)
            .await
            .map_err(|e| ConsensusError::Storage(format!("state machine read failed: {e}")))
    }

    /// Reconciles an uncertain `UnknownCommit` outcome after a linearizable `ReadIndex` barrier.
    pub async fn reconcile_request(
        &self,
        request_id: &str,
    ) -> Result<ReconciliationStatus, ConsensusError> {
        self.ensure_read_index().await?;
        let found = self
            .sm
            .lookup_dedup(request_id)
            .await
            .map_err(|e| ConsensusError::Storage(format!("dedup lookup failed: {e}")))?;
        match found {
            Some(resp) => Ok(ReconciliationStatus::Committed(resp)),
            None => Ok(ReconciliationStatus::NotCommitted),
        }
    }

    async fn ensure_read_index(&self) -> Result<(), ConsensusError> {
        let timeout = Duration::from_millis(self.budgets.read_index_timeout_ms);
        let res = tokio::time::timeout(timeout, self.raft.ensure_linearizable())
            .await
            .map_err(|_| {
                ConsensusError::Unavailable(format!(
                    "ReadIndex timed out after {} ms",
                    self.budgets.read_index_timeout_ms
                ))
            })?;

        match res {
            Ok(_) => Ok(()),
            Err(RaftError::APIError(CheckIsLeaderError::ForwardToLeader(fwd))) => {
                Err(ConsensusError::NotLeader {
                    leader_id: fwd.leader_id,
                })
            }
            Err(e) => Err(ConsensusError::Unavailable(format!(
                "ReadIndex failed: {e}"
            ))),
        }
    }

    /// Shuts down this node cleanly and unregisters it from the network router.
    pub async fn shutdown(&self) -> Result<(), ConsensusError> {
        self.router.unregister_node(self.node_id);
        self.raft
            .shutdown()
            .await
            .map_err(|e| ConsensusError::Protocol(format!("raft shutdown failed: {e}")))
    }

    /// Returns this node's [`NodeId`].
    pub fn node_id(&self) -> NodeId {
        self.node_id
    }

    /// Returns this node's [`ClusterId`].
    pub fn cluster_id(&self) -> &ClusterId {
        &self.cluster_id
    }

    /// Returns this node's [`GroupId`].
    pub fn group_id(&self) -> &GroupId {
        &self.group_id
    }

    /// Returns the underlying OpenRaft handle.
    pub fn raft(&self) -> &Raft<TypeConfig> {
        &self.raft
    }

    /// Returns the durable state machine handle.
    pub fn state_machine(&self) -> &FileStateMachine {
        &self.sm
    }

    /// Returns the configured budgets.
    pub fn budgets(&self) -> &ConsensusBudgets {
        &self.budgets
    }

    /// Returns the node's bounded HLC clock.
    pub fn hlc(&self) -> &HlcClock {
        &self.hlc
    }

    /// Returns a snapshot of current OpenRaft metrics.
    pub fn metrics(&self) -> RaftMetrics<NodeId, BasicNode> {
        self.raft.metrics().borrow().clone()
    }
}
