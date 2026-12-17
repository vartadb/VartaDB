//! VartaDB `M16-A` Single-Backend Raft-rs Production Consensus Foundation.
//!
//! Enforces `#![forbid(unsafe_code)]`, single `Raft-rs` production backend behind `VartaConsensus`,
//! AEAD-encrypted durable WAL/snapshot persistence, mTLS peer transport, and deterministic banking SM.

#![forbid(unsafe_code)]

pub mod codec;
pub mod node;
pub mod state_machine;
pub mod storage;
pub mod transport;
pub mod types;

pub use node::RaftRsConsensusNode;

use crate::types::{
    ClusterId, ConfStateView, ConsensusBudgets, ConsensusCommand, ConsensusError, ConsensusMetrics,
    ConsensusResponse, Epoch, GroupId, MembershipChange, NodeId, ReadBarrier, ReadContext,
    ReconciliationStatus,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

/// Boxed async result helper for `VartaConsensus` trait methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Configuration for a single `M16-A` Raft-rs consensus node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsensusNodeConfig {
    pub cluster_id: ClusterId,
    pub group_id: GroupId,
    pub node_id: NodeId,
    pub epoch: Epoch,
    pub voters: Vec<NodeId>,
    pub learners: Vec<NodeId>,
    pub data_dir: PathBuf,
    /// 32-byte XChaCha20-Poly1305 AEAD master key for WAL & snapshot encryption.
    pub encryption_key: [u8; 32],
    /// Optional peer listen/connect addresses for TCP/mTLS mode (`node_id -> host:port`).
    pub peer_addrs: BTreeMap<NodeId, String>,
    pub election_tick: usize,
    pub heartbeat_tick: usize,
    pub tick_interval_ms: u64,
    pub proposal_timeout_ms: u64,
    pub budgets: ConsensusBudgets,
}

impl ConsensusNodeConfig {
    /// Validate configuration parameters before starting `RawNode`.
    pub fn validate(&self) -> Result<(), ConsensusError> {
        if self.node_id == 0 {
            return Err(ConsensusError::InvalidConfig(
                "node_id must be non-zero".into(),
            ));
        }
        if self.cluster_id == 0 || self.group_id == 0 {
            return Err(ConsensusError::InvalidConfig(
                "cluster_id and group_id must be non-zero".into(),
            ));
        }
        if self.voters.is_empty() {
            return Err(ConsensusError::InvalidConfig(
                "voters list cannot be empty".into(),
            ));
        }
        crate::codec::validate_conf_state_ids(&self.voters, &self.learners)?;
        if !self.voters.contains(&self.node_id) && !self.learners.contains(&self.node_id) {
            return Err(ConsensusError::InvalidConfig(
                "local node_id must be in voters or learners".into(),
            ));
        }
        if self.heartbeat_tick == 0 || self.election_tick <= self.heartbeat_tick {
            return Err(ConsensusError::InvalidConfig(
                "election_tick must be > heartbeat_tick > 0".into(),
            ));
        }
        if self.tick_interval_ms == 0 || self.proposal_timeout_ms == 0 {
            return Err(ConsensusError::InvalidConfig(
                "tick_interval_ms and proposal_timeout_ms must be > 0".into(),
            ));
        }
        Ok(())
    }
}

/// Implementation-independent consensus boundary (single production `Raft-rs` backend).
pub trait VartaConsensus: Send + Sync {
    fn propose<'a>(
        &'a self,
        cmd: ConsensusCommand,
    ) -> BoxFuture<'a, Result<ConsensusResponse, ConsensusError>>;

    fn read_index<'a>(
        &'a self,
        ctx: ReadContext,
    ) -> BoxFuture<'a, Result<ReadBarrier, ConsensusError>>;

    fn reconcile<'a>(
        &'a self,
        tenant_id: String,
        request_id: String,
    ) -> BoxFuture<'a, Result<ReconciliationStatus, ConsensusError>>;

    fn conf_change<'a>(
        &'a self,
        change: MembershipChange,
    ) -> BoxFuture<'a, Result<ConfStateView, ConsensusError>>;

    fn status<'a>(&'a self) -> BoxFuture<'a, Result<ConsensusMetrics, ConsensusError>>;

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, Result<(), ConsensusError>>;
}
