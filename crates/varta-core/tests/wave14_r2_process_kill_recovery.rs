//! Wave 14 R2: Actual isolated process-termination (`SIGKILL`) recovery test.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};

const TEST_FN_NAME: &str = "wave14_r2_sigkill_process_recovery";
const ENV_CHILD_DIR: &str = "VARTA_R2_CHILD_DIR";
const ENV_KEY_HEX: &str = "VARTA_R2_KEY_HEX";
const MARKER_FILE: &str = "ack_25.marker";
const COMMIT_COUNT: i64 = 25;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave14_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn disk_cfg(dir: PathBuf, key: EncryptionKey) -> EngineConfig {
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: None, // Synchronous fsync on every commit.
                ..DiskConfig::default()
            },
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

fn expected_checksum(seq_num: i64) -> i64 {
    // Deterministic FNV-1a-style 63-bit positive checksum over the logical row payload.
    let payload = format!("row_{seq_num}:b_{}:{seq_num}", seq_num % 5);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in payload.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    (hash & 0x7fff_ffff_ffff_ffff) as i64
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

async fn run_child_process(dir: PathBuf, key: EncryptionKey) -> ! {
    let pass = SecretString::new("Wave14Sigkill#2026!".to_string());
    let engine = Engine::open(disk_cfg(dir.clone(), key)).await.unwrap();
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
            "CREATE TABLE ledger (_id TEXT PRIMARY KEY, seq_num INT NOT NULL, bucket TEXT NOT NULL, payload_crc INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    session
        .query_with_language(
            "CREATE INDEX idx_ledger_bucket ON ledger (bucket);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut last_ack_seq = 0u64;
    for i in 1..=COMMIT_COUNT {
        let bucket = format!("b_{}", i % 5);
        let crc = expected_checksum(i);
        let mut tx = session.begin().await.unwrap();
        tx.query_with_language(
            &format!(
                "INSERT INTO ledger (_id, seq_num, bucket, payload_crc) VALUES ('row_{i}', {i}, '{bucket}', {crc});"
            ),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let ack_seq = tx.commit().await.unwrap();
        last_ack_seq = ack_seq;
    }

    // Write and fsync the marker file only after the 25th commit ack is returned.
    let marker_tmp = dir.join(format!("{MARKER_FILE}.tmp"));
    let marker_final = dir.join(MARKER_FILE);
    {
        let mut f = fs::File::create(&marker_tmp).unwrap();
        writeln!(f, "{last_ack_seq}").unwrap();
        f.sync_all().unwrap();
    }
    fs::rename(&marker_tmp, &marker_final).unwrap();

    // Hold engine/session open without graceful shutdown or Drop until parent sends SIGKILL.
    let _keep_engine_alive = (&engine, &session);
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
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
            panic!("child process exited unexpectedly before writing marker: {status}");
        }
        assert!(
            start.elapsed() < timeout,
            "timed out waiting for child commit marker at {}",
            marker_path.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[tokio::test]
async fn wave14_r2_sigkill_process_recovery() {
    if let Some(child_dir) = std::env::var_os(ENV_CHILD_DIR) {
        let key_hex = std::env::var(ENV_KEY_HEX).expect("VARTA_R2_KEY_HEX must be set in child");
        let key = decode_key_hex(&key_hex);
        run_child_process(PathBuf::from(child_dir), key).await;
    }

    let dir = temp_dir("r2_sigkill");
    let key = EncryptionKey::generate();
    let key_hex = encode_key_hex(&key);
    let pass = SecretString::new("Wave14Sigkill#2026!".to_string());

    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args(["--exact", TEST_FN_NAME, "--nocapture"])
        .env(ENV_CHILD_DIR, &dir)
        .env(ENV_KEY_HEX, &key_hex)
        .spawn()
        .unwrap();

    let ack_25 = wait_for_marker(&dir, &mut child, Duration::from_secs(30));
    assert!(ack_25 >= COMMIT_COUNT as u64);

    // Abruptly terminate child process with SIGKILL (kill -9): zero graceful shutdown, zero Drop.
    child.kill().unwrap();
    let exit_status = child.wait().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(
            exit_status.signal(),
            Some(9),
            "expected child to be terminated by SIGKILL (signal 9), got {exit_status:?}"
        );
    }

    // Negative check: wrong encryption key must fail closed with ErrorCode::Corruption.
    let wrong_key = EncryptionKey::generate();
    let wrong_err = Engine::open(disk_cfg(dir.clone(), wrong_key))
        .await
        .expect_err("reopen with wrong encryption key must fail closed");
    assert_eq!(wrong_err.code, ErrorCode::Corruption);

    // Positive check: reopen with the real key and verify all 25 durable commits,
    // index consistency, and expected checksums.
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone()))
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

        let rows = extract_rows(
            session
                .query_with_language(
                    "SELECT _id, seq_num, bucket, payload_crc FROM ledger ORDER BY seq_num ASC;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
        );
        assert_eq!(rows.len(), COMMIT_COUNT as usize);

        let mut total_crc: i64 = 0;
        for (idx, row) in rows.iter().enumerate() {
            let seq = (idx + 1) as i64;
            let expected_crc = expected_checksum(seq);
            total_crc = total_crc.wrapping_add(expected_crc);

            assert_eq!(row.get("_id"), Some(&Value::String(format!("row_{seq}"))));
            assert_eq!(row.get("seq_num"), Some(&Value::Int(seq)));
            assert_eq!(
                row.get("bucket"),
                Some(&Value::String(format!("b_{}", seq % 5)))
            );
            assert_eq!(row.get("payload_crc"), Some(&Value::Int(expected_crc)));
        }

        // Verify secondary index consistency across all 5 buckets.
        let mut indexed_total = 0usize;
        for b in 0..5i64 {
            let bucket_name = format!("b_{b}");
            let idx_rows = extract_rows(
                session
                    .query_with_language(
                        &format!(
                            "SELECT _id, seq_num, payload_crc FROM ledger WHERE bucket = '{bucket_name}' ORDER BY seq_num ASC;"
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
            );
            assert_eq!(idx_rows.len(), 5, "expected 5 rows in bucket {bucket_name}");
            for row in &idx_rows {
                let seq = match row.get("seq_num") {
                    Some(Value::Int(v)) => *v,
                    other => panic!("expected Int seq_num, got {other:?}"),
                };
                assert_eq!(seq % 5, b);
                assert_eq!(
                    row.get("payload_crc"),
                    Some(&Value::Int(expected_checksum(seq)))
                );
            }
            indexed_total += idx_rows.len();
        }
        assert_eq!(indexed_total, COMMIT_COUNT as usize);

        // Verify post-recovery write continues cleanly.
        let mut tx26 = session.begin().await.unwrap();
        let crc26 = expected_checksum(26);
        tx26.query_with_language(
            &format!(
                "INSERT INTO ledger (_id, seq_num, bucket, payload_crc) VALUES ('row_26', 26, 'b_1', {crc26});"
            ),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let ack_26 = tx26.commit().await.unwrap();
        assert!(ack_26 > ack_25);
    }

    let _ = fs::remove_dir_all(&dir);
}
