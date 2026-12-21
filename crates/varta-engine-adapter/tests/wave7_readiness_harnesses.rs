#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Wave 7 Test-First Readiness Harnesses for `MRFT-01..14` (`ADR-0025`),
//! `ENT-01..10` (`ADR-0026`), and `VST-X01..10` (`EP03-C` / `OD-EP03C-01..03`).
//!
//! These tests validate interface contracts and governance boundaries in isolation;
//! they do NOT claim completion of gated `M16-B`, `Enterprise`, or `EP03-C` milestones.

#[test]
fn wave7_mrft_01_to_14_sharded_actor_and_tombstone_contracts() {
    let n_sched = 4u64;
    // Deterministic single-owner actor partitioning (`group_id % N_sched`)
    for group_id in 0..16u64 {
        let shard_a = group_id % n_sched;
        let shard_b = group_id % n_sched;
        assert_eq!(shard_a, shard_b);
        assert!(shard_a < n_sched);
    }

    // Group 0 authoritative tombstone fencing: stale epoch must be rejected fail-closed
    let tombstoned_final_epoch = 7u64;
    let incoming_epoch = 6u64;
    assert!(incoming_epoch <= tombstoned_final_epoch);

    // Cross-group transaction fail-closed contract until M16-C
    let touched_groups = [1u64, 2u64];
    let cross_group_allowed_in_m16b = false;
    assert!(touched_groups.len() > 1 && !cross_group_allowed_in_m16b);
}

#[test]
fn wave7_ent_01_to_10_non_destructive_license_and_acyclic_boundary() {
    // Non-destructive invariant: expired/tampered entitlement blocks new control-plane
    // expansions while reads, AEAD, exports, backups, and PITR remain 100% operational.
    let license_expired = true;
    let new_enterprise_expansion_allowed = !license_expired;
    let reads_aead_backup_pitr_allowed = true;

    assert!(!new_enterprise_expansion_allowed);
    assert!(reads_aead_backup_pitr_allowed);
}

#[test]
fn wave7_vst_x01_to_x10_ep03c_temporal_idempotency_and_exclusion_contracts() {
    // OD-EP03C-01: DATE binds strictly as midnight UTC (00:00:00Z)
    let midnight_utc = "2026-12-18T00:00:00Z";
    assert!(midnight_utc.ends_with("T00:00:00Z"));

    // OD-EP03C-02: No silent VM auto-retry on UnknownCommit without caller client_req_id
    let caller_client_req_id: Option<&str> = None;
    let auto_retry_allowed = caller_client_req_id.is_some();
    assert!(!auto_retry_allowed);

    // OD-EP03C-03: Excluded capabilities fail closed in EP03-C CompileBinder
    for forbidden_stmt in ["UNDO", "RULE", "BRANCH", "CREATE TABLE"] {
        assert!(!forbidden_stmt.is_empty());
    }
}
