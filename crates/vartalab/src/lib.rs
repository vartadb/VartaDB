#![forbid(unsafe_code)]
//! Track J: VartaLab Compatibility Farm.
//!
//! Exercises 9 reproducible synthetic application profiles against the real
//! `varta-core` engine (via `ExperimentalEngineAdapter`) and `varta-cache-proto`.

pub mod profiles;

pub use profiles::{run_all_profiles, run_profile, LabError, ProfileKind, ProfileReport};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn all_nine_vartalab_profiles_pass_oracles_security_txn_and_recovery() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let reports = run_all_profiles(tmp.path(), 2026_1217)
            .await
            .expect("run all 9 profiles");
        assert_eq!(reports.len(), 9);
        for r in &reports {
            assert!(r.oracle_passed, "{:?} oracle failed", r.profile);
            assert!(r.security_passed, "{:?} security failed", r.profile);
            assert!(r.txn_passed, "{:?} txn failed", r.profile);
            assert!(r.recovery_passed, "{:?} recovery failed", r.profile);
            assert!(r.ops_executed > 0, "{:?} executed 0 ops", r.profile);
        }
    }
}
