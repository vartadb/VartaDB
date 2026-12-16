#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::Instant;
use varta_script::{parse_bytes, CompilerLimits};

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

fn bench_profile(label: &str, src: &[u8], iters: usize) {
    let limits = CompilerLimits::default();
    let warmup = parse_bytes(src, &limits);
    assert!(
        warmup.is_ok(),
        "{label} warmup failed: {:?}",
        warmup.diagnostics
    );

    let mut samples_ns = Vec::with_capacity(iters);
    let total_start = Instant::now();
    for _ in 0..iters {
        let t0 = Instant::now();
        let out = parse_bytes(black_box(src), &limits);
        let dt = t0.elapsed().as_nanos() as u64;
        black_box(out.module.is_some());
        samples_ns.push(dt);
    }
    let total_elapsed = total_start.elapsed();
    samples_ns.sort_unstable();
    let p50 = samples_ns[samples_ns.len() / 2];
    let p95 = samples_ns[(samples_ns.len() * 95) / 100];
    let p99 = samples_ns[(samples_ns.len() * 99) / 100];
    let total_bytes = (src.len() as f64) * (iters as f64);
    let mb_per_sec = (total_bytes / (1024.0 * 1024.0)) / total_elapsed.as_secs_f64();

    println!(
        "profile={label} bytes={} iters={iters} p50_us={:.2} p95_us={:.2} p99_us={:.2} throughput_mib_s={:.2}",
        src.len(),
        p50 as f64 / 1_000.0,
        p95 as f64 / 1_000.0,
        p99 as f64 / 1_000.0,
        mb_per_sec
    );
}

fn main() {
    let small = build_source(512);
    let medium = build_source(16 * 1024);
    let max_cap = build_source(250 * 1024);

    bench_profile("small_~512B", &small, 5000);
    bench_profile("medium_~16KiB", &medium, 1000);
    bench_profile("large_~250KiB", &max_cap, 100);
}
