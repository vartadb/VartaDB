#![no_main]

use libfuzzer_sys::fuzz_target;
use varta_security::{decode_audit_segment_bytes, EncryptionKey};

fuzz_target!(|data: &[u8]| {
    let key = EncryptionKey::from_bytes([0x41; 32]);
    let _ = decode_audit_segment_bytes(data, Some(&key));
    let _ = decode_audit_segment_bytes(data, None);
});
