//! Core types, exact fixed-point financial arithmetic, HLC, budgets, and fault hooks for `varta-consensus`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};
use thiserror::Error;

/// Cluster identifier isolating distinct Raft clusters.
pub type ClusterId = u64;
/// Consensus group identifier (single-group in `M16-A`, shard ID in `M16-B+`).
pub type GroupId = u64;
/// Raft node identifier (`1..=u64::MAX`, `0` invalid).
pub type NodeId = u64;
/// Raft term number.
pub type Term = u64;
/// Raft log index.
pub type LogIndex = u64;
/// Consensus fencing epoch.
pub type Epoch = u64;

/// Scale factor for `Decimal128` (`10^8`, 8 fractional digits).
pub const DECIMAL_SCALE: i128 = 100_000_000;

/// Exact fixed-point decimal with 8 fractional digits (`i128` scaled by `10^8`).
///
/// Never uses IEEE-754 floating-point arithmetic.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub struct Decimal128(pub i128);

impl Decimal128 {
    /// Zero amount.
    pub const ZERO: Self = Self(0);

    /// Construct from whole units and 8-digit fractional sub-units.
    pub const fn from_parts(whole: i64, frac_1e8: i32) -> Self {
        Self((whole as i128) * DECIMAL_SCALE + (frac_1e8 as i128))
    }

    /// Construct from integer cents (2 decimal places, e.g. `100_00` = `100.00`).
    pub const fn from_cents(cents: i64) -> Self {
        Self((cents as i128) * 1_000_000)
    }

    /// Construct from raw scaled `10^-8` units.
    pub const fn from_raw(raw: i128) -> Self {
        Self(raw)
    }

    /// Checked addition.
    pub fn checked_add(self, rhs: Self) -> Result<Self, ConsensusError> {
        self.0
            .checked_add(rhs.0)
            .map(Self)
            .ok_or_else(|| ConsensusError::InvalidInput("Decimal128 addition overflow".into()))
    }

    /// Checked subtraction.
    pub fn checked_sub(self, rhs: Self) -> Result<Self, ConsensusError> {
        self.0
            .checked_sub(rhs.0)
            .map(Self)
            .ok_or_else(|| ConsensusError::InvalidInput("Decimal128 subtraction overflow".into()))
    }

    /// Multiply by an annual rate in basis points (`bps`, e.g. `500` = 5.00%) divided by `10_000 * 365`
    /// using banker's rounding (`HalfEven`).
    pub fn interest_daily_half_even(self, apr_bps: u32) -> Result<Self, ConsensusError> {
        let num = self
            .0
            .checked_mul(i128::from(apr_bps))
            .ok_or_else(|| ConsensusError::InvalidInput("Decimal128 interest overflow".into()))?;
        let den: i128 = 10_000 * 365;
        let q = num / den;
        let r = (num % den).abs();
        let half = den / 2;
        let rounded = if r > half || (r == half && (q & 1) != 0) {
            if num >= 0 {
                q + 1
            } else {
                q - 1
            }
        } else {
            q
        };
        Ok(Self(rounded))
    }

    /// Return true if strictly negative.
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }

    /// Return true if strictly positive.
    pub const fn is_positive(self) -> bool {
        self.0 > 0
    }
}

/// Hybrid Logical Clock timestamp (`physical_ms` + `logical` counter).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub struct HlcTimestamp {
    /// Physical wall-clock milliseconds since UNIX epoch.
    pub physical_ms: u64,
    /// Monotonic logical sub-millisecond counter.
    pub logical: u32,
}

/// Bounded Hybrid Logical Clock with restart persistence and skew rejection.
#[derive(Debug, Clone)]
pub struct HlcClock {
    inner: Arc<Mutex<HlcTimestamp>>,
    max_skew_ms: u64,
}

impl HlcClock {
    /// Create a new HLC with initial persisted timestamp and maximum allowed remote skew.
    pub fn new(initial: HlcTimestamp, max_skew_ms: u64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(initial)),
            max_skew_ms,
        }
    }

    /// Advance local clock given current OS wall-clock `now_ms`.
    pub fn now(&self, now_ms: u64) -> Result<HlcTimestamp, ConsensusError> {
        let mut st = self
            .inner
            .lock()
            .map_err(|_| ConsensusError::Internal("HLC lock poisoned".into()))?;
        if now_ms > st.physical_ms {
            st.physical_ms = now_ms;
            st.logical = 0;
        } else {
            st.logical = st.logical.checked_add(1).ok_or_else(|| {
                ConsensusError::InvalidInput("HLC logical counter overflow".into())
            })?;
        }
        Ok(*st)
    }

    /// Update clock upon receiving a remote timestamp, rejecting excessive future skew.
    pub fn receive(
        &self,
        now_ms: u64,
        remote: HlcTimestamp,
    ) -> Result<HlcTimestamp, ConsensusError> {
        if remote.physical_ms > now_ms.saturating_add(self.max_skew_ms) {
            return Err(ConsensusError::InvalidInput(format!(
                "HLC remote skew {}ms exceeds max {}ms",
                remote.physical_ms.saturating_sub(now_ms),
                self.max_skew_ms
            )));
        }
        let mut st = self
            .inner
            .lock()
            .map_err(|_| ConsensusError::Internal("HLC lock poisoned".into()))?;
        let max_phys = now_ms.max(st.physical_ms).max(remote.physical_ms);
        if max_phys == st.physical_ms && max_phys == remote.physical_ms {
            st.logical = st
                .logical
                .max(remote.logical)
                .checked_add(1)
                .ok_or_else(|| {
                    ConsensusError::InvalidInput("HLC logical counter overflow".into())
                })?;
        } else if max_phys == st.physical_ms {
            st.logical = st.logical.checked_add(1).ok_or_else(|| {
                ConsensusError::InvalidInput("HLC logical counter overflow".into())
            })?;
        } else if max_phys == remote.physical_ms {
            st.physical_ms = max_phys;
            st.logical = remote.logical.checked_add(1).ok_or_else(|| {
                ConsensusError::InvalidInput("HLC logical counter overflow".into())
            })?;
        } else {
            st.physical_ms = max_phys;
            st.logical = 0;
        }
        Ok(*st)
    }

    /// Read current persisted HLC value.
    pub fn current(&self) -> Result<HlcTimestamp, ConsensusError> {
        self.inner
            .lock()
            .map(|g| *g)
            .map_err(|_| ConsensusError::Internal("HLC lock poisoned".into()))
    }
}

/// Role / RBAC principal attached to a consensus command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PrincipalRole {
    Admin,
    Teller,
    Auditor,
    Anonymous,
}

/// Bounded replicated state-machine operation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommandOp {
    /// Generic key-value put.
    Put { key: String, value: Vec<u8> },
    /// Generic key-value delete.
    Delete { key: String },
    /// No-op barrier entry.
    Noop,
    /// Fund or initialize a banking account (for double-entry capital accounting).
    FundAccount { account: String, amount: Decimal128 },
    /// Double-entry transfer from `from` to `to` with optional fee to `fee_account`.
    Transfer {
        from: String,
        to: String,
        amount: Decimal128,
        fee_account: Option<String>,
        fee_amount: Decimal128,
    },
    /// Withdraw from `account` (fails with `InsufficientFunds` if balance < amount).
    Withdraw { account: String, amount: Decimal128 },
    /// Configure a daily outflow VartaRule for a tenant/account.
    SetOutflowRule { max_daily_outflow: Decimal128 },
    /// Compensating forward `VartaUndo` reversal for an earlier `orig_request_id`.
    VartaUndo { orig_request_id: String },
    /// Deterministic daily interest accrual across all accounts in `tenant_id`.
    AccrueInterest { apr_bps: u32 },
}

/// Replicated consensus command envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsensusCommand {
    /// Client idempotency key (`request_id`).
    pub request_id: String,
    /// Tenant isolation key.
    pub tenant_id: String,
    /// Caller RBAC role.
    pub principal: PrincipalRole,
    /// Monotonic HLC timestamp assigned at submission.
    pub hlc_ts: HlcTimestamp,
    /// Operation payload.
    pub op: CommandOp,
}

impl ConsensusCommand {
    /// Deterministic FNV-1a 64-bit digest of the semantic operation (excluding `request_id` and `hlc_ts`).
    pub fn op_digest(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let bytes = serde_json::to_vec(&(&self.tenant_id, &self.op)).unwrap_or_default();
        for b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }
}

/// Outcome of applying a committed command to the deterministic state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApplyOutcome {
    /// Command applied (or idempotently replayed with matching `op_digest`).
    Applied,
    /// Duplicate `request_id` with a different `op_digest` for the same tenant.
    IdempotencyConflict,
    /// Account balance insufficient for debit.
    InsufficientFunds,
    /// Rejected by VartaRules (e.g. AML daily outflow limit).
    RuleRejected { reason: String },
    /// Rejected by RBAC authorization.
    Unauthorized,
    /// Target account or original transaction not found.
    NotFound,
    /// Request timestamp is at or below the evicted deduplication retention watermark
    /// and cannot safely be replayed or reconciled without risk of duplicate execution.
    RetentionWindowExpired,
}

/// Response returned after quorum commit + deterministic state-machine application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsensusResponse {
    pub index: LogIndex,
    pub term: Term,
    pub outcome: ApplyOutcome,
    pub hlc_ts: HlcTimestamp,
    /// Balances snapshot for affected accounts (optional).
    pub balances: BTreeMap<String, Decimal128>,
    /// Audit sequence assigned on durable apply.
    pub audit_seq: u64,
    /// CDC sequence assigned on durable apply.
    pub cdc_seq: u64,
}

/// Context for linearizable `ReadIndex` barrier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadContext {
    pub tenant_id: String,
    pub principal: PrincipalRole,
    pub request_id: String,
}

/// Confirmed linearizable read barrier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadBarrier {
    pub read_index: LogIndex,
    pub applied_index: LogIndex,
    pub term: Term,
    /// Snapshot of tenant account balances at `applied_index >= read_index`.
    pub balances: BTreeMap<String, Decimal128>,
    /// Sum of all tenant balances at `applied_index`.
    pub total_balance: Decimal128,
    /// Count of committed audit records.
    pub audit_count: u64,
    /// Count of committed CDC records.
    pub cdc_count: u64,
}

/// Reconciliation outcome for ambiguous `UnknownCommit` proposals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReconciliationStatus {
    /// Confirmed applied at `(index, outcome)`.
    Committed(ConsensusResponse),
    /// Confirmed not present at or below current linearizable `read_index` (or still unknown).
    NotCommitted,
    /// Still ambiguous (no quorum / leader unreachable).
    UnknownCommit,
}

/// Membership change request (`ConfChangeV2` wrapper).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MembershipChange {
    AddVoter {
        node_id: NodeId,
    },
    AddLearner {
        node_id: NodeId,
    },
    RemoveNode {
        node_id: NodeId,
    },
    JointReplace {
        add_voters: Vec<NodeId>,
        remove_nodes: Vec<NodeId>,
    },
}

/// Normalized cluster configuration state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConfStateView {
    pub voters: Vec<NodeId>,
    pub learners: Vec<NodeId>,
    pub voters_outgoing: Vec<NodeId>,
    pub learners_next: Vec<NodeId>,
    pub auto_leave: bool,
}

/// Consensus role of a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeRole {
    Leader,
    Follower,
    Candidate,
    PreCandidate,
}

/// Live consensus & storage metrics snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsensusMetrics {
    pub cluster_id: ClusterId,
    pub group_id: GroupId,
    pub node_id: NodeId,
    pub role: NodeRole,
    pub term: Term,
    pub leader_id: NodeId,
    pub commit_index: LogIndex,
    pub applied_index: LogIndex,
    pub first_index: LogIndex,
    pub last_index: LogIndex,
    pub snapshot_index: LogIndex,
    pub conf_state: ConfStateView,
    pub in_flight_proposals: usize,
    pub in_flight_bytes: usize,
    pub persisted_ready_count: u64,
    pub wal_fsync_count: u64,
    /// Count of internal/diagnostic Noop consensus entries (distinct from business audit/CDC).
    #[serde(default)]
    pub diagnostic_audit_count: u64,
}

/// Bounded resource & queue configuration for `M16-A`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsensusBudgets {
    pub max_in_flight_proposals: usize,
    pub max_in_flight_bytes: usize,
    pub max_command_bytes: usize,
    pub max_dedup_entries: usize,
    pub max_pending_read_index: usize,
    pub snapshot_threshold_entries: u64,
    pub compaction_keep_trailing: u64,
    pub max_wal_frame_bytes: usize,
}

impl Default for ConsensusBudgets {
    fn default() -> Self {
        Self {
            max_in_flight_proposals: 1024,
            max_in_flight_bytes: 16 * 1024 * 1024,
            max_command_bytes: 64 * 1024,
            max_dedup_entries: 100_000,
            max_pending_read_index: 1024,
            snapshot_threshold_entries: 10_000,
            compaction_keep_trailing: 100,
            max_wal_frame_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Deterministic disk/sink fault-injection controller for tests.
#[derive(Debug, Clone, Default)]
pub struct DiskFaultController {
    pub fail_next_wal_append: Arc<AtomicBool>,
    pub fail_next_fsync: Arc<AtomicBool>,
    pub fail_next_snapshot_persist: Arc<AtomicBool>,
    pub fail_next_audit_sink: Arc<AtomicBool>,
    pub fail_next_cdc_sink: Arc<AtomicBool>,
    pub torn_wal_tail_next: Arc<AtomicBool>,
    pub fsync_calls: Arc<AtomicU64>,
    pub wal_writes: Arc<AtomicU64>,
    pub leaked_persisted_msgs_before_fsync: Arc<AtomicU64>,
    pub wal_persist_us_total: Arc<AtomicU64>,
    pub sm_apply_us_total: Arc<AtomicU64>,
}

/// Mutation flags for negative-control testing (`MUT-01`..`MUT-08`).
#[cfg(feature = "mutation_test")]
#[derive(Debug, Clone, Default)]
pub struct MutationFlags {
    pub mut01_early_ack: bool,
    pub mut02_wrong_persist_order: bool,
    pub mut03_stale_leader: bool,
    pub mut04_dup_apply: bool,
    pub mut05_wrong_applied_index: bool,
    pub mut06_read_index_bypass: bool,
    pub mut07_partial_ledger_posting: bool,
    pub mut08_audit_cdc_loss: bool,
}

/// Consensus and storage errors (fail-closed).
#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConsensusError {
    #[error("UNSUPPORTED_FEATURE: {0}")]
    UnsupportedFeature(String),
    #[error("not leader; current leader_id={leader_id:?}, term={term}")]
    NotLeader {
        leader_id: Option<NodeId>,
        term: Term,
    },
    #[error("proposal timeout")]
    ProposalTimeout,
    #[error("unknown commit outcome; reconcile with request_id")]
    UnknownCommit,
    #[error("storage I/O failure: {0}")]
    StorageIo(String),
    #[error("corrupt or unauthenticated persisted data: {0}")]
    CorruptData(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("resource limit exceeded: {0}")]
    ResourceLimit(String),
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("node shut down")]
    Shutdown,
    #[error("raft error: {0}")]
    RaftError(String),
    #[error("internal error: {0}")]
    Internal(String),
}
