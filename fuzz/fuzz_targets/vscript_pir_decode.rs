#![no_main]

use libfuzzer_sys::fuzz_target;
use varta_script::{decode_pir_bytes, verify_pir_pure, verify_pir_structural, CompilerLimits};

fuzz_target!(|data: &[u8]| {
    let limits = CompilerLimits::default();
    if let Ok(module) = decode_pir_bytes(data, &limits) {
        let _ = verify_pir_structural(&module, &limits);
        let _ = verify_pir_pure(&module, &limits);
    }
});
