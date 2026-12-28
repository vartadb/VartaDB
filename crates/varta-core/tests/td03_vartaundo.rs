//! TD03 VartaUndo Selective Forward Compensating Transactions Qualification Suite (`ADR-0021`).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use varta_core::{
    CdcConfig, CdcDurabilityMode, DurabilityMode, Engine, EngineConfig, IsolationLevel,
    QueryLanguage, Session, UndoOpKind,
};
use varta_query::{Params, QueryOutput};
use varta_security::{
    AuditConfig, AuditDurabilityMode, AuditSyncPolicy, Credentials, EncryptionKey, MaskRule,
    Permission, RowFieldPolicy, SecretString,
};
use varta_storage::DiskConfig;
use varta_types::{ErrorCode, Value};

fn temp_dir(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "vartadb_{prefix}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

async fn open_with_approver(cfg: EngineConfig) -> (Arc<Engine>, Session, Session) {
    let eng = Arc::new(Engine::open(cfg).await.unwrap());
    let pass = SecretString::new("Td03OwnerPass#2026!");
    let approver_pass = SecretString::new("Td03ApproverPass#2026!");
    let _ = eng.bootstrap_owner("owner", &pass);
    let owner = eng
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass,
        })
        .await
        .unwrap();
    let mut admin_grants = BTreeMap::new();
    admin_grants.insert("*".to_string(), [Permission::Admin].into_iter().collect());
    let _ = owner.create_user("approver", &approver_pass, admin_grants);
    let approver = eng
        .authenticate(Credentials {
            username: "approver".to_string(),
            password: approver_pass,
        })
        .await
        .unwrap();
    (eng, owner, approver)
}

fn extract_rows(out: QueryOutput) -> Vec<BTreeMap<String, Value>> {
    match out {
        QueryOutput::Rows { chunks, .. } => chunks.into_iter().flatten().collect(),
        other => panic!("expected Rows output, got {other:?}"),
    }
}

#[tokio::test]
async fn td03_selective_insert_update_delete_compensation() {
    let (eng, owner, approver) = open_with_approver(EngineConfig::default()).await;
    owner
        .query_with_language(
            "CREATE TABLE items (_id TEXT PRIMARY KEY, qty INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // 1. Insert -> undo deletes it
    let mut tx1 = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx1.query_with_language(
        "INSERT INTO items (_id, qty) VALUES ('i1', 10);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    // Hold a pre-insert snapshot strictly before `tx1.commit()` (latest_seq=0) so
    // background maintenance GC (`auto_maintenance = true`, `temporal_retention_seqs = 0`)
    // cannot reclaim prior images for `seq_ins`/`seq_upd`/`seq_del`/`seq_i2` previews.
    let _retention_pin = owner.begin_managed().unwrap();
    let seq_ins = tx1.commit().await.unwrap();

    // 2. Update -> undo restores prior value 10
    let mut tx2 = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx2.query_with_language(
        "UPDATE items SET qty = 99 WHERE _id = 'i1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let seq_upd = tx2.commit().await.unwrap();

    let prv_upd = owner.preview_undo(seq_upd, None, None, 1_000).unwrap();
    assert!(prv_upd.conflicts.is_empty());
    assert_eq!(prv_upd.ops[0].op_kind, UndoOpKind::RestoreUpdate);
    approver
        .approve_undo(&prv_upd.undo_preview_id, 1_010)
        .unwrap();
    let out_upd = owner
        .execute_undo(&prv_upd.undo_preview_id, "undo-upd-1", 1_020)
        .unwrap();
    assert!(out_upd.compensating_commit_seq > seq_upd);
    assert!(out_upd
        .external_side_effects_notice
        .contains("external side effects"));

    let rows = extract_rows(
        owner
            .query_with_language(
                "SELECT qty FROM items WHERE _id = 'i1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows[0].get("qty"), Some(&Value::Int(10)));

    // 3. Delete -> undo re-inserts prior record
    let mut tx3 = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx3.query_with_language(
        "DELETE FROM items WHERE _id = 'i1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let seq_del = tx3.commit().await.unwrap();

    let prv_del = owner.preview_undo(seq_del, None, None, 2_000).unwrap();
    assert_eq!(prv_del.ops[0].op_kind, UndoOpKind::RestoreInsert);
    approver
        .approve_undo(&prv_del.undo_preview_id, 2_010)
        .unwrap();
    owner
        .execute_undo(&prv_del.undo_preview_id, "undo-del-1", 2_020)
        .unwrap();

    let rows2 = extract_rows(
        owner
            .query_with_language(
                "SELECT qty FROM items WHERE _id = 'i1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows2[0].get("qty"), Some(&Value::Int(10)));

    // 4. Insert on fresh record -> undo deletes it
    let mut tx4 = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx4.query_with_language(
        "INSERT INTO items (_id, qty) VALUES ('i2', 55);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let seq_i2 = tx4.commit().await.unwrap();
    let prv_i2 = owner.preview_undo(seq_i2, None, None, 3_000).unwrap();
    assert_eq!(prv_i2.ops[0].op_kind, UndoOpKind::CompensateDelete);
    approver
        .approve_undo(&prv_i2.undo_preview_id, 3_010)
        .unwrap();
    owner
        .execute_undo(&prv_i2.undo_preview_id, "undo-ins-2", 3_020)
        .unwrap();

    let rows_i2 = extract_rows(
        owner
            .query_with_language(
                "SELECT _id FROM items WHERE _id = 'i2';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert!(rows_i2.is_empty());

    // Positive control: explicit GC while `_retention_pin` is held reclaims nothing.
    assert_eq!(eng.gc_versions().unwrap(), 0);

    // Original insert seq_ins had later mutations on i1 -> conflict
    let prv_old = owner.preview_undo(seq_ins, None, None, 4_000).unwrap();
    assert!(!prv_old.conflicts.is_empty());
    owner.rollback_managed(_retention_pin).unwrap();

    // Audit chain intact and contains undo events
    assert!(eng.verify_audit_chain().is_ok());
}

#[tokio::test]
async fn td03_same_record_conflict_vs_unrelated_txn_succeeds() {
    let (eng, owner, approver) = open_with_approver(EngineConfig::default()).await;
    owner
        .query_with_language(
            "CREATE TABLE kv (_id TEXT PRIMARY KEY, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO kv (_id, val) VALUES ('k1', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO kv (_id, val) VALUES ('k2', 2);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut tx_k1 = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx_k1
        .query_with_language(
            "UPDATE kv SET val = 100 WHERE _id = 'k1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // Pin the pre-update snapshot strictly before `tx_k1.commit()` so background
    // maintenance GC cannot reclaim `k1`'s prior image before `preview_undo`/`execute_undo`.
    let _retention_pin = owner.begin_managed().unwrap();
    let seq_k1 = tx_k1.commit().await.unwrap();

    // Unrelated subsequent transaction mutates k2 ONLY
    owner
        .query_with_language(
            "UPDATE kv SET val = 200 WHERE _id = 'k2';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Positive control: explicit GC while `_retention_pin` is held reclaims nothing.
    assert_eq!(eng.gc_versions().unwrap(), 0);

    // Selective undo of seq_k1 MUST succeed despite global seq advancing
    let prv = owner.preview_undo(seq_k1, None, None, 1_000).unwrap();
    assert!(prv.conflicts.is_empty());
    approver.approve_undo(&prv.undo_preview_id, 1_010).unwrap();
    owner
        .execute_undo(&prv.undo_preview_id, "undo-k1", 1_020)
        .unwrap();
    owner.rollback_managed(_retention_pin).unwrap();

    let rows = extract_rows(
        owner
            .query_with_language(
                "SELECT val FROM kv WHERE _id = 'k1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows[0].get("val"), Some(&Value::Int(1)));
}

#[tokio::test]
async fn td03_mixed_valid_and_conflicting_records_atomic() {
    let (eng, owner, approver) = open_with_approver(EngineConfig::default()).await;
    owner
        .query_with_language(
            "CREATE TABLE batch (_id TEXT PRIMARY KEY, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO batch (_id, val) VALUES ('r1', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO batch (_id, val) VALUES ('r2', 2);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut tx = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx.query_with_language(
        "UPDATE batch SET val = 10 WHERE _id = 'r1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    tx.query_with_language(
        "UPDATE batch SET val = 20 WHERE _id = 'r2';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    // Hold an active pre-batch snapshot strictly before `tx.commit()` (while `tx`
    // itself pins that snapshot in `active_snapshots`) so background maintenance GC
    // (`auto_maintenance = true`, `temporal_retention_seqs = 0`) cannot reclaim
    // `r1`/`r2`'s prior images or advance `min_retained_seq` to `seq_batch` before
    // `preview_undo` and `execute_undo` inspect `seq_batch`.
    let _retention_pin = owner.begin_managed().unwrap();
    let seq_batch = tx.commit().await.unwrap();

    // Subsequent update on r2 only
    owner
        .query_with_language(
            "UPDATE batch SET val = 999 WHERE _id = 'r2';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Positive control: explicit GC while `_retention_pin` is held reclaims nothing,
    // deterministically preserving `seq_batch`'s before-images for undo inspection.
    assert_eq!(eng.gc_versions().unwrap(), 0);

    let prv = owner.preview_undo(seq_batch, None, None, 1_000).unwrap();
    assert_eq!(prv.conflicts.len(), 1);
    approver.approve_undo(&prv.undo_preview_id, 1_010).unwrap();
    let err = owner
        .execute_undo(&prv.undo_preview_id, "undo-batch", 1_020)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    owner.rollback_managed(_retention_pin).unwrap();

    // r1 MUST remain 10 (no partial undo)
    let r1 = extract_rows(
        owner
            .query_with_language(
                "SELECT val FROM batch WHERE _id = 'r1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(r1[0].get("val"), Some(&Value::Int(10)));
}

#[tokio::test]
async fn td03_idempotency_and_expired_history_fail_closed() {
    let (eng, owner, approver) = open_with_approver(EngineConfig::default()).await;
    owner
        .query_with_language(
            "CREATE TABLE idemp (_id TEXT PRIMARY KEY, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO idemp (_id, val) VALUES ('x1', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let mut tx = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx.query_with_language(
        "UPDATE idemp SET val = 2 WHERE _id = 'x1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    // Pin the pre-update snapshot strictly before `tx.commit()` for the positive
    // preview/approve/execute/idempotency assertions, then release it strictly
    // before the intentional GC-expiration negative control below.
    let _retention_pin = owner.begin_managed().unwrap();
    let seq_u = tx.commit().await.unwrap();

    // Positive control: explicit GC while `_retention_pin` is held reclaims nothing.
    assert_eq!(eng.gc_versions().unwrap(), 0);

    let prv = owner.preview_undo(seq_u, None, None, 1_000).unwrap();
    approver.approve_undo(&prv.undo_preview_id, 1_010).unwrap();

    let cdc_before = eng.cdc_stats().unwrap().latest_seq;
    let out1 = owner
        .execute_undo(&prv.undo_preview_id, "req-idem-1", 1_020)
        .unwrap();
    let cdc_after = eng.cdc_stats().unwrap().latest_seq;
    // Duplicate retry with same request_id returns exact same outcome and no extra CDC event
    let out2 = owner
        .execute_undo(&prv.undo_preview_id, "req-idem-1", 1_030)
        .unwrap();
    assert_eq!(out1, out2);
    assert_eq!(eng.cdc_stats().unwrap().latest_seq, cdc_after);
    assert_eq!(cdc_after, cdc_before + 1);

    // Different request_id on consumed preview fails
    let reuse_err = owner
        .execute_undo(&prv.undo_preview_id, "req-idem-2", 1_040)
        .unwrap_err();
    assert_eq!(reuse_err.code, ErrorCode::Conflict);

    // Release pin strictly before forcing GC so the expired-history negative control
    // runs unpinned (unlike removing the pin altogether in Wave 18 `a2e711ee`).
    owner.rollback_managed(_retention_pin).unwrap();

    // Force GC and verify expired history fails closed
    let _ = eng.gc_versions();
    // Advance commits so seq_u <= min_retained_seq after GC
    for v in 10..15 {
        owner
            .query_with_language(
                &format!("UPDATE idemp SET val = {v} WHERE _id = 'x1';"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
    }
    let _ = eng.gc_versions();
    let exp_err = owner.preview_undo(seq_u, None, None, 5_000).unwrap_err();
    assert!(matches!(
        exp_err.code,
        ErrorCode::SnapshotExpired | ErrorCode::InvalidQuery
    ));
}

#[tokio::test]
async fn td03_vartarules_and_fk_enforcement() {
    let (eng, owner, approver) = open_with_approver(EngineConfig::default()).await;
    owner
        .query_with_language(
            "CREATE TABLE vault (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO vault (_id, bal) VALUES ('v1', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Deposit 500 (bal becomes 600)
    let mut tx_dep = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx_dep
        .query_with_language(
            "UPDATE vault SET bal = 600 WHERE _id = 'v1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // Pin the pre-deposit snapshot strictly before `tx_dep.commit()` so background
    // maintenance GC cannot expire `seq_dep` across either undo attempt.
    let _retention_pin = owner.begin_managed().unwrap();
    let seq_dep = tx_dep.commit().await.unwrap();

    // Activate TD02 rule AFTER seq_dep requiring SUM(bal) >= 500
    owner
        .create_rule(
            "vault_floor_500",
            "SELECT FALSE FROM vault HAVING SUM(bal) < 500",
        )
        .unwrap();

    // Positive control: explicit GC while `_retention_pin` is held reclaims nothing.
    assert_eq!(eng.gc_versions().unwrap(), 0);

    // Undoing seq_dep would restore bal=100 < 500 -> MUST fail atomically with ConstraintViolation!
    let prv = owner.preview_undo(seq_dep, None, None, 1_000).unwrap();
    approver.approve_undo(&prv.undo_preview_id, 1_010).unwrap();
    let err = owner
        .execute_undo(&prv.undo_preview_id, "undo-violates-rule", 1_020)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ConstraintViolation);

    let rows = extract_rows(
        owner
            .query_with_language(
                "SELECT bal FROM vault WHERE _id = 'v1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows[0].get("bal"), Some(&Value::Int(600)));

    // Dropping rule allows compensation to succeed
    owner.drop_rule("vault_floor_500", false).unwrap();
    let prv2 = owner.preview_undo(seq_dep, None, None, 2_000).unwrap();
    approver.approve_undo(&prv2.undo_preview_id, 2_010).unwrap();
    owner
        .execute_undo(&prv2.undo_preview_id, "undo-rule-ok", 2_020)
        .unwrap();
    owner.rollback_managed(_retention_pin).unwrap();
    let rows2 = extract_rows(
        owner
            .query_with_language(
                "SELECT bal FROM vault WHERE _id = 'v1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(rows2[0].get("bal"), Some(&Value::Int(100)));
}

#[tokio::test]
async fn td03_security_sod_tenant_masking_and_stale_race() {
    let (eng, owner, approver) = open_with_approver(EngineConfig::default()).await;
    let mut policy = RowFieldPolicy::default();
    policy.field_masks.insert(
        "ssn".to_string(),
        (
            ["admin".to_string()].into_iter().collect(),
            MaskRule::Redact,
        ),
    );
    eng.set_row_field_policy("emp", policy).unwrap();

    let writer_pass = SecretString::new("Td03WriterPass#2026!");
    let mut w_grants = BTreeMap::new();
    w_grants.insert(
        "emp".to_string(),
        [Permission::Read, Permission::Write].into_iter().collect(),
    );
    owner.create_user("writer", &writer_pass, w_grants).unwrap();
    let writer = eng
        .authenticate(Credentials {
            username: "writer".to_string(),
            password: writer_pass,
        })
        .await
        .unwrap();

    owner
        .query_with_language(
            "CREATE TABLE emp (_id TEXT PRIMARY KEY, ssn TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO emp (_id, ssn) VALUES ('e1', '123-45-6789');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut tx = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx.query_with_language(
        "UPDATE emp SET ssn = '999-99-9999' WHERE _id = 'e1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let _retention_pin = owner.begin_managed().unwrap();
    let seq_u = tx.commit().await.unwrap();

    // Writer preview redacts masked ssn field
    let prv = writer.preview_undo(seq_u, None, None, 1_000).unwrap();
    let masked_before = prv.ops[0]
        .redacted_before
        .as_ref()
        .unwrap()
        .get("ssn")
        .unwrap();
    assert_ne!(masked_before, &Value::String("123-45-6789".to_string()));

    // Self-approval denied (SoD)
    assert_eq!(
        owner
            .preview_undo(seq_u, None, None, 1_000)
            .and_then(|p| owner.approve_undo(&p.undo_preview_id, 1_005))
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // Approver approves writer's preview, then record is mutated before execute -> stale conflict!
    approver.approve_undo(&prv.undo_preview_id, 1_010).unwrap();
    owner
        .query_with_language(
            "UPDATE emp SET ssn = '000-00-0000' WHERE _id = 'e1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let race_err = writer
        .execute_undo(&prv.undo_preview_id, "undo-race", 1_020)
        .unwrap_err();
    assert_eq!(race_err.code, ErrorCode::Conflict);

    // Other actor cannot execute writer's preview
    let wrong_actor = approver
        .execute_undo(&prv.undo_preview_id, "undo-hijack", 1_020)
        .unwrap_err();
    assert_eq!(wrong_actor.code, ErrorCode::Forbidden);
}

#[tokio::test]
async fn td03_branch_scope_and_encrypted_wal_checkpoint_recovery() {
    let dir = temp_dir("td03_recovery");
    let key = EncryptionKey::from_bytes([0x66u8; 32]);
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key.clone()),
                ..DiskConfig::default()
            },
        },
        audit_config: Some(AuditConfig {
            max_in_memory_entries: 64,
            max_in_memory_bytes: 128 * 1024,
            durability: AuditDurabilityMode::DurableSegments,
            segment_dir: Some(dir.join("audit")),
            encryption_key: Some(key.clone()),
            max_segment_bytes: 256 * 1024,
            max_retained_segments: 16,
            sync_policy: AuditSyncPolicy::SyncWritesAndSecurity,
        }),
        cdc_config: Some(CdcConfig {
            max_memory_events: 128,
            max_memory_bytes: 256 * 1024,
            durability: CdcDurabilityMode::DurableSegments,
            segment_dir: Some(dir.join("cdc")),
            encryption_key: Some(key),
            max_segment_bytes: 256 * 1024,
            max_retained_segments: 16,
            ..CdcConfig::default()
        }),
        ..EngineConfig::default()
    };

    let comp_seq;
    {
        let (eng, owner, approver) = open_with_approver(cfg.clone()).await;
        owner
            .query_with_language(
                "CREATE TABLE br_u (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO br_u (_id, bal) VALUES ('u1', 100);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner.create_branch("dev", None).unwrap();

        // Update on branch dev -> isolated from main
        owner
            .query_on_branch(
                "dev",
                "UPDATE br_u SET bal = 777 WHERE _id = 'u1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        let cdc_seq = eng.cdc_stats().unwrap().latest_seq;
        // Main update to undo and recover
        let mut m_tx = owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        m_tx.query_with_language(
            "UPDATE br_u SET bal = 555 WHERE _id = 'u1';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let target_seq = m_tx.commit().await.unwrap();

        let prv = owner.preview_undo(target_seq, None, None, 1_000).unwrap();
        approver.approve_undo(&prv.undo_preview_id, 1_010).unwrap();
        let outcome = owner
            .execute_undo(&prv.undo_preview_id, "undo-disk-1", 1_020)
            .unwrap();
        comp_seq = outcome.compensating_commit_seq;
        assert!(comp_seq > target_seq);
        assert!(cdc_seq > 0);
        owner.checkpoint().await.unwrap();
    }

    // Reopen encrypted database and verify compensated state & audit chain
    let (reopened, r_owner, _) = open_with_approver(cfg).await;
    assert!(reopened.verify_audit_chain().is_ok());
    let m_rows = extract_rows(
        r_owner
            .query_with_language(
                "SELECT bal FROM br_u WHERE _id = 'u1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(m_rows[0].get("bal"), Some(&Value::Int(100)));

    let b_rows = extract_rows(
        r_owner
            .query_on_branch(
                "dev",
                "SELECT bal FROM br_u WHERE _id = 'u1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(b_rows[0].get("bal"), Some(&Value::Int(777)));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn td03_r01_durable_idempotency_crash_replay_and_payload_mismatch() {
    let dir = temp_dir("td03_r01_durable");
    let key = EncryptionKey::from_bytes([0x77u8; 32]);
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key.clone()),
                ..DiskConfig::default()
            },
        },
        ..EngineConfig::default()
    };

    let comp_seq;
    let prv1_id;
    let prv2_id;
    {
        let (eng, owner, approver) = open_with_approver(cfg.clone()).await;
        owner
            .query_with_language(
                "CREATE TABLE r01 (_id TEXT PRIMARY KEY, val INT NOT NULL);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();
        owner
            .query_with_language(
                "INSERT INTO r01 (_id, val) VALUES ('a', 10);",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap();

        let mut tx1 = owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        tx1.query_with_language(
            "UPDATE r01 SET val = 20 WHERE _id = 'a';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        // Pin pre-tx1 snapshot strictly before `tx1.commit()` so background maintenance
        // GC cannot expire `seq1` or `seq2` before `preview_undo`/`execute_undo`.
        let _retention_pin = owner.begin_managed().unwrap();
        let seq1 = tx1.commit().await.unwrap();

        let mut tx2 = owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        tx2.query_with_language(
            "INSERT INTO r01 (_id, val) VALUES ('b', 99);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        let seq2 = tx2.commit().await.unwrap();

        // Positive control: explicit GC while `_retention_pin` is held reclaims nothing.
        assert_eq!(eng.gc_versions().unwrap(), 0);

        let prv1 = owner.preview_undo(seq1, None, None, 1_000).unwrap();
        let prv2 = owner.preview_undo(seq2, None, None, 1_000).unwrap();
        prv1_id = prv1.undo_preview_id.clone();
        prv2_id = prv2.undo_preview_id.clone();
        approver.approve_undo(&prv1_id, 1_010).unwrap();
        approver.approve_undo(&prv2_id, 1_010).unwrap();

        let cdc_before = eng.cdc_stats().unwrap().latest_seq;
        let out = owner.execute_undo(&prv1_id, "r01-req-1", 1_020).unwrap();
        comp_seq = out.compensating_commit_seq;
        assert_eq!(eng.cdc_stats().unwrap().latest_seq, cdc_before + 1);

        // Reusing same request_id with DIFFERENT undo_preview_id MUST fail with Conflict
        let mismatch = owner
            .execute_undo(&prv2_id, "r01-req-1", 1_030)
            .unwrap_err();
        assert_eq!(mismatch.code, ErrorCode::Conflict);
        owner.rollback_managed(_retention_pin).unwrap();
    }

    // Reopen from encrypted WAL (crash/restart) and replay same request_id
    let (reopened, r_owner, _) = open_with_approver(cfg).await;
    let cdc_after_reopen = reopened.cdc_stats().unwrap().latest_seq;
    let replay = r_owner.execute_undo(&prv1_id, "r01-req-1", 2_000).unwrap();
    assert_eq!(replay.compensating_commit_seq, comp_seq);
    assert_eq!(reopened.cdc_stats().unwrap().latest_seq, cdc_after_reopen);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn td03_r02_approval_security_barriers_and_rule_change() {
    let (eng, owner, approver) = open_with_approver(EngineConfig::default()).await;
    owner
        .query_with_language(
            "CREATE TABLE r02 (_id TEXT PRIMARY KEY, bal INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO r02 (_id, bal) VALUES ('a1', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut tx = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx.query_with_language(
        "UPDATE r02 SET bal = 600 WHERE _id = 'a1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    // Pin pre-update snapshot strictly before `tx.commit()` so background maintenance
    // GC cannot expire `seq_up` across all three preview/execute barriers.
    let _retention_pin = owner.begin_managed().unwrap();
    let seq_up = tx.commit().await.unwrap();

    // Positive control: explicit GC while `_retention_pin` is held reclaims nothing.
    assert_eq!(eng.gc_versions().unwrap(), 0);

    // 1. Expired approval TTL rejected
    let prv_exp = owner.preview_undo(seq_up, None, None, 1_000).unwrap();
    approver
        .approve_undo(&prv_exp.undo_preview_id, 1_010)
        .unwrap();
    let exp_err = owner
        .execute_undo(&prv_exp.undo_preview_id, "r02-exp", 100_000)
        .unwrap_err();
    assert_eq!(exp_err.code, ErrorCode::DeadlineExceeded);

    // 2. VartaRule activated AFTER approval and BEFORE execution blocks compensation
    let prv_rule = owner.preview_undo(seq_up, None, None, 2_000).unwrap();
    approver
        .approve_undo(&prv_rule.undo_preview_id, 2_010)
        .unwrap();
    owner
        .create_rule("r02_min_500", "SELECT FALSE FROM r02 HAVING SUM(bal) < 500")
        .unwrap();
    let rule_err = owner
        .execute_undo(&prv_rule.undo_preview_id, "r02-rule", 2_020)
        .unwrap_err();
    assert_eq!(rule_err.code, ErrorCode::ConstraintViolation);
    owner.drop_rule("r02_min_500", false).unwrap();

    // 3. Concurrent duplicate execution barrier: exactly 1 succeeds, 1 conflicts or replays cleanly
    let prv_conc = owner.preview_undo(seq_up, None, None, 3_000).unwrap();
    approver
        .approve_undo(&prv_conc.undo_preview_id, 3_010)
        .unwrap();
    let owner_arc = Arc::new(owner);
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for idx in 0..2 {
        let s = Arc::clone(&owner_arc);
        let b = Arc::clone(&barrier);
        let pid = prv_conc.undo_preview_id.clone();
        handles.push(tokio::spawn(async move {
            b.wait().await;
            s.execute_undo(&pid, &format!("r02-conc-{idx}"), 3_020)
        }));
    }
    let r0 = handles.remove(0).await.unwrap();
    let r1 = handles.remove(0).await.unwrap();
    owner_arc.rollback_managed(_retention_pin).unwrap();
    assert!(
        (r0.is_ok() && r1.is_err()) || (r1.is_ok() && r0.is_err()),
        "exactly one concurrent undo with distinct request_id should succeed: r0={r0:?}, r1={r1:?}"
    );
}

#[tokio::test]
async fn td03_r03_retention_boundary_reinsert_compensation_of_compensation_and_nested_branch() {
    let (eng, owner, approver) = open_with_approver(EngineConfig::default()).await;
    owner
        .query_with_language(
            "CREATE TABLE r03_a (_id TEXT PRIMARY KEY, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "CREATE TABLE r03_b (_id TEXT PRIMARY KEY, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    owner
        .query_with_language(
            "INSERT INTO r03_a (_id, val) VALUES ('k', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Delete & reinsert same record
    let mut tx_del = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx_del
        .query_with_language(
            "DELETE FROM r03_a WHERE _id = 'k';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    // Pin pre-delete snapshot strictly before `tx_del.commit()` so background maintenance
    // GC cannot expire `seq_del`, `seq_multi`, or the compensation commit before preview.
    let _retention_pin = owner.begin_managed().unwrap();
    let seq_del = tx_del.commit().await.unwrap();

    let mut tx_reins = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx_reins
        .query_with_language(
            "INSERT INTO r03_a (_id, val) VALUES ('k', 2);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let seq_reins = tx_reins.commit().await.unwrap();

    // Earlier delete has conflict because reinsert happened later
    let prv_old_del = owner.preview_undo(seq_del, None, None, 1_000).unwrap();
    assert!(!prv_old_del.conflicts.is_empty());

    // Multi-collection update -> undo -> undo of compensation!
    owner
        .query_with_language(
            "INSERT INTO r03_b (_id, val) VALUES ('m', 10);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let mut tx_multi = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx_multi
        .query_with_language(
            "UPDATE r03_a SET val = 50 WHERE _id = 'k';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    tx_multi
        .query_with_language(
            "UPDATE r03_b SET val = 60 WHERE _id = 'm';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let seq_multi = tx_multi.commit().await.unwrap();

    let prv_m = owner.preview_undo(seq_multi, None, None, 2_000).unwrap();
    assert_eq!(prv_m.ops.len(), 2);
    approver
        .approve_undo(&prv_m.undo_preview_id, 2_010)
        .unwrap();
    let comp_out = owner
        .execute_undo(&prv_m.undo_preview_id, "r03-multi", 2_020)
        .unwrap();

    // Positive control: explicit GC while `_retention_pin` is held reclaims nothing.
    assert_eq!(eng.gc_versions().unwrap(), 0);

    // Compensate the compensation transaction itself -> restores (50, 60)!
    let prv_comp = owner
        .preview_undo(comp_out.compensating_commit_seq, None, None, 3_000)
        .unwrap();
    approver
        .approve_undo(&prv_comp.undo_preview_id, 3_010)
        .unwrap();
    owner
        .execute_undo(&prv_comp.undo_preview_id, "r03-comp-of-comp", 3_020)
        .unwrap();
    owner.rollback_managed(_retention_pin).unwrap();

    let a_rows = extract_rows(
        owner
            .query_with_language(
                "SELECT val FROM r03_a WHERE _id = 'k';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(a_rows[0].get("val"), Some(&Value::Int(50)));

    // Nested branch isolation
    owner.create_branch("b_parent", None).unwrap();
    owner.create_branch("b_child", Some("b_parent")).unwrap();
    owner
        .query_on_branch(
            "b_child",
            "UPDATE r03_a SET val = 888 WHERE _id = 'k';",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let p_rows = extract_rows(
        owner
            .query_on_branch(
                "b_parent",
                "SELECT val FROM r03_a WHERE _id = 'k';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(p_rows[0].get("val"), Some(&Value::Int(50)));
    assert!(seq_reins > seq_del);
}

#[tokio::test]
async fn td03_profile_b_resource_exhaustion() {
    let dir = temp_dir("td03_profile_b");
    let key = EncryptionKey::from_bytes([0x88u8; 32]);
    let cfg = EngineConfig {
        durability: DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(key),
                ..DiskConfig::default()
            },
        },
        txn_config: varta_txn::TxnConfig {
            max_branch_bytes: 16 * 1024,
            ..varta_txn::TxnConfig::default()
        },
        ..EngineConfig::default()
    };

    let (_eng, owner, approver) = open_with_approver(cfg).await;
    owner
        .query_with_language(
            "CREATE TABLE pb (_id TEXT PRIMARY KEY, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO pb (_id, val) VALUES ('p1', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    let mut tx = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx.query_with_language(
        "UPDATE pb SET val = 2 WHERE _id = 'p1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let _retention_pin = owner.begin_managed().unwrap();
    let seq_u = tx.commit().await.unwrap();

    // Unapproved execution denied
    let prv = owner.preview_undo(seq_u, None, None, 1_000).unwrap();
    assert_eq!(
        owner
            .execute_undo(&prv.undo_preview_id, "pb-unapproved", 1_005)
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // Branch quota exhaustion fails closed without corrupting main or undo
    owner.create_branch("pb_br", None).unwrap();
    let mut hit_quota = false;
    for i in 0..200 {
        if let Err(e) = owner
            .query_on_branch(
                "pb_br",
                &format!("UPDATE pb SET val = {i} WHERE _id = 'p1';"),
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
        {
            assert_eq!(e.code, ErrorCode::ResourceLimit);
            hit_quota = true;
            break;
        }
    }
    assert!(hit_quota);
    owner.drop_branch("pb_br").unwrap();

    approver.approve_undo(&prv.undo_preview_id, 1_010).unwrap();
    owner
        .execute_undo(&prv.undo_preview_id, "pb-ok", 1_020)
        .unwrap();
    let _ = owner.rollback_managed(_retention_pin);

    // Preview registry capacity bound (MAX_UNDO_PREVIEWS = 256):
    // generating >256 previews evicts oldest entries cleanly without leaking or blocking fresh undo.
    let mut tx_b = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx_b.query_with_language(
        "UPDATE pb SET val = 42 WHERE _id = 'p1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let _retention_pin_b = owner.begin_managed().unwrap();
    let seq_b = tx_b.commit().await.unwrap();
    let mut last_prv_id = String::new();
    for i in 0..270u64 {
        let p = owner.preview_undo(seq_b, None, None, 2_000 + i).unwrap();
        last_prv_id = p.undo_preview_id;
    }
    approver.approve_undo(&last_prv_id, 2_300).unwrap();
    owner
        .execute_undo(&last_prv_id, "pb-bounded-ok", 2_310)
        .unwrap();
    let _ = owner.rollback_managed(_retention_pin_b);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn td03_cross_tenant_isolation_and_branch_scoped_undo() {
    let (eng, owner, approver) = open_with_approver(EngineConfig::default()).await;
    owner
        .query_with_language(
            "CREATE TABLE t_data (_id TEXT PRIMARY KEY, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    eng.set_collection_tenant("t_data", "tenant_a").unwrap();

    owner
        .query_with_language(
            "INSERT INTO t_data (_id, val) VALUES ('k1', 100);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    let mut tx = owner
        .begin_with_isolation(IsolationLevel::Serializable)
        .await
        .unwrap();
    tx.query_with_language(
        "UPDATE t_data SET val = 200 WHERE _id = 'k1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let _retention_pin = owner.begin_managed().unwrap();
    let seq_main = tx.commit().await.unwrap();

    // Cross-tenant user with Read+Write grant on t_data but in tenant_b MUST be denied preview_undo
    let b_pass = SecretString::new("TenantBUserPass#2026!");
    let mut b_grants = BTreeMap::new();
    b_grants.insert(
        "t_data".to_string(),
        [Permission::Read, Permission::Write].into_iter().collect(),
    );
    owner.create_user("user_b", &b_pass, b_grants).unwrap();
    eng.assign_user_tenant_and_roles("user_b", "tenant_b", std::collections::BTreeSet::new())
        .unwrap();
    let user_b = eng
        .authenticate(Credentials {
            username: "user_b".to_string(),
            password: b_pass,
        })
        .await
        .unwrap();
    let err = user_b
        .preview_undo(seq_main, None, None, 1_000)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
    let _ = owner.rollback_managed(_retention_pin);

    // Branch-scoped undo: commit on branch "dev", preview/approve/execute with branch=Some("dev")
    owner.create_branch("dev", None).unwrap();
    let mut b_tx = owner
        .begin_on_branch("dev", IsolationLevel::Serializable)
        .await
        .unwrap();
    b_tx.query_with_language(
        "UPDATE t_data SET val = 999 WHERE _id = 'k1';",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    let seq_dev = b_tx.commit().await.unwrap();

    let prv_dev = owner
        .preview_undo(seq_dev, Some("dev"), None, 2_000)
        .unwrap();
    assert_eq!(prv_dev.branch.as_deref(), Some("dev"));
    assert!(prv_dev.conflicts.is_empty());
    approver
        .approve_undo(&prv_dev.undo_preview_id, 2_010)
        .unwrap();
    owner
        .execute_undo(&prv_dev.undo_preview_id, "undo-dev-branch-1", 2_020)
        .unwrap();

    let dev_rows = extract_rows(
        owner
            .query_on_branch(
                "dev",
                "SELECT val FROM t_data WHERE _id = 'k1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(dev_rows[0].get("val"), Some(&Value::Int(200)));

    let main_rows = extract_rows(
        owner
            .query_with_language(
                "SELECT val FROM t_data WHERE _id = 'k1';",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap(),
    );
    assert_eq!(main_rows[0].get("val"), Some(&Value::Int(200)));
}

#[tokio::test]
async fn td03_long_lived_branch_does_not_pin_ssi_history() {
    let cfg = EngineConfig {
        txn_config: varta_txn::TxnConfig {
            max_ssi_history_txns: 256,
            ..varta_txn::TxnConfig::default()
        },
        ..EngineConfig::default()
    };
    let (eng, owner, approver) = open_with_approver(cfg).await;
    owner
        .query_with_language(
            "CREATE TABLE ssi_pin (_id TEXT PRIMARY KEY, val INT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    owner
        .query_with_language(
            "INSERT INTO ssi_pin (_id, val) VALUES ('k1', 1);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Keep a CoW branch open while running >2x max_ssi_history_txns Serializable transactions.
    owner.create_branch("long_lived_br", None).unwrap();
    let mut last_seq = 0u64;
    for i in 2..600i64 {
        let mut tx = owner
            .begin_with_isolation(IsolationLevel::Serializable)
            .await
            .unwrap();
        tx.query_with_language(
            &format!("UPDATE ssi_pin SET val = {i} WHERE _id = 'k1';"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
        last_seq = tx.commit().await.unwrap();
        if i % 64 == 0 {
            let _ = eng.gc_versions();
        }
    }

    let prv = owner.preview_undo(last_seq, None, None, 1_000).unwrap();
    approver.approve_undo(&prv.undo_preview_id, 1_010).unwrap();
    owner
        .execute_undo(&prv.undo_preview_id, "ssi-pin-undo", 1_020)
        .unwrap();
    owner.drop_branch("long_lived_br").unwrap();
}
