#![forbid(unsafe_code)]

//! Bounded Hybrid Logical Clock (HLC) foundation per ADR-0023 §2 D4 (`A03`).

use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// A Hybrid Logical Clock timestamp `(physical_ns, logical)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct HlcTimestamp {
    /// Physical component in nanoseconds since Unix epoch.
    pub physical_ns: u64,
    /// Logical tie-breaker counter within the same physical nanosecond.
    pub logical: u32,
}

impl HlcTimestamp {
    /// Validates structural bounds of an external HLC timestamp.
    pub fn validate(&self, max_logical: u32) -> Result<(), HlcError> {
        if self.physical_ns == 0 || self.physical_ns == u64::MAX {
            return Err(HlcError::InvalidTimestamp(format!(
                "invalid physical_ns: {}",
                self.physical_ns
            )));
        }
        if self.logical > max_logical {
            return Err(HlcError::InvalidTimestamp(format!(
                "logical {} exceeds max_logical {}",
                self.logical, max_logical
            )));
        }
        Ok(())
    }
}

/// Configuration for [`HlcClock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HlcConfig {
    /// Soft clock skew bound in nanoseconds (default: 250 ms).
    pub max_skew_ns: u64,
    /// Hard fail-closed clock skew bound in nanoseconds (default: 500 ms).
    pub hard_max_skew_ns: u64,
    /// Maximum logical counter value before failing closed (default: 65,535).
    pub max_logical: u32,
}

impl Default for HlcConfig {
    fn default() -> Self {
        Self {
            max_skew_ns: 250_000_000,
            hard_max_skew_ns: 500_000_000,
            max_logical: 65_535,
        }
    }
}

/// Errors returned by [`HlcClock`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HlcError {
    /// Remote or persisted timestamp exceeds `hard_max_skew_ns` ahead of local physical clock.
    #[error("excessive clock skew: offset {skew_ns} ns exceeds hard bound {hard_max_skew_ns} ns")]
    ExcessiveClockSkew {
        /// Observed skew in nanoseconds.
        skew_ns: u64,
        /// Configured hard skew limit in nanoseconds.
        hard_max_skew_ns: u64,
    },

    /// Logical counter reached `max_logical` and cannot advance without violating monotonicity.
    #[error("hlc logical counter overflow at max_logical={max_logical}")]
    LogicalOverflow {
        /// Configured maximum logical value.
        max_logical: u32,
    },

    /// Timestamp failed structural validation.
    #[error("invalid hlc timestamp: {0}")]
    InvalidTimestamp(String),

    /// Durable persistence or recovery error.
    #[error("hlc persistence error: {0}")]
    Persistence(String),

    /// Internal lock poisoned.
    #[error("hlc internal lock poisoned")]
    LockPoisoned,
}

/// Physical wall-clock source for [`HlcClock`].
pub trait PhysicalClock: std::fmt::Debug + Send + Sync {
    /// Returns current physical time in nanoseconds since Unix epoch.
    fn now_ns(&self) -> Result<u64, HlcError>;
}

/// Default OS [`SystemTime`] physical clock source.
#[derive(Debug, Default)]
pub struct SystemPhysicalClock;

impl PhysicalClock for SystemPhysicalClock {
    fn now_ns(&self) -> Result<u64, HlcError> {
        let dur = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| HlcError::InvalidTimestamp(format!("system time before epoch: {e}")))?;
        u64::try_from(dur.as_nanos())
            .map_err(|_| HlcError::InvalidTimestamp("system time nanoseconds overflow u64".into()))
    }
}

/// Thread-safe bounded Hybrid Logical Clock.
#[derive(Debug, Clone)]
pub struct HlcClock {
    config: HlcConfig,
    source: Arc<dyn PhysicalClock>,
    last: Arc<Mutex<HlcTimestamp>>,
}

impl HlcClock {
    /// Creates a new [`HlcClock`] backed by [`SystemPhysicalClock`].
    pub fn new(config: HlcConfig) -> Result<Self, HlcError> {
        Self::with_source(config, Arc::new(SystemPhysicalClock))
    }

    /// Creates a new [`HlcClock`] with a custom [`PhysicalClock`] source.
    pub fn with_source(
        config: HlcConfig,
        source: Arc<dyn PhysicalClock>,
    ) -> Result<Self, HlcError> {
        let initial_ns = source.now_ns()?;
        if initial_ns == 0 || initial_ns == u64::MAX {
            return Err(HlcError::InvalidTimestamp(format!(
                "invalid initial physical_ns: {initial_ns}"
            )));
        }
        Ok(Self {
            config,
            source,
            last: Arc::new(Mutex::new(HlcTimestamp {
                physical_ns: initial_ns,
                logical: 0,
            })),
        })
    }

    /// Generates a strictly monotonically increasing [`HlcTimestamp`] for a local event.
    pub fn now(&self) -> Result<HlcTimestamp, HlcError> {
        let phys = self.source.now_ns()?;
        if phys == 0 || phys == u64::MAX {
            return Err(HlcError::InvalidTimestamp(format!(
                "invalid physical_ns from clock source: {phys}"
            )));
        }

        let mut guard = self.last.lock().map_err(|_| HlcError::LockPoisoned)?;
        let prev = *guard;

        let next = if phys > prev.physical_ns {
            HlcTimestamp {
                physical_ns: phys,
                logical: 0,
            }
        } else {
            // Clock stood still or rolled back: preserve monotonicity via logical increment.
            let skew = prev.physical_ns.saturating_sub(phys);
            if skew > self.config.hard_max_skew_ns {
                return Err(HlcError::ExcessiveClockSkew {
                    skew_ns: skew,
                    hard_max_skew_ns: self.config.hard_max_skew_ns,
                });
            }
            if prev.logical >= self.config.max_logical {
                return Err(HlcError::LogicalOverflow {
                    max_logical: self.config.max_logical,
                });
            }
            HlcTimestamp {
                physical_ns: prev.physical_ns,
                logical: prev.logical + 1,
            }
        };

        *guard = next;
        Ok(next)
    }

    /// Updates the local HLC upon receiving a remote [`HlcTimestamp`], enforcing skew bounds.
    pub fn update(&self, remote: HlcTimestamp) -> Result<HlcTimestamp, HlcError> {
        remote.validate(self.config.max_logical)?;
        let phys = self.source.now_ns()?;
        if phys == 0 || phys == u64::MAX {
            return Err(HlcError::InvalidTimestamp(format!(
                "invalid physical_ns from clock source: {phys}"
            )));
        }

        if remote.physical_ns > phys {
            let skew = remote.physical_ns - phys;
            if skew > self.config.hard_max_skew_ns {
                return Err(HlcError::ExcessiveClockSkew {
                    skew_ns: skew,
                    hard_max_skew_ns: self.config.hard_max_skew_ns,
                });
            }
        }

        let mut guard = self.last.lock().map_err(|_| HlcError::LockPoisoned)?;
        let prev = *guard;

        let next = if phys > prev.physical_ns && phys > remote.physical_ns {
            HlcTimestamp {
                physical_ns: phys,
                logical: 0,
            }
        } else if prev.physical_ns == remote.physical_ns {
            let max_l = prev.logical.max(remote.logical);
            if max_l >= self.config.max_logical {
                return Err(HlcError::LogicalOverflow {
                    max_logical: self.config.max_logical,
                });
            }
            HlcTimestamp {
                physical_ns: prev.physical_ns,
                logical: max_l + 1,
            }
        } else if prev.physical_ns > remote.physical_ns {
            if prev.logical >= self.config.max_logical {
                return Err(HlcError::LogicalOverflow {
                    max_logical: self.config.max_logical,
                });
            }
            HlcTimestamp {
                physical_ns: prev.physical_ns,
                logical: prev.logical + 1,
            }
        } else {
            // remote.physical_ns > prev.physical_ns && remote.physical_ns >= phys
            if remote.logical >= self.config.max_logical {
                return Err(HlcError::LogicalOverflow {
                    max_logical: self.config.max_logical,
                });
            }
            HlcTimestamp {
                physical_ns: remote.physical_ns,
                logical: remote.logical + 1,
            }
        };

        *guard = next;
        Ok(next)
    }

    /// Returns the last issued [`HlcTimestamp`] without advancing it.
    pub fn last_timestamp(&self) -> Result<HlcTimestamp, HlcError> {
        let guard = self.last.lock().map_err(|_| HlcError::LockPoisoned)?;
        Ok(*guard)
    }

    /// Durably persists the current HLC state to `path` using atomic temp-file + `fsync`.
    pub fn persist_to(&self, path: &Path) -> Result<(), HlcError> {
        let current = self.last_timestamp()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| HlcError::Persistence(format!("create_dir_all failed: {e}")))?;
        }
        let tmp_path = path.with_extension("hlc.tmp");
        let bytes = serde_json::to_vec(&current)
            .map_err(|e| HlcError::Persistence(format!("serialize hlc failed: {e}")))?;
        {
            let mut f = File::create(&tmp_path)
                .map_err(|e| HlcError::Persistence(format!("create tmp file failed: {e}")))?;
            f.write_all(&bytes)
                .map_err(|e| HlcError::Persistence(format!("write tmp file failed: {e}")))?;
            f.sync_all()
                .map_err(|e| HlcError::Persistence(format!("sync_all tmp file failed: {e}")))?;
        }
        fs::rename(&tmp_path, path)
            .map_err(|e| HlcError::Persistence(format!("rename hlc file failed: {e}")))?;
        if let Some(parent) = path.parent() {
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }

    /// Loads HLC state from `path` (if present) and ensures monotonicity across restarts.
    pub fn load_from(
        path: &Path,
        config: HlcConfig,
        source: Arc<dyn PhysicalClock>,
    ) -> Result<Self, HlcError> {
        let clock = Self::with_source(config, source)?;
        if path.exists() {
            let bytes = fs::read(path)
                .map_err(|e| HlcError::Persistence(format!("read hlc file failed: {e}")))?;
            let persisted: HlcTimestamp = serde_json::from_slice(&bytes)
                .map_err(|e| HlcError::Persistence(format!("decode hlc file failed: {e}")))?;
            persisted.validate(config.max_logical)?;
            // Advance past persisted timestamp, enforcing skew bounds.
            let _ = clock.update(persisted)?;
        }
        Ok(clock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Debug)]
    struct MockClock {
        ns: AtomicU64,
    }

    impl MockClock {
        fn new(initial_ns: u64) -> Arc<Self> {
            Arc::new(Self {
                ns: AtomicU64::new(initial_ns),
            })
        }

        fn set(&self, ns: u64) {
            self.ns.store(ns, Ordering::SeqCst);
        }
    }

    impl PhysicalClock for MockClock {
        fn now_ns(&self) -> Result<u64, HlcError> {
            Ok(self.ns.load(Ordering::SeqCst))
        }
    }

    fn temp_hlc_path(name: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "varta_hlc_test_{}_{}.json",
            name,
            uuid::Uuid::new_v4()
        ));
        p
    }

    #[test]
    fn hlc_1_monotonicity() -> Result<(), HlcError> {
        let phys = MockClock::new(1_000_000_000);
        let clock = HlcClock::with_source(HlcConfig::default(), phys.clone())?;

        let t1 = clock.now()?;
        let t2 = clock.now()?;
        let t3 = clock.now()?;
        assert!(t1 < t2 && t2 < t3);
        assert_eq!(t1.physical_ns, 1_000_000_000);
        assert_eq!(t1.logical, 1);
        assert_eq!(t2.logical, 2);
        assert_eq!(t3.logical, 3);

        phys.set(1_000_000_500);
        let t4 = clock.now()?;
        assert!(t3 < t4);
        assert_eq!(t4.physical_ns, 1_000_000_500);
        assert_eq!(t4.logical, 0);
        Ok(())
    }

    #[test]
    fn hlc_2_clock_rollback_resistance() -> Result<(), HlcError> {
        let phys = MockClock::new(2_000_000_000);
        let clock = HlcClock::with_source(HlcConfig::default(), phys.clone())?;
        let t1 = clock.now()?;

        // OS wall clock rolls back by 100 ms (within 500 ms hard skew bound).
        phys.set(1_900_000_000);
        let t2 = clock.now()?;
        assert!(t2 > t1);
        assert_eq!(t2.physical_ns, 2_000_000_000);
        assert_eq!(t2.logical, t1.logical + 1);
        Ok(())
    }

    #[test]
    fn hlc_3_remote_timestamp_reception() -> Result<(), HlcError> {
        let phys = MockClock::new(3_000_000_000);
        let clock = HlcClock::with_source(HlcConfig::default(), phys)?;
        let local = clock.now()?;

        let remote = HlcTimestamp {
            physical_ns: 3_050_000_000, // +50 ms within skew
            logical: 7,
        };
        let merged = clock.update(remote)?;
        assert!(merged > local);
        assert!(merged > remote);
        assert_eq!(merged.physical_ns, 3_050_000_000);
        assert_eq!(merged.logical, 8);
        Ok(())
    }

    #[test]
    fn hlc_4_excessive_skew_rejection() -> Result<(), HlcError> {
        let phys = MockClock::new(4_000_000_000);
        let clock = HlcClock::with_source(HlcConfig::default(), phys)?;

        let remote_too_far = HlcTimestamp {
            physical_ns: 4_600_000_000, // +600 ms > 500 ms hard bound
            logical: 0,
        };
        let err = clock.update(remote_too_far);
        assert!(matches!(err, Err(HlcError::ExcessiveClockSkew { .. })));
        Ok(())
    }

    #[test]
    fn hlc_5_restart_persistence() -> Result<(), HlcError> {
        let path = temp_hlc_path("restart");
        let phys1 = MockClock::new(5_000_000_000);
        let clock1 = HlcClock::with_source(HlcConfig::default(), phys1)?;
        let before_restart = clock1.now()?;
        clock1.persist_to(&path)?;

        // Simulated restart where OS clock is 100 ms behind persisted HLC.
        let phys2 = MockClock::new(4_900_000_000);
        let clock2 = HlcClock::load_from(&path, HlcConfig::default(), phys2)?;
        let after_restart = clock2.now()?;
        assert!(after_restart > before_restart);
        let _ = fs::remove_file(&path);
        Ok(())
    }

    #[test]
    fn hlc_6_counter_overflow_handling() -> Result<(), HlcError> {
        let cfg = HlcConfig {
            max_skew_ns: 250_000_000,
            hard_max_skew_ns: 500_000_000,
            max_logical: 2,
        };
        let phys = MockClock::new(6_000_000_000);
        let clock = HlcClock::with_source(cfg, phys)?;
        let _ = clock.now()?; // logical 1
        let _ = clock.now()?; // logical 2
        let overflow = clock.now();
        assert_eq!(overflow, Err(HlcError::LogicalOverflow { max_logical: 2 }));
        Ok(())
    }

    #[test]
    fn hlc_7_invalid_timestamp_rejection() -> Result<(), HlcError> {
        let phys = MockClock::new(7_000_000_000);
        let clock = HlcClock::with_source(HlcConfig::default(), phys)?;

        let zero_ts = HlcTimestamp {
            physical_ns: 0,
            logical: 0,
        };
        assert!(matches!(
            clock.update(zero_ts),
            Err(HlcError::InvalidTimestamp(_))
        ));

        let max_ts = HlcTimestamp {
            physical_ns: u64::MAX,
            logical: 0,
        };
        assert!(matches!(
            clock.update(max_ts),
            Err(HlcError::InvalidTimestamp(_))
        ));

        let over_logical = HlcTimestamp {
            physical_ns: 7_000_000_000,
            logical: 99_999,
        };
        assert!(matches!(
            clock.update(over_logical),
            Err(HlcError::InvalidTimestamp(_))
        ));
        Ok(())
    }
}
