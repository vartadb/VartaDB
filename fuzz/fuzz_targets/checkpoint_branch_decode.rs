#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{decode_frame, MAGIC_CHECKPOINT};
use varta_storage::{CheckpointBranch, CheckpointState, StorageOp};
use varta_txn::{BranchMeta, TransactionManager, TxnConfig};
use varta_types::{Limits, RecordId};

fuzz_target!(|data: &[u8]| {
    let mut c1 = Cursor::new(data);
    let _ = decode_frame(&mut c1, MAGIC_CHECKPOINT, 65_536, None);

    let key = EncryptionKey::from_bytes([0x42u8; 32]);
    let cipher = AeadCipher::new(&key);
    let mut c2 = Cursor::new(data);
    let _ = decode_frame(&mut c2, MAGIC_CHECKPOINT, 65_536, Some(&cipher));

    let limits = Limits::default();
    if let Ok(state) = serde_json::from_slice::<CheckpointState>(data) {
        let mgr = TransactionManager::new(TxnConfig::default());
        let _ = mgr.set_recovered_seq(state.seq);
        for cb in state.branches {
            let mut entries = Vec::new();
            for (cname, id_str, json_str) in cb.overlay_puts {
                if let (Ok(rid), Ok(doc)) = (
                    RecordId::new(id_str, &limits),
                    StorageOp::decode_document(&json_str, &limits),
                ) {
                    entries.push((cname, rid, Some(doc)));
                }
            }
            for (cname, id_str) in cb.overlay_deletes {
                if let Ok(rid) = RecordId::new(id_str, &limits) {
                    entries.push((cname, rid, None));
                }
            }
            let _ = mgr.restore_branch_checkpoint(
                BranchMeta {
                    name: cb.name,
                    parent: cb.parent,
                    base_seq: cb.base_seq,
                    created_at_ns: cb.created_at_ns,
                    delta_bytes: cb.delta_bytes,
                },
                entries,
            );
        }
        let _ = mgr.validate_branch_ancestry();
    }

    if let Ok(cb) = serde_json::from_slice::<CheckpointBranch>(data) {
        let mgr = TransactionManager::new(TxnConfig::default());
        let _ = mgr.set_recovered_seq(cb.base_seq);
        let _ = mgr.restore_branch_checkpoint(
            BranchMeta {
                name: cb.name,
                parent: cb.parent,
                base_seq: cb.base_seq,
                created_at_ns: cb.created_at_ns,
                delta_bytes: cb.delta_bytes,
            },
            Vec::new(),
        );
        let _ = mgr.validate_branch_ancestry();
    }
});
