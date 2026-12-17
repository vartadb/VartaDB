#![forbid(unsafe_code)]
//! Track E isolated prototype: experimental cost-based query optimizer.

pub mod exec;
pub mod optimizer;
pub mod plan;
pub mod stats;

pub use exec::{eval_logical_reference, execute_with_explain, ExplainNode, MemoryDatabase, Row};
pub use optimizer::{estimate_selectivity, Optimizer, OptimizerConfig, PlanCache};
pub use plan::{AggFunc, EstimatedCost, Expr, JoinKind, LogicalPlan, PhysicalPlan, Value};
pub use stats::{ColumnStats, IndexStats, OptError, StatsCatalog, TableStats};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn sample_catalog() -> StatsCatalog {
        let mut cat = StatsCatalog::new();
        let mut users_cols = BTreeMap::new();
        users_cols.insert(
            "id".to_string(),
            ColumnStats {
                ndv: 1000.0,
                null_frac: 0.0,
                min_val: Some(1),
                max_val: Some(1000),
            },
        );
        users_cols.insert(
            "dept_id".to_string(),
            ColumnStats {
                ndv: 10.0,
                null_frac: 0.0,
                min_val: Some(1),
                max_val: Some(10),
            },
        );
        cat.register_table(TableStats {
            name: "users".to_string(),
            row_count: 1000.0,
            page_count: 50.0,
            columns: users_cols,
            indexes: vec![IndexStats {
                name: "idx_users_id".to_string(),
                column: "id".to_string(),
                unique: true,
            }],
        })
        .ok();

        let mut depts_cols = BTreeMap::new();
        depts_cols.insert(
            "id".to_string(),
            ColumnStats {
                ndv: 10.0,
                null_frac: 0.0,
                min_val: Some(1),
                max_val: Some(10),
            },
        );
        cat.register_table(TableStats {
            name: "depts".to_string(),
            row_count: 10.0,
            page_count: 1.0,
            columns: depts_cols,
            indexes: vec![],
        })
        .ok();

        let mut orders_cols = BTreeMap::new();
        orders_cols.insert(
            "user_id".to_string(),
            ColumnStats {
                ndv: 500.0,
                null_frac: 0.0,
                min_val: Some(1),
                max_val: Some(1000),
            },
        );
        orders_cols.insert(
            "amount".to_string(),
            ColumnStats {
                ndv: 200.0,
                null_frac: 0.0,
                min_val: Some(10),
                max_val: Some(5000),
            },
        );
        cat.register_table(TableStats {
            name: "orders".to_string(),
            row_count: 5000.0,
            page_count: 200.0,
            columns: orders_cols,
            indexes: vec![],
        })
        .ok();
        cat
    }

    fn sample_db() -> MemoryDatabase {
        let mut db = MemoryDatabase::new();
        let users = (1..=20)
            .map(|i| {
                let mut r = Row::new();
                r.insert("id".to_string(), Value::Int(i));
                r.insert("dept_id".to_string(), Value::Int((i % 3) + 1));
                r.insert("name".to_string(), Value::Text(format!("user_{i}")));
                r
            })
            .collect();
        let depts = (1..=3)
            .map(|i| {
                let mut r = Row::new();
                r.insert("id".to_string(), Value::Int(i));
                r.insert("dname".to_string(), Value::Text(format!("dept_{i}")));
                r
            })
            .collect();
        let orders = (1..=40)
            .map(|i| {
                let mut r = Row::new();
                r.insert("oid".to_string(), Value::Int(i));
                r.insert("user_id".to_string(), Value::Int((i % 20) + 1));
                r.insert("amount".to_string(), Value::Int(i * 10));
                r
            })
            .collect();
        db.insert_rows("users", users);
        db.insert_rows("depts", depts);
        db.insert_rows("orders", orders);
        db
    }

    fn normalize_rows(mut rows: Vec<Row>) -> Vec<Vec<(String, Value)>> {
        let mut out: Vec<Vec<(String, Value)>> = rows
            .drain(..)
            .map(|r| {
                let mut pairs: Vec<(String, Value)> = r.into_iter().collect();
                pairs.sort_by(|a, b| a.0.cmp(&b.0));
                pairs
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn selects_index_scan_for_selective_equality() {
        let cat = sample_catalog();
        let opt = Optimizer::new(OptimizerConfig::default());
        let logical = LogicalPlan::Filter {
            input: Box::new(LogicalPlan::Scan {
                table: "users".to_string(),
                alias: None,
            }),
            predicate: Expr::eq(Expr::col("users.id"), Expr::lit(Value::Int(42))),
        };
        let phys = opt.optimize(&logical, &cat).expect("optimize");
        assert!(matches!(phys, PhysicalPlan::IndexScan { .. }));
    }

    #[test]
    fn predicate_pushdown_pushes_filter_below_join() {
        let cat = sample_catalog();
        let opt = Optimizer::new(OptimizerConfig::default());
        let logical = LogicalPlan::Filter {
            input: Box::new(LogicalPlan::Join {
                left: Box::new(LogicalPlan::Scan {
                    table: "users".to_string(),
                    alias: None,
                }),
                right: Box::new(LogicalPlan::Scan {
                    table: "depts".to_string(),
                    alias: None,
                }),
                kind: JoinKind::Inner,
                on: Some(Expr::eq(Expr::col("users.dept_id"), Expr::col("depts.id"))),
            }),
            predicate: Expr::eq(Expr::col("users.id"), Expr::lit(Value::Int(5))),
        };
        let phys = opt.optimize(&logical, &cat).expect("optimize");
        // Filter should be pushed into users scan (IndexScan), not sitting above HashJoin
        assert!(!matches!(phys, PhysicalPlan::Filter { .. }));
        let db = sample_db();
        let expected = eval_logical_reference(&logical, &db).expect("ref");
        let (actual, explain) = execute_with_explain(&phys, &db).expect("exec");
        assert_eq!(normalize_rows(actual), normalize_rows(expected));
        assert!(explain.format_tree(0).contains("actual_rows=1"));
    }

    #[test]
    fn semantic_equivalence_three_way_join_and_aggregate() {
        let cat = sample_catalog();
        let db = sample_db();
        let opt = Optimizer::new(OptimizerConfig::default());

        let logical = LogicalPlan::Aggregate {
            input: Box::new(LogicalPlan::Filter {
                input: Box::new(LogicalPlan::Join {
                    left: Box::new(LogicalPlan::Join {
                        left: Box::new(LogicalPlan::Scan {
                            table: "orders".to_string(),
                            alias: None,
                        }),
                        right: Box::new(LogicalPlan::Scan {
                            table: "users".to_string(),
                            alias: None,
                        }),
                        kind: JoinKind::Inner,
                        on: Some(Expr::eq(Expr::col("orders.user_id"), Expr::col("users.id"))),
                    }),
                    right: Box::new(LogicalPlan::Scan {
                        table: "depts".to_string(),
                        alias: None,
                    }),
                    kind: JoinKind::Inner,
                    on: Some(Expr::eq(Expr::col("users.dept_id"), Expr::col("depts.id"))),
                }),
                predicate: Expr::gt(Expr::col("orders.amount"), Expr::lit(Value::Int(100))),
            }),
            group_by: vec!["depts.dname".to_string()],
            aggs: vec![
                ("cnt".to_string(), AggFunc::CountAll),
                (
                    "total".to_string(),
                    AggFunc::Sum("orders.amount".to_string()),
                ),
            ],
        };

        let phys = opt.optimize(&logical, &cat).expect("optimize");
        let expected = eval_logical_reference(&logical, &db).expect("ref");
        let (actual, _explain) = execute_with_explain(&phys, &db).expect("exec");
        assert_eq!(normalize_rows(actual), normalize_rows(expected));
    }

    #[test]
    fn plan_cache_invalidates_on_catalog_epoch_bump() {
        let mut cat = sample_catalog();
        let mut cache = PlanCache::new();
        let config = OptimizerConfig::default();
        let logical = LogicalPlan::Scan {
            table: "users".to_string(),
            alias: None,
        };
        let _p1 = cache
            .get_or_optimize(1, &logical, &cat, &config)
            .expect("first");
        let _p2 = cache
            .get_or_optimize(1, &logical, &cat, &config)
            .expect("cached hit");
        assert_eq!(cache.hits, 1);
        assert_eq!(cache.misses, 1);

        cat.bump_epoch();
        let _p3 = cache
            .get_or_optimize(1, &logical, &cat, &config)
            .expect("invalidated");
        assert_eq!(cache.invalidations, 1);
    }

    #[test]
    fn rejects_adversarial_deep_expr_and_excessive_joins() {
        let cat = sample_catalog();
        let opt = Optimizer::new(OptimizerConfig {
            max_expr_depth: 4,
            max_join_relations: 2,
            ..OptimizerConfig::default()
        });

        let mut deep = Expr::eq(Expr::col("users.id"), Expr::lit(Value::Int(1)));
        for _ in 0..10 {
            deep = Expr::Not(Box::new(deep));
        }
        let deep_plan = LogicalPlan::Filter {
            input: Box::new(LogicalPlan::Scan {
                table: "users".to_string(),
                alias: None,
            }),
            predicate: deep,
        };
        assert!(matches!(
            opt.optimize(&deep_plan, &cat),
            Err(OptError::ExprDepthExceeded { .. })
        ));

        let j3 = LogicalPlan::Join {
            left: Box::new(LogicalPlan::Join {
                left: Box::new(LogicalPlan::Scan {
                    table: "users".to_string(),
                    alias: None,
                }),
                right: Box::new(LogicalPlan::Scan {
                    table: "depts".to_string(),
                    alias: None,
                }),
                kind: JoinKind::Inner,
                on: None,
            }),
            right: Box::new(LogicalPlan::Scan {
                table: "orders".to_string(),
                alias: None,
            }),
            kind: JoinKind::Inner,
            on: None,
        };
        assert!(matches!(
            opt.optimize(&j3, &cat),
            Err(OptError::JoinBoundExceeded { .. })
        ));
    }

    #[test]
    fn rejects_invalid_stats_and_unknown_table() {
        let mut cat = StatsCatalog::new();
        let bad = TableStats {
            name: "bad".to_string(),
            row_count: f64::NAN,
            page_count: 1.0,
            columns: BTreeMap::new(),
            indexes: vec![],
        };
        assert!(matches!(
            cat.register_table(bad),
            Err(OptError::InvalidStats(..))
        ));
        let opt = Optimizer::new(OptimizerConfig::default());
        let plan = LogicalPlan::Scan {
            table: "missing".to_string(),
            alias: None,
        };
        assert!(matches!(
            opt.optimize(&plan, &cat),
            Err(OptError::UnknownTable(..))
        ));
    }
}
