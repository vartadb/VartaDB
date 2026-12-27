//! Wave 73 (`W73-WAL-UNIQUE-IDX-REPLAY-01`):
//! Regression tests verifying live-vs-WAL index naming parity for `CREATE TABLE` unique/PK
//! indexes followed by `CREATE UNIQUE INDEX`, across uncheckpointed restart, `SIGKILL`
//! crash recovery, checkpoint+reopen, targeted uncheckpointed PITR (`restore_pitr_to_commit_seq`),
//! composite+single-column unique constraints, and backward-compatible replay of legacy
//! `StorageOp::CreateIndex` WAL entries.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use uuid::Uuid;
use varta_core::{
    restore_pitr_to_commit_seq, DurabilityMode, Engine, EngineConfig, LifecycleConfig,
    QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::{DiskConfig, DiskJournal, StorageOp, WalEntry};
use varta_types::{ErrorCode, Value};

const SIGKILL_TEST_FN: &str = "w73_sigkill_uncheckpointed_unique_idx_recovery";
const ENV_CHILD_DIR: &str = "VARTA_W73_SIGKILL_DIR";
const ENV_KEY_HEX: &str = "VARTA_W73_SIGKILL_KEY_HEX";
const MARKER_FILE: &str = "w73_committed.marker";

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_w73_walidx_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey, auto_maintenance: bool) -> EngineConfig {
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
            auto_maintenance,
            checkpoint_wal_bytes_threshold: 64 * 1024 * 1024,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    }
}

fn encode_key_hex(key: &EncryptionKey) -> String {
    let mut s = String::with_capacity(64);
    for b in key.as_bytes() {
        use std::fmt::Write as _;
        write!(&mut s, "{b:02x}").unwrap();
    }
    s
}

fn decode_key_hex(hex: &str) -> EncryptionKey {
    assert_eq!(hex.len(), 64, "expected 64-char hex key");
    let mut bytes = [0u8; 32];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    EncryptionKey::from_bytes(bytes)
}

fn rows_of(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

fn index_summary(engine: &Engine, collection: &str) -> BTreeMap<String, (Vec<String>, bool, bool)> {
    let cat = engine.catalog_snapshot().unwrap();
    let coll = cat.get_collection(collection).unwrap();
    coll.indexes
        .iter()
        .map(|(name, def)| {
            (
                name.clone(),
                (def.fields.clone(), def.unique, def.online_ready),
            )
        })
        .collect()
}

fn wait_for_marker(dir: &Path, child: &mut std::process::Child, timeout: Duration) -> u64 {
    let marker_path = dir.join(MARKER_FILE);
    let start = Instant::now();
    loop {
        if marker_path.exists() {
            let contents = fs::read_to_string(&marker_path).unwrap();
            if let Ok(seq) = contents.trim().parse::<u64>() {
                return seq;
            }
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("child process exited unexpectedly before marker: {status}");
        }
        assert!(
            start.elapsed() < timeout,
            "timed out waiting for child commit marker at {}",
            marker_path.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

async fn run_sigkill_child(dir: PathBuf, key: EncryptionKey) -> ! {
    let pass = SecretString::new("W73WalIdxSigkill#2026!".to_string());
    let engine = Engine::open(disk_cfg(dir.clone(), key, false))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let session = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    session
        .query_with_language(
            "CREATE TABLE syn_sites (id BIGINT PRIMARY KEY, name TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE UNIQUE INDEX idx_syn_sites_id ON syn_sites (id);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE TABLE syn_workspaces (_id TEXT PRIMARY KEY, id BIGINT NOT NULL, slug TEXT NOT NULL, UNIQUE (id));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE UNIQUE INDEX idx_syn_workspaces_id ON syn_workspaces (id);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    for i in 1..=5i64 {
        session
            .query_with_language(
                &format!("INSERT INTO syn_sites (id, name) VALUES ({i}, 'site_{i}');"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                &format!(
                    "INSERT INTO syn_workspaces (_id, id, slug) VALUES ('ws_{i}', {i}, 'ws_{i}');"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }

    let last_seq = engine.metrics().latest_commit_seq;
    let marker_tmp = dir.join(format!("{MARKER_FILE}.tmp"));
    let marker_final = dir.join(MARKER_FILE);
    {
        let mut f = fs::File::create(&marker_tmp).unwrap();
        writeln!(f, "{last_seq}").unwrap();
        f.sync_all().unwrap();
    }
    fs::rename(&marker_tmp, &marker_final).unwrap();

    let _keep_alive = (&engine, &session);
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[tokio::test]
async fn w73_repro_uncheckpointed_restart_single_col_pk_and_create_unique_index() {
    let dir = temp_dir("repro_pk");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("W73OwnerPass#2026!".to_string());

    let live_indexes = {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        session
            .query_with_language(
                "CREATE TABLE syn_sites (id BIGINT PRIMARY KEY, name TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_syn_sites_id ON syn_sites (id);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO syn_sites (id, name) VALUES (1, 'alpha'), (2, 'beta');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let dup_err = session
            .query_with_language(
                "INSERT INTO syn_sites (id, name) VALUES (1, 'dup');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate PK insert must fail live");
        assert_eq!(dup_err.code, ErrorCode::AlreadyExists);

        let idxs = index_summary(&engine, "syn_sites");
        assert!(idxs.contains_key("pk_syn_sites_id"));
        assert!(idxs.contains_key("id"));

        drop(session);
        // Shutdown WITHOUT checkpoint so Engine::open() must replay WAL entries.
        engine.shutdown_and_wait().await;
        idxs
    };

    // Uncheckpointed restart: before the fix this fails with:
    // AlreadyExists: index 'syn_sites.id' already exists
    let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
        .await
        .expect("uncheckpointed restart must succeed after WAL unique-index fix");
    engine.bootstrap_owner("owner", &pass).unwrap();
    let session = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    assert_eq!(index_summary(&engine, "syn_sites"), live_indexes);
    let rows = rows_of(
        session
            .query_with_language(
                "SELECT id, name FROM syn_sites ORDER BY id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get("id"), Some(&Value::Int(1)));
    assert_eq!(rows[1].get("id"), Some(&Value::Int(2)));

    let dup_err = session
        .query_with_language(
            "INSERT INTO syn_sites (id, name) VALUES (2, 'dup_after_restart');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .expect_err("duplicate insert must remain rejected after uncheckpointed replay");
    assert_eq!(dup_err.code, ErrorCode::AlreadyExists);

    session
        .query_with_language(
            "INSERT INTO syn_sites (id, name) VALUES (3, 'gamma');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    drop(session);
    engine.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn w73_single_col_unique_constraint_restart_checkpoint_and_pitr() {
    let root = temp_dir("uq_lifecycle");
    let live_dir = root.join("live");
    let bak_dir = root.join("backup");
    let rst_mid = root.join("pitr_mid");
    let rst_latest = root.join("pitr_latest");
    let key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let pass = SecretString::new("W73LifecyclePass#2026!".to_string());

    let (live_site_idxs, live_ws_idxs, cseq_mid, cseq_latest) = {
        let engine = Engine::open(disk_cfg(live_dir.clone(), key.clone(), false))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        session
            .query_with_language(
                "CREATE TABLE syn_sites (id BIGINT PRIMARY KEY, name TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_syn_sites_id ON syn_sites (id);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE TABLE syn_workspaces (_id TEXT PRIMARY KEY, id BIGINT NOT NULL, slug TEXT NOT NULL, UNIQUE (id));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_syn_workspaces_id ON syn_workspaces (id);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        session
            .query_with_language(
                "INSERT INTO syn_sites (id, name) VALUES (1, 's1');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO syn_workspaces (_id, id, slug) VALUES ('w10', 10, 'w10');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let mid = engine.metrics().latest_commit_seq;

        session
            .query_with_language(
                "INSERT INTO syn_sites (id, name) VALUES (2, 's2');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO syn_workspaces (_id, id, slug) VALUES ('w20', 20, 'w20');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let latest = engine.metrics().latest_commit_seq;
        assert!(latest > mid);

        let s_idxs = index_summary(&engine, "syn_sites");
        let w_idxs = index_summary(&engine, "syn_workspaces");
        assert!(s_idxs.contains_key("pk_syn_sites_id") && s_idxs.contains_key("id"));
        assert!(w_idxs.contains_key("uq_syn_workspaces_id") && w_idxs.contains_key("id"));

        // Backup while STILL uncheckpointed so `wal_archive.log` contains full DDL + DML WAL.
        session
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();

        drop(session);
        engine.shutdown_and_wait().await;
        (s_idxs, w_idxs, mid, latest)
    };

    // 1. Uncheckpointed restart -> checkpoint -> reopen.
    {
        let engine = Engine::open(disk_cfg(live_dir.clone(), key.clone(), false))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        assert_eq!(index_summary(&engine, "syn_sites"), live_site_idxs);
        assert_eq!(index_summary(&engine, "syn_workspaces"), live_ws_idxs);
        session.checkpoint().await.unwrap();
        drop(session);
        engine.shutdown_and_wait().await;
    }

    {
        let engine = Engine::open(disk_cfg(live_dir.clone(), key.clone(), false))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        assert_eq!(index_summary(&engine, "syn_sites"), live_site_idxs);
        assert_eq!(index_summary(&engine, "syn_workspaces"), live_ws_idxs);
        let dup_ws = session
            .query_with_language(
                "INSERT INTO syn_workspaces (_id, id, slug) VALUES ('w_dup_ckpt', 10, 'dup');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate workspace id must fail after checkpoint reopen");
        assert_eq!(dup_ws.code, ErrorCode::AlreadyExists);
        drop(session);
        engine.shutdown_and_wait().await;
    }

    // 2. Targeted uncheckpointed PITR restore to mid and latest commit_seq.
    for (target_dir, target_seq, expected_rows) in [
        (&rst_mid, cseq_mid, 1usize),
        (&rst_latest, cseq_latest, 2usize),
    ] {
        assert_eq!(
            restore_pitr_to_commit_seq(
                &bak_dir,
                target_dir,
                Some(&bak_key),
                Some(&key),
                target_seq,
                false,
            )
            .unwrap(),
            target_seq
        );
        let engine = Engine::open(disk_cfg(target_dir.clone(), key.clone(), false))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        assert_eq!(index_summary(&engine, "syn_sites"), live_site_idxs);
        assert_eq!(index_summary(&engine, "syn_workspaces"), live_ws_idxs);

        let sites = rows_of(
            session
                .query_with_language(
                    "SELECT id FROM syn_sites ORDER BY id ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(sites.len(), expected_rows);

        let ws = rows_of(
            session
                .query_with_language(
                    "SELECT id FROM syn_workspaces ORDER BY id ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(ws.len(), expected_rows);

        let dup_site = session
            .query_with_language(
                "INSERT INTO syn_sites (id, name) VALUES (1, 'dup_pitr');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate site id must fail after PITR restore");
        assert_eq!(dup_site.code, ErrorCode::AlreadyExists);

        let dup_ws = session
            .query_with_language(
                "INSERT INTO syn_workspaces (_id, id, slug) VALUES ('w_dup_pitr', 10, 'dup_pitr');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate workspace id must fail after PITR restore");
        assert_eq!(dup_ws.code, ErrorCode::AlreadyExists);

        drop(session);
        engine.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn w73_sigkill_uncheckpointed_unique_idx_recovery() {
    if let Some(child_dir) = std::env::var_os(ENV_CHILD_DIR) {
        let key_hex = std::env::var(ENV_KEY_HEX).expect("key hex must be set for child");
        let key = decode_key_hex(&key_hex);
        run_sigkill_child(PathBuf::from(child_dir), key).await;
    }

    let dir = temp_dir("sigkill");
    let key = EncryptionKey::generate();
    let key_hex = encode_key_hex(&key);
    let pass = SecretString::new("W73WalIdxSigkill#2026!".to_string());

    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args(["--exact", SIGKILL_TEST_FN, "--nocapture"])
        .env(ENV_CHILD_DIR, &dir)
        .env(ENV_KEY_HEX, &key_hex)
        .spawn()
        .unwrap();

    let ack_seq = wait_for_marker(&dir, &mut child, Duration::from_secs(30));
    assert!(ack_seq >= 10);

    child.kill().unwrap();
    let exit_status = child.wait().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(exit_status.signal(), Some(9));
    }

    let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
        .await
        .expect("reopen after SIGKILL with uncheckpointed unique indexes must succeed");
    engine.bootstrap_owner("owner", &pass).unwrap();
    let session = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let s_idxs = index_summary(&engine, "syn_sites");
    assert_eq!(
        s_idxs.get("pk_syn_sites_id"),
        Some(&(vec!["id".to_string()], true, true))
    );
    assert_eq!(
        s_idxs.get("id"),
        Some(&(vec!["id".to_string()], true, true))
    );

    let w_idxs = index_summary(&engine, "syn_workspaces");
    assert_eq!(
        w_idxs.get("uq_syn_workspaces_id"),
        Some(&(vec!["id".to_string()], true, true))
    );
    assert_eq!(
        w_idxs.get("id"),
        Some(&(vec!["id".to_string()], true, true))
    );

    let sites = rows_of(
        session
            .query_with_language(
                "SELECT id FROM syn_sites ORDER BY id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(sites.len(), 5);
    let workspaces = rows_of(
        session
            .query_with_language(
                "SELECT id FROM syn_workspaces ORDER BY id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(workspaces.len(), 5);

    let dup_site = session
        .query_with_language(
            "INSERT INTO syn_sites (id, name) VALUES (3, 'dup');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .expect_err("duplicate site id must fail after SIGKILL recovery");
    assert_eq!(dup_site.code, ErrorCode::AlreadyExists);

    let dup_ws = session
        .query_with_language(
            "INSERT INTO syn_workspaces (_id, id, slug) VALUES ('ws_dup', 4, 'dup');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .expect_err("duplicate workspace id must fail after SIGKILL recovery");
    assert_eq!(dup_ws.code, ErrorCode::AlreadyExists);

    session
        .query_with_language(
            "INSERT INTO syn_sites (id, name) VALUES (6, 'site_6');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    drop(session);
    engine.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn w73_composite_and_single_col_unique_constraints_across_reopen() {
    let dir = temp_dir("composite_and_single");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("W73CompositePass#2026!".to_string());

    let (live_mem_idxs, live_pair_idxs) = {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        session
            .query_with_language(
                "CREATE TABLE memberships (_id TEXT PRIMARY KEY, org_id BIGINT NOT NULL, user_id BIGINT NOT NULL, email TEXT NOT NULL, UNIQUE (org_id, user_id), UNIQUE (email));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_memberships_email ON memberships (email);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE TABLE pair_items (a BIGINT NOT NULL, b BIGINT NOT NULL, c TEXT NOT NULL, PRIMARY KEY (a, b), UNIQUE (c));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_pair_items_c ON pair_items (c);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        session
            .query_with_language(
                "INSERT INTO memberships (_id, org_id, user_id, email) VALUES ('m1', 1, 10, 'a@example.com'), ('m2', 1, 11, 'b@example.com'), ('m3', 2, 10, 'c@example.com');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO pair_items (a, b, c) VALUES (1, 1, 'k1'), (1, 2, 'k2');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let mi = index_summary(&engine, "memberships");
        let pi = index_summary(&engine, "pair_items");
        assert!(mi.contains_key("uq_memberships_org_id_user_id"));
        assert!(mi.contains_key("uq_memberships_email"));
        assert!(mi.contains_key("email"));
        assert!(pi.contains_key("pk_pair_items"));
        assert!(pi.contains_key("uq_pair_items_c"));
        assert!(pi.contains_key("c"));

        drop(session);
        engine.shutdown_and_wait().await;
        (mi, pi)
    };

    for do_checkpoint in [true, false] {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        assert_eq!(index_summary(&engine, "memberships"), live_mem_idxs);
        assert_eq!(index_summary(&engine, "pair_items"), live_pair_idxs);

        let dup_comp = session
            .query_with_language(
                "INSERT INTO memberships (_id, org_id, user_id, email) VALUES ('m_dup_comp', 1, 10, 'fresh@example.com');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate composite unique key must fail");
        assert_eq!(dup_comp.code, ErrorCode::AlreadyExists);

        let dup_single = session
            .query_with_language(
                "INSERT INTO memberships (_id, org_id, user_id, email) VALUES ('m_dup_email', 9, 99, 'a@example.com');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate single-col unique key must fail");
        assert_eq!(dup_single.code, ErrorCode::AlreadyExists);

        let dup_pk_comp = session
            .query_with_language(
                "INSERT INTO pair_items (a, b, c) VALUES (1, 2, 'k_new');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate composite PK must fail");
        assert_eq!(dup_pk_comp.code, ErrorCode::AlreadyExists);

        let dup_c = session
            .query_with_language(
                "INSERT INTO pair_items (a, b, c) VALUES (5, 5, 'k1');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate single-col unique on pair_items must fail");
        assert_eq!(dup_c.code, ErrorCode::AlreadyExists);

        if do_checkpoint {
            session.checkpoint().await.unwrap();
        }
        drop(session);
        engine.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn w73_legacy_wal_create_index_backward_compat_replay() {
    let dir = temp_dir("legacy_create_index");
    let dup_dir = temp_dir("legacy_dup_create_index");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("W73LegacyPass#2026!".to_string());

    // Create base DB without inline UNIQUE on `code`.
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE TABLE legacy_t (id BIGINT PRIMARY KEY, code TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO legacy_t (id, code) VALUES (1, 'x'), (2, 'y');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        drop(session);
        engine.shutdown_and_wait().await;
    }

    // Clone directory before appending duplicate legacy op so we also verify
    // duplicate StorageOp::CreateIndex entries still fail closed with AlreadyExists.
    for entry in fs::read_dir(&dir).unwrap().flatten() {
        let p = entry.path();
        if p.is_file() {
            fs::copy(&p, dup_dir.join(entry.file_name())).unwrap();
        }
    }

    // Append a single legacy StorageOp::CreateIndex WAL frame directly.
    {
        let dcfg = DiskConfig {
            encryption_key: Some(key.clone()),
            group_commit: None,
            ..DiskConfig::default()
        };
        let (mut journal, _rec) = DiskJournal::open(&dir, &dcfg).unwrap();
        let next_seq = journal.last_seq().saturating_add(1);
        journal
            .append_commit(&WalEntry {
                seq: next_seq,
                txn_id: *Uuid::new_v4().as_bytes(),
                commit_seq: None,
                ops: vec![StorageOp::CreateIndex {
                    collection: "legacy_t".to_string(),
                    field: "code".to_string(),
                    unique: true,
                }],
            })
            .unwrap();
    }

    // Append duplicate legacy StorageOp::CreateIndex WAL frames to dup_dir.
    {
        let dcfg = DiskConfig {
            encryption_key: Some(key.clone()),
            group_commit: None,
            ..DiskConfig::default()
        };
        let (mut journal, _rec) = DiskJournal::open(&dup_dir, &dcfg).unwrap();
        for _ in 0..2 {
            let next_seq = journal.last_seq().saturating_add(1);
            journal
                .append_commit(&WalEntry {
                    seq: next_seq,
                    txn_id: *Uuid::new_v4().as_bytes(),
                    commit_seq: None,
                    ops: vec![StorageOp::CreateIndex {
                        collection: "legacy_t".to_string(),
                        field: "code".to_string(),
                        unique: true,
                    }],
                })
                .unwrap();
        }
    }

    // Positive: single legacy StorageOp::CreateIndex replays cleanly and enforces uniqueness.
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
            .await
            .expect("legacy StorageOp::CreateIndex must remain replay-compatible");
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();

        let idxs = index_summary(&engine, "legacy_t");
        assert_eq!(
            idxs.get("code"),
            Some(&(vec!["code".to_string()], true, true))
        );

        let dup_err = session
            .query_with_language(
                "INSERT INTO legacy_t (id, code) VALUES (3, 'x');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("legacy replayed unique index must reject duplicates");
        assert_eq!(dup_err.code, ErrorCode::AlreadyExists);

        session
            .query_with_language(
                "INSERT INTO legacy_t (id, code) VALUES (3, 'z');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        drop(session);
        engine.shutdown_and_wait().await;
    }

    // Negative: duplicate legacy StorageOp::CreateIndex MUST still fail closed with AlreadyExists.
    let err = Engine::open(disk_cfg(dup_dir.clone(), key, false))
        .await
        .expect_err("duplicate legacy StorageOp::CreateIndex must still fail closed");
    assert_eq!(err.code, ErrorCode::AlreadyExists);
    assert!(
        err.message.contains("legacy_t.code"),
        "expected error mentioning legacy_t.code, got: {}",
        err.message
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dup_dir);
}
