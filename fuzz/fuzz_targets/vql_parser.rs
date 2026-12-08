#![no_main]

use libfuzzer_sys::fuzz_target;
use varta_vql::{parse_statement, VqlLimits};

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = parse_statement(s, &VqlLimits::default());
    }
});
