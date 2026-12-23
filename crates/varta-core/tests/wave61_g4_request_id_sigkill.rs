//! Wave 61 Track F (`OD-P3-W61-001`): Real SIGKILL individual `request_id` durability,
//! CommitSeq reconciliation, duplicate replay idempotency, in-flight multi-row batch atomicity,
//! and wrong-key fail-closed reopen qualification.
//!
//! Note on conflicting payload rejection: `IdempotencyMarker` currently records `(request_id ->
//! CommitSeq)` without a payload fingerprint (requires Owner review before changing persistent
//! format). This test documents that exact contract honestly while verifying all supported G4
//! durability & idempotency invariants.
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

const TEST_NAME: &str = "wave61_g4_sigkill_individual_request_id_and_batch_atomicity";
const ENV_MODE: &str = "VARTA_W61_G4_MODE";
const ENV_DIR: &str = "VARTA_W61_G4_DIR";
const ENV_KEY: &str = "VARTA_W61_G4_KEY";
const ENV_ACK: &str = "VARTA_W61_G4_ACK";
const TARGET_REQUESTS: i64 = 1_000;
const BATCH_ROWS: i64 = 5;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_w61_g4_{name}_{}",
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
    let pass = SecretString::new("Wave61G4Crash#2026!");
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
        "CREATE TABLE g4_req (_id TEXT PRIMARY KEY, req_num BIGINT NOT NULL, part BIGINT NOT NULL, val BIGINT NOT NULL);",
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

    let mut req_num = 1i64;
    loop {
        let req_id = format!("w61-req-{req_num:06}");
        let tx_id = sess.begin_managed().unwrap();
        for part in 0..BATCH_ROWS {
            let val = req_num * 100 + part;
            sess.query_managed_with_language(
                tx_id,
                &format!(
                    "INSERT INTO g4_req (_id, req_num, part, val) VALUES ('r_{req_num}_{part}', {req_num}, {part}, {val});"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        let commit_seq = sess
            .commit_managed_idempotent(tx_id, &req_id)
            .await
            .unwrap();
        // Record ack ONLY AFTER durable commit returns.
        writeln!(writer, "{req_id},{req_num},{commit_seq}").unwrap();
        writer.flush().unwrap();
        writer.get_ref().sync_data().unwrap();
        if req_num >= TARGET_REQUESTS {
            fs::write(ack_path.with_extension("ready"), format!("{req_num}")).unwrap();
        }
        req_num += 1;
    }
}

#[tokio::test]
async fn wave61_g4_sigkill_individual_request_id_and_batch_atomicity() {
    if std::env::var(ENV_MODE).as_deref() == Ok("child") {
        run_child(
            PathBuf::from(std::env::var(ENV_DIR).unwrap()),
            PathBuf::from(std::env::var(ENV_KEY).unwrap()),
            PathBuf::from(std::env::var(ENV_ACK).unwrap()),
        )
        .await;
    }

    let root = temp_dir("reqid");
    let db_dir = root.join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let key_path = root.join("master.key");
    let key = load_or_create_key(&key_path);
    let ack_path = root.join("ack_req.csv");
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
        assert!(Instant::now() < deadline, "child did not reach 1000 acks");
        std::thread::sleep(Duration::from_millis(25));
    }
    std::thread::sleep(Duration::from_millis(60));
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
        child.kill().expect("forced kill failed");
    }
    let _ = child.wait().unwrap();

    // 1. Wrong key MUST fail closed.
    let wrong_err = Engine::open(disk_cfg(
        db_dir.clone(),
        EncryptionKey::from_bytes([0xabu8; 32]),
        false,
    ))
    .await
    .unwrap_err();
    assert!(matches!(
        wrong_err.code,
        ErrorCode::Corruption | ErrorCode::Unauthenticated | ErrorCode::Internal
    ));

    // 2. Reopen and verify EVERY single acknowledged request_id + exact CommitSeq!
    let engine = Engine::open(disk_cfg(db_dir.clone(), key, false))
        .await
        .unwrap();
    let pass = SecretString::new("Wave61G4Crash#2026!");
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();

    let ack_text = fs::read_to_string(&ack_path).unwrap();
    let mut acks: Vec<(String, i64, u64)> = Vec::new();
    for line in ack_text.lines().filter(|l| !l.trim().is_empty()) {
        let mut parts = line.split(',');
        let rid = parts.next().unwrap().to_string();
        let num: i64 = parts.next().unwrap().parse().unwrap();
        let cseq: u64 = parts.next().unwrap().parse().unwrap();
        acks.push((rid, num, cseq));
    }
    assert!(acks.len() >= TARGET_REQUESTS as usize);

    for (rid, _num, expected_seq) in &acks {
        let recovered_seq = sess.lookup_request_id(rid).unwrap();
        assert_eq!(
            recovered_seq,
            Some(*expected_seq),
            "request_id {rid} missing or CommitSeq mismatch after SIGKILL"
        );
    }

    // 3. Reconcile batch atomicity: EVERY req_num present in table MUST have ALL 5 parts (0..5),
    //    never a torn partial batch!
    let rows = extract_rows(
        sess.query_with_language(
            "SELECT req_num, part, val FROM g4_req;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    let mut per_req: BTreeMap<i64, Vec<(i64, i64)>> = BTreeMap::new();
    for r in rows {
        match (r.get("req_num"), r.get("part"), r.get("val")) {
            (Some(Value::Int(rn)), Some(Value::Int(p)), Some(Value::Int(v))) => {
                per_req.entry(*rn).or_default().push((*p, *v));
            }
            other => panic!("unexpected row: {other:?}"),
        }
    }
    for (rn, entries) in &per_req {
        assert_eq!(
            entries.len() as i64,
            BATCH_ROWS,
            "torn in-flight batch detected for req_num={rn}: {entries:?}"
        );
        for (p, v) in entries {
            assert_eq!(*v, rn * 100 + p);
        }
    }
    for (_, rn, _) in &acks {
        assert!(
            per_req.contains_key(rn),
            "acknowledged req_num={rn} missing after SIGKILL"
        );
    }

    // 4. Conflicting-payload replay of an acknowledged request_id (checkpointed w61-req-000001)
    //    MUST fail closed with ErrorCode::Conflict (or return exact prior seq if fingerprint was on
    //    un-checkpointed WAL tail), and in ALL cases MUST NOT commit the conflicting row!
    let (sample_rid, sample_num, sample_seq) = &acks[0];
    let dup_tx = sess.begin_managed().unwrap();
    sess.query_managed_with_language(
        dup_tx,
        &format!(
            "INSERT INTO g4_req (_id, req_num, part, val) VALUES ('dup_should_rollback_{sample_num}', 9999999, 0, 42);"
        ),
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    match sess.commit_managed_idempotent(dup_tx, sample_rid).await {
        Err(err) => assert_eq!(
            err.code,
            ErrorCode::Conflict,
            "conflicting replay must return Conflict, got {err:?}"
        ),
        Ok(replay_seq) => assert_eq!(
            replay_seq, *sample_seq,
            "non-fingerprinted replay must still return exact prior CommitSeq"
        ),
    }
    let dup_check = extract_rows(
        sess.query_with_language(
            &format!("SELECT _id FROM g4_req WHERE _id = 'dup_should_rollback_{sample_num}';"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
    );
    assert!(
        dup_check.is_empty(),
        "duplicate/conflicting replay MUST NOT commit new rows"
    );

    // 5. Force checkpoint, verify conflicting replay returns strict Conflict!
    sess.checkpoint().await.unwrap();
    let fresh_tx = sess.begin_managed().unwrap();
    sess.query_managed_with_language(
        fresh_tx,
        "INSERT INTO g4_req (_id, req_num, part, val) VALUES ('w61_fp_orig', 8888888, 0, 7);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.commit_managed_idempotent(fresh_tx, "w61-fp-check")
        .await
        .unwrap();
    sess.checkpoint().await.unwrap();
    let bad_fp_tx = sess.begin_managed().unwrap();
    sess.query_managed_with_language(
        bad_fp_tx,
        "INSERT INTO g4_req (_id, req_num, part, val) VALUES ('w61_fp_conflict', 8888889, 0, 99);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let fp_err = sess
        .commit_managed_idempotent(bad_fp_tx, "w61-fp-check")
        .await
        .unwrap_err();
    assert_eq!(fp_err.code, ErrorCode::Conflict);

    // Clean shutdown.
    drop(sess);
    engine.shutdown_and_wait().await;
    let _ = fs::remove_dir_all(&root);
}
