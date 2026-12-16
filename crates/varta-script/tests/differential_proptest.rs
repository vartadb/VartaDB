use std::collections::HashMap;

use proptest::prelude::*;
use varta_script::{
    compile_str, execute_pure, parse_str, AstArena, AstModule, BinOp, CompileOptions,
    CompilerLimits, Decl, Expr, ExprId, Literal, RuntimeErrorKind, RuntimeLimits, Stmt, UnaryOp,
    Value,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum RefErr {
    UserError(String),
    ArithmeticOverflow,
    DivisionByZero,
    LoopLimit,
    Other,
}

enum Control {
    Next,
    Return(Value),
    Break,
    Continue,
}

/// Independent AST-level reference evaluator (`VST-C08`, no PIR).
fn eval_ast_ref(
    module: &AstModule,
    arena: &AstArena,
    routine_name: &str,
    args: &[Value],
    loop_cap: u64,
) -> Result<Value, RefErr> {
    let decl_ids = &arena.decl_lists[module.decls.as_range()];
    let mut routines = HashMap::new();
    for &did in decl_ids {
        if let Decl::Function {
            name, params, body, ..
        } = &arena.decls[did.0 as usize]
        {
            routines.insert(name.name.clone(), (*params, *body));
        }
    }
    let (params_range, body_range) = routines[routine_name];
    let mut env = HashMap::new();
    for (p, v) in arena.params[params_range.as_range()]
        .iter()
        .zip(args.iter())
    {
        env.insert(p.name.name.clone(), v.clone());
    }
    match eval_stmts(
        &arena.stmt_lists[body_range.as_range()],
        arena,
        &routines,
        &mut env,
        loop_cap,
    )? {
        Control::Return(v) => Ok(v),
        Control::Next => Ok(Value::Unit),
        Control::Break | Control::Continue => Err(RefErr::Other),
    }
}

fn eval_stmts(
    stmts: &[varta_script::StmtId],
    arena: &AstArena,
    routines: &HashMap<String, (varta_script::IdRange, varta_script::IdRange)>,
    env: &mut HashMap<String, Value>,
    loop_cap: u64,
) -> Result<Control, RefErr> {
    for &sid in stmts {
        match &arena.stmts[sid.0 as usize] {
            Stmt::Pass { .. } => {}
            Stmt::Local { name, init, .. } => {
                let v = eval_expr(*init, arena, routines, env, loop_cap)?;
                env.insert(name.name.clone(), v);
            }
            Stmt::Assign { target, value, .. } => {
                let v = eval_expr(*value, arena, routines, env, loop_cap)?;
                env.insert(target.name.clone(), v);
            }
            Stmt::Return { value, .. } => {
                let v = match value {
                    Some(e) => eval_expr(*e, arena, routines, env, loop_cap)?,
                    None => Value::Unit,
                };
                return Ok(Control::Return(v));
            }
            Stmt::RaiseError { code, .. } => return Err(RefErr::UserError(code.clone())),
            Stmt::Break { .. } => return Ok(Control::Break),
            Stmt::Continue { .. } => return Ok(Control::Continue),
            Stmt::CallStmt { expr, .. } => {
                let _ = eval_expr(*expr, arena, routines, env, loop_cap)?;
            }
            Stmt::If {
                cond,
                then_body,
                elifs,
                else_body,
                ..
            } => {
                let Value::Bool(b) = eval_expr(*cond, arena, routines, env, loop_cap)? else {
                    return Err(RefErr::Other);
                };
                if b {
                    match eval_stmts(
                        &arena.stmt_lists[then_body.as_range()],
                        arena,
                        routines,
                        env,
                        loop_cap,
                    )? {
                        Control::Next => {}
                        other => return Ok(other),
                    }
                } else {
                    let mut matched = false;
                    for eb in &arena.elifs[elifs.as_range()] {
                        let Value::Bool(eb_val) =
                            eval_expr(eb.cond, arena, routines, env, loop_cap)?
                        else {
                            return Err(RefErr::Other);
                        };
                        if eb_val {
                            matched = true;
                            match eval_stmts(
                                &arena.stmt_lists[eb.body.as_range()],
                                arena,
                                routines,
                                env,
                                loop_cap,
                            )? {
                                Control::Next => {}
                                other => return Ok(other),
                            }
                            break;
                        }
                    }
                    if !matched {
                        if let Some(eb) = else_body {
                            match eval_stmts(
                                &arena.stmt_lists[eb.as_range()],
                                arena,
                                routines,
                                env,
                                loop_cap,
                            )? {
                                Control::Next => {}
                                other => return Ok(other),
                            }
                        }
                    }
                }
            }
            Stmt::While {
                cond, limit, body, ..
            } => {
                let lim: u64 = limit.parse().unwrap_or(0).min(loop_cap);
                let mut count = 0u64;
                loop {
                    let Value::Bool(b) = eval_expr(*cond, arena, routines, env, loop_cap)? else {
                        return Err(RefErr::Other);
                    };
                    if !b {
                        break;
                    }
                    count += 1;
                    if count > lim {
                        return Err(RefErr::LoopLimit);
                    }
                    match eval_stmts(
                        &arena.stmt_lists[body.as_range()],
                        arena,
                        routines,
                        env,
                        loop_cap,
                    )? {
                        Control::Next | Control::Continue => continue,
                        Control::Break => break,
                        Control::Return(v) => return Ok(Control::Return(v)),
                    }
                }
            }
            Stmt::Try {
                try_body,
                binding,
                except_body,
                ..
            } => {
                match eval_stmts(
                    &arena.stmt_lists[try_body.as_range()],
                    arena,
                    routines,
                    env,
                    loop_cap,
                ) {
                    Ok(Control::Next) => {}
                    Ok(other) => return Ok(other),
                    Err(RefErr::UserError(code)) => {
                        env.insert(
                            binding.name.clone(),
                            Value::Error {
                                code,
                                message: String::new(),
                            },
                        );
                        match eval_stmts(
                            &arena.stmt_lists[except_body.as_range()],
                            arena,
                            routines,
                            env,
                            loop_cap,
                        )? {
                            Control::Next => {}
                            other => return Ok(other),
                        }
                    }
                    Err(noncatchable) => return Err(noncatchable),
                }
            }
            Stmt::For { .. } => return Err(RefErr::Other),
        }
    }
    Ok(Control::Next)
}

fn eval_expr(
    eid: ExprId,
    arena: &AstArena,
    routines: &HashMap<String, (varta_script::IdRange, varta_script::IdRange)>,
    env: &mut HashMap<String, Value>,
    loop_cap: u64,
) -> Result<Value, RefErr> {
    match &arena.exprs[eid.0 as usize] {
        Expr::Literal { value, .. } => match value {
            Literal::Bool(b) => Ok(Value::Bool(*b)),
            Literal::Integer(s) => Ok(Value::Int(s.parse().map_err(|_| RefErr::Other)?)),
            _ => Err(RefErr::Other),
        },
        Expr::Ident { ident } => env.get(&ident.name).cloned().ok_or(RefErr::Other),
        Expr::Unary { op, operand, .. } => {
            let v = eval_expr(*operand, arena, routines, env, loop_cap)?;
            match (op, v) {
                (UnaryOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
                (UnaryOp::Neg, Value::Int(i)) => i
                    .checked_neg()
                    .map(Value::Int)
                    .ok_or(RefErr::ArithmeticOverflow),
                _ => Err(RefErr::Other),
            }
        }
        Expr::Binary { op, lhs, rhs, .. } => {
            if *op == BinOp::And {
                let Value::Bool(lb) = eval_expr(*lhs, arena, routines, env, loop_cap)? else {
                    return Err(RefErr::Other);
                };
                if !lb {
                    return Ok(Value::Bool(false));
                }
                return eval_expr(*rhs, arena, routines, env, loop_cap);
            }
            if *op == BinOp::Or {
                let Value::Bool(lb) = eval_expr(*lhs, arena, routines, env, loop_cap)? else {
                    return Err(RefErr::Other);
                };
                if lb {
                    return Ok(Value::Bool(true));
                }
                return eval_expr(*rhs, arena, routines, env, loop_cap);
            }
            let l = eval_expr(*lhs, arena, routines, env, loop_cap)?;
            let r = eval_expr(*rhs, arena, routines, env, loop_cap)?;
            match (l, r) {
                (Value::Int(a), Value::Int(b)) => match op {
                    BinOp::Add => a
                        .checked_add(b)
                        .map(Value::Int)
                        .ok_or(RefErr::ArithmeticOverflow),
                    BinOp::Sub => a
                        .checked_sub(b)
                        .map(Value::Int)
                        .ok_or(RefErr::ArithmeticOverflow),
                    BinOp::Mul => a
                        .checked_mul(b)
                        .map(Value::Int)
                        .ok_or(RefErr::ArithmeticOverflow),
                    BinOp::Div => {
                        if b == 0 {
                            Err(RefErr::DivisionByZero)
                        } else {
                            a.checked_div(b)
                                .map(Value::Int)
                                .ok_or(RefErr::ArithmeticOverflow)
                        }
                    }
                    BinOp::Mod => {
                        if b == 0 {
                            Err(RefErr::DivisionByZero)
                        } else {
                            a.checked_rem(b)
                                .map(Value::Int)
                                .ok_or(RefErr::ArithmeticOverflow)
                        }
                    }
                    BinOp::Eq => Ok(Value::Bool(a == b)),
                    BinOp::NotEq => Ok(Value::Bool(a != b)),
                    BinOp::Lt => Ok(Value::Bool(a < b)),
                    BinOp::LtEq => Ok(Value::Bool(a <= b)),
                    BinOp::Gt => Ok(Value::Bool(a > b)),
                    BinOp::GtEq => Ok(Value::Bool(a >= b)),
                    _ => Err(RefErr::Other),
                },
                (Value::Bool(a), Value::Bool(b)) => match op {
                    BinOp::Eq => Ok(Value::Bool(a == b)),
                    BinOp::NotEq => Ok(Value::Bool(a != b)),
                    _ => Err(RefErr::Other),
                },
                _ => Err(RefErr::Other),
            }
        }
        Expr::Call { callee, args, .. } => {
            let seg = &arena.idents[callee.segments.start as usize].name;
            let arg_ids = &arena.expr_lists[args.as_range()];
            let mut arg_vals = Vec::with_capacity(arg_ids.len());
            for &aid in arg_ids {
                arg_vals.push(eval_expr(aid, arena, routines, env, loop_cap)?);
            }
            let (params_range, body_range) = routines[seg];
            let mut sub_env = HashMap::new();
            for (p, v) in arena.params[params_range.as_range()]
                .iter()
                .zip(arg_vals.iter())
            {
                sub_env.insert(p.name.name.clone(), v.clone());
            }
            match eval_stmts(
                &arena.stmt_lists[body_range.as_range()],
                arena,
                routines,
                &mut sub_env,
                loop_cap,
            )? {
                Control::Return(v) => Ok(v),
                Control::Next => Ok(Value::Unit),
                _ => Err(RefErr::Other),
            }
        }
        _ => Err(RefErr::Other),
    }
}

fn map_vm_err(e: RuntimeErrorKind) -> RefErr {
    match e {
        RuntimeErrorKind::UserError { code, .. } => RefErr::UserError(code),
        RuntimeErrorKind::ArithmeticOverflow => RefErr::ArithmeticOverflow,
        RuntimeErrorKind::DivisionByZero => RefErr::DivisionByZero,
        RuntimeErrorKind::LoopLimitExceeded => RefErr::LoopLimit,
        _ => RefErr::Other,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    #[test]
    fn vst_c08_differential_ref_vs_unopt_and_opt_pir(
        a in -50i64..=50i64,
        b in -10i64..=10i64,
        limit_n in 0i64..=12i64,
        flag in any::<bool>(),
    ) {
        let src = r#"
module diff

def helper(x: Int, y: Int) -> Int:
    if y == 0:
        raise error("ZERO", "zero")
    return (x * 3 + 7) / y

def entry(a: Int, b: Int, n: Int, flag: Bool) -> Int:
    var acc = 0
    var i = 0
    while i < n limit 8:
        if flag and (a != 0 and (100 / a) > 1):
            acc = acc + i
        else:
            acc = acc - i
        i = i + 1
    try:
        let h = helper(a, b)
        return acc + h
    except UserError as e:
        return acc
"#;

        let parsed = parse_str(src, &CompilerLimits::default());
        prop_assert!(parsed.is_ok());
        let Some(ast) = parsed.module.as_ref() else {
            return Err(TestCaseError::fail("missing ast module"));
        };

        let args = vec![
            Value::Int(a),
            Value::Int(b),
            Value::Int(limit_n),
            Value::Bool(flag),
        ];

        let ref_res = eval_ast_ref(ast, &parsed.arena, "entry", &args, 10_000);

        let Some(pir_unopt) = compile_str(
            src,
            &CompileOptions {
                optimize: false,
                ..CompileOptions::default()
            },
        )
        .pir else {
            return Err(TestCaseError::fail("unopt compile failed"));
        };
        let vm_unopt = execute_pure(&pir_unopt, "entry", args.clone(), &RuntimeLimits::default(), None)
            .map(|o| o.value)
            .map_err(|e| map_vm_err(e.kind));

        let Some(pir_opt) = compile_str(
            src,
            &CompileOptions {
                optimize: true,
                ..CompileOptions::default()
            },
        )
        .pir else {
            return Err(TestCaseError::fail("opt compile failed"));
        };
        let vm_opt = execute_pure(&pir_opt, "entry", args, &RuntimeLimits::default(), None)
            .map(|o| o.value)
            .map_err(|e| map_vm_err(e.kind));

        prop_assert_eq!(&vm_unopt, &ref_res);
        prop_assert_eq!(&vm_opt, &ref_res);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    #[test]
    fn vst_c08_generative_2048_pure_runtime_no_panics(
        x in -100_000i64..=100_000i64,
        y in -50i64..=50i64,
        n in 0i64..=30i64,
        mode_idx in 0usize..3usize,
        text_len in 0usize..20usize,
    ) {
        let modes = ["HALF_EVEN", "HALF_UP", "DOWN"];
        let mode = modes[mode_idx];
        let src = format!(
            r#"
module gen2048

record Pair:
    a: Int
    b: Decimal

def calc(x: Int, y: Int, n: Int, s: Text) -> Pair:
    var total = 0
    for i in range(0, n):
        total = total + i
    let d1 = decimal.from_int(x)
    let d2 = decimal.from_int(y)
    var q = 0.00
    if y != 0:
        q = decimal.divide(d1, d2, 2, "{mode}")
    return {{a: total + core.len(s), b: q}}
"#
        );
        let compiled = compile_str(&src, &CompileOptions::default());
        prop_assert!(compiled.is_ok());
        let Some(pir) = compiled.pir else {
            return Err(TestCaseError::fail("missing pir"));
        };
        let args = vec![
            Value::Int(x),
            Value::Int(y),
            Value::Int(n),
            Value::Text("é".repeat(text_len)),
        ];
        let res = execute_pure(&pir, "calc", args, &RuntimeLimits::default(), None);
        prop_assert!(res.is_ok(), "unexpected error: {:?}", res);
    }
}
