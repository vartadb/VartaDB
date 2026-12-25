//! VartaQL v0.2-draft conformance tests (L01-L17) for `S04`.
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;

use varta_catalog::{Catalog, CollectionSchema, FieldDef};
use varta_query::{
    execute_in_txn, plan_statement, AllowAllAuthorizer, CancelToken, ExecutionLimits, KeysetCursor,
    Params, QueryAction, QueryAuthorizer, QueryOutput,
};
use varta_txn::{TransactionManager, TxnConfig};
use varta_types::{Document, ErrorCode, FieldType, IndexKey, Limits, Result, Value, VartaError};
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

#[test]
fn vql03_vl26_001_003_004_bool_predicates_and_l23_cap_rollback() {
    let (catalog, mgr) = setup_users_fixture();

    // VL26-001: users.where(true).take(2).select(_id) returns 2 ordered rows without 1 == 1
    let rows = run_vql(
        "users.where(true).take(2).select(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("VL26-001");
    assert_eq!(extract_ids(&rows), vec!["u1", "u2"]);

    // VL26-003: users.where(false).update(...) yields 0 affected mutations
    let mut tx_false = mgr.begin().expect("begin false update");
    let upd_stmt = parse_statement(
        r#"users.where(false).update({ "name": "x" })"#,
        &VqlLimits::default(),
    )
    .expect("parse false update");
    let upd_plan = plan_statement(
        &upd_stmt,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .expect("plan false update");
    let upd_out = execute_in_txn(
        &mut tx_false,
        &upd_plan,
        &ExecutionLimits::default(),
        &CancelToken::new(),
    )
    .expect("exec false update");
    assert_eq!(upd_out, QueryOutput::Mutated { affected: 0 });
    tx_false.commit().expect("commit zero-op update");

    // Verify all 5 users remain untouched
    let unchanged = run_vql(
        "users.sort(_id asc).select(_id, name)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("check unchanged");
    assert_eq!(extract_ids(&unchanged), vec!["u1", "u2", "u3", "u4", "u5"]);
    assert!(unchanged
        .iter()
        .all(|r| !matches!(r.get("name"), Some(Value::String(s)) if s == "x")));

    // VL26-004 / L23: users.where(true).delete() when rows > max_affected_rows fails with ResourceLimit and rolls back 100%
    let mut tx_over = mgr.begin().expect("begin over-cap delete");
    let del_stmt =
        parse_statement("users.where(true).delete()", &VqlLimits::default()).expect("parse delete");
    let del_plan = plan_statement(
        &del_stmt,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .expect("plan delete");
    let tight_exec = ExecutionLimits {
        max_affected_rows: 4, // 5 users in fixture == max_affected_rows + 1
        ..ExecutionLimits::default()
    };
    let del_err = execute_in_txn(&mut tx_over, &del_plan, &tight_exec, &CancelToken::new())
        .expect_err("L23/VL26-004 must fail on max_affected_rows exceeded");
    assert_eq!(del_err.code, ErrorCode::ResourceLimit);
    tx_over.rollback();

    let after_rollback = run_vql(
        "users.sort(_id asc).select(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("verify zero partial delete");
    assert_eq!(
        extract_ids(&after_rollback),
        vec!["u1", "u2", "u3", "u4", "u5"]
    );

    // VL26-005: end-to-end execution of contextual keywords as unquoted field/alias names
    let mut tx_ctx = mgr.begin().expect("begin ctx doc");
    let ctx_doc = Document::from_object(
        BTreeMap::from([
            ("_id".to_string(), Value::String("u_ctx".to_string())),
            ("select".to_string(), Value::Int(7)),
        ]),
        &Limits::default(),
    )
    .expect("ctx doc");
    tx_ctx.insert("users", ctx_doc).expect("insert ctx doc");
    tx_ctx.commit().expect("commit ctx doc");

    let ctx_rows = run_vql(
        "users.where(select >= 1).select(take = select)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("VL26-005 exec");
    assert_eq!(ctx_rows.len(), 1);
    assert_eq!(ctx_rows[0].get("take"), Some(&Value::Int(7)));
}

#[test]
fn vql04_l22_and_vl26_011_strict_schema_vartaql_and_nested_paths() {
    let mut catalog = Catalog::new();
    let limits = Limits::default();
    let nested_address = BTreeMap::from([(
        "city".to_string(),
        FieldDef::scalar(FieldType::String, true, false),
    )]);
    let schema = CollectionSchema {
        fields: BTreeMap::from([
            (
                "status".to_string(),
                FieldDef::scalar(FieldType::String, true, false),
            ),
            (
                "address".to_string(),
                FieldDef {
                    field_type: FieldType::Object,
                    required: true,
                    nullable: false,
                    nested_fields: Some(nested_address),
                    identity: None,
                    is_jsonb: false,
                    is_uuid: false,
                    default_gen_uuid: false,
                },
            ),
        ]),
        strict: true,
        ..CollectionSchema::default()
    };
    catalog
        .create_collection("accounts", Some(schema.clone()), &limits)
        .expect("create strict catalog coll");

    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("accounts", Some(schema))
        .expect("create strict txn coll");
    let mut tx = mgr.begin().expect("begin");
    let acc_doc = Document::from_object(
        BTreeMap::from([
            ("_id".to_string(), Value::String("a1".to_string())),
            ("status".to_string(), Value::String("active".to_string())),
            (
                "address".to_string(),
                Value::Object(BTreeMap::from([(
                    "city".to_string(),
                    Value::String("Jakarta".to_string()),
                )])),
            ),
        ]),
        &limits,
    )
    .expect("acc doc");
    tx.insert("accounts", acc_doc).expect("insert acc");
    tx.commit().expect("commit acc");

    // L22: declared top-level & nested path succeed in VartaQL
    let ok_rows = run_vql(
        r#"accounts.where(status == "active").select(status, address.city)"#,
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("L22 valid VartaQL");
    assert_eq!(ok_rows.len(), 1);
    assert_eq!(
        ok_rows[0].get("city"),
        Some(&Value::String("Jakarta".to_string()))
    );

    // L22 & VL26-011: undeclared fields and undeclared nested paths fail with UnknownField
    for bad_query in [
        "accounts.where(undeclared == 1)",
        "accounts.select(undeclared)",
        "accounts.sort(undeclared asc)",
        r#"accounts.where(address.zip == "10110")"#,
        "accounts.select(address.zip)",
    ] {
        let err = run_vql(bad_query, Params::new(), &catalog, &mgr).expect_err(bad_query);
        assert_eq!(err.code, ErrorCode::UnknownField, "query: {bad_query}");
    }
}

#[test]
fn vql05_vl26_012_short_circuit_and_precedence() {
    let (mut catalog, mgr) = setup_users_fixture();
    let limits = Limits::default();

    // `_id == "never"` evaluates False on all rows -> `and 10 / 0 == 1` short-circuits safely
    let sc_and = run_vql(
        r#"users.where(_id == "never" and 10 / 0 == 1).select(_id)"#,
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("VL26-012 False and Error must short-circuit");
    assert!(sc_and.is_empty());

    // Unguarded `10 / 0 == 1` fails with NumericOverflow
    let div_zero = run_vql("users.where(10 / 0 == 1)", Params::new(), &catalog, &mgr)
        .expect_err("10 / 0 must fail");
    assert_eq!(div_zero.code, ErrorCode::NumericOverflow);

    // 3VL Unknown and Error: `users` has `u2` with `age = null`, so `age == 999` yields Unknown on `u2` and MUST evaluate RHS -> NumericOverflow
    let unk_and_err = run_vql(
        "users.where(age == 999 and 10 / 0 == 1)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect_err("Unknown and Error must propagate NumericOverflow");
    assert_eq!(unk_and_err.code, ErrorCode::NumericOverflow);

    // Single non-null collection: `age == 999` is strictly False -> short-circuits AND; `_id == "s1"` is strictly True -> short-circuits OR
    catalog
        .create_collection("solo", None, &limits)
        .expect("solo catalog");
    mgr.create_collection("solo", None).expect("solo txn");
    let mut tx = mgr.begin().expect("begin solo");
    tx.insert(
        "solo",
        Document::from_object(
            BTreeMap::from([
                ("_id".to_string(), Value::String("s1".to_string())),
                ("age".to_string(), Value::Int(20)),
            ]),
            &limits,
        )
        .expect("solo doc"),
    )
    .expect("insert solo");
    tx.commit().expect("commit solo");

    let solo_and = run_vql(
        "solo.where(age == 999 and 10 / 0 == 1)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("False and Error on solo");
    assert!(solo_and.is_empty());

    let solo_or = run_vql(
        r#"solo.where(_id == "s1" or 10 / 0 == 1).select(_id)"#,
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("True or Error on solo");
    assert_eq!(extract_ids(&solo_or), vec!["s1"]);

    // Precedence check: `20 + 4 * 2 == 28` matches `u1` and `u5`
    let prec_rows = run_vql(
        "users.where(age == 20 + 4 * 2).sort(_id asc).select(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("arithmetic precedence");
    assert_eq!(extract_ids(&prec_rows), vec!["u1", "u5"]);
}

#[test]
fn vql05_vl26_013_computed_projections_casts_conditionals_and_functions() {
    use varta_types::Decimal;

    let (catalog, mgr) = setup_users_fixture();

    // Mixed Int + Float arithmetic is forbidden -> TypeError
    let mixed_err = run_vql(
        "users.take(1).select(bad = 1 + 2.5)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect_err("mixed int+float forbidden");
    assert_eq!(mixed_err.code, ErrorCode::TypeError);

    // Full P2 computed projections, explicit cast, short-circuit `if`, functions & decimal round
    let rows = run_vql(
        r#"users.where(_id == "u1").select(
            sum = cast(1 as float) + 2.5,
            next_age = age + 1,
            tag = if(age >= 30, "senior", "junior"),
            safe = if(age == 28, 42, 10 / 0),
            up = upper(name),
            lo = lower(upper(name)),
            nlen = len(name),
            a = abs(-5),
            rounded = round(decimal("1.005"), 2, "half_even")
        )"#,
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("VL26-013 computed projection");
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(
        r.get("sum"),
        Some(&Value::Float(
            varta_types::FiniteF64::new(3.5).expect("3.5")
        ))
    );
    assert_eq!(r.get("next_age"), Some(&Value::Int(29)));
    assert_eq!(r.get("tag"), Some(&Value::String("junior".to_string())));
    assert_eq!(r.get("safe"), Some(&Value::Int(42)));
    assert_eq!(r.get("up"), Some(&Value::String("U1".to_string())));
    assert_eq!(r.get("lo"), Some(&Value::String("u1".to_string())));
    assert_eq!(r.get("nlen"), Some(&Value::Int(2)));
    assert_eq!(r.get("a"), Some(&Value::Int(5)));
    assert_eq!(
        r.get("rounded"),
        Some(&Value::Decimal(Decimal::parse("1.00").expect("1.00")))
    );

    // Integer overflow checks (`i64::MAX + 1`, `i64::MIN / -1`) -> NumericOverflow
    let mut p_max = Params::new();
    p_max.insert("big".to_string(), Value::Int(i64::MAX));
    let add_ovf = run_vql(
        "users.take(1).select(ovf = $big + 1)",
        p_max,
        &catalog,
        &mgr,
    )
    .expect_err("i64::MAX + 1 overflow");
    assert_eq!(add_ovf.code, ErrorCode::NumericOverflow);

    let div_ovf = run_vql(
        "users.take(1).select(ovf = -9223372036854775808 / -1)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect_err("i64::MIN / -1 overflow");
    assert_eq!(div_ovf.code, ErrorCode::NumericOverflow);
}

#[test]
fn vql06_vl26_014_parameterized_take_and_take_before_where() {
    let (catalog, mgr) = setup_users_fixture();

    let mut p2 = Params::new();
    p2.insert("n".to_string(), Value::Int(2));
    let rows2 = run_vql(
        "users.sort(_id asc).take($n).select(_id)",
        p2,
        &catalog,
        &mgr,
    )
    .expect("take($n=2)");
    assert_eq!(extract_ids(&rows2), vec!["u1", "u2"]);

    let mut p0 = Params::new();
    p0.insert("n".to_string(), Value::Int(0));
    let rows0 = run_vql(
        "users.sort(_id asc).take($n).select(_id)",
        p0,
        &catalog,
        &mgr,
    )
    .expect("take($n=0)");
    assert!(rows0.is_empty());

    let mut p_neg = Params::new();
    p_neg.insert("n".to_string(), Value::Int(-1));
    let err_neg = run_vql(
        "users.sort(_id asc).take($n).select(_id)",
        p_neg,
        &catalog,
        &mgr,
    )
    .expect_err("take($n=-1)");
    assert_eq!(err_neg.code, ErrorCode::InvalidQuery);

    let mut p_str = Params::new();
    p_str.insert("n".to_string(), Value::String("two".to_string()));
    let err_str = run_vql(
        "users.sort(_id asc).take($n).select(_id)",
        p_str,
        &catalog,
        &mgr,
    )
    .expect_err("take($n=\"two\")");
    assert_eq!(err_str.code, ErrorCode::TypeError);

    let err_missing = run_vql(
        "users.sort(_id asc).take($n).select(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect_err("missing $n");
    assert_eq!(err_missing.code, ErrorCode::InvalidQuery);

    // Composition: take(3) bounds first (`u1, u2, u3`), then `where(age >= 28)` keeps only `u1`
    let take_before_where = run_vql(
        "users.sort(_id asc).take(3).where(age >= 28).select(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("take(3).where(age >= 28)");
    assert_eq!(extract_ids(&take_before_where), vec!["u1"]);
}

#[test]
fn vql06_vl26_015_post_projection_scope_hidden_id_tiebreak_and_cursor() {
    let (catalog, mgr) = setup_users_fixture();

    // Post-projection scope drops unprojected `_id`
    let scope_err = run_vql(
        "users.select(age).sort(_id asc)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect_err("unprojected _id must fail");
    assert_eq!(scope_err.code, ErrorCode::UnknownField);

    // Equal sort keys (`age == 28` for `u1` & `u5`) tie-break deterministically by ascending `_id`
    let sort_then_proj = run_vql(
        "users.sort(age asc).select(name)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("sort then select");
    let names_after_sort: Vec<&str> = sort_then_proj
        .iter()
        .filter_map(|r| {
            r.get("name").and_then(|v| match v {
                Value::String(s) => Some(s.as_str()),
                _ => None,
            })
        })
        .collect();
    // Ascending puts present values (`u1`, `u5`, `u4`) first, then `Null` (`u2`), then `Missing` (`u3`)
    assert_eq!(names_after_sort, vec!["u1", "u5", "u4", "u2", "u3"]);

    // Project drops `_id` BEFORE `.sort(age asc)`: hidden logical row identity still tie-breaks `u1` before `u5`
    let proj_then_sort = run_vql(
        "users.select(name, age).sort(age asc)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("select without _id then sort");
    let names_after_proj: Vec<&str> = proj_then_sort
        .iter()
        .filter_map(|r| {
            r.get("name").and_then(|v| match v {
                Value::String(s) => Some(s.as_str()),
                _ => None,
            })
        })
        .collect();
    assert_eq!(names_after_proj, vec!["u1", "u5", "u4", "u2", "u3"]);

    // Logical `_id` cap invariant (`LS08`: 256B)
    assert_eq!(Limits::default().max_id_bytes, 256);

    // Keyset cursor binding checks (`LS08`)
    let cursor = KeysetCursor {
        snapshot_seq: 42,
        query_fingerprint: "fp_abc".to_string(),
        policy_epoch: 7,
        sort_keys: vec![IndexKey::Int(28)],
        last_row_identity: "u1".to_string(),
        expires_at_unix_ms: 10_000,
    };
    assert!(cursor.validate(42, "fp_abc", 7, 9_500).is_ok());
    assert_eq!(
        cursor
            .validate(42, "fp_abc", 7, 10_001)
            .expect_err("expired cursor")
            .code,
        ErrorCode::SnapshotExpired
    );
    assert_eq!(
        cursor
            .validate(43, "fp_abc", 7, 9_500)
            .expect_err("snapshot mismatch")
            .code,
        ErrorCode::InvalidCursor
    );
    assert_eq!(
        cursor
            .validate(42, "fp_other", 7, 9_500)
            .expect_err("fingerprint mismatch")
            .code,
        ErrorCode::InvalidCursor
    );
    assert_eq!(
        cursor
            .validate(42, "fp_abc", 8, 9_500)
            .expect_err("policy epoch mismatch")
            .code,
        ErrorCode::InvalidCursor
    );
    let empty_id_cursor = KeysetCursor {
        last_row_identity: String::new(),
        ..cursor
    };
    assert_eq!(
        empty_id_cursor
            .validate(42, "fp_abc", 7, 9_500)
            .expect_err("empty identity")
            .code,
        ErrorCode::InvalidCursor
    );
}

#[test]
fn vql07_vl26_016_self_join_ambiguity_and_aliased_self_join() {
    let mut catalog = Catalog::new();
    let limits = Limits::default();
    catalog
        .create_collection("users", None, &limits)
        .expect("coll");
    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("users", None).expect("txn coll");

    let mut tx = mgr.begin().expect("begin");
    for (id, mgr_opt) in [("e1", Some("m1")), ("e2", Some("m1")), ("m1", None)] {
        let mut fields = BTreeMap::from([("_id".to_string(), Value::String(id.to_string()))]);
        if let Some(m) = mgr_opt {
            fields.insert("mgr_id".to_string(), Value::String(m.to_string()));
        }
        let doc = Document::from_object(fields, &limits).expect("doc");
        tx.insert("users", doc).expect("insert");
    }
    tx.commit().expect("commit");

    // Unaliased self-join fails with AmbiguousReference
    let ambig_err = run_vql(
        "users.join(users, on = users._id == users.mgr_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect_err("self-join without distinct aliases must fail");
    assert_eq!(ambig_err.code, ErrorCode::AmbiguousReference);

    // Distinct aliases succeed
    let rows = run_vql(
        "users as u1.join(users as u2, on = u1.mgr_id == u2._id).select(emp = u1._id, mgr = u2._id).sort(emp asc)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("aliased self-join");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get("emp"), Some(&Value::String("e1".to_string())));
    assert_eq!(rows[0].get("mgr"), Some(&Value::String("m1".to_string())));
    assert_eq!(rows[1].get("emp"), Some(&Value::String("e2".to_string())));
    assert_eq!(rows[1].get("mgr"), Some(&Value::String("m1".to_string())));
}

#[test]
fn vql07_vl26_017_left_join_missing_vartaql_vs_null_sql_and_null_keys() {
    use varta_ir::{IrQuery, IrStage, IrStatement, JoinType, SemanticMode};
    use varta_query::plan_ir_statement;
    use varta_vql::JoinSpec;

    let mut catalog = Catalog::new();
    let limits = Limits::default();
    catalog
        .create_collection("orders", None, &limits)
        .expect("orders");
    catalog
        .create_collection("customers", None, &limits)
        .expect("customers");

    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("orders", None).expect("txn orders");
    mgr.create_collection("customers", None)
        .expect("txn customers");

    let mut tx = mgr.begin().expect("begin");
    // o1 matches c1; o2 has unmatched cust_id; o3 has null cust_id; o4 has missing cust_id
    for (oid, cust) in [
        ("o1", Some(Value::String("c1".to_string()))),
        ("o2", Some(Value::String("c_unknown".to_string()))),
        ("o3", Some(Value::Null)),
        ("o4", None),
    ] {
        let mut fields = BTreeMap::from([("_id".to_string(), Value::String(oid.to_string()))]);
        if let Some(cv) = cust {
            fields.insert("cust_id".to_string(), cv);
        }
        tx.insert(
            "orders",
            Document::from_object(fields, &limits).expect("order doc"),
        )
        .expect("insert order");
    }
    // c1 valid; c_null has null _id? No, valid c2 without order
    tx.insert(
        "customers",
        Document::from_object(
            BTreeMap::from([
                ("_id".to_string(), Value::String("c1".to_string())),
                ("city".to_string(), Value::String("Jakarta".to_string())),
            ]),
            &limits,
        )
        .expect("cust doc"),
    )
    .expect("insert cust");
    tx.commit().expect("commit");

    // VartaQL LEFT JOIN: unmatched rows have Missing right-side fields (omitted)
    let vql_left = run_vql(
        r#"orders as o.join(customers as c, on = o.cust_id == c._id, type = "left").sort(_id asc)"#,
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("VartaQL left join");
    assert_eq!(vql_left.len(), 4);
    assert_eq!(
        vql_left[0].get("city"),
        Some(&Value::String("Jakarta".to_string()))
    );
    assert!(!vql_left[1].contains_key("city"));
    assert!(!vql_left[2].contains_key("city"));
    assert!(!vql_left[3].contains_key("city"));

    // `.where(is_missing(c.city))` matches all 3 unmatched rows (`o2`, `o3`, `o4`), not `is_null`
    let missing_rows = run_vql(
        r#"orders as o.join(customers as c, on = o.cust_id == c._id, type = "left").where(is_missing(c.city)).sort(_id asc).select(_id)"#,
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("is_missing after left join");
    assert_eq!(extract_ids(&missing_rows), vec!["o2", "o3", "o4"]);

    let null_rows = run_vql(
        r#"orders as o.join(customers as c, on = o.cust_id == c._id, type = "left").where(is_null(c.city)).select(_id)"#,
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("is_null after left join");
    assert!(null_rows.is_empty());

    // Null & missing join keys never match in INNER JOIN
    let inner_rows = run_vql(
        "orders as o.join(customers as c, on = o.cust_id == c._id).select(_id)",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("inner join");
    assert_eq!(extract_ids(&inner_rows), vec!["o1"]);

    // SQL semantic mode LEFT JOIN emits explicit SQL NULL (`Value::Null`) for unmatched right fields
    let sql_ir = IrStatement::Query(IrQuery {
        ctes: Vec::new(),
        collection: "orders".to_string(),
        alias: Some("o".to_string()),
        mode: SemanticMode::Sql,
        derived_from: None,
        stages: vec![IrStage::Join(JoinSpec {
            right_collection: "customers".to_string(),
            right_alias: Some("c".to_string()),
            left_field: "o.cust_id".to_string(),
            right_field: "c._id".to_string(),
            join_type: JoinType::Left,
            extra_on: None,
        })],
        subqueries: Vec::new(),
    });
    let sql_plan = plan_ir_statement(
        &sql_ir,
        &catalog,
        &Params::new(),
        &Limits::default(),
        &AllowAllAuthorizer,
    )
    .expect("sql left join plan");
    let mut rtx = mgr.begin().expect("read sql left");
    let QueryOutput::Rows { chunks, .. } = execute_in_txn(
        &mut rtx,
        &sql_plan,
        &ExecutionLimits::default(),
        &CancelToken::new(),
    )
    .expect("exec sql left join") else {
        unreachable!("expected rows");
    };
    let mut sql_rows: Vec<BTreeMap<String, Value>> = chunks.into_iter().flatten().collect();
    sql_rows.sort_by(|a, b| {
        a.get("_id")
            .map(|v| format!("{v:?}"))
            .cmp(&b.get("_id").map(|v| format!("{v:?}")))
    });
    assert_eq!(sql_rows.len(), 4);
    assert_eq!(
        sql_rows[0].get("city"),
        Some(&Value::String("Jakarta".to_string()))
    );
    assert_eq!(sql_rows[1].get("city"), Some(&Value::Null));
    assert_eq!(sql_rows[2].get("city"), Some(&Value::Null));
    assert_eq!(sql_rows[3].get("city"), Some(&Value::Null));
}

#[test]
fn vql07_vl26_018_aggregate_count_path_empty_global_grouped_all_null_and_overflow() {
    let (mut catalog, mgr) = setup_users_fixture();
    let limits = Limits::default();

    // `count()` = 5 (includes null & missing); `count(age)` = 3 (skips u2 null & u3 missing)
    let counts = run_vql(
        "users.aggregate(all = count(), with_age = count(age))",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("count vs count(age)");
    assert_eq!(counts.len(), 1);
    assert_eq!(counts[0].get("all"), Some(&Value::Int(5)));
    assert_eq!(counts[0].get("with_age"), Some(&Value::Int(3)));

    // Empty global aggregate returns 1 singleton row (`count = 0`, `sum/min = null`)
    let empty_global = run_vql(
        "users.where(false).aggregate(c = count(), s = sum(age), mn = min(age))",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("empty global agg");
    assert_eq!(empty_global.len(), 1);
    assert_eq!(empty_global[0].get("c"), Some(&Value::Int(0)));
    assert_eq!(empty_global[0].get("s"), Some(&Value::Null));
    assert_eq!(empty_global[0].get("mn"), Some(&Value::Null));

    // Empty grouped aggregate returns 0 rows
    let empty_grouped = run_vql(
        "users.where(false).group(age).aggregate(c = count())",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("empty grouped agg");
    assert!(empty_grouped.is_empty());

    // All-null/all-missing group (`u2`, `u3`) yields count=2, count(age)=0, sum=null
    let all_null = run_vql(
        r#"users.where(_id == "u2" or _id == "u3").aggregate(c = count(), ca = count(age), s = sum(age))"#,
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect("all-null agg");
    assert_eq!(all_null.len(), 1);
    assert_eq!(all_null[0].get("c"), Some(&Value::Int(2)));
    assert_eq!(all_null[0].get("ca"), Some(&Value::Int(0)));
    assert_eq!(all_null[0].get("s"), Some(&Value::Null));

    // Checked integer sum overflow returns NumericOverflow
    catalog
        .create_collection("big_nums", None, &limits)
        .expect("big_nums");
    mgr.create_collection("big_nums", None)
        .expect("txn big_nums");
    let mut tx = mgr.begin().expect("begin big_nums");
    for (id, v) in [("b1", i64::MAX), ("b2", 1)] {
        tx.insert(
            "big_nums",
            Document::from_object(
                BTreeMap::from([
                    ("_id".to_string(), Value::String(id.to_string())),
                    ("v".to_string(), Value::Int(v)),
                ]),
                &limits,
            )
            .expect("big doc"),
        )
        .expect("insert big");
    }
    tx.commit().expect("commit big");

    let ovf_err = run_vql(
        "big_nums.aggregate(total = sum(v))",
        Params::new(),
        &catalog,
        &mgr,
    )
    .expect_err("sum overflow must return NumericOverflow");
    assert_eq!(ovf_err.code, ErrorCode::NumericOverflow);
}

#[test]
fn vql12_vl26_027_optimizer_differential_errors_and_short_circuit_parity() {
    let limits = Limits::default();
    let mut cat_indexed = Catalog::new();
    cat_indexed
        .create_collection("items", None, &limits)
        .expect("cat_indexed collection");
    cat_indexed
        .create_index("items", "status", false, &limits)
        .expect("cat_indexed status idx");
    cat_indexed
        .create_index("items", "age", false, &limits)
        .expect("cat_indexed age idx");

    let mut cat_scan = Catalog::new();
    cat_scan
        .create_collection("items", None, &limits)
        .expect("cat_scan collection");

    let mgr = TransactionManager::new(TxnConfig::default());
    mgr.create_collection("items", None).expect("mgr coll");
    mgr.create_index("items", "status", false)
        .expect("mgr status idx");
    mgr.create_index("items", "age", false)
        .expect("mgr age idx");

    let mut tx = mgr.begin().expect("begin");
    for (id, status, other, age) in [
        (
            "i1",
            "inactive",
            Value::String("bad_other".to_string()),
            Value::Int(10),
        ),
        ("i2", "active", Value::Int(20), Value::Int(30)),
        ("i3", "active", Value::Int(5), Value::Int(25)),
        ("i4", "active", Value::Null, Value::Null),
    ] {
        tx.insert(
            "items",
            Document::from_object(
                BTreeMap::from([
                    ("_id".to_string(), Value::String(id.to_string())),
                    ("status".to_string(), Value::String(status.to_string())),
                    ("other".to_string(), other),
                    ("age".to_string(), age),
                ]),
                &limits,
            )
            .expect("doc"),
        )
        .expect("insert");
    }
    tx.commit().expect("commit");

    // 1. Differential suite across PK lookup, index range pushdown, AND ordering, and short-circuit div0
    let queries = [
        r#"items.where(_id == "i2")"#,
        r#"items.get("i2")"#,
        r#"items.where(age >= 25).sort(age asc).take(2).select(_id, age)"#,
        r#"items.where(status == "active").sort(age desc).select(_id, status)"#,
        // Short-circuit: left conjunct evaluates `other >= 10` FIRST -> "bad_other" >= 10 triggers TypeError
        // Index on `status` (2nd conjunct) MUST NOT reorder evaluation to skip i1!
        r#"items.where(other >= 10 and status == "active")"#,
        // Indexed first conjunct short-circuits before div-by-zero when status == "inactive" -> i2/i3 still divide
        r#"items.where(status == "inactive" and 10 / 0 == 1)"#,
        // Safe short-circuit on indexed CollectionScan fallback when first conjunct false for all matched
        r#"items.where(status == "none" and 10 / 0 == 1)"#,
    ];

    for q in queries {
        let r_idx = run_vql(q, Params::new(), &cat_indexed, &mgr).map_err(|e| e.code);
        let r_scan = run_vql(q, Params::new(), &cat_scan, &mgr).map_err(|e| e.code);
        assert_eq!(r_idx, r_scan, "differential mismatch for `{q}`");
    }

    // Explicitly assert `other >= 10 and status == "active"` raised TypeError on BOTH plans!
    assert_eq!(
        run_vql(
            r#"items.where(other >= 10 and status == "active")"#,
            Params::new(),
            &cat_indexed,
            &mgr
        )
        .expect_err("TypeError expected")
        .code,
        ErrorCode::TypeError
    );

    // SemanticMode::Sql parity against the same snapshots (IndexRangeScan vs CollectionScan).
    for ir in [
        varta_ir::IrStatement::Query(varta_ir::IrQuery {
            ctes: Vec::new(),
            collection: "items".to_string(),
            alias: None,
            mode: varta_ir::SemanticMode::Sql,
            derived_from: None,
            stages: vec![
                varta_ir::IrStage::Filter(varta_vql::Expr::Compare {
                    field: "age".to_string(),
                    op: varta_vql::Comparator::Ge,
                    value: varta_vql::ValueExpr::Literal(Value::Int(25)),
                }),
                varta_ir::IrStage::Sort(vec![varta_ir::IrOrderKey {
                    field: "age".to_string(),
                    descending: false,
                    nulls_first: None,
                }]),
                varta_ir::IrStage::Project(vec![
                    varta_ir::IrProjection {
                        output_name: "_id".to_string(),
                        path: "_id".to_string(),
                        expr: None,
                    },
                    varta_ir::IrProjection {
                        output_name: "age".to_string(),
                        path: "age".to_string(),
                        expr: None,
                    },
                ]),
                varta_ir::IrStage::Limit(varta_ir::LimitSpec::Literal(2)),
            ],
            subqueries: Vec::new(),
        }),
        varta_ir::IrStatement::Query(varta_ir::IrQuery {
            ctes: Vec::new(),
            collection: "items".to_string(),
            alias: None,
            mode: varta_ir::SemanticMode::Sql,
            derived_from: None,
            stages: vec![varta_ir::IrStage::Filter(varta_vql::Expr::And(vec![
                varta_vql::Expr::Compare {
                    field: "other".to_string(),
                    op: varta_vql::Comparator::Ge,
                    value: varta_vql::ValueExpr::Literal(Value::Int(10)),
                },
                varta_vql::Expr::Compare {
                    field: "status".to_string(),
                    op: varta_vql::Comparator::Eq,
                    value: varta_vql::ValueExpr::Literal(Value::String("active".to_string())),
                },
            ]))],
            subqueries: Vec::new(),
        }),
    ] {
        let idx_plan = varta_query::plan_ir_statement(
            &ir,
            &cat_indexed,
            &Params::new(),
            &limits,
            &varta_query::AllowAllAuthorizer,
        )
        .expect("idx plan");
        let scan_plan = varta_query::plan_ir_statement(
            &ir,
            &cat_scan,
            &Params::new(),
            &limits,
            &varta_query::AllowAllAuthorizer,
        )
        .expect("scan plan");
        let mut t1 = mgr.begin().expect("t1");
        let mut t2 = mgr.begin().expect("t2");
        let o1 = varta_query::execute_in_txn(
            &mut t1,
            &idx_plan,
            &varta_query::ExecutionLimits::default(),
            &varta_query::CancelToken::new(),
        )
        .map_err(|e| e.code);
        let o2 = varta_query::execute_in_txn(
            &mut t2,
            &scan_plan,
            &varta_query::ExecutionLimits::default(),
            &varta_query::CancelToken::new(),
        )
        .map_err(|e| e.code);
        assert_eq!(o1, o2, "SQL IR differential mismatch");
    }
}
