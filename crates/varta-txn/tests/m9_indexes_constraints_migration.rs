//! M9 integration tests: unique & composite secondary indexes, online non-blocking
//! index builds, field constraints, foreign-key referential integrity, and schema migration.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use varta_catalog::{
    CollectionSchema, CompositeForeignKey, FieldConstraint, FieldDef, SchemaMigration,
};
use varta_txn::{TransactionManager, TxnConfig};
use varta_types::{Decimal, Document, ErrorCode, FieldType, Limits, RecordId, Timestamp, Value};

fn make_doc(fields: Vec<(&str, Value)>) -> Document {
    let mut map = BTreeMap::new();
    for (k, v) in fields {
        map.insert(k.to_string(), v);
    }
    Document::from_object(map, &Limits::default()).unwrap()
}

#[test]
fn unique_and_composite_indexes_enforce_uniqueness_across_and_within_txns() {
    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("users", None).unwrap();
    mgr.build_index_online(
        "users",
        "org_email",
        vec!["org".to_string(), "email".to_string()],
        true,
    )
    .unwrap();

    let mut tx1 = mgr.begin().unwrap();
    tx1.insert(
        "users",
        make_doc(vec![
            ("_id", Value::String("u1".to_string())),
            ("org", Value::String("acme".to_string())),
            ("email", Value::String("a@acme.io".to_string())),
        ]),
    )
    .unwrap();
    tx1.commit().unwrap();

    // Duplicate composite tuple across transactions fails with AlreadyExists.
    let mut tx_dup = mgr.begin().unwrap();
    tx_dup
        .insert(
            "users",
            make_doc(vec![
                ("_id", Value::String("u2".to_string())),
                ("org", Value::String("acme".to_string())),
                ("email", Value::String("a@acme.io".to_string())),
            ]),
        )
        .unwrap();
    assert_eq!(tx_dup.commit().unwrap_err().code, ErrorCode::AlreadyExists);

    // Same email in a different org is allowed.
    let mut tx_ok = mgr.begin().unwrap();
    tx_ok
        .insert(
            "users",
            make_doc(vec![
                ("_id", Value::String("u2".to_string())),
                ("org", Value::String("beta".to_string())),
                ("email", Value::String("a@acme.io".to_string())),
            ]),
        )
        .unwrap();
    tx_ok.commit().unwrap();

    // Intra-transaction duplicate also fails with AlreadyExists.
    let mut tx_intra = mgr.begin().unwrap();
    tx_intra
        .insert(
            "users",
            make_doc(vec![
                ("_id", Value::String("u3".to_string())),
                ("org", Value::String("acme".to_string())),
                ("email", Value::String("b@acme.io".to_string())),
            ]),
        )
        .unwrap();
    tx_intra
        .insert(
            "users",
            make_doc(vec![
                ("_id", Value::String("u4".to_string())),
                ("org", Value::String("acme".to_string())),
                ("email", Value::String("b@acme.io".to_string())),
            ]),
        )
        .unwrap();
    assert_eq!(
        tx_intra.commit().unwrap_err().code,
        ErrorCode::AlreadyExists
    );
}

#[test]
fn online_index_build_succeeds_with_active_reader_snapshot() {
    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("orders", None).unwrap();

    let mut tx = mgr.begin().unwrap();
    tx.insert(
        "orders",
        make_doc(vec![
            ("_id", Value::String("o1".to_string())),
            ("amount", Value::Decimal(Decimal::parse("99.95").unwrap())),
            (
                "placed_at",
                Value::Timestamp(Timestamp::from_millis(1_733_649_600_000).unwrap()),
            ),
        ]),
    )
    .unwrap();
    tx.commit().unwrap();

    // Active reader snapshot does NOT block online index build.
    let reader = mgr.begin().unwrap();
    mgr.build_index_online("orders", "amount", vec!["amount".to_string()], false)
        .unwrap();

    // Reader continues cleanly.
    let doc = reader
        .get(
            "orders",
            &varta_types::RecordId::new("o1", &Limits::default()).unwrap(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        doc.fields.get("amount"),
        Some(&Value::Decimal(Decimal::parse("99.95").unwrap()))
    );
    reader.rollback();
}

#[test]
fn schema_constraints_and_foreign_key_referential_integrity() {
    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("orgs", None).unwrap();

    let mut order_fields = BTreeMap::new();
    order_fields.insert(
        "org_id".to_string(),
        FieldDef::scalar(FieldType::String, true, false),
    );
    order_fields.insert(
        "qty".to_string(),
        FieldDef::scalar(FieldType::Int, true, false),
    );
    let mut constraints = BTreeMap::new();
    constraints.insert(
        "org_id".to_string(),
        vec![
            FieldConstraint::NonEmptyString,
            FieldConstraint::ForeignKey {
                target_collection: "orgs".to_string(),
                target_field: "_id".to_string(),
            },
        ],
    );
    constraints.insert(
        "qty".to_string(),
        vec![FieldConstraint::IntRange {
            min: Some(1),
            max: Some(1000),
        }],
    );
    let order_schema = CollectionSchema {
        version: 1,
        fields: order_fields,
        strict: true,
        constraints,
        ..CollectionSchema::default()
    };
    mgr.create_collection("orders", Some(order_schema)).unwrap();

    // Dangling foreign key is rejected.
    let mut tx_bad_fk = mgr.begin().unwrap();
    tx_bad_fk
        .insert(
            "orders",
            make_doc(vec![
                ("_id", Value::String("o1".to_string())),
                ("org_id", Value::String("missing_org".to_string())),
                ("qty", Value::Int(5)),
            ]),
        )
        .unwrap();
    assert_eq!(
        tx_bad_fk.commit().unwrap_err().code,
        ErrorCode::InvalidQuery
    );

    // Out-of-range qty is rejected.
    let mut tx_bad_range = mgr.begin().unwrap();
    tx_bad_range
        .insert(
            "orgs",
            make_doc(vec![("_id", Value::String("org1".to_string()))]),
        )
        .unwrap();
    let err_range = tx_bad_range
        .insert(
            "orders",
            make_doc(vec![
                ("_id", Value::String("o2".to_string())),
                ("org_id", Value::String("org1".to_string())),
                ("qty", Value::Int(0)),
            ]),
        )
        .unwrap_err();
    assert_eq!(err_range.code, ErrorCode::InvalidQuery);
    tx_bad_range.rollback();

    // Valid org + order in same transaction succeeds.
    let mut tx_ok = mgr.begin().unwrap();
    tx_ok
        .insert(
            "orgs",
            make_doc(vec![("_id", Value::String("org1".to_string()))]),
        )
        .unwrap();
    tx_ok
        .insert(
            "orders",
            make_doc(vec![
                ("_id", Value::String("o3".to_string())),
                ("org_id", Value::String("org1".to_string())),
                ("qty", Value::Int(10)),
            ]),
        )
        .unwrap();
    tx_ok.commit().unwrap();
}

#[test]
fn online_schema_migration_adds_defaults_and_bumps_version() {
    let mgr = TransactionManager::new(TxnConfig::default());
    let mut fields_v1 = BTreeMap::new();
    fields_v1.insert(
        "name".to_string(),
        FieldDef::scalar(FieldType::String, true, false),
    );
    let schema_v1 = CollectionSchema {
        version: 1,
        fields: fields_v1.clone(),
        strict: true,
        constraints: BTreeMap::new(),
        ..CollectionSchema::default()
    };
    mgr.create_collection("profiles", Some(schema_v1)).unwrap();

    let mut tx = mgr.begin().unwrap();
    tx.insert(
        "profiles",
        make_doc(vec![
            ("_id", Value::String("p1".to_string())),
            ("name", Value::String("Ayu".to_string())),
        ]),
    )
    .unwrap();
    tx.commit().unwrap();

    let mut fields_v2 = fields_v1;
    let role_def = FieldDef::scalar(FieldType::String, true, false);
    fields_v2.insert("role".to_string(), role_def.clone());
    let schema_v2 = CollectionSchema {
        version: 2,
        fields: fields_v2,
        strict: true,
        constraints: BTreeMap::new(),
        ..CollectionSchema::default()
    };

    let mut add_fields = BTreeMap::new();
    add_fields.insert(
        "role".to_string(),
        (role_def, Some(Value::String("member".to_string()))),
    );
    let migration = SchemaMigration {
        from_version: 1,
        to_version: 2,
        add_fields,
        drop_fields: Vec::new(),
    };

    mgr.migrate_schema("profiles", schema_v2, &migration)
        .unwrap();

    let reader = mgr.begin().unwrap();
    let migrated = reader
        .get(
            "profiles",
            &varta_types::RecordId::new("p1", &Limits::default()).unwrap(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        migrated.fields.get("role"),
        Some(&Value::String("member".to_string()))
    );
}

#[test]
fn composite_unique_nulls_distinct_matches_pg16_default() {
    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("uq_nulls", None).unwrap();
    mgr.build_index_online(
        "uq_nulls",
        "uq_a_b",
        vec!["a".to_string(), "b".to_string()],
        true,
    )
    .unwrap();

    // (1, NULL), (1, NULL), (NULL, 9), (NULL, 9), (NULL, NULL), (NULL, NULL), and missing b all succeed.
    let mut tx1 = mgr.begin().unwrap();
    for (id, a, b) in [
        ("r1", Some(Value::Int(1)), Some(Value::Null)),
        ("r2", Some(Value::Int(1)), Some(Value::Null)),
        ("r3", Some(Value::Null), Some(Value::Int(9))),
        ("r4", Some(Value::Null), Some(Value::Int(9))),
        ("r5", Some(Value::Null), Some(Value::Null)),
        ("r6", Some(Value::Null), Some(Value::Null)),
        ("r7", Some(Value::Int(1)), None),
        ("r8", Some(Value::Int(1)), None),
    ] {
        let mut fields = vec![("_id", Value::String(id.to_string()))];
        if let Some(av) = a {
            fields.push(("a", av));
        }
        if let Some(bv) = b {
            fields.push(("b", bv));
        }
        tx1.insert("uq_nulls", make_doc(fields)).unwrap();
    }
    tx1.commit().unwrap();

    // Cross-txn partial-NULL & all-NULL duplicates also succeed (PG16 NULLS DISTINCT default).
    let mut tx2 = mgr.begin().unwrap();
    tx2.insert(
        "uq_nulls",
        make_doc(vec![
            ("_id", Value::String("r9".to_string())),
            ("a", Value::Int(1)),
            ("b", Value::Null),
        ]),
    )
    .unwrap();
    tx2.insert(
        "uq_nulls",
        make_doc(vec![
            ("_id", Value::String("r10".to_string())),
            ("a", Value::Int(1)),
            ("b", Value::Int(2)),
        ]),
    )
    .unwrap();
    tx2.commit().unwrap();

    // Negative: non-NULL composite duplicate across txns fails with AlreadyExists.
    let mut tx_dup_cross = mgr.begin().unwrap();
    tx_dup_cross
        .insert(
            "uq_nulls",
            make_doc(vec![
                ("_id", Value::String("r11".to_string())),
                ("a", Value::Int(1)),
                ("b", Value::Int(2)),
            ]),
        )
        .unwrap();
    assert_eq!(
        tx_dup_cross.commit().unwrap_err().code,
        ErrorCode::AlreadyExists
    );

    // Negative: non-NULL composite duplicate intra-txn fails with AlreadyExists.
    let mut tx_dup_intra = mgr.begin().unwrap();
    tx_dup_intra
        .insert(
            "uq_nulls",
            make_doc(vec![
                ("_id", Value::String("r12".to_string())),
                ("a", Value::Int(3)),
                ("b", Value::Int(4)),
            ]),
        )
        .unwrap();
    tx_dup_intra
        .insert(
            "uq_nulls",
            make_doc(vec![
                ("_id", Value::String("r13".to_string())),
                ("a", Value::Int(3)),
                ("b", Value::Int(4)),
            ]),
        )
        .unwrap();
    assert_eq!(
        tx_dup_intra.commit().unwrap_err().code,
        ErrorCode::AlreadyExists
    );

    // Backfill online composite unique index over existing partial-NULL and all-NULL rows succeeds.
    mgr.create_collection("uq_backfill_ok", None).unwrap();
    let mut txb = mgr.begin().unwrap();
    for (id, a, b) in [
        ("b1", Value::Int(1), Value::Null),
        ("b2", Value::Int(1), Value::Null),
        ("b3", Value::Null, Value::Null),
        ("b4", Value::Null, Value::Null),
    ] {
        txb.insert(
            "uq_backfill_ok",
            make_doc(vec![
                ("_id", Value::String(id.to_string())),
                ("a", a),
                ("b", b),
            ]),
        )
        .unwrap();
    }
    txb.commit().unwrap();
    mgr.build_index_online(
        "uq_backfill_ok",
        "uq_a_b",
        vec!["a".to_string(), "b".to_string()],
        true,
    )
    .unwrap();

    // Backfill online composite unique index rejects duplicate non-NULL tuples.
    mgr.create_collection("uq_backfill_bad", None).unwrap();
    let mut txbb = mgr.begin().unwrap();
    for id in ["d1", "d2"] {
        txbb.insert(
            "uq_backfill_bad",
            make_doc(vec![
                ("_id", Value::String(id.to_string())),
                ("a", Value::Int(5)),
                ("b", Value::Int(6)),
            ]),
        )
        .unwrap();
    }
    txbb.commit().unwrap();
    assert_eq!(
        mgr.build_index_online(
            "uq_backfill_bad",
            "uq_a_b",
            vec!["a".to_string(), "b".to_string()],
            true,
        )
        .unwrap_err()
        .code,
        ErrorCode::AlreadyExists
    );

    // Checkpoint recovery preserves NULLS DISTINCT and rejects duplicate non-NULL tuples.
    let mgr_rec = TransactionManager::new(TxnConfig::default());
    mgr_rec.create_collection("uq_rec", None).unwrap();
    mgr_rec
        .build_index_online(
            "uq_rec",
            "uq_a_b",
            vec!["a".to_string(), "b".to_string()],
            true,
        )
        .unwrap();
    mgr_rec
        .restore_checkpoint_collection(
            1,
            "uq_rec",
            vec![
                make_doc(vec![
                    ("_id", Value::String("c1".to_string())),
                    ("a", Value::Int(1)),
                    ("b", Value::Null),
                ]),
                make_doc(vec![
                    ("_id", Value::String("c2".to_string())),
                    ("a", Value::Int(1)),
                    ("b", Value::Null),
                ]),
                make_doc(vec![
                    ("_id", Value::String("c3".to_string())),
                    ("a", Value::Null),
                    ("b", Value::Null),
                ]),
                make_doc(vec![
                    ("_id", Value::String("c4".to_string())),
                    ("a", Value::Null),
                    ("b", Value::Null),
                ]),
            ],
        )
        .unwrap();
    assert_eq!(
        mgr_rec
            .restore_checkpoint_collection(
                2,
                "uq_rec",
                vec![
                    make_doc(vec![
                        ("_id", Value::String("c5".to_string())),
                        ("a", Value::Int(7)),
                        ("b", Value::Int(8)),
                    ]),
                    make_doc(vec![
                        ("_id", Value::String("c6".to_string())),
                        ("a", Value::Int(7)),
                        ("b", Value::Int(8)),
                    ]),
                ],
            )
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
}

#[test]
fn composite_foreign_keys_self_ref_and_same_txn_parent_child() {
    let mgr = TransactionManager::new(TxnConfig::default());

    // Parent table with composite unique key (tenant_id, region).
    mgr.create_collection("tenants", None).unwrap();
    mgr.build_index_online(
        "tenants",
        "uq_tenant_region",
        vec!["tenant_id".to_string(), "region".to_string()],
        true,
    )
    .unwrap();

    let mut mem_fields = BTreeMap::new();
    mem_fields.insert(
        "tenant_id".to_string(),
        FieldDef::scalar(FieldType::String, false, true),
    );
    mem_fields.insert(
        "region".to_string(),
        FieldDef::scalar(FieldType::String, false, true),
    );
    let mem_schema = CollectionSchema {
        version: 1,
        fields: mem_fields,
        strict: true,
        constraints: BTreeMap::new(),
        composite_foreign_keys: vec![CompositeForeignKey {
            columns: vec!["tenant_id".to_string(), "region".to_string()],
            target_collection: "tenants".to_string(),
            target_fields: vec!["tenant_id".to_string(), "region".to_string()],
        }],
        ..CollectionSchema::default()
    };
    mgr.create_collection("memberships", Some(mem_schema))
        .unwrap();

    // Same-transaction parent + child insertion (parent first).
    let mut tx_pf = mgr.begin().unwrap();
    tx_pf
        .insert(
            "tenants",
            make_doc(vec![
                ("_id", Value::String("t1_us".to_string())),
                ("tenant_id", Value::String("t1".to_string())),
                ("region", Value::String("us".to_string())),
            ]),
        )
        .unwrap();
    tx_pf
        .insert(
            "memberships",
            make_doc(vec![
                ("_id", Value::String("m1".to_string())),
                ("tenant_id", Value::String("t1".to_string())),
                ("region", Value::String("us".to_string())),
            ]),
        )
        .unwrap();
    tx_pf.commit().unwrap();

    // Same-transaction child-first + parent-second also succeeds via commit-time staged_match.
    let mut tx_cf = mgr.begin().unwrap();
    tx_cf
        .insert(
            "memberships",
            make_doc(vec![
                ("_id", Value::String("m2".to_string())),
                ("tenant_id", Value::String("t2".to_string())),
                ("region", Value::String("ap".to_string())),
            ]),
        )
        .unwrap();
    tx_cf
        .insert(
            "tenants",
            make_doc(vec![
                ("_id", Value::String("t2_ap".to_string())),
                ("tenant_id", Value::String("t2".to_string())),
                ("region", Value::String("ap".to_string())),
            ]),
        )
        .unwrap();
    tx_cf.commit().unwrap();

    // Partial NULL and all-NULL composite FK rows pass MATCH SIMPLE without matching parent.
    let mut tx_null_fk = mgr.begin().unwrap();
    for (id, t, r) in [
        ("mn1", Value::String("t1".to_string()), Value::Null),
        ("mn2", Value::Null, Value::String("eu".to_string())),
        ("mn3", Value::Null, Value::Null),
    ] {
        tx_null_fk
            .insert(
                "memberships",
                make_doc(vec![
                    ("_id", Value::String(id.to_string())),
                    ("tenant_id", t),
                    ("region", r),
                ]),
            )
            .unwrap();
    }
    tx_null_fk.commit().unwrap();

    // Negative: orphan composite FK rejected.
    let mut tx_orphan = mgr.begin().unwrap();
    tx_orphan
        .insert(
            "memberships",
            make_doc(vec![
                ("_id", Value::String("mbad".to_string())),
                ("tenant_id", Value::String("t1".to_string())),
                ("region", Value::String("eu".to_string())),
            ]),
        )
        .unwrap();
    assert!(tx_orphan.commit().is_err());

    // Negative: deleting parent while child references it fails; updating parent key fails.
    let limits = Limits::default();
    let t1_rid = RecordId::new("t1_us", &limits).unwrap();
    let mut tx_del_parent = mgr.begin().unwrap();
    tx_del_parent.delete("tenants", &t1_rid).unwrap();
    assert!(tx_del_parent.commit().is_err());

    let mut tx_upd_parent = mgr.begin().unwrap();
    tx_upd_parent
        .update(
            "tenants",
            &t1_rid,
            BTreeMap::from([("region".to_string(), Value::String("ca".to_string()))]),
        )
        .unwrap();
    assert!(tx_upd_parent.commit().is_err());

    // Negative: inserting child while deleting its committed parent in the same txn fails.
    let t2_rid = RecordId::new("t2_ap", &limits).unwrap();
    let m2_rid = RecordId::new("m2", &limits).unwrap();
    let mut tx_del_and_ins = mgr.begin().unwrap();
    tx_del_and_ins.delete("tenants", &t2_rid).unwrap();
    tx_del_and_ins
        .insert(
            "memberships",
            make_doc(vec![
                ("_id", Value::String("m2b".to_string())),
                ("tenant_id", Value::String("t2".to_string())),
                ("region", Value::String("ap".to_string())),
            ]),
        )
        .unwrap();
    assert!(tx_del_and_ins.commit().is_err());

    // Positive: deleting child and parent together in the same txn succeeds.
    let mut tx_del_both = mgr.begin().unwrap();
    tx_del_both.delete("memberships", &m2_rid).unwrap();
    tx_del_both.delete("tenants", &t2_rid).unwrap();
    tx_del_both.commit().unwrap();

    // Self-referential FK: employees.manager_id -> employees.emp_id.
    let mut emp_fields = BTreeMap::new();
    emp_fields.insert(
        "emp_id".to_string(),
        FieldDef::scalar(FieldType::Int, true, false),
    );
    emp_fields.insert(
        "manager_id".to_string(),
        FieldDef::scalar(FieldType::Int, false, true),
    );
    let mut emp_constraints = BTreeMap::new();
    emp_constraints.insert(
        "manager_id".to_string(),
        vec![FieldConstraint::ForeignKey {
            target_collection: "employees".to_string(),
            target_field: "emp_id".to_string(),
        }],
    );
    let emp_schema = CollectionSchema {
        version: 1,
        fields: emp_fields,
        strict: true,
        constraints: emp_constraints,
        ..CollectionSchema::default()
    };
    mgr.create_collection("employees", Some(emp_schema))
        .unwrap();
    mgr.build_index_online("employees", "uq_emp_id", vec!["emp_id".to_string()], true)
        .unwrap();

    // Same-txn root (manager_id = NULL) + subordinate referencing root.
    let mut tx_emp = mgr.begin().unwrap();
    tx_emp
        .insert(
            "employees",
            make_doc(vec![
                ("_id", Value::String("e1".to_string())),
                ("emp_id", Value::Int(1)),
                ("manager_id", Value::Null),
            ]),
        )
        .unwrap();
    tx_emp
        .insert(
            "employees",
            make_doc(vec![
                ("_id", Value::String("e2".to_string())),
                ("emp_id", Value::Int(2)),
                ("manager_id", Value::Int(1)),
            ]),
        )
        .unwrap();
    tx_emp.commit().unwrap();

    // Negative: invalid manager_id rejected.
    let mut tx_bad_mgr = mgr.begin().unwrap();
    tx_bad_mgr
        .insert(
            "employees",
            make_doc(vec![
                ("_id", Value::String("e99".to_string())),
                ("emp_id", Value::Int(99)),
                ("manager_id", Value::Int(999)),
            ]),
        )
        .unwrap();
    assert!(tx_bad_mgr.commit().is_err());

    // Without CHECK (manager_id <> emp_id), commit-time staged_match permits self-reference
    // and mutual same-txn 2-node cycles (matching PG16 DEFERRABLE INITIALLY DEFERRED FK).
    let mut tx_self = mgr.begin().unwrap();
    tx_self
        .insert(
            "employees",
            make_doc(vec![
                ("_id", Value::String("e3".to_string())),
                ("emp_id", Value::Int(3)),
                ("manager_id", Value::Int(3)),
            ]),
        )
        .unwrap();
    tx_self.commit().unwrap();

    let mut tx_cycle = mgr.begin().unwrap();
    tx_cycle
        .insert(
            "employees",
            make_doc(vec![
                ("_id", Value::String("e4".to_string())),
                ("emp_id", Value::Int(4)),
                ("manager_id", Value::Int(5)),
            ]),
        )
        .unwrap();
    tx_cycle
        .insert(
            "employees",
            make_doc(vec![
                ("_id", Value::String("e5".to_string())),
                ("emp_id", Value::Int(5)),
                ("manager_id", Value::Int(4)),
            ]),
        )
        .unwrap();
    tx_cycle.commit().unwrap();

    // Negative: deleting manager e1 while e2 references emp_id=1 is rejected.
    let e1_rid = RecordId::new("e1", &limits).unwrap();
    let mut tx_del_mgr = mgr.begin().unwrap();
    tx_del_mgr.delete("employees", &e1_rid).unwrap();
    assert!(tx_del_mgr.commit().is_err());
}
