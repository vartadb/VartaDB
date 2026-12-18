#![no_main]
use libfuzzer_sys::fuzz_target;
use varta_consensus::codec::decode_transport_frame;

fuzz_target!(|data: &[u8]| {
    let _ = decode_transport_frame(data, 262_144, 1, 1);
});
