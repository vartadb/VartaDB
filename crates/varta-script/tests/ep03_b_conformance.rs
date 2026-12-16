#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use varta_script::{
    compile_str, decode_pir_bytes, encode_pir_bytes, execute_pure, verify_pir_pure,
    verify_pir_structural, BlockId, CancelToken, CompileOptions, CompilerLimits, DiagnosticCode,
    EffectKind, ExceptionRegion, LoopId, PirBlock, PirConst, PirModule, PirOp, PirRoutine, PirTerm,
    RecordId, RoutineId, RuntimeErrorKind, RuntimeLimits, SlotId, TypeTable, UserErrorId, Value,
    PIR_FORMAT_VERSION,
};
use varta_types::{Date, Decimal, Timestamp};

fn compile_ok(src: &str) -> PirModule {
    let out = compile_str(src, &CompileOptions::default());
    assert!(
        out.is_ok(),
        "expected compile success, got diagnostics: {:?}",
        out.diagnostics
    );
    out.pir.expect("pir present")
}

fn compile_err(src: &str, expected: DiagnosticCode) {
    let out = compile_str(src, &CompileOptions::default());
    assert!(
        !out.is_ok(),
        "expected compile error {expected:?}, but succeeded"
    );
    assert!(
        out.diagnostics.iter().any(|d| d.code == expected),
        "expected {expected:?}, got {:?}",
        out.diagnostics
    );
}

#[test]
fn vst_t01_inference_immutability_and_scoping() {
    let src = r#"
module t01

def compute(x: Int) -> Int:
    let a = x + 1
    var b: Int = a * 2
    if b > 10:
        let c = b - 3
        b = c
    else:
        let d = b + 3
        b = d
    return b
"#;
    let pir = compile_ok(src);
    let res = execute_pure(
        &pir,
        "compute",
        vec![Value::Int(5)],
        &RuntimeLimits::default(),
        None,
    )
    .expect("run");
    assert_eq!(res.value, Value::Int(9));

    let res2 = execute_pure(
        &pir,
        "compute",
        vec![Value::Int(2)],
        &RuntimeLimits::default(),
        None,
    )
    .expect("run");
    assert_eq!(res2.value, Value::Int(9));

    // Immutable `let` reassignment rejected
    compile_err(
        "module m\ndef f() -> Int:\n    let x = 1\n    x = 2\n    return x\n",
        DiagnosticCode::VS0205,
    );
    // Parameter reassignment rejected
    compile_err(
        "module m\ndef f(x: Int) -> Int:\n    x = 2\n    return x\n",
        DiagnosticCode::VS0205,
    );
    // Redeclaration / shadowing in same routine rejected
    compile_err(
        "module m\ndef f() -> Int:\n    let x = 1\n    if True:\n        let x = 2\n    return x\n",
        DiagnosticCode::VS0201,
    );
    // Undeclared variable rejected
    compile_err(
        "module m\ndef f() -> Int:\n    return missing\n",
        DiagnosticCode::VS0202,
    );
}

#[test]
fn vst_t02_records_lists_and_indexing_rules() {
    let src = r#"
module t02

record Point:
    x: Int
    y: Int

def sum_points(xs: List[Int]) -> Int:
    let p: Point = {x: xs[0], y: xs[1]}
    let empty: List[Int] = []
    return p.x + p.y + core.len(empty)
"#;
    let pir = compile_ok(src);
    let res = execute_pure(
        &pir,
        "sum_points",
        vec![Value::List(vec![Value::Int(10), Value::Int(20)])],
        &RuntimeLimits::default(),
        None,
    )
    .expect("run");
    assert_eq!(res.value, Value::Int(30));

    // Negative index fails noncatchable at runtime
    let oob = execute_pure(
        &pir,
        "sum_points",
        vec![Value::List(vec![Value::Int(1)])],
        &RuntimeLimits::default(),
        None,
    )
    .unwrap_err();
    assert_eq!(oob.kind, RuntimeErrorKind::IndexOutOfBounds);

    let neg_idx = compile_ok("module m\ndef f(xs: List[Int]) -> Int:\n    return xs[-1]\n");
    let err = execute_pure(
        &neg_idx,
        "f",
        vec![Value::List(vec![Value::Int(1)])],
        &RuntimeLimits::default(),
        None,
    )
    .unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::IndexOutOfBounds);

    // Text indexing disallowed
    compile_err(
        "module m\ndef f(s: Text) -> Text:\n    return s[0]\n",
        DiagnosticCode::VS0207,
    );
    // List equality disallowed
    compile_err(
        "module m\ndef f(a: List[Int], b: List[Int]) -> Bool:\n    return a == b\n",
        DiagnosticCode::VS0207,
    );
    // Record equality disallowed
    compile_err(
        "module m\nrecord R:\n    v: Int\ndef f(a: R, b: R) -> Bool:\n    return a == b\n",
        DiagnosticCode::VS0207,
    );
    // Recursive record cycle rejected
    compile_err(
        "module m\nrecord Node:\n    next: Option[Node]\ndef f() -> Int:\n    return 0\n",
        DiagnosticCode::VS0203,
    );
    // Missing contextual type for [] or record literal
    compile_err(
        "module m\ndef f() -> Int:\n    let a = []\n    return 0\n",
        DiagnosticCode::VS0204,
    );
    compile_err(
        "module m\ndef f() -> Int:\n    let r = {x: 1}\n    return 0\n",
        DiagnosticCode::VS0204,
    );
}

#[test]
fn vst_t03_option_semantics_and_noncatchable_require() {
    let src = r#"
module t03

def wrap_or_default(flag: Bool, v: Int) -> Int:
    let opt: Option[Int] = if_helper(flag, v)
    return core.or_else(opt, 99)

def if_helper(flag: Bool, v: Int) -> Option[Int]:
    if flag:
        return core.some(v)
    return None

def unwrap_one(opt: Option[Int]) -> Int:
    return core.require(opt)

def unwrap_two(opt: Option[Int]) -> Int:
    return core.require(opt, "missing value")

def eq_opt(a: Option[Int], b: Option[Int]) -> Bool:
    return a == b
"#;
    let pir = compile_ok(src);
    assert_eq!(
        execute_pure(
            &pir,
            "wrap_or_default",
            vec![Value::Bool(true), Value::Int(7)],
            &RuntimeLimits::default(),
            None,
        )
        .unwrap()
        .value,
        Value::Int(7)
    );
    assert_eq!(
        execute_pure(
            &pir,
            "wrap_or_default",
            vec![Value::Bool(false), Value::Int(7)],
            &RuntimeLimits::default(),
            None,
        )
        .unwrap()
        .value,
        Value::Int(99)
    );
    assert_eq!(
        execute_pure(
            &pir,
            "eq_opt",
            vec![Value::Option(None), Value::Option(None)],
            &RuntimeLimits::default(),
            None,
        )
        .unwrap()
        .value,
        Value::Bool(true)
    );

    let req1 = execute_pure(
        &pir,
        "unwrap_one",
        vec![Value::Option(None)],
        &RuntimeLimits::default(),
        None,
    )
    .unwrap_err();
    assert!(matches!(req1.kind, RuntimeErrorKind::OptionMissing(_)));
    assert!(!req1.kind.is_catchable());

    let req2 = execute_pure(
        &pir,
        "unwrap_two",
        vec![Value::Option(None)],
        &RuntimeLimits::default(),
        None,
    )
    .unwrap_err();
    assert_eq!(
        req2.kind,
        RuntimeErrorKind::OptionMissing("missing value".to_string())
    );

    // None without contextual Option[T] rejected
    compile_err(
        "module m\ndef f() -> Int:\n    let x = None\n    return 0\n",
        DiagnosticCode::VS0204,
    );
    // Ordering on Option[Int] rejected
    compile_err(
        "module m\ndef f(a: Option[Int], b: Option[Int]) -> Bool:\n    return a < b\n",
        DiagnosticCode::VS0207,
    );
}

#[test]
fn vst_t04_t05_g01_checked_int_and_decimal_semantics() {
    let src = r#"
module arithmetic

def min_int() -> Int:
    return -9223372036854775808

def rem_sign() -> Int:
    return -7 % 3

def overflow_add() -> Int:
    return 9223372036854775807 + 1

def div_min_neg1() -> Int:
    let m = -9223372036854775808
    return m / -1

def div_zero(x: Int) -> Int:
    return 10 / x

def exact() -> Decimal:
    return 0.1 + 0.2

def half_even() -> Decimal:
    return decimal.divide(1.00, 8.00, 2, "HALF_EVEN")

def neg_half_even() -> Decimal:
    return decimal.divide(-1.00, 8.00, 2, "HALF_EVEN")

def neg_half_up() -> Decimal:
    return decimal.divide(-1.00, 8.00, 2, "HALF_UP")

def neg_down() -> Decimal:
    return decimal.divide(-1.00, 8.00, 2, "DOWN")

def from_i(x: Int) -> Decimal:
    return decimal.from_int(x)
"#;
    let pir = compile_ok(src);
    let lim = RuntimeLimits::default();

    assert_eq!(
        execute_pure(&pir, "min_int", vec![], &lim, None)
            .unwrap()
            .value,
        Value::Int(i64::MIN)
    );
    assert_eq!(
        execute_pure(&pir, "rem_sign", vec![], &lim, None)
            .unwrap()
            .value,
        Value::Int(-1)
    );
    assert_eq!(
        execute_pure(&pir, "overflow_add", vec![], &lim, None)
            .unwrap_err()
            .kind,
        RuntimeErrorKind::ArithmeticOverflow
    );
    assert_eq!(
        execute_pure(&pir, "div_min_neg1", vec![], &lim, None)
            .unwrap_err()
            .kind,
        RuntimeErrorKind::ArithmeticOverflow
    );
    assert_eq!(
        execute_pure(&pir, "div_zero", vec![Value::Int(0)], &lim, None)
            .unwrap_err()
            .kind,
        RuntimeErrorKind::DivisionByZero
    );

    assert_eq!(
        execute_pure(&pir, "exact", vec![], &lim, None)
            .unwrap()
            .value,
        Value::Decimal(Decimal::parse("0.3").unwrap())
    );
    assert_eq!(
        execute_pure(&pir, "half_even", vec![], &lim, None)
            .unwrap()
            .value,
        Value::Decimal(Decimal::parse("0.12").unwrap())
    );
    assert_eq!(
        execute_pure(&pir, "neg_half_even", vec![], &lim, None)
            .unwrap()
            .value,
        Value::Decimal(Decimal::parse("-0.12").unwrap())
    );
    assert_eq!(
        execute_pure(&pir, "neg_half_up", vec![], &lim, None)
            .unwrap()
            .value,
        Value::Decimal(Decimal::parse("-0.13").unwrap())
    );
    assert_eq!(
        execute_pure(&pir, "neg_down", vec![], &lim, None)
            .unwrap()
            .value,
        Value::Decimal(Decimal::parse("-0.12").unwrap())
    );
    assert_eq!(
        execute_pure(&pir, "from_i", vec![Value::Int(42)], &lim, None)
            .unwrap()
            .value,
        Value::Decimal(Decimal::parse("42").unwrap())
    );

    // Decimal `/` prohibited
    compile_err(
        "module m\ndef f(a: Decimal, b: Decimal) -> Decimal:\n    return a / b\n",
        DiagnosticCode::VS0207,
    );
}

#[test]
fn vst_t06_t07_short_circuit_unicode_len_and_host_types() {
    let src = r#"
module types_and_expr

def short_circuit(x: Int) -> Bool:
    return x != 0 and (10 / x) > 1

def unicode_len(s: Text) -> Int:
    return core.len(s)

def echo_date(d: Date, ts: Timestamp, b: Bytes) -> Bool:
    let d2 = d
    let ts2 = ts
    let b2 = b
    return d == d2 and ts == ts2 and b == b2
"#;
    let pir = compile_ok(src);
    let lim = RuntimeLimits::default();
    assert_eq!(
        execute_pure(&pir, "short_circuit", vec![Value::Int(0)], &lim, None)
            .unwrap()
            .value,
        Value::Bool(false)
    );
    assert_eq!(
        execute_pure(
            &pir,
            "unicode_len",
            vec![Value::Text("aé🚀".to_string())],
            &lim,
            None,
        )
        .unwrap()
        .value,
        Value::Int(3)
    );
    assert_eq!(
        execute_pure(
            &pir,
            "echo_date",
            vec![
                Value::Date(Date::parse_iso("2026-12-16").unwrap()),
                Value::Timestamp(Timestamp::from_nanos(1_700_000_000_000_000_000)),
                Value::Bytes(vec![1, 2, 3]),
            ],
            &lim,
            None,
        )
        .unwrap()
        .value,
        Value::Bool(true)
    );
}

#[test]
fn vst_c01_c02_g02_control_flow_and_bounded_loops() {
    let src = r#"
module looping

def count(n: Int) -> Int:
    var i = 0
    while i < n limit 3:
        i = i + 1
    return i

def sum_range(start: Int, stop: Int) -> Int:
    var acc = 0
    for x in range(start, stop):
        if x == 3:
            continue
        if x == 6:
            break
        acc = acc + x
    return acc

def unit_proc() -> Unit:
    let x = 1
    if x == 1:
        return
    pass
"#;
    let pir = compile_ok(src);
    let lim = RuntimeLimits::default();

    assert_eq!(
        execute_pure(&pir, "count", vec![Value::Int(0)], &lim, None)
            .unwrap()
            .value,
        Value::Int(0)
    );
    assert_eq!(
        execute_pure(&pir, "count", vec![Value::Int(3)], &lim, None)
            .unwrap()
            .value,
        Value::Int(3)
    );
    assert_eq!(
        execute_pure(&pir, "count", vec![Value::Int(4)], &lim, None)
            .unwrap_err()
            .kind,
        RuntimeErrorKind::LoopLimitExceeded
    );
    // range(1, 10) skips 3, breaks at 6 => 1 + 2 + 4 + 5 = 12
    assert_eq!(
        execute_pure(
            &pir,
            "sum_range",
            vec![Value::Int(1), Value::Int(10)],
            &lim,
            None,
        )
        .unwrap()
        .value,
        Value::Int(12)
    );
    assert_eq!(
        execute_pure(&pir, "unit_proc", vec![], &lim, None)
            .unwrap()
            .value,
        Value::Unit
    );

    // Missing return on all paths
    compile_err(
        "module m\ndef f(x: Bool) -> Int:\n    if x:\n        return 1\n",
        DiagnosticCode::VS0305,
    );
    // break outside loop
    compile_err(
        "module m\ndef f() -> Unit:\n    break\n",
        DiagnosticCode::VS0306,
    );
}

#[test]
fn vst_c03_shared_fuel_memory_depth_and_cancellation() {
    let src = r#"
module budgets

def inner(n: Int) -> Int:
    var s = 0
    for i in range(0, n):
        s = s + i
    return s

def outer(n: Int) -> Int:
    var total = 0
    var i = 0
    while i < n limit 100:
        total = total + inner(10)
        i = i + 1
    return total
"#;
    let pir = compile_ok(src);
    let low_fuel = RuntimeLimits {
        max_fuel: 40,
        ..RuntimeLimits::default()
    };
    assert_eq!(
        execute_pure(&pir, "outer", vec![Value::Int(10)], &low_fuel, None)
            .unwrap_err()
            .kind,
        RuntimeErrorKind::FuelExhausted
    );

    let low_depth = RuntimeLimits {
        max_call_depth: 1,
        ..RuntimeLimits::default()
    };
    assert_eq!(
        execute_pure(&pir, "outer", vec![Value::Int(1)], &low_depth, None)
            .unwrap_err()
            .kind,
        RuntimeErrorKind::CallDepthExceeded
    );

    let low_mem = RuntimeLimits {
        max_memory_bytes: 64,
        ..RuntimeLimits::default()
    };
    assert_eq!(
        execute_pure(&pir, "outer", vec![Value::Int(1)], &low_mem, None)
            .unwrap_err()
            .kind,
        RuntimeErrorKind::MemoryLimitExceeded
    );

    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        execute_pure(
            &pir,
            "outer",
            vec![Value::Int(1)],
            &RuntimeLimits::default(),
            Some(&cancel),
        )
        .unwrap_err()
        .kind,
        RuntimeErrorKind::Cancelled
    );

    let zero_deadline = RuntimeLimits {
        max_deadline_ms: 0,
        ..RuntimeLimits::default()
    };
    std::thread::sleep(Duration::from_millis(2));
    assert_eq!(
        execute_pure(&pir, "outer", vec![Value::Int(1)], &zero_deadline, None)
            .unwrap_err()
            .kind,
        RuntimeErrorKind::DeadlineExceeded
    );
}

#[test]
fn vst_c04_c05_g03_recursion_and_effect_lattice() {
    // Direct recursion rejected
    compile_err(
        "module m\ndef rec(n: Int) -> Int:\n    return rec(n - 1)\n",
        DiagnosticCode::VS0302,
    );
    // Mutual recursion rejected
    compile_err(
        "module m\ndef a(n: Int) -> Int:\n    return b(n)\ndef b(n: Int) -> Int:\n    return a(n)\n",
        DiagnosticCode::VS0302,
    );
    // G03: PURE calling WRITE procedure rejected with VS0301
    compile_err(
        r#"
module violation

procedure change() -> Int write:
    return sql.exec("DELETE FROM accounts WHERE id = :id", {id: 1})

def bad() -> Int:
    return change()
"#,
        DiagnosticCode::VS0301,
    );
    // READ/WRITE routine rejected in EP03-B pure runtime
    compile_err(
        "module m\ndef r() -> Int read:\n    return 1\n",
        DiagnosticCode::VS0304,
    );
}

#[test]
fn vst_c06_g04_pure_user_error_and_noncatchable_unwind() {
    let src = r#"
module handling

def require_positive(n: Int) -> Int:
    if n <= 0:
        raise error("BAD_NUMBER", "Invalid number")
    return n

def checked(n: Int) -> Int:
    try:
        return require_positive(n)
    except UserError as e:
        if e.code == "BAD_NUMBER":
            return 0
        return -1

def try_overflow(x: Int) -> Int:
    try:
        return 10 / x
    except UserError as e:
        return -1
"#;
    let pir = compile_ok(src);
    let lim = RuntimeLimits::default();

    assert_eq!(
        execute_pure(&pir, "checked", vec![Value::Int(-1)], &lim, None)
            .unwrap()
            .value,
        Value::Int(0)
    );
    assert_eq!(
        execute_pure(&pir, "checked", vec![Value::Int(4)], &lim, None)
            .unwrap()
            .value,
        Value::Int(4)
    );
    // Noncatchable division by zero bypasses `except UserError`
    assert_eq!(
        execute_pure(&pir, "try_overflow", vec![Value::Int(0)], &lim, None)
            .unwrap_err()
            .kind,
        RuntimeErrorKind::DivisionByZero
    );

    // Invalid error code
    compile_err(
        "module m\ndef f() -> Int:\n    raise error(\"BAD-CODE!\", \"msg\")\n",
        DiagnosticCode::VS0210,
    );
    // try/except in non-PURE routine
    compile_err(
        "module m\ndef f() -> Int read:\n    try:\n        return 1\n    except UserError as e:\n        return 0\n",
        DiagnosticCode::VS0303,
    );
}

#[test]
fn vst_c07_pir_verifier_and_binary_codec_negative_cases() {
    let valid = compile_ok("module m\ndef id(x: Int) -> Int:\n    return x\n");
    let encoded = encode_pir_bytes(&valid);
    let decoded = decode_pir_bytes(&encoded, &CompilerLimits::default()).expect("decode");
    verify_pir_pure(&decoded, &CompilerLimits::default()).expect("verify");

    // Truncated PIR rejected fail-closed
    assert!(decode_pir_bytes(&encoded[..encoded.len() / 2], &CompilerLimits::default()).is_err());

    // Malformed PIR: cycle without LoopTick / FuelCheck
    let bad_cycle = PirModule {
        version: PIR_FORMAT_VERSION,
        module_name: "bad".into(),
        types: TypeTable::new(),
        consts: vec![PirConst::Bool(true)],
        user_errors: vec![],
        routines: vec![PirRoutine {
            name: "spin".into(),
            param_count: 0,
            return_type: TypeTable::UNIT,
            declared_effect: EffectKind::Pure,
            inferred_effect: EffectKind::Pure,
            slots: vec![],
            blocks: vec![PirBlock {
                ops: vec![],
                term: PirTerm::Jump(BlockId(0)),
            }],
            exception_regions: vec![],
        }],
    };
    assert_eq!(
        verify_pir_pure(&bad_cycle, &CompilerLimits::default())
            .unwrap_err()
            .code,
        DiagnosticCode::VS0406
    );

    // Malformed PIR: uninitialized slot read
    let uninit = PirModule {
        version: PIR_FORMAT_VERSION,
        module_name: "bad".into(),
        types: TypeTable::new(),
        consts: vec![],
        user_errors: vec![],
        routines: vec![PirRoutine {
            name: "f".into(),
            param_count: 0,
            return_type: TypeTable::INT,
            declared_effect: EffectKind::Pure,
            inferred_effect: EffectKind::Pure,
            slots: vec![TypeTable::INT],
            blocks: vec![PirBlock {
                ops: vec![],
                term: PirTerm::Return(Some(SlotId(0))),
            }],
            exception_regions: vec![],
        }],
    };
    assert_eq!(
        verify_pir_pure(&uninit, &CompilerLimits::default())
            .unwrap_err()
            .code,
        DiagnosticCode::VS0404
    );

    // Malformed PIR: Query op rejected by pure verifier
    let query_pir = PirModule {
        version: PIR_FORMAT_VERSION,
        module_name: "bad".into(),
        types: TypeTable::new(),
        consts: vec![],
        user_errors: vec![],
        routines: vec![PirRoutine {
            name: "q".into(),
            param_count: 0,
            return_type: TypeTable::INT,
            declared_effect: EffectKind::Pure,
            inferred_effect: EffectKind::Pure,
            slots: vec![TypeTable::INT],
            blocks: vec![PirBlock {
                ops: vec![PirOp::Query {
                    dst: SlotId(0),
                    query_id: 0,
                    bindings: vec![],
                }],
                term: PirTerm::Return(Some(SlotId(0))),
            }],
            exception_regions: vec![],
        }],
    };
    assert_eq!(
        verify_pir_pure(&query_pir, &CompilerLimits::default())
            .unwrap_err()
            .code,
        DiagnosticCode::VS0407
    );
    // Structural verifier allows Query if not pure-only
    assert!(verify_pir_structural(&query_pir, &CompilerLimits::default()).is_ok());

    // Malformed PIR: unused warnings check for PirOp variants
    let _ = (
        LoopId(0),
        RecordId(0),
        RoutineId(0),
        UserErrorId(0),
        ExceptionRegion {
            try_blocks: vec![],
            handler_block: BlockId(0),
            err_slot: SlotId(0),
        },
    );
}

#[test]
fn vst_s05_sandbox_prohibits_ambient_host_access() {
    compile_err(
        "module m\ndef f() -> Int:\n    return os.getenv(\"HOME\")\n",
        DiagnosticCode::VS0202,
    );
    compile_err(
        "module m\ndef f() -> Int:\n    return clock.now()\n",
        DiagnosticCode::VS0202,
    );
}
