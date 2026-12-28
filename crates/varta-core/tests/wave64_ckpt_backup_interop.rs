//! Wave 64 Track C (`OD-P3-W64-001`): Interoperability qualification between `ADR-0031` chunked
//! live checkpoints (`VDLC`/`VDLI` v2) and `ADR-0029` chunked streaming backups (`VDBK` v2) under
//! strictly default `DiskConfig::default().max_frame_bytes == 16 MiB`.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use uuid::Uuid;
use varta_core::{restore_backup, DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{AeadCipher, Credentials, EncryptionKey, Permission, SecretString};
use varta_storage::format::{encode_frame, FORMAT_VERSION, MAGIC_CHECKPOINT, MAGIC_MANIFEST};
use varta_storage::{
    peek_live_manifest_version, read_backup_manifest_v2, CheckpointState, DiskConfig, Manifest,
};
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w64_interop_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&p).unwrap();
    p
}

fn default_cfg(dir: PathBuf, key: EncryptionKey) -> EngineConfig {
    let disk_config = DiskConfig {
        encryption_key: Some(key),
        ..DiskConfig::default()
    };
    assert_eq!(disk_config.max_frame_bytes, 16 * 1024 * 1024);
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config,
        },
        durable_security_catalog: true,
        ..EngineConfig::default()
    }
}

fn dir_bytes(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.metadata().ok().map(|m| m.len()))
        .sum()
}

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

fn count_live_chunks_le_16mib(dir: &Path) -> usize {
    let mut n = 0usize;
    for e in fs::read_dir(dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("ckpt_") && name.ends_with(".vdb") && name.contains("_c") {
            let len = e.metadata().unwrap().len();
            assert!(
                len <= 16 * 1024 * 1024,
                "live chunk '{name}' ({len} B) exceeded 16 MiB"
            );
            n += 1;
        }
    }
    n
}

fn clone_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap().flatten() {
        let p = e.path();
        if p.is_file() {
            fs::copy(&p, dst.join(e.file_name())).unwrap();
        }
    }
}

#[tokio::test]
async fn wave64_chunked_live_ckpt_and_streaming_backup_default_16mib_interop() {
    let root = temp_dir("interop");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let rst_dir = root.join("rst");
    let legacy_bak_dir = root.join("legacy_bak");
    let legacy_rst_dir = root.join("legacy_rst");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W64InteropOwner#2026!");
    let reader_pw = SecretString::new("W64InteropReader#2026!");

    let doc_count = 360usize;
    let body = "Z".repeat(56 * 1024); // 360 * 56 KiB ≈ 20.16 MiB (> 16 MiB default cap)

    let (ckpt_seq, expected_cs, bak_seq, req_seq, pre_seq_val) = {
        let engine = Engine::open(default_cfg(src_dir.clone(), src_key.clone()))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        let mut grants = BTreeMap::new();
        grants.insert("payloads".to_string(), BTreeSet::from([Permission::Read]));
        owner.create_user("ro_user", &reader_pw, grants).unwrap();
        owner
            .query_with_language(
                "CREATE TABLE payloads (_id TEXT PRIMARY KEY, grp INT NOT NULL, body TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE INDEX idx_payloads_grp ON payloads (grp);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE seq_w64_int START 500 INCREMENT 1 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let tx0 = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                tx0,
                &format!("INSERT INTO payloads (_id, grp, body) VALUES ('p_0000', 0, '{body}');"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let rseq = owner
            .commit_managed_idempotent(tx0, "w64-interop-g4-0")
            .await
            .unwrap();
        for i in 1..doc_count {
            owner
                .query_with_language(
                    &format!(
                        "INSERT INTO payloads (_id, grp, body) VALUES ('p_{i:04}', {}, '{body}');",
                        i % 10
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        let srow = rows_of(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('seq_w64_int') AS v;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        let pre_v = match srow[0].get("v") {
            Some(Value::Int(v)) => *v,
            other => panic!("expected int, got {other:?}"),
        };
        let expected_cs = engine.metrics().latest_commit_seq;
        let cseq = owner.checkpoint().await.unwrap();
        let bseq = owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(owner);
        engine.shutdown_and_wait().await;
        (cseq, expected_cs, bseq, rseq, pre_v)
    };

    assert_eq!(
        peek_live_manifest_version(&src_dir.join("manifest.vdb")).unwrap(),
        2
    );
    let src_live_chunks = count_live_chunks_le_16mib(&src_dir);
    assert!(src_live_chunks >= 5);

    let bak_manifest = read_backup_manifest_v2(&bak_dir, Some(&AeadCipher::new(&bak_key))).unwrap();
    assert!(bak_manifest.chunks.len() >= 5);
    let src_bytes = dir_bytes(&src_dir);
    let bak_bytes = dir_bytes(&bak_dir);

    // Extra unexpected chunk in backup dir must fail closed.
    let bad_extra_bak = root.join("bak_extra");
    clone_dir(&bak_dir, &bad_extra_bak);
    fs::write(bad_extra_bak.join("backup_chunk_999999.vdb"), b"EXTRA").unwrap();
    assert!(restore_backup(
        &bad_extra_bak,
        root.join("rst_extra"),
        Some(&bak_key),
        Some(&rst_key),
        false
    )
    .is_err());

    // Restore into clean target dir -> MUST emit v2 chunked live checkpoint readable at default 16 MiB
    // and return true logical CommitSeq (never physical checkpoint wal_seq, R-12).
    assert!(ckpt_seq > expected_cs);
    assert_eq!(bak_seq, expected_cs);
    let t_rst = Instant::now();
    let r_seq = restore_backup(&bak_dir, &rst_dir, Some(&bak_key), Some(&rst_key), false).unwrap();
    assert_eq!(r_seq, expected_cs);
    assert_eq!(r_seq, bak_seq);
    assert_eq!(
        peek_live_manifest_version(&rst_dir.join("manifest.vdb")).unwrap(),
        2
    );
    let rst_live_chunks = count_live_chunks_le_16mib(&rst_dir);
    assert!(rst_live_chunks >= 5);
    let rst_bytes = dir_bytes(&rst_dir);

    let reopened = Engine::open(default_cfg(rst_dir.clone(), rst_key.clone()))
        .await
        .unwrap();
    assert_eq!(
        reopened
            .bootstrap_owner("owner", &owner_pw)
            .unwrap_err()
            .code,
        ErrorCode::AlreadyExists
    );
    let owner = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw.clone(),
        })
        .await
        .unwrap();
    let cnt = rows_of(
        owner
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM payloads;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(cnt[0].get("cnt"), Some(&Value::Int(doc_count as i64)));
    let grp0 = rows_of(
        owner
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM payloads WHERE grp = 0;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(
        grp0[0].get("cnt"),
        Some(&Value::Int((doc_count / 10) as i64))
    );
    assert_eq!(
        owner.lookup_request_id("w64-interop-g4-0").unwrap(),
        Some(req_seq)
    );
    let srow2 = rows_of(
        owner
            .query_with_language(
                "SELECT NEXTVAL('seq_w64_int') AS v;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    let post_v = match srow2[0].get("v") {
        Some(Value::Int(v)) => *v,
        other => panic!("expected int, got {other:?}"),
    };
    assert!(post_v > pre_seq_val);
    let ro = reopened
        .authenticate(Credentials {
            username: "ro_user".to_string(),
            password: reader_pw,
        })
        .await
        .unwrap();
    assert!(ro
        .query_with_language(
            "DELETE FROM payloads WHERE _id = 'p_0000';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .is_err());
    let rto_ms = t_rst.elapsed().as_millis();
    drop(ro);
    drop(owner);
    reopened.shutdown_and_wait().await;

    // Legacy v1 single-frame backup restores cleanly into v2 chunked live checkpoint!
    fs::create_dir_all(&legacy_bak_dir).unwrap();
    let legacy_cipher = AeadCipher::new(&bak_key);
    let legacy_state = CheckpointState {
        seq: 3,
        collections: BTreeMap::new(),
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: vec![("legacy-req-3".to_string(), 3)],
        idempotency_fingerprints: Vec::new(),
    };
    let legacy_m = Manifest {
        format_version: FORMAT_VERSION,
        encrypted: true,
        checkpoint_seq: 3,
        checkpoint_file: Some("backup.vdb".to_string()),
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 0,
        checkpoint_chunked: false,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    fs::write(
        legacy_bak_dir.join("backup.vdb"),
        encode_frame(
            MAGIC_CHECKPOINT,
            3,
            &serde_json::to_vec(&legacy_state).unwrap(),
            16 * 1024 * 1024,
            Some(&legacy_cipher),
        )
        .unwrap(),
    )
    .unwrap();
    fs::write(
        legacy_bak_dir.join("manifest.vdb"),
        encode_frame(
            MAGIC_MANIFEST,
            3,
            &serde_json::to_vec(&legacy_m).unwrap(),
            16 * 1024 * 1024,
            Some(&legacy_cipher),
        )
        .unwrap(),
    )
    .unwrap();
    let leg_seq = restore_backup(
        &legacy_bak_dir,
        &legacy_rst_dir,
        Some(&bak_key),
        Some(&rst_key),
        false,
    )
    .unwrap();
    assert_eq!(leg_seq, 3);
    assert_eq!(
        peek_live_manifest_version(&legacy_rst_dir.join("manifest.vdb")).unwrap(),
        2
    );
    let leg_eng = Engine::open(default_cfg(legacy_rst_dir, rst_key))
        .await
        .unwrap();
    leg_eng.shutdown_and_wait().await;

    println!(
        "{{\"kind\":\"wave64_ckpt_backup_interop\",\"ckpt_seq\":{ckpt_seq},\"bak_seq\":{bak_seq},\"src_live_chunks\":{src_live_chunks},\"bak_chunks\":{},\"rst_live_chunks\":{rst_live_chunks},\"src_bytes\":{src_bytes},\"bak_bytes\":{bak_bytes},\"rst_bytes\":{rst_bytes},\"rto_ms\":{rto_ms},\"legacy_v1_upgrade_ok\":true}}",
        bak_manifest.chunks.len()
    );
    let _ = fs::remove_dir_all(&root);
}
