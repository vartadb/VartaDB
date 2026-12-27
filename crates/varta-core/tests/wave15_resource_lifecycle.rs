//! Wave 15 Autonomous Storage Lifecycle, MVCC Reclamation Safety, Resource Governor,
//! and End-to-End Cancellation Tests.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use varta_core::{
    CancelToken, DurabilityMode, Engine, EngineConfig, GovernorConfig, LifecycleConfig,
    PressureLevel, QueryLanguage, ResourceGovernor, ResourcePressureMonitor, WorkloadClass,
};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave15_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

#[tokio::test]
async fn wave15_autonomous_lifecycle_bounds_wal_and_mvcc() {
    let dir = temp_dir("auto_lifecycle");
    let key = EncryptionKey::generate();
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        lifecycle_config: LifecycleConfig {
            auto_maintenance: true,
            checkpoint_wal_bytes_threshold: 4 * 1024,
            maintenance_interval_ms: 40,
            gc_min_interval_ms: 40,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };

    let engine = Engine::open(cfg).await.unwrap();
    let pass = SecretString::new("Wave15Pass#2026!".to_string());
    engine.bootstrap_owner("admin", &pass).unwrap();
    let session = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    session
        .query_with_language(
            "CREATE TABLE items (_id TEXT PRIMARY KEY, counter BIGINT NOT NULL, payload TEXT);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "INSERT INTO items (_id, counter, payload) VALUES ('k1', 0, 'wave15-autonomous-lifecycle-payload');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Perform sustained updates without any manual checkpoint() or gc_versions() calls.
    for i in 1..=80 {
        session
            .query_with_language(
                &format!(
                    "UPDATE items SET counter = {i}, payload = 'wave15-autonomous-lifecycle-payload-{i:04}' WHERE _id = 'k1';"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        if i % 20 == 0 {
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    // Allow final maintenance tick to complete.
    tokio::time::sleep(Duration::from_millis(120)).await;

    let metrics = engine.metrics();
    assert!(
        metrics.checkpoints_completed > 0,
        "expected autonomous checkpoints > 0, got {}",
        metrics.checkpoints_completed
    );
    assert!(
        metrics.gc_runs_completed > 0,
        "expected autonomous gc_runs > 0, got {}",
        metrics.gc_runs_completed
    );
    assert!(
        metrics.gc_versions_reclaimed > 0,
        "expected autonomous gc_versions_reclaimed > 0, got {}",
        metrics.gc_versions_reclaimed
    );
    assert!(
        metrics.wal_bytes < 64 * 1024,
        "expected bounded wal_bytes < 64KiB, got {}",
        metrics.wal_bytes
    );

    let reg_snapshot = engine.metric_registry().snapshot();
    assert!(reg_snapshot.contains_key("varta_checkpoints_completed"));
    assert!(reg_snapshot.contains_key("varta_gc_runs_completed"));
    assert!(reg_snapshot.contains_key("varta_gc_versions_reclaimed"));

    engine.shutdown();
    assert!(engine.metrics().shutting_down);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wave15_mvcc_reclamation_safety_with_active_snapshot() {
    let cfg = EngineConfig {
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    };
    let engine = Engine::open(cfg).await.unwrap();
    let pass = SecretString::new("Wave15Pass#2026!".to_string());
    engine.bootstrap_owner("admin", &pass).unwrap();
    let session = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    session
        .query_with_language(
            "CREATE TABLE ledger (_id TEXT PRIMARY KEY, balance BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "INSERT INTO ledger (_id, balance) VALUES ('acc1', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let pinned_seq = engine.metrics().latest_commit_seq;
    // Pin an active SnapshotIsolation transaction at balance = 100.
    let pin_txn = session.begin_managed().unwrap();
    let pinned_rows = extract_rows(
        session
            .query_managed_with_language(
                pin_txn,
                "SELECT balance FROM ledger WHERE _id = 'acc1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(pinned_rows[0].get("balance"), Some(&Value::Int(100)));

    // Perform 10 updates while the snapshot is pinned.
    for i in 1..=10 {
        session
            .query_with_language(
                &format!(
                    "UPDATE ledger SET balance = {} WHERE _id = 'acc1';",
                    100 + i
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }

    // GC must NOT reclaim the version visible to the active snapshot!
    let _reclaimed_while_pinned = engine.gc_versions().unwrap();
    let still_pinned_rows = extract_rows(
        session
            .query_managed_with_language(
                pin_txn,
                "SELECT balance FROM ledger WHERE _id = 'acc1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(still_pinned_rows[0].get("balance"), Some(&Value::Int(100)));

    let as_of_rows = extract_rows(
        session
            .query_with_language(
                &format!(
                    "SELECT balance FROM ledger AS OF SYSTEM TIME {pinned_seq} WHERE _id = 'acc1';"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(as_of_rows[0].get("balance"), Some(&Value::Int(100)));

    // Release the snapshot pin and verify GC now reclaims the superseded versions.
    session.rollback_managed(pin_txn).unwrap();
    let reclaimed_after_unpin = engine.gc_versions().unwrap();
    assert!(
        reclaimed_after_unpin >= 1,
        "expected GC to reclaim superseded versions after snapshot release, got {reclaimed_after_unpin}"
    );
}

#[tokio::test]
async fn wave15_resource_governor_and_end_to_end_cancellation() {
    // 1. Admission concurrency cap & reserved Admin permits
    let gov = ResourceGovernor::new(GovernorConfig {
        max_concurrent_admissions: 4,
        reserved_admin_permits: 2,
        admission_wait_timeout_ms: 40,
        memory_budget_bytes: 1024,
        elevated_threshold_pct: 70,
        high_threshold_pct: 85,
        critical_threshold_pct: 95,
        hysteresis_pct: 5,
    });

    let p1 = gov.admit(WorkloadClass::Interactive).await.unwrap();
    let p2 = gov.admit(WorkloadClass::Batch).await.unwrap();
    // General pool (2 permits) is now saturated.
    let err = gov.admit(WorkloadClass::Interactive).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::ResourceLimit);

    // Admin workload still succeeds via reserved admin permits!
    let a1 = gov.admit(WorkloadClass::Admin).await.unwrap();
    let a2 = gov.admit(WorkloadClass::Admin).await.unwrap();
    assert_eq!(gov.metrics().active_admissions, 4);

    drop(p1);
    let p3 = gov.admit(WorkloadClass::Interactive).await.unwrap();
    drop((p2, p3, a1, a2));
    assert_eq!(gov.metrics().active_admissions, 0);

    // 2. MemoryBudgetTracker enforcement
    let m1 = gov.try_reserve_memory(600).unwrap();
    let m_err = gov.try_reserve_memory(500).unwrap_err();
    assert_eq!(m_err.code, ErrorCode::ResourceLimit);
    assert_eq!(gov.metrics().memory_rejections, 1);
    drop(m1);
    let m2 = gov.try_reserve_memory(500).unwrap();
    assert_eq!(gov.metrics().memory_used_bytes, 500);
    drop(m2);

    // 3. ResourcePressureMonitor hysteresis
    let mon = ResourcePressureMonitor::new(70, 85, 95, 5);
    assert_eq!(mon.update(69), PressureLevel::Normal);
    assert_eq!(mon.update(70), PressureLevel::Elevated);
    assert_eq!(mon.update(66), PressureLevel::Elevated); // within hysteresis [65, 70)
    assert_eq!(mon.update(64), PressureLevel::Normal);

    assert_eq!(mon.update(85), PressureLevel::High);
    assert_eq!(mon.update(81), PressureLevel::High); // within hysteresis [80, 85)
    assert_eq!(mon.update(79), PressureLevel::Elevated);

    assert_eq!(mon.update(95), PressureLevel::Critical);
    assert_eq!(mon.update(91), PressureLevel::Critical); // within hysteresis [90, 95)
    assert_eq!(mon.update(89), PressureLevel::High);

    // 4. End-to-end CancelToken inside Engine query_managed_inner
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pass = SecretString::new("Wave15Pass#2026!".to_string());
    engine.bootstrap_owner("admin", &pass).unwrap();
    let session = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE TABLE t (_id TEXT PRIMARY KEY, v BIGINT);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let txn_id = session.begin_managed().unwrap();
    let cancel = CancelToken::new();
    cancel.cancel();
    let cancel_err = session
        .query_managed_with_language_version_cancel(
            txn_id,
            "SELECT * FROM t;",
            Params::new(),
            QueryLanguage::Sql,
            None,
            Some(&cancel),
        )
        .await
        .unwrap_err();
    assert_eq!(cancel_err.code, ErrorCode::DeadlineExceeded);
    session.rollback_managed(txn_id).unwrap();
}
