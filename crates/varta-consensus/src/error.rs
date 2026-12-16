#![forbid(unsafe_code)]

use crate::hlc::HlcError;
use crate::types::NodeId;
use thiserror::Error;

/// Errors returned by the VartaDB M16-A consensus and HLC layer.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConsensusError {
    /// This node is not the current Raft leader.
    #[error("not leader; current known leader: {leader_id:?}")]
    NotLeader {
        /// Known leader ID, if any.
        leader_id: Option<NodeId>,
    },

    /// Quorum is unavailable or linearizable read barrier timed out (fail-closed).
    #[error("consensus unavailable: {0}")]
    Unavailable(String),

    /// Proposal outcome is uncertain (e.g., leader stepped down, quorum lost, or timeout).
    /// Callers must reconcile via `reconcile_request` or idempotent retry, never assume abort.
    #[error("unknown commit outcome for request '{request_id}': {reason}")]
    UnknownCommit {
        /// Client request identifier.
        request_id: String,
        /// Underlying failure reason.
        reason: String,
    },

    /// A previously committed `request_id` was retried with a different command payload.
    #[error("idempotency conflict for request '{request_id}'")]
    IdempotencyConflict {
        /// Conflicting client request identifier.
        request_id: String,
    },

    /// Bounded queue or in-flight budget exceeded (fail-closed backpressure).
    #[error("consensus resource budget exceeded: {0}")]
    Busy(String),

    /// Stale leader / term fencing rejection.
    #[error("leader fenced at term {term}, leader_epoch {leader_epoch}")]
    Fenced {
        /// Term at which fencing occurred.
        term: u64,
        /// Leader epoch at which fencing occurred.
        leader_epoch: u64,
    },

    /// Hybrid Logical Clock error.
    #[error("hlc error: {0}")]
    Hlc(#[from] HlcError),

    /// Durable storage I/O or corruption error.
    #[error("storage error: {0}")]
    Storage(String),

    /// Internal Raft protocol or RPC error.
    #[error("protocol error: {0}")]
    Protocol(String),

    /// Invalid configuration or budget parameter.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
}
