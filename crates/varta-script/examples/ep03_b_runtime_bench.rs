#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::Instant;
use varta_script::{compile_bytes, execute_pure, CompileOptions, RuntimeLimits, Value};

fn build_source(target_bytes: usize) -> Vec<u8> {
    let mut s =
        String::from("module bench.suite\n\nrecord Item:\n    id: Int\n    amount: Decimal\n\n");
    let fn_template = "\
def calc_{i}(x: Int, y: Decimal) -> Decimal:
    var total = y + 1.00
    if x > 0:
        total = total * 1.05
    else:
        total = total - 0.50
    return total

";
    let mut i = 0usize;
    while s.len() + fn_template.len() < target_bytes {
        s.push_str(&fn_template.replace("{i}", &i.to_string()));
        i += 1;
    }
    s.into_bytes()
}

fn percentile_us(samples_ns: &mut [u64], pct: usize) -> f64 {
    samples_ns.sort_unstable();
    let idx = (samples_ns.len().saturating_mul(pct) / 100).min(samples_ns.len() - 1);
    samples_ns[idx] as f64 / 1_000.0
}

fn bench_compile(label: &str, src: &[u8], iters: usize, rep: usize) {
    let opts = CompileOptions::default();
    let warmup = compile_bytes(src, &opts);
    assert!(
        warmup.is_ok(),
        "{label} compile failed: {:?}",
        warmup.diagnostics
    );

    let mut ns = Vec::with_capacity(iters);
    let wall_start = Instant::now();
    for _ in 0..iters {
        let t0 = Instant::now();
        let out = compile_bytes(black_box(src), &opts);
        black_box(out.pir.is_some());
        ns.push(t0.elapsed().as_nanos() as u64);
    }
    let wall_secs = wall_start.elapsed().as_secs_f64();
    let mib_s = ((src.len() as f64) * (iters as f64) / (1024.0 * 1024.0)) / wall_secs;
    println!(
        "compile profile={label} rep={rep} bytes={} iters={iters} p50_us={:.2} p95_us={:.2} p99_us={:.2} throughput_mib_s={mib_s:.2}",
        src.len(),
        percentile_us(&mut ns, 50),
        percentile_us(&mut ns, 95),
        percentile_us(&mut ns, 99),
    );
}

fn bench_vm_loop(rep: usize) {
    let src = r#"
module bench.vm

def sum_loop(n: Int) -> Int:
    var i = 0
    var acc = 0
    while i < n limit 10000:
        acc = acc + i
        i = i + 1
    return acc
"#;
    let Some(pir) = compile_bytes(src.as_bytes(), &CompileOptions::default()).pir else {
        eprintln!("bench compile failed");
        return;
    };
    let limits = RuntimeLimits::default();
    let iters = 200usize;
    let mut ns = Vec::with_capacity(iters);
    let mut last_fuel = 0u64;

    for _ in 0..iters {
        let t0 = Instant::now();
        let Ok(out) = execute_pure(&pir, "sum_loop", vec![Value::Int(1000)], &limits, None) else {
            eprintln!("bench vm run failed");
            return;
        };
        black_box(&out.value);
        last_fuel = out.stats.fuel_used;
        ns.push(t0.elapsed().as_nanos() as u64);
    }
    println!(
        "vm profile=sum_loop_1000 rep={rep} iters={iters} fuel_used={last_fuel} p50_us={:.2} p95_us={:.2} p99_us={:.2}",
        percentile_us(&mut ns, 50),
        percentile_us(&mut ns, 95),
        percentile_us(&mut ns, 99),
    );
}

fn main() {
    let p1 = build_source(512);
    let p3 = build_source(16 * 1024);
    let p5 = build_source(255 * 1024);

    for rep in 1..=3 {
        bench_compile("1_small_~512B", &p1, 500, rep);
        bench_compile("3_16KiB", &p3, 100, rep);
        bench_compile("5_near_max_~255KiB", &p5, 10, rep);
        bench_vm_loop(rep);
    }
}
