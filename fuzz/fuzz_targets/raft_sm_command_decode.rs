#![no_main]
use libfuzzer_sys::fuzz_target;
use varta_consensus::codec::decode_sm_command;

fuzz_target!(|data: &[u8]| {
    let _ = decode_sm_command(data, 65_536);
});
