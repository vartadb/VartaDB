#![no_main]

use libfuzzer_sys::fuzz_target;
use varta_script::{parse_bytes, CompilerLimits};

fuzz_target!(|data: &[u8]| {
    let _ = parse_bytes(data, &CompilerLimits::default());
});
