#![no_main]

use libfuzzer_sys::fuzz_target;
use varta_script::{
    compile_bytes, decode_pir_bytes, execute_pure, verify_pir_pure, CompileOptions,
    CompilerLimits, RuntimeLimits,
};

fuzz_target!(|data: &[u8]| {
    if data.is_empty() {
        return;
    }
    let rt_limits = RuntimeLimits {
        max_fuel: 10_000,
        max_memory_bytes: 1024 * 1024,
        max_call_depth: 16,
        max_loop_iterations: 200,
        max_list_len: 200,
        max_string_bytes: 4096,
        max_deadline_ms: 50,
    };
    let comp_limits = CompilerLimits {
        max_source_bytes: 16 * 1024,
        max_tokens: 4096,
        max_ast_nodes: 4096,
        max_parse_depth: 32,
        max_errors: 16,
        max_string_bytes: 4096,
    };

    if data[0] & 1 == 0 {
        let opts = CompileOptions {
            limits: comp_limits,
            runtime_limits: rt_limits,
            optimize: (data[0] & 2) != 0,
        };
        let compiled = compile_bytes(&data[1..], &opts);
        if let Some(pir) = compiled.pir {
            for r in &pir.routines {
                if r.param_count == 0 {
                    let _ = execute_pure(&pir, &r.name, Vec::new(), &rt_limits, None);
                }
            }
        }
    } else if let Ok(pir) = decode_pir_bytes(&data[1..], &comp_limits) {
        if verify_pir_pure(&pir, &comp_limits).is_ok() {
            for r in &pir.routines {
                if r.param_count == 0 {
                    let _ = execute_pure(&pir, &r.name, Vec::new(), &rt_limits, None);
                }
            }
        }
    }
});
