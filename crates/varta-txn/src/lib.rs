//! MVCC snapshot isolation, conflict detection, and commit coordination.

#![forbid(unsafe_code)]

pub mod coordinator;
pub mod mvcc;
pub mod ssi;

pub use coordinator::{
    BranchDiffEntry, BranchMeta, CommitPersistenceError, DurabilityHook, MemoryDurabilityHook,
    Transaction, TransactionManager, TxnConfig, TxnId, UndoTargetRecord, WalMutation, WalRecord,
};
pub use mvcc::CommitSeq;
pub use ssi::{IsolationLevel, SsiStats};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::ops::Bound;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use varta_types::{Document, ErrorCode, IndexKey, Limits, RecordId, Value, VartaError};

    use super::*;

    fn doc(id: &str, age: i64) -> Document {
        let mut map = BTreeMap::new();
        map.insert("_id".to_string(), Value::String(id.to_string()));
        map.insert("age".to_string(), Value::Int(age));
        Document::from_object(map, &Limits::default()).expect("valid doc")
    }

    fn rid(id: &str) -> RecordId {
        RecordId::new(id, &Limits::default()).expect("valid id")
    }

    #[test]
    fn snapshot_isolation_and_read_own_writes() {
        let mgr = TransactionManager::new(TxnConfig::default());
        mgr.create_collection("users", None).expect("create users");
        mgr.create_index("users", "age", false)
            .expect("create index");

        let mut tx0 = mgr.begin().expect("begin tx0");
        tx0.insert("users", doc("u1", 20)).expect("insert u1");
        tx0.commit().expect("commit tx0");

        // Reader captures snapshot at seq 1.
        let reader = mgr.begin().expect("begin reader");

        // Writer updates u1 to age 30 and inserts u2, then commits at seq 2.
        let mut writer = mgr.begin().expect("begin writer");
        let mut patch = BTreeMap::new();
        patch.insert("age".to_string(), Value::Int(30));
        writer.update("users", &rid("u1"), patch).expect("update");
        writer.insert("users", doc("u2", 30)).expect("insert u2");
        assert_eq!(writer.commit().expect("commit writer"), 2);

        // Reader still sees u1 at age 20 and does NOT see u2 (neither via get nor via index!).
        let seen_u1 = reader.get("users", &rid("u1")).expect("get").expect("u1");
        assert_eq!(seen_u1.fields.get("age"), Some(&Value::Int(20)));
        assert!(reader.get("users", &rid("u2")).expect("get").is_none());

        let k20 = IndexKey::Int(20);
        let idx20 = reader
            .index_range_scan("users", "age", Bound::Included(&k20), Bound::Included(&k20))
            .expect("idx20");
        assert_eq!(idx20.len(), 1);
        assert_eq!(idx20[0].id, rid("u1"));

        let k30 = IndexKey::Int(30);
        let idx30 = reader
            .index_range_scan("users", "age", Bound::Included(&k30), Bound::Included(&k30))
            .expect("idx30");
        assert!(idx30.is_empty());

        // Read-own-writes inside a new transaction.
        let mut tx_row = mgr.begin().expect("begin tx_row");
        tx_row.insert("users", doc("u3", 30)).expect("insert u3");
        let idx30_row = tx_row
            .index_range_scan("users", "age", Bound::Included(&k30), Bound::Included(&k30))
            .expect("idx30 row");
        let ids: Vec<&str> = idx30_row.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["u1", "u2", "u3"]);
        tx_row.rollback();
        assert!(mgr
            .begin()
            .expect("b")
            .get("users", &rid("u3"))
            .expect("g")
            .is_none());
    }

    #[test]
    fn write_write_conflict_and_multi_collection_atomicity() {
        let mgr = TransactionManager::new(TxnConfig::default());
        mgr.create_collection("a", None).expect("create a");
        mgr.create_collection("b", None).expect("create b");

        let mut init = mgr.begin().expect("init");
        init.insert("a", doc("k1", 1)).expect("insert a");
        init.insert("b", doc("k1", 1)).expect("insert b");
        init.commit().expect("commit init");

        let mut t1 = mgr.begin().expect("t1");
        let mut t2 = mgr.begin().expect("t2");

        let mut p1 = BTreeMap::new();
        p1.insert("age".to_string(), Value::Int(10));
        t1.update("a", &rid("k1"), p1.clone()).expect("t1 update a");
        t1.update("b", &rid("k1"), p1).expect("t1 update b");

        let mut p2 = BTreeMap::new();
        p2.insert("age".to_string(), Value::Int(20));
        t2.update("b", &rid("k1"), p2).expect("t2 update b");

        t1.commit().expect("t1 commits first");
        assert_eq!(t2.commit().unwrap_err().code, ErrorCode::Conflict);

        let verify = mgr.begin().expect("verify");
        assert_eq!(
            verify
                .get("a", &rid("k1"))
                .expect("get")
                .expect("doc")
                .fields
                .get("age"),
            Some(&Value::Int(10))
        );
        assert_eq!(
            verify
                .get("b", &rid("k1"))
                .expect("get")
                .expect("doc")
                .fields
                .get("age"),
            Some(&Value::Int(10))
        );
    }

    #[test]
    fn ddl_quiescence_snapshot_expiry_and_gc() {
        let cfg = TxnConfig {
            txn_timeout: Duration::from_millis(50),
            ..TxnConfig::default()
        };
        let mgr = TransactionManager::new(cfg);
        mgr.create_collection("c", None).expect("create c");

        let reader = mgr.begin().expect("begin");
        assert_eq!(
            mgr.create_collection("c2", None).unwrap_err().code,
            ErrorCode::Conflict
        );

        let mut w = mgr.begin().expect("w");
        w.insert("c", doc("d1", 1)).expect("ins");
        w.commit().expect("c1");

        let mut w2 = mgr.begin().expect("w2");
        let mut p = BTreeMap::new();
        p.insert("age".to_string(), Value::Int(2));
        w2.update("c", &rid("d1"), p).expect("upd");
        w2.commit().expect("c2");

        // Active snapshot at seq 0 prevents GC of d1's seq 1? No, seq 1 > 0, so safe_seq = 0 -> 0 reclaimed.
        assert_eq!(mgr.gc_versions().expect("gc"), 0);

        thread::sleep(Duration::from_millis(65));
        assert_eq!(
            reader.get("c", &rid("d1")).unwrap_err().code,
            ErrorCode::DeadlineExceeded
        );
        drop(reader);

        // Now no active snapshots: seq 1 is superseded by seq 2 and can be reclaimed!
        assert_eq!(mgr.gc_versions().expect("gc after drop"), 1);
    }

    #[derive(Debug)]
    struct FailingUncertainHook;

    impl DurabilityHook for FailingUncertainHook {
        fn persist_commit(
            &self,
            _record: &WalRecord,
        ) -> std::result::Result<(), CommitPersistenceError> {
            Err(CommitPersistenceError::UncertainOutcome(
                VartaError::storage_error("simulated fsync failure"),
            ))
        }
    }

    #[test]
    fn uncertain_commit_disables_writes_and_returns_unknown_commit() {
        let mgr = TransactionManager::with_durability(
            TxnConfig::default(),
            Arc::new(FailingUncertainHook),
        );
        mgr.create_collection("c", None).expect("create c");

        let mut tx = mgr.begin().expect("begin");
        tx.insert("c", doc("d1", 1)).expect("insert");
        assert_eq!(tx.commit().unwrap_err().code, ErrorCode::UnknownCommit);
        assert!(mgr.is_write_disabled().expect("flag"));

        let mut tx2 = mgr.begin().expect("begin 2");
        tx2.insert("c", doc("d2", 2)).expect("insert");
        assert_eq!(tx2.commit().unwrap_err().code, ErrorCode::StorageError);
    }

    #[test]
    fn concurrent_writers_never_produce_partial_or_dirty_reads() {
        let mgr = TransactionManager::new(TxnConfig::default());
        mgr.create_collection("acct", None).expect("create acct");

        let mut init = mgr.begin().expect("init");
        init.insert("acct", doc("a", 100)).expect("a");
        init.insert("acct", doc("b", 100)).expect("b");
        init.commit().expect("commit init");

        // Invariant: a.age + b.age == 200 across all concurrent transfers.
        let mut handles = Vec::new();
        for _ in 0..8 {
            let m = mgr.clone();
            handles.push(thread::spawn(move || {
                for _ in 0..20 {
                    let mut tx = m.begin().expect("begin");
                    let a = tx.get("acct", &rid("a")).expect("get a").expect("a");
                    let b = tx.get("acct", &rid("b")).expect("get b").expect("b");
                    let a_val = match a.fields.get("age") {
                        Some(Value::Int(v)) => *v,
                        _ => unreachable!(),
                    };
                    let b_val = match b.fields.get("age") {
                        Some(Value::Int(v)) => *v,
                        _ => unreachable!(),
                    };
                    assert_eq!(a_val + b_val, 200);

                    let mut pa = BTreeMap::new();
                    pa.insert("age".to_string(), Value::Int(a_val - 1));
                    let mut pb = BTreeMap::new();
                    pb.insert("age".to_string(), Value::Int(b_val + 1));
                    tx.update("acct", &rid("a"), pa).expect("upd a");
                    tx.update("acct", &rid("b"), pb).expect("upd b");
                    // Either commits or aborts with Conflict.
                    if let Err(e) = tx.commit() {
                        assert_eq!(e.code, ErrorCode::Conflict);
                    }
                }
            }));
        }

        for h in handles {
            h.join().expect("thread join");
        }

        let final_tx = mgr.begin().expect("final");
        let a = final_tx.get("acct", &rid("a")).expect("a").expect("a");
        let b = final_tx.get("acct", &rid("b")).expect("b").expect("b");
        let sum = match (a.fields.get("age"), b.fields.get("age")) {
            (Some(Value::Int(va)), Some(Value::Int(vb))) => va + vb,
            _ => unreachable!(),
        };
        assert_eq!(sum, 200);
    }

    fn mk_parent_child_mgr() -> TransactionManager {
        use varta_catalog::{CollectionSchema, FieldConstraint, FieldDef};
        use varta_types::FieldType;

        let mgr = TransactionManager::new(TxnConfig::default());
        let mut p_schema = CollectionSchema::default();
        p_schema.fields.insert(
            "clicks".to_string(),
            FieldDef::scalar(FieldType::Int, true, false),
        );
        mgr.create_collection("links", Some(p_schema))
            .expect("create links");

        let mut c_schema = CollectionSchema::default();
        c_schema.fields.insert(
            "link_id".to_string(),
            FieldDef::scalar(FieldType::String, true, false),
        );
        c_schema.constraints.insert(
            "link_id".to_string(),
            vec![FieldConstraint::ForeignKey {
                target_collection: "links".to_string(),
                target_field: "_id".to_string(),
            }],
        );
        mgr.create_collection("events", Some(c_schema))
            .expect("create events");

        let mut seed = mgr.begin().expect("seed");
        for id in ["p1", "p2"] {
            let mut m = BTreeMap::new();
            m.insert("_id".to_string(), Value::String(id.to_string()));
            m.insert("clicks".to_string(), Value::Int(0));
            seed.insert(
                "links",
                Document::from_object(m, &Limits::default()).unwrap(),
            )
            .unwrap();
        }
        seed.commit().unwrap();
        mgr
    }

    fn child_doc(id: &str, link_id: &str) -> Document {
        let mut m = BTreeMap::new();
        m.insert("_id".to_string(), Value::String(id.to_string()));
        m.insert("link_id".to_string(), Value::String(link_id.to_string()));
        Document::from_object(m, &Limits::default()).unwrap()
    }

    #[test]
    fn wave65_outbound_fk_pk_ssi_narrowing_positive_and_adversarial() {
        // 1. Positive: inserting child referencing `p1` does NOT false-conflict with updating `p2`.
        let mgr = mk_parent_child_mgr();
        let mut t1 = mgr
            .begin_with_isolation(IsolationLevel::Serializable)
            .unwrap();
        let mut t2 = mgr
            .begin_with_isolation(IsolationLevel::Serializable)
            .unwrap();
        t1.insert("events", child_doc("e1", "p1")).unwrap();
        let mut patch_p2 = BTreeMap::new();
        patch_p2.insert("clicks".to_string(), Value::Int(1));
        t2.update("links", &rid("p2"), patch_p2).unwrap();
        // Also have t2 read links? No, just verify t1 + t2 commit cleanly with 0 conflicts even
        // when t2 commits first (creating potential rw edge if parent were collection-locked!).
        t2.commit().expect("t2 unrelated parent update commits");
        t1.commit()
            .expect("t1 child FK insert to p1 commits with 0 false 40001");

        // Verify exact scenario that previously triggered false 40001 via collection-wide FK lock:
        // t_a writes events(link_id='p1') AND reads links/p2; t_b updates links/p2 AND writes events(link_id='p1')
        // -> no cycle unless `events` FK falsely locks ALL of `links`.
        let mut ta = mgr
            .begin_with_isolation(IsolationLevel::Serializable)
            .unwrap();
        let mut tb = mgr
            .begin_with_isolation(IsolationLevel::Serializable)
            .unwrap();
        let _ = ta.scan("events").unwrap();
        ta.insert("events", child_doc("e2", "p1")).unwrap();
        let mut patch_p2_b = BTreeMap::new();
        patch_p2_b.insert("clicks".to_string(), Value::Int(2));
        tb.update("links", &rid("p2"), patch_p2_b).unwrap();
        tb.commit().expect("tb commits updating unrelated p2");
        ta.commit()
            .expect("ta must NOT abort due to unrelated update to p2");

        // 2. Negative (adversarial FK write-skew): deleting `p1` while concurrently inserting child for `p1`.
        let mgr2 = mk_parent_child_mgr();
        let mut del_tx = mgr2
            .begin_with_isolation(IsolationLevel::Serializable)
            .unwrap();
        let mut ins_tx = mgr2
            .begin_with_isolation(IsolationLevel::Serializable)
            .unwrap();
        del_tx.delete("links", &rid("p1")).unwrap();
        ins_tx.insert("events", child_doc("e_bad", "p1")).unwrap();
        let r_del = del_tx.commit();
        let r_ins = ins_tx.commit();
        assert!(
            !(r_del.is_ok() && r_ins.is_ok()),
            "delete parent/p1 and insert child referencing p1 must never both commit"
        );

        // 3. Regression (rw-antidependency cycle on SAME parent PK `p1` MUST still abort with 40001).
        let mgr3 = mk_parent_child_mgr();
        let mut u_tx = mgr3
            .begin_with_isolation(IsolationLevel::Serializable)
            .unwrap();
        let mut c_tx = mgr3
            .begin_with_isolation(IsolationLevel::Serializable)
            .unwrap();
        let _ = u_tx.scan("events").unwrap();
        let mut patch_p1 = BTreeMap::new();
        patch_p1.insert("clicks".to_string(), Value::Int(9));
        u_tx.update("links", &rid("p1"), patch_p1).unwrap();
        c_tx.insert("events", child_doc("e_cyc", "p1")).unwrap();
        let ru = u_tx.commit();
        let rc = c_tx.commit();
        assert!(
            ru.is_ok() && rc.as_ref().is_err_and(|e| e.code == ErrorCode::Conflict)
                || rc.is_ok() && ru.as_ref().is_err_and(|e| e.code == ErrorCode::Conflict),
            "rw-cycle via parent/p1 FK point lock must abort one txn with 40001; got ru={ru:?} rc={rc:?}"
        );
    }

    #[test]
    fn wave65_paginated_export_batch_json_handles_multi_batch_and_max_seq() {
        let mgr = TransactionManager::new(TxnConfig::default());
        mgr.create_collection("items", None).unwrap();

        let mut tx1 = mgr.begin().unwrap();
        for i in 0..25 {
            tx1.insert("items", doc(&format!("d{i:03}"), i)).unwrap();
        }
        let s1 = tx1.commit().unwrap();

        // Update d000 (multi-version) and delete d001 at s2.
        let mut tx2 = mgr.begin().unwrap();
        let mut patch = BTreeMap::new();
        patch.insert("age".to_string(), Value::Int(999));
        tx2.update("items", &rid("d000"), patch).unwrap();
        tx2.delete("items", &rid("d001")).unwrap();
        let s2 = tx2.commit().unwrap();

        // Insert d099 after `s2` (must be excluded when max_seq == s2).
        let mut tx3 = mgr.begin().unwrap();
        tx3.insert("items", doc("d099", 99)).unwrap();
        let s3 = tx3.commit().unwrap();
        assert!(s3 > s2 && s2 > s1);

        let mut cursor = None;
        let mut collected = Vec::new();
        loop {
            let (next, batch) = mgr
                .export_retained_versions_json_batch("items", cursor.as_ref(), s2, 7)
                .unwrap();
            collected.extend(batch);
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        // 25 inserts at s1 + 1 update at s2 + 1 tombstone at s2 = 27 (d099 at s3 excluded).
        assert_eq!(collected.len(), 27);
        assert!(collected
            .iter()
            .all(|(id, seq, _)| id != "d099" && *seq <= s2));
        let d000_versions: Vec<_> = collected.iter().filter(|(id, _, _)| id == "d000").collect();
        assert_eq!(d000_versions.len(), 2);
        assert_eq!(d000_versions[0].1, s1);
        assert_eq!(d000_versions[1].1, s2);
        let d001_versions: Vec<_> = collected.iter().filter(|(id, _, _)| id == "d001").collect();
        assert_eq!(d001_versions.len(), 2);
        assert!(d001_versions[0].2.is_some());
        assert!(d001_versions[1].2.is_none());
    }
}
