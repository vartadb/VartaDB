#![forbid(unsafe_code)]

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use varta_consensus::{
    ConsensusBudgets, ConsensusCommand, ConsensusError, ConsensusResponse, HlcClock, NodeId,
    ReconciliationStatus,
};

/// Which consensus backend is under test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BackendKind {
    OpenRaft,
    RaftRs,
}

impl std::fmt::Display for BackendKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendKind::OpenRaft => write!(f, "openraft"),
            BackendKind::RaftRs => write!(f, "raft-rs"),
        }
    }
}

/// Role of a consensus node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClusterRole {
    Leader,
    Follower,
    Candidate,
    Learner,
    Shutdown,
}

/// Snapshot metadata returned by [`VartaConsensus::trigger_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotInfo {
    pub last_included_index: u64,
    pub last_included_term: u64,
    pub size_bytes: u64,
}

/// Membership change operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MembershipOp {
    AddVoter { node_id: NodeId, addr: String },
    RemoveVoter { node_id: NodeId },
}

/// Unified metrics snapshot across consensus backends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeMetrics {
    pub node_id: NodeId,
    pub role: ClusterRole,
    pub current_term: u64,
    pub current_leader: Option<NodeId>,
    pub committed_index: u64,
    pub applied_index: u64,
    pub last_log_index: u64,
    pub snapshot_index: u64,
    pub voters: BTreeSet<NodeId>,
    pub fsync_count: u64,
    pub fsync_total_us: u64,
}

/// Implementation-independent consensus backend trait (`CBE-02`).
#[async_trait]
pub trait VartaConsensus: Send + Sync {
    /// Returns which backend this node uses.
    fn backend_kind(&self) -> BackendKind;

    /// Returns this node's ID.
    fn node_id(&self) -> NodeId;

    /// Proposes a command, waiting for durable quorum commit and sequential apply.
    async fn propose(&self, cmd: ConsensusCommand) -> Result<ConsensusResponse, ConsensusError>;

    /// Executes a linearizable read via Raft `ReadIndex` barrier.
    async fn read_linearizable(&self, key: &str) -> Result<Option<Vec<u8>>, ConsensusError>;

    /// Ensures a linearizable `ReadIndex` barrier succeeds on this node.
    async fn ensure_read_index(&self) -> Result<(), ConsensusError>;

    /// Reconciles an uncertain `UnknownCommit` outcome after a `ReadIndex` barrier.
    async fn reconcile_request(
        &self,
        request_id: &str,
    ) -> Result<ReconciliationStatus, ConsensusError>;

    /// Triggers a durable snapshot of the state machine.
    async fn trigger_snapshot(&self) -> Result<SnapshotInfo, ConsensusError>;

    /// Applies a membership configuration change.
    async fn change_membership(&self, op: MembershipOp) -> Result<(), ConsensusError>;

    /// Returns current node metrics.
    fn metrics(&self) -> NodeMetrics;

    /// Returns configured budgets.
    fn budgets(&self) -> &ConsensusBudgets;

    /// Returns the node's HLC clock.
    fn hlc(&self) -> &HlcClock;

    /// Cleanly shuts down the node.
    async fn shutdown(&self) -> Result<(), ConsensusError>;
}
