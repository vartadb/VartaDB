#![forbid(unsafe_code)]
//! Standalone non-production M16-A0 consensus formal model checker and
//! 3-voter deterministic fault-injection prototype.
//!
//! Zero external dependencies; intentionally isolated from production crates.

pub mod model_checker;
pub mod raft;
pub mod sim;
