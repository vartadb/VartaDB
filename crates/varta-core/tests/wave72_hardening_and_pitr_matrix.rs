//! Wave 72 (`OD-P3-W72-001` Tracks B & D):
//! Comprehensive regression & negative-control suite verifying:
//! 1. `W71-WIN-03`: Manifest mirroring of `security_catalog_version` & `security_catalog_generation`
//!    floor blocks rollback of valid AEAD-sealed catalog, deletion of marker + downgrade to
//!    `VDBSECC1`, deletion of both catalog + marker, and preserves floor across checkpoints.
//! 2. `W71-HYG-01`: Safe sweeping of stale `.security_catalog.vdb.tmp.*` & `security_catalog.init.tmp`
//!    regular files strictly after lock + catalog validation (never follows symlinks).
//! 3. `W71-WIN-02`: `SegmentWriter::finish` succeeds for a bare relative filename (`parent == ""`).
//! 4. Track D symlink parity: `restore_pitr_to_wal_seq` / `restore_pitr_to_commit_seq` reject
//!    symlinked `wal_archive.log` and v1 `backup.vdb`.
//! 5. Track B PITR matrix: interleaved DDL/sequence frames between DML commits across earlier,
//!    middle, and latest `CommitSeq` targets; mixed legacy+new WAL fail-closed; key rotation
//!    `src_key -> bak_key -> rst_key_2` preserving `VDBSECC2`, quotas, and cross-tenant isolation.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_core::{
    restore_pitr_to_commit_seq, restore_pitr_to_wal_seq, DurabilityMode, Engine, EngineConfig,
    LifecycleConfig, QueryLanguage, SECURITY_CATALOG_FILE, SECURITY_CATALOG_INIT_MARKER,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AeadCipher, Credentials, EncryptionKey, Permission, SecretString, TenantQuota,
};
use varta_storage::format::{decode_frame, encode_frame, FrameRead, MAGIC_WAL};
use varta_storage::{
    DiskConfig, DiskJournal, SegmentRecord, SegmentWriteOptions, SegmentWriter, WalEntry,
};
use varta_types::{ErrorCode, Value};

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w72_hard_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&p).unwrap();
    p
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, auto_maintenance: bool) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                max_frame_bytes: 16 * 1024 * 1024,
                ..DiskConfig::default()
            },
        },
        durable_security_catalog: true,
        lifecycle_config: LifecycleConfig {
            auto_maintenance,
            checkpoint_wal_bytes_threshold: 16 * 1024 * 1024,
            ..LifecycleConfig::default()
        },
        exec_limits: varta_query::ExecutionLimits {
            max_result_rows: 500_000,
            ..varta_query::ExecutionLimits::default()
        },
        ..EngineConfig::default()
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

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

#[tokio::test]
async fn w72_manifest_security_floor_blocks_rollback_delete_and_downgrade() {
    let root = temp_dir("sec_floor");
    let live_dir = root.join("live");
    let older_cat = root.join("older_cat.vdb");
    let db_deleted_all = root.join("deleted_all");
    let db_rolled_back = root.join("rolled_back");
    let db_downgraded_v1 = root.join("downgraded_v1");

    let key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W72OwnerFloor#2026!");
    let alice_pw = SecretString::new("W72AliceFloor#2026!");
    let bob_pw = SecretString::new("W72BobFloor#2026!");

    let (gen_before, gen_after);
    {
        let eng = Engine::open(disk_cfg(live_dir.clone(), key.clone(), false))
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
            .create_user("alice", &alice_pw, BTreeMap::new())
            .unwrap();
        fs::copy(live_dir.join(SECURITY_CATALOG_FILE), &older_cat).unwrap();
        gen_before = eng.security_catalog_generation();

        owner.create_user("bob", &bob_pw, BTreeMap::new()).unwrap();
        owner.disable_user("alice").unwrap();
        gen_after = eng.security_catalog_generation();
        assert!(gen_after > gen_before);

        // Checkpoint MUST preserve mirrored security_catalog floor in manifest.vdb.
        owner.checkpoint().await.unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    // Verify manifest floor persisted across checkpoint and refuses lowering.
    {
        let dcfg = DiskConfig {
            encryption_key: Some(key.clone()),
            ..DiskConfig::default()
        };
        let (mut j, _) = DiskJournal::open(&live_dir, &dcfg).unwrap();
        assert_eq!(j.manifest().security_catalog_version, Some(2));
        assert_eq!(j.manifest().security_catalog_generation, Some(gen_after));
        let lower_err = j
            .advance_security_catalog_floor(2, gen_before)
            .expect_err("lowering manifest security floor must fail closed");
        assert_eq!(lower_err.code, ErrorCode::Corruption);
    }

    // Case 1: delete BOTH security_catalog.vdb AND security_catalog.initialized.
    clone_dir(&live_dir, &db_deleted_all);
    fs::remove_file(db_deleted_all.join(SECURITY_CATALOG_FILE)).unwrap();
    fs::remove_file(db_deleted_all.join(SECURITY_CATALOG_INIT_MARKER)).unwrap();
    let err_del = Engine::open(disk_cfg(db_deleted_all, key.clone(), false))
        .await
        .expect_err("deleting both catalog and marker must fail closed via manifest floor");
    assert_eq!(err_del.code, ErrorCode::Corruption);

    // Case 2: roll back valid AEAD-sealed security_catalog.vdb to older generation.
    clone_dir(&live_dir, &db_rolled_back);
    fs::copy(&older_cat, db_rolled_back.join(SECURITY_CATALOG_FILE)).unwrap();
    let err_rb = Engine::open(disk_cfg(db_rolled_back, key.clone(), false))
        .await
        .expect_err("rolled-back valid catalog must fail closed via manifest floor");
    assert_eq!(err_rb.code, ErrorCode::Corruption);

    // Case 3: delete marker AND replace catalog with valid VDBSECC1 file.
    clone_dir(&live_dir, &db_downgraded_v1);
    fs::remove_file(db_downgraded_v1.join(SECURITY_CATALOG_INIT_MARKER)).unwrap();
    let sec_v1 = varta_security::SecurityManager::new(varta_security::SecurityConfig::default());
    sec_v1
        .save_encrypted_catalog(
            &db_downgraded_v1.join(SECURITY_CATALOG_FILE),
            &key,
            gen_after + 10,
        )
        .unwrap();
    let err_v1 = Engine::open(disk_cfg(db_downgraded_v1, key.clone(), false))
        .await
        .expect_err("VDBSECC1 downgrade without marker must fail closed via manifest floor");
    assert_eq!(err_v1.code, ErrorCode::UnsupportedVersion);

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w72_hyg01_sweeps_stale_sec_tmp_files_without_following_symlinks() {
    let root = temp_dir("hyg01");
    let live_dir = root.join("live");
    let sentinel = root.join("outside_sentinel.txt");
    fs::write(&sentinel, "do-not-delete").unwrap();
    let key = EncryptionKey::generate();
    let owner_pw = SecretString::new("W72OwnerHyg#2026!");

    {
        let eng = Engine::open(disk_cfg(live_dir.clone(), key.clone(), false))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", &owner_pw).unwrap();
        eng.shutdown_and_wait().await;
    }

    let stale_1 = live_dir.join(".security_catalog.vdb.tmp.99999.1");
    let stale_2 = live_dir.join("security_catalog.init.tmp");
    let keep_other = live_dir.join("unrelated.tmp");
    fs::write(&stale_1, "torn-bytes").unwrap();
    fs::write(&stale_2, "partial-marker").unwrap();
    fs::write(&keep_other, "preserve-me").unwrap();

    #[cfg(unix)]
    let stale_sym = {
        let p = live_dir.join(".security_catalog.vdb.tmp.symlink");
        std::os::unix::fs::symlink(&sentinel, &p).unwrap();
        p
    };

    let eng = Engine::open(disk_cfg(live_dir.clone(), key, false))
        .await
        .unwrap();
    eng.shutdown_and_wait().await;

    assert!(!stale_1.exists(), "stale catalog tmp must be swept");
    assert!(!stale_2.exists(), "stale marker tmp must be swept");
    assert!(keep_other.exists(), "unrelated tmp must not be touched");
    assert!(sentinel.exists(), "symlink target must never be deleted");
    #[cfg(unix)]
    assert!(
        fs::symlink_metadata(&stale_sym).is_ok(),
        "symlink entry must not be followed/removed by file-only sweep"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn w72_win02_segment_writer_empty_parent_succeeds() {
    // Isolate `current_dir` inside a dedicated child process so parallel `cargo test` threads
    // never race on process-wide working directory state.
    if let Ok(target_root) = std::env::var("VARTA_W72_WIN02_CHILD_DIR") {
        let mut w = SegmentWriter::create("bare_seg.vdb", SegmentWriteOptions::new(1, 0), 16, None)
            .expect("bare relative SegmentWriter::create must succeed");
        w.push(SegmentRecord {
            collection: "t".to_string(),
            id: "r1".to_string(),
            commit_seq: 1,
            doc_canonical_json: Some("{\"_id\":\"r1\",\"v\":42}".to_string()),
        })
        .unwrap();
        w.finish()
            .expect("bare relative SegmentWriter::finish must succeed");
        assert!(Path::new(&target_root).join("bare_seg.vdb").exists());
        return;
    }

    let root = temp_dir("win02_seg");
    let exe = std::env::current_exe().unwrap();
    let status = std::process::Command::new(exe)
        .args([
            "--exact",
            "w72_win02_segment_writer_empty_parent_succeeds",
            "--nocapture",
        ])
        .current_dir(&root)
        .env("VARTA_W72_WIN02_CHILD_DIR", &root)
        .status()
        .expect("spawn child test process");
    assert!(status.success(), "child bare SegmentWriter test failed");
    assert!(root.join("bare_seg.vdb").exists());
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w72_pitr_interleaved_ddl_seq_key_rotation_mixed_wal_and_symlinks() {
    let root = temp_dir("pitr_matrix");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let bak_mixed = root.join("bak_mixed");
    let rst_early = root.join("rst_early");
    let rst_mid = root.join("rst_mid");
    let rst_latest = root.join("rst_latest");
    let rst_neg = root.join("rst_neg");

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key_2 = EncryptionKey::generate();
    let owner_pw = SecretString::new("W72PitrOwner#2026!");
    let reader_pw = SecretString::new("W72PitrReader#2026!");
    let quota_pw = SecretString::new("W72PitrQuota#2026!");

    let (cs_early, cs_mid, cs_latest, ws_latest, s1_mid, src_sec_gen) = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone(), false))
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
                "CREATE TABLE t1 (_id TEXT PRIMARY KEY, v INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE s1 START 100 INCREMENT 1 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "SELECT NEXTVAL('s1') AS n;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO t1 (_id, v) VALUES ('a1', 1);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO t1 (_id, v) VALUES ('a2', 2);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let early = eng.metrics().latest_commit_seq;

        // Interleave multiple DDL + sequence frames right in the middle of DML!
        owner
            .query_with_language(
                "CREATE TABLE t2 (_id TEXT PRIMARY KEY, note TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE INDEX idx_t1_v ON t1 (v);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let s1_mid_out = rows_of(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('s1') AS n;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        let s1_mid = match s1_mid_out[0].get("n") {
            Some(Value::Int(n)) => *n,
            other => panic!("expected integer NEXTVAL('s1'), got {other:?}"),
        };
        owner
            .query_with_language(
                "INSERT INTO t2 (_id, note) VALUES ('b1', 'mid');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO t1 (_id, v) VALUES ('a3', 3);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let mid = eng.metrics().latest_commit_seq;

        // Post-mid sequence advance must roll back when restoring to `cs_mid`.
        let s1_post_mid = rows_of(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('s1') AS n;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(s1_post_mid[0].get("n"), Some(&Value::Int(s1_mid + 1)));

        owner
            .query_with_language(
                "CREATE TABLE t3 (_id TEXT PRIMARY KEY, x INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO t3 (_id, x) VALUES ('c1', 99);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let latest = eng.metrics().latest_commit_seq;
        let ws = eng.metrics().latest_wal_seq;
        assert!(ws > latest + 4, "expected interleaved DDL+seq drift");

        // Set VDBSECC2 users, quota=0 tenant, and cross-tenant isolation.
        owner
            .create_user(
                "reader",
                &reader_pw,
                BTreeMap::from([("t1".to_string(), BTreeSet::from([Permission::Read]))]),
            )
            .unwrap();
        owner
            .create_user(
                "q_user",
                &quota_pw,
                BTreeMap::from([("t3".to_string(), BTreeSet::from([Permission::Read]))]),
            )
            .unwrap();
        eng.register_tenant(
            "t_zero",
            TenantQuota {
                max_collections: 4,
                max_storage_bytes: 4096,
                max_concurrent_queries: 0,
            },
        )
        .unwrap();
        eng.set_collection_tenant("t3", "t_zero").unwrap();
        eng.assign_user_tenant_and_roles("q_user", "t_zero", BTreeSet::new())
            .unwrap();

        let src_sec_gen = eng.security_catalog_generation();
        owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
        (early, mid, latest, ws, s1_mid, src_sec_gen)
    };

    // Earlier target with key rotation (bak_key -> rst_key_2).
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_early,
            Some(&bak_key),
            Some(&rst_key_2),
            cs_early,
            false
        )
        .unwrap(),
        cs_early
    );
    {
        let eng = Engine::open(disk_cfg(rst_early.clone(), rst_key_2.clone(), false))
            .await
            .unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            rows_of(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM t1;",
                        Params::new(),
                        QueryLanguage::Sql
                    )
                    .await
                    .unwrap()
            )[0]
            .get("c"),
            Some(&Value::Int(2))
        );
        assert!(owner
            .query_with_language("SELECT * FROM t2;", Params::new(), QueryLanguage::Sql)
            .await
            .is_err());
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    // Middle target (after interleaved DDL+seq!).
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_mid,
            Some(&bak_key),
            Some(&rst_key_2),
            cs_mid,
            false
        )
        .unwrap(),
        cs_mid
    );
    {
        let eng = Engine::open(disk_cfg(rst_mid.clone(), rst_key_2.clone(), false))
            .await
            .unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            rows_of(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM t1;",
                        Params::new(),
                        QueryLanguage::Sql
                    )
                    .await
                    .unwrap()
            )[0]
            .get("c"),
            Some(&Value::Int(3))
        );
        assert_eq!(
            rows_of(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM t2;",
                        Params::new(),
                        QueryLanguage::Sql
                    )
                    .await
                    .unwrap()
            )[0]
            .get("c"),
            Some(&Value::Int(1))
        );
        assert!(owner
            .query_with_language("SELECT * FROM t3;", Params::new(), QueryLanguage::Sql)
            .await
            .is_err());
        // Exact sequence rollback: post-mid NEXTVAL('s1') MUST NOT leak into cs_mid restore.
        let s1_after_mid = rows_of(
            owner
                .query_with_language(
                    "SELECT NEXTVAL('s1') AS n;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(s1_after_mid[0].get("n"), Some(&Value::Int(s1_mid + 1)));
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    // Latest target + VDBSECC2 quota=0 + cross-tenant Forbidden + key rotation + W71-WIN-03 floor
    // + v1->v2 manifest upgrade across post-PITR checkpoint.
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_latest,
            Some(&bak_key),
            Some(&rst_key_2),
            cs_latest,
            false
        )
        .unwrap(),
        cs_latest
    );
    assert_eq!(
        varta_storage::peek_live_manifest_version(&rst_latest.join("manifest.vdb")).unwrap(),
        1
    );
    {
        let dcfg = DiskConfig {
            encryption_key: Some(rst_key_2.clone()),
            ..DiskConfig::default()
        };
        let (j, _) = DiskJournal::open(&rst_latest, &dcfg).unwrap();
        assert_eq!(j.manifest().security_catalog_version, Some(2));
        assert_eq!(j.manifest().security_catalog_generation, Some(src_sec_gen));
    }
    let rst_deleted_sec = root.join("rst_latest_del_sec");
    clone_dir(&rst_latest, &rst_deleted_sec);
    fs::remove_file(rst_deleted_sec.join(SECURITY_CATALOG_FILE)).unwrap();
    fs::remove_file(rst_deleted_sec.join(SECURITY_CATALOG_INIT_MARKER)).unwrap();
    assert_eq!(
        Engine::open(disk_cfg(rst_deleted_sec, rst_key_2.clone(), false))
            .await
            .expect_err("deleting catalog+marker on PITR-restored DB must fail closed")
            .code,
        ErrorCode::Corruption
    );
    {
        let eng = Engine::open(disk_cfg(rst_latest.clone(), rst_key_2.clone(), false))
            .await
            .unwrap();
        let reader = eng
            .authenticate(Credentials {
                username: "reader".to_string(),
                password: reader_pw,
            })
            .await
            .unwrap();
        assert_eq!(
            reader
                .query_with_language("SELECT * FROM t3;", Params::new(), QueryLanguage::Sql)
                .await
                .unwrap_err()
                .code,
            ErrorCode::Forbidden
        );
        let q_sess = eng
            .authenticate(Credentials {
                username: "q_user".to_string(),
                password: quota_pw,
            })
            .await
            .unwrap();
        assert_eq!(
            q_sess
                .query_with_language("SELECT * FROM t3;", Params::new(), QueryLanguage::Sql)
                .await
                .unwrap_err()
                .code,
            ErrorCode::ResourceLimit
        );
        drop(q_sess);
        drop(reader);
        // Promote WAL-only v1 restored manifest to v2 via checkpoint and verify security floor survives.
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        owner.checkpoint().await.unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
    }
    assert_eq!(
        varta_storage::peek_live_manifest_version(&rst_latest.join("manifest.vdb")).unwrap(),
        2
    );
    {
        let dcfg = DiskConfig {
            encryption_key: Some(rst_key_2.clone()),
            ..DiskConfig::default()
        };
        let (j, _) = DiskJournal::open(&rst_latest, &dcfg).unwrap();
        assert_eq!(j.manifest().security_catalog_version, Some(2));
        assert_eq!(j.manifest().security_catalog_generation, Some(src_sec_gen));
    }

    // Mixed WAL (strip commit_seq on ONE middle DML frame) must fail closed.
    clone_dir(&bak_dir, &bak_mixed);
    let cipher = AeadCipher::new(&bak_key);
    let mut mixed = Vec::new();
    let mut mixed_after = Vec::new();
    let mut legacy_all = Vec::new();
    {
        let mut r = BufReader::new(fs::File::open(bak_dir.join("wal_archive.log")).unwrap());
        while let FrameRead::Ok { seq, payload } =
            decode_frame(&mut r, MAGIC_WAL, 64 * 1024 * 1024, Some(&cipher)).unwrap()
        {
            let mut e: WalEntry = serde_json::from_slice(&payload).unwrap();
            let mut e_after = e.clone();
            let mut e_legacy = e.clone();
            if e.commit_seq == Some(cs_mid) {
                e.commit_seq = None;
            }
            if e_after.commit_seq == Some(cs_latest) {
                e_after.commit_seq = None;
            }
            e_legacy.commit_seq = None;
            mixed.extend_from_slice(
                &encode_frame(
                    MAGIC_WAL,
                    seq,
                    &serde_json::to_vec(&e).unwrap(),
                    64 * 1024 * 1024,
                    Some(&cipher),
                )
                .unwrap(),
            );
            mixed_after.extend_from_slice(
                &encode_frame(
                    MAGIC_WAL,
                    seq,
                    &serde_json::to_vec(&e_after).unwrap(),
                    64 * 1024 * 1024,
                    Some(&cipher),
                )
                .unwrap(),
            );
            legacy_all.extend_from_slice(
                &encode_frame(
                    MAGIC_WAL,
                    seq,
                    &serde_json::to_vec(&e_legacy).unwrap(),
                    64 * 1024 * 1024,
                    Some(&cipher),
                )
                .unwrap(),
            );
        }
    }
    fs::write(bak_mixed.join("wal_archive.log"), mixed).unwrap();
    let mix_err = restore_pitr_to_commit_seq(
        &bak_mixed,
        &rst_neg,
        Some(&bak_key),
        Some(&rst_key_2),
        cs_latest,
        false,
    )
    .expect_err("mixed legacy+new DML WAL must fail closed");
    assert_eq!(mix_err.code, ErrorCode::UnsupportedVersion);
    assert!(!rst_neg.exists());

    // Mixed WAL AFTER target_commit_seq must also fail closed during full-archive validation.
    let bak_mixed_after = root.join("bak_mixed_after");
    clone_dir(&bak_dir, &bak_mixed_after);
    fs::write(bak_mixed_after.join("wal_archive.log"), mixed_after).unwrap();
    let mix_after_err = restore_pitr_to_commit_seq(
        &bak_mixed_after,
        &rst_neg,
        Some(&bak_key),
        Some(&rst_key_2),
        cs_mid,
        false,
    )
    .expect_err("mixed legacy DML after target_commit_seq must fail closed");
    assert_eq!(mix_after_err.code, ErrorCode::UnsupportedVersion);
    assert!(!rst_neg.exists());

    // Full legacy WAL (all commit_seq: None): commit_seq fails closed, wal_seq positive fallback succeeds.
    let bak_legacy_wal = root.join("bak_legacy_wal");
    let rst_legacy_wal = root.join("rst_legacy_wal");
    clone_dir(&bak_dir, &bak_legacy_wal);
    fs::write(bak_legacy_wal.join("wal_archive.log"), legacy_all).unwrap();
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_legacy_wal,
            &rst_neg,
            Some(&bak_key),
            Some(&rst_key_2),
            cs_latest,
            false
        )
        .expect_err("legacy WAL must fail closed on commit_seq PITR")
        .code,
        ErrorCode::UnsupportedVersion
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_legacy_wal,
            &rst_legacy_wal,
            Some(&bak_key),
            Some(&rst_key_2),
            ws_latest,
            false
        )
        .unwrap(),
        ws_latest
    );
    {
        let eng = Engine::open(disk_cfg(rst_legacy_wal.clone(), rst_key_2.clone(), false))
            .await
            .unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            rows_of(
                owner
                    .query_with_language(
                        "SELECT COUNT(*) AS c FROM t3;",
                        Params::new(),
                        QueryLanguage::Sql
                    )
                    .await
                    .unwrap()
            )[0]
            .get("c"),
            Some(&Value::Int(1))
        );
        drop(owner);
        eng.shutdown_and_wait().await;
    }

    // Exact checkpoint boundary with no WAL archive (`wal_archive_file == None`):
    // `backup()` returns true logical `CommitSeq` (`cs_latest`), while `backup_outcome()`
    // exposes both `commit_seq` (`cs_latest`) and `wal_seq` (`ws_latest`).
    // `ckpt_only_cs` succeeds for commit_seq PITR and `ckpt_only_seq` for wal_seq PITR;
    // `cs - 1` and `cs + 1` fail NotFound (`ADR-0040`, `R-12`).
    let bak_no_wal = root.join("bak_no_wal");
    let rst_ckpt_ok = root.join("rst_ckpt_ok");
    let rst_ckpt_wal_ok = root.join("rst_ckpt_wal_ok");
    let (ckpt_only_seq, ckpt_only_cs) = {
        let eng = Engine::open(disk_cfg(rst_latest.clone(), rst_key_2.clone(), false))
            .await
            .unwrap();
        let cs = eng.metrics().latest_commit_seq;
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pw.clone(),
            })
            .await
            .unwrap();
        let outcome = owner
            .backup_outcome(&bak_no_wal, Some(bak_key.clone()), false)
            .await
            .unwrap();
        assert_eq!(outcome.commit_seq, cs);
        assert_eq!(outcome.wal_seq, ws_latest);
        assert_eq!(outcome.checkpoint_seq, ws_latest);
        assert_eq!(outcome.checkpoint_commit_seq, Some(cs));
        assert_eq!(outcome.frames_copied, 0);
        drop(owner);
        eng.shutdown_and_wait().await;
        (outcome.wal_seq, outcome.commit_seq)
    };
    assert_eq!(ckpt_only_cs, cs_latest);
    assert_eq!(ckpt_only_seq, ws_latest);
    assert!(ckpt_only_seq > ckpt_only_cs);
    let no_wal_manifest =
        varta_storage::read_backup_manifest_v2(&bak_no_wal, Some(&cipher)).unwrap();
    assert!(no_wal_manifest.wal_archive_file.is_none());
    assert_eq!(no_wal_manifest.checkpoint_commit_seq, Some(ckpt_only_cs));
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_no_wal,
            &rst_neg,
            Some(&bak_key),
            Some(&rst_key_2),
            ckpt_only_seq,
            false
        )
        .expect_err("WAL seq exceeding checkpoint_commit_seq must fail NotFound")
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_no_wal,
            &rst_ckpt_ok,
            Some(&bak_key),
            Some(&rst_key_2),
            ckpt_only_cs,
            false
        )
        .unwrap(),
        ckpt_only_cs
    );
    assert_eq!(
        restore_pitr_to_wal_seq(
            &bak_no_wal,
            &rst_ckpt_wal_ok,
            Some(&bak_key),
            Some(&rst_key_2),
            ckpt_only_seq,
            false
        )
        .unwrap(),
        ckpt_only_seq
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_no_wal,
            &rst_neg,
            Some(&bak_key),
            Some(&rst_key_2),
            ckpt_only_cs + 1,
            false
        )
        .expect_err("future target without WAL must fail NotFound")
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_no_wal,
            &rst_neg,
            Some(&bak_key),
            Some(&rst_key_2),
            ckpt_only_cs - 1,
            false
        )
        .expect_err("earlier target without WAL must fail NotFound")
        .code,
        ErrorCode::NotFound
    );

    // Symlinked wal_archive.log (both wal_seq and commit_seq) and symlinked v1 backup.vdb must fail closed.
    #[cfg(unix)]
    {
        let bak_sym = root.join("bak_sym");
        clone_dir(&bak_dir, &bak_sym);
        fs::remove_file(bak_sym.join("wal_archive.log")).unwrap();
        std::os::unix::fs::symlink(
            bak_dir.join("wal_archive.log"),
            bak_sym.join("wal_archive.log"),
        )
        .unwrap();
        let sym_err = restore_pitr_to_wal_seq(
            &bak_sym,
            &rst_neg,
            Some(&bak_key),
            Some(&rst_key_2),
            ws_latest,
            false,
        )
        .expect_err("symlinked wal_archive.log must fail closed on wal_seq");
        assert_eq!(sym_err.code, ErrorCode::Corruption);
        assert!(!rst_neg.exists());

        let sym_cs_err = restore_pitr_to_commit_seq(
            &bak_sym,
            &rst_neg,
            Some(&bak_key),
            Some(&rst_key_2),
            cs_latest,
            false,
        )
        .expect_err("symlinked wal_archive.log must fail closed on commit_seq");
        assert_eq!(sym_cs_err.code, ErrorCode::Corruption);
        assert!(!rst_neg.exists());

        // Legacy v1 backup with symlinked checkpoint payload file (`backup.vdb`).
        let bak_v1_sym = root.join("bak_v1_sym");
        fs::create_dir_all(&bak_v1_sym).unwrap();
        let real_v1_ckpt = root.join("real_v1_ckpt.vdb");
        fs::write(&real_v1_ckpt, b"dummy").unwrap();
        std::os::unix::fs::symlink(&real_v1_ckpt, bak_v1_sym.join("backup.vdb")).unwrap();
        let v1_manifest = varta_storage::Manifest {
            format_version: varta_storage::format::FORMAT_VERSION,
            encrypted: true,
            checkpoint_seq: 1,
            checkpoint_file: Some("backup.vdb".to_string()),
            wal_file: "wal.log".to_string(),
            checkpoint_generation: 0,
            checkpoint_chunked: false,
            security_catalog_version: None,
            security_catalog_generation: None,
        };
        let v1_frame = encode_frame(
            varta_storage::format::MAGIC_MANIFEST,
            1,
            &serde_json::to_vec(&v1_manifest).unwrap(),
            64 * 1024 * 1024,
            Some(&cipher),
        )
        .unwrap();
        fs::write(bak_v1_sym.join("manifest.vdb"), v1_frame).unwrap();
        let v1_sym_err = restore_pitr_to_commit_seq(
            &bak_v1_sym,
            &rst_neg,
            Some(&bak_key),
            Some(&rst_key_2),
            1,
            false,
        )
        .expect_err("symlinked v1 backup.vdb must fail closed");
        assert_eq!(v1_sym_err.code, ErrorCode::Corruption);
        assert!(!rst_neg.exists());
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
#[ignore = "Heavy 100K-document targeted PITR qualification — run explicitly in release mode on CI/lab host"]
async fn w72_100k_docs_targeted_pitr_commit_seq() {
    let total_docs: i64 = 100_000;
    let extra_docs: i64 = 2_000;
    let batch_size: i64 = 1_000;
    let expected_sum: i64 = 100 * (999 * 1000 / 2); // 49_950_000

    let root = temp_dir("100k_pitr");
    let src_dir = root.join("src");
    let bak_dir = root.join("bak");
    let rst_dir = root.join("rst");
    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let rst_key = EncryptionKey::generate();
    let pw = SecretString::new("W72Pitr100k#2026!");

    let (target_cs, target_ws) = {
        let eng = Engine::open(disk_cfg(src_dir.clone(), src_key.clone(), false))
            .await
            .unwrap();
        eng.bootstrap_owner("owner", &pw).unwrap();
        let owner = eng
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pw.clone(),
            })
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE items (_id TEXT PRIMARY KEY, bucket INT NOT NULL, amount INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE INDEX idx_items_b ON items (bucket);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE seq100k START 1 INCREMENT 1 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "SELECT NEXTVAL('seq100k') AS v;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        for start in (0..total_docs).step_by(batch_size as usize) {
            let tx = owner.begin_managed().unwrap();
            for i in start..(start + batch_size).min(total_docs) {
                owner
                    .query_managed_with_language(
                        tx,
                        &format!(
                            "INSERT INTO items (_id, bucket, amount) VALUES ('d{i:06}', {}, {});",
                            i % 100,
                            i % 1000
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
            }
            owner.commit_managed(tx).await.unwrap();
        }
        let m = eng.metrics();
        assert_eq!(m.latest_wal_seq, m.latest_commit_seq + 4);
        for start in (total_docs..total_docs + extra_docs).step_by(batch_size as usize) {
            let tx = owner.begin_managed().unwrap();
            for i in start..(start + batch_size).min(total_docs + extra_docs) {
                owner
                    .query_managed_with_language(
                        tx,
                        &format!(
                            "INSERT INTO items (_id, bucket, amount) VALUES ('d{i:06}', {}, {});",
                            i % 100,
                            i % 1000
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
            }
            owner.commit_managed(tx).await.unwrap();
        }
        owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();
        drop(owner);
        eng.shutdown_and_wait().await;
        (m.latest_commit_seq, m.latest_wal_seq)
    };

    assert_eq!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_dir,
            Some(&bak_key),
            Some(&rst_key),
            target_cs,
            false
        )
        .unwrap(),
        target_cs
    );
    let eng = Engine::open(disk_cfg(rst_dir.clone(), rst_key, false))
        .await
        .unwrap();
    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pw,
        })
        .await
        .unwrap();
    let agg = rows_of(
        owner
            .query_with_language(
                "SELECT COUNT(*) AS cnt, SUM(amount) AS total FROM items;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(agg[0].get("cnt"), Some(&Value::Int(total_docs)));
    assert_eq!(agg[0].get("total"), Some(&Value::Int(expected_sum)));
    println!(
        "{{\"kind\":\"w72_100k_targeted_pitr\",\"docs\":{total_docs},\"target_commit_seq\":{target_cs},\"target_wal_seq\":{target_ws},\"passed\":true}}"
    );
    drop(owner);
    eng.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
