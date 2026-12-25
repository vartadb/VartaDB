//! Wave 17 Program C: Database Liveness Watchdog & Gate Instrumentation.
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Configurable thresholds for [`Engine::liveness_snapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LivenessConfig {
    /// Elapsed milliseconds without commit/checkpoint progress while work is active before flagging `ProgressStalled`.
    pub stall_threshold_ms: u64,
    /// Elapsed milliseconds without maintenance heartbeat before flagging `MaintenanceStalled`.
    pub maintenance_stall_ms: u64,
}

impl Default for LivenessConfig {
    fn default() -> Self {
        Self {
            stall_threshold_ms: 30_000,
            maintenance_stall_ms: 15_000,
        }
    }
}

/// High-level database liveness classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivenessState {
    HealthyIdle,
    BusyProgressing,
    MaintenancePause,
    ProgressStalled,
    MaintenanceStalled,
}

/// Point-in-time liveness and checkpoint-gate telemetry snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineLivenessSnapshot {
    pub state: LivenessState,
    pub now_epoch_ms: u64,
    pub last_commit_epoch_ms: u64,
    pub last_checkpoint_epoch_ms: u64,
    pub last_maintenance_heartbeat_ms: u64,
    pub active_txns: u64,
    pub pending_gate_waiters: u64,
    pub checkpoint_in_flight: bool,
    pub gate_wait_max_us: u64,
    pub gate_hold_max_us: u64,
    pub last_gate_hold_us: u64,
    pub maintenance_errors: u64,
}

#[derive(Debug)]
pub(crate) struct LivenessTracker {
    last_commit_epoch_ms: AtomicU64,
    last_checkpoint_epoch_ms: AtomicU64,
    last_maintenance_heartbeat_ms: AtomicU64,
    active_txns: AtomicU64,
    pending_gate_waiters: AtomicU64,
    checkpoint_in_flight: AtomicU64,
    gate_wait_max_us: AtomicU64,
    gate_hold_max_us: AtomicU64,
    last_gate_hold_us: AtomicU64,
    last_checkpoint_duration_us: AtomicU64,
}

pub(crate) fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn update_max(slot: &AtomicU64, val: u64) {
    let mut cur = slot.load(Ordering::Relaxed);
    while val > cur {
        match slot.compare_exchange_weak(cur, val, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

impl LivenessTracker {
    pub(crate) fn new() -> Self {
        let now = now_epoch_ms();
        Self {
            last_commit_epoch_ms: AtomicU64::new(now),
            last_checkpoint_epoch_ms: AtomicU64::new(0),
            last_maintenance_heartbeat_ms: AtomicU64::new(now),
            active_txns: AtomicU64::new(0),
            pending_gate_waiters: AtomicU64::new(0),
            checkpoint_in_flight: AtomicU64::new(0),
            gate_wait_max_us: AtomicU64::new(0),
            gate_hold_max_us: AtomicU64::new(0),
            last_gate_hold_us: AtomicU64::new(0),
            last_checkpoint_duration_us: AtomicU64::new(u64::MAX),
        }
    }

    pub(crate) fn record_checkpoint_duration_us(&self, us: u64) {
        let clamped = us.min(u64::MAX - 1);
        self.last_checkpoint_duration_us
            .store(clamped, Ordering::Relaxed);
    }

    pub(crate) fn last_checkpoint_duration_us(&self) -> Option<u64> {
        let v = self.last_checkpoint_duration_us.load(Ordering::Relaxed);
        if v == u64::MAX {
            None
        } else {
            Some(v)
        }
    }

    pub(crate) fn record_commit(&self) {
        self.last_commit_epoch_ms
            .store(now_epoch_ms(), Ordering::Relaxed);
    }

    pub(crate) fn record_checkpoint(&self) {
        self.last_checkpoint_epoch_ms
            .store(now_epoch_ms(), Ordering::Relaxed);
    }

    pub(crate) fn record_maintenance_heartbeat(&self) {
        self.last_maintenance_heartbeat_ms
            .store(now_epoch_ms(), Ordering::Relaxed);
    }

    pub(crate) fn inc_gate_waiters(&self) {
        self.pending_gate_waiters.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn dec_gate_waiters(&self) {
        self.pending_gate_waiters.fetch_sub(1, Ordering::Relaxed);
    }

    pub(crate) fn set_checkpoint_in_flight(&self, active: bool) {
        self.checkpoint_in_flight
            .store(u64::from(active), Ordering::Relaxed);
    }

    pub(crate) fn record_gate_wait_us(&self, us: u64) {
        update_max(&self.gate_wait_max_us, us);
    }

    pub(crate) fn record_gate_hold_us(&self, us: u64) {
        self.last_gate_hold_us.store(us, Ordering::Relaxed);
        update_max(&self.gate_hold_max_us, us);
    }

    pub(crate) fn snapshot(
        &self,
        cfg: LivenessConfig,
        auto_maintenance: bool,
        active_snapshots: u64,
        maintenance_errors: u64,
    ) -> EngineLivenessSnapshot {
        let now = now_epoch_ms();
        let last_commit = self.last_commit_epoch_ms.load(Ordering::Relaxed);
        let last_ckpt = self.last_checkpoint_epoch_ms.load(Ordering::Relaxed);
        let last_hb = self.last_maintenance_heartbeat_ms.load(Ordering::Relaxed);
        let waiters = self.pending_gate_waiters.load(Ordering::Relaxed);
        let ckpt_active = self.checkpoint_in_flight.load(Ordering::Relaxed) != 0;
        let active_txns = self
            .active_txns
            .load(Ordering::Relaxed)
            .max(active_snapshots);

        let state = if (waiters > 0 || active_txns > 0)
            && now.saturating_sub(last_commit) > cfg.stall_threshold_ms
        {
            LivenessState::ProgressStalled
        } else if auto_maintenance && now.saturating_sub(last_hb) > cfg.maintenance_stall_ms {
            LivenessState::MaintenanceStalled
        } else if ckpt_active {
            LivenessState::MaintenancePause
        } else if waiters > 0 || active_txns > 0 {
            LivenessState::BusyProgressing
        } else {
            LivenessState::HealthyIdle
        };

        EngineLivenessSnapshot {
            state,
            now_epoch_ms: now,
            last_commit_epoch_ms: last_commit,
            last_checkpoint_epoch_ms: last_ckpt,
            last_maintenance_heartbeat_ms: last_hb,
            active_txns,
            pending_gate_waiters: waiters,
            checkpoint_in_flight: ckpt_active,
            gate_wait_max_us: self.gate_wait_max_us.load(Ordering::Relaxed),
            gate_hold_max_us: self.gate_hold_max_us.load(Ordering::Relaxed),
            last_gate_hold_us: self.last_gate_hold_us.load(Ordering::Relaxed),
            maintenance_errors,
        }
    }
}
