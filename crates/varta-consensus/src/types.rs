#![forbid(unsafe_code)]

use crate::hlc::HlcTimestamp;
use openraft::BasicNode;
use serde::{Deserialize, Serialize};
use std::io::Cursor;

/// Raft node identifier.
pub type NodeId = u64;

/// Cluster identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClusterId(pub String);

/// Consensus group identifier (single-group foundation in M16-A).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GroupId(pub String);

/// Operation payload replicated through the consensus group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandOp {
    /// Insert or overwrite a key-value pair.
    Put {
        /// Target key.
        key: String,
        /// Value bytes.
        value: Vec<u8>,
    },
    /// Delete a key.
    Delete {
        /// Target key.
        key: String,
    },
    /// No-op barrier entry.
    Noop,
}

/// Client command proposed to the consensus group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsensusCommand {
    /// Idempotent request identifier.
    pub request_id: String,
    /// Client identifier.
    pub client_id: String,
    /// Optional HLC timestamp attached to the command.
    pub hlc: Option<HlcTimestamp>,
    /// State-machine operation.
    pub op: CommandOp,
}

impl ConsensusCommand {
    /// Returns an approximate serialized byte size for backpressure accounting.
    pub fn approx_bytes(&self) -> usize {
        let op_bytes = match &self.op {
            CommandOp::Put { key, value } => key.len() + value.len(),
            CommandOp::Delete { key } => key.len(),
            CommandOp::Noop => 0,
        };
        self.request_id.len() + self.client_id.len() + op_bytes + 32
    }
}

/// Outcome of applying a [`ConsensusCommand`] to the state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApplyOutcome {
    /// Command was applied (or idempotently replayed with matching payload).
    Applied {
        /// Value associated with the operation, if any.
        value: Option<Vec<u8>>,
        /// True if this response came from the idempotency deduplication table.
        deduplicated: bool,
    },
    /// Command reused an existing `request_id` with a different payload.
    IdempotencyConflict {
        /// Conflicting request identifier.
        request_id: String,
    },
}

/// Response returned by the state machine after sequential application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsensusResponse {
    /// Request identifier.
    pub request_id: String,
    /// Durable state-machine applied log index.
    pub applied_index: u64,
    /// Raft term of the applied entry.
    pub term: u64,
    /// Outcome of the application.
    pub outcome: ApplyOutcome,
}

/// Reconciliation result for an `UnknownCommit` outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconciliationStatus {
    /// The request was durably committed and applied.
    Committed(ConsensusResponse),
    /// After a linearizable `ReadIndex` barrier, the request is confirmed not committed.
    NotCommitted,
}

openraft::declare_raft_types!(
    /// OpenRaft type configuration for VartaDB M16-A.
    pub TypeConfig:
        D = ConsensusCommand,
        R = ConsensusResponse,
        Node = BasicNode,
        SnapshotData = Cursor<Vec<u8>>,
);
