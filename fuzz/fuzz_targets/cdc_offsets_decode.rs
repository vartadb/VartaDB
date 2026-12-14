#![no_main]

use libfuzzer_sys::fuzz_target;
use varta_core::decode_cdc_offsets_bytes;

fuzz_target!(|data: &[u8]| {
    let _ = decode_cdc_offsets_bytes(data);
});
