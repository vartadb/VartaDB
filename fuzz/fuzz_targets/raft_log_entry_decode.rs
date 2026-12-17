#![no_main]
use libfuzzer_sys::fuzz_target;
use varta_consensus::codec::decode_wal_entry_frame;

fuzz_target!(|data: &[u8]| {
    let _ = decode_wal_entry_frame(data, 131_072);
});
