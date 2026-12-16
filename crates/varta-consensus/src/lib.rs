#![forbid(unsafe_code)]

//! VartaDB M16-A Single-Group Consensus & HLC Foundation (`openraft` 0.9.x adapter).
//!
//! This crate is intentionally isolated from `varta-core` and `varta-server` public query
//! execution per `M16-A` architecture boundaries (`A07`).

pub mod budgets;
pub mod error;
pub mod hlc;
pub mod network;
pub mod node;
pub mod storage;
pub mod types;

pub use budgets::ConsensusBudgets;
pub use error::ConsensusError;
pub use hlc::{HlcClock, HlcConfig, HlcError, HlcTimestamp, PhysicalClock, SystemPhysicalClock};
pub use network::SimulatedNetworkRouter;
pub use node::ConsensusNode;
pub use storage::{DiskFaultController, FileLogStorage, FileStateMachine};
pub use types::{
    ApplyOutcome, ClusterId, CommandOp, ConsensusCommand, ConsensusResponse, GroupId, NodeId,
    ReconciliationStatus, TypeConfig,
};
