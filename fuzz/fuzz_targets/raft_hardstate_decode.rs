#![no_main]
use libfuzzer_sys::fuzz_target;
use varta_consensus::codec::decode_hardstate;

fuzz_target!(|data: &[u8]| {
    let _ = decode_hardstate(data, 4_096);
});
