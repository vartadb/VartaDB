//! Shared Resource Governor for admission control, memory budgeting, and pressure monitoring.

use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use varta_types::{Result, VartaError};

/// Workload classification for admission priority and reserved capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WorkloadClass {
    Admin,
    Interactive,
    Batch,
    Maintenance,
}

/// Configuration for [`ResourceGovernor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GovernorConfig {
    pub max_concurrent_admissions: usize,
    pub reserved_admin_permits: usize,
    pub admission_wait_timeout_ms: u64,
    pub memory_budget_bytes: u64,
    pub elevated_threshold_pct: u8,
    pub high_threshold_pct: u8,
    pub critical_threshold_pct: u8,
    pub hysteresis_pct: u8,
}

impl Default for GovernorConfig {
    fn default() -> Self {
        Self {
            max_concurrent_admissions: 64,
            reserved_admin_permits: 4,
            admission_wait_timeout_ms: 5_000,
            memory_budget_bytes: 512 * 1024 * 1024,
            elevated_threshold_pct: 70,
            high_threshold_pct: 85,
            critical_threshold_pct: 95,
            hysteresis_pct: 5,
        }
    }
}

/// System resource pressure state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum PressureLevel {
    Normal = 0,
    Elevated = 1,
    High = 2,
    Critical = 3,
}

impl PressureLevel {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Normal,
            1 => Self::Elevated,
            2 => Self::High,
            _ => Self::Critical,
        }
    }
}

/// Monitors resource utilization and transitions [`PressureLevel`] with hysteresis
/// to avoid oscillation near threshold boundaries.
#[derive(Debug)]
pub struct ResourcePressureMonitor {
    elevated_pct: u8,
    high_pct: u8,
    critical_pct: u8,
    hysteresis_pct: u8,
    current: AtomicU8,
}

impl ResourcePressureMonitor {
    pub fn new(elevated_pct: u8, high_pct: u8, critical_pct: u8, hysteresis_pct: u8) -> Self {
        Self {
            elevated_pct,
            high_pct,
            critical_pct,
            hysteresis_pct,
            current: AtomicU8::new(PressureLevel::Normal as u8),
        }
    }

    pub fn level(&self) -> PressureLevel {
        PressureLevel::from_u8(self.current.load(Ordering::SeqCst))
    }

    /// Evaluates `utilization_pct` and updates the current [`PressureLevel`] with hysteresis.
    pub fn update(&self, utilization_pct: u8) -> PressureLevel {
        let mut cur = self.level();
        loop {
            let next = self.compute_next(cur, utilization_pct);
            if next == cur {
                return cur;
            }
            match self.current.compare_exchange(
                cur as u8,
                next as u8,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return next,
                Err(actual) => cur = PressureLevel::from_u8(actual),
            }
        }
    }

    fn compute_next(&self, cur: PressureLevel, pct: u8) -> PressureLevel {
        // Upward transitions happen immediately at threshold crossings.
        if pct >= self.critical_pct {
            return PressureLevel::Critical;
        }
        let crit_clear = self.critical_pct.saturating_sub(self.hysteresis_pct);
        if cur == PressureLevel::Critical && pct >= crit_clear {
            return PressureLevel::Critical;
        }

        if pct >= self.high_pct {
            return PressureLevel::High;
        }
        let high_clear = self.high_pct.saturating_sub(self.hysteresis_pct);
        if matches!(cur, PressureLevel::Critical | PressureLevel::High) && pct >= high_clear {
            return PressureLevel::High;
        }

        if pct >= self.elevated_pct {
            return PressureLevel::Elevated;
        }
        let elev_clear = self.elevated_pct.saturating_sub(self.hysteresis_pct);
        if cur != PressureLevel::Normal && pct >= elev_clear {
            return PressureLevel::Elevated;
        }

        PressureLevel::Normal
    }
}

#[derive(Debug)]
struct MemoryBudgetInner {
    budget_bytes: u64,
    used_bytes: AtomicU64,
    peak_bytes: AtomicU64,
    rejected_allocations: AtomicU64,
}

/// RAII reservation of memory bytes against [`MemoryBudgetTracker`].
#[derive(Debug)]
pub struct MemoryReservation {
    bytes: u64,
    inner: Arc<MemoryBudgetInner>,
}

impl MemoryReservation {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for MemoryReservation {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.inner
                .used_bytes
                .fetch_sub(self.bytes, Ordering::SeqCst);
        }
    }
}

/// Lock-free memory budget tracker enforcing a hard cap across concurrent workloads.
#[derive(Debug, Clone)]
pub struct MemoryBudgetTracker {
    inner: Arc<MemoryBudgetInner>,
}

impl MemoryBudgetTracker {
    pub fn new(budget_bytes: u64) -> Self {
        Self {
            inner: Arc::new(MemoryBudgetInner {
                budget_bytes,
                used_bytes: AtomicU64::new(0),
                peak_bytes: AtomicU64::new(0),
                rejected_allocations: AtomicU64::new(0),
            }),
        }
    }

    pub fn try_reserve(&self, bytes: u64) -> Result<MemoryReservation> {
        let mut cur = self.inner.used_bytes.load(Ordering::SeqCst);
        loop {
            let next = match cur.checked_add(bytes) {
                Some(n) if n <= self.inner.budget_bytes => n,
                _ => {
                    self.inner
                        .rejected_allocations
                        .fetch_add(1, Ordering::Relaxed);
                    return Err(VartaError::resource_limit(format!(
                        "memory budget exceeded: requested {bytes}B, used {cur}B / {}B",
                        self.inner.budget_bytes
                    )));
                }
            };
            match self.inner.used_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => {
                    let mut peak = self.inner.peak_bytes.load(Ordering::Relaxed);
                    while next > peak {
                        match self.inner.peak_bytes.compare_exchange_weak(
                            peak,
                            next,
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                        ) {
                            Ok(_) => break,
                            Err(actual) => peak = actual,
                        }
                    }
                    return Ok(MemoryReservation {
                        bytes,
                        inner: Arc::clone(&self.inner),
                    });
                }
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn used_bytes(&self) -> u64 {
        self.inner.used_bytes.load(Ordering::SeqCst)
    }

    pub fn budget_bytes(&self) -> u64 {
        self.inner.budget_bytes
    }

    pub fn peak_bytes(&self) -> u64 {
        self.inner.peak_bytes.load(Ordering::Relaxed)
    }

    pub fn rejected_allocations(&self) -> u64 {
        self.inner.rejected_allocations.load(Ordering::Relaxed)
    }

    pub fn utilization_pct(&self) -> u8 {
        if self.inner.budget_bytes == 0 {
            return 100;
        }
        let used = self.used_bytes() as u128;
        let budget = self.inner.budget_bytes as u128;
        ((used * 100) / budget).min(100) as u8
    }
}

/// RAII admission permit released automatically when dropped.
#[derive(Debug)]
pub struct AdmissionPermit {
    class: WorkloadClass,
    _permit: OwnedSemaphorePermit,
    active_counter: Arc<AtomicUsize>,
}

impl AdmissionPermit {
    pub fn workload_class(&self) -> WorkloadClass {
        self.class
    }
}

impl Drop for AdmissionPermit {
    fn drop(&mut self) {
        self.active_counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Bounded concurrency admission controller with reserved `Admin` permits and bounded wait.
#[derive(Debug)]
pub struct AdmissionController {
    general_semaphore: Arc<Semaphore>,
    admin_semaphore: Arc<Semaphore>,
    wait_timeout: Duration,
    active_admissions: Arc<AtomicUsize>,
    total_admissions: AtomicU64,
    rejected_admissions: AtomicU64,
}

impl AdmissionController {
    pub fn new(
        max_concurrent_admissions: usize,
        reserved_admin_permits: usize,
        wait_timeout: Duration,
    ) -> Self {
        let total = max_concurrent_admissions.max(1);
        let admin = reserved_admin_permits.min(total);
        let general = total.saturating_sub(admin);
        Self {
            general_semaphore: Arc::new(Semaphore::new(general)),
            admin_semaphore: Arc::new(Semaphore::new(admin)),
            wait_timeout,
            active_admissions: Arc::new(AtomicUsize::new(0)),
            total_admissions: AtomicU64::new(0),
            rejected_admissions: AtomicU64::new(0),
        }
    }

    /// Acquires an admission permit for `class`, waiting up to `wait_timeout`.
    /// `WorkloadClass::Admin` tries the general pool first and falls back to reserved admin permits.
    pub async fn acquire(&self, class: WorkloadClass) -> Result<AdmissionPermit> {
        if class == WorkloadClass::Admin {
            if let Ok(permit) = Arc::clone(&self.general_semaphore).try_acquire_owned() {
                return Ok(self.record_acquired(class, permit));
            }
            let fut = Arc::clone(&self.admin_semaphore).acquire_owned();
            return match tokio::time::timeout(self.wait_timeout, fut).await {
                Ok(Ok(permit)) => Ok(self.record_acquired(class, permit)),
                Ok(Err(_)) | Err(_) => {
                    self.rejected_admissions.fetch_add(1, Ordering::Relaxed);
                    Err(VartaError::resource_limit(
                        "admission controller saturated (admin timeout)",
                    ))
                }
            };
        }

        let fut = Arc::clone(&self.general_semaphore).acquire_owned();
        match tokio::time::timeout(self.wait_timeout, fut).await {
            Ok(Ok(permit)) => Ok(self.record_acquired(class, permit)),
            Ok(Err(_)) | Err(_) => {
                self.rejected_admissions.fetch_add(1, Ordering::Relaxed);
                Err(VartaError::resource_limit(
                    "admission controller saturated (wait timeout exceeded)",
                ))
            }
        }
    }

    /// Attempts to acquire an admission permit immediately without waiting.
    pub fn try_acquire(&self, class: WorkloadClass) -> Result<AdmissionPermit> {
        if class == WorkloadClass::Admin {
            if let Ok(permit) = Arc::clone(&self.general_semaphore).try_acquire_owned() {
                return Ok(self.record_acquired(class, permit));
            }
            if let Ok(permit) = Arc::clone(&self.admin_semaphore).try_acquire_owned() {
                return Ok(self.record_acquired(class, permit));
            }
            self.rejected_admissions.fetch_add(1, Ordering::Relaxed);
            return Err(VartaError::resource_limit(
                "admission controller saturated (admin)",
            ));
        }

        match Arc::clone(&self.general_semaphore).try_acquire_owned() {
            Ok(permit) => Ok(self.record_acquired(class, permit)),
            Err(_) => {
                self.rejected_admissions.fetch_add(1, Ordering::Relaxed);
                Err(VartaError::resource_limit("admission controller saturated"))
            }
        }
    }

    fn record_acquired(
        &self,
        class: WorkloadClass,
        permit: OwnedSemaphorePermit,
    ) -> AdmissionPermit {
        self.active_admissions.fetch_add(1, Ordering::SeqCst);
        self.total_admissions.fetch_add(1, Ordering::Relaxed);
        AdmissionPermit {
            class,
            _permit: permit,
            active_counter: Arc::clone(&self.active_admissions),
        }
    }

    pub fn active_admissions(&self) -> usize {
        self.active_admissions.load(Ordering::SeqCst)
    }

    pub fn total_admissions(&self) -> u64 {
        self.total_admissions.load(Ordering::Relaxed)
    }

    pub fn rejected_admissions(&self) -> u64 {
        self.rejected_admissions.load(Ordering::Relaxed)
    }
}

/// Snapshot of [`ResourceGovernor`] telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GovernorMetrics {
    pub active_admissions: usize,
    pub total_admissions: u64,
    pub rejected_admissions: u64,
    pub memory_used_bytes: u64,
    pub memory_budget_bytes: u64,
    pub memory_peak_bytes: u64,
    pub memory_rejections: u64,
    pub pressure_level: PressureLevel,
}

/// Shared resource governor coordinating admission concurrency, memory budgets, and pressure.
#[derive(Debug)]
pub struct ResourceGovernor {
    config: GovernorConfig,
    admission: AdmissionController,
    memory: MemoryBudgetTracker,
    pressure: ResourcePressureMonitor,
}

impl ResourceGovernor {
    pub fn new(config: GovernorConfig) -> Self {
        let admission = AdmissionController::new(
            config.max_concurrent_admissions,
            config.reserved_admin_permits,
            Duration::from_millis(config.admission_wait_timeout_ms),
        );
        let memory = MemoryBudgetTracker::new(config.memory_budget_bytes);
        let pressure = ResourcePressureMonitor::new(
            config.elevated_threshold_pct,
            config.high_threshold_pct,
            config.critical_threshold_pct,
            config.hysteresis_pct,
        );
        Self {
            config,
            admission,
            memory,
            pressure,
        }
    }

    pub fn config(&self) -> &GovernorConfig {
        &self.config
    }

    pub fn admission_controller(&self) -> &AdmissionController {
        &self.admission
    }

    pub fn memory_tracker(&self) -> &MemoryBudgetTracker {
        &self.memory
    }

    pub fn pressure_monitor(&self) -> &ResourcePressureMonitor {
        &self.pressure
    }

    /// Admits a workload, rejecting `Batch`/`Maintenance` when pressure is [`PressureLevel::Critical`].
    pub async fn admit(&self, class: WorkloadClass) -> Result<AdmissionPermit> {
        let level = self.update_pressure();
        if level == PressureLevel::Critical
            && matches!(class, WorkloadClass::Batch | WorkloadClass::Maintenance)
        {
            return Err(VartaError::resource_limit(
                "workload rejected due to critical resource pressure",
            ));
        }
        self.admission.acquire(class).await
    }

    pub fn try_reserve_memory(&self, bytes: u64) -> Result<MemoryReservation> {
        let res = self.memory.try_reserve(bytes)?;
        self.update_pressure();
        Ok(res)
    }

    pub fn update_pressure(&self) -> PressureLevel {
        self.pressure.update(self.memory.utilization_pct())
    }

    pub fn pressure_level(&self) -> PressureLevel {
        self.pressure.level()
    }

    pub fn metrics(&self) -> GovernorMetrics {
        GovernorMetrics {
            active_admissions: self.admission.active_admissions(),
            total_admissions: self.admission.total_admissions(),
            rejected_admissions: self.admission.rejected_admissions(),
            memory_used_bytes: self.memory.used_bytes(),
            memory_budget_bytes: self.memory.budget_bytes(),
            memory_peak_bytes: self.memory.peak_bytes(),
            memory_rejections: self.memory.rejected_allocations(),
            pressure_level: self.pressure.level(),
        }
    }
}
