#![forbid(unsafe_code)]

use crate::error::ConsensusError;

/// Explicit numeric resource and timing budgets per ADR-0023 §2 D7.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsensusBudgets {
    /// Heartbeat interval in milliseconds (default: 100 ms, range: 50..=250 ms).
    pub heartbeat_interval_ms: u64,
    /// Minimum election timeout in milliseconds (default: 500 ms, >= 5x heartbeat).
    pub election_timeout_min_ms: u64,
    /// Maximum election timeout in milliseconds (default: 1000 ms).
    pub election_timeout_max_ms: u64,
    /// Timeout for `ReadIndex` linearizable read barrier (default: 1000 ms).
    pub read_index_timeout_ms: u64,
    /// Soft clock skew warning/bound in milliseconds (default: 250 ms).
    pub max_clock_skew_ms: u64,
    /// Hard fail-closed clock skew limit in milliseconds (default: 500 ms).
    pub hard_max_clock_skew_ms: u64,
    /// Maximum entries in replication queue (default: 4096).
    pub max_replication_queue_entries: usize,
    /// Maximum bytes in replication queue (default: 64 MiB).
    pub max_replication_queue_bytes: usize,
    /// Maximum in-flight Raft bytes (default: 32 MiB).
    pub max_inflight_raft_bytes: usize,
    /// Maximum in-flight client proposals (default: 1024).
    pub max_inflight_proposals: usize,
    /// Maximum entries retained in the idempotency deduplication table (default: 10,000).
    pub max_dedup_entries: usize,
    /// Snapshot compaction threshold in log entries (default: 50,000).
    pub raft_log_compaction_entries: u64,
}

impl Default for ConsensusBudgets {
    fn default() -> Self {
        Self {
            heartbeat_interval_ms: 100,
            election_timeout_min_ms: 500,
            election_timeout_max_ms: 1000,
            read_index_timeout_ms: 1000,
            max_clock_skew_ms: 250,
            hard_max_clock_skew_ms: 500,
            max_replication_queue_entries: 4096,
            max_replication_queue_bytes: 64 * 1024 * 1024,
            max_inflight_raft_bytes: 32 * 1024 * 1024,
            max_inflight_proposals: 1024,
            max_dedup_entries: 10_000,
            raft_log_compaction_entries: 50_000,
        }
    }
}

impl ConsensusBudgets {
    /// Validates budget invariants per ADR-0023 §2 D7.
    pub fn validate(&self) -> Result<(), ConsensusError> {
        if !(50..=250).contains(&self.heartbeat_interval_ms) {
            return Err(ConsensusError::InvalidConfig(format!(
                "heartbeat_interval_ms {} outside 50..=250 ms",
                self.heartbeat_interval_ms
            )));
        }
        if self.election_timeout_min_ms < self.heartbeat_interval_ms.saturating_mul(5) {
            return Err(ConsensusError::InvalidConfig(format!(
                "election_timeout_min_ms {} must be >= 5x heartbeat_interval_ms ({})",
                self.election_timeout_min_ms, self.heartbeat_interval_ms
            )));
        }
        if self.election_timeout_max_ms <= self.election_timeout_min_ms {
            return Err(ConsensusError::InvalidConfig(format!(
                "election_timeout_max_ms {} must be > election_timeout_min_ms {}",
                self.election_timeout_max_ms, self.election_timeout_min_ms
            )));
        }
        if self.max_inflight_proposals == 0 || self.max_inflight_raft_bytes == 0 {
            return Err(ConsensusError::InvalidConfig(
                "in-flight proposal and byte budgets must be non-zero".to_string(),
            ));
        }
        if self.hard_max_clock_skew_ms < self.max_clock_skew_ms {
            return Err(ConsensusError::InvalidConfig(
                "hard_max_clock_skew_ms must be >= max_clock_skew_ms".to_string(),
            ));
        }
        Ok(())
    }

    /// Builds an OpenRaft [`openraft::Config`] honoring these budgets.
    pub fn to_openraft_config(
        &self,
        cluster_name: &str,
    ) -> Result<openraft::Config, ConsensusError> {
        self.validate()?;
        let cfg = openraft::Config {
            cluster_name: cluster_name.to_string(),
            heartbeat_interval: self.heartbeat_interval_ms,
            election_timeout_min: self.election_timeout_min_ms,
            election_timeout_max: self.election_timeout_max_ms,
            max_payload_entries: self.max_replication_queue_entries as u64,
            snapshot_policy: openraft::SnapshotPolicy::LogsSinceLast(
                self.raft_log_compaction_entries,
            ),
            ..Default::default()
        };
        cfg.validate()
            .map_err(|e| ConsensusError::InvalidConfig(e.to_string()))
    }
}
