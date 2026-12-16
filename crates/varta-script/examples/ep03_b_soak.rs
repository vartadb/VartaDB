#![forbid(unsafe_code)]

use std::hint::black_box;
use std::process::Command;
use std::time::{Duration, Instant};

use varta_script::{
    compile_str, execute_pure, CompileOptions, RuntimeErrorKind, RuntimeLimits, Value,
};

fn current_rss_kib() -> u64 {
    let pid = std::process::id().to_string();
    let Ok(out) = Command::new("ps").args(["-o", "rss=", "-p", &pid]).output() else {
        return 0;
    };
    let s = String::from_utf8_lossy(&out.stdout);
    s.trim().parse::<u64>().unwrap_or(0)
}

fn main() {
    let soak_secs: u64 = std::env::var("EP03B_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(900);

    let pure_src = r#"
module soak.pure

record LineItem:
    qty: Int
    price: Decimal

def total_with_tax(qty: Int, unit_price: Decimal) -> Decimal:
    let item: LineItem = {qty: qty, price: unit_price}
    let sub = decimal.from_int(item.qty) * item.price
    let tax = decimal.divide(sub * 0.11, 1.00, 2, "DOWN")
    var acc = 0
    for i in range(0, 10):
        acc = acc + i
    if acc == 45:
        return sub + tax
    return sub

def safe_checked(n: Int) -> Int:
    try:
        if n < 0:
            raise error("NEG", "negative")
        return n * 2
    except UserError as e:
        return 0
"#;

    let reject_src = r#"
module soak.reject

def spin(n: Int) -> Int:
    var i = 0
    while i < n limit 50:
        i = i + 1
    return i

def div_by(d: Int) -> Int:
    return 100 / d
"#;

    let opts = CompileOptions::default();
    let rt_limits = RuntimeLimits::default();

    let Some(pure_pir) = compile_str(pure_src, &opts).pir else {
        eprintln!("SOAK_FATAL: pure_src compile failed");
        std::process::exit(1);
    };
    let Some(reject_pir) = compile_str(reject_src, &opts).pir else {
        eprintln!("SOAK_FATAL: reject_src compile failed");
        std::process::exit(1);
    };

    let expected_tax = execute_pure(
        &pure_pir,
        "total_with_tax",
        vec![
            Value::Int(4),
            Value::Decimal(varta_types::Decimal::parse("25.00").unwrap_or_else(|_| unreachable!())),
        ],
        &rt_limits,
        None,
    );
    let Ok(expected_out) = expected_tax else {
        eprintln!("SOAK_FATAL: baseline pure execution failed");
        std::process::exit(1);
    };

    let start = Instant::now();
    let deadline = start + Duration::from_secs(soak_secs);
    let mut next_report = start + Duration::from_secs(30);

    let mut compile_ops = 0u64;
    let mut compile_bytes_total = 0u64;
    let mut exec_ops = 0u64;
    let mut fuel_total = 0u64;
    let mut resource_rejects = 0u64;
    let mut unexpected_errors = 0u64;
    let mut max_vm_mem = 0usize;
    let initial_rss_kib = current_rss_kib();
    let mut peak_rss_kib = initial_rss_kib;

    let mut iter = 0u64;
    while Instant::now() < deadline {
        iter += 1;

        // 1. Periodic compile + verify workload
        if iter % 50 == 1 {
            let out = compile_str(black_box(pure_src), &opts);
            if !out.is_ok() {
                unexpected_errors += 1;
            }
            compile_ops += 1;
            compile_bytes_total += pure_src.len() as u64;
        }

        // 2. Deterministic pure execution
        match execute_pure(
            &pure_pir,
            "total_with_tax",
            vec![
                Value::Int(4),
                Value::Decimal(
                    varta_types::Decimal::parse("25.00").unwrap_or_else(|_| unreachable!()),
                ),
            ],
            &rt_limits,
            None,
        ) {
            Ok(out) => {
                if out.value != expected_out.value {
                    unexpected_errors += 1;
                }
                exec_ops += 1;
                fuel_total += out.stats.fuel_used;
                max_vm_mem = max_vm_mem.max(out.stats.peak_memory_bytes);
            }
            Err(_) => unexpected_errors += 1,
        }

        // 3. Pure UserError catch
        match execute_pure(
            &pure_pir,
            "safe_checked",
            vec![Value::Int(-5)],
            &rt_limits,
            None,
        ) {
            Ok(out) if out.value == Value::Int(0) => {
                exec_ops += 1;
                fuel_total += out.stats.fuel_used;
            }
            _ => unexpected_errors += 1,
        }

        // 4. Resource-rejection workloads (loop limit & div-by-zero)
        match execute_pure(&reject_pir, "spin", vec![Value::Int(100)], &rt_limits, None) {
            Err(e) if e.kind == RuntimeErrorKind::LoopLimitExceeded => {
                resource_rejects += 1;
                fuel_total += e.stats.fuel_used;
            }
            _ => unexpected_errors += 1,
        }
        match execute_pure(&reject_pir, "div_by", vec![Value::Int(0)], &rt_limits, None) {
            Err(e) if e.kind == RuntimeErrorKind::DivisionByZero => {
                resource_rejects += 1;
                fuel_total += e.stats.fuel_used;
            }
            _ => unexpected_errors += 1,
        }

        let now = Instant::now();
        if now >= next_report {
            let rss = current_rss_kib();
            peak_rss_kib = peak_rss_kib.max(rss);
            let elapsed = now.duration_since(start).as_secs_f64();
            println!(
                "soak_progress elapsed_s={elapsed:.1} compile_ops={compile_ops} exec_ops={exec_ops} resource_rejects={resource_rejects} unexpected_errors={unexpected_errors} max_vm_mem_bytes={max_vm_mem} rss_kib={rss} peak_rss_kib={peak_rss_kib}"
            );
            next_report = now + Duration::from_secs(30);
        }
    }

    let final_rss_kib = current_rss_kib();
    peak_rss_kib = peak_rss_kib.max(final_rss_kib);
    let elapsed_s = start.elapsed().as_secs_f64().max(0.001);
    let compile_mib_s = (compile_bytes_total as f64 / (1024.0 * 1024.0)) / elapsed_s;
    let exec_ops_s = exec_ops as f64 / elapsed_s;
    let fuel_s = fuel_total as f64 / elapsed_s;

    println!(
        "soak_summary elapsed_s={elapsed_s:.2} compile_ops={compile_ops} compile_mib_s={compile_mib_s:.2} exec_ops={exec_ops} exec_ops_s={exec_ops_s:.2} fuel_total={fuel_total} fuel_per_s={fuel_s:.0} resource_rejects={resource_rejects} unexpected_errors={unexpected_errors} max_vm_mem_bytes={max_vm_mem} initial_rss_kib={initial_rss_kib} final_rss_kib={final_rss_kib} peak_rss_kib={peak_rss_kib}"
    );

    if unexpected_errors > 0 {
        std::process::exit(1);
    }
}
