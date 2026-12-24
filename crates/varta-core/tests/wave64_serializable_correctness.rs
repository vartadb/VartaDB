//! Wave 64 Track I — Native Serializable Snapshot Isolation (SSI) Correctness Suite (`ADR-0032`).
//!
//! Covers:
//! - Exact `W64_04` concurrent booking race at 8, 16, 32, and 64 clients (unindexed & indexed),
//!   barrier-synchronized on the empty predicate snapshot, verifying `confirmed == 1`, exact
//!   winner/40001 counts, and bounded retry convergence.
//! - Classic write-skew (two-row invariant).
//! - Phantom inserts & empty predicate ranges (`COUNT(*) == 0` -> concurrent `INSERT`).
//! - Lost updates and read/write conflicts (including read-only anomaly).
//! - Independent non-conflicting transactions (disjoint indexed rooms & disjoint tables commit
//!   concurrently with zero `40001` aborts — proving no blanket serialization).
//! - `SQLSTATE 40001` propagation and bounded retry convergence.
//! - Savepoints, rollback, cooperative cancellation, and session termination / SIREAD cleanup.
//! - Concurrent encrypted checkpoint + reopen parity.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Barrier;
use varta_core::{
    CancelToken, DurabilityMode, Engine, EngineConfig, IsolationLevel, LifecycleConfig,
    QueryLanguage,
};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, RecordId, Value};

const OWNER_PASS: &str = "Wave64Ssi#2026!";

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_w64_ssi_{label}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn creds() -> Credentials {
    Credentials {
        username: "owner".to_string(),
        password: SecretString::new(OWNER_PASS),
    }
}

async fn open_memory_engine() -> (Arc<Engine>, varta_core::Session) {
    let eng = Arc::new(Engine::open(EngineConfig::default()).await.unwrap());
    eng.bootstrap_owner("owner", &SecretString::new(OWNER_PASS))
        .unwrap();
    let sess = eng.authenticate(creds()).await.unwrap();
    (eng, sess)
}

fn disk_config(dir: PathBuf, key: EncryptionKey) -> EngineConfig {
    EngineConfig {
        durable_security_catalog: true,
        durability: DurabilityMode::Disk {
            data_dir: dir,
            disk_config: DiskConfig {
                encryption_key: Some(key),
                group_commit: None,
                ..DiskConfig::default()
            },
        },
        lifecycle_config: LifecycleConfig {
            auto_maintenance: false,
            ..LifecycleConfig::default()
        },
        ..EngineConfig::default()
    }
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

fn extract_i64(out: QueryOutput, col: &str) -> i64 {
    let rows = extract_rows(out);
    match rows.first().and_then(|r| r.get(col)) {
        Some(Value::Int(v)) => *v,
        other => panic!("expected Int column '{col}', got {other:?}"),
    }
}

async fn create_bookings_table(sess: &varta_core::Session, indexed: bool) {
    sess.query_with_language(
        "CREATE TABLE bookings (_id TEXT PRIMARY KEY, room TEXT NOT NULL, start_ts BIGINT NOT NULL, end_ts BIGINT NOT NULL, status TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    if indexed {
        sess.query_with_language(
            "CREATE INDEX idx_bookings_room ON bookings (room);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }
}

async fn run_booking_race_wave(clients: usize, indexed: bool) {
    let (eng, sess) = open_memory_engine().await;
    create_bookings_table(&sess, indexed).await;

    let read_barrier = Arc::new(Barrier::new(clients));
    let commit_barrier = Arc::new(Barrier::new(clients));
    let winners = Arc::new(AtomicUsize::new(0));
    let rejected_40001 = Arc::new(AtomicUsize::new(0));
    let retry_aborts = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::with_capacity(clients);
    for i in 0..clients {
        let s = sess.clone();
        let read_b = Arc::clone(&read_barrier);
        let commit_b = Arc::clone(&commit_barrier);
        let winners_c = Arc::clone(&winners);
        let rejected_c = Arc::clone(&rejected_40001);
        let retry_aborts_c = Arc::clone(&retry_aborts);
        handles.push(tokio::spawn(async move {
            let mut attempt = 0usize;
            let max_attempts = 16usize;
            loop {
                let mut tx = s
                    .begin_with_isolation(IsolationLevel::Serializable)
                    .await
                    .unwrap();
                if attempt == 0 {
                    // Ensure all clients capture the exact same empty snapshot.
                    read_b.wait().await;
                }
                let count_out = tx
                    .query_with_language(
                        "SELECT COUNT(*) AS cnt FROM bookings WHERE room = 'r1' AND start_ts < 20 AND end_ts > 10 AND status = 'confirmed';",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                let count = extract_i64(count_out, "cnt");
                if count == 0 {
                    tx.query_with_language(
                        &format!(
                            "INSERT INTO bookings (_id, room, start_ts, end_ts, status) VALUES ('b_{clients}_{i}_{attempt}', 'r1', 10, 20, 'confirmed');"
                        ),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                }
                if attempt == 0 {
                    // Force all clients to have staged their INSERT before any commits.
                    commit_b.wait().await;
                }
                match tx.commit().await {
                    Ok(_) => {
                        if count == 0 {
                            winners_c.fetch_add(1, Ordering::SeqCst);
                        }
                        break;
                    }
                    Err(err) => {
                        assert_eq!(err.code, ErrorCode::Conflict, "unexpected error: {err:?}");
                        assert_eq!(err.sqlstate(), "40001");
                        if attempt == 0 {
                            rejected_c.fetch_add(1, Ordering::SeqCst);
                        } else {
                            retry_aborts_c.fetch_add(1, Ordering::SeqCst);
                        }
                        attempt += 1;
                        assert!(
                            attempt < max_attempts,
                            "client {i} failed to converge within {max_attempts} retries"
                        );
                    }
                }
            }
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    let confirmed = extract_i64(
        sess.query_with_language(
            "SELECT COUNT(*) AS cnt FROM bookings WHERE room = 'r1' AND status = 'confirmed';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
        "cnt",
    );

    assert_eq!(
        confirmed, 1,
        "clients={clients} indexed={indexed} violated single-booking invariant"
    );
    assert_eq!(
        winners.load(Ordering::SeqCst),
        1,
        "clients={clients} indexed={indexed} expected exactly 1 winner"
    );
    assert_eq!(
        rejected_40001.load(Ordering::SeqCst),
        clients - 1,
        "clients={clients} indexed={indexed} expected all losers aborted with SQLSTATE 40001"
    );
    let _ = retry_aborts.load(Ordering::SeqCst);
    assert_eq!(eng.ssi_stats().unwrap().siread_entries, 0);
}

#[tokio::test]
async fn w64_04_booking_race_8_16_32_64_unindexed_and_indexed() {
    for clients in [8usize, 16, 32, 64] {
        run_booking_race_wave(clients, false).await;
        run_booking_race_wave(clients, true).await;
    }
}

#[tokio::test]
async fn w64_classic_write_skew_two_row_invariant() {
    let (eng, sess) = open_memory_engine().await;
    sess.query_with_language(
        "CREATE TABLE oncall (_id TEXT PRIMARY KEY, active BOOLEAN NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO oncall (_id, active) VALUES ('alice', true);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO oncall (_id, active) VALUES ('bob', true);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();

    let c1 = extract_i64(
        t1.query_with_language(
            "SELECT COUNT(*) AS cnt FROM oncall WHERE active = true;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
        "cnt",
    );
    let c2 = extract_i64(
        t2.query_with_language(
            "SELECT COUNT(*) AS cnt FROM oncall WHERE active = true;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
        "cnt",
    );
    assert_eq!((c1, c2), (2, 2));

    t1.query_with_language(
        "UPDATE oncall SET active = false WHERE _id = 'alice';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        "UPDATE oncall SET active = false WHERE _id = 'bob';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    t1.commit().await.unwrap();
    let err = t2.commit().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(err.sqlstate(), "40001");

    let remaining = extract_i64(
        sess.query_with_language(
            "SELECT COUNT(*) AS cnt FROM oncall WHERE active = true;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
        "cnt",
    );
    assert_eq!(remaining, 1);
    assert_eq!(eng.ssi_stats().unwrap().siread_entries, 0);
}

#[tokio::test]
async fn w64_phantom_insert_empty_range_predicate_indexed_and_unindexed() {
    for indexed in [false, true] {
        let (eng, sess) = open_memory_engine().await;
        sess.query_with_language(
            "CREATE TABLE ledger (_id TEXT PRIMARY KEY, bucket BIGINT NOT NULL, amt BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        if indexed {
            sess.query_with_language(
                "CREATE INDEX idx_ledger_bucket ON ledger (bucket);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        }
        // Seed outside target empty range [100, 200].
        sess.query_with_language(
            "INSERT INTO ledger (_id, bucket, amt) VALUES ('outside', 10, 50);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        let mut t1 = sess
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        let mut t2 = sess
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();

        assert_eq!(
            extract_i64(
                t1.query_with_language(
                    "SELECT COUNT(*) AS cnt FROM ledger WHERE bucket >= 100 AND bucket <= 200;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
                "cnt"
            ),
            0
        );
        assert_eq!(
            extract_i64(
                t2.query_with_language(
                    "SELECT COUNT(*) AS cnt FROM ledger WHERE bucket >= 100 AND bucket <= 200;",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
                "cnt"
            ),
            0
        );

        t1.query_with_language(
            "INSERT INTO ledger (_id, bucket, amt) VALUES ('p1', 120, 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        t2.query_with_language(
            "INSERT INTO ledger (_id, bucket, amt) VALUES ('p2', 180, 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

        t1.commit().await.unwrap();
        let err = t2.commit().await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert_eq!(err.sqlstate(), "40001");

        let count_in_range = extract_i64(
            sess.query_with_language(
                "SELECT COUNT(*) AS cnt FROM ledger WHERE bucket >= 100 AND bucket <= 200;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
            "cnt",
        );
        assert_eq!(count_in_range, 1);
        assert_eq!(eng.ssi_stats().unwrap().siread_entries, 0);
    }
}

#[tokio::test]
async fn w64_lost_update_and_read_write_conflicts() {
    let (eng, sess) = open_memory_engine().await;
    sess.query_with_language(
        "CREATE TABLE kv (_id TEXT PRIMARY KEY, val BIGINT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO kv (_id, val) VALUES ('x', 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "INSERT INTO kv (_id, val) VALUES ('y', 0);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    // Lost update prevention.
    let mut t1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let v1 = extract_i64(
        t1.query_with_language(
            "SELECT val FROM kv WHERE _id = 'x';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
        "val",
    );
    let v2 = extract_i64(
        t2.query_with_language(
            "SELECT val FROM kv WHERE _id = 'x';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap(),
        "val",
    );
    t1.query_with_language(
        &format!("UPDATE kv SET val = {} WHERE _id = 'x';", v1 + 5),
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t2.query_with_language(
        &format!("UPDATE kv SET val = {} WHERE _id = 'x';", v2 + 7),
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    t1.commit().await.unwrap();
    let err = t2.commit().await.unwrap_err();
    assert_eq!(err.sqlstate(), "40001");
    assert_eq!(
        extract_i64(
            sess.query_with_language(
                "SELECT val FROM kv WHERE _id = 'x';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
            "val"
        ),
        15
    );

    // Read-only anomaly (T1 reads x=15 writes y=1, T2 reads y=0 writes x=20 commits,
    // T3 read-only sees x=20 and y=0 commits -> T1 must abort with SQLSTATE 40001).
    let mut r1 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut r2 = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = r1
        .query_with_language(
            "SELECT val FROM kv WHERE _id = 'x';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = r2
        .query_with_language(
            "SELECT val FROM kv WHERE _id = 'y';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    r1.query_with_language(
        "UPDATE kv SET val = 1 WHERE _id = 'y';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    r2.query_with_language(
        "UPDATE kv SET val = 20 WHERE _id = 'x';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    r2.commit().await.unwrap();

    let mut r3_ro = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let ro_x = extract_i64(
        r3_ro
            .query_with_language(
                "SELECT val FROM kv WHERE _id = 'x';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        "val",
    );
    let ro_y = extract_i64(
        r3_ro
            .query_with_language(
                "SELECT val FROM kv WHERE _id = 'y';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        "val",
    );
    assert_eq!((ro_x, ro_y), (20, 0));
    r3_ro.commit().await.unwrap();

    let err_ro = r1.commit().await.unwrap_err();
    assert_eq!(err_ro.code, ErrorCode::Conflict);
    assert_eq!(err_ro.sqlstate(), "40001");
    assert_eq!(eng.ssi_stats().unwrap().siread_entries, 0);
}

#[tokio::test]
async fn w64_independent_non_conflicting_rooms_and_tables_no_blanket_serialization() {
    let (eng, sess) = open_memory_engine().await;
    create_bookings_table(&sess, true).await;
    sess.query_with_language(
        "CREATE TABLE audit_notes (_id TEXT PRIMARY KEY, room TEXT NOT NULL, note TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    sess.query_with_language(
        "CREATE INDEX idx_audit_notes_room ON audit_notes (room);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();

    let n = 16usize;
    let barrier = Arc::new(Barrier::new(n));
    let mut handles = Vec::with_capacity(n);

    // Each client operates on its own distinct indexed room concurrently — zero aborts expected.
    for i in 0..n {
        let s = sess.clone();
        let b = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            let mut tx = s
                .begin_with_isolation(IsolationLevel::Serializable)
                .await
                .unwrap();
            let room = format!("room-{i}");
            let cnt = extract_i64(
                tx.query_with_language(
                    &format!(
                        "SELECT COUNT(*) AS cnt FROM bookings WHERE room = '{room}' AND start_ts < 20 AND end_ts > 10 AND status = 'confirmed';"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap(),
                "cnt",
            );
            assert_eq!(cnt, 0);
            b.wait().await;
            tx.query_with_language(
                &format!(
                    "INSERT INTO bookings (_id, room, start_ts, end_ts, status) VALUES ('ind_{i}', '{room}', 10, 20, 'confirmed');"
                ),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    // Disjoint tables concurrently — zero aborts expected.
    let mut t_bookings = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let mut t_notes = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = t_bookings
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM bookings;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let _ = t_notes
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM audit_notes;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    t_bookings
        .query_with_language(
            "INSERT INTO bookings (_id, room, start_ts, end_ts, status) VALUES ('ind_extra', 'room-extra', 10, 20, 'confirmed');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    t_notes
        .query_with_language(
            "INSERT INTO audit_notes (_id, room, note) VALUES ('n1', 'room-1', 'ok');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    t_bookings.commit().await.unwrap();
    t_notes.commit().await.unwrap();

    assert_eq!(
        eng.ssi_stats().unwrap().serialization_aborts,
        0,
        "independent non-conflicting transactions must never trigger serialization aborts"
    );
    assert_eq!(
        extract_i64(
            sess.query_with_language(
                "SELECT COUNT(*) AS cnt FROM bookings;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
            "cnt"
        ),
        (n + 1) as i64
    );
    assert_eq!(eng.ssi_stats().unwrap().siread_entries, 0);
}

#[tokio::test]
async fn w64_savepoints_rollback_cancellation_and_session_termination() {
    let (eng, sess) = open_memory_engine().await;
    create_bookings_table(&sess, true).await;

    // Savepoint rollback discards rolled-back INSERT while retaining outer Serializable protection.
    let mut tx = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    assert_eq!(
        extract_i64(
            tx.query_with_language(
                "SELECT COUNT(*) AS cnt FROM bookings WHERE room = 'sp-room';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
            "cnt"
        ),
        0
    );
    tx.query_with_language("SAVEPOINT sp1;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap();
    tx.query_with_language(
        "INSERT INTO bookings (_id, room, start_ts, end_ts, status) VALUES ('sp_a', 'sp-room', 10, 20, 'confirmed');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    tx.query_with_language(
        "ROLLBACK TO SAVEPOINT sp1;",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    tx.query_with_language(
        "INSERT INTO bookings (_id, room, start_ts, end_ts, status) VALUES ('sp_b', 'sp-room', 10, 20, 'confirmed');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    tx.query_with_language("RELEASE SAVEPOINT sp1;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        extract_i64(
            sess.query_with_language(
                "SELECT COUNT(*) AS cnt FROM bookings WHERE room = 'sp-room';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
            "cnt"
        ),
        1
    );

    // Explicit rollback releases SIREAD state cleanly.
    let mut rb = sess
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    let _ = rb
        .query_with_language(
            "SELECT COUNT(*) AS cnt FROM bookings WHERE room = 'rb-room';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    rb.query_with_language(
        "INSERT INTO bookings (_id, room, start_ts, end_ts, status) VALUES ('rb1', 'rb-room', 10, 20, 'confirmed');",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    rb.rollback();
    assert_eq!(eng.ssi_stats().unwrap().siread_entries, 0);

    // Pre-cancelled token inside managed Serializable txn returns Cancelled without leaking state.
    let temp_sess = eng.authenticate(creds()).await.unwrap();
    let managed_id = temp_sess
        .begin_managed_with_isolation(IsolationLevel::Serializable)
        .unwrap();
    let cancel = CancelToken::new();
    cancel.cancel();
    let cancel_err = temp_sess
        .query_managed_with_sql_dialect_cancel(
            managed_id,
            "SELECT COUNT(*) AS cnt FROM bookings;",
            Params::new(),
            varta_core::SqlDialect::Postgres,
            Some(&cancel),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            cancel_err.code,
            ErrorCode::Cancelled | ErrorCode::DeadlineExceeded
        ),
        "unexpected cancel error code: {cancel_err:?}"
    );
    assert_eq!(cancel_err.sqlstate(), "57014");
    // Explicit rollback of managed txn after cancellation releases SSI state cleanly.
    temp_sess.rollback_managed(managed_id).unwrap();
    temp_sess.logout().unwrap();
    assert_eq!(eng.ssi_stats().unwrap().active_serializable, 0);
    assert_eq!(eng.ssi_stats().unwrap().siread_entries, 0);

    // Dropping an uncommitted SessionTransaction also releases SSI state cleanly.
    {
        let mut dropped_tx = sess
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        let _ = dropped_tx
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM bookings WHERE room = 'drop-room';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        assert!(eng.ssi_stats().unwrap().siread_entries > 0);
    }
    assert_eq!(eng.ssi_stats().unwrap().active_serializable, 0);
    assert_eq!(eng.ssi_stats().unwrap().siread_entries, 0);
}

#[tokio::test]
async fn w64_checkpoint_concurrency_and_encrypted_reopen_parity() {
    let dir = temp_dir("ckpt_reopen");
    let key = EncryptionKey::generate();

    {
        let eng = Arc::new(
            Engine::open(disk_config(dir.clone(), key.clone()))
                .await
                .unwrap(),
        );
        eng.bootstrap_owner("owner", &SecretString::new(OWNER_PASS))
            .unwrap();
        let sess = eng.authenticate(creds()).await.unwrap();
        create_bookings_table(&sess, true).await;

        let clients = 16usize;
        let read_b = Arc::new(Barrier::new(clients));
        let commit_b = Arc::new(Barrier::new(clients));
        let ckpt_sess = sess.clone();
        let ckpt_task = tokio::spawn(async move {
            let mut max_seq = 0u64;
            for _ in 0..5 {
                let seq = ckpt_sess.checkpoint().await.unwrap();
                max_seq = max_seq.max(seq);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            max_seq
        });

        let mut handles = Vec::with_capacity(clients);
        for i in 0..clients {
            let s = sess.clone();
            let rb = Arc::clone(&read_b);
            let cb = Arc::clone(&commit_b);
            handles.push(tokio::spawn(async move {
                let mut tx = s
                    .begin_with_isolation(IsolationLevel::Serializable)
                    .await
                    .unwrap();
                rb.wait().await;
                let cnt = extract_i64(
                    tx.query_with_language(
                        "SELECT COUNT(*) AS cnt FROM bookings WHERE room = 'r_ckpt' AND start_ts < 20 AND end_ts > 10 AND status = 'confirmed';",
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap(),
                    "cnt",
                );
                assert_eq!(cnt, 0);
                tx.query_with_language(
                    &format!(
                        "INSERT INTO bookings (_id, room, start_ts, end_ts, status) VALUES ('ckpt_{i}', 'r_ckpt', 10, 20, 'confirmed');"
                    ),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();
                cb.wait().await;
                tx.commit().await
            }));
        }

        let mut winners = 0usize;
        let mut aborts = 0usize;
        for h in handles {
            match h.await.unwrap() {
                Ok(_) => winners += 1,
                Err(err) => {
                    assert_eq!(err.code, ErrorCode::Conflict);
                    assert_eq!(err.sqlstate(), "40001");
                    aborts += 1;
                }
            }
        }
        let _ = ckpt_task.await.unwrap();
        assert_eq!(winners, 1);
        assert_eq!(aborts, clients - 1);

        sess.checkpoint().await.unwrap();
        sess.logout().unwrap();
        eng.shutdown_and_wait().await;
    }

    // Reopen encrypted database and verify persisted invariant holds.
    let eng2 = Engine::open(disk_config(dir.clone(), key)).await.unwrap();
    let sess2 = eng2.authenticate(creds()).await.unwrap();
    let confirmed = extract_i64(
        sess2
            .query_with_language(
                "SELECT COUNT(*) AS cnt FROM bookings WHERE room = 'r_ckpt' AND status = 'confirmed';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
        "cnt",
    );
    assert_eq!(confirmed, 1);
    sess2.logout().unwrap();
    eng2.shutdown_and_wait().await;

    let _ = fs::remove_dir_all(&dir);
}
