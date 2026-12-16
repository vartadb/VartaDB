#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::Instant;
use varta_script::{
    lex, parse_bytes, parse_tokens, CompilerLimits, DiagnosticBag, DiagnosticCode, SourceFile,
};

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

fn build_deep_nested_valid(depth: usize) -> Vec<u8> {
    let mut s = String::from("module bench.deep\n\ndef f(x: Int) -> Int:\n    return ");
    for _ in 0..depth {
        s.push('(');
    }
    s.push_str("x + 1");
    for _ in 0..depth {
        s.push(')');
    }
    s.push('\n');
    s.into_bytes()
}

fn build_malformed_exhaustion_depth(depth: usize) -> Vec<u8> {
    let mut s = String::from("module bench.exhaust\n\ndef f(x: Int) -> Int:\n    return ");
    for _ in 0..depth {
        s.push('(');
    }
    s.push('1');
    for _ in 0..depth {
        s.push(')');
    }
    s.push('\n');
    s.into_bytes()
}

fn percentile_us(samples_ns: &mut [u64], pct: usize) -> f64 {
    samples_ns.sort_unstable();
    let idx = (samples_ns.len().saturating_mul(pct) / 100).min(samples_ns.len() - 1);
    samples_ns[idx] as f64 / 1_000.0
}

fn run_profile(label: &str, src: &[u8], iters: usize, expect_ok: bool, rep: usize) {
    let limits = CompilerLimits::default();
    let warmup = parse_bytes(src, &limits);
    assert_eq!(
        warmup.is_ok(),
        expect_ok,
        "{label} rep={rep} unexpected status: {:?}",
        warmup.diagnostics
    );

    let mut token_count = 0usize;
    let mut ast_nodes = warmup.arena.node_count();
    let mut approx_alloc_bytes = 0usize;
    let first_diag: Option<DiagnosticCode> = warmup.diagnostics.first().map(|d| d.code);

    let mut lex_ns = Vec::with_capacity(iters);
    let mut parse_ns = Vec::with_capacity(iters);
    let mut total_ns = Vec::with_capacity(iters);

    let wall_start = Instant::now();
    for _ in 0..iters {
        let t_total = Instant::now();

        let t_lex = Instant::now();
        if let Ok(sf) = SourceFile::from_bytes(black_box(src), &limits) {
            let mut diags = DiagnosticBag::new(limits.max_errors);
            let toks = lex(&sf, &limits, &mut diags);
            let d_lex = t_lex.elapsed().as_nanos() as u64;
            token_count = toks.len();
            approx_alloc_bytes = sf.len() + toks.len() * std::mem::size_of::<varta_script::Token>();

            let t_parse = Instant::now();
            let out = parse_tokens(&toks, &limits, diags);
            let d_parse = t_parse.elapsed().as_nanos() as u64;
            ast_nodes = out.arena.node_count();
            approx_alloc_bytes +=
                out.arena.node_count() * std::mem::size_of::<varta_script::Expr>();
            black_box(out.module.is_some());

            lex_ns.push(d_lex);
            parse_ns.push(d_parse);
        } else {
            let d_lex = t_lex.elapsed().as_nanos() as u64;
            lex_ns.push(d_lex);
            parse_ns.push(0);
        }
        total_ns.push(t_total.elapsed().as_nanos() as u64);
    }
    let wall_secs = wall_start.elapsed().as_secs_f64();
    let total_bytes = (src.len() as f64) * (iters as f64);
    let mib_s = (total_bytes / (1024.0 * 1024.0)) / wall_secs;

    let lex_p50 = percentile_us(&mut lex_ns, 50);
    let parse_p50 = percentile_us(&mut parse_ns, 50);
    let tot_p50 = percentile_us(&mut total_ns, 50);
    let tot_p95 = percentile_us(&mut total_ns, 95);
    let tot_p99 = percentile_us(&mut total_ns, 99);

    println!(
        "profile={label} rep={rep} bytes={} iters={iters} ok={expect_ok} diag={first_diag:?} tokens={token_count} ast_nodes={ast_nodes} alloc_bytes={approx_alloc_bytes} lex_p50_us={lex_p50:.2} parse_p50_us={parse_p50:.2} total_p50_us={tot_p50:.2} total_p95_us={tot_p95:.2} total_p99_us={tot_p99:.2} throughput_mib_s={mib_s:.2}",
        src.len()
    );
}

fn main() {
    let p1 = build_source(512);
    let p2 = build_source(1024);
    let p3 = build_source(16 * 1024);
    let p4 = build_source(128 * 1024);
    let p5 = build_source(255 * 1024);
    let p6 = build_deep_nested_valid(100);
    let p7 = build_malformed_exhaustion_depth(160);

    let profiles: [(&str, &[u8], usize, bool); 7] = [
        ("1_small_~512B", &p1, 3000, true),
        ("2_1KiB", &p2, 2000, true),
        ("3_16KiB", &p3, 500, true),
        ("4_128KiB", &p4, 100, true),
        ("5_near_max_~255KiB", &p5, 50, true),
        ("6_deep_valid_100", &p6, 1000, true),
        ("7_malformed_depth_160", &p7, 1000, false),
    ];

    for rep in 1..=3 {
        for (label, src, iters, expect_ok) in profiles {
            run_profile(label, src, iters, expect_ok, rep);
        }
    }
}
