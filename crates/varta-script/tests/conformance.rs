use varta_script::{
    parse_bytes, parse_str, CompilerLimits, Decl, DiagnosticCode, EffectKind, Expr, Literal, Stmt,
};

#[test]
fn vst_l01_utf8_crlf_and_spans() {
    let crlf = b"module demo\r\n\r\ndef add(a: Int, b: Int) -> Int:\r\n    return a + b\r\n";
    let lf = b"module demo\n\ndef add(a: Int, b: Int) -> Int:\n    return a + b\n";

    let out_crlf = parse_bytes(crlf, &CompilerLimits::default());
    let out_lf = parse_bytes(lf, &CompilerLimits::default());
    assert!(out_crlf.is_ok(), "diagnostics: {:?}", out_crlf.diagnostics);
    assert!(out_lf.is_ok(), "diagnostics: {:?}", out_lf.diagnostics);
    assert_eq!(out_crlf.module, out_lf.module);

    // Invalid UTF-8
    let bad_utf8 = b"module demo\n\xFF\xFE";
    let out = parse_bytes(bad_utf8, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert_eq!(out.diagnostics[0].code, DiagnosticCode::VS0102);

    // Non-ASCII identifier rejected
    let non_ascii = "module d\u{00e9}mo\n";
    let out = parse_str(non_ascii, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert_eq!(out.diagnostics[0].code, DiagnosticCode::VS0103);

    // Unicode inside string & comment allowed
    let unicode_ok =
        "module demo\n# \u{00e9}comment\ndef greet() -> Text:\n    return \"halo \u{1F600}\"\n";
    let out = parse_str(unicode_ok, &CompilerLimits::default());
    assert!(out.is_ok(), "diagnostics: {:?}", out.diagnostics);
}

#[test]
fn vst_l02_indentation_and_continuation() {
    let valid = "\
module indent_ok

# leading comment
def compute(a: Int,
            b: Int) -> Int:
    let items = [
        a,
        b
    ]
    if a > 0:
        if b > 0:
            return items[0] + items[1]
        else:
            return 0
    return -1
";
    let out = parse_str(valid, &CompilerLimits::default());
    assert!(out.is_ok(), "diagnostics: {:?}", out.diagnostics);

    // Tab outside string rejected
    let with_tab = "module m\ndef f() -> Int:\n\treturn 1\n";
    let out = parse_str(with_tab, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0104));

    // 2-space indent rejected
    let two_space = "module m\ndef f() -> Int:\n  return 1\n";
    let out = parse_str(two_space, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0105));

    // Extra 8-space indent rejected
    let eight_space = "module m\ndef f() -> Int:\n        return 1\n";
    let out = parse_str(eight_space, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0105));

    // Mismatched dedent rejected
    let bad_dedent = "module m\ndef f() -> Int:\n    if True:\n        return 1\n  return 0\n";
    let out = parse_str(bad_dedent, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0105));

    // Unclosed paren rejected
    let unclosed = "module m\ndef f(a: Int -> Int:\n    return a\n";
    let out = parse_str(unclosed, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0109));
}

#[test]
fn vst_l03_literals_and_escapes() {
    let valid = "\
module literals

def test() -> Text:
    let a = 1_000_000
    let b = 12_345.67_89
    let c = \"hello\\n\\r\\t\\\"\\\\\\u{1F600}\"
    let q = \"\"\"
SELECT id, name
FROM users
WHERE id = :id
\"\"\"
    return c
";
    let out = parse_str(valid, &CompilerLimits::default());
    assert!(out.is_ok(), "diagnostics: {:?}", out.diagnostics);

    // Trailing dot decimal rejected
    let bad_dec1 = "module m\ndef f() -> Decimal:\n    return 1.\n";
    assert_eq!(
        parse_str(bad_dec1, &CompilerLimits::default()).diagnostics[0].code,
        DiagnosticCode::VS0108
    );

    // Leading dot decimal rejected
    let bad_dec2 = "module m\ndef f() -> Decimal:\n    return .5\n";
    assert!(!parse_str(bad_dec2, &CompilerLimits::default()).is_ok());

    // Double underscore / trailing underscore rejected
    let bad_int = "module m\ndef f() -> Int:\n    return 1__0\n";
    assert_eq!(
        parse_str(bad_int, &CompilerLimits::default()).diagnostics[0].code,
        DiagnosticCode::VS0108
    );

    // Hex literal rejected
    let bad_hex = "module m\ndef f() -> Int:\n    return 0x10\n";
    assert_eq!(
        parse_str(bad_hex, &CompilerLimits::default()).diagnostics[0].code,
        DiagnosticCode::VS0108
    );

    // Unknown escape rejected
    let bad_esc = "module m\ndef f() -> Text:\n    return \"\\q\"\n";
    assert_eq!(
        parse_str(bad_esc, &CompilerLimits::default()).diagnostics[0].code,
        DiagnosticCode::VS0107
    );

    // Surrogate unicode escape rejected
    let bad_surrogate = "module m\ndef f() -> Text:\n    return \"\\u{D800}\"\n";
    assert_eq!(
        parse_str(bad_surrogate, &CompilerLimits::default()).diagnostics[0].code,
        DiagnosticCode::VS0107
    );

    // Single-quoted string rejected
    let single_quote = "module m\ndef f() -> Text:\n    return 'hi'\n";
    assert_eq!(
        parse_str(single_quote, &CompilerLimits::default()).diagnostics[0].code,
        DiagnosticCode::VS0106
    );
}

#[test]
fn vst_l04_golden_modules_g01_to_g06() {
    let g01 = "\
module arithmetic

def exact() -> Decimal:
    return 0.1 + 0.2

def half_even() -> Decimal:
    return decimal.divide(1.00, 8.00, 2, \"HALF_EVEN\")
";
    let out = parse_str(g01, &CompilerLimits::default());
    assert!(out.is_ok(), "G01 failed: {:?}", out.diagnostics);

    let g02 = "\
module looping

def count(n: Int) -> Int:
    var i = 0
    while i < n limit 3:
        i = i + 1
    return i
";
    let out = parse_str(g02, &CompilerLimits::default());
    assert!(out.is_ok(), "G02 failed: {:?}", out.diagnostics);

    let g04 = "\
module handling

def require_positive(n: Int) -> Int:
    if n <= 0:
        raise error(\"BAD_NUMBER\", \"Invalid number\")
    return n

def checked(n: Int) -> Int:
    try:
        return require_positive(n)
    except UserError as e:
        let msg = e.message
        return 0
";
    let out = parse_str(g04, &CompilerLimits::default());
    assert!(out.is_ok(), "G04 failed: {:?}", out.diagnostics);

    let g05_g06 = "\
module bank.transfers

record Account:
    id: Int
    balance: Decimal

def get_account(account_id: Int) -> Option[Account] read:
    let rows = sql.query[Account](
        \"SELECT id, balance FROM accounts WHERE id = :id\",
        {id: account_id}
    )
    if core.len(rows) == 0:
        return None
    elif core.len(rows) != 1:
        raise error(\"NON_UNIQUE_ACCOUNT\", \"Account is not unique\")
    else:
        pass
    return core.some(rows[0])

procedure transfer(sender: Int, receiver: Int, amount: Decimal) -> Unit write:
    if amount <= 0.00 or sender == receiver:
        raise error(\"BAD_TRANSFER\", \"Invalid transfer\")
    for step in range(0, 2):
        if step == 0:
            continue
        break
    let debited = sql.exec(
        \"UPDATE accounts SET balance = balance - :amount WHERE id = :id AND balance >= :amount\",
        {amount: amount, id: sender}
    )
    if debited != 1:
        raise error(\"DEBIT_REJECTED\", \"Debit rejected\")
    return
";
    let out = parse_str(g05_g06, &CompilerLimits::default());
    assert!(out.is_ok(), "G05/G06 failed: {:?}", out.diagnostics);
    if let Some(module) = out.module {
        let decls = out.arena.decl_slice(module.decls);
        assert_eq!(decls.len(), 3);
        assert!(matches!(
            &out.arena.decls[decls[1].0 as usize],
            Decl::Function {
                effect: EffectKind::Read,
                ..
            }
        ));
        assert!(matches!(
            &out.arena.decls[decls[2].0 as usize],
            Decl::Procedure {
                effect: EffectKind::Write,
                ..
            }
        ));
    }
}

#[test]
fn vst_l04_call_vs_index_disambiguation() {
    let src = "\
module disambig

def f(rows: List[Int], obj: Account) -> Int:
    let a = sql.query[Account](\"SELECT id FROM t\", {})
    let b = obj.items[0]
    let c = core.some(rows)[0]
    return b
";
    let out = parse_str(src, &CompilerLimits::default());
    assert!(out.is_ok(), "diagnostics: {:?}", out.diagnostics);
    if let Some(module) = out.module {
        let decls = out.arena.decl_slice(module.decls);
        if let Decl::Function { body, .. } = &out.arena.decls[decls[0].0 as usize] {
            let stmts = out.arena.stmt_slice(*body);
            assert_eq!(stmts.len(), 4);
            // Statement 0: sql.query[Account](...) -> Expr::Call with type_arg = Some
            if let Stmt::Local { init, .. } = &out.arena.stmts[stmts[0].0 as usize] {
                assert!(matches!(
                    out.arena.exprs[init.0 as usize],
                    Expr::Call {
                        type_arg: Some(_),
                        ..
                    }
                ));
            }
            // Statement 1: obj.items[0] -> Expr::Index over Expr::FieldAccess
            if let Stmt::Local { init, .. } = &out.arena.stmts[stmts[1].0 as usize] {
                assert!(matches!(
                    out.arena.exprs[init.0 as usize],
                    Expr::Index { .. }
                ));
            }
        }
    }
}

#[test]
fn vst_l05_negative_grammar_cases() {
    // Missing limit on while
    let no_limit = "module m\ndef f() -> Int:\n    while True:\n        pass\n    return 0\n";
    let out = parse_str(no_limit, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0115));

    // Chained comparison rejected
    let chained = "module m\ndef f(a: Int, b: Int, c: Int) -> Bool:\n    return a < b < c\n";
    let out = parse_str(chained, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0116));

    // Reserved intrinsic / type name rejected as binding
    let reserved = "module m\ndef f() -> Int:\n    let sql = 1\n    return 0\n";
    let out = parse_str(reserved, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0112));

    // Procedure without read/write rejected
    let proc_no_eff = "module m\nprocedure p() -> Unit:\n    return\n";
    assert!(!parse_str(proc_no_eff, &CompilerLimits::default()).is_ok());

    // Missing return type arrow
    let no_arrow = "module m\ndef f():\n    return\n";
    assert!(!parse_str(no_arrow, &CompilerLimits::default()).is_ok());
}

#[test]
fn vst_l06_vst_s07_bounded_limits() {
    // 1. Source byte cap
    let limits = CompilerLimits {
        max_source_bytes: 32,
        ..CompilerLimits::default()
    };
    let out = parse_str(
        "module too_long_for_small_limit_exceeds_32_bytes\n",
        &limits,
    );
    assert!(!out.is_ok());
    assert_eq!(out.diagnostics[0].code, DiagnosticCode::VS0101);

    // 2. Token cap
    let limits = CompilerLimits {
        max_tokens: 10,
        ..CompilerLimits::default()
    };
    let out = parse_str(
        "module m\ndef f() -> Int:\n    return 1 + 2 + 3 + 4 + 5\n",
        &limits,
    );
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0110));

    // 3. Parse depth cap (no stack overflow!)
    let mut deep = String::from("module m\ndef f() -> Int:\n    return ");
    for _ in 0..150 {
        deep.push('(');
    }
    deep.push('1');
    for _ in 0..150 {
        deep.push(')');
    }
    deep.push('\n');
    let out = parse_str(&deep, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0113));

    // 4. AST node cap
    let limits = CompilerLimits {
        max_ast_nodes: 10,
        ..CompilerLimits::default()
    };
    let out = parse_str(
        "module m\ndef f() -> Int:\n    return 1 + 2 + 3 + 4 + 5 + 6 + 7\n",
        &limits,
    );
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0114));

    // 5. Diagnostic cap (<= 32)
    let mut many_errors = String::from("module m\ndef f() -> Int:\n");
    for _ in 0..50 {
        many_errors.push_str("    let = \n");
    }
    let out = parse_str(&many_errors, &CompilerLimits::default());
    assert!(!out.is_ok());
    assert!(out.diagnostics.len() <= CompilerLimits::default().max_errors);
    assert_eq!(
        out.diagnostics.last().map(|d| d.code),
        Some(DiagnosticCode::VS0199)
    );
}

#[test]
fn ast_literal_variants_smoke() {
    let src = "module m\ndef f() -> Bool:\n    let x = None\n    let y = False\n    return True\n";
    let out = parse_str(src, &CompilerLimits::default());
    assert!(out.is_ok(), "diagnostics: {:?}", out.diagnostics);
    if let Some(module) = out.module {
        let decls = out.arena.decl_slice(module.decls);
        if let Decl::Function { body, .. } = &out.arena.decls[decls[0].0 as usize] {
            let stmts = out.arena.stmt_slice(*body);
            if let Stmt::Local { init, .. } = &out.arena.stmts[stmts[0].0 as usize] {
                assert!(matches!(
                    out.arena.exprs[init.0 as usize],
                    Expr::Literal {
                        value: Literal::None,
                        ..
                    }
                ));
            }
        }
    }
}
