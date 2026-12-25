//! Wave 31 Track A/C P0 atomic durable sequence qualification tests:
//! - Monotonic WAL replay watermark guard (`NO CYCLE`)
//! - 32-task concurrent durable `sequence_nextval` with zero duplicates
//! - Concurrent durable allocation interleaved with `checkpoint()`
//! - Real `SIGKILL` crash recovery with persistent encrypted key & ack ledger

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use varta_catalog::{Catalog, SequenceSpec};
use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage};
use varta_query::Params;
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{Limits, RecordId};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_w31_{name}_{}",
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
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    }
}

#[test]
fn wave31_monotonic_wal_replay_never_regresses_no_cycle_sequence() {
    let limits = Limits::default();
    let mut cat = Catalog::new();
    cat.create_sequence(
        SequenceSpec {
            namespace: "public".to_string(),
            name: "mono_seq".to_string(),
            owner: "owner".to_string(),
            start: Some(1),
            increment: 1,
            min_value: Some(1),
            max_value: Some(1000),
            cycle: false,
        },
        false,
        &limits,
    )
    .unwrap();
    let (id, gen, _) = cat.advance_sequence("public", "mono_seq").unwrap();
    cat.apply_sequence_advance("public", "mono_seq", id, gen, 50);
    // Out-of-order stale frame (12 < 50) must NOT regress NO CYCLE watermark.
    cat.apply_sequence_advance("public", "mono_seq", id, gen, 12);
    assert_eq!(
        cat.get_sequence("public", "mono_seq").unwrap().current,
        Some(50)
    );
    assert_eq!(cat.advance_sequence("public", "mono_seq").unwrap().2, 51);
}

#[tokio::test]
async fn wave31_concurrent_32_tasks_and_checkpoint_zero_duplicates() {
    let root = temp_dir("conc_32_ckpt");
    let key = EncryptionKey::from_bytes([0x71u8; 32]);
    let pass = SecretString::new("Wave31Conc!#1".to_string());

    let engine = Engine::open(disk_cfg(root.clone(), key.clone()))
        .await
        .unwrap();
    engine.bootstrap_owner("owner", &pass).unwrap();
    let owner = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE SEQUENCE cseq START WITH 1 INCREMENT BY 1 NO CYCLE;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut handles = Vec::new();
    for _ in 0..32 {
        let sess = owner.clone();
        handles.push(tokio::task::spawn_blocking(move || {
            let mut local = Vec::with_capacity(20);
            for _ in 0..20 {
                local.push(sess.sequence_nextval("public", "cseq").unwrap());
            }
            local
        }));
    }
    let ckpt_sess = owner.clone();
    let ckpt_task = tokio::spawn(async move {
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            ckpt_sess.checkpoint().await.unwrap();
        }
    });

    let mut seen = BTreeSet::new();
    for h in handles {
        for v in h.await.unwrap() {
            assert!(seen.insert(v), "duplicate durable sequence value {v}");
        }
    }
    ckpt_task.await.unwrap();
    assert_eq!(seen.len(), 32 * 20);
    assert_eq!(*seen.iter().next_back().unwrap(), (32 * 20) as i64);
    engine.shutdown_and_wait().await;
    drop(owner);
    drop(engine);

    // Reopen confirms next value strictly exceeds all previously acknowledged values.
    let reopened = Engine::open(disk_cfg(root.clone(), key)).await.unwrap();
    reopened.bootstrap_owner("owner", &pass).unwrap();
    let s2 = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    assert_eq!(
        s2.sequence_nextval("public", "cseq").unwrap(),
        (32 * 20 + 1) as i64
    );

    let _ = fs::remove_dir_all(&root);
}

const ENV_MODE: &str = "VARTA_W31_SEQ_MODE";
const ENV_DB: &str = "VARTA_W31_SEQ_DB";
const ENV_ACK: &str = "VARTA_W31_SEQ_ACK";
const ENV_READY: &str = "VARTA_W31_SEQ_READY";

fn append_ack(path: &Path, val: i64) {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    f.write_all(format!("{val}\n").as_bytes()).unwrap();
    f.sync_all().unwrap();
}

#[tokio::test]
async fn wave31_real_sigkill_durable_sequence_never_reissues_acked() {
    let key = EncryptionKey::from_bytes([0x82u8; 32]);
    let pass = SecretString::new("Wave31Kill!#1".to_string());

    if std::env::var(ENV_MODE).as_deref() == Ok("child") {
        let db = PathBuf::from(std::env::var(ENV_DB).unwrap());
        let ack = PathBuf::from(std::env::var(ENV_ACK).unwrap());
        let ready = PathBuf::from(std::env::var(ENV_READY).unwrap());
        let engine = Engine::open(disk_cfg(db, key)).await.unwrap();
        engine.bootstrap_owner("owner", &pass).unwrap();
        let owner = engine
            .authenticate(Credentials {
                username: "owner".to_string(),
                password: pass,
            })
            .await
            .unwrap();
        owner
            .query_with_language(
                "CREATE SEQUENCE IF NOT EXISTS kill_seq START WITH 1 INCREMENT BY 1 NO CYCLE;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        for i in 1..=10_000i64 {
            let v = owner.sequence_nextval("public", "kill_seq").unwrap();
            append_ack(&ack, v);
            if i == 150 {
                fs::write(&ready, format!("{v}")).unwrap();
            }
        }
        return;
    }

    let root = temp_dir("sigkill_seq");
    let db = root.join("db");
    let ack = root.join("seq_ack.log");
    let ready = root.join("seq.ready");
    fs::create_dir_all(&db).unwrap();

    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "wave31_real_sigkill_durable_sequence_never_reissues_acked",
            "--nocapture",
        ])
        .env(ENV_MODE, "child")
        .env(ENV_DB, &db)
        .env(ENV_ACK, &ack)
        .env(ENV_READY, &ready)
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready.exists() {
        assert!(
            Instant::now() < deadline,
            "child did not reach ready marker"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-9", &child.id().to_string()])
            .status();
    }
    #[cfg(not(unix))]
    {
        child.kill().expect("forced child termination failed");
    }
    let status = child.wait().unwrap();
    assert!(!status.success());

    let text = fs::read_to_string(&ack).unwrap_or_default();
    let max_acked = text
        .lines()
        .filter_map(|l| l.trim().parse::<i64>().ok())
        .max()
        .expect("expected >= 1 acked sequence value");
    assert!(max_acked >= 150, "expected >= 150 acked, got {max_acked}");

    let reopened = Engine::open(disk_cfg(db, key)).await.unwrap();
    reopened.bootstrap_owner("owner", &pass).unwrap();
    let owner = reopened
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let next_val = owner.sequence_nextval("public", "kill_seq").unwrap();
    assert!(
        next_val > max_acked,
        "sequence reissued acked value after SIGKILL: next={next_val}, max_acked={max_acked}"
    );

    let _ = fs::remove_dir_all(&root);
}
