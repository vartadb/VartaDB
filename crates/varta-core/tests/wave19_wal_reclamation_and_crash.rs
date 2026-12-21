//! Wave 19 Program B: Concurrent Checkpoint Failpoints & WAL Reclamation Scale Check.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::{DiskConfig, Failpoint};
use varta_types::{RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave19_{name}_{}",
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

#[tokio::test]
async fn b1_concurrent_checkpoint_before_manifest_replace_and_wal_reclaim_metrics() {
    let dir = temp_dir("b1_ckpt_wal_reclaim");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave19Wal#2026!".to_string());

    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), true))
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
            "CREATE TABLE wal_t (_id TEXT PRIMARY KEY, val INT NOT NULL, pad TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        let tx_id = sess.begin_managed().unwrap();
        for i in 0..500i64 {
            sess.query_managed_with_language(
                tx_id,
                &format!(
                    "INSERT INTO wal_t (_id, val, pad) VALUES ('w_{i:04}', {i}, 'payload_0123456789abcdef0123456789abcdef');"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        sess.commit_managed(tx_id).await.unwrap();

        let wal_before = engine.wal_bytes();
        assert!(wal_before > 0);

        // Failpoint BeforeManifestReplace must fail cleanly and leave WAL recoverable.
        engine
            .set_storage_failpoint(Failpoint::BeforeManifestReplace)
            .unwrap();
        assert!(sess.checkpoint().await.is_err());
        engine.set_storage_failpoint(Failpoint::None).unwrap();
        assert_eq!(
            engine.wal_bytes(),
            wal_before,
            "failed checkpoint must not truncate WAL"
        );

        // Now run clean concurrent checkpoint + sequence-bounded WAL reclamation.
        let t0 = Instant::now();
        sess.checkpoint().await.unwrap();
        let reclaim_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let wal_after = engine.wal_bytes();
        assert!(
            wal_after < wal_before,
            "expected reclaimed WAL ({wal_after}) < wal_before ({wal_before})"
        );
        println!(
            "{{\"test\":\"b1_wal_reclaim\",\"wal_before_bytes\":{wal_before},\"wal_after_bytes\":{wal_after},\"reclaim_ms\":{reclaim_ms:.2}}}"
        );

        drop(sess);
        drop(engine);
    }

    // Reopen and verify all 500 committed rows survived.
    let engine2 = Engine::open(disk_cfg(dir.clone(), key, true))
        .await
        .unwrap();
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let sess2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let out = sess2
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM wal_t;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    match out {
        QueryOutput::Rows { chunks, .. } => {
            assert_eq!(chunks[0][0].get("cnt"), Some(&Value::Int(500)));
        }
        other => panic!("unexpected output: {other:?}"),
    }
    drop(sess2);
    drop(engine2);
    let _ = fs::remove_dir_all(&dir);
}
