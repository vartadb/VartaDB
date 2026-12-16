use proptest::prelude::*;
use varta_script::{parse_bytes, parse_str, CompilerLimits};

fn valid_ident() -> impl Strategy<Value = String> {
    (
        prop::char::range('a', 'z'),
        prop::collection::vec(prop::char::range('a', 'z'), 1..8),
    )
        .prop_map(|(first, rest)| {
            let mut s = String::with_capacity(3 + rest.len());
            s.push_str("v_");
            s.push(first);
            for ch in rest {
                s.push(ch);
            }
            s
        })
}

fn valid_expr() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        Just("0".to_owned()),
        Just("42".to_owned()),
        Just("1_000".to_owned()),
        Just("0.10".to_owned()),
        Just("True".to_owned()),
        Just("False".to_owned()),
        Just("None".to_owned()),
        Just("\"ok\"".to_owned()),
        valid_ident(),
    ];
    leaf.prop_recursive(3, 16, 3, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("({a} + {b})")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("({a} == {b})")),
            inner.clone().prop_map(|a| format!("(not {a})")),
            inner.prop_map(|a| format!("[{a}]")),
        ]
    })
}

fn valid_module_strategy() -> impl Strategy<Value = String> {
    (valid_ident(), valid_ident(), valid_expr()).prop_map(|(mod_name, fn_name, expr)| {
        format!(
            "module p_{mod_name}\n\ndef f_{fn_name}(x: Int) -> Int:\n    let v = {expr}\n    return x\n"
        )
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    #[test]
    fn prop_arbitrary_bytes_never_panic_and_respect_caps(data in prop::collection::vec(any::<u8>(), 0..2048)) {
        let limits = CompilerLimits::default();
        let out = parse_bytes(&data, &limits);
        prop_assert!(out.diagnostics.len() <= limits.max_errors);
        prop_assert!(out.arena.node_count() <= limits.max_ast_nodes);
        for d in &out.diagnostics {
            prop_assert!(d.span.start <= d.span.end);
            prop_assert!(d.span.line >= 1);
            prop_assert!(d.span.col >= 1);
        }
    }

    #[test]
    fn prop_valid_modules_parse_deterministically_and_crlf_invariant(src in valid_module_strategy()) {
        let limits = CompilerLimits::default();
        let out1 = parse_str(&src, &limits);
        let out2 = parse_str(&src, &limits);
        prop_assert!(out1.is_ok(), "diagnostics: {:?}", out1.diagnostics);
        prop_assert_eq!(&out1.module, &out2.module);

        let crlf = src.replace('\n', "\r\n");
        let out_crlf = parse_str(&crlf, &limits);
        prop_assert!(out_crlf.is_ok(), "crlf diagnostics: {:?}", out_crlf.diagnostics);
        prop_assert_eq!(out1.module, out_crlf.module);
    }
}
