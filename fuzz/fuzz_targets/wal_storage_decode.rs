#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;
use varta_storage::format::decode_frame;

fuzz_target!(|data: &[u8]| {
    let mut cursor = Cursor::new(data);
    let _ = decode_frame(&mut cursor, *b"VWAL", 65_536, None);
});
