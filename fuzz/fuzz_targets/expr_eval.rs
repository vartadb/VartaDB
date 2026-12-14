#![no_main]

use libfuzzer_sys::fuzz_target;
use varta_sql::parse_sql_check_expr;
use varta_vql::VqlLimits;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = parse_sql_check_expr(s, &VqlLimits::default());
    }
});
