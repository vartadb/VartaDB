//! Query binding, logical/physical planning, and bounded execution.

#![forbid(unsafe_code)]

pub mod eval;
pub mod executor;
pub mod planner;
pub mod spill;

pub use eval::{eval_expr, eval_row_check, BoundExpr};
pub use executor::{
    execute_in_txn, execute_in_txn_positional, execute_in_txn_with_info_schema,
    execute_in_txn_with_stats, CancelToken, ExecutionLimits, ExecutionStats, PositionalRows,
    QueryOutput,
};
pub use planner::{
    plan_ir_statement, plan_ir_statement_with_options, plan_statement, AllowAllAuthorizer,
    BoundMergeMatchedAction, BoundMergeNotMatchedAction, BoundMergeSource, BoundMergeWhenClause,
    CollectionStats, KeysetCursor, Params, PhysicalPlan, PlanCost, QueryAction, QueryAuthorizer,
};
pub use spill::EncryptedSpillSorter;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;

    use proptest::prelude::*;
    use varta_catalog::Catalog;
    use varta_txn::{TransactionManager, TxnConfig};
    use varta_types::{Document, ErrorCode, Limits, Value};
    use varta_vql::{parse_statement, VqlLimits};

    use super::*;

    fn setup_users() -> (TransactionManager, Catalog) {
        let mgr = TransactionManager::new(TxnConfig::default());
        mgr.create_collection("users", None).expect("create");
        mgr.create_index("users", "age", false).expect("index");

        let mut cat = Catalog::new();
        cat.create_collection("users", None, &Limits::default())
            .expect("cat");
        cat.create_index("users", "age", false, &Limits::default())
            .expect("cat idx");

        let mut tx = mgr.begin().expect("begin");
        for (id, name, age) in [("u1", "Ayu", 28), ("u2", "Budi", 35), ("u3", "Citra", 28)] {
            let mut m = BTreeMap::new();
            m.insert("_id".to_string(), Value::String(id.to_string()));
            m.insert("name".to_string(), Value::String(name.to_string()));
            m.insert("age".to_string(), Value::Int(age));
            tx.insert(
                "users",
                Document::from_object(m, &Limits::default()).expect("doc"),
            )
            .expect("ins");
        }
        tx.commit().expect("commit");
        (mgr, cat)
    }

    #[test]
    fn index_plan_explain_sort_unprojected_and_cancellation() {
        let (mgr, cat) = setup_users();
        let mut params = Params::new();
        params.insert("min_age".to_string(), Value::Int(28));

        let stmt = parse_statement(
            "users.where(age >= $min_age).sort(age desc).take(2).select(_id, name)",
            &VqlLimits::default(),
        )
        .expect("parse");

        let plan = plan_statement(
            &stmt,
            &cat,
            &params,
            &Limits::default(),
            &AllowAllAuthorizer,
        )
        .expect("plan");
        assert!(
            matches!(&plan, PhysicalPlan::IndexRangeScan { .. })
                || matches!(&plan, PhysicalPlan::Pipeline { input, .. } if matches!(**input, PhysicalPlan::IndexRangeScan { .. }))
        );
        assert!(plan.explain_string().contains("IndexRangeScan"));

        let mut tx = mgr.begin().expect("begin");
        let out = execute_in_txn(
            &mut tx,
            &plan,
            &ExecutionLimits::default(),
            &CancelToken::new(),
        )
        .expect("exec");
        match out {
            QueryOutput::Rows { chunks, total_rows } => {
                assert_eq!(total_rows, 2);
                assert_eq!(
                    chunks[0][0].get("_id"),
                    Some(&Value::String("u2".to_string()))
                );
                // age=28 tie-broken by _id ascending ("u1" before "u3")
                assert_eq!(
                    chunks[0][1].get("_id"),
                    Some(&Value::String("u1".to_string()))
                );
                // `age` was used for sort but NOT projected in select(_id, name)
                assert!(!chunks[0][0].contains_key("age"));
            }
            _ => unreachable!(),
        }

        // Cancelled execution fails with DeadlineExceeded
        let cancel = CancelToken::new();
        cancel.cancel();
        assert_eq!(
            execute_in_txn(&mut tx, &plan, &ExecutionLimits::default(), &cancel)
                .unwrap_err()
                .code,
            ErrorCode::DeadlineExceeded
        );
    }

    #[test]
    fn explain_does_not_mutate_and_strict_types_enforced() {
        let (mgr, cat) = setup_users();
        let stmt = parse_statement(
            "explain users.where(age == 28).delete()",
            &VqlLimits::default(),
        )
        .expect("parse");
        let plan = plan_statement(
            &stmt,
            &cat,
            &Params::new(),
            &Limits::default(),
            &AllowAllAuthorizer,
        )
        .expect("plan");

        let mut tx = mgr.begin().expect("begin");
        let out = execute_in_txn(
            &mut tx,
            &plan,
            &ExecutionLimits::default(),
            &CancelToken::new(),
        )
        .expect("explain");
        assert!(matches!(out, QueryOutput::Explain { .. }));
        assert_eq!(tx.scan("users").expect("scan").len(), 3);

        // No implicit type coercion (e.g. comparing string field `name` with int)
        let mut bad_params = Params::new();
        bad_params.insert("n".to_string(), Value::Int(123));
        let bad_stmt =
            parse_statement("users.where(name == $n)", &VqlLimits::default()).expect("p");
        let bad_plan = plan_statement(
            &bad_stmt,
            &cat,
            &bad_params,
            &Limits::default(),
            &AllowAllAuthorizer,
        )
        .expect("plan");
        assert_eq!(
            execute_in_txn(
                &mut tx,
                &bad_plan,
                &ExecutionLimits::default(),
                &CancelToken::new()
            )
            .unwrap_err()
            .code,
            ErrorCode::TypeError
        );
    }

    #[test]
    fn sort_memory_limit_and_null_missing_semantics() {
        let (mgr, cat) = setup_users();
        let mut tx = mgr.begin().expect("begin");

        // Add doc with null and missing field
        let mut m4 = BTreeMap::new();
        m4.insert("_id".to_string(), Value::String("u4".to_string()));
        m4.insert("age".to_string(), Value::Null);
        tx.insert(
            "users",
            Document::from_object(m4, &Limits::default()).expect("u4"),
        )
        .expect("ins u4");

        let mut m5 = BTreeMap::new();
        m5.insert("_id".to_string(), Value::String("u5".to_string()));
        tx.insert(
            "users",
            Document::from_object(m5, &Limits::default()).expect("u5"),
        )
        .expect("ins u5");

        let stmt_null =
            parse_statement("users.where(is_null(age))", &VqlLimits::default()).expect("p");
        let plan_null = plan_statement(
            &stmt_null,
            &cat,
            &Params::new(),
            &Limits::default(),
            &AllowAllAuthorizer,
        )
        .expect("plan");
        match execute_in_txn(
            &mut tx,
            &plan_null,
            &ExecutionLimits::default(),
            &CancelToken::new(),
        )
        .expect("exec")
        {
            QueryOutput::Rows { chunks, total_rows } => {
                assert_eq!(total_rows, 1);
                assert_eq!(
                    chunks[0][0].get("_id"),
                    Some(&Value::String("u4".to_string()))
                );
            }
            _ => unreachable!(),
        }

        // Tight sort memory limit triggers ResourceLimit
        let sort_stmt =
            parse_statement("users.sort(age asc)", &VqlLimits::default()).expect("sort");
        let sort_plan = plan_statement(
            &sort_stmt,
            &cat,
            &Params::new(),
            &Limits::default(),
            &AllowAllAuthorizer,
        )
        .expect("plan");
        let tight = ExecutionLimits {
            max_sort_memory_bytes: 10,
            ..ExecutionLimits::default()
        };
        assert_eq!(
            execute_in_txn(&mut tx, &sort_plan, &tight, &CancelToken::new())
                .unwrap_err()
                .code,
            ErrorCode::ResourceLimit
        );
    }

    proptest! {
        #[test]
        fn prop_scan_and_index_plans_are_equivalent(min_age in -50i64..50i64) {
            let mgr = TransactionManager::new(TxnConfig::default());
            mgr.create_collection("items", None).expect("c");
            mgr.create_index("items", "age", false).expect("idx");

            let mut cat_indexed = Catalog::new();
            cat_indexed.create_collection("items", None, &Limits::default()).expect("c");
            cat_indexed.create_index("items", "age", false, &Limits::default()).expect("i");

            let mut cat_scan = Catalog::new();
            cat_scan.create_collection("items", None, &Limits::default()).expect("c");

            let mut tx = mgr.begin().expect("b");
            for i in 0..20i64 {
                let mut m = BTreeMap::new();
                m.insert("_id".to_string(), Value::String(format!("id_{i:02}")));
                m.insert("age".to_string(), Value::Int((i * 7) % 60 - 20));
                tx.insert("items", Document::from_object(m, &Limits::default()).expect("d")).expect("ins");
            }
            tx.commit().expect("commit");

            let stmt = parse_statement(
                "items.where(age >= $min).sort(age asc)",
                &VqlLimits::default(),
            ).expect("parse");
            let mut params = Params::new();
            params.insert("min".to_string(), Value::Int(min_age));

            let idx_plan = plan_statement(&stmt, &cat_indexed, &params, &Limits::default(), &AllowAllAuthorizer).expect("idx plan");
            let scan_plan = plan_statement(&stmt, &cat_scan, &params, &Limits::default(), &AllowAllAuthorizer).expect("scan plan");

            let mut rtx = mgr.begin().expect("rtx");
            let r_idx = execute_in_txn(&mut rtx, &idx_plan, &ExecutionLimits::default(), &CancelToken::new()).expect("exec idx");
            let r_scan = execute_in_txn(&mut rtx, &scan_plan, &ExecutionLimits::default(), &CancelToken::new()).expect("exec scan");
            prop_assert_eq!(r_idx, r_scan);
        }

        #[test]
        fn prop_differential_ops_nulls_and_staged_writes_match_scan(
            bound in -30i64..40i64,
            op_idx in 0usize..6usize,
            asc in any::<bool>(),
            take_n in 0usize..12usize,
            include_staged_bad in any::<bool>(),
        ) {
            let ops = [">=", ">", "<=", "<", "==", "!="];
            let op = ops[op_idx];

            let mgr = TransactionManager::new(TxnConfig::default());
            mgr.create_collection("items", None).expect("c");
            mgr.create_index("items", "age", false).expect("idx");

            let mut cat_indexed = Catalog::new();
            cat_indexed.create_collection("items", None, &Limits::default()).expect("c");
            cat_indexed.create_index("items", "age", false, &Limits::default()).expect("i");

            let mut cat_scan = Catalog::new();
            cat_scan.create_collection("items", None, &Limits::default()).expect("c");

            let mut tx = mgr.begin().expect("b");
            for i in 0..15i64 {
                let mut m = BTreeMap::new();
                m.insert("_id".to_string(), Value::String(format!("id_{i:02}")));
                if i % 5 == 0 {
                    m.insert("age".to_string(), Value::Null);
                } else if i % 7 != 0 {
                    m.insert("age".to_string(), Value::Int((i * 7) % 60 - 20));
                }
                tx.insert("items", Document::from_object(m, &Limits::default()).expect("d")).expect("ins");
            }
            tx.commit().expect("commit");

            let dir = if asc { "asc" } else { "desc" };
            let query_str = format!("items.where(age {op} $b).sort(age {dir}).take({take_n}).select(_id, age)");
            let stmt = parse_statement(&query_str, &VqlLimits::default()).expect("parse");
            let mut params = Params::new();
            params.insert("b".to_string(), Value::Int(bound));

            let idx_plan = plan_statement(&stmt, &cat_indexed, &params, &Limits::default(), &AllowAllAuthorizer).expect("idx plan");
            let scan_plan = plan_statement(&stmt, &cat_scan, &params, &Limits::default(), &AllowAllAuthorizer).expect("scan plan");

            let mut rtx = mgr.begin().expect("rtx");
            // Stage own write inside tx to exercise RYOW + index merge parity.
            let mut m_new = BTreeMap::new();
            m_new.insert("_id".to_string(), Value::String("id_staged".to_string()));
            if include_staged_bad {
                m_new.insert("age".to_string(), Value::String("oops".to_string()));
            } else {
                m_new.insert("age".to_string(), Value::Int(bound));
            }
            rtx.insert("items", Document::from_object(m_new, &Limits::default()).expect("d")).expect("ins");

            let r_idx = execute_in_txn(&mut rtx, &idx_plan, &ExecutionLimits::default(), &CancelToken::new());
            let r_scan = execute_in_txn(&mut rtx, &scan_plan, &ExecutionLimits::default(), &CancelToken::new());
            match (r_idx, r_scan) {
                (Ok(a), Ok(b)) => prop_assert_eq!(a, b),
                (Err(ea), Err(eb)) => prop_assert_eq!(ea.code, eb.code),
                (ra, rb) => prop_assert!(false, "indexed vs scan mismatch for `{query_str}`: {ra:?} vs {rb:?}"),
            }
        }
    }
}
