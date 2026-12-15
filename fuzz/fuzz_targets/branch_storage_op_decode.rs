#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{decode_frame, MAGIC_WAL};
use varta_storage::{StorageOp, WalEntry};
use varta_types::Limits;

fuzz_target!(|data: &[u8]| {
    let mut c1 = Cursor::new(data);
    if let Ok(varta_storage::format::FrameRead::Ok { payload, .. }) =
        decode_frame(&mut c1, MAGIC_WAL, 65_536, None)
    {
        let _ = serde_json::from_slice::<WalEntry>(&payload);
    }

    let key = EncryptionKey::from_bytes([0x24u8; 32]);
    let cipher = AeadCipher::new(&key);
    let mut c2 = Cursor::new(data);
    if let Ok(varta_storage::format::FrameRead::Ok { payload, .. }) =
        decode_frame(&mut c2, MAGIC_WAL, 65_536, Some(&cipher))
    {
        let _ = serde_json::from_slice::<WalEntry>(&payload);
    }

    let limits = Limits::default();
    if let Ok(op) = serde_json::from_slice::<StorageOp>(data) {
        match op {
            StorageOp::BranchPutRecord {
                doc_canonical_json, ..
            } => {
                let _ = StorageOp::decode_document(&doc_canonical_json, &limits);
            }
            StorageOp::CreateBranch { .. }
            | StorageOp::DropBranch { .. }
            | StorageOp::BranchDeleteRecord { .. } => {}
            _ => {}
        }
    }
});
