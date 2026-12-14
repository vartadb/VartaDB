#![no_main]

use libfuzzer_sys::fuzz_target;
use varta_core::decode_cdc_segment_bytes;
use varta_security::EncryptionKey;

fuzz_target!(|data: &[u8]| {
    let key = EncryptionKey::from_bytes([0x42; 32]);
    let _ = decode_cdc_segment_bytes(data, Some(&key));
    let _ = decode_cdc_segment_bytes(data, None);
});
