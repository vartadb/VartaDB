//! M9 integration tests: unique & composite secondary indexes, online non-blocking
//! index builds, field constraints, foreign-key referential integrity, and schema migration.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use varta_catalog::{CollectionSchema, FieldConstraint, FieldDef, SchemaMigration};
use varta_txn::{TransactionManager, TxnConfig};
use varta_types::{Decimal, Document, ErrorCode, FieldType, Limits, Timestamp, Value};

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
        FieldDef {
            field_type: FieldType::String,
            required: true,
            nullable: false,
        },
    );
    order_fields.insert(
        "qty".to_string(),
        FieldDef {
            field_type: FieldType::Int,
            required: true,
            nullable: false,
        },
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
        FieldDef {
            field_type: FieldType::String,
            required: true,
            nullable: false,
        },
    );
    let schema_v1 = CollectionSchema {
        version: 1,
        fields: fields_v1.clone(),
        strict: true,
        constraints: BTreeMap::new(),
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
    let role_def = FieldDef {
        field_type: FieldType::String,
        required: true,
        nullable: false,
    };
    fields_v2.insert("role".to_string(), role_def.clone());
    let schema_v2 = CollectionSchema {
        version: 2,
        fields: fields_v2,
        strict: true,
        constraints: BTreeMap::new(),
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
