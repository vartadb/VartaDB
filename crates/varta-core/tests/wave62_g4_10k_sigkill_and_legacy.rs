//! Wave 62 Workstream 1 & 2: G4 Atomic WAL Payload Fingerprints, Fail-Closed Legacy Recovery,
//! and 10,000 Individually Acknowledged Transactions Real `SIGKILL` Crash Oracle (`ADR-0028`).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::{
    format::crc32_ieee, write_checkpoint_artifact, CheckpointState, DiskConfig, DiskJournal,
    StorageOp, WalEntry,
};
use varta_types::{Document, ErrorCode, Limits, RecordId, Value};

const TEST_10K_NAME: &str = "wave62_g4_10k_individual_request_ids_real_sigkill_oracle";
const TEST_TAIL_NAME: &str =
    "wave62_wal_tail_payload_fingerprint_survives_sigkill_before_checkpoint";
const ENV_MODE: &str = "VARTA_W62_G4_MODE";
const ENV_DIR: &str = "VARTA_W62_G4_DIR";
const ENV_KEY: &str = "VARTA_W62_G4_KEY";
const ENV_ACK: &str = "VARTA_W62_G4_ACK";
const ENV_TARGET: &str = "VARTA_W62_G4_TARGET_TXNS";
const DEFAULT_TARGET_10K: i64 = 10_000;
const INITIAL_BALANCE: i64 = 1_000;
const NUM_ACCOUNTS: i64 = 200;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_w62_g4_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn load_or_create_key(path: &Path) -> EncryptionKey {
    if path.exists() {
        let raw = fs::read(path).unwrap();
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&raw);
        return EncryptionKey::from_bytes(bytes);
    }
    let key = EncryptionKey::generate();
    fs::write(path, key.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    key
}

fn disk_cfg(
    dir: PathBuf,
    key: EncryptionKey,
    auto_lifecycle: bool,
    concurrent_checkpoint: bool,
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
            auto_maintenance: auto_lifecycle,
            concurrent_checkpoint,
            maintenance_interval_ms: 25,
            gc_min_interval_ms: 50,
            checkpoint_wal_bytes_threshold: 256 * 1024,
        },
        ..EngineConfig::default()
    }
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows, got {other:?}"),
    }
}

/// Framed CRC32-protected ACKV1 ledger line so a truncated trailing line at `SIGKILL`
/// is distinguished from corruption in any earlier committed frame.
fn write_framed_line(writer: &mut BufWriter<File>, payload: &str, sync: bool) {
    let crc = crc32_ieee(payload.as_bytes());
    writeln!(writer, "ACKV1|{crc:08x}|{payload}").unwrap();
    writer.flush().unwrap();
    if sync {
        writer.get_ref().sync_data().unwrap();
    }
}

#[derive(Debug, Clone)]
struct AckRecord {
    req_id: String,
    tx_num: i64,
    commit_seq: u64,
    acct_id: String,
    amount: i64,
}

fn parse_framed_ledger(path: &Path) -> (Vec<AckRecord>, BTreeMap<i64, String>, usize) {
    let raw = fs::read_to_string(path).unwrap_or_default();
    let mut acks = Vec::new();
    let mut intents = BTreeMap::new();
    let mut truncated_tail = 0usize;
    let total_lines = raw.lines().count();
    for (idx, line) in raw.lines().enumerate() {
        let Some(rest) = line.strip_prefix("ACKV1|") else {
            if idx + 1 == total_lines && !raw.ends_with('\n') {
                truncated_tail += 1;
                break;
            }
            panic!("corrupt non-trailing ledger line {idx}: {line:?}");
        };
        let Some((crc_hex, payload)) = rest.split_once('|') else {
            if idx + 1 == total_lines && !raw.ends_with('\n') {
                truncated_tail += 1;
                break;
            }
            panic!("malformed non-trailing ledger frame {idx}: {line:?}");
        };
        let expected_crc = u32::from_str_radix(crc_hex, 16).unwrap_or_else(|_| {
            panic!("invalid crc hex on line {idx}: {crc_hex:?}");
        });
        let actual_crc = crc32_ieee(payload.as_bytes());
        if actual_crc != expected_crc {
            if idx + 1 == total_lines && !raw.ends_with('\n') {
                truncated_tail += 1;
                break;
            }
            panic!("CRC mismatch on non-trailing ledger line {idx}: exp={expected_crc:08x} act={actual_crc:08x}");
        }
        let parts: Vec<&str> = payload.split(',').collect();
        match parts[0] {
            "INTENT" => {
                let tx_num: i64 = parts[1].parse().unwrap();
                intents.insert(tx_num, parts[2].to_string());
            }
            "ACK" => {
                let tx_num: i64 = parts[1].parse().unwrap();
                let req_id = parts[2].to_string();
                let commit_seq: u64 = parts[3].parse().unwrap();
                let acct_id = parts[4].to_string();
                let amount: i64 = parts[5].parse().unwrap();
                acks.push(AckRecord {
                    req_id,
                    tx_num,
                    commit_seq,
                    acct_id,
                    amount,
                });
            }
            other => panic!("unexpected ledger record kind: {other:?}"),
        }
    }
    (acks, intents, truncated_tail)
}

async fn run_child_tail(dir: PathBuf, key_path: PathBuf, ack_path: PathBuf) -> ! {
    let key = load_or_create_key(&key_path);
    let pass = SecretString::new("Wave62TailPass#26!".to_string());
    let engine = Engine::open(disk_cfg(dir, key, false, true)).await.unwrap();
    let _ = engine.bootstrap_owner("owner", &pass);
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    sess.query_with_language(
        "CREATE TABLE w62_tail (_id TEXT PRIMARY KEY, val BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let mut lines = Vec::new();
    for i in 1..=5i64 {
        let req_id = format!("w62-tail-req-{i:03}");
        let tx = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx,
            &format!(
                "INSERT INTO w62_tail (_id, val) VALUES ('t_{i}', {});",
                i * 10
            ),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let cseq = sess.commit_managed_idempotent(tx, &req_id).await.unwrap();
        lines.push(format!("{req_id},{i},{cseq}"));
    }
    fs::write(&ack_path, lines.join("\n")).unwrap();
    fs::write(ack_path.with_extension("ready"), "ready").unwrap();
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn wave62_wal_tail_payload_fingerprint_survives_sigkill_before_checkpoint() {
    if std::env::var(ENV_MODE).as_deref() == Ok("child_tail") {
        run_child_tail(
            PathBuf::from(std::env::var(ENV_DIR).unwrap()),
            PathBuf::from(std::env::var(ENV_KEY).unwrap()),
            PathBuf::from(std::env::var(ENV_ACK).unwrap()),
        )
        .await;
    }

    let root = temp_dir("wal_tail_fp");
    let db_dir = root.join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let key_path = root.join("master.key");
    let ack_path = root.join("tail_acks.csv");
    let ready_path = ack_path.with_extension("ready");

    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args(["--exact", TEST_TAIL_NAME, "--nocapture"])
        .env(ENV_MODE, "child_tail")
        .env(ENV_DIR, &db_dir)
        .env(ENV_KEY, &key_path)
        .env(ENV_ACK, &ack_path)
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready_path.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("child_tail exited early with {status}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for child_tail"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill(); // Real SIGKILL before ANY checkpoint!
    let _ = child.wait();

    // Confirm no checkpoint artifact exists (100% WAL-tail recovery!).
    let ckpt_count = fs::read_dir(&db_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("ckpt_"))
        .count();
    assert_eq!(ckpt_count, 0, "expected un-checkpointed WAL tail recovery");

    let key = load_or_create_key(&key_path);
    let pass = SecretString::new("Wave62TailPass#26!".to_string());
    let engine = Engine::open(disk_cfg(db_dir.clone(), key, false, true))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    for line in fs::read_to_string(&ack_path).unwrap().lines() {
        let mut it = line.split(',');
        let req_id = it.next().unwrap();
        let i: i64 = it.next().unwrap().parse().unwrap();
        let exp_seq: u64 = it.next().unwrap().parse().unwrap();
        assert_eq!(engine.lookup_request_id(req_id).unwrap(), Some(exp_seq));

        // 1. Conflicting payload replay from un-checkpointed WAL tail MUST return Conflict (40001).
        let bad_tx = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            bad_tx,
            &format!("INSERT INTO w62_tail (_id, val) VALUES ('bad_{i}', 999);"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let err = sess
            .commit_managed_idempotent(bad_tx, req_id)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert_eq!(err.sqlstate(), "40001");

        // 2. Identical canonical write set returns exact prior CommitSeq without double-writing.
        let ok_tx = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            ok_tx,
            &format!(
                "INSERT INTO w62_tail (_id, val) VALUES ('t_{i}', {}) ON CONFLICT (_id) DO UPDATE SET val = EXCLUDED.val;",
                i * 10
            ),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        assert_eq!(
            sess.commit_managed_idempotent(ok_tx, req_id).await.unwrap(),
            exp_seq
        );
    }

    let rows = extract_rows(
        sess.query_with_language(
            "SELECT COUNT(*) AS cnt FROM w62_tail;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(rows[0].get("cnt"), Some(&Value::Int(5)));

    let metrics = engine.idempotency_metrics().unwrap();
    assert_eq!(metrics.payload_conflicts, 5);
    assert_eq!(metrics.duplicate_hits, 5);

    drop(sess);
    engine.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wave62_legacy_unfingerprinted_wal_and_checkpoint_recover_and_fail_closed() {
    // 1. Legacy JSON deserialization without payload_sha256 must NOT fabricate a hash.
    let legacy_op_json = r#"{"IdempotencyMarker":{"request_id":"leg-wal-1","commit_seq":7}}"#;
    let decoded_op: StorageOp = serde_json::from_str(legacy_op_json).unwrap();
    match decoded_op {
        StorageOp::IdempotencyMarker {
            request_id,
            commit_seq,
            payload_sha256,
        } => {
            assert_eq!(request_id, "leg-wal-1");
            assert_eq!(commit_seq, 7);
            assert!(payload_sha256.is_none());
        }
        other => panic!("unexpected StorageOp: {other:?}"),
    }

    let root = temp_dir("legacy_fail_closed");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave62LegacyPass#26!".to_string());

    // 2. Real encrypted WAL with legacy un-fingerprinted IdempotencyMarker.
    {
        let wal_dir = root.join("legacy_wal");
        fs::create_dir_all(&wal_dir).unwrap();
        let dcfg = DiskConfig {
            encryption_key: Some(key.clone()),
            ..DiskConfig::default()
        };
        let (mut journal, _) = DiskJournal::open(&wal_dir, &dcfg).unwrap();
        journal
            .append_commit(&WalEntry {
                seq: 1,
                txn_id: [1u8; 16],
                commit_seq: None,
                ops: vec![StorageOp::CreateCollection {
                    name: "leg_tbl".to_string(),
                    schema: None,
                }],
            })
            .unwrap();
        let mut fields = BTreeMap::new();
        fields.insert("_id".to_string(), Value::String("l1".to_string()));
        fields.insert("v".to_string(), Value::Int(42));
        let doc = Document::from_object(fields, &Limits::default()).unwrap();
        journal
            .append_commit(&WalEntry {
                seq: 2,
                txn_id: [2u8; 16],
                commit_seq: None,
                ops: vec![
                    StorageOp::IdempotencyMarker {
                        request_id: "leg-wal-req".to_string(),
                        commit_seq: 2,
                        payload_sha256: None,
                    },
                    StorageOp::put_document("leg_tbl", &doc).unwrap(),
                ],
            })
            .unwrap();
        drop(journal);

        let engine = Engine::open(disk_cfg(wal_dir, key.clone(), false, true))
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
        // Recovery preserves lookup_request_id accurately.
        assert_eq!(engine.lookup_request_id("leg-wal-req").unwrap(), Some(2));
        // Replay MUST fail closed with Conflict (40001) — never silently succeed!
        let tx = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx,
            "INSERT INTO leg_tbl (_id, v) VALUES ('l2', 99);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let err = sess
            .commit_managed_idempotent(tx, "leg-wal-req")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert_eq!(err.sqlstate(), "40001");
        let rows = extract_rows(
            sess.query_with_language(
                "SELECT COUNT(*) AS cnt FROM leg_tbl;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows[0].get("cnt"), Some(&Value::Int(1)));
        assert_eq!(engine.idempotency_metrics().unwrap().payload_conflicts, 1);
        drop(sess);
        engine.shutdown_and_wait().await;
    }

    // 3. Real encrypted checkpoint with legacy idempotency_markers lacking idempotency_fingerprints.
    {
        let ckpt_dir = root.join("legacy_ckpt");
        fs::create_dir_all(&ckpt_dir).unwrap();
        let dcfg = DiskConfig {
            encryption_key: Some(key.clone()),
            ..DiskConfig::default()
        };
        let (mut journal, _) = DiskJournal::open(&ckpt_dir, &dcfg).unwrap();
        let state = CheckpointState {
            seq: 5,
            collections: BTreeMap::new(),
            branches: Vec::new(),
            min_retained_seq: 0,
            rules: Vec::new(),
            sequences: Vec::new(),
            idempotency_markers: vec![("leg-ckpt-req".to_string(), 5)],
            idempotency_fingerprints: Vec::new(),
        };
        let cipher = varta_security::AeadCipher::new(&key);
        let ckpt_name =
            write_checkpoint_artifact(&ckpt_dir, dcfg.max_frame_bytes, Some(&cipher), &state)
                .unwrap();
        journal
            .publish_checkpoint_and_reclaim_wal(5, ckpt_name)
            .unwrap();
        drop(journal);

        let engine = Engine::open(disk_cfg(ckpt_dir, key, false, true))
            .await
            .unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let sess = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        assert_eq!(engine.lookup_request_id("leg-ckpt-req").unwrap(), Some(5));
        sess.query_with_language(
            "CREATE TABLE lc_tbl (_id TEXT PRIMARY KEY, v INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let tx = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx,
            "INSERT INTO lc_tbl (_id, v) VALUES ('x', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let err = sess
            .commit_managed_idempotent(tx, "leg-ckpt-req")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert_eq!(err.sqlstate(), "40001");
        let rows = extract_rows(
            sess.query_with_language(
                "SELECT COUNT(*) AS cnt FROM lc_tbl;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows[0].get("cnt"), Some(&Value::Int(0)));
        drop(sess);
        engine.shutdown_and_wait().await;
    }

    let _ = fs::remove_dir_all(&root);
}

async fn run_child_10k(dir: PathBuf, key_path: PathBuf, ack_path: PathBuf, target: i64) -> ! {
    let key = load_or_create_key(&key_path);
    let pass = SecretString::new("Wave62Crash10k#26!".to_string());
    let engine = Engine::open(disk_cfg(dir, key, true, true)).await.unwrap();
    let _ = engine.bootstrap_owner("owner", &pass);
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE w62_accounts (_id TEXT PRIMARY KEY, balance BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE TABLE w62_txlog (_id TEXT PRIMARY KEY, tx_num BIGINT NOT NULL, acct_id TEXT NOT NULL, amount BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let seed_tx = sess.begin_managed().unwrap();
    for a in 0..NUM_ACCOUNTS {
        sess.query_managed_with_language(
            seed_tx,
            &format!(
                "INSERT INTO w62_accounts (_id, balance) VALUES ('acct_{a:03}', {INITIAL_BALANCE});"
            ),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    sess.commit_managed_idempotent(seed_tx, "w62-seed-init")
        .await
        .unwrap();

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&ack_path)
        .unwrap();
    let mut writer = BufWriter::new(file);

    let mut tx_num = 1i64;
    loop {
        let req_id = format!("w62-req-{tx_num:06}");
        let acct_idx = (tx_num - 1) % NUM_ACCOUNTS;
        let acct_id = format!("acct_{acct_idx:03}");
        let amount = 1i64;
        // Phase 1: record INTENT pre-commit (not synced, flushed so parent can inspect in-flight).
        write_framed_line(&mut writer, &format!("INTENT,{tx_num},{req_id}"), false);

        let tx = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            tx,
            &format!(
                "UPDATE w62_accounts SET balance = balance + {amount} WHERE _id = '{acct_id}';"
            ),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_managed_with_language(
            tx,
            &format!(
                "INSERT INTO w62_txlog (_id, tx_num, acct_id, amount) VALUES ('tx_{tx_num:06}', {tx_num}, '{acct_id}', {amount});"
            ),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let commit_seq = sess.commit_managed_idempotent(tx, &req_id).await.unwrap();
        // Phase 2: record ACK strictly post-commit with fsync!
        write_framed_line(
            &mut writer,
            &format!("ACK,{tx_num},{req_id},{commit_seq},{acct_id},{amount}"),
            true,
        );
        if tx_num >= target {
            fs::write(ack_path.with_extension("ready"), format!("{tx_num}")).unwrap();
        }
        tx_num += 1;
    }
}

#[tokio::test]
async fn wave62_g4_10k_individual_request_ids_real_sigkill_oracle() {
    let target: i64 = std::env::var(ENV_TARGET)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_TARGET_10K);

    if std::env::var(ENV_MODE).as_deref() == Ok("child_10k") {
        run_child_10k(
            PathBuf::from(std::env::var(ENV_DIR).unwrap()),
            PathBuf::from(std::env::var(ENV_KEY).unwrap()),
            PathBuf::from(std::env::var(ENV_ACK).unwrap()),
            target,
        )
        .await;
    }

    let root = temp_dir("sigkill_10k");
    let db_dir = root.join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let key_path = root.join("master.key");
    let ack_path = root.join("ack_ledger.csv");
    let ready_path = ack_path.with_extension("ready");

    let t0 = Instant::now();
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args(["--exact", TEST_10K_NAME, "--nocapture"])
        .env(ENV_MODE, "child_10k")
        .env(ENV_DIR, &db_dir)
        .env(ENV_KEY, &key_path)
        .env(ENV_ACK, &ack_path)
        .env(ENV_TARGET, target.to_string())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(600);
    while !ready_path.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("child_10k exited early with {status}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {target} acks"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill(); // Real SIGKILL during active writes & concurrent checkpoints!
    let _ = child.wait();
    let run_secs = t0.elapsed().as_secs_f64();

    let (acks, intents, truncated_tail) = parse_framed_ledger(&ack_path);
    assert!(
        acks.len() as i64 >= target,
        "expected >= {target} acked txns, got {}",
        acks.len()
    );
    let ack_map: BTreeMap<i64, &AckRecord> = acks.iter().map(|a| (a.tx_num, a)).collect();
    assert_eq!(ack_map.len(), acks.len(), "duplicate tx_num in ack ledger");

    let key = load_or_create_key(&key_path);
    let wrong_key = EncryptionKey::from_bytes([0xaau8; 32]);
    let wrong_err = Engine::open(disk_cfg(db_dir.clone(), wrong_key, false, true))
        .await
        .unwrap_err();
    assert!(matches!(
        wrong_err.code,
        ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
    ));

    let pass = SecretString::new("Wave62Crash10k#26!".to_string());
    let engine = Engine::open(disk_cfg(db_dir.clone(), key, false, true))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    // 1. Every single acknowledged request_id MUST exist with exact CommitSeq!
    let mut expected_acct_deltas: BTreeMap<String, i64> = BTreeMap::new();
    let mut acked_tx_ids: BTreeSet<String> = BTreeSet::new();
    for a in &acks {
        assert_eq!(
            engine.lookup_request_id(&a.req_id).unwrap(),
            Some(a.commit_seq),
            "lost or mismatched CommitSeq for {}",
            a.req_id
        );
        acked_tx_ids.insert(format!("tx_{:06}", a.tx_num));
        *expected_acct_deltas.entry(a.acct_id.clone()).or_insert(0) += a.amount;
    }

    // 2. Load actual recovered w62_txlog rows and verify zero lost, zero duplicate,
    //    and all-or-nothing atomicity for any trailing INTENT-only txns.
    let tx_rows = extract_rows(
        sess.query_with_language(
            "SELECT _id, tx_num, acct_id, amount FROM w62_txlog;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    let mut seen_txlog = BTreeSet::new();
    let mut extra_committed_deltas: BTreeMap<String, i64> = BTreeMap::new();
    for r in &tx_rows {
        let id = match r.get("_id") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("unexpected _id: {other:?}"),
        };
        let tx_num = match r.get("tx_num") {
            Some(Value::Int(n)) => *n,
            other => panic!("unexpected tx_num: {other:?}"),
        };
        let acct_id = match r.get("acct_id") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("unexpected acct_id: {other:?}"),
        };
        let amount = match r.get("amount") {
            Some(Value::Int(n)) => *n,
            other => panic!("unexpected amount: {other:?}"),
        };
        assert!(seen_txlog.insert(id.clone()), "duplicate txlog row {id}");
        if !ack_map.contains_key(&tx_num) {
            assert!(
                intents.contains_key(&tx_num),
                "unexpected uncommitted/unknown tx_num={tx_num} without INTENT"
            );
            *extra_committed_deltas.entry(acct_id).or_insert(0) += amount;
        }
    }
    for req_tx in &acked_tx_ids {
        assert!(
            seen_txlog.contains(req_tx),
            "lost acknowledged txlog row {req_tx}"
        );
    }

    // 3. Reconcile EVERY account balance exactly (zero-sum blind spot impossible!).
    let acct_rows = extract_rows(
        sess.query_with_language(
            "SELECT _id, balance FROM w62_accounts ORDER BY _id ASC;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert_eq!(acct_rows.len() as i64, NUM_ACCOUNTS);
    for r in &acct_rows {
        let acct_id = match r.get("_id") {
            Some(Value::String(s)) => s,
            other => panic!("unexpected acct _id: {other:?}"),
        };
        let actual = match r.get("balance") {
            Some(Value::Int(n)) => *n,
            other => panic!("unexpected balance: {other:?}"),
        };
        let exp = INITIAL_BALANCE
            + expected_acct_deltas.get(acct_id).copied().unwrap_or(0)
            + extra_committed_deltas.get(acct_id).copied().unwrap_or(0);
        assert_eq!(
            actual, exp,
            "balance mismatch on {acct_id}: actual={actual} expected={exp}"
        );
    }

    // 4. Conflicting replay on oldest (checkpointed) AND newest (WAL-tail) acked request_ids
    //    MUST strictly fail closed with ErrorCode::Conflict (40001).
    for sample in [
        acks.first().unwrap(),
        &acks[acks.len() / 2],
        acks.last().unwrap(),
    ] {
        let bad_tx = sess.begin_managed().unwrap();
        sess.query_managed_with_language(
            bad_tx,
            "INSERT INTO w62_txlog (_id, tx_num, acct_id, amount) VALUES ('tx_conflict_evil', 999999, 'acct_000', 777);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let err = sess
            .commit_managed_idempotent(bad_tx, &sample.req_id)
            .await
            .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::Conflict,
            "conflicting replay for {} must fail closed with Conflict",
            sample.req_id
        );
    }

    // 5. Post-recovery liveness check.
    let live_tx = sess.begin_managed().unwrap();
    sess.query_managed_with_language(
        live_tx,
        "INSERT INTO w62_txlog (_id, tx_num, acct_id, amount) VALUES ('tx_post_recovery', 999998, 'acct_000', 0);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.commit_managed_idempotent(live_tx, "w62-post-recovery-live")
        .await
        .unwrap();

    println!(
        "{{\"kind\":\"wave62_g4_10k_sigkill\",\"target\":{target},\"acked\":{},\"recovered_txlog\":{},\"extra_inflight_committed\":{},\"truncated_tail_frames\":{},\"elapsed_s\":{run_secs:.2},\"wrong_key\":\"REJECTED\",\"conflict_replay\":\"PASS\"}}",
        acks.len(),
        tx_rows.len(),
        extra_committed_deltas.values().sum::<i64>(),
        truncated_tail
    );

    drop(sess);
    engine.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
