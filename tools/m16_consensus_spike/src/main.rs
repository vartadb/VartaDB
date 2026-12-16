#![forbid(unsafe_code)]

use std::time::Instant;

use m16_consensus_spike::model_checker::{run_exhaustive_model_check, ModelConfig};
use m16_consensus_spike::sim::run_all_fault_injection_scenarios;

fn main() {
    println!("=== M16-A0 Formal Model Checker & 3-Voter Consensus Spike ===");

    let cfg = ModelConfig::default();
    println!(
        "ModelConfig: max_term={} max_log_len={} max_crashes={} max_dups={} max_drops={} max_inflight={} max_states={}",
        cfg.max_term,
        cfg.max_log_len,
        cfg.max_crashes,
        cfg.max_dups,
        cfg.max_drops,
        cfg.max_inflight,
        cfg.max_states
    );

    let t0 = Instant::now();
    let report = run_exhaustive_model_check(&cfg);
    let elapsed_ms = t0.elapsed().as_millis();

    println!(
        "ModelCheckResult: status={} states_explored={} transitions_explored={} max_depth={} elections_observed={} commits_observed={} acks_observed={} crashes_observed={} elapsed_ms={}",
        if report.passed() { "PASS" } else { "FAIL" },
        report.states_explored,
        report.transitions_explored,
        report.max_depth_reached,
        report.elections_observed,
        report.commits_observed,
        report.acks_observed,
        report.crashes_observed,
        elapsed_ms
    );
    if !report.violations.is_empty() {
        for v in &report.violations {
            eprintln!("VIOLATION: {}", v);
        }
        std::process::exit(1);
    }

    println!("\n=== 3-Voter Fault-Injection Simulation Suite ===");
    let scenarios = run_all_fault_injection_scenarios();
    let mut all_ok = true;
    for s in &scenarios {
        println!(
            "[{}] {} -> {}",
            if s.passed { "PASS" } else { "FAIL" },
            s.name,
            s.detail
        );
        if !s.passed {
            all_ok = false;
        }
    }

    if !all_ok {
        std::process::exit(1);
    }
    println!("\nALL_CHECKS_PASSED");
}
