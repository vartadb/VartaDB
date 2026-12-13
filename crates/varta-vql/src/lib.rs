//! VQL tokenizer, parser, AST, and structural validation.

#![forbid(unsafe_code)]

pub mod ast;
pub mod formatter;
pub mod lexer;
pub mod parser;

pub use ast::{
    AggFunc, AggSpec, BinaryOp, CastType, Comparator, EnsureTarget, Expr, JoinSpec, JoinType,
    LimitSpec, PipelineStage, ProjectionItem, QueryStmt, ScalarFunc, SetOpKind, SortSpec,
    Statement, ValueExpr, VartaqlDialect,
};
pub use formatter::format_statement;
pub use lexer::{tokenize, Span, Token, TokenKind, VqlLimits};
pub use parser::{
    parse_script, parse_script_with_dialect, parse_statement, parse_statement_with_dialect,
};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use proptest::prelude::*;
    use varta_types::ErrorCode;

    use super::*;

    #[test]
    fn parses_all_normative_p1_fixtures() {
        let script = include_str!("../../../docs/spec/vql_p1_fixtures.vql");
        let stmts = parse_script(script, &VqlLimits::default()).expect("parse fixtures");
        assert_eq!(stmts.len(), 11);
        assert!(matches!(stmts[0], Statement::CreateCollection { .. }));
        assert!(matches!(stmts[1], Statement::CreateIndex { .. }));
        assert!(matches!(stmts[2], Statement::Insert { .. }));
        assert!(matches!(stmts[3], Statement::Get { .. }));
        assert!(matches!(stmts[4], Statement::Query(_)));
        assert!(matches!(stmts[5], Statement::Query(_)));
        assert!(matches!(stmts[6], Statement::Update { .. }));
        assert!(matches!(stmts[7], Statement::Delete { .. }));
        assert_eq!(stmts[8], Statement::Begin);
        assert!(matches!(stmts[9], Statement::Update { .. }));
        assert_eq!(stmts[10], Statement::Commit);
    }

    #[test]
    fn rejects_unfiltered_mutations_and_multi_statement_injection() {
        let limits = VqlLimits::default();

        assert_eq!(
            parse_statement("users.update({ \"age\": 20 })", &limits)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            parse_statement("users.delete()", &limits).unwrap_err().code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            parse_statement("users.get(\"u1\") users.delete()", &limits)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            parse_statement("users.insert({ \"a\": 1, \"a\": 2 })", &limits)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
    }

    #[test]
    fn parses_p2_group_aggregate_join_union_and_rejects_p3_methods() {
        let limits = VqlLimits::default();
        assert!(parse_statement(
            "orders.where(status == \"paid\").group(customer_id).aggregate(total = sum(amount)).sort(total desc)",
            &limits
        )
        .is_ok());
        assert!(parse_statement(
            "orders.join(users, customer_id == _id).select(_id, name)",
            &limits
        )
        .is_ok());
        assert!(parse_statement(
            "orders_eu.where(total > 10).union(orders_us.where(total > 10))",
            &limits
        )
        .is_ok());
        assert_eq!(
            parse_statement("docs.vector_search($vec)", &limits)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedVersion
        );

        let tight = VqlLimits {
            max_expr_depth: 3,
            max_tokens: 10,
            ..VqlLimits::default()
        };
        assert_eq!(
            parse_statement("users.where((((age == 1))))", &tight)
                .unwrap_err()
                .code,
            ErrorCode::ResourceLimit
        );
    }

    #[test]
    fn vql03_legacy_dialect_rejected_in_v04_and_accepted_in_v02_legacy() {
        let limits = VqlLimits::default();
        for legacy in [
            "users.where(age >= 20).limit(5)",
            "orders.group_by(customer_id).aggregate(c = count())",
            "orders.group(customer_id).agg(c = count())",
        ] {
            let err = parse_statement(legacy, &limits).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidQuery);
            assert!(err.message.contains("0.2-legacy"));
        }

        let legacy_q = parse_statement_with_dialect(
            "orders.where(status == \"paid\").group_by(customer_id).agg(c = count()).limit(5)",
            VartaqlDialect::V0_2Legacy,
            &limits,
        )
        .unwrap();
        let canonical_q = parse_statement(
            "orders.where(status == \"paid\").group(customer_id).aggregate(c = count()).take(5)",
            &limits,
        )
        .unwrap();
        assert_eq!(legacy_q, canonical_q);
        assert_eq!(
            format_statement(&legacy_q),
            "orders.where(status == \"paid\").group(customer_id).aggregate(c = count()).take(5)"
        );
    }

    #[test]
    fn vql03_contextual_keywords_as_unquoted_fields() {
        let limits = VqlLimits::default();
        let query = "users.where(select >= 1 and take != 0).select(take = select, where = sort).sort(take desc).take(5)";
        let stmt = parse_statement(query, &limits).expect("VL26-005 contextual keywords");
        assert!(matches!(stmt, Statement::Query(ref q) if q.stages.len() == 4));
        let formatted = format_statement(&stmt);
        let reparsed = parse_statement(&formatted, &limits).expect("reparse");
        assert_eq!(stmt, reparsed);
    }

    #[test]
    fn vql03_escaped_backtick_identifiers_and_formatter_roundtrip() {
        let limits = VqlLimits::default();
        let query = "users.select(`user``id`, `a.b`, `true`)";
        let stmt = parse_statement(query, &limits).expect("VL26-006");
        let expected_items = vec![
            ProjectionItem {
                output_name: "user`id".to_string(),
                path: "user`id".to_string(),
                expr: None,
            },
            ProjectionItem {
                output_name: "a.b".to_string(),
                path: "a.b".to_string(),
                expr: None,
            },
            ProjectionItem {
                output_name: "true".to_string(),
                path: "true".to_string(),
                expr: None,
            },
        ];
        assert_eq!(
            stmt,
            Statement::Query(QueryStmt {
                collection: "users".to_string(),
                alias: None,
                stages: vec![PipelineStage::Select(expected_items)],
            })
        );

        let formatted = format_statement(&stmt);
        assert_eq!(formatted, query);
        assert_eq!(parse_statement(&formatted, &limits).unwrap(), stmt);
    }

    #[test]
    fn vql03_bool_literal_predicates_and_rejects_literal_comparison() {
        let limits = VqlLimits::default();
        let t_stmt = parse_statement("users.where(true).take(2).select(_id)", &limits).unwrap();
        assert!(matches!(
            t_stmt,
            Statement::Query(ref q) if q.stages[0] == PipelineStage::Where(Expr::BoolLiteral(true))
        ));
        assert_eq!(
            parse_statement(&format_statement(&t_stmt), &limits).unwrap(),
            t_stmt
        );

        let f_stmt =
            parse_statement("users.where(false).update({ \"name\": \"x\" })", &limits).unwrap();
        assert_eq!(
            parse_statement(&format_statement(&f_stmt), &limits).unwrap(),
            f_stmt
        );

        let lit_err = parse_statement("users.where(1 == 1)", &limits).unwrap_err();
        assert_eq!(lit_err.code, ErrorCode::InvalidQuery);
    }

    #[test]
    fn vql03_golden_formatter_roundtrip_all_fixtures() {
        let limits = VqlLimits::default();
        let script = include_str!("../../../docs/spec/vql_p1_fixtures.vql");
        for stmt in parse_script(script, &limits).unwrap() {
            let formatted = format_statement(&stmt);
            let reparsed = parse_statement(&formatted, &limits).unwrap();
            assert_eq!(stmt, reparsed, "roundtrip failed for: {formatted}");
        }

        let extra_cases = [
            "drop collection temp_docs",
            "drop collection if exists temp_docs",
            "explain users.where(not (a == 1 or b == 2) and (c >= 3 or d < 4)).sort(a asc, b desc).take(10)",
            "orders.join(users, customer_id == _id).group(users.city).aggregate(n = count(), s = sum(amount))",
            "orders_eu.where(total > 10).union(orders_us.where(total > 10))",
            "users.insert({ \"float_one\": 1.0, \"escaped\": \"hi\\n\\\"there\\\"\" })",
            "rollback",
        ];
        for src in extra_cases {
            let stmt = parse_statement(src, &limits).unwrap();
            let formatted = format_statement(&stmt);
            let reparsed = parse_statement(&formatted, &limits).unwrap();
            assert_eq!(
                stmt, reparsed,
                "extra roundtrip failed for: {src} -> {formatted}"
            );
        }
    }

    #[test]
    fn vql05_p2_expressions_precedence_and_formatter_roundtrip() {
        let limits = VqlLimits::default();
        let cases = [
            "users.where(age == 1 + 2 * 3).select(_id)",
            "users.where((1 + 2) * 3 == age and 10 / (2 * 5) != 0)",
            "users.where(age == 999 and 10 / 0 == 1)",
            "users.where(-age < -10 and not (-(a + b) == 0))",
            "users.select(val = cast(1 as float) + 2.5, tag = if(age >= 30, \"senior\", \"junior\"), lo = lower(name), rounded = round(decimal(\"1.005\"), 2, \"half_even\"))",
            "users.where(lower(name) == \"alice\" and abs(-5) == 5)",
        ];
        for src in cases {
            let stmt = parse_statement(src, &limits).unwrap();
            let formatted = format_statement(&stmt);
            let reparsed = parse_statement(&formatted, &limits).unwrap();
            assert_eq!(
                stmt, reparsed,
                "vql05 roundtrip failed for: {src} -> {formatted}"
            );
        }

        // Unsupported function yields UnsupportedFeature (`L24`)
        assert_eq!(
            parse_statement("users.select(x = unknown_fn(age))", &limits)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedFeature
        );
        // Literal comparison without computation still rejected in P1 (`VL26-002`)
        assert_eq!(
            parse_statement("users.where(true == false)", &limits)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
    }

    #[test]
    fn vql06_parameterized_take_formatter_roundtrip() {
        let limits = VqlLimits::default();
        for src in [
            "users.take($n)",
            "users.sort(age desc).take($limit).where(age >= 20)",
        ] {
            let stmt = parse_statement(src, &limits).unwrap();
            let formatted = format_statement(&stmt);
            assert_eq!(formatted, src);
            assert_eq!(parse_statement(&formatted, &limits).unwrap(), stmt);
        }
    }

    #[test]
    fn vql07_join_alias_left_join_and_aggregate_arity_tests() {
        let limits = VqlLimits::default();
        let src = "users as u1.join(users as u2, on = u1.mgr_id == u2._id, type = \"left\")";
        let stmt = parse_statement(src, &limits).unwrap();
        let expected_fmt = "users as u1.join(users as u2, u1.mgr_id == u2._id, type = \"left\")";
        let formatted = format_statement(&stmt);
        assert_eq!(formatted, expected_fmt);
        assert_eq!(parse_statement(&formatted, &limits).unwrap(), stmt);

        assert_eq!(
            parse_statement("users.join(users, a == b, type = \"full\")", &limits)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedFeature
        );
        assert_eq!(
            parse_statement("users.aggregate(s = sum())", &limits)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            parse_statement("users.aggregate(c = count(a, b))", &limits)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
    }

    proptest! {
        #[test]
        fn prop_parser_never_panics_on_arbitrary_input(s in ".*") {
            let _ = parse_statement(&s, &VqlLimits::default());
            let _ = parse_statement_with_dialect(&s, VartaqlDialect::V0_2Legacy, &VqlLimits::default());
        }

        #[test]
        fn prop_valid_contextual_queries_roundtrip(
            coll in "[a-z][a-z0-9_]{0,12}",
            field in prop_oneof![
                Just("select".to_string()),
                Just("take".to_string()),
                Just("where".to_string()),
                Just("sort".to_string()),
                Just("true".to_string()),
                Just("a.b".to_string()),
                Just("user`id".to_string()),
                Just("age".to_string()),
            ],
            val in -1000i64..1000i64,
            limit in 0usize..50usize,
            cond in any::<bool>(),
        ) {
            let stmt = Statement::Query(QueryStmt {
                collection: coll,
                alias: None,
                stages: vec![
                    PipelineStage::Where(Expr::And(vec![
                        Expr::BoolLiteral(cond),
                        Expr::Compare {
                            field: field.clone(),
                            op: Comparator::Ge,
                            value: ValueExpr::Literal(varta_types::Value::Int(val)),
                        },
                    ])),
                    PipelineStage::Select(vec![ProjectionItem {
                        output_name: field.clone(),
                        path: field,
                        expr: None,
                    }]),
                    PipelineStage::Limit(LimitSpec::Literal(limit)),
                ],
            });
            let formatted = format_statement(&stmt);
            let reparsed = parse_statement(&formatted, &VqlLimits::default()).unwrap();
            prop_assert_eq!(stmt, reparsed);
        }
    }

    #[test]
    fn vql10_ordered_bounded_get_mutations_ensure_and_transaction_block_tests() {
        let limits = VqlLimits::default();

        for q in [
            r#"users.where(age >= 28).sort(age desc).take(1).update({ "tier": "vip" })"#,
            r#"users.where(age >= 28).sort(age desc).take(1).update(tier = "vip")"#,
            r#"users.where(age >= 28).sort(age desc).take($n).delete()"#,
            r#"users.get("u1").update({ "age": 31 })"#,
            r#"users.get("u1").delete()"#,
            r#"users.get($id).ensure(age >= 0)"#,
            r#"ensure accounts.get("a1").balance >= 0"#,
            "transaction:\n    accounts.get(\"a1\").update({ \"balance\": 40 })\n    ensure accounts.get(\"a1\").balance >= 0",
        ] {
            let parsed = parse_statement(q, &limits).expect(q);
            let formatted = format_statement(&parsed);
            let reparsed = parse_statement(&formatted, &limits).expect(&formatted);
            assert_eq!(parsed, reparsed, "formatter roundtrip mismatch for `{q}`");
        }

        // Ordered mutation without .take(...) must fail with InvalidQuery
        assert_eq!(
            parse_statement(
                r#"users.where(age >= 28).sort(age desc).update({ "a": 1 })"#,
                &limits
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidQuery
        );

        // Multi-record / aggregate ensure assertions rejected with UnsupportedFeature
        for bad in [
            r#"accounts.where(active == true).ensure(balance >= 0)"#,
            r#"ensure accounts.get("a1").balance + accounts.get("a2").balance == 100"#,
            r#"ensure count() > 0"#,
            r#"ensure sum(balance) == 100"#,
        ] {
            assert_eq!(
                parse_statement(bad, &limits).unwrap_err().code,
                ErrorCode::UnsupportedFeature,
                "expected UnsupportedFeature for `{bad}`"
            );
        }
    }

    #[test]
    fn vql14_vl26_029_parser_lexer_fuzz_and_exhaustion() {
        // 1. Byte length exhaustion
        let small_bytes = VqlLimits {
            max_query_bytes: 32,
            ..VqlLimits::default()
        };
        assert_eq!(
            parse_statement(&"users.where(true)".repeat(4), &small_bytes)
                .unwrap_err()
                .code,
            ErrorCode::ResourceLimit
        );

        // 2. Token count exhaustion
        let small_tokens = VqlLimits {
            max_tokens: 8,
            ..VqlLimits::default()
        };
        assert_eq!(
            parse_statement("users.where(a == 1 and b == 2 and c == 3)", &small_tokens)
                .unwrap_err()
                .code,
            ErrorCode::ResourceLimit
        );

        // 3. Extreme depth exhaustion across expressions, objects, arrays, if(), and union()
        let shallow = VqlLimits {
            max_expr_depth: 4,
            ..VqlLimits::default()
        };
        let deep_parens = format!("users.where({}true{})", "(".repeat(20), ")".repeat(20));
        let deep_not = format!("users.where({}true)", "not ".repeat(20));
        let deep_obj = format!("users.insert({}1{})", "{\"a\":".repeat(20), "}".repeat(20));
        let deep_arr = format!(
            "users.insert({{\"a\": {}1{}}})",
            "[".repeat(20),
            "]".repeat(20)
        );
        let deep_if = format!(
            "users.select(x = {}1{})",
            "if(true, ".repeat(20),
            ", 0)".repeat(20)
        );
        let deep_union = format!("users{}{}", ".union(users".repeat(20), ")".repeat(20));
        for q in [
            deep_parens,
            deep_not,
            deep_obj,
            deep_arr,
            deep_if,
            deep_union,
        ] {
            let err = parse_statement(&q, &shallow).unwrap_err();
            assert_eq!(
                err.code,
                ErrorCode::ResourceLimit,
                "expected ResourceLimit for `{q}`, got {err:?}"
            );
        }

        // 4. Adversarial fuzz corpus across both V0_4 and V0_2Legacy (zero panics, bounded errors)
        let corpus = [
            "",
            "\0\0\0",
            "users.where(\"unterminated",
            "users.select(`unterminated``backtick)",
            "users.insert({\"a\": \"\\uDEAD\\x00\"})",
            "users.where(age == 99999999999999999999999999999999999999999)",
            "users....where(true)",
            "users.where(1e99999 > 0)",
            "users.where(🚀 == \"✨\")",
            "transaction:\n    \n\t\r\n",
            "users.limit(1).sort(a desc).where(true)",
        ];
        for raw in corpus {
            for dialect in [VartaqlDialect::V0_4, VartaqlDialect::V0_2Legacy] {
                if let Err(err) = parse_statement_with_dialect(raw, dialect, &VqlLimits::default())
                {
                    assert!(
                        matches!(
                            err.code,
                            ErrorCode::InvalidQuery
                                | ErrorCode::TypeError
                                | ErrorCode::NumericOverflow
                                | ErrorCode::ResourceLimit
                                | ErrorCode::UnsupportedVersion
                                | ErrorCode::UnsupportedFeature
                        ),
                        "unexpected error code for `{raw}`: {err:?}"
                    );
                }
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]
        #[test]
        fn prop_vql14_structured_adversarial_tokens_never_panic(
            s in "[a-z0-9_.()\\[\\]{}\"$`,:=!<>&|/\\\\\\n\\t ]{0,256}"
        ) {
            let _ = parse_statement(&s, &VqlLimits::default());
            let _ = parse_statement_with_dialect(&s, VartaqlDialect::V0_2Legacy, &VqlLimits::default());
        }
    }
}
