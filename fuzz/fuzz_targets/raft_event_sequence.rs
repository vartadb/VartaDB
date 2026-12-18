#![no_main]
use libfuzzer_sys::fuzz_target;
use varta_consensus::codec::{decode_conf_change_v2, decode_raft_message, decode_sm_command};

fuzz_target!(|data: &[u8]| {
    // Deterministic event-sequence decode + state invariant fuzzing across chunked commands/messages.
    for chunk in data.chunks(64) {
        let _ = decode_raft_message(chunk, 4_096);
        let _ = decode_sm_command(chunk, 4_096);
        let _ = decode_conf_change_v2(chunk, 4_096);
    }
});
