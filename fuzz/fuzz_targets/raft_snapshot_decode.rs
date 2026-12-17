#![no_main]
use libfuzzer_sys::fuzz_target;
use varta_consensus::codec::decode_snapshot;

fuzz_target!(|data: &[u8]| {
    let _ = decode_snapshot(data, 1_048_576);
});
