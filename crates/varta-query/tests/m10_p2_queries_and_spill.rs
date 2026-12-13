//! M10 integration tests: VQL P2 join, group_by, agg, union, cost estimation,
//! RBAC authorization on joined/unioned collections, and encrypted spill-to-disk.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use varta_catalog::Catalog;
use varta_query::{
    execute_in_txn, plan_statement, AllowAllAuthorizer, CancelToken, CollectionStats,
    ExecutionLimits, Params, QueryAction, QueryAuthorizer, QueryOutput,
};
use varta_txn::{TransactionManager, TxnConfig};
use varta_types::{Document, ErrorCode, Limits, Result, Value, VartaError};
use varta_vql::{parse_statement, VqlLimits};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "varta_m10_{name}_{}",
        varta_types::RecordId::generate().as_str()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn doc(fields: Vec<(&str, Value)>) -> Document {
    let mut m = BTreeMap::new();
    for (k, v) in fields {
        m.insert(k.to_string(), v);
    }
    Document::from_object(m, &Limits::default()).unwrap()
}

#[test]
fn hash_join_group_by_agg_and_sort() {
    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("users", None).unwrap();
    mgr.create_collection("orders", None).unwrap();

    let mut cat = Catalog::new();
    cat.create_collection("users", None, &Limits::default())
        .unwrap();
    cat.create_collection("orders", None, &Limits::default())
        .unwrap();

    let mut tx = mgr.begin().unwrap();
    tx.insert(
        "users",
        doc(vec![
            ("_id", Value::String("u1".to_string())),
            ("name", Value::String("Alice".to_string())),
        ]),
    )
    .unwrap();
    tx.insert(
        "users",
        doc(vec![
            ("_id", Value::String("u2".to_string())),
            ("name", Value::String("Bob".to_string())),
        ]),
    )
    .unwrap();

    for (oid, cid, status, amt) in [
        ("o1", "u1", "paid", 100),
        ("o2", "u1", "paid", 250),
        ("o3", "u1", "pending", 999),
        ("o4", "u2", "paid", 120),
    ] {
        tx.insert(
            "orders",
            doc(vec![
                ("_id", Value::String(oid.to_string())),
                ("customer_id", Value::String(cid.to_string())),
                ("status", Value::String(status.to_string())),
                ("amount", Value::Int(amt)),
            ]),
        )
        .unwrap();
    }
    tx.commit().unwrap();

    let stmt = parse_statement(
        "orders.where(status == \"paid\").join(users, customer_id == _id).group(name).aggregate(total = sum(amount), cnt = count()).sort(total desc)",
        &VqlLimits::default(),
    )
    .unwrap();

    let plan = plan_statement(
        &stmt,
        &cat,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .unwrap();
    assert!(plan.explain_string().contains("GroupAggregate"));
    assert!(plan.explain_string().contains("HashJoin"));

    let mut read_tx = mgr.begin().unwrap();
    let out = execute_in_txn(
        &mut read_tx,
        &plan,
        &ExecutionLimits::default(),
        &CancelToken::new(),
    )
    .unwrap();

    let QueryOutput::Rows { chunks, total_rows } = out else {
        panic!("expected rows");
    };
    assert_eq!(total_rows, 2);
    let rows: Vec<_> = chunks.into_iter().flatten().collect();
    assert_eq!(
        rows[0].get("name"),
        Some(&Value::String("Alice".to_string()))
    );
    assert_eq!(rows[0].get("total"), Some(&Value::Int(350)));
    assert_eq!(rows[0].get("cnt"), Some(&Value::Int(2)));
    assert_eq!(rows[1].get("name"), Some(&Value::String("Bob".to_string())));
    assert_eq!(rows[1].get("total"), Some(&Value::Int(120)));
    assert_eq!(rows[1].get("cnt"), Some(&Value::Int(1)));
}

#[test]
fn union_combines_two_collection_pipelines_and_checks_rbac() {
    struct DenyUsers;
    impl QueryAuthorizer for DenyUsers {
        fn authorize(&self, _action: QueryAction, collection: &str) -> Result<()> {
            if collection == "orders_us" {
                return Err(VartaError::forbidden("access denied to orders_us"));
            }
            Ok(())
        }
    }

    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("orders_eu", None).unwrap();
    mgr.create_collection("orders_us", None).unwrap();

    let mut cat = Catalog::new();
    cat.create_collection("orders_eu", None, &Limits::default())
        .unwrap();
    cat.create_collection("orders_us", None, &Limits::default())
        .unwrap();

    let mut tx = mgr.begin().unwrap();
    tx.insert(
        "orders_eu",
        doc(vec![
            ("_id", Value::String("e1".to_string())),
            ("total", Value::Int(50)),
        ]),
    )
    .unwrap();
    tx.insert(
        "orders_us",
        doc(vec![
            ("_id", Value::String("u1".to_string())),
            ("total", Value::Int(75)),
        ]),
    )
    .unwrap();
    tx.commit().unwrap();

    let stmt = parse_statement(
        "orders_eu.where(total >= 10).union(orders_us.where(total >= 10))",
        &VqlLimits::default(),
    )
    .unwrap();

    // RBAC must reject union against unauthorized collection.
    let denied =
        plan_statement(&stmt, &cat, &Params::new(), &Limits::default(), &DenyUsers).unwrap_err();
    assert_eq!(denied.code, ErrorCode::Forbidden);

    let plan = plan_statement(
        &stmt,
        &cat,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .unwrap();

    let mut stats = BTreeMap::new();
    stats.insert(
        "orders_eu".to_string(),
        CollectionStats {
            doc_count: 100,
            distinct_estimate: BTreeMap::new(),
        },
    );
    let cost = plan.estimate_cost(&stats);
    assert!(cost.estimated_cost > 0);

    let mut read_tx = mgr.begin().unwrap();
    let out = execute_in_txn(
        &mut read_tx,
        &plan,
        &ExecutionLimits::default(),
        &CancelToken::new(),
    )
    .unwrap();
    let QueryOutput::Rows { total_rows, .. } = out else {
        panic!("expected rows");
    };
    assert_eq!(total_rows, 2);
}

#[test]
fn encrypted_spill_to_disk_sorts_beyond_memory_budget_and_cleans_up() {
    let spill_dir = temp_dir("spill_sort");
    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("items", None).unwrap();

    let mut cat = Catalog::new();
    cat.create_collection("items", None, &Limits::default())
        .unwrap();

    let mut tx = mgr.begin().unwrap();
    for i in (0..50i64).rev() {
        tx.insert(
            "items",
            doc(vec![
                ("_id", Value::String(format!("id_{i:03}"))),
                ("rank", Value::Int(i)),
                ("pad", Value::String("xxxxxxxxxx".to_string())),
            ]),
        )
        .unwrap();
    }
    tx.commit().unwrap();

    let stmt = parse_statement("items.sort(rank asc).take(10)", &VqlLimits::default()).unwrap();
    let plan = plan_statement(
        &stmt,
        &cat,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .unwrap();

    let exec_limits = ExecutionLimits {
        max_sort_memory_bytes: 256, // Forces multiple encrypted spill runs.
        spill_dir: Some(spill_dir.clone()),
        ..ExecutionLimits::default()
    };

    let mut read_tx = mgr.begin().unwrap();
    let out = execute_in_txn(&mut read_tx, &plan, &exec_limits, &CancelToken::new()).unwrap();
    let QueryOutput::Rows { chunks, total_rows } = out else {
        panic!("expected rows");
    };
    assert_eq!(total_rows, 10);
    let rows: Vec<_> = chunks.into_iter().flatten().collect();
    for (idx, row) in rows.iter().enumerate() {
        assert_eq!(row.get("rank"), Some(&Value::Int(idx as i64)));
    }

    // Verify all temporary spill files were cleaned up.
    let remaining: Vec<_> = fs::read_dir(&spill_dir).unwrap().collect();
    assert!(remaining.is_empty());

    let _ = fs::remove_dir_all(&spill_dir);
}
