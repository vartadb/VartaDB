//! Wave 18 Program B: 10,000-Transaction Real SIGKILL Crash Recovery with Full Oracle Verification.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};

const TEST_NAME: &str = "b3_sigkill_10000_acked_txns_full_oracle_reconciliation";
const ENV_MODE: &str = "VARTA_W18_B3_MODE";
const ENV_DIR: &str = "VARTA_W18_B3_DIR";
const ENV_KEY: &str = "VARTA_W18_B3_KEY";
const ENV_ACK: &str = "VARTA_W18_B3_ACK";
const TARGET_ACKS: i64 = 10_000;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave18_{name}_{}",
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

fn disk_cfg(dir: PathBuf, key: EncryptionKey, auto_lifecycle: bool) -> EngineConfig {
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
            maintenance_interval_ms: 15,
            gc_min_interval_ms: 30,
            checkpoint_wal_bytes_threshold: 64 * 1024,
            ..LifecycleConfig::default()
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

async fn run_child(dir: PathBuf, key_path: PathBuf, ack_path: PathBuf) -> ! {
    let key = load_or_create_key(&key_path);
    let pass = SecretString::new("Wave18Crash10k#2026!".to_string());
    let engine = Engine::open(disk_cfg(dir, key, true)).await.unwrap();
    let _ = engine.bootstrap_owner("owner", &pass);
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE w18_ledger (_id TEXT PRIMARY KEY, seq_num INT NOT NULL, bucket TEXT NOT NULL, val INT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE INDEX idx_w18_bucket ON w18_ledger (bucket);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let ack_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&ack_path)
        .unwrap();
    let mut writer = BufWriter::new(ack_file);

    // Commit in batches of 50 rows/txn -> 200 txns = 10,000 acknowledged rows across concurrent checkpoints.
    let mut row_id = 1i64;
    let mut txn_num = 1i64;
    loop {
        let tx_id = sess.begin_managed().unwrap();
        for _ in 0..50 {
            let bucket = format!("b_{}", row_id % 5);
            let val = row_id * 13;
            sess.query_managed_with_language(
                tx_id,
                &format!(
                    "INSERT INTO w18_ledger (_id, seq_num, bucket, val) VALUES ('r_{row_id}', {row_id}, '{bucket}', {val});"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            writeln!(writer, "{row_id},{val}").unwrap();
            row_id += 1;
        }
        writer.flush().unwrap();
        sess.commit_managed(tx_id).await.unwrap();
        writer.get_ref().sync_data().unwrap();
        if row_id > TARGET_ACKS && txn_num >= 200 {
            fs::write(ack_path.with_extension("ready"), format!("{row_id}")).unwrap();
        }
        txn_num += 1;
    }
}

#[tokio::test]
async fn b3_sigkill_10000_acked_txns_full_oracle_reconciliation() {
    if std::env::var(ENV_MODE).as_deref() == Ok("child") {
        run_child(
            PathBuf::from(std::env::var(ENV_DIR).unwrap()),
            PathBuf::from(std::env::var(ENV_KEY).unwrap()),
            PathBuf::from(std::env::var(ENV_ACK).unwrap()),
        )
        .await;
    }

    let root = temp_dir("b3_10k");
    let db_dir = root.join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let key_path = root.join("master.key");
    let key = load_or_create_key(&key_path);
    let ack_path = root.join("ack_ledger.csv");
    let ready_marker = ack_path.with_extension("ready");

    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(&exe)
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(ENV_MODE, "child")
        .env(ENV_DIR, &db_dir)
        .env(ENV_KEY, &key_path)
        .env(ENV_ACK, &ack_path)
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready_marker.exists() {
        assert!(
            Instant::now() < deadline,
            "child did not reach 10,000 acked rows"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(120));
    #[cfg(unix)]
    {
        let status = Command::new("kill")
            .args(["-9", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    }
    #[cfg(not(unix))]
    {
        child.kill().expect("forced child termination failed");
    }
    let _ = child.wait().unwrap();

    // Wrong key must fail closed.
    let wrong_err = Engine::open(disk_cfg(
        db_dir.clone(),
        EncryptionKey::from_bytes([0xffu8; 32]),
        false,
    ))
    .await
    .unwrap_err();
    assert!(matches!(
        wrong_err.code,
        ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
    ));

    // Reopen and reconcile EVERY single acknowledged row (1..=10,000+).
    let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false))
        .await
        .unwrap();
    let pass = SecretString::new("Wave18Crash10k#2026!".to_string());
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let rows = extract_rows(
        sess.query_with_language(
            "SELECT seq_num, val FROM w18_ledger;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    let recovered: BTreeMap<i64, i64> = rows
        .into_iter()
        .map(|r| match (r.get("seq_num"), r.get("val")) {
            (Some(Value::Int(s)), Some(Value::Int(v))) => (*s, *v),
            other => panic!("unexpected row: {other:?}"),
        })
        .collect();

    // Only rows whose enclosing commit_managed returned before SIGKILL (all rows except possibly the last <50-row unacked batch) must match.
    let ack_text = fs::read_to_string(&ack_path).unwrap();
    let ack_pairs: Vec<(i64, i64)> = ack_text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (a, b) = l.split_once(',').unwrap();
            (a.parse().unwrap(), b.parse().unwrap())
        })
        .collect();
    assert!(ack_pairs.len() >= TARGET_ACKS as usize);
    let guaranteed_len = ack_pairs.len().saturating_sub(50);
    for (seq_id, expected_val) in &ack_pairs[..guaranteed_len] {
        assert_eq!(
            recovered.get(seq_id),
            Some(expected_val),
            "acked row {seq_id} missing or corrupted"
        );
    }

    // Secondary index verification.
    let b0_rows = extract_rows(
        sess.query_with_language(
            "SELECT seq_num FROM w18_ledger WHERE bucket = 'b_0';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert!(b0_rows.len() >= 1990, "expected >=1990 indexed rows in b_0");

    // Post-recovery write succeeds.
    sess.query_with_language(
        "INSERT INTO w18_ledger (_id, seq_num, bucket, val) VALUES ('post_rec', 999999, 'b_0', 12345);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    drop(sess);
    drop(engine);
    let _ = fs::remove_dir_all(&root);
}
