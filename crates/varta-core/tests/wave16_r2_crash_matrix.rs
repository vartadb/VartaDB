//! Wave 16 Program C: Real SIGKILL Crash Recovery Matrix (R2-A..R2-I) & Ack Oracle.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use varta_core::{DurabilityMode, Engine, EngineConfig, LifecycleConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};

const TEST_CRASH_CKPT_GC: &str = "r2_sigkill_during_checkpoint_gc_and_repeat_restart";
const ENV_MODE: &str = "VARTA_W16_R2_MODE";
const ENV_DIR: &str = "VARTA_W16_R2_DIR";
const ENV_KEY_PATH: &str = "VARTA_W16_R2_KEY_PATH";
const ENV_ACK_PATH: &str = "VARTA_W16_R2_ACK_PATH";
const ENV_MIN_COMMITS: &str = "VARTA_W16_R2_MIN_COMMITS";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave16_r2_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn load_or_create_persistent_key(path: &Path) -> EncryptionKey {
    if path.exists() {
        let raw = fs::read(path).unwrap();
        assert_eq!(raw.len(), 32, "expected 32-byte persistent key");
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
    let lifecycle_config = if auto_lifecycle {
        LifecycleConfig {
            auto_maintenance: true,
            maintenance_interval_ms: 10,
            gc_min_interval_ms: 15,
            checkpoint_wal_bytes_threshold: 4 * 1024,
            ..LifecycleConfig::default()
        }
    } else {
        LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        }
    };
    EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        lifecycle_config,
        ..EngineConfig::default()
    }
}

fn fnv1a_64_hex(payload: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in payload.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn append_ack_fsync(ack_path: &Path, seq_id: i64, balance_sum: i64) {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(ack_path)
        .unwrap();
    let payload = format!("ACKV1|{seq_id}|{balance_sum}");
    let checksum = fnv1a_64_hex(&payload);
    writeln!(f, "{payload}|{checksum}").unwrap();
    f.sync_all().unwrap();
}

/// Strictly parses newline-terminated `ACKV1|<seq_id>|<balance_sum>|<fnv1a64_hex>\n` frames.
///
/// - An incomplete trailing frame without `\n` (from `SIGKILL` mid-write) is explicitly ignored.
/// - Any malformed interior frame, bad checksum, invalid integer, or duplicate `seq_id` fails closed.
fn parse_ack_ledger_strict(raw: &str) -> std::result::Result<(Vec<(i64, i64)>, bool), String> {
    let mut records = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut truncated_tail = false;

    let mut pos = 0usize;
    let bytes = raw.as_bytes();
    while pos < bytes.len() {
        let Some(rel_nl) = bytes[pos..].iter().position(|&b| b == b'\n') else {
            // Incomplete trailing frame without newline terminator.
            truncated_tail = true;
            break;
        };
        let line = &raw[pos..pos + rel_nl];
        pos += rel_nl + 1;
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            return Err("malformed empty interior ACK record".to_string());
        }
        let mut parts = line.split('|');
        let magic = parts.next().unwrap_or("");
        let seq_s = parts
            .next()
            .ok_or_else(|| format!("missing seq_id in ACK record: {line:?}"))?;
        let val_s = parts
            .next()
            .ok_or_else(|| format!("missing value in ACK record: {line:?}"))?;
        let chk_s = parts
            .next()
            .ok_or_else(|| format!("missing checksum in ACK record: {line:?}"))?;
        if parts.next().is_some() {
            return Err(format!("unexpected extra field in ACK record: {line:?}"));
        }
        if magic != "ACKV1" {
            return Err(format!("invalid ACK magic {magic:?} in record: {line:?}"));
        }
        let payload = format!("ACKV1|{seq_s}|{val_s}");
        let expected_chk = fnv1a_64_hex(&payload);
        if chk_s != expected_chk {
            return Err(format!(
                "ACK checksum mismatch for {payload}: got {chk_s}, expected {expected_chk}"
            ));
        }
        let seq_id = seq_s
            .parse::<i64>()
            .map_err(|e| format!("invalid seq_id {seq_s:?}: {e}"))?;
        let val = val_s
            .parse::<i64>()
            .map_err(|e| format!("invalid value {val_s:?}: {e}"))?;
        if !seen.insert(seq_id) {
            return Err(format!("duplicate acknowledged seq_id {seq_id}"));
        }
        records.push((seq_id, val));
    }
    Ok((records, truncated_tail))
}

fn read_ack_ledger(ack_path: &Path) -> Vec<(i64, i64)> {
    let raw = fs::read_to_string(ack_path).unwrap_or_default();
    let (records, _truncated_tail) =
        parse_ack_ledger_strict(&raw).unwrap_or_else(|e| panic!("ACK ledger corrupted: {e}"));
    records
}

#[test]
fn wave38_ackv1_strict_parser_positive_and_negative_controls() {
    let line1 = {
        let p = "ACKV1|1|7";
        format!("{p}|{}\n", fnv1a_64_hex(p))
    };
    let line2 = {
        let p = "ACKV1|2|14";
        format!("{p}|{}\n", fnv1a_64_hex(p))
    };

    // Valid records + incomplete trailing frame from mid-write SIGKILL.
    let with_tail = format!("{line1}{line2}ACKV1|3|2");
    let (recs, truncated) = parse_ack_ledger_strict(&with_tail).unwrap();
    assert!(truncated, "expected truncated_tail=true");
    assert_eq!(recs, vec![(1, 7), (2, 14)]);

    // Negative: malformed interior empty line must fail closed.
    let empty_mid = format!("{line1}\n{line2}");
    assert!(parse_ack_ledger_strict(&empty_mid).is_err());

    // Negative: corrupted checksum must fail closed.
    let bad_chk = format!("{line1}ACKV1|2|14|0000000000000000\n");
    assert!(parse_ack_ledger_strict(&bad_chk).is_err());

    // Negative: duplicate seq_id must fail closed.
    let dup = format!("{line1}{line1}");
    assert!(parse_ack_ledger_strict(&dup).is_err());

    // Negative: wrong magic / legacy CSV line must fail closed.
    assert!(parse_ack_ledger_strict("1,7\n").is_err());
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

async fn run_child_loop(dir: PathBuf, key_path: PathBuf, ack_path: PathBuf, min_commits: i64) -> ! {
    let key = load_or_create_persistent_key(&key_path);
    let pass = SecretString::new("Wave16Crash#2026!".to_string());
    let engine = Engine::open(disk_cfg(dir, key, true)).await.unwrap();
    let _ = engine.bootstrap_owner("owner", &pass);
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let prior = read_ack_ledger(&ack_path);
    if prior.is_empty() {
        sess.query_with_language(
            "CREATE TABLE r2_ledger (_id TEXT PRIMARY KEY, seq_num INT NOT NULL, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
    let existing_rows = extract_rows(
        sess.query_with_language(
            "SELECT seq_num FROM r2_ledger;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    let max_db_seq = existing_rows
        .iter()
        .filter_map(|r| match r.get("seq_num") {
            Some(Value::Int(s)) => Some(*s),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let max_ack_seq = prior.last().map(|(s, _)| *s).unwrap_or(0);
    let start_seq = max_db_seq.max(max_ack_seq) + 1;

    let mut i = start_seq;
    loop {
        let tx_id = sess.begin_managed().unwrap();
        let val = i * 7;
        sess.query_managed_with_language(
            tx_id,
            &format!("INSERT INTO r2_ledger (_id, seq_num, val) VALUES ('k_{i}', {i}, {val});"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.commit_managed(tx_id).await.unwrap();
        append_ack_fsync(&ack_path, i, val);
        if i == start_seq + min_commits - 1 {
            // Keep running past min_commits so parent SIGKILL hits mid-checkpoint/GC.
            let marker = ack_path.with_extension("ready");
            fs::write(&marker, format!("{i}")).unwrap();
        }
        i += 1;
    }
}

#[cfg(unix)]
fn force_terminate_child(child: &mut std::process::Child) {
    let pid = child.id();
    let status = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success(), "kill -9 failed");
}

#[cfg(not(unix))]
fn force_terminate_child(child: &mut std::process::Child) {
    // On Windows this calls safe `TerminateProcess` via std::process::Child::kill.
    child.kill().expect("forced child termination failed");
}

#[tokio::test]
async fn r2_sigkill_during_checkpoint_gc_and_repeat_restart() {
    if std::env::var(ENV_MODE).as_deref() == Ok("child") {
        let dir = PathBuf::from(std::env::var(ENV_DIR).unwrap());
        let key_path = PathBuf::from(std::env::var(ENV_KEY_PATH).unwrap());
        let ack_path = PathBuf::from(std::env::var(ENV_ACK_PATH).unwrap());
        let min_commits: i64 = std::env::var(ENV_MIN_COMMITS).unwrap().parse().unwrap();
        run_child_loop(dir, key_path, ack_path, min_commits).await;
    }

    let root = temp_dir("ckpt_gc");
    let db_dir = root.join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let key_path = root.join("master.key");
    let key = load_or_create_persistent_key(&key_path);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "persistent key file must have 0600 permissions"
        );
    }

    let ack_path = root.join("ack_ledger.csv");
    let exe = std::env::current_exe().unwrap();

    // Two consecutive SIGKILL crash-restart cycles (R2-B + R2-D + R2-H).
    for cycle in 1..=2 {
        let ready_marker = ack_path.with_extension("ready");
        let _ = fs::remove_file(&ready_marker);

        let mut child = Command::new(&exe)
            .args(["--exact", TEST_CRASH_CKPT_GC, "--nocapture"])
            .env(ENV_MODE, "child")
            .env(ENV_DIR, &db_dir)
            .env(ENV_KEY_PATH, &key_path)
            .env(ENV_ACK_PATH, &ack_path)
            .env(ENV_MIN_COMMITS, "250")
            .spawn()
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready_marker.exists() {
            assert!(
                Instant::now() < deadline,
                "cycle {cycle}: child failed to reach ready marker"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        // Let background checkpoint + GC interleave briefly before SIGKILL.
        std::thread::sleep(Duration::from_millis(80));
        force_terminate_child(&mut child);
        let exit_status = child.wait().unwrap();
        assert!(!exit_status.success(), "expected SIGKILL non-zero status");

        // Negative check: wrong key must fail encrypted reopen.
        let wrong_key = EncryptionKey::from_bytes([0xeeu8; 32]);
        let wrong_res = Engine::open(disk_cfg(db_dir.clone(), wrong_key, false)).await;
        assert!(wrong_res.is_err(), "wrong encryption key must fail reopen");
        let wrong_err = wrong_res.unwrap_err();
        assert!(
            matches!(
                wrong_err.code,
                ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
            ),
            "unexpected wrong-key error: {wrong_err:?}"
        );

        // Positive recovery check against durable Acknowledged Transaction Oracle.
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false))
            .await
            .unwrap();
        let pass = SecretString::new("Wave16Crash#2026!".to_string());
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
                "SELECT seq_num, val FROM r2_ledger;",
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
                other => panic!("unexpected row shape: {other:?}"),
            })
            .collect();

        let acked = read_ack_ledger(&ack_path);
        assert!(
            acked.len() >= 250 * cycle,
            "cycle {cycle}: expected >= {} acked txns, got {}",
            250 * cycle,
            acked.len()
        );
        for (seq_id, expected_val) in &acked {
            assert_eq!(
                recovered.get(seq_id),
                Some(expected_val),
                "cycle {cycle}: acked txn {seq_id} lost or corrupted after SIGKILL"
            );
        }
        // Any in-flight unacked tail row (at most 1) must still satisfy val == seq_num * 7.
        for (seq_id, val) in &recovered {
            assert_eq!(*val, *seq_id * 7, "torn/corrupted row value for {seq_id}");
        }
        drop(sess);
        drop(engine);
    }

    let _ = fs::remove_dir_all(&root);
}
