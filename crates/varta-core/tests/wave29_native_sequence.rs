//! Wave 29 native durable sequence SQL/IR/catalog qualification tests.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use varta_catalog::{Catalog, SequenceSpec, SessionSequenceState};
use varta_ir::{statement_effect, IrEffect, IrStatement};
use varta_sql::{parse_sql_to_ir_with_dialect, SqlDialect};
use varta_types::{ErrorCode, Limits};
use varta_vql::VqlLimits;

#[test]
fn wave29_sql_create_drop_and_fail_closed_alter_sequence() {
    let limits = VqlLimits::default();

    let create = parse_sql_to_ir_with_dialect(
        "CREATE SEQUENCE IF NOT EXISTS order_seq START WITH 100 INCREMENT BY -5 MINVALUE 10 MAXVALUE 100 CYCLE;",
        &limits,
        SqlDialect::Oracle19c,
    )
    .unwrap();
    assert_eq!(statement_effect(&create), IrEffect::Catalog);
    assert!(matches!(
        create,
        IrStatement::CreateSequence {
            ref name,
            start: Some(100),
            increment: -5,
            min_value: Some(10),
            max_value: Some(100),
            cycle: true,
            if_not_exists: true,
        } if name == "order_seq"
    ));

    let drop_stmt = parse_sql_to_ir_with_dialect(
        "DROP SEQUENCE IF EXISTS order_seq;",
        &limits,
        SqlDialect::SqlServer,
    )
    .unwrap();
    assert_eq!(statement_effect(&drop_stmt), IrEffect::Catalog);
    assert!(matches!(
        drop_stmt,
        IrStatement::DropSequence {
            ref name,
            if_exists: true,
        } if name == "order_seq"
    ));

    // ALTER SEQUENCE remains explicitly fail-closed (staged separately).
    assert_eq!(
        parse_sql_to_ir_with_dialect(
            "ALTER SEQUENCE order_seq RESTART WITH 1;",
            &limits,
            SqlDialect::Oracle19c,
        )
        .unwrap_err()
        .code,
        ErrorCode::UnsupportedFeature
    );
}

#[test]
fn wave29_catalog_sequence_generation_fencing_and_10k_monotonic() {
    let limits = Limits::default();
    let mut cat = Catalog::new();
    assert!(cat
        .create_sequence(
            SequenceSpec {
                namespace: "ns_alpha".to_string(),
                name: "inv_seq".to_string(),
                owner: "admin".to_string(),
                start: Some(1),
                increment: 1,
                min_value: Some(1),
                max_value: Some(10_000),
                cycle: false,
            },
            false,
            &limits,
        )
        .unwrap());

    let mut sess = SessionSequenceState::default();
    for expected in 1..=10_000i64 {
        let (id, gen, val) = cat.advance_sequence("ns_alpha", "inv_seq").unwrap();
        sess.record_nextval(id, gen, val);
        assert_eq!(val, expected);
        assert_eq!(sess.currval(id, gen, "inv_seq").unwrap(), expected);
    }
    assert_eq!(
        cat.advance_sequence("ns_alpha", "inv_seq")
            .unwrap_err()
            .code,
        ErrorCode::ResourceLimit
    );
}
