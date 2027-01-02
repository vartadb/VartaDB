//! Wave 74 Track A §2 — Expanded WAL Recovery Matrix for RC10 (`ad3b394346`).
//!
//! Zero production code edits; tests RC10 behavior honestly across all 7 matrix items:
//! 1. Single-column `PRIMARY KEY` and `UNIQUE` constraints + explicit additional
//!    `CREATE UNIQUE INDEX` over the same column (both uncheckpointed and checkpointed recovery),
//!    including WAL op-shape verification (`CreateCompositeIndex` vs `CreateIndex`).
//! 2. Composite `UNIQUE (a, b)` / composite `PRIMARY KEY (a, b)` alongside single-column
//!    `UNIQUE (c)` + explicit `CREATE [UNIQUE] INDEX` (uncheckpointed and checkpointed recovery).
//! 3. Multiple uniquely named `CREATE [UNIQUE] INDEX` statements over the same column —
//!    verifying exact current live behavior (`crates/varta-sql/src/lib.rs:1231` discards
//!    `_idx_name` and keys single-column explicit indexes by column name, so the second
//!    statement returns `ErrorCode::AlreadyExists` consistently live, after uncheckpointed
//!    restart, and after checkpoint + reopen).
//! 4. Real OS child-process `SIGKILL` (signal 9) recovery with zero graceful shutdown on an
//!    encrypted database combining single-column `PK`, single-column `UNIQUE`, composite
//!    `UNIQUE`, composite `PK`, and explicit `CREATE [UNIQUE] INDEX`, plus post-recovery
//!    duplicate constraint rejection and exact live-vs-replayed index-name parity.
//! 5. Encrypted `VDBK` v2 backup and uncheckpointed targeted `restore_pitr_to_commit_seq`
//!    with 4 distinct encryption keys, verifying `VDBSECC2` security catalog preservation,
//!    RBAC/disabled-user enforcement, wrong-key fail-closed controls, exact index-name parity,
//!    exact rollback boundary, and post-restore duplicate constraint rejection.
//! 6. Checkpointed recovery + encrypted reopen (with wrong-key negative control), mixed
//!    checkpoint + subsequent uncheckpointed WAL replay, duplicate constraint rejection,
//!    and live-vs-replayed catalog index-map parity.
//! 7. Legacy `StorageOp::CreateIndex` compatibility: positive single legacy unique/non-unique
//!    entries replay cleanly, while negative RC9-style defective uncheckpointed WALs with
//!    duplicate `StorageOp::CreateIndex` frames (same flag or mismatched flag), duplicate
//!    RC9 `pk`+explicit-unique column-named frames, and duplicate
//!    `StorageOp::CreateCompositeIndex` frames ALL fail closed with `ErrorCode::AlreadyExists`
//!    (proving RC10 never indiscriminately suppresses `AlreadyExists`).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use uuid::Uuid;
use varta_core::{
    restore_pitr_to_commit_seq, DurabilityMode, Engine, EngineConfig, LifecycleConfig,
    QueryLanguage, SECURITY_CATALOG_FILE, SECURITY_CATALOG_INIT_MARKER,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AeadCipher, Credentials, EncryptionKey, Permission, SecretString, SecurityConfig,
    SecurityManager, SECURITY_CATALOG_V2_FORMAT_VERSION,
};
use varta_storage::format::{decode_frame, FrameRead, MAGIC_WAL};
use varta_storage::{
    read_backup_manifest_v2, DiskConfig, DiskJournal, StorageOp, WalEntry,
    BACKUP_FORMAT_CHUNKED_V2, MAGIC_BACKUP_CHUNK,
};
use varta_types::{ErrorCode, Value};

const SIGKILL_TEST_FN: &str = "w74_item4_sigkill_uncheckpointed_mixed_unique_recovery";
const ENV_CHILD_DIR: &str = "VARTA_W74_SIGKILL_DIR";
const ENV_KEY_HEX: &str = "VARTA_W74_SIGKILL_KEY_HEX";
const MARKER_FILE: &str = "w74_committed.marker";

type IndexMap = BTreeMap<String, (Vec<String>, bool, bool)>;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("varta_w74_walmx_{label}_{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn disk_cfg(
    dir: PathBuf,
    key: EncryptionKey,
    auto_maintenance: bool,
    durable_security_catalog: bool,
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
        durable_security_catalog,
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

fn clone_files(src: &Path, dst: &Path) {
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
        other => panic!("expected Rows output, got {other:?}"),
    }
}

fn index_summary(engine: &Engine, collection: &str) -> IndexMap {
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

fn read_wal_entries(data_dir: &Path, key: &EncryptionKey) -> Vec<WalEntry> {
    let cipher = AeadCipher::new(key);
    let wal_path = data_dir.join("wal.log");
    let mut reader = BufReader::new(fs::File::open(wal_path).unwrap());
    let mut entries = Vec::new();
    while let FrameRead::Ok { payload, .. } =
        decode_frame(&mut reader, MAGIC_WAL, 64 * 1024 * 1024, Some(&cipher)).unwrap()
    {
        let entry: WalEntry = serde_json::from_slice(&payload).unwrap();
        entries.push(entry);
    }
    entries
}

fn wait_for_marker(dir: &Path, child: &mut std::process::Child, timeout: Duration) -> String {
    let marker_path = dir.join(MARKER_FILE);
    let start = Instant::now();
    loop {
        if marker_path.exists() {
            let contents = fs::read_to_string(&marker_path).unwrap();
            if !contents.trim().is_empty() {
                return contents;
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
    let pass = SecretString::new("W74SigkillOwner#2026!".to_string());
    let engine = Engine::open(disk_cfg(dir.clone(), key, false, true))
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
            "CREATE TABLE s_pk (id BIGINT PRIMARY KEY, name TEXT NOT NULL, label TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE UNIQUE INDEX idx_s_pk_id ON s_pk (id);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE INDEX idx_s_pk_label ON s_pk (label);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE TABLE s_mix (_id TEXT PRIMARY KEY, tenant_id BIGINT NOT NULL, ext_key TEXT NOT NULL, slug TEXT NOT NULL, UNIQUE (tenant_id, ext_key), UNIQUE (slug));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE UNIQUE INDEX idx_s_mix_slug ON s_mix (slug);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE TABLE s_comp_pk (part_a BIGINT NOT NULL, part_b BIGINT NOT NULL, token TEXT NOT NULL, PRIMARY KEY (part_a, part_b), UNIQUE (token));",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE UNIQUE INDEX idx_s_comp_pk_token ON s_comp_pk (token);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    for i in 1..=5i64 {
        session
            .query_with_language(
                &format!("INSERT INTO s_pk (id, name, label) VALUES ({i}, 'n_{i}', 'shared');"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                &format!(
                    "INSERT INTO s_mix (_id, tenant_id, ext_key, slug) VALUES ('m_{i}', {}, 'k_{i}', 'slug_{i}');",
                    (i % 2) + 1
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                &format!(
                    "INSERT INTO s_comp_pk (part_a, part_b, token) VALUES (1, {i}, 'tok_{i}');"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }

    let mut live_maps = BTreeMap::new();
    for table in ["s_pk", "s_mix", "s_comp_pk"] {
        live_maps.insert(table.to_string(), index_summary(&engine, table));
    }
    let marker_json = serde_json::json!({
        "latest_commit_seq": engine.metrics().latest_commit_seq,
        "live_indexes": live_maps,
    });

    let marker_tmp = dir.join(format!("{MARKER_FILE}.tmp"));
    let marker_final = dir.join(MARKER_FILE);
    {
        let mut f = fs::File::create(&marker_tmp).unwrap();
        writeln!(f, "{marker_json}").unwrap();
        f.sync_all().unwrap();
    }
    fs::rename(&marker_tmp, &marker_final).unwrap();

    // Hold engine open with zero checkpoint and zero graceful shutdown until parent sends SIGKILL.
    let _keep_alive = (&engine, &session);
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// Item 1: Single-column `PRIMARY KEY` and `UNIQUE` constraints + explicit additional
/// `CREATE UNIQUE INDEX` over the same column across both uncheckpointed and checkpointed
/// recovery, including WAL op-shape verification.
#[tokio::test]
async fn w74_item1_single_col_pk_and_unique_plus_explicit_create_unique_index() {
    let root = TempDirGuard::new("item1");
    let db_dir = root.path().join("db");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("W74Item1Pass#2026!".to_string());

    let (live_pk_idxs, live_uq_idxs) = {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false, false))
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
                "CREATE TABLE w74_pk_tbl (id BIGINT PRIMARY KEY, name TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_w74_pk_id ON w74_pk_tbl (id);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE TABLE w74_uq_tbl (_id TEXT PRIMARY KEY, code BIGINT NOT NULL, label TEXT NOT NULL, UNIQUE (code));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_w74_uq_code ON w74_uq_tbl (code);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        session
            .query_with_language(
                "INSERT INTO w74_pk_tbl (id, name) VALUES (1, 'one'), (2, 'two');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO w74_uq_tbl (_id, code, label) VALUES ('r1', 100, 'c1'), ('r2', 200, 'c2');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let err_pk = session
            .query_with_language(
                "INSERT INTO w74_pk_tbl (id, name) VALUES (1, 'dup');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate PK must fail live");
        assert_eq!(err_pk.code, ErrorCode::AlreadyExists);

        let err_uq = session
            .query_with_language(
                "INSERT INTO w74_uq_tbl (_id, code, label) VALUES ('r_dup', 100, 'dup');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate UNIQUE must fail live");
        assert_eq!(err_uq.code, ErrorCode::AlreadyExists);

        let pk_idxs = index_summary(&engine, "w74_pk_tbl");
        let uq_idxs = index_summary(&engine, "w74_uq_tbl");
        assert_eq!(
            pk_idxs.get("pk_w74_pk_tbl_id"),
            Some(&(vec!["id".to_string()], true, true))
        );
        assert_eq!(
            pk_idxs.get("id"),
            Some(&(vec!["id".to_string()], true, true))
        );
        assert!(
            !uq_idxs.contains_key("pk_w74_uq_tbl__id"),
            "_id uses built-in document primary key and has no secondary pk_ index"
        );
        assert_eq!(
            uq_idxs.get("uq_w74_uq_tbl_code"),
            Some(&(vec!["code".to_string()], true, true))
        );
        assert_eq!(
            uq_idxs.get("code"),
            Some(&(vec!["code".to_string()], true, true))
        );
        assert_eq!(uq_idxs.len(), 2);

        drop(session);
        engine.shutdown_and_wait().await;
        (pk_idxs, uq_idxs)
    };

    // Confirm on-disk uncheckpointed WAL records constraint indexes as CreateCompositeIndex
    // under `idx_name` and explicit single-col indexes as legacy CreateIndex under `field`.
    let wal_entries = read_wal_entries(&db_dir, &key);
    let mut saw_pk_comp = false;
    let mut saw_uq_comp = false;
    let mut saw_pk_explicit = false;
    let mut saw_uq_explicit = false;
    for entry in &wal_entries {
        for op in &entry.ops {
            match op {
                StorageOp::CreateCompositeIndex {
                    collection,
                    name,
                    fields,
                    unique: true,
                } if collection == "w74_pk_tbl"
                    && name == "pk_w74_pk_tbl_id"
                    && fields == &vec!["id".to_string()] =>
                {
                    saw_pk_comp = true;
                }
                StorageOp::CreateCompositeIndex {
                    collection,
                    name,
                    fields,
                    unique: true,
                } if collection == "w74_uq_tbl"
                    && name == "uq_w74_uq_tbl_code"
                    && fields == &vec!["code".to_string()] =>
                {
                    saw_uq_comp = true;
                }
                StorageOp::CreateIndex {
                    collection,
                    field,
                    unique: true,
                } if collection == "w74_pk_tbl" && field == "id" => {
                    saw_pk_explicit = true;
                }
                StorageOp::CreateIndex {
                    collection,
                    field,
                    unique: true,
                } if collection == "w74_uq_tbl" && field == "code" => {
                    saw_uq_explicit = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_pk_comp && saw_uq_comp && saw_pk_explicit && saw_uq_explicit,
        "expected CreateCompositeIndex for PK/UNIQUE and CreateIndex for explicit single-col indexes"
    );

    // Phase A: uncheckpointed restart -> verify parity & duplicates -> insert -> checkpoint.
    // Phase B: checkpointed restart -> verify parity & duplicates -> insert.
    for (phase, expected_rows, do_checkpoint, new_id, new_code) in [
        ("uncheckpointed", 2usize, true, 3i64, 300i64),
        ("checkpointed", 3usize, false, 4i64, 400i64),
    ] {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false, false))
            .await
            .unwrap_or_else(|e| panic!("{phase} reopen failed: {e}"));
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        assert_eq!(
            index_summary(&engine, "w74_pk_tbl"),
            live_pk_idxs,
            "{phase}: w74_pk_tbl index parity mismatch"
        );
        assert_eq!(
            index_summary(&engine, "w74_uq_tbl"),
            live_uq_idxs,
            "{phase}: w74_uq_tbl index parity mismatch"
        );

        let pk_rows = rows_of(
            session
                .query_with_language(
                    "SELECT id FROM w74_pk_tbl ORDER BY id ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(
            pk_rows.len(),
            expected_rows,
            "{phase}: w74_pk_tbl row count"
        );

        let uq_rows = rows_of(
            session
                .query_with_language(
                    "SELECT code FROM w74_uq_tbl ORDER BY code ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(
            uq_rows.len(),
            expected_rows,
            "{phase}: w74_uq_tbl row count"
        );

        let dup_pk = session
            .query_with_language(
                "INSERT INTO w74_pk_tbl (id, name) VALUES (2, 'dup_after');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate PK must remain rejected");
        assert_eq!(dup_pk.code, ErrorCode::AlreadyExists);

        let dup_uq = session
            .query_with_language(
                "INSERT INTO w74_uq_tbl (_id, code, label) VALUES ('r_dup_after', 200, 'dup');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate UNIQUE must remain rejected");
        assert_eq!(dup_uq.code, ErrorCode::AlreadyExists);

        session
            .query_with_language(
                &format!("INSERT INTO w74_pk_tbl (id, name) VALUES ({new_id}, 'ok_{new_id}');"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                &format!(
                    "INSERT INTO w74_uq_tbl (_id, code, label) VALUES ('r_{new_id}', {new_code}, 'ok');"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        if do_checkpoint {
            session.checkpoint().await.unwrap();
        }
        drop(session);
        engine.shutdown_and_wait().await;
    }
}

/// Item 2: Composite `UNIQUE (a, b)` and composite `PRIMARY KEY (a, b)` alongside
/// single-column `UNIQUE (c)` + explicit `CREATE UNIQUE INDEX` (and non-unique `CREATE INDEX`).
#[tokio::test]
async fn w74_item2_composite_unique_and_single_col_unique_plus_explicit_index() {
    let root = TempDirGuard::new("item2");
    let db_dir = root.path().join("db");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("W74Item2Pass#2026!".to_string());

    let (live_mem, live_pair, live_trio) = {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false, false))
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
                "CREATE TABLE pair_keys (a BIGINT NOT NULL, b BIGINT NOT NULL, c TEXT NOT NULL, PRIMARY KEY (a, b), UNIQUE (c));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_pair_keys_c ON pair_keys (c);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        // Explicit non-unique CREATE INDEX over a column already protected by inline UNIQUE.
        session
            .query_with_language(
                "CREATE TABLE trio_mixed (_id TEXT PRIMARY KEY, tenant_id BIGINT NOT NULL, sku TEXT NOT NULL, barcode TEXT NOT NULL, UNIQUE (tenant_id, sku), UNIQUE (barcode));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE INDEX idx_trio_barcode_nonuq ON trio_mixed (barcode);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        session
            .query_with_language(
                "INSERT INTO memberships (_id, org_id, user_id, email) VALUES ('m1', 1, 10, 'a@ex.test'), ('m2', 1, 11, 'b@ex.test'), ('m3', 2, 10, 'c@ex.test');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO pair_keys (a, b, c) VALUES (1, 1, 'k1'), (1, 2, 'k2');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO trio_mixed (_id, tenant_id, sku, barcode) VALUES ('t1', 7, 'sku1', 'bc1'), ('t2', 7, 'sku2', 'bc2');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let mi = index_summary(&engine, "memberships");
        let pi = index_summary(&engine, "pair_keys");
        let ti = index_summary(&engine, "trio_mixed");
        assert!(mi.contains_key("uq_memberships_org_id_user_id"));
        assert!(mi.contains_key("uq_memberships_email"));
        assert!(mi.contains_key("email"));
        assert!(pi.contains_key("pk_pair_keys"));
        assert!(pi.contains_key("uq_pair_keys_c"));
        assert!(pi.contains_key("c"));
        assert_eq!(
            ti.get("uq_trio_mixed_tenant_id_sku"),
            Some(&(vec!["tenant_id".to_string(), "sku".to_string()], true, true))
        );
        assert_eq!(
            ti.get("uq_trio_mixed_barcode"),
            Some(&(vec!["barcode".to_string()], true, true))
        );
        assert_eq!(
            ti.get("barcode"),
            Some(&(vec!["barcode".to_string()], false, true))
        );

        drop(session);
        engine.shutdown_and_wait().await;
        (mi, pi, ti)
    };

    for (phase, do_checkpoint) in [("uncheckpointed", true), ("checkpointed", false)] {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false, false))
            .await
            .unwrap_or_else(|e| panic!("{phase} reopen failed: {e}"));
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        assert_eq!(index_summary(&engine, "memberships"), live_mem, "{phase}");
        assert_eq!(index_summary(&engine, "pair_keys"), live_pair, "{phase}");
        assert_eq!(index_summary(&engine, "trio_mixed"), live_trio, "{phase}");

        for (sql, label) in [
            (
                "INSERT INTO memberships (_id, org_id, user_id, email) VALUES ('m_dup1', 1, 10, 'fresh@ex.test');",
                "composite UNIQUE(org_id, user_id)",
            ),
            (
                "INSERT INTO memberships (_id, org_id, user_id, email) VALUES ('m_dup2', 9, 99, 'a@ex.test');",
                "single-col UNIQUE(email)",
            ),
            (
                "INSERT INTO pair_keys (a, b, c) VALUES (1, 2, 'fresh_k');",
                "composite PK(a, b)",
            ),
            (
                "INSERT INTO pair_keys (a, b, c) VALUES (9, 9, 'k1');",
                "single-col UNIQUE(c)",
            ),
            (
                "INSERT INTO trio_mixed (_id, tenant_id, sku, barcode) VALUES ('t_dup1', 7, 'sku1', 'bc_new');",
                "composite UNIQUE(tenant_id, sku)",
            ),
            (
                "INSERT INTO trio_mixed (_id, tenant_id, sku, barcode) VALUES ('t_dup2', 8, 'sku_new', 'bc1');",
                "single-col UNIQUE(barcode) alongside non-unique explicit index",
            ),
        ] {
            let err = match session
                .query_with_language(sql, Params::new(), QueryLanguage::Sql)
                .await
            {
                Ok(_) => panic!("{phase}: expected AlreadyExists for {label}"),
                Err(e) => e,
            };
            assert_eq!(err.code, ErrorCode::AlreadyExists, "{phase}: {label}");
        }

        if do_checkpoint {
            session.checkpoint().await.unwrap();
        }
        drop(session);
        engine.shutdown_and_wait().await;
    }
}

/// Item 3: Multiple uniquely named `CREATE [UNIQUE] INDEX` statements over the same column.
///
/// Honest behavior documented directly from `crates/varta-sql/src/lib.rs:1231`:
/// `let _idx_name = self.expect_ident("index name")?;` discards the SQL index identifier and
/// lowers every single-column `CREATE [UNIQUE] INDEX` to
/// `IrStatement::CreateIndex { collection: table, field: col, unique }`.
/// Consequently, `varta-core` keys explicit single-column indexes by column name (`field`)
/// rather than SQL index name, so a second uniquely named `CREATE [UNIQUE] INDEX` on the same
/// column returns `ErrorCode::AlreadyExists` consistently live AND across uncheckpointed
/// restart and checkpointed reopen. This test pins that exact honest contract without
/// changing `varta-sql`.
#[tokio::test]
async fn w74_item3_multiple_uniquely_named_indexes_same_column_honest_parity() {
    let root = TempDirGuard::new("item3");
    let db_dir = root.path().join("db");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("W74Item3Pass#2026!".to_string());

    let (live_u, live_n, live_pk) = {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false, false))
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
                "CREATE TABLE idx_dup_u (id BIGINT PRIMARY KEY, code TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE TABLE idx_dup_n (id BIGINT PRIMARY KEY, tag TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE TABLE idx_dup_pk (id BIGINT PRIMARY KEY, val TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        // First explicit index on each column succeeds and is stored under the column name.
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_code_first ON idx_dup_u (code);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE INDEX idx_tag_first ON idx_dup_n (tag);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        // Succeeds because RC10 stores the PK constraint index under `pk_idx_dup_pk_id`,
        // leaving column-name slot `id` free for the first explicit index.
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_pk_first ON idx_dup_pk (id);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        // Every subsequent uniquely named CREATE [UNIQUE] INDEX on the same column fails live
        // with AlreadyExists because `varta-sql/src/lib.rs:1231` discards `_idx_name`.
        for (sql, label) in [
            (
                "CREATE UNIQUE INDEX idx_code_second ON idx_dup_u (code);",
                "second unique on code",
            ),
            (
                "CREATE INDEX idx_code_third_nonuq ON idx_dup_u (code);",
                "non-unique after unique on code",
            ),
            (
                "CREATE INDEX idx_tag_second ON idx_dup_n (tag);",
                "second non-unique on tag",
            ),
            (
                "CREATE UNIQUE INDEX idx_tag_third_uq ON idx_dup_n (tag);",
                "unique after non-unique on tag",
            ),
            (
                "CREATE UNIQUE INDEX idx_pk_second ON idx_dup_pk (id);",
                "second explicit unique on PK id",
            ),
        ] {
            let err = match session
                .query_with_language(sql, Params::new(), QueryLanguage::Sql)
                .await
            {
                Ok(_) => panic!("expected live AlreadyExists for {label}"),
                Err(e) => e,
            };
            assert_eq!(err.code, ErrorCode::AlreadyExists, "{label}");
        }

        // Insert rows confirming unique vs non-unique semantics match the first index created.
        session
            .query_with_language(
                "INSERT INTO idx_dup_u (id, code) VALUES (1, 'c1');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let dup_code = session
            .query_with_language(
                "INSERT INTO idx_dup_u (id, code) VALUES (2, 'c1');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate code must fail live");
        assert_eq!(dup_code.code, ErrorCode::AlreadyExists);

        session
            .query_with_language(
                "INSERT INTO idx_dup_n (id, tag) VALUES (1, 'same'), (2, 'same');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let iu = index_summary(&engine, "idx_dup_u");
        let in_ = index_summary(&engine, "idx_dup_n");
        let ipk = index_summary(&engine, "idx_dup_pk");
        assert!(iu.contains_key("code") && !iu.contains_key("idx_code_first"));
        assert!(in_.contains_key("tag") && !in_.contains_key("idx_tag_first"));
        assert!(
            ipk.contains_key("pk_idx_dup_pk_id")
                && ipk.contains_key("id")
                && !ipk.contains_key("idx_pk_first")
        );
        assert_eq!(
            iu.get("code"),
            Some(&(vec!["code".to_string()], true, true))
        );
        assert_eq!(
            in_.get("tag"),
            Some(&(vec!["tag".to_string()], false, true))
        );

        drop(session);
        engine.shutdown_and_wait().await;
        (iu, in_, ipk)
    };

    // Confirm failed DDL did not poison WAL and exact live behavior holds across both
    // uncheckpointed restart and checkpointed reopen.
    for (phase, do_checkpoint, next_n_id) in [
        ("uncheckpointed", true, 3i64),
        ("checkpointed", false, 4i64),
    ] {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false, false))
            .await
            .unwrap_or_else(|e| panic!("{phase} reopen failed: {e}"));
        engine.bootstrap_owner("owner", &pass).unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        assert_eq!(index_summary(&engine, "idx_dup_u"), live_u, "{phase}");
        assert_eq!(index_summary(&engine, "idx_dup_n"), live_n, "{phase}");
        assert_eq!(index_summary(&engine, "idx_dup_pk"), live_pk, "{phase}");

        for sql in [
            "CREATE UNIQUE INDEX idx_code_retry ON idx_dup_u (code);",
            "CREATE INDEX idx_tag_retry ON idx_dup_n (tag);",
            "CREATE UNIQUE INDEX idx_pk_retry ON idx_dup_pk (id);",
        ] {
            let err = match session
                .query_with_language(sql, Params::new(), QueryLanguage::Sql)
                .await
            {
                Ok(_) => panic!("{phase}: expected AlreadyExists for {sql}"),
                Err(e) => e,
            };
            assert_eq!(err.code, ErrorCode::AlreadyExists, "{phase}: {sql}");
        }

        let dup_code = session
            .query_with_language(
                "INSERT INTO idx_dup_u (id, code) VALUES (99, 'c1');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("duplicate code must remain rejected");
        assert_eq!(dup_code.code, ErrorCode::AlreadyExists);

        session
            .query_with_language(
                &format!("INSERT INTO idx_dup_n (id, tag) VALUES ({next_n_id}, 'same');"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        if do_checkpoint {
            session.checkpoint().await.unwrap();
        }
        drop(session);
        engine.shutdown_and_wait().await;
    }
}

/// Item 4: Real OS child-process `SIGKILL` (signal 9) recovery with zero graceful shutdown
/// on a schema combining single-column `PK`, single-column `UNIQUE`, composite `UNIQUE`,
/// composite `PK`, explicit `CREATE UNIQUE INDEX`, and explicit non-unique `CREATE INDEX`.
#[tokio::test]
async fn w74_item4_sigkill_uncheckpointed_mixed_unique_recovery() {
    if let Some(child_dir) = std::env::var_os(ENV_CHILD_DIR) {
        let key_hex = std::env::var(ENV_KEY_HEX).expect("key hex must be set for child");
        let key = decode_key_hex(&key_hex);
        run_sigkill_child(PathBuf::from(child_dir), key).await;
    }

    let root = TempDirGuard::new("item4_sigkill");
    let db_dir = root.path().to_path_buf();
    let key = EncryptionKey::generate();
    let key_hex = encode_key_hex(&key);
    let pass = SecretString::new("W74SigkillOwner#2026!".to_string());

    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args(["--exact", SIGKILL_TEST_FN, "--nocapture"])
        .env(ENV_CHILD_DIR, &db_dir)
        .env(ENV_KEY_HEX, &key_hex)
        .spawn()
        .unwrap();

    let marker_raw = wait_for_marker(&db_dir, &mut child, Duration::from_secs(30));
    let marker: serde_json::Value = serde_json::from_str(&marker_raw).unwrap();
    let ack_seq = marker["latest_commit_seq"].as_u64().unwrap();
    assert!(ack_seq >= 15, "expected >=15 commits, got {ack_seq}");
    let live_indexes: BTreeMap<String, IndexMap> =
        serde_json::from_value(marker["live_indexes"].clone()).unwrap();

    // Real abrupt termination (SIGKILL / signal 9), zero graceful shutdown.
    child.kill().unwrap();
    let exit_status = child.wait().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(exit_status.signal(), Some(9));
    }

    let engine = Engine::open(disk_cfg(db_dir.clone(), key, false, true))
        .await
        .expect("reopen after SIGKILL with uncheckpointed mixed unique indexes must succeed");
    assert!(
        engine
            .bootstrap_owner("attacker", &SecretString::new("Attacker#2026!"))
            .is_err(),
        "durable VDBSECC2 catalog must block bootstrap_owner takeover after SIGKILL"
    );
    let session = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    for (table, expected_map) in &live_indexes {
        assert_eq!(
            &index_summary(&engine, table),
            expected_map,
            "SIGKILL index-map parity mismatch on {table}"
        );
    }

    for table in ["s_pk", "s_mix", "s_comp_pk"] {
        let rows = rows_of(
            session
                .query_with_language(
                    &format!("SELECT * FROM {table};"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(rows.len(), 5, "SIGKILL row count mismatch on {table}");
    }

    for (sql, label) in [
        (
            "INSERT INTO s_pk (id, name, label) VALUES (3, 'dup', 'shared');",
            "single-col PK",
        ),
        (
            "INSERT INTO s_mix (_id, tenant_id, ext_key, slug) VALUES ('m_dup1', 2, 'k_1', 'fresh_slug');",
            "composite UNIQUE(tenant_id, ext_key)",
        ),
        (
            "INSERT INTO s_mix (_id, tenant_id, ext_key, slug) VALUES ('m_dup2', 99, 'k_new', 'slug_4');",
            "single-col UNIQUE(slug)",
        ),
        (
            "INSERT INTO s_comp_pk (part_a, part_b, token) VALUES (1, 2, 'tok_fresh');",
            "composite PK(part_a, part_b)",
        ),
        (
            "INSERT INTO s_comp_pk (part_a, part_b, token) VALUES (9, 9, 'tok_5');",
            "single-col UNIQUE(token)",
        ),
    ] {
        let err = match session
            .query_with_language(sql, Params::new(), QueryLanguage::Sql)
            .await
        {
            Ok(_) => panic!("SIGKILL: expected AlreadyExists for {label}"),
            Err(e) => e,
        };
        assert_eq!(err.code, ErrorCode::AlreadyExists, "SIGKILL: {label}");
    }

    // Valid fresh inserts (including duplicate value on non-unique `label` index) succeed.
    session
        .query_with_language(
            "INSERT INTO s_pk (id, name, label) VALUES (6, 'n_6', 'shared');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    drop(session);
    engine.shutdown_and_wait().await;
}

/// Item 5: Encrypted `VDBK` v2 backup taken while uncheckpointed + targeted
/// `restore_pitr_to_commit_seq` using 4 distinct encryption keys, verifying `VDBSECC2`
/// security catalog preservation, RBAC/disabled-user checks, wrong-key fail-closed controls,
/// exact index-name parity, rollback precision, and duplicate constraint rejection.
#[tokio::test]
async fn w74_item5_encrypted_vdbk_v2_backup_and_uncheckpointed_pitr_distinct_keys() {
    let root = TempDirGuard::new("item5_vdbk_pitr");
    let live_dir = root.path().join("live");
    let bak_dir = root.path().join("backup_v2");
    let rst_bad_key = root.path().join("rst_bad_key");
    let rst_mid = root.path().join("pitr_mid");
    let rst_latest = root.path().join("pitr_latest");

    let live_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let mid_key = EncryptionKey::generate();
    let latest_key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    assert_ne!(live_key.as_bytes(), bak_key.as_bytes());
    assert_ne!(bak_key.as_bytes(), mid_key.as_bytes());
    assert_ne!(mid_key.as_bytes(), latest_key.as_bytes());
    assert_ne!(live_key.as_bytes(), mid_key.as_bytes());

    let owner_pass = SecretString::new("W74PitrOwner#2026!".to_string());
    let reader_pass = SecretString::new("W74PitrReader#2026!".to_string());
    let disabled_pass = SecretString::new("W74PitrDisabled#2026!".to_string());

    let (live_sites, live_pairs, cseq_mid, cseq_latest) = {
        let engine = Engine::open(disk_cfg(live_dir.clone(), live_key.clone(), false, true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &owner_pass).unwrap();
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pass.clone(),
            })
            .await
            .unwrap();

        owner
            .create_user(
                "reader_u",
                &reader_pass,
                BTreeMap::from([("w74_sites".to_string(), BTreeSet::from([Permission::Read]))]),
            )
            .unwrap();
        owner
            .create_user(
                "disabled_u",
                &disabled_pass,
                BTreeMap::from([("w74_sites".to_string(), BTreeSet::from([Permission::Read]))]),
            )
            .unwrap();
        owner.disable_user("disabled_u").unwrap();

        owner
            .query_with_language(
                "CREATE TABLE w74_sites (id BIGINT PRIMARY KEY, code TEXT NOT NULL, UNIQUE (code));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE UNIQUE INDEX idx_w74_sites_id ON w74_sites (id);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE UNIQUE INDEX idx_w74_sites_code ON w74_sites (code);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE TABLE w74_pairs (_id TEXT PRIMARY KEY, org_id BIGINT NOT NULL, ext_id BIGINT NOT NULL, UNIQUE (org_id, ext_id));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        owner
            .query_with_language(
                "INSERT INTO w74_sites (id, code) VALUES (1, 'alpha');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO w74_pairs (_id, org_id, ext_id) VALUES ('p1', 10, 1);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let mid = engine.metrics().latest_commit_seq;

        owner
            .query_with_language(
                "INSERT INTO w74_sites (id, code) VALUES (2, 'beta');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO w74_pairs (_id, org_id, ext_id) VALUES ('p2', 10, 2);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let latest = engine.metrics().latest_commit_seq;
        assert!(latest > mid);

        let si = index_summary(&engine, "w74_sites");
        let pi = index_summary(&engine, "w74_pairs");

        // Backup while STILL uncheckpointed with distinct backup_key.
        owner
            .backup(&bak_dir, Some(bak_key.clone()), false)
            .await
            .unwrap();

        drop(owner);
        engine.shutdown_and_wait().await;
        (si, pi, mid, latest)
    };

    // Confirm backup artifact is authentic chunked VDBK v2 with WAL archive + security catalog.
    let manifest = read_backup_manifest_v2(&bak_dir, Some(&AeadCipher::new(&bak_key))).unwrap();
    assert_eq!(manifest.format_version, BACKUP_FORMAT_CHUNKED_V2);
    assert!(manifest.encrypted);
    assert_eq!(
        manifest.wal_archive_file.as_deref(),
        Some("wal_archive.log")
    );
    assert!(manifest.has_security_catalog);
    assert!(!manifest.chunks.is_empty());
    let first_chunk = fs::read(bak_dir.join(&manifest.chunks[0].file_name)).unwrap();
    assert_eq!(&first_chunk[..4], &MAGIC_BACKUP_CHUNK);

    // Negative control: wrong backup_key must fail closed without publishing manifest.vdb.
    assert!(
        restore_pitr_to_commit_seq(
            &bak_dir,
            &rst_bad_key,
            Some(&wrong_key),
            Some(&mid_key),
            cseq_mid,
            false,
        )
        .is_err(),
        "wrong backup_key must fail PITR restore"
    );
    assert!(!rst_bad_key.join("manifest.vdb").exists());

    for (label, target_dir, target_key, target_seq, expected_rows, allow_beta_insert) in [
        ("mid", &rst_mid, &mid_key, cseq_mid, 1usize, true),
        (
            "latest",
            &rst_latest,
            &latest_key,
            cseq_latest,
            2usize,
            false,
        ),
    ] {
        assert_eq!(
            restore_pitr_to_commit_seq(
                &bak_dir,
                target_dir,
                Some(&bak_key),
                Some(target_key),
                target_seq,
                false,
            )
            .unwrap(),
            target_seq
        );

        // Verify authentic VDBSECC2 security catalog was re-sealed under target_key.
        assert!(target_dir.join(SECURITY_CATALOG_INIT_MARKER).exists());
        let loaded = SecurityManager::load_encrypted_catalog_any(
            SecurityConfig::default(),
            &target_dir.join(SECURITY_CATALOG_FILE),
            target_key,
            SECURITY_CATALOG_V2_FORMAT_VERSION,
        )
        .unwrap();
        assert_eq!(loaded.format_version, SECURITY_CATALOG_V2_FORMAT_VERSION);

        // Negative control: wrong target_key fails closed on Engine::open.
        assert!(
            Engine::open(disk_cfg(target_dir.clone(), wrong_key.clone(), false, true))
                .await
                .is_err(),
            "{label}: wrong target_key must fail Engine::open"
        );

        let engine = Engine::open(disk_cfg(
            target_dir.clone(),
            target_key.clone(),
            false,
            true,
        ))
        .await
        .unwrap();

        // Takeover and disabled user MUST remain rejected.
        assert!(
            engine
                .bootstrap_owner("attacker", &SecretString::new("Attacker#2026!"))
                .is_err(),
            "{label}: bootstrap_owner takeover must fail"
        );
        assert!(
            engine
                .authenticate(Credentials {
                    username: "disabled_u".to_string(),
                    password: disabled_pass.clone(),
                })
                .await
                .is_err(),
            "{label}: disabled user must fail authentication"
        );

        // Reader can SELECT but cannot INSERT (RBAC preserved across PITR).
        let reader = engine
            .authenticate(Credentials {
                username: "reader_u".to_string(),
                password: reader_pass.clone(),
            })
            .await
            .unwrap();
        let reader_rows = rows_of(
            reader
                .query_with_language(
                    "SELECT id FROM w74_sites ORDER BY id ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(reader_rows.len(), expected_rows, "{label}: reader rows");
        let rbac_err = reader
            .query_with_language(
                "INSERT INTO w74_sites (id, code) VALUES (99, 'unauth');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("reader write must be forbidden");
        assert_eq!(rbac_err.code, ErrorCode::Forbidden);
        drop(reader);

        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: owner_pass.clone(),
            })
            .await
            .unwrap();

        assert_eq!(index_summary(&engine, "w74_sites"), live_sites, "{label}");
        assert_eq!(index_summary(&engine, "w74_pairs"), live_pairs, "{label}");

        let pair_rows = rows_of(
            owner
                .query_with_language(
                    "SELECT _id FROM w74_pairs ORDER BY _id ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(pair_rows.len(), expected_rows, "{label}: pair rows");

        for (sql, desc) in [
            (
                "INSERT INTO w74_sites (id, code) VALUES (1, 'dup_pk');",
                "PK id",
            ),
            (
                "INSERT INTO w74_sites (id, code) VALUES (50, 'alpha');",
                "UNIQUE code",
            ),
            (
                "INSERT INTO w74_pairs (_id, org_id, ext_id) VALUES ('p_dup', 10, 1);",
                "composite UNIQUE(org_id, ext_id)",
            ),
        ] {
            let err = match owner
                .query_with_language(sql, Params::new(), QueryLanguage::Sql)
                .await
            {
                Ok(_) => panic!("{label}: expected AlreadyExists for {desc}"),
                Err(e) => e,
            };
            assert_eq!(err.code, ErrorCode::AlreadyExists, "{label}: {desc}");
        }

        // Exact rollback boundary check on (2, 'beta').
        let beta_res = owner
            .query_with_language(
                "INSERT INTO w74_sites (id, code) VALUES (2, 'beta');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await;
        if allow_beta_insert {
            beta_res.expect("mid PITR restore must have rolled back id=2/'beta'");
        } else {
            assert_eq!(
                beta_res
                    .expect_err("latest PITR restore must retain id=2/'beta'")
                    .code,
                ErrorCode::AlreadyExists
            );
        }

        drop(owner);
        engine.shutdown_and_wait().await;
    }
}

/// Item 6: Checkpointed recovery + encrypted reopen (with wrong-key fail-closed check),
/// subsequent uncheckpointed WAL replay on top of checkpoint, duplicate constraint rejection,
/// and exact live-vs-replayed catalog index-map parity.
#[tokio::test]
async fn w74_item6_checkpointed_recovery_encrypted_reopen_and_index_parity() {
    let root = TempDirGuard::new("item6_ckpt_enc");
    let db_dir = root.path().join("db");
    let key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let pass = SecretString::new("W74Item6Pass#2026!".to_string());

    let live_maps = {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false, true))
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
                "CREATE TABLE c_accounts (id BIGINT PRIMARY KEY, email TEXT NOT NULL, note TEXT NOT NULL, UNIQUE (email));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_c_accounts_id ON c_accounts (id);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_c_accounts_email ON c_accounts (email);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE INDEX idx_c_accounts_note ON c_accounts (note);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE TABLE c_links (_id TEXT PRIMARY KEY, src BIGINT NOT NULL, dst BIGINT NOT NULL, slug TEXT NOT NULL, UNIQUE (src, dst), UNIQUE (slug));",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "CREATE UNIQUE INDEX idx_c_links_slug ON c_links (slug);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        session
            .query_with_language(
                "INSERT INTO c_accounts (id, email, note) VALUES (1, 'one@ex.test', 'n'), (2, 'two@ex.test', 'n');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO c_links (_id, src, dst, slug) VALUES ('l1', 1, 2, 's1');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let maps = BTreeMap::from([
            (
                "c_accounts".to_string(),
                index_summary(&engine, "c_accounts"),
            ),
            ("c_links".to_string(), index_summary(&engine, "c_links")),
        ]);

        // Checkpoint before clean shutdown.
        session.checkpoint().await.unwrap();
        drop(session);
        engine.shutdown_and_wait().await;
        maps
    };

    // Wrong key must fail closed on encrypted checkpointed reopen.
    assert!(
        Engine::open(disk_cfg(db_dir.clone(), wrong_key, false, true))
            .await
            .is_err(),
        "wrong encryption key must fail reopen after checkpoint"
    );

    // Reopen 1: straight from encrypted checkpoint; assert parity + dup rejections + add post-ckpt DML.
    {
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false, true))
            .await
            .unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass.clone(),
            })
            .await
            .unwrap();

        for (table, expected) in &live_maps {
            assert_eq!(
                &index_summary(&engine, table),
                expected,
                "ckpt reopen: {table}"
            );
        }
        for (sql, desc) in [
            (
                "INSERT INTO c_accounts (id, email, note) VALUES (1, 'new@ex.test', 'n');",
                "PK id",
            ),
            (
                "INSERT INTO c_accounts (id, email, note) VALUES (9, 'two@ex.test', 'n');",
                "UNIQUE email",
            ),
            (
                "INSERT INTO c_links (_id, src, dst, slug) VALUES ('l_dup1', 1, 2, 's_new');",
                "composite UNIQUE(src, dst)",
            ),
            (
                "INSERT INTO c_links (_id, src, dst, slug) VALUES ('l_dup2', 5, 6, 's1');",
                "UNIQUE slug",
            ),
        ] {
            let err = match session
                .query_with_language(sql, Params::new(), QueryLanguage::Sql)
                .await
            {
                Ok(_) => panic!("ckpt reopen: expected AlreadyExists for {desc}"),
                Err(e) => e,
            };
            assert_eq!(err.code, ErrorCode::AlreadyExists, "ckpt reopen: {desc}");
        }

        // Write post-checkpoint DML and shut down WITHOUT a second checkpoint.
        session
            .query_with_language(
                "INSERT INTO c_accounts (id, email, note) VALUES (3, 'three@ex.test', 'n');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO c_links (_id, src, dst, slug) VALUES ('l2', 2, 3, 's2');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        drop(session);
        engine.shutdown_and_wait().await;
    }

    // Reopen 2: mixed checkpoint + uncheckpointed WAL replay.
    {
        let engine = Engine::open(disk_cfg(db_dir, key, false, true))
            .await
            .unwrap();
        let session = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();

        for (table, expected) in &live_maps {
            assert_eq!(
                &index_summary(&engine, table),
                expected,
                "ckpt+wal reopen: {table}"
            );
        }

        assert_eq!(
            rows_of(
                session
                    .query_with_language(
                        "SELECT id FROM c_accounts ORDER BY id ASC;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap()
            )
            .len(),
            3
        );
        assert_eq!(
            rows_of(
                session
                    .query_with_language(
                        "SELECT _id FROM c_links ORDER BY _id ASC;",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap()
            )
            .len(),
            2
        );

        let dup_post = session
            .query_with_language(
                "INSERT INTO c_accounts (id, email, note) VALUES (4, 'three@ex.test', 'n');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("post-checkpoint row must remain unique after WAL replay");
        assert_eq!(dup_post.code, ErrorCode::AlreadyExists);

        drop(session);
        engine.shutdown_and_wait().await;
    }
}

/// Item 7: Legacy `StorageOp::CreateIndex` compatibility & fail-closed RC9-style defective
/// uncheckpointed WAL rejections. Proves RC10 never indiscriminately suppresses `AlreadyExists`.
#[tokio::test]
async fn w74_item7_legacy_create_index_compat_and_rc9_defective_wal_fails_closed() {
    let root = TempDirGuard::new("item7_legacy");
    let pos_dir = root.path().join("pos_legacy");
    let neg_dup_dir = root.path().join("neg_dup_same_flag");
    let neg_mismatch_dir = root.path().join("neg_dup_mismatch_flag");
    let neg_rc9_pk_dir = root.path().join("neg_rc9_pk_collision");
    let neg_comp_dup_dir = root.path().join("neg_comp_dup");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("W74Item7Pass#2026!".to_string());

    // Build uncheckpointed base DB.
    {
        let engine = Engine::open(disk_cfg(pos_dir.clone(), key.clone(), false, false))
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
                "CREATE TABLE legacy_t (id BIGINT PRIMARY KEY, code TEXT NOT NULL, note TEXT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        session
            .query_with_language(
                "INSERT INTO legacy_t (id, code, note) VALUES (1, 'x', 'same'), (2, 'y', 'same');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        drop(session);
        engine.shutdown_and_wait().await;
    }

    clone_files(&pos_dir, &neg_dup_dir);
    clone_files(&pos_dir, &neg_mismatch_dir);
    clone_files(&pos_dir, &neg_rc9_pk_dir);
    clone_files(&pos_dir, &neg_comp_dup_dir);

    let append_ops = |dir: &Path, ops_list: Vec<StorageOp>| {
        let dcfg = DiskConfig {
            encryption_key: Some(key.clone()),
            group_commit: None,
            ..DiskConfig::default()
        };
        let (mut journal, _rec) = DiskJournal::open(dir, &dcfg).unwrap();
        for op in ops_list {
            let next_seq = journal.last_seq().saturating_add(1);
            journal
                .append_commit(&WalEntry {
                    seq: next_seq,
                    txn_id: *Uuid::new_v4().as_bytes(),
                    commit_seq: None,
                    ops: vec![op],
                })
                .unwrap();
        }
    };

    // Positive: single legacy unique CreateIndex + single legacy non-unique CreateIndex on distinct fields.
    append_ops(
        &pos_dir,
        vec![
            StorageOp::CreateIndex {
                collection: "legacy_t".to_string(),
                field: "code".to_string(),
                unique: true,
            },
            StorageOp::CreateIndex {
                collection: "legacy_t".to_string(),
                field: "note".to_string(),
                unique: false,
            },
        ],
    );

    // Negative A: two legacy StorageOp::CreateIndex frames for identical (collection, field, unique=true).
    append_ops(
        &neg_dup_dir,
        vec![
            StorageOp::CreateIndex {
                collection: "legacy_t".to_string(),
                field: "code".to_string(),
                unique: true,
            },
            StorageOp::CreateIndex {
                collection: "legacy_t".to_string(),
                field: "code".to_string(),
                unique: true,
            },
        ],
    );

    // Negative B: two legacy StorageOp::CreateIndex frames for same (collection, field) with mismatched unique flag.
    append_ops(
        &neg_mismatch_dir,
        vec![
            StorageOp::CreateIndex {
                collection: "legacy_t".to_string(),
                field: "code".to_string(),
                unique: true,
            },
            StorageOp::CreateIndex {
                collection: "legacy_t".to_string(),
                field: "code".to_string(),
                unique: false,
            },
        ],
    );

    // Negative C: realistic RC9-style defective uncheckpointed WAL where CREATE TABLE (PK id)
    // emitted StorageOp::CreateIndex(id) AND CREATE UNIQUE INDEX emitted a second
    // StorageOp::CreateIndex(id) for the same (collection, field).
    append_ops(
        &neg_rc9_pk_dir,
        vec![
            StorageOp::CreateCollection {
                name: "rc9_sites".to_string(),
                schema: None,
            },
            StorageOp::CreateIndex {
                collection: "rc9_sites".to_string(),
                field: "id".to_string(),
                unique: true,
            },
            StorageOp::CreateIndex {
                collection: "rc9_sites".to_string(),
                field: "id".to_string(),
                unique: true,
            },
        ],
    );

    // Negative D: duplicate StorageOp::CreateCompositeIndex frames with identical (collection, name).
    append_ops(
        &neg_comp_dup_dir,
        vec![
            StorageOp::CreateCompositeIndex {
                collection: "legacy_t".to_string(),
                name: "uq_dup_comp".to_string(),
                fields: vec!["code".to_string(), "note".to_string()],
                unique: true,
            },
            StorageOp::CreateCompositeIndex {
                collection: "legacy_t".to_string(),
                name: "uq_dup_comp".to_string(),
                fields: vec!["code".to_string(), "note".to_string()],
                unique: true,
            },
        ],
    );

    // Verify positive replay.
    {
        let engine = Engine::open(disk_cfg(pos_dir, key.clone(), false, false))
            .await
            .expect("single legacy CreateIndex entries must remain replay-compatible");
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
        assert_eq!(
            idxs.get("note"),
            Some(&(vec!["note".to_string()], false, true))
        );

        let dup_code = session
            .query_with_language(
                "INSERT INTO legacy_t (id, code, note) VALUES (3, 'x', 'same');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .expect_err("replayed legacy unique index must reject duplicate code");
        assert_eq!(dup_code.code, ErrorCode::AlreadyExists);

        session
            .query_with_language(
                "INSERT INTO legacy_t (id, code, note) VALUES (3, 'z', 'same');",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        drop(session);
        engine.shutdown_and_wait().await;
    }

    // Verify every negative defective WAL fails closed with AlreadyExists.
    for (dir, label, expected_substr) in [
        (
            &neg_dup_dir,
            "duplicate legacy CreateIndex",
            "legacy_t.code",
        ),
        (
            &neg_mismatch_dir,
            "mismatched-flag duplicate legacy CreateIndex",
            "legacy_t.code",
        ),
        (
            &neg_rc9_pk_dir,
            "RC9-style PK+explicit CreateIndex collision",
            "rc9_sites.id",
        ),
        (
            &neg_comp_dup_dir,
            "duplicate CreateCompositeIndex",
            "uq_dup_comp",
        ),
    ] {
        let err = match Engine::open(disk_cfg(dir.clone(), key.clone(), false, false)).await {
            Ok(_) => panic!("{label} must fail closed with AlreadyExists"),
            Err(e) => e,
        };
        assert_eq!(err.code, ErrorCode::AlreadyExists, "{label}: {err}");
        assert!(
            err.message.contains(expected_substr),
            "{label}: expected error mentioning '{expected_substr}', got: {}",
            err.message
        );
    }
}

/// Wave 89 Track F: `CREATE [UNIQUE] INDEX IF NOT EXISTS` idempotency, WAL deduplication,
/// and fail-closed mismatch handling without changing `StorageOp::CreateIndex` format.
#[tokio::test]
async fn w89_create_index_if_not_exists_idempotent_wal_and_fail_closed_mismatch() {
    let root = TempDirGuard::new("w89_idx_ine");
    let db_dir = root.path().join("db");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("W89IdxInePass#2026!".to_string());

    let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false, false))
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
            "CREATE TABLE w89_users (id BIGINT PRIMARY KEY, email TEXT, tag TEXT, label TEXT);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // First CREATE UNIQUE INDEX IF NOT EXISTS emits exactly 1 StorageOp::CreateIndex.
    session
        .query_with_language(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_w89_email ON w89_users (email);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // Repeat with same or different index name succeeds idempotently.
    session
        .query_with_language(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_w89_email ON w89_users (email);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_w89_email_alias ON w89_users (email);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Negative: omitting IF NOT EXISTS still fails with AlreadyExists.
    let dup_err = session
        .query_with_language(
            "CREATE UNIQUE INDEX idx_w89_email ON w89_users (email);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(dup_err.code, ErrorCode::AlreadyExists, "{dup_err}");

    // Negative: mismatching unique flag (unique=false vs existing unique=true) fails closed.
    let mismatch_unique_err = session
        .query_with_language(
            "CREATE INDEX IF NOT EXISTS idx_w89_email ON w89_users (email);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(
        mismatch_unique_err.code,
        ErrorCode::AlreadyExists,
        "{mismatch_unique_err}"
    );

    // Non-unique CREATE INDEX IF NOT EXISTS + mismatching UNIQUE fails closed too.
    session
        .query_with_language(
            "CREATE INDEX IF NOT EXISTS idx_w89_label ON w89_users (label);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    session
        .query_with_language(
            "CREATE INDEX IF NOT EXISTS idx_w89_label ON w89_users (label);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let mismatch_nonunique_err = session
        .query_with_language(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_w89_label ON w89_users (label);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(
        mismatch_nonunique_err.code,
        ErrorCode::AlreadyExists,
        "{mismatch_nonunique_err}"
    );

    // Count exact StorageOp::CreateIndex WAL frames: must be 1 for email and 1 for label.
    let wal_entries = read_wal_entries(&db_dir, &key);
    let email_wal_count = wal_entries
        .iter()
        .flat_map(|e| e.ops.iter())
        .filter(|op| {
            matches!(
                op,
                StorageOp::CreateIndex {
                    collection,
                    field,
                    unique: true,
                } if collection == "w89_users" && field == "email"
            )
        })
        .count();
    let label_wal_count = wal_entries
        .iter()
        .flat_map(|e| e.ops.iter())
        .filter(|op| {
            matches!(
                op,
                StorageOp::CreateIndex {
                    collection,
                    field,
                    unique: false,
                } if collection == "w89_users" && field == "label"
            )
        })
        .count();
    assert_eq!(
        email_wal_count, 1,
        "repeat CREATE UNIQUE INDEX IF NOT EXISTS must not emit duplicate WAL frames"
    );
    assert_eq!(
        label_wal_count, 1,
        "repeat CREATE INDEX IF NOT EXISTS must not emit duplicate WAL frames"
    );

    drop(session);
    engine.shutdown_and_wait().await;
    drop(engine);

    // Negative: column-list mismatch when existing index under key `tag` is composite `[tag, label]`.
    let dcfg = DiskConfig {
        encryption_key: Some(key.clone()),
        group_commit: None,
        ..DiskConfig::default()
    };
    let (mut journal, _rec) = DiskJournal::open(&db_dir, &dcfg).unwrap();
    let next_seq = journal.last_seq().saturating_add(1);
    journal
        .append_commit(&WalEntry {
            seq: next_seq,
            txn_id: *Uuid::new_v4().as_bytes(),
            commit_seq: None,
            ops: vec![StorageOp::CreateCompositeIndex {
                collection: "w89_users".to_string(),
                name: "tag".to_string(),
                fields: vec!["tag".to_string(), "label".to_string()],
                unique: true,
            }],
        })
        .unwrap();
    drop(journal);

    let engine = Engine::open(disk_cfg(db_dir, key, false, false))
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
    let mismatch_cols_err = session
        .query_with_language(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_w89_tag ON w89_users (tag);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(
        mismatch_cols_err.code,
        ErrorCode::AlreadyExists,
        "{mismatch_cols_err}"
    );

    drop(session);
    engine.shutdown_and_wait().await;
}
