#![no_main]
use libfuzzer_sys::fuzz_target;
use varta_consensus::codec::decode_conf_change_v2;

fuzz_target!(|data: &[u8]| {
    let _ = decode_conf_change_v2(data, 16_384);
});
