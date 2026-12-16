#![forbid(unsafe_code)]

use m16_consensus_spike::model_checker::{run_exhaustive_model_check, ModelConfig};
use m16_consensus_spike::sim::run_all_fault_injection_scenarios;

#[test]
fn formal_model_checker_verifies_all_safety_invariants() {
    let cfg = ModelConfig::default();
    let report = run_exhaustive_model_check(&cfg);
    assert!(
        report.violations.is_empty(),
        "invariant violations: {:?}",
        report.violations
    );
    assert!(report.states_explored > 100);
    assert!(report.elections_observed > 0);
    assert!(report.commits_observed > 0);
    assert!(report.acks_observed > 0);
    assert!(report.crashes_observed > 0);
}

#[test]
fn three_voter_fault_injection_scenarios_all_pass() {
    let results = run_all_fault_injection_scenarios();
    assert_eq!(results.len(), 8);
    for r in results {
        assert!(r.passed, "scenario {} failed: {}", r.name, r.detail);
    }
}
