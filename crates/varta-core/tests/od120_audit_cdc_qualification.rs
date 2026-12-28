//! OD-120: Permanent Reliability & Security Qualification Tests for Durable Audit (OD-118)
//! and Bounded Durable CDC (OD-119).
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use varta_core::{
    CdcBackpressurePolicy, CdcConfig, CdcDurabilityMode, CdcStore, DurabilityMode, Engine,
    EngineConfig, QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AuditConfig, AuditDurabilityMode, AuditSyncPolicy, ChainedAuditLog, Credentials, EncryptionKey,
    Permission, SecretString, SecurityConfig,
};
use varta_storage::DiskConfig;
use varta_types::ErrorCode;

fn temp_dir(prefix: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[test]
fn od120_audit_beyond_65536_rotation_tamper_concurrency_and_disk_full() {
    let root = temp_dir("od120_audit_70k");
    let audit_dir = root.join("audit");
    let key = EncryptionKey::from_bytes([0x41; 32]);

    // 1. Append 70,000 entries (> 65,536) across rotated encrypted durable segments
    {
        let log = ChainedAuditLog::open(AuditConfig {
            max_in_memory_entries: 1_024,
            max_in_memory_bytes: 512 * 1024,
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(audit_dir.clone()),
            encryption_key: Some(key.clone()),
            max_segment_bytes: 512 * 1024,
            max_retained_segments: 128,
            sync_policy: AuditSyncPolicy::Buffered,
        })
        .unwrap();

        for i in 1..=70_000u64 {
            log.append(
                "alice",
                "t1",
                "query",
                Some("orders".to_string()),
                "allow",
                format!("req-{i}"),
                "ok",
            )
            .unwrap();
        }
        log.flush().unwrap();

        let stats = log.stats().unwrap();
        assert!(stats.queue_entries <= 1_024);
        assert!(stats.queue_bytes <= 512 * 1024);
        assert_eq!(stats.last_seq, 70_000);
        assert_eq!(stats.durable_written_seq, 70_000);
        assert!(stats.evicted_in_memory_entries >= 68_976);
        assert!(stats.retained_segments >= 2);
        assert!(log.verify_chain().is_ok());
        assert!(log.verify_durable_chain().is_ok());

        // Historical retrieval beyond 65,536
        let hist = log.historical_entries(0, 75_000).unwrap();
        assert_eq!(hist.len(), 70_000);
        assert_eq!(hist[0].seq, 1);
        assert_eq!(hist[69_999].seq, 70_000);

        // Disk-full / writer-failure handling must fail closed (no silent loss)
        log.set_write_failure_for_test(true);
        assert!(log
            .append("alice", "t1", "query", None, "allow", "req-fail", "ok")
            .is_err());
        log.set_write_failure_for_test(false);
    }

    // 2. Restart recovery verifies all 70,000 entries from encrypted segments
    {
        let reopened = ChainedAuditLog::open(AuditConfig {
            max_in_memory_entries: 1_024,
            max_in_memory_bytes: 512 * 1024,
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(audit_dir.clone()),
            encryption_key: Some(key.clone()),
            max_segment_bytes: 512 * 1024,
            max_retained_segments: 128,
            sync_policy: AuditSyncPolicy::Buffered,
        })
        .unwrap();
        assert_eq!(reopened.stats().unwrap().last_seq, 70_000);
        assert!(reopened.verify_durable_chain().is_ok());
    }

    // 3. Tampered segment detection fails closed with Corruption
    let first_seg = std::fs::read_dir(&audit_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("audit_"))
                && p.metadata().map(|m| m.len() > 16).unwrap_or(false)
        })
        .unwrap();
    let mut bytes = std::fs::read(&first_seg).unwrap();
    bytes[10] = if bytes[10] == b'A' { b'B' } else { b'A' };
    std::fs::write(&first_seg, bytes).unwrap();
    let err = ChainedAuditLog::open(AuditConfig {
        durability: AuditDurabilityMode::DurableSegments,
        segment_dir: Some(audit_dir),
        encryption_key: Some(key),
        ..AuditConfig::default()
    })
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Corruption);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn od120_audit_concurrent_writers_and_anchor_continuity() {
    let root = temp_dir("od120_audit_conc");
    let audit_dir = root.join("audit");
    let log = Arc::new(
        ChainedAuditLog::open(AuditConfig {
            max_in_memory_entries: 256,
            max_in_memory_bytes: 256 * 1024,
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(audit_dir),
            encryption_key: None,
            max_segment_bytes: 64 * 1024,
            max_retained_segments: 32,
            sync_policy: AuditSyncPolicy::Buffered,
        })
        .unwrap(),
    );

    let mut threads = Vec::new();
    for t in 0..4 {
        let l = Arc::clone(&log);
        threads.push(thread::spawn(move || {
            for i in 0..500 {
                l.append(
                    format!("u{t}"),
                    "default",
                    "query",
                    None,
                    "allow",
                    format!("r-{t}-{i}"),
                    "ok",
                )
                .unwrap();
            }
        }));
    }
    for th in threads {
        th.join().unwrap();
    }
    assert_eq!(log.stats().unwrap().last_seq, 2_000);
    assert!(log.verify_chain().is_ok());
    assert!(log.verify_durable_chain().is_ok());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn od120_cdc_bounded_offsets_replay_gaps_rollback_backpressure_and_tenant_isolation() {
    let root = temp_dir("od120_cdc_e2e");
    let data_dir = root.join("data");
    let key = EncryptionKey::from_bytes([0x55; 32]);
    let pass = SecretString::new("OwnerPass123!".to_string());

    // 1. Sustained writes beyond memory buffer, rollback exclusion, offsets & replay across restart
    {
        let engine = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: data_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            cdc_config: Some(CdcConfig {
                max_memory_events: 16,
                max_memory_bytes: 32 * 1024,
                durability: CdcDurabilityMode::DurableSegments,
                segment_dir: Some(data_dir.join("cdc")),
                encryption_key: Some(key.clone()),
                max_segment_bytes: 8 * 1024,
                max_retained_segments: 64,
                max_consumer_lag_events: None,
                backpressure: CdcBackpressurePolicy::EvictWithGap,
            }),
            ..EngineConfig::default()
        })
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
            "CREATE TABLE items (id BIGINT PRIMARY KEY, v BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // Rolled-back transaction must NEVER appear in CDC
        let mut rb_tx = sess.begin().await.unwrap();
        rb_tx
            .query_with_language(
                "INSERT INTO items (id, v) VALUES (9999, 0);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        rb_tx.rollback();

        for i in 1..=80i64 {
            sess.query_with_language(
                &format!("INSERT INTO items (id, v) VALUES ({i}, {i});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }

        let stats = engine.cdc_stats().unwrap();
        assert!(
            stats.queue_events <= 16,
            "queue must stay bounded: {stats:?}"
        );
        assert!(stats.evicted_memory_events > 0);

        let all = sess.cdc_since(0, 200).unwrap();
        assert_eq!(all.len(), 80);
        assert!(all.iter().all(|e| e.id != "9999"));
        for w in all.windows(2) {
            assert!(w[0].seq < w[1].seq, "CDC must be commit-ordered");
        }

        // Two consumers commit independent offsets
        let mid_seq = all[39].seq;
        let end_seq = all[79].seq;
        sess.cdc_commit_offset("consumer_a", mid_seq).unwrap();
        sess.cdc_commit_offset("consumer_b", end_seq).unwrap();

        // Tenant isolation: tenant_b user cannot read default-tenant CDC events or consumer_a offset
        let mut grants = std::collections::BTreeMap::new();
        let mut perms = BTreeSet::new();
        perms.insert(Permission::Read);
        grants.insert("items".to_string(), perms);
        sess.create_user("tenant_b_user", &pass, grants).unwrap();
        engine
            .assign_user_tenant_and_roles("tenant_b_user", "tenant_b", BTreeSet::new())
            .unwrap();
        let sess_b = engine
            .authenticate(Credentials {
                username: "tenant_b_user".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        assert!(sess_b.cdc_since(0, 200).unwrap().is_empty());
        assert_eq!(
            sess_b.cdc_get_offset("consumer_a").unwrap_err().code,
            ErrorCode::Forbidden
        );
        // Non-admin cannot read audit log
        assert_eq!(
            sess_b.audit_chain_snapshot(10).unwrap_err().code,
            ErrorCode::Forbidden
        );

        engine.flush_streams().unwrap();
        engine.shutdown();
    }

    // 2. Restart recovery: offsets & durable CDC replay survive restart
    {
        let reopened = Engine::open(EngineConfig {
            durability: DurabilityMode::Disk {
                data_dir: data_dir.clone(),
                disk_config: DiskConfig {
                    encryption_key: Some(key.clone()),
                    ..DiskConfig::default()
                },
            },
            cdc_config: Some(CdcConfig {
                max_memory_events: 16,
                max_memory_bytes: 32 * 1024,
                durability: CdcDurabilityMode::DurableSegments,
                segment_dir: Some(data_dir.join("cdc")),
                encryption_key: Some(key.clone()),
                max_segment_bytes: 8 * 1024,
                max_retained_segments: 64,
                max_consumer_lag_events: None,
                backpressure: CdcBackpressurePolicy::EvictWithGap,
            }),
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        reopened.bootstrap_owner("owner", &pass).unwrap();
        let sess = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        let off_a = sess.cdc_get_offset("consumer_a").unwrap().unwrap();
        let resumed = sess.cdc_poll(off_a, 100).unwrap();
        assert_eq!(resumed.events.len(), 40);
        assert!(resumed.gap_detected.is_none());
        reopened.shutdown();
    }

    // 3. Retention expiration -> explicit gap detection & slow-consumer backpressure
    let root2 = temp_dir("od120_cdc_gap_bp");
    {
        let eng = Engine::open(EngineConfig {
            cdc_config: Some(CdcConfig {
                max_memory_events: 5,
                max_memory_bytes: 8 * 1024,
                durability: CdcDurabilityMode::MemoryBounded,
                max_consumer_lag_events: Some(4),
                backpressure: CdcBackpressurePolicy::ReturnError,
                ..CdcConfig::default()
            }),
            ..EngineConfig::default()
        })
        .await
        .unwrap();
        eng.bootstrap_owner("owner", &pass).unwrap();
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        sess.query_with_language(
            "CREATE TABLE t (id BIGINT PRIMARY KEY);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.cdc_commit_offset("slow_c", 0).unwrap();
        for i in 1..=4i64 {
            sess.query_with_language(
                &format!("INSERT INTO t (id) VALUES ({i});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        // Next write must trigger backpressure ResourceLimit because slow_c lags >= 4
        let bp_err = sess
            .query_with_language(
                "INSERT INTO t (id) VALUES (5);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(bp_err.code, ErrorCode::ResourceLimit);

        // Advance slow_c on each write so lag stays < 4 while pushing past max_memory_events=5 -> explicit gap on poll(0)
        for i in 10..=16i64 {
            let latest = eng.cdc_stats().unwrap().latest_seq;
            sess.cdc_commit_offset("slow_c", latest).unwrap();
            sess.query_with_language(
                &format!("INSERT INTO t (id) VALUES ({i});"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        let poll = sess.cdc_poll(0, 50).unwrap();
        assert!(poll.gap_detected.is_some(), "expected explicit CDC gap");
    }

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&root2);
}

#[tokio::test]
async fn od120_session_expiry_reauth_checkpoint_and_encrypted_reopen_recovery() {
    let root = temp_dir("od120_sess_exp");
    let key = EncryptionKey::from_bytes([0x66; 32]);
    let pass = SecretString::new("OwnerPass#123");

    let cfg = |k: EncryptionKey| EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: root.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(k.clone()),
                ..DiskConfig::default()
            },
        },
        security_config: SecurityConfig {
            token_ttl: Duration::from_secs(60),
            ..SecurityConfig::default()
        },
        audit_config: Some(AuditConfig {
            max_in_memory_entries: 16,
            max_in_memory_bytes: 64 * 1024,
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(root.join("audit")),
            encryption_key: Some(k.clone()),
            max_segment_bytes: 32 * 1024,
            max_retained_segments: 16,
            sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
        }),
        cdc_config: Some(CdcConfig {
            max_memory_events: 16,
            max_memory_bytes: 64 * 1024,
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(root.join("cdc")),
            encryption_key: Some(k),
            max_segment_bytes: 32 * 1024,
            max_retained_segments: 16,
            max_consumer_lag_events: None,
            backpressure: CdcBackpressurePolicy::EvictWithGap,
        }),
        ..EngineConfig::default()
    };

    let expected_latest_cdc: u64;
    {
        let eng = Engine::open(cfg(key.clone())).await.unwrap();
        eng.bootstrap_owner("owner", &pass).unwrap();
        let sess = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        sess.query_with_language(
            "CREATE TABLE t_exp (id BIGINT PRIMARY KEY, v BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        for i in 1..=10i64 {
            sess.query_with_language(
                &format!("INSERT INTO t_exp (id, v) VALUES ({i}, {});", i * 10),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        sess.cdc_commit_offset("exp_consumer", 5).unwrap();
        expected_latest_cdc = eng.cdc_stats().unwrap().latest_seq;
        assert!(expected_latest_cdc >= 10);

        // Advance deterministic auth clock past token_ttl=60s (avoids wall-clock flakiness on CI)
        eng.advance_auth_clock(Duration::from_secs(61)).unwrap();
        let expired_err = sess.checkpoint().await.unwrap_err();
        assert_eq!(expired_err.code, ErrorCode::Unauthenticated);

        // Re-authenticate fresh session and complete authorized checkpoint
        let fresh = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        fresh.checkpoint().await.unwrap();
        eng.flush_streams().unwrap();
        eng.shutdown();
    }

    // Encrypted reopen + logical integrity + durable audit chain + CDC offset/replay recovery
    {
        let reopened = Engine::open(cfg(key)).await.unwrap();
        reopened.bootstrap_owner("owner", &pass).unwrap();
        let sess2 = reopened
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        let res = sess2
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM t_exp;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        match res {
            QueryOutput::Rows { chunks, .. } => {
                let rows: Vec<_> = chunks.into_iter().flatten().collect();
                assert_eq!(rows[0].get("cnt"), Some(&varta_types::Value::Int(10)));
            }
            other => assert!(matches!(other, QueryOutput::Rows { .. }), "expected rows"),
        }
        reopened.verify_durable_audit_chain().unwrap();
        assert_eq!(
            sess2.cdc_get_offset("exp_consumer").unwrap(),
            Some(5),
            "consumer offset must survive encrypted reopen"
        );
        let poll = sess2.cdc_poll(5, 50).unwrap();
        assert!(
            !poll.events.is_empty(),
            "CDC replay after offset 5 must return committed events"
        );
        assert_eq!(
            reopened.cdc_stats().unwrap().latest_seq,
            expected_latest_cdc
        );
        reopened.shutdown();
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn od120_malformed_audit_cdc_segment_and_offset_decoder_fault_injection() {
    let key = EncryptionKey::from_bytes([0x77; 32]);
    let malformed_lines: &[&[u8]] = &[
        b"not-valid-json\n",
        b"deadbeef-not-hex\n",
        b"00112233\n",
        b"{\"seq\":1,\"bad\":true}\n",
        b"\xff\xfe\xfd\x00\n",
    ];

    // 1. Audit segment decoder fault-injection (encrypted & unencrypted)
    for (idx, payload) in malformed_lines.iter().enumerate() {
        let dir = temp_dir(&format!("od120_fuzz_audit_{idx}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("audit_000001.seg"), payload).unwrap();
        let err = ChainedAuditLog::open(AuditConfig {
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(dir.clone()),
            encryption_key: Some(key.clone()),
            ..AuditConfig::default()
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 2. CDC segment decoder fault-injection (encrypted)
    for (idx, payload) in malformed_lines.iter().enumerate() {
        let dir = temp_dir(&format!("od120_fuzz_cdc_{idx}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cdc_000001.seg"), payload).unwrap();
        let err = CdcStore::open(CdcConfig {
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(dir.clone()),
            encryption_key: Some(key.clone()),
            ..CdcConfig::default()
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 3. CDC consumer offsets.json decoder fault-injection
    for (idx, payload) in [b"{truncated".as_slice(), b"[]\n", b"\x00\xff\n"]
        .iter()
        .enumerate()
    {
        let dir = temp_dir(&format!("od120_fuzz_off_{idx}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("offsets.json"), payload).unwrap();
        let err = CdcStore::open(CdcConfig {
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(dir.clone()),
            encryption_key: Some(key.clone()),
            ..CdcConfig::default()
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Corruption);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
