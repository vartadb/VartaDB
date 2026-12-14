//! VQL10 Conformance Suite (`LS11`, `LS14`, `LS15`, `VL26-023..VL26-026`):
//! ordered bounded mutations, get-addressed NOT_FOUND writes, record-local `ensure`
//! assertions with atomic rollback, and guarded mutation pre/post-sync crash recovery.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use varta_core::{
    DurabilityMode, Engine, EngineConfig, GuardedMutationDef, MutationGuard, QueryLanguage, Session,
};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, Permission, RowFieldPolicy, SecretString};
use varta_storage::{DiskConfig, Failpoint};
use varta_types::{ErrorCode, RecordId, Value};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_vql10_{name}_{}",
        RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

async fn login(engine: &Engine, user: &str, pass: &str) -> Session {
    engine
        .authenticate(Credentials {
            username: user.to_string(),
            password: SecretString::new(pass.to_string()),
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn vql10_vl26_023_ordered_bounded_mutation_and_concurrent_insert() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pw = SecretString::new("owner-vql10-023".to_string());
    engine.bootstrap_owner("owner", &pw).unwrap();
    let owner = login(&engine, "owner", "owner-vql10-023").await;

    owner
        .query("create collection users", Params::new())
        .await
        .unwrap();
    for q in [
        r#"users.insert({"_id": "u1", "name": "Ayu", "age": 28, "tier": "std"})"#,
        r#"users.insert({"_id": "u2", "name": "Budi", "age": 35, "tier": "std"})"#,
        r#"users.insert({"_id": "u3", "name": "Citra", "age": 30, "tier": "std"})"#,
    ] {
        owner.query(q, Params::new()).await.unwrap();
    }

    // Snapshot transaction picks top 1 (u2, age=35). A concurrent matching insert (u4, age=50)
    // commits before tx1 commits; tx1 MUST mutate only u2 (snapshot-selected ID), never u4.
    let mut tx1 = owner.begin().await.unwrap();
    let out = tx1
        .query(
            r#"users.where(age >= 28).sort(age desc).take(1).update({ "tier": "vip" })"#,
            Params::new(),
        )
        .await
        .unwrap();
    assert_eq!(out, QueryOutput::Mutated { affected: 1 });

    owner
        .query(
            r#"users.insert({"_id": "u4", "name": "Dina", "age": 50, "tier": "std"})"#,
            Params::new(),
        )
        .await
        .unwrap();

    tx1.commit().await.unwrap();

    let u2 = owner
        .query(r#"users.get("u2")"#, Params::new())
        .await
        .unwrap();
    let u4 = owner
        .query(r#"users.get("u4")"#, Params::new())
        .await
        .unwrap();
    if let (QueryOutput::Rows { chunks: c2, .. }, QueryOutput::Rows { chunks: c4, .. }) = (u2, u4) {
        assert_eq!(
            c2[0][0].get("tier"),
            Some(&Value::String("vip".to_string()))
        );
        assert_eq!(
            c4[0][0].get("tier"),
            Some(&Value::String("std".to_string()))
        );
    } else {
        panic!("expected rows");
    }

    // If snapshot-selected target (u3, age=30) is modified concurrently before commit -> Conflict.
    let mut tx2 = owner.begin().await.unwrap();
    tx2.query(
        r#"users.where(age >= 28 and age < 35).sort(age desc).take(1).update(tier = "vip_tx2")"#,
        Params::new(),
    )
    .await
    .unwrap();
    owner
        .query(
            r#"users.get("u3").update({ "tier": "concurrent" })"#,
            Params::new(),
        )
        .await
        .unwrap();
    assert_eq!(tx2.commit().await.unwrap_err().code, ErrorCode::Conflict);

    // Verify ordered bounded delete deletes only lowest-age matching row (u1, age=28).
    let del = owner
        .query(
            "users.where(age >= 28).sort(age asc).take(1).delete()",
            Params::new(),
        )
        .await
        .unwrap();
    assert_eq!(del, QueryOutput::Mutated { affected: 1 });
    let rem = owner
        .query("users.sort(_id asc).select(_id)", Params::new())
        .await
        .unwrap();
    if let QueryOutput::Rows { chunks, total_rows } = rem {
        assert_eq!(total_rows, 3);
        let ids: Vec<_> = chunks
            .into_iter()
            .flatten()
            .filter_map(|r| match r.get("_id") {
                Some(Value::String(s)) => Some(s.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec!["u2", "u3", "u4"]);
    } else {
        panic!("expected rows");
    }
}

#[tokio::test]
async fn vql10_vl26_024_get_addressed_writes_not_found_and_atomic_rollback() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pw = SecretString::new("owner-vql10-024".to_string());
    engine.bootstrap_owner("owner", &pw).unwrap();
    let owner = login(&engine, "owner", "owner-vql10-024").await;

    owner
        .query("create collection users", Params::new())
        .await
        .unwrap();
    owner
        .query(
            r#"users.insert({"_id": "u1", "tier": "basic"})"#,
            Params::new(),
        )
        .await
        .unwrap();

    // Missing get().update() / get().delete() -> NotFound, never silent upsert.
    assert_eq!(
        owner
            .query(
                r#"users.get("nonexistent").update({ "tier": "gold" })"#,
                Params::new()
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        owner
            .query(r#"users.get("nonexistent").delete()"#, Params::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );

    // Multi-op transaction: 1st op stages write on u1, 2nd op hits missing target -> full rollback.
    let err = owner
        .query(
            "transaction:\n    users.get(\"u1\").update({ \"tier\": \"platinum\" })\n    users.get(\"nonexistent\").delete()",
            Params::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);

    let check = owner
        .query(r#"users.get("u1")"#, Params::new())
        .await
        .unwrap();
    if let QueryOutput::Rows { chunks, .. } = check {
        assert_eq!(
            chunks[0][0].get("tier"),
            Some(&Value::String("basic".to_string()))
        );
    }
    let all = owner.query("users", Params::new()).await.unwrap();
    if let QueryOutput::Rows { total_rows, .. } = all {
        assert_eq!(total_rows, 1, "nonexistent must never be inserted");
    }
}

#[tokio::test]
async fn vql10_vl26_025_record_local_ensure_ryow_and_multi_record_rejection() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let pw = SecretString::new("owner-vql10-025".to_string());
    engine.bootstrap_owner("owner", &pw).unwrap();
    let owner = login(&engine, "owner", "owner-vql10-025").await;

    owner
        .query("create collection accounts", Params::new())
        .await
        .unwrap();
    for q in [
        r#"accounts.insert({"_id": "a1", "balance": 100})"#,
        r#"accounts.insert({"_id": "a2", "balance": 50})"#,
        r#"accounts.insert({"_id": "a3", "balance": null})"#,
    ] {
        owner.query(q, Params::new()).await.unwrap();
    }

    // Positive RYOW record-local ensure (reads uncommitted `balance - 40` = 60).
    owner
        .query(
            "transaction:\n    accounts.get(\"a1\").update(balance = balance - 40)\n    ensure accounts.get(\"a1\").balance >= 50",
            Params::new(),
        )
        .await
        .unwrap();

    // Unqualified single-record ensure inside transaction: block works too.
    owner
        .query(
            "transaction:\n    accounts.get(\"a1\").update({ \"balance\": 55 })\n    ensure balance == 55",
            Params::new(),
        )
        .await
        .unwrap();

    // False ensure fails with AssertionFailed and rolls back entire transaction atomically.
    let err = owner
        .query(
            "transaction:\n    accounts.get(\"a1\").update({ \"balance\": 10 })\n    ensure accounts.get(\"a1\").balance >= 50",
            Params::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::AssertionFailed);

    // Unknown (null field) ensure fails with AssertionFailed and rolls back atomically.
    let unk_err = owner
        .query(
            "transaction:\n    accounts.get(\"a3\").update({ \"tag\": \"touched\" })\n    ensure accounts.get(\"a3\").balance >= 0",
            Params::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(unk_err.code, ErrorCode::AssertionFailed);

    let a1 = owner
        .query(r#"accounts.get("a1")"#, Params::new())
        .await
        .unwrap();
    let a3 = owner
        .query(r#"accounts.get("a3")"#, Params::new())
        .await
        .unwrap();
    if let (QueryOutput::Rows { chunks: c1, .. }, QueryOutput::Rows { chunks: c3, .. }) = (a1, a3) {
        assert_eq!(c1[0][0].get("balance"), Some(&Value::Int(55)));
        assert!(!c3[0][0].contains_key("tag"));
    }

    // Multi-record / aggregate ensure rejected with UnsupportedFeature (requires P3 serializability M15)
    for bad in [
        r#"accounts.where(balance >= 0).ensure(balance >= 0)"#,
        r#"ensure accounts.get("a1").balance + accounts.get("a2").balance == 105"#,
        r#"ensure count() > 0"#,
    ] {
        assert_eq!(
            owner.query(bad, Params::new()).await.unwrap_err().code,
            ErrorCode::UnsupportedFeature,
            "expected UnsupportedFeature for `{bad}`"
        );
    }

    // Unqualified ensure after mutating 2 distinct records in transaction: also fails cleanly with zero writes.
    let multi_err = owner
        .query(
            "transaction:\n    accounts.get(\"a1\").update({ \"balance\": 10 })\n    accounts.get(\"a2\").update({ \"balance\": 95 })\n    ensure balance >= 0",
            Params::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(multi_err.code, ErrorCode::UnsupportedFeature);

    let a1_after = owner
        .query(r#"accounts.get("a1")"#, Params::new())
        .await
        .unwrap();
    if let QueryOutput::Rows { chunks, .. } = a1_after {
        assert_eq!(chunks[0][0].get("balance"), Some(&Value::Int(55)));
    }
}

#[tokio::test]
async fn vql10_vl26_026_guarded_stale_concurrent_and_pre_post_sync_crash_recovery() {
    let dir = temp_dir("guarded_crash");
    let key = EncryptionKey::generate();
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    };

    let admin_pw = SecretString::new("AdminCrash123!");
    let writer_pw = SecretString::new("WriterCrash123!");
    let expected_post_seq: u64;

    {
        let engine = Arc::new(Engine::open(cfg.clone()).await.unwrap());
        let admin = engine.bootstrap_owner("admin", &admin_pw).unwrap();

        let mut writer_perms = BTreeSet::new();
        writer_perms.insert(Permission::Read);
        writer_perms.insert(Permission::Write);
        let mut grants = BTreeMap::new();
        grants.insert("*".to_string(), writer_perms);
        engine
            .security()
            .create_user(&admin, "writer", &writer_pw, grants, "admin")
            .unwrap();
        let writer = login(&engine, "writer", "WriterCrash123!")
            .await
            .principal()
            .clone();
        let admin_sess = login(&engine, "admin", "AdminCrash123!").await;

        admin_sess
            .query("create collection ledger", Params::new())
            .await
            .unwrap();
        admin_sess
            .query(
                r#"ledger.insert({"_id": "l1", "amount": 100, "state": "open"})"#,
                Params::new(),
            )
            .await
            .unwrap();
        admin_sess
            .query(
                r#"ledger.insert({"_id": "l2", "amount": 200, "state": "open"})"#,
                Params::new(),
            )
            .await
            .unwrap();

        engine
            .register_guarded_mutation(
                &admin,
                GuardedMutationDef {
                    name: "lock_large".to_string(),
                    version: 1,
                    language: QueryLanguage::VartaQl,
                    body: r#"ledger.where(amount >= $min).update({"state": "locked"})"#.to_string(),
                    guard: MutationGuard::default(),
                },
            )
            .unwrap();

        let mut p100 = Params::new();
        p100.insert("min".to_string(), Value::Int(100));

        // 1. Stale catalog invalidation after preview -> Conflict.
        let prv_cat = engine
            .preview_guarded_mutation(&writer, "lock_large", 1, &p100, 1_000)
            .unwrap();
        engine
            .approve_guarded_mutation(&admin, &prv_cat.preview_id, 1_100)
            .unwrap();
        admin_sess
            .query("create index ledger.amount", Params::new())
            .await
            .unwrap();
        assert_eq!(
            engine
                .execute_guarded_mutation(&writer, &prv_cat.preview_id, &p100, Some("k-cat"), 1_200)
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );

        // 2. Stale policy digest invalidation after preview -> Conflict.
        let prv_pol = engine
            .preview_guarded_mutation(&writer, "lock_large", 1, &p100, 2_000)
            .unwrap();
        engine
            .approve_guarded_mutation(&admin, &prv_pol.preview_id, 2_100)
            .unwrap();
        engine
            .set_row_field_policy("ledger", RowFieldPolicy::default())
            .unwrap();
        assert_eq!(
            engine
                .execute_guarded_mutation(&writer, &prv_pol.preview_id, &p100, Some("k-pol"), 2_200)
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );

        // 3. Wrong execution params digest -> InvalidQuery.
        let prv_param = engine
            .preview_guarded_mutation(&writer, "lock_large", 1, &p100, 3_000)
            .unwrap();
        engine
            .approve_guarded_mutation(&admin, &prv_param.preview_id, 3_100)
            .unwrap();
        let mut p150 = Params::new();
        p150.insert("min".to_string(), Value::Int(150));
        assert_eq!(
            engine
                .execute_guarded_mutation(&writer, &prv_param.preview_id, &p150, None, 3_200)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );

        // 4. Concurrent approval execution against the same preview_id -> at most 1 succeeds.
        let prv_conc = engine
            .preview_guarded_mutation(&writer, "lock_large", 1, &p150, 4_000)
            .unwrap();
        engine
            .approve_guarded_mutation(&admin, &prv_conc.preview_id, 4_100)
            .unwrap();
        let e1 = Arc::clone(&engine);
        let e2 = Arc::clone(&engine);
        let pid1 = prv_conc.preview_id.clone();
        let pid2 = prv_conc.preview_id.clone();
        let w1 = writer.clone();
        let w2 = writer.clone();
        let pp1 = p150.clone();
        let pp2 = p150.clone();
        let h1 = std::thread::spawn(move || {
            e1.execute_guarded_mutation(&w1, &pid1, &pp1, Some("conc-1"), 4_200)
        });
        let h2 = std::thread::spawn(move || {
            e2.execute_guarded_mutation(&w2, &pid2, &pp2, Some("conc-2"), 4_200)
        });
        let r1 = h1.join().unwrap();
        let r2 = h2.join().unwrap();
        let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
        assert_eq!(
            ok_count, 1,
            "only one concurrent execution may consume preview: {r1:?} vs {r2:?}"
        );
        let err_res = if r1.is_err() {
            r1.unwrap_err()
        } else {
            r2.unwrap_err()
        };
        assert_eq!(err_res.code, ErrorCode::Conflict);

        // 5. Pre-sync crash (BeforeWalWrite) -> deterministic failure, zero side effects, no idempotency entry.
        let prv_pre = engine
            .preview_guarded_mutation(&writer, "lock_large", 1, &p100, 5_000)
            .unwrap();
        engine
            .approve_guarded_mutation(&admin, &prv_pre.preview_id, 5_100)
            .unwrap();
        engine
            .set_storage_failpoint(Failpoint::BeforeWalWrite)
            .unwrap();
        let pre_err = engine
            .execute_guarded_mutation(
                &writer,
                &prv_pre.preview_id,
                &p100,
                Some("req-pre-sync"),
                5_200,
            )
            .unwrap_err();
        assert_ne!(pre_err.code, ErrorCode::UnknownCommit);
        assert_eq!(engine.lookup_request_id("req-pre-sync").unwrap(), None);

        // 6. Post-write pre-sync crash (AfterWalWriteBeforeSync) -> UnknownCommit!
        engine
            .set_storage_failpoint(Failpoint::AfterWalWriteBeforeSync)
            .unwrap();
        let post_err = engine
            .execute_guarded_mutation(
                &writer,
                &prv_pre.preview_id,
                &p100,
                Some("req-post-sync"),
                5_300,
            )
            .unwrap_err();
        assert_eq!(post_err.code, ErrorCode::UnknownCommit);
        engine.shutdown();
    }

    // Reopen from WAL: WAL frame for `req-post-sync` was written before simulated crash and replays deterministically!
    {
        let reopened = Engine::open(cfg).await.unwrap();
        reopened.bootstrap_owner("admin", &admin_pw).unwrap();
        let admin_sess = login(&reopened, "admin", "AdminCrash123!").await;

        let post_seq = admin_sess
            .lookup_request_id("req-post-sync")
            .unwrap()
            .expect("req-post-sync must recover via WAL idempotency lookup");
        assert!(post_seq > 0);
        expected_post_seq = post_seq;
        assert_eq!(admin_sess.lookup_request_id("req-pre-sync").unwrap(), None);

        // Confirm l1 was durably updated by req-post-sync during WAL replay.
        let l1 = admin_sess
            .query(r#"ledger.get("l1")"#, Params::new())
            .await
            .unwrap();
        if let QueryOutput::Rows { chunks, .. } = l1 {
            assert_eq!(
                chunks[0][0].get("state"),
                Some(&Value::String("locked".to_string()))
            );
        } else {
            panic!("expected rows");
        }
    }
    assert!(expected_post_seq > 0);

    let _ = fs::remove_dir_all(&dir);
}
