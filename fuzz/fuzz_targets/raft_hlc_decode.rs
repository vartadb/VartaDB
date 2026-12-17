#![no_main]
use libfuzzer_sys::fuzz_target;
use varta_consensus::codec::decode_hlc_timestamp;
use varta_consensus::types::{HlcClock, HlcTimestamp};

fuzz_target!(|data: &[u8]| {
    if let Ok(ts) = decode_hlc_timestamp(data) {
        let clock = HlcClock::new(HlcTimestamp { physical_ms: 1_000, logical: 0 }, 5_000);
        let _ = clock.receive(1_000, ts);
    }
});
