//! Wave 22 Track A3 (Engine Layer): End-to-End Encrypted WAL Crash Consistency Matrix.
//!
//! Covers all 7 Track A3 scenarios through `varta_core::Engine` against frozen production source:
//! 1. Concurrent commits above checkpoint watermark (`seq > ckpt_seq`) retained & replayed
//! 2. WAL atomic replacement + inode transition during continuous foreground writes
//! 3. Crash before manifest replacement, after manifest replacement (before WAL replacement with
//!    retained `1..=N` where `S < N` + orphan `wal.log.reclaim.tmp`), and after WAL replacement
//!    with torn trailing frame
//! 4. WAL file inode/generation transition verified across concurrent engine checkpoints
//! 5. Disk-full (`Failpoint::DiskFullOnWal`) and fsync failure (`Failpoint::AfterWalWriteBeforeSync`)
//! 6. Snapshot pin & `AS OF SYSTEM TIME` retention across checkpoint, MVCC GC, and encrypted reopen
//! 7. 8 consecutive `(write -> concurrent checkpoint -> retained WAL tail -> crash -> reopen)` cycles

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::{DiskConfig, Failpoint};
use varta_txn::TxnConfig;
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave22_engine_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn engine_disk_cfg(
    dir: PathBuf,
    key: EncryptionKey,
    concurrent_checkpoint: bool,
    temporal_retention_seqs: u64,
) -> EngineConfig {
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
        txn_config: TxnConfig {
            temporal_retention_seqs,
            ..TxnConfig::default()
        },
        ..EngineConfig::default()
    }
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

#[tokio::test]
async fn a3_1_concurrent_commits_above_checkpoint_watermark_retained_and_replayed() {
    let dir = temp_dir("a3_1_above_watermark");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave22A3Pass#2026!".to_string());

    let acked_ids: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(BTreeSet::new()));

    {
        let engine = Arc::new(
            Engine::open(engine_disk_cfg(dir.clone(), key.clone(), true, 16))
                .await
                .unwrap(),
        );
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        sess.query_with_language(
            "CREATE TABLE w22_events (_id TEXT PRIMARY KEY, worker INT NOT NULL, seq_no INT NOT NULL, payload TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE INDEX idx_w22_events_worker ON w22_events (worker);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Seed 400 baseline records so checkpoint snapshot export performs real serialization work outside the gate.
        let seed_tx = sess.begin_managed().unwrap();
        for i in 0..400i64 {
            let id = format!("seed_{i:04}");
            sess.query_managed_with_language(
                seed_tx,
                &format!(
                    "INSERT INTO w22_events (_id, worker, seq_no, payload) VALUES ('{id}', 0, {i}, 'baseline_payload_0123456789abcdef');"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        sess.commit_managed(seed_tx).await.unwrap();
        {
            let mut g = acked_ids.lock().unwrap();
            for i in 0..400i64 {
                g.insert(format!("seed_{i:04}"));
            }
        }

        // Spawn 4 concurrent foreground writers committing while concurrent checkpoints execute.
        let mut handles = Vec::new();
        for w in 1..=4i64 {
            let s = sess.clone();
            let acked = Arc::clone(&acked_ids);
            handles.push(tokio::spawn(async move {
                for i in 0..40i64 {
                    let id = format!("fg_w{w}_{i:03}");
                    let req_id = format!("req_a3_1_w{w}_{i:03}");
                    let tx = s.begin_managed().unwrap();
                    s.query_managed_with_language(
                        tx,
                        &format!(
                            "INSERT INTO w22_events (_id, worker, seq_no, payload) VALUES ('{id}', {w}, {i}, 'concurrent_above_watermark');"
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    s.commit_managed_idempotent(tx, &req_id).await.unwrap();
                    acked.lock().unwrap().insert(id);
                }
            }));
        }

        // Trigger 2 concurrent checkpoints mid-flight while writers are actively committing,
        // leaving remaining foreground commits above the last checkpoint watermark!
        tokio::task::yield_now().await;
        let ckpt1 = sess.checkpoint().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        let ckpt2 = sess.checkpoint().await.unwrap();
        assert!(ckpt2 >= ckpt1);

        for h in handles {
            h.await.unwrap();
        }

        // Ensure at least 5 explicit post-checkpoint commits sit strictly above ckpt2 in wal.log.
        for tail in 0..5i64 {
            let id = format!("explicit_tail_{tail:02}");
            let tx = sess.begin_managed().unwrap();
            sess.query_managed_with_language(
                tx,
                &format!(
                    "INSERT INTO w22_events (_id, worker, seq_no, payload) VALUES ('{id}', 9, {tail}, 'post_ckpt_tail');"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            sess.commit_managed_idempotent(tx, &format!("req_tail_{tail}"))
                .await
                .unwrap();
            acked_ids.lock().unwrap().insert(id);
        }

        let latest_seq = engine.metrics().latest_commit_seq;
        assert!(
            latest_seq > ckpt2,
            "expected commits above checkpoint watermark: latest_seq={latest_seq}, ckpt2={ckpt2}"
        );
        assert!(
            engine.wal_bytes() > 0,
            "retained WAL tail above ckpt2 must be non-empty on disk"
        );
    }

    // Wrong encryption key must fail closed.
    let wrong_err = Engine::open(engine_disk_cfg(
        dir.clone(),
        EncryptionKey::generate(),
        true,
        16,
    ))
    .await
    .unwrap_err();
    assert_eq!(wrong_err.code, ErrorCode::Corruption);

    // Reopen and verify every single acknowledged record (400 seed + 160 foreground + 5 tail = 565) survived.
    let engine2 = Engine::open(engine_disk_cfg(dir.clone(), key, true, 16))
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

    let rows = extract_rows(
        sess2
            .query_with_language(
                "SELECT _id FROM w22_events;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    let recovered_ids: BTreeSet<String> = rows
        .into_iter()
        .map(|r| match r.get("_id") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("unexpected _id: {other:?}"),
        })
        .collect();
    let expected_ids = acked_ids.lock().unwrap().clone();
    assert_eq!(recovered_ids.len(), 565);
    assert_eq!(recovered_ids, expected_ids);

    // Verify secondary index consistency for foreground worker 3 (40 rows).
    let w3_rows = extract_rows(
        sess2
            .query_with_language(
                "SELECT _id FROM w22_events WHERE worker = 3;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(w3_rows.len(), 40);

    drop(sess2);
    drop(engine2);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a3_2_and_a3_4_wal_atomic_replacement_and_inode_transitions_during_foreground_writes() {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    let dir = temp_dir("a3_2_atomic_replace");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave22A32Pass#2026!".to_string());
    let wal_path = dir.join("wal.log");

    let expected_versions: Arc<Mutex<BTreeMap<String, i64>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    #[cfg(unix)]
    let mut observed_inodes = BTreeSet::new();

    {
        let engine = Arc::new(
            Engine::open(engine_disk_cfg(dir.clone(), key.clone(), true, 16))
                .await
                .unwrap(),
        );
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        sess.query_with_language(
            "CREATE TABLE w22_counters (_id TEXT PRIMARY KEY, ver INT NOT NULL, last_req TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Initialize 6 disjoint worker counter rows + insert log table.
        sess.query_with_language(
            "CREATE TABLE w22_tx_log (_id TEXT PRIMARY KEY, worker INT NOT NULL, step INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for w in 0..6usize {
            let cid = format!("cnt_{w}");
            sess.query_with_language(
                &format!(
                    "INSERT INTO w22_counters (_id, ver, last_req) VALUES ('{cid}', 0, 'INIT');"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            expected_versions.lock().unwrap().insert(cid, 0);
        }

        #[cfg(unix)]
        observed_inodes.insert(fs::metadata(&wal_path).unwrap().ino());

        let writers_done = Arc::new(AtomicBool::new(false));
        let mut writer_handles = Vec::new();
        for w in 0..6usize {
            let s = sess.clone();
            let exp = Arc::clone(&expected_versions);
            writer_handles.push(tokio::spawn(async move {
                let cid = format!("cnt_{w}");
                for step in 1..=30i64 {
                    let req_id = format!("w{w}_step_{step:03}");
                    let tx = s.begin_managed().unwrap();
                    s.query_managed_with_language(
                        tx,
                        &format!(
                            "UPDATE w22_counters SET ver = {step}, last_req = '{req_id}' WHERE _id = '{cid}';"
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    s.query_managed_with_language(
                        tx,
                        &format!(
                            "INSERT INTO w22_tx_log (_id, worker, step) VALUES ('{req_id}', {w}, {step});"
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    s.commit_managed_idempotent(tx, &req_id).await.unwrap();
                    exp.lock().unwrap().insert(cid.clone(), step);
                }
            }));
        }

        // Run continuous concurrent checkpoints while the 6 foreground tasks commit!
        let mut ckpt_count = 0usize;
        while !writers_done.load(Ordering::Relaxed) && ckpt_count < 6 {
            let _seq = sess.checkpoint().await.unwrap();
            #[cfg(unix)]
            if let Ok(meta) = fs::metadata(&wal_path) {
                observed_inodes.insert(meta.ino());
            }
            ckpt_count += 1;
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        for h in writer_handles {
            h.await.unwrap();
        }
        writers_done.store(true, Ordering::Relaxed);

        // One more concurrent checkpoint + 3 post-swap commits to prove post-replacement FD works.
        sess.checkpoint().await.unwrap();
        #[cfg(unix)]
        observed_inodes.insert(fs::metadata(&wal_path).unwrap().ino());

        for extra in 31..=33i64 {
            let req_id = format!("w0_step_{extra:03}");
            let tx = sess.begin_managed().unwrap();
            sess.query_managed_with_language(
                tx,
                &format!(
                    "UPDATE w22_counters SET ver = {extra}, last_req = '{req_id}' WHERE _id = 'cnt_0';"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            sess.query_managed_with_language(
                tx,
                &format!(
                    "INSERT INTO w22_tx_log (_id, worker, step) VALUES ('{req_id}', 0, {extra});"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            sess.commit_managed_idempotent(tx, &req_id).await.unwrap();
            expected_versions
                .lock()
                .unwrap()
                .insert("cnt_0".to_string(), extra);
        }
    }

    #[cfg(unix)]
    assert!(
        observed_inodes.len() >= 3,
        "expected multiple WAL inode generations across concurrent checkpoints, got {}",
        observed_inodes.len()
    );

    // Reopen and verify all 6 counters and all 183 tx_log rows match 100%.
    let engine2 = Engine::open(engine_disk_cfg(dir.clone(), key, true, 16))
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

    let cnt_rows = extract_rows(
        sess2
            .query_with_language(
                "SELECT _id, ver FROM w22_counters ORDER BY _id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    let exp_map = expected_versions.lock().unwrap().clone();
    assert_eq!(cnt_rows.len(), 6);
    for r in cnt_rows {
        let id = match r.get("_id") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("bad _id: {other:?}"),
        };
        let ver = match r.get("ver") {
            Some(Value::Int(v)) => *v,
            other => panic!("bad ver: {other:?}"),
        };
        assert_eq!(exp_map.get(&id), Some(&ver), "counter {id} mismatch");
    }

    let log_cnt = extract_rows(
        sess2
            .query_with_language(
                "SELECT COUNT(*) AS c FROM w22_tx_log;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(log_cnt[0].get("c"), Some(&Value::Int(183)));

    drop(sess2);
    drop(engine2);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a3_3_engine_crash_before_and_after_wal_replacement_with_non_empty_tail() {
    let dir = temp_dir("a3_3_engine_crash_replace");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave22A33Pass#2026!".to_string());
    let wal_path = dir.join("wal.log");

    // Step 1: Write rows 1..=8, test Failpoint::BeforeManifestReplace, then checkpoint at S and write S+1..=N.
    let combined_unreclaimed_wal = {
        let engine = Engine::open(engine_disk_cfg(dir.clone(), key.clone(), true, 16))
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
            "CREATE TABLE w22_orders (_id TEXT PRIMARY KEY, amt INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        for i in 1..=8i64 {
            sess.query_with_language(
                &format!(
                    "INSERT INTO w22_orders (_id, amt) VALUES ('ord_{i:02}', {});",
                    i * 10
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }

        let wal_1_to_s = fs::read(&wal_path).unwrap();
        assert!(!wal_1_to_s.is_empty());

        // Crash BEFORE manifest replacement: failpoint leaves old manifest + full WAL intact.
        engine
            .set_storage_failpoint(Failpoint::BeforeManifestReplace)
            .unwrap();
        assert_eq!(
            sess.checkpoint().await.unwrap_err().code,
            ErrorCode::StorageError
        );
        engine.set_storage_failpoint(Failpoint::None).unwrap();
        assert_eq!(fs::read(&wal_path).unwrap(), wal_1_to_s);

        // Now complete checkpoint S (reclaiming 1..=S), then append tail commits S+1..=N (ord_09..ord_12 + update ord_01).
        let _ckpt_s = sess.checkpoint().await.unwrap();
        assert_eq!(fs::metadata(&wal_path).unwrap().len(), 0);

        for i in 9..=12i64 {
            sess.query_with_language(
                &format!(
                    "INSERT INTO w22_orders (_id, amt) VALUES ('ord_{i:02}', {});",
                    i * 10
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        sess.query_with_language(
            "UPDATE w22_orders SET amt = 999 WHERE _id = 'ord_01';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        let tail_s_plus_1_to_n = fs::read(&wal_path).unwrap();
        assert!(!tail_s_plus_1_to_n.is_empty());

        // Concatenating [1..=S] + [S+1..=N] produces the exact on-disk wal.log state right after
        // manifest.vdb was updated to ckpt_S.vdb during concurrent checkpointing BEFORE wal.log replacement!
        let mut full = wal_1_to_s;
        full.extend_from_slice(&tail_s_plus_1_to_n);
        full
    };

    // Simulate crash AFTER manifest.vdb points to ckpt_S.vdb, BEFORE wal.log.reclaim.tmp replaced wal.log.
    fs::write(&wal_path, &combined_unreclaimed_wal).unwrap();
    fs::write(
        dir.join("wal.log.reclaim.tmp"),
        b"ORPHAN_INCOMPLETE_RECLAIM_FILE",
    )
    .unwrap();

    // Reopen must skip 1..=S, replay S+1..=N cleanly (12 rows, ord_01 = 999), and accept commit N+1 (ord_13)!
    {
        let engine2 = Engine::open(engine_disk_cfg(dir.clone(), key.clone(), true, 16))
            .await
            .unwrap();
        engine2.bootstrap_owner("owner", &pass).unwrap();
        let sess2 = engine2
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        let rows = extract_rows(
            sess2
                .query_with_language(
                    "SELECT _id, amt FROM w22_orders ORDER BY _id ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(rows.len(), 12);
        assert_eq!(rows[0].get("amt"), Some(&Value::Int(999)));
        assert_eq!(
            rows[11].get("_id"),
            Some(&Value::String("ord_12".to_string()))
        );

        // Post-recovery commit N+1 (ord_13) + checkpoint + retained tail (ord_14).
        sess2
            .query_with_language(
                "INSERT INTO w22_orders (_id, amt) VALUES ('ord_13', 130);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        sess2.checkpoint().await.unwrap();
        sess2
            .query_with_language(
                "INSERT INTO w22_orders (_id, amt) VALUES ('ord_14', 140);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }

    // Simulate crash AFTER WAL replacement with a torn trailing WAL frame on the replaced wal.log.
    {
        let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
        f.write_all(&[0x56, 0x44, 0x42, 0x57, 1, 0, 1, 0, 99, 0, 0, 0])
            .unwrap();
        f.sync_all().unwrap();
    }

    // Reopen truncates torn frame, recovers all 14 rows, and accepts ord_15!
    {
        let engine3 = Engine::open(engine_disk_cfg(dir.clone(), key, true, 16))
            .await
            .unwrap();
        engine3.bootstrap_owner("owner", &pass).unwrap();
        let sess3 = engine3
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        let cnt = extract_rows(
            sess3
                .query_with_language(
                    "SELECT COUNT(*) AS c FROM w22_orders;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(cnt[0].get("c"), Some(&Value::Int(14)));

        sess3
            .query_with_language(
                "INSERT INTO w22_orders (_id, amt) VALUES ('ord_15', 150);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a3_5_engine_disk_full_and_fsync_failure_preserve_committed_state() {
    let dir = temp_dir("a3_5_faults");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave22A35Pass#2026!".to_string());
    let wal_path = dir.join("wal.log");

    let clean_len_before_unknown = {
        let engine = Engine::open(engine_disk_cfg(dir.clone(), key.clone(), true, 16))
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
            "CREATE TABLE w22_vault (_id TEXT PRIMARY KEY, balance INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for i in 1..=4i64 {
            sess.query_with_language(
                &format!("INSERT INTO w22_vault (_id, balance) VALUES ('v_{i}', 1000);"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }

        // 1. DiskFullOnWal -> StorageError, does NOT corrupt or disable future writes once cleared.
        engine
            .set_storage_failpoint(Failpoint::DiskFullOnWal)
            .unwrap();
        let enospc = sess
            .query_with_language(
                "INSERT INTO w22_vault (_id, balance) VALUES ('v_enospc', 500);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(enospc.code, ErrorCode::StorageError);
        engine.set_storage_failpoint(Failpoint::None).unwrap();

        // Write succeeds after disk-full clears.
        sess.query_with_language(
            "INSERT INTO w22_vault (_id, balance) VALUES ('v_5', 1000);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let clean_len = fs::metadata(&wal_path).unwrap().len();

        // 2. AfterWalWriteBeforeSync -> UnknownCommit, engine fail-closes writes until reopen recovery.
        engine
            .set_storage_failpoint(Failpoint::AfterWalWriteBeforeSync)
            .unwrap();
        let unknown = sess
            .query_with_language(
                "INSERT INTO w22_vault (_id, balance) VALUES ('v_unsynced', 777);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(unknown.code, ErrorCode::UnknownCommit);
        assert!(engine.metrics().write_disabled);

        // Subsequent writes fail closed so engine cannot diverge after an unknown fsync outcome.
        let blocked = sess
            .query_with_language(
                "INSERT INTO w22_vault (_id, balance) VALUES ('v_blocked', 888);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(blocked.code, ErrorCode::StorageError);
        clean_len
    };

    // Simulate torn unsynced frame loss on power loss by truncating 9 bytes off the unsynced tail.
    {
        let cur_len = fs::metadata(&wal_path).unwrap().len();
        assert!(cur_len > clean_len_before_unknown + 9);
        let f = OpenOptions::new().write(true).open(&wal_path).unwrap();
        f.set_len(cur_len - 9).unwrap();
        f.sync_all().unwrap();
    }

    // Reopen truncates torn unsynced frame, recovers exact 5 durable records, and resumes healthy writes!
    let engine2 = Engine::open(engine_disk_cfg(dir.clone(), key, true, 16))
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

    let rows = extract_rows(
        sess2
            .query_with_language(
                "SELECT _id, balance FROM w22_vault ORDER BY _id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows.len(), 5);
    assert!(rows
        .iter()
        .all(|r| r.get("balance") == Some(&Value::Int(1000))));

    sess2
        .query_with_language(
            "INSERT INTO w22_vault (_id, balance) VALUES ('v_6', 2000);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    drop(sess2);
    drop(engine2);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a3_6_snapshot_pin_retention_across_checkpoint_gc_and_encrypted_reopen() {
    let dir = temp_dir("a3_6_snapshot_pin");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave22A36Pass#2026!".to_string());

    let pinned_seq = {
        let engine = Engine::open(engine_disk_cfg(dir.clone(), key.clone(), true, 32))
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
            "CREATE TABLE w22_temporal (_id TEXT PRIMARY KEY, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO w22_temporal (_id, val) VALUES ('k_keep', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "INSERT INTO w22_temporal (_id, val) VALUES ('k_del', 555);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Pin historical MVCC state with both a live transaction snapshot AND a CoW branch pin.
        let mut live_pinned_tx = sess.begin().await.unwrap();
        let pin_branch = sess.create_branch("audit_pin", None).unwrap();
        let snap_seq = pin_branch.base_seq;

        // Advance main with multiple overwrites and a delete.
        sess.query_with_language(
            "UPDATE w22_temporal SET val = 200 WHERE _id = 'k_keep';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "UPDATE w22_temporal SET val = 300 WHERE _id = 'k_keep';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "DELETE FROM w22_temporal WHERE _id = 'k_del';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Run concurrent checkpoint + MVCC GC while pins are active.
        sess.checkpoint().await.unwrap();
        let _ = engine.gc_versions().unwrap();

        // Live MVCC snapshot transaction must still read val = 100 and k_del = 555!
        let live_rows = extract_rows(
            live_pinned_tx
                .query_with_language(
                    "SELECT _id, val FROM w22_temporal ORDER BY _id ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(live_rows.len(), 2);
        assert_eq!(live_rows[0].get("val"), Some(&Value::Int(555)));
        assert_eq!(live_rows[1].get("val"), Some(&Value::Int(100)));
        live_pinned_tx.rollback();

        // AS OF SYSTEM TIME at snap_seq must also still read val = 100 and k_del = 555.
        let as_of_rows = extract_rows(
            sess.query_with_language(
                &format!(
                    "SELECT _id, val FROM w22_temporal AS OF SYSTEM TIME {snap_seq} ORDER BY _id ASC;"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(as_of_rows.len(), 2);
        assert_eq!(as_of_rows[0].get("val"), Some(&Value::Int(555)));
        assert_eq!(as_of_rows[1].get("val"), Some(&Value::Int(100)));

        // Write one more post-checkpoint update on main (val = 400) so WAL replay interacts with retained history.
        sess.query_with_language(
            "UPDATE w22_temporal SET val = 400 WHERE _id = 'k_keep';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        snap_seq
    };

    // Reopen encrypted Engine, run GC, and verify pinned historical versions survived via min_retained_seq!
    let engine2 = Engine::open(engine_disk_cfg(dir.clone(), key, true, 32))
        .await
        .unwrap();
    engine2.bootstrap_owner("owner", &pass).unwrap();
    let _ = engine2.gc_versions().unwrap();
    let sess2 = engine2
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    // Main sees latest post-checkpoint WAL state (k_keep = 400, k_del deleted).
    let main_rows = extract_rows(
        sess2
            .query_with_language(
                "SELECT _id, val FROM w22_temporal ORDER BY _id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(main_rows.len(), 1);
    assert_eq!(main_rows[0].get("val"), Some(&Value::Int(400)));

    // Pinned branch still sees historical k_del = 555 and k_keep = 100 across encrypted reopen!
    let branch_rows = extract_rows(
        sess2
            .query_on_branch(
                "audit_pin",
                "SELECT _id, val FROM w22_temporal ORDER BY _id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(branch_rows.len(), 2);
    assert_eq!(branch_rows[0].get("val"), Some(&Value::Int(555)));
    assert_eq!(branch_rows[1].get("val"), Some(&Value::Int(100)));

    // AS OF SYSTEM TIME {pinned_seq} also reads historical state across encrypted reopen!
    let as_of_reopened = extract_rows(
        sess2
            .query_with_language(
                &format!(
                    "SELECT _id, val FROM w22_temporal AS OF SYSTEM TIME {pinned_seq} ORDER BY _id ASC;"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(as_of_reopened.len(), 2);
    assert_eq!(as_of_reopened[0].get("val"), Some(&Value::Int(555)));
    assert_eq!(as_of_reopened[1].get("val"), Some(&Value::Int(100)));

    drop(sess2);
    drop(engine2);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a3_7_eight_consecutive_checkpoint_tail_crash_recovery_cycles() {
    let dir = temp_dir("a3_7_eight_cycles");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave22A37Pass#2026!".to_string());
    let wal_path = dir.join("wal.log");

    let mut expected_rows: BTreeMap<String, i64> = BTreeMap::new();

    for cycle in 1..=8i64 {
        {
            let engine = Engine::open(engine_disk_cfg(dir.clone(), key.clone(), true, 8))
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

            if cycle == 1 {
                sess.query_with_language(
                    "CREATE TABLE w22_cycles (_id TEXT PRIMARY KEY, cycle_no INT NOT NULL, val INT NOT NULL);",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            } else {
                // Verify every single record from cycles 1..cycle survived crash + reopen!
                let rows = extract_rows(
                    sess.query_with_language(
                        "SELECT _id, val FROM w22_cycles;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                );
                assert_eq!(
                    rows.len(),
                    expected_rows.len(),
                    "row count mismatch entering cycle {cycle}"
                );
                for r in rows {
                    let id = match r.get("_id") {
                        Some(Value::String(s)) => s.clone(),
                        other => panic!("bad _id: {other:?}"),
                    };
                    let val = match r.get("val") {
                        Some(Value::Int(v)) => *v,
                        other => panic!("bad val: {other:?}"),
                    };
                    assert_eq!(
                        expected_rows.get(&id),
                        Some(&val),
                        "corrupted or stale value for {id} in cycle {cycle}"
                    );
                }
            }

            // 1. Pre-checkpoint batch (10 inserts) + mutate previous cycle's tail record.
            let pre_tx = sess.begin_managed().unwrap();
            for j in 0..10i64 {
                let id = format!("c{cycle}_pre_{j:02}");
                let val = cycle * 1_000 + j;
                sess.query_managed_with_language(
                    pre_tx,
                    &format!(
                        "INSERT INTO w22_cycles (_id, cycle_no, val) VALUES ('{id}', {cycle}, {val});"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                expected_rows.insert(id, val);
            }
            if cycle > 1 {
                let prev_tail_id = format!("c{}_tail_00", cycle - 1);
                let new_val = cycle * 10_000 + 77;
                sess.query_managed_with_language(
                    pre_tx,
                    &format!("UPDATE w22_cycles SET val = {new_val} WHERE _id = '{prev_tail_id}';"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                expected_rows.insert(prev_tail_id, new_val);
            }
            sess.commit_managed_idempotent(pre_tx, &format!("c{cycle}_pre_batch"))
                .await
                .unwrap();

            // 2. Concurrent checkpoint.
            let ckpt_seq = sess.checkpoint().await.unwrap();
            assert!(ckpt_seq > 0);

            // 3. Write retained WAL tail after checkpoint (5 inserts + 1 update of pre-checkpoint row).
            for k in 0..5i64 {
                let id = format!("c{cycle}_tail_{k:02}");
                let val = cycle * 2_000 + k;
                let tx = sess.begin_managed().unwrap();
                sess.query_managed_with_language(
                    tx,
                    &format!(
                        "INSERT INTO w22_cycles (_id, cycle_no, val) VALUES ('{id}', {cycle}, {val});"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                sess.commit_managed_idempotent(tx, &format!("c{cycle}_tail_{k}"))
                    .await
                    .unwrap();
                expected_rows.insert(id, val);
            }
            let pre0_id = format!("c{cycle}_pre_00");
            let updated_pre0 = cycle * 9_999;
            sess.query_with_language(
                &format!("UPDATE w22_cycles SET val = {updated_pre0} WHERE _id = '{pre0_id}';"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            expected_rows.insert(pre0_id, updated_pre0);

            assert!(
                engine.wal_bytes() > 0,
                "cycle {cycle} must leave a non-empty retained WAL tail before simulated crash"
            );
        }

        // 4. Simulate torn trailing WAL bytes on odd cycles (1, 3, 5, 7).
        if cycle % 2 == 1 {
            let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
            f.write_all(&[0x56, 0x44, 0x42, 0x57, 1, 0, 1, 0, 0xde, 0xad, 0xbe])
                .unwrap();
            f.sync_all().unwrap();
        }
    }

    // Final verification after cycle 8 crash.
    let engine_final = Engine::open(engine_disk_cfg(dir.clone(), key, true, 8))
        .await
        .unwrap();
    engine_final.bootstrap_owner("owner", &pass).unwrap();
    let sess_final = engine_final
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let rows = extract_rows(
        sess_final
            .query_with_language(
                "SELECT _id, val FROM w22_cycles;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows.len(), 8 * 15);
    for r in rows {
        let id = match r.get("_id") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("bad _id: {other:?}"),
        };
        let val = match r.get("val") {
            Some(Value::Int(v)) => *v,
            other => panic!("bad val: {other:?}"),
        };
        assert_eq!(expected_rows.get(&id), Some(&val));
    }

    drop(sess_final);
    drop(engine_final);
    let _ = fs::remove_dir_all(&dir);
}
