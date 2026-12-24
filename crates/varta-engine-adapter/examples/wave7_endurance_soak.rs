//! Wave 7 Encrypted Disk Endurance Runner (`OD-P3-W7-ENDURANCE-001`).
//!
//! Supports `ST-02` (3600s), `ST-03` (21600s), `ST-04` (86400s), `ST-05` (259200s),
//! `ST-06` (604800s), `ST-07` (2592000s), and `S08` (1,000,000-doc persisted dataset)
//! against real on-disk encrypted `varta_core::Engine`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::time::{Duration, Instant};
use varta_engine_adapter::{
    AdapterQueryResult, Credentials, EncryptionKey, ExperimentalEngineAdapter, Params,
    SecretString, Value,
};

fn profile_default_secs(profile: &str) -> u64 {
    match profile {
        "ST-02" => 3600,
        "ST-03" => 21_600,
        "ST-04" => 86_400,
        "ST-05" => 259_200,
        "ST-06" => 604_800,
        "ST-07" => 2_592_000,
        "S08" => 300,
        _ => 10,
    }
}

fn dir_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    total += meta.len();
                } else if meta.is_dir() {
                    total += dir_bytes(&entry.path());
                }
            }
        }
    }
    total
}

fn current_rss_kib() -> u64 {
    let pid = std::process::id().to_string();
    std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn current_fd_count() -> usize {
    std::fs::read_dir("/dev/fd")
        .map(|it| it.count())
        .unwrap_or(0)
}

fn load_or_create_key(path: &Path) -> EncryptionKey {
    if path.exists() {
        let raw = std::fs::read(path).unwrap();
        assert_eq!(raw.len(), 32, "expected 32-byte key");
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&raw);
        return EncryptionKey::from_bytes(bytes);
    }
    let key = EncryptionKey::generate();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(path, key.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    key
}

fn append_ack_oracle(path: Option<&Path>, ops: u64, expected_total: i64) {
    let Some(p) = path else { return };
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
        .unwrap();
    writeln!(f, "{ops},{expected_total}").unwrap();
    f.sync_all().unwrap();
}

fn wal_file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path.join("wal.log"))
        .map(|m| m.len())
        .unwrap_or(0)
}

#[tokio::main]
async fn main() {
    let profile = std::env::var("VARTA_ENDURANCE_PROFILE").unwrap_or_else(|_| "SMOKE".to_string());
    let duration_secs = std::env::var("VARTA_ENDURANCE_DURATION_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| profile_default_secs(&profile));
    let target_docs: u64 = std::env::var("VARTA_ENDURANCE_S08_DOCS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(if profile == "S08" { 1_000_000 } else { 100 });

    let tmp_dir = tempfile::tempdir().unwrap();
    let db_path = std::env::var("VARTA_ENDURANCE_DB_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| tmp_dir.path().to_path_buf());
    std::fs::create_dir_all(&db_path).unwrap();
    let key_path = std::env::var("VARTA_ENDURANCE_KEY_PATH")
        .ok()
        .map(std::path::PathBuf::from);
    let ack_path = std::env::var("VARTA_ENDURANCE_ACK_LEDGER_PATH")
        .ok()
        .map(std::path::PathBuf::from);
    let creds = Credentials {
        username: "endurance_admin".to_string(),
        password: SecretString::new("endurance-pass-123".to_string()),
    };
    let key = match key_path.as_deref() {
        Some(p) => load_or_create_key(p),
        None => EncryptionKey::from_bytes([0x77u8; 32]),
    };
    let adapter = ExperimentalEngineAdapter::open_on_disk(db_path.clone(), key.clone())
        .await
        .unwrap();
    adapter
        .bootstrap_owner(&creds.username, &creds.password)
        .unwrap();

    let mut sess = adapter
        .open_session(creds.clone(), None, None)
        .await
        .unwrap();
    sess.execute_sql(
        "CREATE TABLE accounts (_id TEXT PRIMARY KEY, balance BIGINT NOT NULL, tag TEXT);",
        Params::new(),
    )
    .await
    .unwrap();

    let mut balances: Vec<i64> = vec![1000; target_docs as usize];
    let mut expected_total: i64 = 0;
    for (i, &bal) in balances.iter().enumerate() {
        expected_total += bal;
        sess.execute_sql(
            &format!("INSERT INTO accounts (_id, balance, tag) VALUES ('acc_{i}', {bal}, 'init');"),
            Params::new(),
        )
        .await
        .unwrap();
    }

    let start = Instant::now();
    let deadline = start + Duration::from_secs(duration_secs);
    let mut next_sample = start + Duration::from_secs(60);
    const MAX_LATENCY_SAMPLES: usize = 4096;
    let mut ops: u64 = 0;
    let mut errors: u64 = 0;
    let mut latencies_us: Vec<u64> = Vec::with_capacity(MAX_LATENCY_SAMPLES);
    let mut latency_cursor: usize = 0;

    let mut last_reauth = Instant::now();
    while Instant::now() < deadline {
        if last_reauth.elapsed() >= Duration::from_secs(1800) {
            sess = adapter
                .open_session(creds.clone(), None, None)
                .await
                .unwrap();
            last_reauth = Instant::now();
        }
        if Instant::now() >= next_sample {
            append_ack_oracle(ack_path.as_deref(), ops, expected_total);
            println!(
                "{{\"kind\":\"sample\",\"profile\":\"{profile}\",\"elapsed_s\":{:.1},\"ops\":{ops},\"errors\":{errors},\"rss_kib\":{},\"fd_count\":{},\"wal_bytes\":{},\"disk_bytes\":{}}}",
                start.elapsed().as_secs_f64(),
                current_rss_kib(),
                current_fd_count(),
                wal_file_bytes(&db_path),
                dir_bytes(&db_path)
            );
            next_sample += Duration::from_secs(60);
        }
        let t0 = Instant::now();
        let idx = (ops % target_docs) as usize;
        let next_idx = ((ops + 1) % target_docs) as usize;
        let new_a = balances[idx] - 1;
        let new_b = balances[next_idx] + 1;
        sess.begin(None).unwrap();
        let r1 = sess
            .execute_sql(
                &format!("UPDATE accounts SET balance = {new_a} WHERE _id = 'acc_{idx}';"),
                Params::new(),
            )
            .await;
        let r2 = sess.execute_sql("SAVEPOINT sp_w7;", Params::new()).await;
        let r3 = sess
            .execute_sql(
                &format!("UPDATE accounts SET balance = {new_b} WHERE _id = 'acc_{next_idx}';"),
                Params::new(),
            )
            .await;
        if r1.is_ok() && r2.is_ok() && r3.is_ok() {
            let _ = sess
                .execute_sql("RELEASE SAVEPOINT sp_w7;", Params::new())
                .await;
            if sess.commit().await.is_ok() {
                balances[idx] = new_a;
                balances[next_idx] = new_b;
            } else {
                errors += 1;
            }
        } else {
            errors += 1;
            let _ = sess.rollback();
        }
        let sample_us = t0.elapsed().as_micros() as u64;
        if latencies_us.len() < MAX_LATENCY_SAMPLES {
            latencies_us.push(sample_us);
        } else {
            latencies_us[latency_cursor] = sample_us;
            latency_cursor = (latency_cursor + 1) % MAX_LATENCY_SAMPLES;
        }
        ops += 1;
        if ops.is_multiple_of(500) {
            let _ = sess
                .execute_sql(
                    "WITH top AS (SELECT _id, balance FROM accounts LIMIT 5) SELECT _id, balance FROM top;",
                    Params::new(),
                )
                .await;
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    latencies_us.sort_unstable();
    let p50 = latencies_us
        .get(latencies_us.len() / 2)
        .copied()
        .unwrap_or(0);
    let p95 = latencies_us
        .get((latencies_us.len() * 95) / 100)
        .copied()
        .unwrap_or(0);
    let p99 = latencies_us
        .get((latencies_us.len() * 99) / 100)
        .copied()
        .unwrap_or(0);

    append_ack_oracle(ack_path.as_deref(), ops, expected_total);
    // Reopen encrypted DB and verify invariant conservation
    drop(sess);
    drop(adapter);
    let reopen_key = match key_path.as_deref() {
        Some(p) => load_or_create_key(p),
        None => key,
    };
    let adapter2 = ExperimentalEngineAdapter::open_on_disk(db_path.clone(), reopen_key)
        .await
        .unwrap();
    adapter2
        .bootstrap_owner(&creds.username, &creds.password)
        .unwrap();
    let mut sess2 = adapter2.open_session(creds, None, None).await.unwrap();
    let res = sess2
        .execute_sql("SELECT balance FROM accounts;", Params::new())
        .await
        .unwrap();
    let actual_total: i64 = match res {
        AdapterQueryResult::Rows { rows, .. } => rows
            .iter()
            .filter_map(|r| match r.get("balance") {
                Some(Value::Int(v)) => Some(*v),
                _ => None,
            })
            .sum(),
        other => panic!("unexpected result: {other:?}"),
    };
    assert_eq!(
        actual_total, expected_total,
        "endurance conservation invariant violated"
    );

    println!(
        "{{\"kind\":\"summary\",\"profile\":\"{profile}\",\"duration_secs\":{elapsed:.2},\"docs\":{target_docs},\"ops\":{ops},\"errors\":{errors},\"p50_us\":{p50},\"p95_us\":{p95},\"p99_us\":{p99},\"rss_kib\":{},\"fd_count\":{},\"wal_bytes\":{},\"disk_bytes\":{},\"invariant_preserved\":true}}",
        current_rss_kib(),
        current_fd_count(),
        wal_file_bytes(&db_path),
        dir_bytes(&db_path)
    );
}
