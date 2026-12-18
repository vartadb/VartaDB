#![no_main]
use libfuzzer_sys::fuzz_target;
use varta_consensus::codec::decode_raft_message;

fuzz_target!(|data: &[u8]| {
    let _ = decode_raft_message(data, 65_536);
});
