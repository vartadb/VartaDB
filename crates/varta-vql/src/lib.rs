//! VQL tokenizer, parser, AST, and structural validation.

#![forbid(unsafe_code)]

pub mod ast;
pub mod lexer;
pub mod parser;

pub use ast::{
    AggFunc, AggSpec, Comparator, Expr, JoinSpec, PipelineStage, ProjectionItem, QueryStmt,
    SortSpec, Statement, ValueExpr,
};
pub use lexer::{tokenize, Span, Token, TokenKind, VqlLimits};
pub use parser::{parse_script, parse_statement};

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
    fn parses_p2_group_by_agg_join_union_and_rejects_p3_methods() {
        let limits = VqlLimits::default();
        assert!(parse_statement(
            "orders.where(status == \"paid\").group_by(customer_id).agg(total = sum(amount)).sort(total desc)",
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

    proptest! {
        #[test]
        fn prop_parser_never_panics_on_arbitrary_input(s in ".*") {
            let _ = parse_statement(&s, &VqlLimits::default());
        }
    }
}
