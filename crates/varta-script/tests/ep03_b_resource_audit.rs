#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use varta_script::{
    compile_str, decode_pir_bytes, execute_pure, verify_pir_pure, verify_pir_structural, BlockId,
    CancelToken, CompileOptions, CompilerLimits, DiagnosticCode, EffectKind, PirBlock, PirModule,
    PirOp, PirRoutine, PirTerm, RuntimeErrorKind, RuntimeLimits, SlotId, TypeTable, Value,
    PIR_FORMAT_VERSION,
};

fn compile_ok(src: &str) -> PirModule {
    let out = compile_str(src, &CompileOptions::default());
    assert!(
        out.is_ok(),
        "unexpected compile error: {:?}",
        out.diagnostics
    );
    out.pir.unwrap()
}

#[test]
fn audit_01_oversized_strings_rejected_before_materialization() {
    let pir = compile_ok(
        r#"
module audit_str
def grow(s: Text) -> Text:
    var acc = s
    var i = 0
    while i < 20 limit 25:
        acc = acc + acc
        i = i + 1
    return acc
"#,
    );
    let seed = Value::Text("A".repeat(1024));
    let lim = RuntimeLimits {
        max_string_bytes: 16 * 1024,
        ..RuntimeLimits::default()
    };
    let err = execute_pure(&pir, "grow", vec![seed], &lim, None).unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::StringLimitExceeded);
}

#[test]
fn audit_02_oversized_containers_range_and_list_rejected() {
    let pir = compile_ok(
        r#"
module audit_list
def make_range(n: Int) -> List[Int]:
    return range(0, n)
"#,
    );
    let err = execute_pure(
        &pir,
        "make_range",
        vec![Value::Int(10_001)],
        &RuntimeLimits::default(),
        None,
    )
    .unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::ListLimitExceeded);

    // Memory cap rejects range BEFORE full materialization even under max_list_len
    let low_mem = RuntimeLimits {
        max_memory_bytes: 512,
        ..RuntimeLimits::default()
    };
    let mem_err =
        execute_pure(&pir, "make_range", vec![Value::Int(500)], &low_mem, None).unwrap_err();
    assert_eq!(mem_err.kind, RuntimeErrorKind::MemoryLimitExceeded);
}

#[test]
fn audit_03_temporary_allocations_and_clones_accounted() {
    let pir = compile_ok(
        r#"
module audit_clone
def dup(x: Text) -> Int:
    let a = x
    let b = a
    let c = b
    return core.len(c)
"#,
    );
    let payload = Value::Text("X".repeat(256));
    let tight_mem = RuntimeLimits {
        max_memory_bytes: 512,
        ..RuntimeLimits::default()
    };
    let err = execute_pure(&pir, "dup", vec![payload], &tight_mem, None).unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::MemoryLimitExceeded);
}

#[test]
fn audit_04_nested_composite_values_accounted() {
    let pir = compile_ok(
        r#"
module audit_nested
record Boxed:
    items: List[Text]

def pack(s: Text) -> Boxed:
    let lst: List[Text] = [s, s, s, s]
    return {items: lst}
"#,
    );
    let s = Value::Text("Z".repeat(200));
    let tight_mem = RuntimeLimits {
        max_memory_bytes: 1200,
        ..RuntimeLimits::default()
    };
    let err = execute_pure(&pir, "pack", vec![s], &tight_mem, None).unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::MemoryLimitExceeded);
}

#[test]
fn audit_05_retained_vec_and_string_capacity_accounted() {
    let mut over_cap_vec = Vec::with_capacity(4096);
    over_cap_vec.push(Value::Int(1));
    let v = Value::List(over_cap_vec);
    assert!(
        v.deep_byte_size() >= 4096 * std::mem::size_of::<Value>(),
        "deep_byte_size must include retained Vec capacity"
    );

    let mut over_cap_str = String::with_capacity(8192);
    over_cap_str.push('a');
    let s = Value::Text(over_cap_str);
    assert!(
        s.deep_byte_size() >= 8192,
        "deep_byte_size must include retained String capacity"
    );
}

#[test]
fn audit_06_repeated_vm_invocations_no_memory_leak() {
    let pir = compile_ok(
        r#"
module audit_repeat
def work(n: Int) -> Int:
    let xs = range(0, n)
    return core.len(xs)
"#,
    );
    let lim = RuntimeLimits::default();
    let mut peaks = Vec::new();
    for _ in 0..50 {
        let out = execute_pure(&pir, "work", vec![Value::Int(200)], &lim, None).unwrap();
        assert_eq!(out.value, Value::Int(200));
        peaks.push(out.stats.peak_memory_bytes);
    }
    // Every invocation starts fresh and produces identical peak_memory_bytes
    assert!(peaks.iter().all(|&p| p == peaks[0]));
}

#[test]
fn audit_07_malformed_control_flow_cycles_rejected_by_verifier() {
    let mut pir = PirModule {
        version: PIR_FORMAT_VERSION,
        module_name: "bad_cycle".into(),
        types: TypeTable::new(),
        consts: vec![],
        user_errors: vec![],
        routines: vec![PirRoutine {
            name: "cycle".into(),
            param_count: 0,
            return_type: TypeTable::UNIT,
            declared_effect: EffectKind::Pure,
            inferred_effect: EffectKind::Pure,
            slots: vec![],
            blocks: vec![
                PirBlock {
                    ops: vec![],
                    term: PirTerm::Jump(BlockId(1)),
                },
                PirBlock {
                    ops: vec![],
                    term: PirTerm::Jump(BlockId(0)),
                },
            ],
            exception_regions: vec![],
        }],
    };
    assert_eq!(
        verify_pir_pure(&pir, &CompilerLimits::default())
            .unwrap_err()
            .code,
        DiagnosticCode::VS0406
    );
    // Adding only FuelCheck without LoopTick is still rejected
    pir.routines[0].blocks[0].ops.push(PirOp::FuelCheck);
    assert_eq!(
        verify_pir_pure(&pir, &CompilerLimits::default())
            .unwrap_err()
            .code,
        DiagnosticCode::VS0406
    );
    let _ = SlotId(0);
}

#[test]
fn audit_08_default_1m_fuel_exhaustion() {
    // Nested 1000 x 1000 loop exceeds 1,000,000 fuel without hitting loop_limit (10,000)
    let pir = compile_ok(
        r#"
module audit_fuel
def burn() -> Int:
    var total = 0
    var i = 0
    while i < 1000 limit 10000:
        var j = 0
        while j < 1000 limit 10000:
            total = total + 1
            j = j + 1
        i = i + 1
    return total
"#,
    );
    let lim = RuntimeLimits::default();
    assert_eq!(lim.max_fuel, 1_000_000);
    let err = execute_pure(&pir, "burn", vec![], &lim, None).unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::FuelExhausted);
    assert_eq!(err.stats.fuel_used, 1_000_001);
}

#[test]
fn audit_09_default_32_call_depth_exhaustion() {
    // Build a 35-deep call chain (f0 -> f1 -> ... -> f34) exceeding max_call_depth = 32
    let mut src = String::from("module audit_depth\n\ndef f34() -> Int:\n    return 1\n");
    for i in (0..34).rev() {
        src.push_str(&format!("def f{i}() -> Int:\n    return f{}()\n", i + 1));
    }
    let pir = compile_ok(&src);
    let lim = RuntimeLimits::default();
    assert_eq!(lim.max_call_depth, 32);
    let err = execute_pure(&pir, "f0", vec![], &lim, None).unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::CallDepthExceeded);
    assert_eq!(err.stats.max_call_depth_reached, 32);
}

#[test]
fn audit_10_default_10k_loop_bound_enforcement() {
    let pir = compile_ok(
        r#"
module audit_loop
def spin() -> Int:
    var i = 0
    while i < 10001 limit 10000:
        i = i + 1
    return i
"#,
    );
    let lim = RuntimeLimits::default();
    assert_eq!(lim.max_loop_iterations, 10_000);
    let err = execute_pure(&pir, "spin", vec![], &lim, None).unwrap_err();
    assert_eq!(err.kind, RuntimeErrorKind::LoopLimitExceeded);

    // Compile-time rejection when limit > 10,000
    let out = compile_str(
        "module m\ndef f() -> Int:\n    while True limit 10001:\n        pass\n    return 0\n",
        &CompileOptions::default(),
    );
    assert!(!out.is_ok());
    assert!(out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::VS0306));
}

#[test]
fn audit_11_cancellation_deadline_and_compiler_limits() {
    let pir = compile_ok(
        r#"
module audit_cancel
def work() -> Int:
    var i = 0
    while i < 100 limit 1000:
        i = i + 1
    return i
"#,
    );
    let tok = CancelToken::new();
    tok.cancel();
    assert_eq!(
        execute_pure(&pir, "work", vec![], &RuntimeLimits::default(), Some(&tok))
            .unwrap_err()
            .kind,
        RuntimeErrorKind::Cancelled
    );

    let expired = RuntimeLimits {
        max_deadline_ms: 0,
        ..RuntimeLimits::default()
    };
    std::thread::sleep(Duration::from_millis(2));
    assert_eq!(
        execute_pure(&pir, "work", vec![], &expired, None)
            .unwrap_err()
            .kind,
        RuntimeErrorKind::DeadlineExceeded
    );

    // Compile-time source size & diagnostic cap
    let tiny_limits = CompilerLimits {
        max_source_bytes: 16,
        ..CompilerLimits::default()
    };
    let out = compile_str(
        "module m\ndef f() -> Int:\n    return 1\n",
        &CompileOptions {
            limits: tiny_limits,
            ..CompileOptions::default()
        },
    );
    assert!(!out.is_ok());
    assert_eq!(out.diagnostics[0].code, DiagnosticCode::VS0101);
}

#[test]
fn fuzz_49826073997_pir_decode_oob_slot_no_panic() {
    let crash_bytes: &[u8] = &[
        0x56, 0x50, 0x49, 0x52, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x31, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x0b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
        0x16, 0x50, 0x49, 0x55, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    let limits = CompilerLimits::default();
    let module = decode_pir_bytes(crash_bytes, &limits).expect("decode succeeds");
    assert_eq!(
        verify_pir_structural(&module, &limits).unwrap_err().code,
        DiagnosticCode::VS0402
    );
    assert_eq!(
        verify_pir_pure(&module, &limits).unwrap_err().code,
        DiagnosticCode::VS0304
    );
}
