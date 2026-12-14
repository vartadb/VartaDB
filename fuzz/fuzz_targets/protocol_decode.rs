#![no_main]

use libfuzzer_sys::fuzz_target;
use varta_protocol::{decode_params, QueryRequest};
use varta_types::Limits;

fuzz_target!(|data: &[u8]| {
    if let Ok(req) = serde_json::from_slice::<QueryRequest>(data) {
        let _ = decode_params(&req.params, &Limits::default());
    }
});
