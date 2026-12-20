//! Wave 17 Program B: WAL and Data Durability Closure.
//!
//! Covers:
//! - B1: Failpoint crash boundaries (`BeforeWalWrite`, `DiskFullOnWal`,
//!   `BeforeManifestReplace`, `AfterWalWriteBeforeSync`) preserving committed
//!   DDL, secondary indexes, catalog metadata, and rows across encrypted reopen.
//! - B2: Real `SIGKILL` (`kill -9`) crash-recovery across 1,000+ durable
//!   transactions with `0600` persistent encryption key, DDL + secondary index,
//!   fsynced `ack_ledger.csv` oracle, wrong-key rejection, and repeat restart.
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
use varta_storage::{DiskConfig, Failpoint};
use varta_types::{ErrorCode, RecordId, Value};

const TEST_B2_NAME: &str = "b2_sigkill_1000_txns_with_ddl_index_ack_oracle_and_repeat_restart";
const ENV_MODE: &str = "VARTA_W17_B2_MODE";
const ENV_DIR: &str = "VARTA_W17_B2_DIR";
const ENV_KEY_PATH: &str = "VARTA_W17_B2_KEY_PATH";
const ENV_ACK_PATH: &str = "VARTA_W17_B2_ACK_PATH";
const ENV_MIN_COMMITS: &str = "VARTA_W17_B2_MIN_COMMITS";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_wave17_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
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

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

fn assert_wrong_key_rejected(err: varta_types::VartaError) {
    assert!(
        matches!(
            err.code,
            ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
        ),
        "expected Corruption/Unauthenticated/Internal on wrong-key reopen, got {err:?}"
    );
}

const ACK_FRAME_PREFIX: &str = "ACKV1";

#[derive(Debug, Clone, PartialEq, Eq)]
enum AckLedgerError {
    MalformedRecord {
        line_no: usize,
        raw: String,
    },
    InvalidSequence {
        line_no: usize,
        raw: String,
    },
    ChecksumMismatch {
        line_no: usize,
        raw: String,
    },
    ConflictingDuplicate {
        line_no: usize,
        seq_id: i64,
        prev: i64,
        got: i64,
    },
    OutOfOrder {
        line_no: usize,
        seq_id: i64,
        prev_seq_id: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AckLedgerRecovery {
    records: Vec<(i64, i64)>,
    duplicate_records: usize,
    incomplete_final_record: Option<String>,
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn format_ack_frame(seq_id: i64, val: i64) -> String {
    let payload = format!("{ACK_FRAME_PREFIX}|{seq_id}|{val}");
    let sum = fnv1a64(payload.as_bytes());
    format!("{payload}|{sum:016x}\n")
}

fn append_ack_fsync(ack_path: &Path, seq_id: i64, val: i64) {
    let frame = format_ack_frame(seq_id, val);
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(ack_path)
        .unwrap();
    // Single write_all avoids multi-syscall fragmentation from unbuffered writeln! under SIGKILL.
    f.write_all(frame.as_bytes()).unwrap();
    f.sync_all().unwrap();
}

fn parse_ack_ledger_strict(bytes: &[u8]) -> Result<AckLedgerRecovery, AckLedgerError> {
    if bytes.is_empty() {
        return Ok(AckLedgerRecovery {
            records: Vec::new(),
            duplicate_records: 0,
            incomplete_final_record: None,
        });
    }

    let text = std::str::from_utf8(bytes).map_err(|_| AckLedgerError::MalformedRecord {
        line_no: 0,
        raw: "<non-utf8>".to_string(),
    })?;
    let ends_with_newline = text.ends_with('\n');
    let mut parts: Vec<&str> = text.split('\n').collect();
    if ends_with_newline {
        // Remove trailing empty segment after final '\n'.
        parts.pop();
    }

    let incomplete_final_record = if !ends_with_newline {
        parts.pop().filter(|s| !s.is_empty()).map(str::to_string)
    } else {
        None
    };

    let mut records: Vec<(i64, i64)> = Vec::new();
    let mut seen: BTreeMap<i64, i64> = BTreeMap::new();
    let mut prev_seq_id: Option<i64> = None;
    let mut duplicate_records = 0usize;

    for (idx, line) in parts.into_iter().enumerate() {
        let line_no = idx + 1;
        if line.is_empty() {
            return Err(AckLedgerError::MalformedRecord {
                line_no,
                raw: line.to_string(),
            });
        }
        let fields: Vec<&str> = line.split('|').collect();
        if fields.len() != 4 || fields[0] != ACK_FRAME_PREFIX {
            return Err(AckLedgerError::MalformedRecord {
                line_no,
                raw: line.to_string(),
            });
        }
        let seq_id = fields[1]
            .parse::<i64>()
            .map_err(|_| AckLedgerError::InvalidSequence {
                line_no,
                raw: line.to_string(),
            })?;
        if seq_id <= 0 {
            return Err(AckLedgerError::InvalidSequence {
                line_no,
                raw: line.to_string(),
            });
        }
        let val = fields[2]
            .parse::<i64>()
            .map_err(|_| AckLedgerError::MalformedRecord {
                line_no,
                raw: line.to_string(),
            })?;
        if fields[3].len() != 16 {
            return Err(AckLedgerError::ChecksumMismatch {
                line_no,
                raw: line.to_string(),
            });
        }
        let expected_sum = fnv1a64(format!("{ACK_FRAME_PREFIX}|{seq_id}|{val}").as_bytes());
        let got_sum =
            u64::from_str_radix(fields[3], 16).map_err(|_| AckLedgerError::ChecksumMismatch {
                line_no,
                raw: line.to_string(),
            })?;
        if got_sum != expected_sum {
            return Err(AckLedgerError::ChecksumMismatch {
                line_no,
                raw: line.to_string(),
            });
        }

        if let Some(&prev_val) = seen.get(&seq_id) {
            if prev_val == val {
                duplicate_records += 1;
                continue;
            }
            return Err(AckLedgerError::ConflictingDuplicate {
                line_no,
                seq_id,
                prev: prev_val,
                got: val,
            });
        }
        if let Some(prev) = prev_seq_id {
            if seq_id < prev {
                return Err(AckLedgerError::OutOfOrder {
                    line_no,
                    seq_id,
                    prev_seq_id: prev,
                });
            }
        }
        prev_seq_id = Some(seq_id);
        seen.insert(seq_id, val);
        records.push((seq_id, val));
    }

    Ok(AckLedgerRecovery {
        records,
        duplicate_records,
        incomplete_final_record,
    })
}

fn read_ack_ledger(ack_path: &Path) -> Vec<(i64, i64)> {
    let bytes = fs::read(ack_path).unwrap_or_default();
    let recovery = parse_ack_ledger_strict(&bytes)
        .unwrap_or_else(|e| panic!("ack ledger strict parse failed for {ack_path:?}: {e:?}"));
    if let Some(ref torn) = recovery.incomplete_final_record {
        eprintln!("ack_oracle_recovery: classified incomplete final record: {torn:?}");
    }
    recovery.records
}

fn send_sigkill(pid: u32) {
    let status = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success(), "kill -9 failed");
}

#[tokio::test]
async fn b1_failpoint_crash_boundaries_preserve_acked_ddl_indexes_and_catalog() {
    let dir = temp_dir("b1_failpoints");
    let key = EncryptionKey::generate();
    let pass = SecretString::new("Wave17B1#2026!".to_string());

    // Phase 1: Establish committed DDL (table + secondary index), rows, then test
    // BeforeWalWrite, DiskFullOnWal, and BeforeManifestReplace.
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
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

        sess.query_with_language(
            "CREATE TABLE orders (_id TEXT PRIMARY KEY, customer TEXT NOT NULL, amount INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        sess.query_with_language(
            "CREATE INDEX idx_orders_customer ON orders (customer);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        for (id, cust, amt) in [
            ("ord_1", "cust_a", 100),
            ("ord_2", "cust_b", 200),
            ("ord_3", "cust_a", 300),
        ] {
            sess.query_with_language(
                &format!(
                    "INSERT INTO orders (_id, customer, amount) VALUES ('{id}', '{cust}', {amt});"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }

        // 1. Failpoint::BeforeWalWrite: failed/unacked DML & DDL must not leak.
        engine
            .set_storage_failpoint(Failpoint::BeforeWalWrite)
            .unwrap();
        let err_dml = sess
            .query_with_language(
                "INSERT INTO orders (_id, customer, amount) VALUES ('ord_fail_before_wal', 'cust_a', 999);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(err_dml.code, ErrorCode::StorageError);

        let err_ddl = sess
            .query_with_language(
                "CREATE TABLE ghost_before_wal (_id TEXT PRIMARY KEY);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(err_ddl.code, ErrorCode::StorageError);

        engine.set_storage_failpoint(Failpoint::None).unwrap();

        // 2. Failpoint::DiskFullOnWal: simulated ENOSPC must not leak DML or DDL.
        engine
            .set_storage_failpoint(Failpoint::DiskFullOnWal)
            .unwrap();
        let err_enospc = sess
            .query_with_language(
                "INSERT INTO orders (_id, customer, amount) VALUES ('ord_fail_disk_full', 'cust_b', 888);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(err_enospc.code, ErrorCode::StorageError);

        let err_enospc_ddl = sess
            .query_with_language(
                "CREATE TABLE ghost_disk_full (_id TEXT PRIMARY KEY);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(err_enospc_ddl.code, ErrorCode::StorageError);

        engine.set_storage_failpoint(Failpoint::None).unwrap();

        // Post-clear write succeeds cleanly.
        sess.query_with_language(
            "INSERT INTO orders (_id, customer, amount) VALUES ('ord_4', 'cust_a', 400);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // 3. Failpoint::BeforeManifestReplace: checkpoint fails before manifest swap/WAL truncate.
        engine
            .set_storage_failpoint(Failpoint::BeforeManifestReplace)
            .unwrap();
        let ckpt_err = sess.checkpoint().await.unwrap_err();
        assert_eq!(ckpt_err.code, ErrorCode::StorageError);
        engine.set_storage_failpoint(Failpoint::None).unwrap();
    }

    // Wrong-key reopen must fail closed after BeforeManifestReplace boundary.
    let wrong_key = EncryptionKey::generate();
    let wrong_err = Engine::open(disk_cfg(dir.clone(), wrong_key.clone(), false))
        .await
        .expect_err("wrong encryption key must fail closed");
    assert_wrong_key_rejected(wrong_err);

    // Phase 2: Fresh encrypted reopen after BeforeManifestReplace; verify all committed DDL,
    // index, catalog, and rows survived, then inject AfterWalWriteBeforeSync.
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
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

        let tables = extract_rows(
            sess.query_with_language(
                "SELECT table_name FROM INFORMATION_SCHEMA.TABLES ORDER BY table_name ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        let table_names: Vec<&str> = tables
            .iter()
            .filter_map(|r| match r.get("table_name") {
                Some(Value::String(s)) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            table_names.contains(&"orders"),
            "orders missing from catalog"
        );
        assert!(!table_names.contains(&"ghost_before_wal"));
        assert!(!table_names.contains(&"ghost_disk_full"));

        // Commit one more row before testing AfterWalWriteBeforeSync.
        sess.query_with_language(
            "INSERT INTO orders (_id, customer, amount) VALUES ('ord_5', 'cust_b', 500);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        // 4. Failpoint::AfterWalWriteBeforeSync: returns UnknownCommit and disables writes.
        engine
            .set_storage_failpoint(Failpoint::AfterWalWriteBeforeSync)
            .unwrap();
        let err_sync = sess
            .query_with_language(
                "INSERT INTO orders (_id, customer, amount) VALUES ('ord_unknown_sync', 'cust_c', 777);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(err_sync.code, ErrorCode::UnknownCommit);
        assert!(!engine.is_ready());
        assert!(engine.metrics().write_disabled);

        // Subsequent writes remain blocked while write_disabled is active.
        let blocked = sess
            .query_with_language(
                "INSERT INTO orders (_id, customer, amount) VALUES ('ord_blocked', 'cust_c', 666);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err();
        assert_eq!(blocked.code, ErrorCode::StorageError);
    }

    // Wrong-key reopen must fail closed after AfterWalWriteBeforeSync.
    let wrong_err2 = Engine::open(disk_cfg(dir.clone(), wrong_key, false))
        .await
        .expect_err("wrong encryption key must fail closed");
    assert_wrong_key_rejected(wrong_err2);

    // Phase 3: Fresh encrypted reopen; verify committed DDL, secondary index, catalog,
    // committed rows, absence of failed ops, and post-recovery writes + checkpoint.
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key.clone(), false))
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

        // Catalog metadata survived.
        let cols = extract_rows(
            sess.query_with_language(
                "SELECT column_name FROM INFORMATION_SCHEMA.COLUMNS WHERE table_name = 'orders' ORDER BY column_name ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        let col_names: Vec<&str> = cols
            .iter()
            .filter_map(|r| match r.get("column_name") {
                Some(Value::String(s)) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(col_names, vec!["_id", "amount", "customer"]);

        // Secondary index query returns exact committed rows for cust_a.
        let cust_a_rows = extract_rows(
            sess.query_with_language(
                "SELECT _id, amount FROM orders WHERE customer = 'cust_a' ORDER BY _id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        let cust_a_ids: Vec<&str> = cust_a_rows
            .iter()
            .filter_map(|r| match r.get("_id") {
                Some(Value::String(s)) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(cust_a_ids, vec!["ord_1", "ord_3", "ord_4"]);

        let all_rows = extract_rows(
            sess.query_with_language(
                "SELECT _id, amount FROM orders ORDER BY _id ASC;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        let all_ids: Vec<&str> = all_rows
            .iter()
            .filter_map(|r| match r.get("_id") {
                Some(Value::String(s)) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        for expected in ["ord_1", "ord_2", "ord_3", "ord_4", "ord_5"] {
            assert!(
                all_ids.contains(&expected),
                "missing committed row {expected}"
            );
        }
        for forbidden in ["ord_fail_before_wal", "ord_fail_disk_full", "ord_blocked"] {
            assert!(
                !all_ids.contains(&forbidden),
                "unacked/blocked row {forbidden} leaked"
            );
        }

        // Post-recovery write + checkpoint must succeed.
        sess.query_with_language(
            "INSERT INTO orders (_id, customer, amount) VALUES ('ord_post_recovery', 'cust_a', 900);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let ckpt_seq = sess.checkpoint().await.unwrap();
        assert!(ckpt_seq >= 1);
    }

    // Final reopen confirms post-recovery write + checkpoint persisted.
    {
        let engine = Engine::open(disk_cfg(dir.clone(), key, false))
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
        let rows = extract_rows(
            sess.query_with_language(
                "SELECT _id FROM orders WHERE _id = 'ord_post_recovery';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        assert_eq!(rows.len(), 1);
    }

    let _ = fs::remove_dir_all(&dir);
}

async fn run_b2_child_loop(
    dir: PathBuf,
    key_path: PathBuf,
    ack_path: PathBuf,
    min_commits: i64,
) -> ! {
    let key = load_or_create_persistent_key(&key_path);
    let pass = SecretString::new("Wave17B2#2026!".to_string());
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
            "CREATE TABLE b2_ledger (_id TEXT PRIMARY KEY, seq_num INT NOT NULL, bucket TEXT NOT NULL, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.query_with_language(
            "CREATE INDEX idx_b2_ledger_bucket ON b2_ledger (bucket);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    let existing_rows = extract_rows(
        sess.query_with_language(
            "SELECT seq_num FROM b2_ledger;",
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
        let bucket = format!("b_{}", i % 5);
        sess.query_managed_with_language(
            tx_id,
            &format!(
                "INSERT INTO b2_ledger (_id, seq_num, bucket, val) VALUES ('k_{i}', {i}, '{bucket}', {val});"
            ),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        sess.commit_managed(tx_id).await.unwrap();
        append_ack_fsync(&ack_path, i, val);

        if i == start_seq + min_commits - 1 {
            let marker = ack_path.with_extension("ready");
            fs::write(&marker, format!("{i}")).unwrap();
        }
        i += 1;
    }
}

#[tokio::test]
async fn b2_sigkill_1000_txns_with_ddl_index_ack_oracle_and_repeat_restart() {
    if std::env::var(ENV_MODE).as_deref() == Ok("child") {
        let dir = PathBuf::from(std::env::var(ENV_DIR).unwrap());
        let key_path = PathBuf::from(std::env::var(ENV_KEY_PATH).unwrap());
        let ack_path = PathBuf::from(std::env::var(ENV_ACK_PATH).unwrap());
        let min_commits: i64 = std::env::var(ENV_MIN_COMMITS).unwrap().parse().unwrap();
        run_b2_child_loop(dir, key_path, ack_path, min_commits).await;
    }

    let root = temp_dir("b2_sigkill_1000");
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
    let pass = SecretString::new("Wave17B2#2026!".to_string());
    let per_cycle_min: i64 = 520;

    // Two consecutive SIGKILL crash-restart cycles yielding 1,040+ acked transactions.
    for cycle in 1..=2i64 {
        let ready_marker = ack_path.with_extension("ready");
        let _ = fs::remove_file(&ready_marker);

        let mut child = Command::new(&exe)
            .args(["--exact", TEST_B2_NAME, "--nocapture"])
            .env(ENV_MODE, "child")
            .env(ENV_DIR, &db_dir)
            .env(ENV_KEY_PATH, &key_path)
            .env(ENV_ACK_PATH, &ack_path)
            .env(ENV_MIN_COMMITS, per_cycle_min.to_string())
            .spawn()
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(120);
        while !ready_marker.exists() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("cycle {cycle}: child exited prematurely with {status}");
            }
            assert!(
                Instant::now() < deadline,
                "cycle {cycle}: child failed to reach ready marker"
            );
            std::thread::sleep(Duration::from_millis(25));
        }

        // Allow background checkpoint + GC to interleave briefly before SIGKILL.
        std::thread::sleep(Duration::from_millis(60));
        send_sigkill(child.id());
        let exit_status = child.wait().unwrap();
        assert!(!exit_status.success(), "expected SIGKILL non-zero status");
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt as _;
            assert_eq!(exit_status.signal(), Some(9), "expected SIGKILL (signal 9)");
        }

        // Negative check: wrong encryption key must fail closed.
        let wrong_key = EncryptionKey::from_bytes([0xabu8; 32]);
        let wrong_err = Engine::open(disk_cfg(db_dir.clone(), wrong_key, false))
            .await
            .expect_err("wrong encryption key must fail reopen");
        assert_wrong_key_rejected(wrong_err);

        // Positive recovery check against durable ack_ledger.csv oracle.
        let engine = Engine::open(disk_cfg(db_dir.clone(), key.clone(), false))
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

        let rows = extract_rows(
            sess.query_with_language(
                "SELECT seq_num, bucket, val FROM b2_ledger;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        );
        let recovered: BTreeMap<i64, (String, i64)> = rows
            .into_iter()
            .map(
                |r| match (r.get("seq_num"), r.get("bucket"), r.get("val")) {
                    (Some(Value::Int(s)), Some(Value::String(b)), Some(Value::Int(v))) => {
                        (*s, (b.clone(), *v))
                    }
                    other => panic!("unexpected row shape: {other:?}"),
                },
            )
            .collect();

        let acked = read_ack_ledger(&ack_path);
        let expected_min = (per_cycle_min * cycle) as usize;
        assert!(
            acked.len() >= expected_min,
            "cycle {cycle}: expected >= {expected_min} acked txns, got {}",
            acked.len()
        );
        if cycle == 2 {
            assert!(
                acked.len() >= 1000,
                "expected 1,000+ total acked txns after cycle 2, got {}",
                acked.len()
            );
        }

        for (seq_id, expected_val) in &acked {
            let expected_bucket = format!("b_{}", seq_id % 5);
            assert_eq!(
                recovered.get(seq_id),
                Some(&(expected_bucket, *expected_val)),
                "cycle {cycle}: acked txn {seq_id} lost or corrupted after SIGKILL"
            );
        }
        // Any in-flight unacked tail row (at most 1) must still be internally consistent.
        for (seq_id, (bucket, val)) in &recovered {
            assert_eq!(*val, *seq_id * 7, "torn/corrupted val for {seq_id}");
            assert_eq!(
                bucket,
                &format!("b_{}", seq_id % 5),
                "torn/corrupted bucket for {seq_id}"
            );
        }

        // Verify secondary index consistency across all 5 buckets.
        let mut indexed_total = 0usize;
        for b in 0..5i64 {
            let bucket_name = format!("b_{b}");
            let idx_rows = extract_rows(
                sess.query_with_language(
                    &format!("SELECT seq_num, val FROM b2_ledger WHERE bucket = '{bucket_name}';"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            );
            for r in &idx_rows {
                let s = match r.get("seq_num") {
                    Some(Value::Int(v)) => *v,
                    other => panic!("expected Int seq_num, got {other:?}"),
                };
                let v = match r.get("val") {
                    Some(Value::Int(v)) => *v,
                    other => panic!("expected Int val, got {other:?}"),
                };
                assert_eq!(s % 5, b);
                assert_eq!(v, s * 7);
            }
            indexed_total += idx_rows.len();
        }
        assert_eq!(indexed_total, recovered.len());

        // Post-recovery write check after final cycle.
        if cycle == 2 {
            let next_seq = recovered.keys().copied().max().unwrap_or(0) + 1;
            let next_val = next_seq * 7;
            let next_bucket = format!("b_{}", next_seq % 5);
            sess.query_with_language(
                &format!(
                    "INSERT INTO b2_ledger (_id, seq_num, bucket, val) VALUES ('k_{next_seq}', {next_seq}, '{next_bucket}', {next_val});"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            let post_rows = extract_rows(
                sess.query_with_language(
                    &format!("SELECT val FROM b2_ledger WHERE _id = 'k_{next_seq}';"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
            );
            assert_eq!(post_rows.len(), 1);
            assert_eq!(post_rows[0].get("val"), Some(&Value::Int(next_val)));
        }
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ack_oracle_valid_framed_records_roundtrip() {
    let buf = format!("{}{}", format_ack_frame(1, 7), format_ack_frame(2, 14));
    let r = parse_ack_ledger_strict(buf.as_bytes()).unwrap();
    assert_eq!(r.records, vec![(1, 7), (2, 14)]);
    assert_eq!(r.duplicate_records, 0);
    assert!(r.incomplete_final_record.is_none());
}

#[test]
fn ack_oracle_truncated_final_record_is_classified() {
    let mut buf = format!("{}{}", format_ack_frame(1, 7), format_ack_frame(2, 14));
    buf.push_str("ACKV1|3|2");
    let r = parse_ack_ledger_strict(buf.as_bytes()).unwrap();
    assert_eq!(r.records, vec![(1, 7), (2, 14)]);
    assert_eq!(r.incomplete_final_record.as_deref(), Some("ACKV1|3|2"));
}

#[test]
fn ack_oracle_corrupted_complete_record_fails_closed() {
    let frame = format_ack_frame(1, 7).replace("|7|", "|8|");
    let err = parse_ack_ledger_strict(frame.as_bytes()).unwrap_err();
    assert!(matches!(
        err,
        AckLedgerError::ChecksumMismatch { line_no: 1, .. }
    ));
}

#[test]
fn ack_oracle_invalid_interior_record_fails_closed() {
    let buf = format!(
        "{}ACKV1|bad|14|0000000000000000\n{}",
        format_ack_frame(1, 7),
        format_ack_frame(3, 21)
    );
    let err = parse_ack_ledger_strict(buf.as_bytes()).unwrap_err();
    assert!(matches!(
        err,
        AckLedgerError::InvalidSequence { line_no: 2, .. }
    ));
}

#[test]
fn ack_oracle_duplicate_ack_does_not_inflate_and_conflict_fails_closed() {
    let dup = format!("{}{}", format_ack_frame(1, 7), format_ack_frame(1, 7));
    let r = parse_ack_ledger_strict(dup.as_bytes()).unwrap();
    assert_eq!(r.records, vec![(1, 7)]);
    assert_eq!(r.duplicate_records, 1);

    let conflict = format!("{}{}", format_ack_frame(1, 7), format_ack_frame(1, 9));
    let err = parse_ack_ledger_strict(conflict.as_bytes()).unwrap_err();
    assert!(matches!(
        err,
        AckLedgerError::ConflictingDuplicate {
            seq_id: 1,
            prev: 7,
            got: 9,
            ..
        }
    ));
}

#[test]
fn ack_oracle_out_of_order_ack_fails_closed() {
    let buf = format!("{}{}", format_ack_frame(5, 35), format_ack_frame(3, 21));
    let err = parse_ack_ledger_strict(buf.as_bytes()).unwrap_err();
    assert!(matches!(
        err,
        AckLedgerError::OutOfOrder {
            seq_id: 3,
            prev_seq_id: 5,
            ..
        }
    ));
}

#[test]
fn ack_oracle_missing_expected_ack_detected() {
    let buf = format!("{}{}", format_ack_frame(1, 7), format_ack_frame(3, 21));
    let r = parse_ack_ledger_strict(buf.as_bytes()).unwrap();
    let seqs: Vec<i64> = r.records.iter().map(|(s, _)| *s).collect();
    assert_eq!(seqs, vec![1, 3]);
    assert!(!seqs.contains(&2), "missing seq 2 must remain detectable");
}
