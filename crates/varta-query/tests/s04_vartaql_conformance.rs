//! VartaQL v0.2-draft conformance tests (L01-L17) for `S04`.
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;

use varta_catalog::Catalog;
use varta_query::{
    execute_in_txn, plan_statement, AllowAllAuthorizer, CancelToken, ExecutionLimits, Params,
    QueryAction, QueryAuthorizer, QueryOutput,
};
use varta_txn::{TransactionManager, TxnConfig};
use varta_types::{Document, ErrorCode, Limits, Result, Value, VartaError};
use varta_vql::{parse_statement, VqlLimits};

struct DenyReadAuthorizer;
impl QueryAuthorizer for DenyReadAuthorizer {
    fn authorize(&self, action: QueryAction, _collection: &str) -> Result<()> {
        if action == QueryAction::Read {
            return Err(VartaError::forbidden("read denied"));
        }
        Ok(())
    }
}

fn setup_users_fixture() -> (Catalog, TransactionManager) {
    let mut catalog = Catalog::new();
    let limits = Limits::default();
    catalog
        .create_collection("users", None, &limits)
        .expect("create collection");
    catalog
        .create_index("users", "age", false, &limits)
        .expect("create index");

    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("users", None).expect("txn coll");
    mgr.create_index("users", "age", false).expect("txn index");

    let mut tx = mgr.begin().expect("begin");
    for (id, age_opt) in [
        ("u1", Some(Value::Int(28))),
        ("u2", Some(Value::Null)),
        ("u3", None),
        ("u4", Some(Value::Int(35))),
        ("u5", Some(Value::Int(28))),
    ] {
        let mut fields = BTreeMap::new();
        fields.insert("_id".to_string(), Value::String(id.to_string()));
        fields.insert("name".to_string(), Value::String(id.to_string()));
        if let Some(age) = age_opt {
            fields.insert("age".to_string(), age);
        }
        let doc = Document::from_object(fields, &limits).expect("doc");
        tx.insert("users", doc).expect("insert");
    }
    tx.commit().expect("commit");
    (catalog, mgr)
}

fn run_vql(
    vql: &str,
    params: Params,
    catalog: &Catalog,
    mgr: &TransactionManager,
) -> Result<Vec<BTreeMap<String, Value>>> {
    let stmt = parse_statement(vql, &VqlLimits::default())?;
    let plan = plan_statement(
        &stmt,
        catalog,
        &params,
        &Limits::default(),
        &AllowAllAuthorizer,
    )?;
    let mut tx = mgr.begin()?;
    let out = execute_in_txn(
        &mut tx,
        &plan,
        &ExecutionLimits::default(),
        &CancelToken::new(),
    )?;
    match out {
        QueryOutput::Rows { chunks, .. } => Ok(chunks.into_iter().flatten().collect()),
        _ => Err(VartaError::invalid_query("expected rows")),
    }
}

fn extract_ids(rows: &[BTreeMap<String, Value>]) -> Vec<String> {
    rows.iter()
        .filter_map(|r| match r.get("_id").or_else(|| r.get("name")) {
            Some(Value::String(s)) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn vartaql_l01_through_l17_conformance() {
    let (catalog, mgr) = setup_users_fixture();

    // L01: users.where(age >= 25).sort(age desc).take(2).select(_id) -> u4, u1
    let r1 = run_vql(
        "users.where(age >= 25).sort(age desc).take(2).select(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("L01");
    assert_eq!(extract_ids(&r1), vec!["u4", "u1"]);

    // L02: Three-valued logic: not (age == 28) excludes null (u2) and missing (u3) -> u4 only!
    let r2 = run_vql(
        "users.where(not age == 28).sort(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("L02");
    assert_eq!(extract_ids(&r2), vec!["u4"]);

    // L03: is_null(age) -> u2 only
    let r3 = run_vql("users.where(is_null(age))", Params::new(), &catalog, &mgr).expect("L03");
    assert_eq!(extract_ids(&r3), vec!["u2"]);

    // L04: is_missing(age) -> u3 only
    let r4 = run_vql(
        "users.where(is_missing(age))",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("L04");
    assert_eq!(extract_ids(&r4), vec!["u3"]);

    // L05: select removes unselected fields from subsequent scope -> UNKNOWN_FIELD
    let stmt5 = parse_statement("users.select(name).sort(age desc)", &VqlLimits::default())
        .expect("parse L05");
    let err5 = plan_statement(
        &stmt5,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .expect_err("L05");
    assert_eq!(err5.code, ErrorCode::UnknownField);

    // L06: type mismatch comparison -> TYPE_ERROR
    let err6 = run_vql(
        r#"users.where(age > "twenty")"#,
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect_err("L06");
    assert_eq!(err6.code, ErrorCode::TypeError);

    // L07: take(0) -> empty success
    let r7 = run_vql("users.take(0)", Params::new(), &catalog, &mgr).expect("L07");
    assert!(r7.is_empty());

    // L08: missing parameter binding -> InvalidQuery
    let stmt8 =
        parse_statement("users.where(_id == $id).delete()", &VqlLimits::default()).expect("parse");
    let err8 = plan_statement(
        &stmt8,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .expect_err("L08");
    assert_eq!(err8.code, ErrorCode::InvalidQuery);

    // L09: unfiltered delete -> InvalidQuery
    let err9 = parse_statement("users.delete()", &VqlLimits::default()).expect_err("L09");
    assert_eq!(err9.code, ErrorCode::InvalidQuery);

    // L10: duplicate projection output name -> InvalidQuery
    let err10 =
        parse_statement("users.select(x = age, x = name)", &VqlLimits::default()).expect_err("L10");
    assert_eq!(err10.code, ErrorCode::InvalidQuery);

    // L11: unauthorized collection access -> Forbidden
    let stmt11 = parse_statement("users.take(1)", &VqlLimits::default()).expect("parse");
    let err11 = plan_statement(
        &stmt11,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &DenyReadAuthorizer,
    )
    .expect_err("L11");
    assert_eq!(err11.code, ErrorCode::Forbidden);

    // L12: sort before take vs take before sort produce distinct results
    let r12_sort_first = run_vql(
        "users.sort(age desc).take(2).select(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("L12a");
    let r12_take_first = run_vql(
        "users.take(2).sort(age desc).select(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("L12b");
    assert_eq!(extract_ids(&r12_sort_first), vec!["u4", "u1"]);
    // u1 (28) and u2 (null) are the first 2 by _id; after sort(age desc), u1 precedes null u2.
    assert_eq!(extract_ids(&r12_take_first), vec!["u1", "u2"]);

    // L13: two statements in one request -> InvalidQuery
    let err13 = parse_statement(r#"users.get("u1") users.delete()"#, &VqlLimits::default())
        .expect_err("L13");
    assert_eq!(err13.code, ErrorCode::InvalidQuery);

    // L15: scan vs index equivalence on same snapshot (age >= 28)
    let r15 = run_vql(
        "users.where(age >= 28).sort(age asc, _id asc).select(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("L15");
    assert_eq!(extract_ids(&r15), vec!["u1", "u5", "u4"]);

    // L17: oversized nesting -> ResourceLimit, no panic
    let tight = VqlLimits {
        max_expr_depth: 2,
        ..VqlLimits::default()
    };
    let err17 = parse_statement("users.where((((age == 1))))", &tight).expect_err("L17");
    assert_eq!(err17.code, ErrorCode::ResourceLimit);
}

#[test]
fn vartaql_comments_backticks_aliases_and_group_aggregate() {
    let (catalog, mgr) = setup_users_fixture();
    let vql = r#"
        // Count users with age >= 28 using normative .group() and .aggregate()
        users.where(age >= 28).group(`age`).aggregate(total = count()).sort(age desc)
    "#;
    let rows = run_vql(vql, Params::new(), &catalog, &mgr).expect("normative group/aggregate");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get("age"), Some(&Value::Int(35)));
    assert_eq!(rows[0].get("total"), Some(&Value::Int(1)));
    assert_eq!(rows[1].get("age"), Some(&Value::Int(28)));
    assert_eq!(rows[1].get("total"), Some(&Value::Int(2)));

    // Projection alias: select(user_name = name)
    let aliased = run_vql(
        "users.where(_id == \"u4\").select(user_name = name)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("alias projection");
    assert_eq!(
        aliased[0].get("user_name"),
        Some(&Value::String("u4".to_string()))
    );
    assert!(!aliased[0].contains_key("name"));
}

#[test]
fn pk_lookup_and_ordered_index_pushdown_preserve_semantics_and_ryow() {
    let (catalog, mgr) = setup_users_fixture();

    // 1. PrimaryKeyLookup pushdown verified via EXPLAIN for SELECT, UPDATE, DELETE
    for query in [
        r#"explain users.where(_id == "u1")"#,
        r#"explain users.where(_id == "u1").update({ "name": "updated" })"#,
        r#"explain users.where(_id == "u1").delete()"#,
    ] {
        let stmt = parse_statement(query, &VqlLimits::default()).expect("parse explain");
        let plan = plan_statement(
            &stmt,
            &catalog,
            &Params::new(),
            &Limits::default(),
            &AllowAllAuthorizer,
        )
        .expect("plan explain");
        let explain = plan.explain_string();
        assert!(
            explain.contains("PrimaryKeyLookup"),
            "expected PrimaryKeyLookup in '{explain}' for '{query}'"
        );
        assert!(
            !explain.contains("CollectionScan"),
            "unexpected CollectionScan in '{explain}' for '{query}'"
        );
    }

    // Negative: missing _id update affects 0 rows cleanly
    let miss_stmt = parse_statement(
        r#"users.where(_id == "missing_id").update({ "name": "noop" })"#,
        &VqlLimits::default(),
    )
    .expect("parse miss");
    let miss_plan = plan_statement(
        &miss_stmt,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .expect("plan miss");
    let mut tx_miss = mgr.begin().expect("begin miss");
    let miss_out = execute_in_txn(
        &mut tx_miss,
        &miss_plan,
        &ExecutionLimits::default(),
        &CancelToken::new(),
    )
    .expect("exec miss");
    assert_eq!(miss_out, QueryOutput::Mutated { affected: 0 });
    tx_miss.rollback();

    // Negative: immutable _id update rejected
    let immut_stmt = parse_statement(
        r#"users.where(_id == "u1").update({ "_id": "u99" })"#,
        &VqlLimits::default(),
    )
    .expect("parse immut");
    let err_immut = plan_statement(
        &immut_stmt,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .expect_err("immutable _id must fail");
    assert_eq!(err_immut.code, ErrorCode::InvalidQuery);

    // 2. Ordered IndexRangeScan Sort+Limit pushdown verified via EXPLAIN
    let range_stmt = parse_statement(
        "users.where(age >= 28).sort(age asc).take(2)",
        &VqlLimits::default(),
    )
    .expect("parse range");
    let range_plan = plan_statement(
        &range_stmt,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .expect("plan range");
    let range_explain = range_plan.explain_string();
    assert!(
        range_explain.starts_with("IndexRangeScan(") && range_explain.contains("limit=Some(2)"),
        "expected pushed-down IndexRangeScan with limit in '{range_explain}'"
    );
    let rows = run_vql(
        "users.where(age >= 28).sort(age asc).take(2)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("exec range");
    assert_eq!(extract_ids(&rows), vec!["u1", "u5"]);

    // Negative: heterogeneous index type mismatch still fails with TypeError even under take(1)
    let err_type = run_vql(
        r#"users.where(age >= "not-an-int").sort(age asc).take(1)"#,
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect_err("heterogeneous comparison must raise TypeError");
    assert_eq!(err_type.code, ErrorCode::TypeError);

    // 3. Read-your-own-writes inside an open transaction under pushed-down IndexRangeScan + Limit
    let mut tx_ryow = mgr.begin().expect("begin ryow");
    let mut new_fields = BTreeMap::new();
    new_fields.insert("_id".to_string(), Value::String("u0".to_string()));
    new_fields.insert("name".to_string(), Value::String("u0".to_string()));
    new_fields.insert("age".to_string(), Value::Int(27));
    tx_ryow
        .insert(
            "users",
            Document::from_object(new_fields, &Limits::default()).expect("doc u0"),
        )
        .expect("insert u0");
    let del_u5 = parse_statement(
        r#"users.where(_id == "u5").delete()"#,
        &VqlLimits::default(),
    )
    .expect("parse del u5");
    let del_u5_plan = plan_statement(
        &del_u5,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .expect("plan del u5");
    execute_in_txn(
        &mut tx_ryow,
        &del_u5_plan,
        &ExecutionLimits::default(),
        &CancelToken::new(),
    )
    .expect("exec del u5");

    let ryow_stmt = parse_statement(
        "users.where(age >= 27).sort(age asc).take(2)",
        &VqlLimits::default(),
    )
    .expect("parse ryow");
    let ryow_plan = plan_statement(
        &ryow_stmt,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .expect("plan ryow");
    let ryow_out = execute_in_txn(
        &mut tx_ryow,
        &ryow_plan,
        &ExecutionLimits::default(),
        &CancelToken::new(),
    )
    .expect("exec ryow");
    let QueryOutput::Rows { chunks, .. } = ryow_out else {
        unreachable!("ryow SELECT must yield QueryOutput::Rows");
    };
    let flat: Vec<BTreeMap<String, Value>> = chunks.into_iter().flatten().collect();
    assert_eq!(extract_ids(&flat), vec!["u0", "u1"]);
    tx_ryow.rollback();
}
