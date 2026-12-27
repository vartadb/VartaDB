//! Wave 64 Addendum-002 (`OD-P3-W64-ADDENDUM-002`): Core-level concurrent commit, interrupted
//! restore, wrong-key security catalog, legacy v1 populated upgrade, tail WAL replay, and
//! transaction-level ACK reconciliation matrix under default `16 MiB` `max_frame_bytes`.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_catalog::CollectionDef;
use varta_core::{
    restore_backup, DurabilityMode, Engine, EngineConfig, QueryLanguage, SECURITY_CATALOG_FILE,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    sha256_hex, AeadCipher, Credentials, EncryptionKey, Permission, SecretString,
};
use varta_storage::format::{encode_frame, FORMAT_VERSION, MAGIC_CHECKPOINT, MAGIC_MANIFEST};
use varta_storage::{
    peek_live_manifest_version, read_backup_manifest_v2, CheckpointCollection, CheckpointState,
    DiskConfig, Manifest,
};
use varta_types::{ErrorCode, Value};

#[derive(Debug, Clone)]
struct AckRecord {
    doc_id: String,
    request_id: String,
    commit_seq: u64,
    body: String,
    digest: String,
}

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w64_core_ack_{label}_{}", Uuid::new_v4()));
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

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

fn clone_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap().flatten() {
        let p = entry.path();
        if p.is_file() {
            fs::copy(&p, dst.join(entry.file_name())).unwrap();
        }
    }
}

fn assert_no_plaintext_needle(dir: &Path, needle: &[u8]) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let bytes = fs::read(&p).unwrap();
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle),
            "plaintext secret needle leaked in '{}'",
            p.display()
        );
    }
}

fn assert_bounded_artifacts(live_dir: &Path, bak_dir: Option<&Path>) {
    let cap = 16 * 1024 * 1024u64;
    for entry in fs::read_dir(live_dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let len = entry.metadata().unwrap().len();
        if name.starts_with("ckpt_") && name.ends_with(".vdb") {
            assert!(
                name.contains("_g"),
                "unexpected legacy single-frame checkpoint '{name}'"
            );
            assert!(
                len <= cap,
                "live artifact '{name}' ({len} B) exceeded 16 MiB"
            );
        }
        if name == "manifest.vdb" {
            assert!(len <= cap, "manifest.vdb ({len} B) exceeded 16 MiB");
        }
        assert!(
            !name.ends_with(".tmp"),
            "unexpected leftover temp artifact '{name}' in live dir"
        );
    }
    if let Some(bd) = bak_dir {
        assert!(!bd.join("backup.vdb").exists(), "legacy backup.vdb emitted");
        for entry in fs::read_dir(bd).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let len = entry.metadata().unwrap().len();
            if name.starts_with("backup_chunk_") && name.ends_with(".vdb") {
                assert!(
                    len <= cap,
                    "backup chunk '{name}' ({len} B) exceeded 16 MiB"
                );
            }
        }
    }
}

async fn load_ledger_map(owner: &varta_core::Session) -> BTreeMap<String, (String, String)> {
    let rows = rows_of(
        owner
            .query_with_language(
                "SELECT _id, body, digest FROM ledger;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    let mut map = BTreeMap::new();
    for r in rows {
        let Some(Value::String(id)) = r.get("_id") else {
            panic!("missing _id");
        };
        let Some(Value::String(body)) = r.get("body") else {
            panic!("missing body");
        };
        let Some(Value::String(digest)) = r.get("digest") else {
            panic!("missing digest");
        };
        map.insert(id.clone(), (body.clone(), digest.clone()));
    }
    map
}

#[tokio::test]
async fn core_concurrent_commits_with_checkpoint_and_backup_ack_reconciliation() {
    let root = temp_dir("conc_ack");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let rst_dir = root.join("rst");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W64CoreAckOwner#2026!");

    let (bak_seq, acked, unacked, replay_seq) = {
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
        owner
            .query_with_language(
                "CREATE TABLE ledger (_id TEXT PRIMARY KEY, writer INT NOT NULL, body TEXT NOT NULL, digest TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE INDEX idx_ledger_writer ON ledger (writer);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        // Dedicated row for UPDATE-based idempotent replay verification (avoids PK clash in query).
        owner
            .query_with_language(
                "INSERT INTO ledger (_id, writer, body, digest) VALUES ('replay_target', 99, 'seed', 'seed');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let rtx = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                rtx,
                "UPDATE ledger SET body = 'canonical_replay_body', digest = 'fixed_digest' WHERE _id = 'replay_target';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let r_seq = owner
            .commit_managed_idempotent(rtx, "ack-replay-target")
            .await
            .unwrap();

        // Seed 8 rows (> 16 KiB total) before spawning writers so multi-chunk backup
        // (`>= 4` chunks at 4 KiB) is deterministic regardless of task scheduling.
        let seed_pad = "S".repeat(2048);
        for s in 0..8usize {
            owner
                .query_with_language(
                    &format!(
                        "INSERT INTO ledger (_id, writer, body, digest) VALUES ('seed_{s:02}', 98, '{seed_pad}', 'seed_{s:02}');"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }

        let mut handles = Vec::new();
        for w in 0..4usize {
            let sess = owner.clone();
            handles.push(tokio::spawn(async move {
                let mut my_acks = Vec::new();
                let mut my_unacks = Vec::new();
                let pad = "P".repeat(2048);
                for i in 0..8usize {
                    let doc_id = format!("w{w}_i{i:02}");
                    let req_id = format!("ack-w{w}-i{i:02}");
                    let body = format!("tx_w{w}_i{i:02}_{pad}");
                    let digest = sha256_hex(body.as_bytes());
                    let tx = sess.begin_managed().unwrap();
                    sess.query_managed_with_language(
                        tx,
                        &format!(
                            "INSERT INTO ledger (_id, writer, body, digest) VALUES ('{doc_id}', {w}, '{body}', '{digest}');"
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                    let cseq = sess.commit_managed_idempotent(tx, &req_id).await.unwrap();
                    my_acks.push(AckRecord {
                        doc_id,
                        request_id: req_id,
                        commit_seq: cseq,
                        body,
                        digest,
                    });
                }

                // Explicit rollback_managed transaction must never appear after recovery.
                let rb_doc = format!("aborted_rb_w{w}");
                let rb_req = format!("unack-rb-w{w}");
                let rb_tx = sess.begin_managed().unwrap();
                sess.query_managed_with_language(
                    rb_tx,
                    &format!(
                        "INSERT INTO ledger (_id, writer, body, digest) VALUES ('{rb_doc}', {w}, 'aborted', 'aborted');"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                sess.rollback_managed(rb_tx).unwrap();
                my_unacks.push((rb_doc, rb_req));

                // Dropped uncommitted managed transaction must never appear after recovery.
                let dr_doc = format!("aborted_drop_w{w}");
                let dr_req = format!("unack-drop-w{w}");
                let dr_tx = sess.begin_managed().unwrap();
                sess.query_managed_with_language(
                    dr_tx,
                    &format!(
                        "INSERT INTO ledger (_id, writer, body, digest) VALUES ('{dr_doc}', {w}, 'dropped', 'dropped');"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                my_unacks.push((dr_doc, dr_req));

                (my_acks, my_unacks)
            }));
        }

        // Run concurrent checkpoint() + chunked backup() while all 4 writers commit.
        let ckpt_sess = owner.clone();
        let ckpt_task = tokio::spawn(async move {
            let _ = ckpt_sess.checkpoint().await.unwrap();
            let _ = ckpt_sess.checkpoint().await.unwrap();
        });
        let b_seq = owner
            .backup_chunked(&bak_dir, Some(bak_key.clone()), false, 4096)
            .await
            .unwrap();
        ckpt_task.await.unwrap();

        let mut all_acks = Vec::new();
        let mut all_unacks = Vec::new();
        for h in handles {
            let (a, u) = h.await.unwrap();
            all_acks.extend(a);
            all_unacks.extend(u);
        }
        // Final checkpoint ensures zero leftover `.tmp` and all 32 commits captured in v2 ckpt.
        let _ = owner.checkpoint().await.unwrap();
        drop(owner);
        engine.shutdown_and_wait().await;
        (b_seq, all_acks, all_unacks, r_seq)
    };

    assert_eq!(
        peek_live_manifest_version(&src_dir.join("manifest.vdb")).unwrap(),
        2
    );
    let bak_m = read_backup_manifest_v2(&bak_dir, Some(&AeadCipher::new(&bak_key))).unwrap();
    assert!(bak_m.chunks.len() >= 4);
    assert_bounded_artifacts(&src_dir, Some(&bak_dir));

    // Reconcile restored backup: exact snapshot boundary at `bak_seq` (no future-commit leak!).
    let r_seq = restore_backup(&bak_dir, &rst_dir, Some(&bak_key), Some(&rst_key), false).unwrap();
    assert_eq!(r_seq, bak_seq);
    assert_eq!(
        peek_live_manifest_version(&rst_dir.join("manifest.vdb")).unwrap(),
        2
    );
    assert_bounded_artifacts(&rst_dir, None);

    {
        let eng = Engine::open(default_cfg(rst_dir, rst_key)).await.unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        let rows = load_ledger_map(&owner).await;
        let mut expected_in_bak = 9usize; // replay_target + 8 seed rows committed before backup
        for ack in &acked {
            if ack.commit_seq <= bak_seq {
                expected_in_bak += 1;
                let (body, digest) = rows.get(&ack.doc_id).unwrap_or_else(|| {
                    panic!(
                        "acked doc '{}' (seq {} <= {bak_seq}) missing in backup",
                        ack.doc_id, ack.commit_seq
                    )
                });
                assert_eq!(body, &ack.body);
                assert_eq!(digest, &ack.digest);
                assert_eq!(sha256_hex(body.as_bytes()), ack.digest);
                assert_eq!(
                    owner.lookup_request_id(&ack.request_id).unwrap(),
                    Some(ack.commit_seq)
                );
            } else {
                assert!(
                    !rows.contains_key(&ack.doc_id),
                    "future doc '{}' (seq {} > bak_seq {bak_seq}) leaked into backup snapshot",
                    ack.doc_id,
                    ack.commit_seq
                );
                assert_eq!(owner.lookup_request_id(&ack.request_id).unwrap(), None);
            }
        }
        assert_eq!(rows.len(), expected_in_bak);
        for (doc_id, req_id) in &unacked {
            assert!(!rows.contains_key(doc_id));
            assert_eq!(owner.lookup_request_id(req_id).unwrap(), None);
        }
        assert_eq!(
            owner.lookup_request_id("ack-replay-target").unwrap(),
            Some(replay_seq)
        );
        // Identical idempotent replay succeeds with prior seq; altered payload fails with Conflict.
        let tx_ok = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                tx_ok,
                "UPDATE ledger SET body = 'canonical_replay_body', digest = 'fixed_digest' WHERE _id = 'replay_target';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert_eq!(
            owner
                .commit_managed_idempotent(tx_ok, "ack-replay-target")
                .await
                .unwrap(),
            replay_seq
        );
        let tx_bad = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                tx_bad,
                "UPDATE ledger SET body = 'tampered_body', digest = 'bad' WHERE _id = 'replay_target';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert_eq!(
            owner
                .commit_managed_idempotent(tx_bad, "ack-replay-target")
                .await
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    // Reconcile reopened live DB: ALL 32 acked commits present, zero unacked commits present.
    {
        let eng = Engine::open(default_cfg(src_dir, src_key)).await.unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw,
            })
            .await
            .unwrap();
        let rows = load_ledger_map(&owner).await;
        assert_eq!(rows.len(), acked.len() + 9);
        for ack in &acked {
            let (body, digest) = rows.get(&ack.doc_id).unwrap();
            assert_eq!(body, &ack.body);
            assert_eq!(digest, &ack.digest);
            assert_eq!(
                owner.lookup_request_id(&ack.request_id).unwrap(),
                Some(ack.commit_seq)
            );
        }
        for (doc_id, req_id) in &unacked {
            assert!(!rows.contains_key(doc_id));
            assert_eq!(owner.lookup_request_id(req_id).unwrap(), None);
        }
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn core_interrupted_restore_wrong_key_sec_catalog_and_legacy_v1_populated() {
    let root = temp_dir("int_restore");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let other_dir = root.join("other_sec");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W64RestoreOwner#2026!");
    let reader_pw = SecretString::new("W64RestoreReader#2026!");
    let needle = "VARTA_SECRET_NEEDLE_987654321";

    {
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
        grants.insert("secrets".to_string(), BTreeSet::from([Permission::Read]));
        owner.create_user("ro", &reader_pw, grants).unwrap();
        owner
            .query_with_language(
                "CREATE TABLE secrets (_id TEXT PRIMARY KEY, val TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        for i in 0..24 {
            owner
                .query_with_language(
                    &format!(
                        "INSERT INTO secrets (_id, val) VALUES ('s_{i:02}', '{needle}_{i:02}_{}');",
                        "X".repeat(512)
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
        }
        owner
            .backup_chunked(&bak_dir, Some(bak_key.clone()), false, 4096)
            .await
            .unwrap();
        drop(owner);
        engine.shutdown_and_wait().await;
    }

    assert_no_plaintext_needle(&src_dir, needle.as_bytes());
    assert_no_plaintext_needle(&bak_dir, needle.as_bytes());

    // Negative 1: pre-populated target dir containing partial temp files rejected intact.
    let d_pre = root.join("target_nonempty");
    fs::create_dir_all(&d_pre).unwrap();
    fs::write(d_pre.join("ckpt_1_g1_c000000.vdb.tmp"), b"KEEP_ME").unwrap();
    fs::write(d_pre.join("manifest.tmp"), b"KEEP_M").unwrap();
    fs::write(d_pre.join("security_catalog.init.tmp"), b"KEEP_S").unwrap();
    assert_eq!(
        restore_backup(&bak_dir, &d_pre, Some(&bak_key), Some(&rst_key), false)
            .unwrap_err()
            .code,
        ErrorCode::AlreadyExists
    );
    assert_eq!(
        fs::read(d_pre.join("ckpt_1_g1_c000000.vdb.tmp")).unwrap(),
        b"KEEP_ME"
    );

    // Negative 2: wrong backup key fails closed with zero target dir created.
    let d_wrong_key = root.join("out_wrong_key");
    assert!(restore_backup(
        &bak_dir,
        &d_wrong_key,
        Some(&wrong_key),
        Some(&rst_key),
        false
    )
    .is_err());
    assert!(!d_wrong_key.exists());

    // Negative 3: missing backup key when encryption required fails closed with zero dir created.
    let d_no_key = root.join("out_no_key");
    assert_eq!(
        restore_backup(&bak_dir, &d_no_key, None, Some(&rst_key), false)
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert!(!d_no_key.exists());

    // Negative 4: corrupted security_catalog.vdb fails BEFORE target dir or manifest.vdb creation.
    let bak_bad_sec = root.join("bak_bad_sec");
    clone_dir(&bak_dir, &bak_bad_sec);
    let sec_path = bak_bad_sec.join(SECURITY_CATALOG_FILE);
    let mut sec_bytes = fs::read(&sec_path).unwrap();
    let mid = sec_bytes.len() / 2;
    sec_bytes[mid] ^= 0x55;
    fs::write(&sec_path, sec_bytes).unwrap();
    let d_bad_sec = root.join("out_bad_sec");
    assert!(restore_backup(
        &bak_bad_sec,
        &d_bad_sec,
        Some(&bak_key),
        Some(&rst_key),
        false
    )
    .is_err());
    assert!(!d_bad_sec.exists());

    // Negative 5: wrong-key security_catalog.vdb fails BEFORE target dir or manifest.vdb creation.
    {
        let other = Engine::open(default_cfg(other_dir.clone(), wrong_key.clone()))
            .await
            .unwrap();
        other.bootstrap_owner("other", &owner_pw).unwrap();
        other.shutdown_and_wait().await;
    }
    let bak_wrong_sec = root.join("bak_wrong_sec");
    clone_dir(&bak_dir, &bak_wrong_sec);
    fs::copy(
        other_dir.join(SECURITY_CATALOG_FILE),
        bak_wrong_sec.join(SECURITY_CATALOG_FILE),
    )
    .unwrap();
    let d_wrong_sec = root.join("out_wrong_sec");
    assert!(restore_backup(
        &bak_wrong_sec,
        &d_wrong_sec,
        Some(&bak_key),
        Some(&rst_key),
        false
    )
    .is_err());
    assert!(!d_wrong_sec.exists());

    // Negative 6: interrupted backup (no manifest.vdb + orphan temps) fails closed.
    let bak_int = root.join("bak_interrupted");
    fs::create_dir_all(&bak_int).unwrap();
    fs::write(bak_int.join("backup_chunk_000000.tmp"), b"PART").unwrap();
    fs::write(bak_int.join("manifest.tmp"), b"PART_M").unwrap();
    let d_int = root.join("out_int");
    assert!(restore_backup(&bak_int, &d_int, Some(&bak_key), Some(&rst_key), false).is_err());
    assert!(!d_int.exists());

    // Negative 7: unsupported backup manifest version (99) fails closed.
    let bak_v99 = root.join("bak_v99");
    fs::create_dir_all(&bak_v99).unwrap();
    let m99 = Manifest {
        format_version: 99,
        encrypted: true,
        checkpoint_seq: 1,
        checkpoint_file: None,
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 0,
        checkpoint_chunked: false,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    fs::write(
        bak_v99.join("manifest.vdb"),
        encode_frame(
            MAGIC_MANIFEST,
            99,
            &serde_json::to_vec(&m99).unwrap(),
            16 * 1024 * 1024,
            Some(&AeadCipher::new(&bak_key)),
        )
        .unwrap(),
    )
    .unwrap();
    // Manually stamp version=99 at header offset 4..6 so peek_manifest_version returns 99.
    let mut raw_m99 = fs::read(bak_v99.join("manifest.vdb")).unwrap();
    raw_m99[4..6].copy_from_slice(&99u16.to_le_bytes());
    fs::write(bak_v99.join("manifest.vdb"), raw_m99).unwrap();
    let d_v99 = root.join("out_v99");
    assert_eq!(
        restore_backup(&bak_v99, &d_v99, Some(&bak_key), Some(&rst_key), false)
            .unwrap_err()
            .code,
        ErrorCode::UnsupportedVersion
    );
    assert!(!d_v99.exists());

    // Positive 8: valid backup with benign orphan `.tmp` files restores cleanly with zero plaintext.
    let bak_tmp_ok = root.join("bak_tmp_ok");
    clone_dir(&bak_dir, &bak_tmp_ok);
    fs::write(bak_tmp_ok.join("backup_chunk_000000.tmp"), b"ORPHAN_TMP").unwrap();
    fs::write(bak_tmp_ok.join("manifest.tmp"), b"ORPHAN_M_TMP").unwrap();
    let rst_ok = root.join("out_ok");
    restore_backup(&bak_tmp_ok, &rst_ok, Some(&bak_key), Some(&rst_key), false).unwrap();
    assert_no_plaintext_needle(&rst_ok, needle.as_bytes());
    {
        let eng = Engine::open(default_cfg(rst_ok, rst_key.clone()))
            .await
            .unwrap();
        let ro = eng
            .authenticate(Credentials {
                username: "ro".to_string(),
                password: reader_pw,
            })
            .await
            .unwrap();
        let rows = rows_of(
            ro.query_with_language(
                "SELECT COUNT(*) AS cnt FROM secrets;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows[0].get("cnt"), Some(&Value::Int(24)));
        drop(ro);
        eng.shutdown_and_wait().await;
    }

    // Legacy v1 single-frame backup WITH populated collection + idempotency fingerprint upgrades to v2.
    let v1_bak = root.join("v1_bak_pop");
    fs::create_dir_all(&v1_bak).unwrap();
    let mut colls = BTreeMap::new();
    let docs: Vec<String> = (0..12)
        .map(|i| format!(r#"{{"_id":"leg_{i:02}","payload":"legacy_{i:02}"}}"#))
        .collect();
    colls.insert(
        "legacy_docs".to_string(),
        CheckpointCollection {
            def: CollectionDef {
                name: "legacy_docs".to_string(),
                schema: None,
                indexes: BTreeMap::new(),
            },
            docs_canonical_json: docs,
            version_history: Vec::new(),
        },
    );
    let legacy_state = CheckpointState {
        seq: 12,
        collections: colls,
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: vec![("leg-req-12".to_string(), 12)],
        idempotency_fingerprints: vec![("leg-req-12".to_string(), "deadbeef".to_string())],
    };
    let v1_cipher = AeadCipher::new(&bak_key);
    let v1_m = Manifest {
        format_version: FORMAT_VERSION,
        encrypted: true,
        checkpoint_seq: 12,
        checkpoint_file: Some("backup.vdb".to_string()),
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 0,
        checkpoint_chunked: false,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    fs::write(
        v1_bak.join("backup.vdb"),
        encode_frame(
            MAGIC_CHECKPOINT,
            12,
            &serde_json::to_vec(&legacy_state).unwrap(),
            16 * 1024 * 1024,
            Some(&v1_cipher),
        )
        .unwrap(),
    )
    .unwrap();
    fs::write(
        v1_bak.join("manifest.vdb"),
        encode_frame(
            MAGIC_MANIFEST,
            12,
            &serde_json::to_vec(&v1_m).unwrap(),
            16 * 1024 * 1024,
            Some(&v1_cipher),
        )
        .unwrap(),
    )
    .unwrap();
    let v1_rst = root.join("v1_rst_pop");
    assert_eq!(
        restore_backup(&v1_bak, &v1_rst, Some(&bak_key), Some(&rst_key), false).unwrap(),
        12
    );
    assert_eq!(
        peek_live_manifest_version(&v1_rst.join("manifest.vdb")).unwrap(),
        2
    );
    let leg_eng = Engine::open(default_cfg(v1_rst, rst_key)).await.unwrap();
    leg_eng.bootstrap_owner("owner", &owner_pw).unwrap();
    let owner = leg_eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw,
        })
        .await
        .unwrap();
    let leg_cnt = rows_of(
        owner
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM legacy_docs;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(leg_cnt[0].get("cnt"), Some(&Value::Int(12)));
    assert_eq!(owner.lookup_request_id("leg-req-12").unwrap(), Some(12));
    drop(owner);
    leg_eng.shutdown_and_wait().await;

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn core_tail_wal_ack_reconciliation_after_v2_checkpoint_and_reopen() {
    let root = temp_dir("tail_wal_ack");
    let db_dir = root.join("db");
    let key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W64TailOwner#2026!");

    let mut acked = Vec::new();
    let mut unacked = Vec::new();
    {
        let eng = Engine::open(default_cfg(db_dir.clone(), key.clone()))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", &owner_pw).unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE ledger (_id TEXT PRIMARY KEY, body TEXT NOT NULL, digest TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        for i in 0..10usize {
            let doc_id = format!("pre_{i:02}");
            let req_id = format!("tail-pre-{i:02}");
            let body = format!("pre_payload_{i:02}");
            let digest = sha256_hex(body.as_bytes());
            let tx = owner.begin_managed().unwrap();
            owner
                .query_managed_with_language(
                    tx,
                    &format!("INSERT INTO ledger (_id, body, digest) VALUES ('{doc_id}', '{body}', '{digest}');"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            let cseq = owner.commit_managed_idempotent(tx, &req_id).await.unwrap();
            acked.push(AckRecord {
                doc_id,
                request_id: req_id,
                commit_seq: cseq,
                body,
                digest,
            });
        }
        owner.checkpoint().await.unwrap();

        // Tail commits strictly on top of v2 chunked checkpoint (no second checkpoint before reopen).
        for i in 0..5usize {
            let doc_id = format!("post_{i:02}");
            let req_id = format!("tail-post-{i:02}");
            let body = format!("post_payload_{i:02}");
            let digest = sha256_hex(body.as_bytes());
            let tx = owner.begin_managed().unwrap();
            owner
                .query_managed_with_language(
                    tx,
                    &format!("INSERT INTO ledger (_id, body, digest) VALUES ('{doc_id}', '{body}', '{digest}');"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
            let cseq = owner.commit_managed_idempotent(tx, &req_id).await.unwrap();
            acked.push(AckRecord {
                doc_id,
                request_id: req_id,
                commit_seq: cseq,
                body,
                digest,
            });
        }
        let rb_tx = owner.begin_managed().unwrap();
        owner
            .query_managed_with_language(
                rb_tx,
                "INSERT INTO ledger (_id, body, digest) VALUES ('post_aborted', 'no', 'no');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner.rollback_managed(rb_tx).unwrap();
        unacked.push(("post_aborted".to_string(), "tail-unack-rb".to_string()));

        drop(owner);
        eng.shutdown_and_wait().await;
    }

    assert_eq!(
        peek_live_manifest_version(&db_dir.join("manifest.vdb")).unwrap(),
        2
    );
    assert!(fs::metadata(db_dir.join("wal.log")).unwrap().len() > 0);

    let eng = Engine::open(default_cfg(db_dir, key)).await.unwrap();
    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: owner_pw,
        })
        .await
        .unwrap();
    let rows = load_ledger_map(&owner).await;
    assert_eq!(rows.len(), acked.len());
    for ack in &acked {
        let (body, digest) = rows.get(&ack.doc_id).unwrap();
        assert_eq!(body, &ack.body);
        assert_eq!(digest, &ack.digest);
        assert_eq!(sha256_hex(body.as_bytes()), ack.digest);
        assert_eq!(
            owner.lookup_request_id(&ack.request_id).unwrap(),
            Some(ack.commit_seq)
        );
    }
    for (doc_id, req_id) in &unacked {
        assert!(!rows.contains_key(doc_id));
        assert_eq!(owner.lookup_request_id(req_id).unwrap(), None);
    }
    let _ = owner.checkpoint().await.unwrap();
    drop(owner);
    eng.shutdown_and_wait().await;

    let _ = fs::remove_dir_all(&root);
}
