//! Wave 23 Track A3/A4: Checkpoint Format Backward Compatibility, Backup/Restore,
//! and Multi-Cycle Durable Idempotency Verification (`W22-A2-FINDING-01`).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use varta_core::{
    restore_backup, DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::{CheckpointState, DiskConfig};
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave23_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, concurrent_checkpoint: bool) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            concurrent_checkpoint,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    }
}

#[test]
fn a3_legacy_checkpoint_json_without_idempotency_markers_deserializes_cleanly() {
    let legacy_json = r#"{
        "seq": 42,
        "collections": {},
        "branches": [],
        "min_retained_seq": 0,
        "rules": []
    }"#;
    let decoded: CheckpointState = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(decoded.seq, 42);
    assert!(
        decoded.idempotency_markers.is_empty(),
        "legacy checkpoint must not fabricate missing idempotency markers"
    );
}

#[tokio::test]
async fn a3_backup_restore_and_multi_cycle_checkpoint_preserve_idempotency_markers() {
    let root = temp_dir("backup_restore_idem");
    let db_dir = root.join("db");
    let backup_dir = root.join("backup");
    let restore_dir = root.join("restored");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave23Idem#2026!".to_string());
    let mut expected_markers: BTreeMap<String, u64> = BTreeMap::new();

    {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        sess.query_with_language(
            "CREATE TABLE idem_t (_id TEXT PRIMARY KEY, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // 4 consecutive cycles: write idempotent txn -> concurrent checkpoint -> reopen check
        for cycle in 1..=4i64 {
            let req_id = format!("req-w23-cycle-{cycle}");
            let tx = sess.begin_managed().unwrap();
            sess.query_managed_with_language(
                tx,
                &format!("INSERT INTO idem_t (_id, val) VALUES ('r_{cycle}', {cycle});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            let cseq = sess.commit_managed_idempotent(tx, &req_id).await.unwrap();
            expected_markers.insert(req_id, cseq);
            sess.checkpoint().await.unwrap();
        }

        // Write one more marker into the post-checkpoint WAL tail
        let tail_req = "req-w23-wal-tail".to_string();
        let tx = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx,
            "INSERT INTO idem_t (_id, val) VALUES ('r_tail', 99);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let tail_cseq = sess.commit_managed_idempotent(tx, &tail_req).await.unwrap();
        expected_markers.insert(tail_req, tail_cseq);

        sess.backup(&backup_dir, Some(key.clone()), false)
            .await
            .unwrap();
        drop(sess);
        drop(engine);
    }

    // Wrong key must fail closed on restore
    let wrong_key = EncryptionKey::from_bytes([0xeeu8; 32]);
    let restore_wrong = restore_backup(
        &backup_dir,
        root.join("restored_wrong"),
        Some(&wrong_key),
        Some(&wrong_key),
        false,
    );
    assert!(restore_wrong.is_err());

    // Valid restore preserves every committed idempotency marker & row
    restore_backup(&backup_dir, &restore_dir, Some(&key), Some(&key), false).unwrap();

    // Check BOTH reopened original DB (checkpoint + WAL tail) and restored backup DB
    for check_dir in [db_dir, restore_dir] {
        let engine = Engine::open(disk_cfg(check_dir, key.clone(), true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        for (req_id, &exp_seq) in &expected_markers {
            assert_eq!(
                engine.lookup_request_id(req_id).unwrap(),
                Some(exp_seq),
                "missing or mismatched idempotency marker for {req_id}"
            );
            // Replay with a conflicting payload MUST fail closed with Conflict for BOTH
            // checkpointed AND un-checkpointed WAL-tail markers (`ADR-0028`, Wave 62 G4 closure).
            let dup_tx = sess.begin_managed().unwrap();
            sess.query_managed_with_language(
                dup_tx,
                "INSERT INTO idem_t (_id, val) VALUES ('should_not_exist', 999);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            let err = sess
                .commit_managed_idempotent(dup_tx, req_id)
                .await
                .unwrap_err();
            assert_eq!(
                err.code,
                ErrorCode::Conflict,
                "conflicting replay for {req_id} must strictly return Conflict"
            );
        }

        let out = sess
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM idem_t;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        match out {
            QueryOutput::Rows { chunks, .. } => {
                assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(5)));
            }
            other => panic!("expected Rows, got {other:?}"),
        }

        drop(sess);
        drop(engine);
    }

    // Wrong key on live reopened DB fails closed
    let err = Engine::open(disk_cfg(root.join("db"), wrong_key, true))
        .await
        .unwrap_err();
    assert!(matches!(
        err.code,
        ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
    ));

    let _ = fs::remove_dir_all(&root);
}
