//! M8 integration tests: VDBS v2 encrypted segments, bounded hybrid cache,
//! streaming compaction with MVCC GC, and synchronous WAL group commit.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::{self, OpenOptions};
use std::io::{BufReader, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{decode_frame, FrameRead, MAGIC_WAL};
use varta_storage::{
    compact_segments, CompactionOptions, Failpoint, GroupCommitConfig, GroupCommitter,
    HybridBlockCache, HybridCacheConfig, SegmentReader, SegmentRecord, SegmentWriteOptions,
    SegmentWriter, StorageOp,
};
use varta_types::ErrorCode;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("varta_m8_{name}_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn vdbs_segment_write_bloom_sparse_index_and_tamper_fail_closed() {
    let dir = temp_dir("vdbs_bloom_tamper");
    let seg_path = dir.join("seg_0001.vdb");
    let key = EncryptionKey::generate();
    let mut records = Vec::new();
    for i in 0..200u64 {
        let id = format!("doc_{i:04}");
        records.push(SegmentRecord {
            collection: "users".to_string(),
            id: id.clone(),
            commit_seq: 10,
            doc_canonical_json: Some(format!(r#"{{"_id":"{id}","v":1}}"#)),
        });
    }
    // Add an update at seq=20 and a tombstone at seq=30 for doc_0042.
    records.push(SegmentRecord {
        collection: "users".to_string(),
        id: "doc_0042".to_string(),
        commit_seq: 20,
        doc_canonical_json: Some(r#"{"_id":"doc_0042","v":2}"#.to_string()),
    });
    records.push(SegmentRecord {
        collection: "users".to_string(),
        id: "doc_0042".to_string(),
        commit_seq: 30,
        doc_canonical_json: None,
    });
    records.sort_by(SegmentRecord::cmp_key);

    let mut opts = SegmentWriteOptions::new(1, 0);
    opts.block_target_bytes = 512; // Force multiple blocks.
    let mut writer =
        SegmentWriter::create(&seg_path, opts, records.len(), Some(AeadCipher::new(&key))).unwrap();
    for rec in records {
        writer.push(rec).unwrap();
    }
    let footer = writer.finish().unwrap();
    assert_eq!(footer.entry_count, 202);
    assert_eq!(footer.min_seq, 10);
    assert_eq!(footer.max_seq, 30);

    let reader =
        SegmentReader::open(&seg_path, 16 * 1024 * 1024, Some(AeadCipher::new(&key))).unwrap();
    assert!(reader.sparse_index().len() > 3);
    assert!(!reader.may_contain("users", "definitely_absent_key"));

    // Snapshot visibility across MVCC versions of doc_0042:
    assert_eq!(
        reader.get_visible("users", "doc_0042", 5, None).unwrap(),
        None
    );
    assert_eq!(
        reader.get_visible("users", "doc_0042", 15, None).unwrap(),
        Some(Some(r#"{"_id":"doc_0042","v":1}"#.to_string()))
    );
    assert_eq!(
        reader.get_visible("users", "doc_0042", 25, None).unwrap(),
        Some(Some(r#"{"_id":"doc_0042","v":2}"#.to_string()))
    );
    assert_eq!(
        reader.get_visible("users", "doc_0042", 30, None).unwrap(),
        Some(None)
    );

    // Wrong key fails closed with Corruption.
    let wrong_cipher = AeadCipher::new(&EncryptionKey::generate());
    let wrong_err =
        SegmentReader::open(&seg_path, 16 * 1024 * 1024, Some(wrong_cipher)).unwrap_err();
    assert_eq!(wrong_err.code, ErrorCode::Corruption);

    // Tampering a byte in block 0 fails closed with Corruption (XOR guarantees a real bit flip
    // on random AEAD ciphertext instead of a 1/256 no-op overwrite with a constant byte).
    {
        use std::io::Read;
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&seg_path)
            .unwrap();
        f.seek(SeekFrom::Start(50)).unwrap();
        let mut b = [0u8; 1];
        f.read_exact(&mut b).unwrap();
        b[0] ^= 0xff;
        f.seek(SeekFrom::Start(50)).unwrap();
        f.write_all(&b).unwrap();
    }
    let first_entry = reader.sparse_index()[0].clone();
    let tamper_err = reader.read_block(&first_entry, None).unwrap_err();
    assert_eq!(tamper_err.code, ErrorCode::Corruption);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hybrid_cache_enforces_byte_budget_and_evicts_clean_blocks() {
    let dir = temp_dir("hybrid_cache");
    let seg_path = dir.join("seg_cache.vdb");
    let key = EncryptionKey::generate();

    let mut opts = SegmentWriteOptions::new(7, 0);
    opts.block_target_bytes = 256;
    let mut writer =
        SegmentWriter::create(&seg_path, opts, 100, Some(AeadCipher::new(&key))).unwrap();
    for i in 0..80u64 {
        let id = format!("k_{i:04}");
        writer
            .push(SegmentRecord {
                collection: "items".to_string(),
                id: id.clone(),
                commit_seq: 1,
                doc_canonical_json: Some(format!(r#"{{"_id":"{id}","payload":"abcdefgh"}}"#)),
            })
            .unwrap();
    }
    writer.finish().unwrap();

    let reader =
        SegmentReader::open(&seg_path, 16 * 1024 * 1024, Some(AeadCipher::new(&key))).unwrap();
    assert!(reader.sparse_index().len() >= 5);

    // Strict small cache budget: only ~2 blocks fit at once.
    let cache = HybridBlockCache::new(HybridCacheConfig {
        max_cache_bytes: 1_200,
    });

    for entry in reader.sparse_index() {
        let _ = reader.read_block(entry, Some(&cache)).unwrap();
    }
    let stats_after_pass1 = cache.stats();
    assert!(stats_after_pass1.current_bytes <= stats_after_pass1.max_bytes);
    assert!(stats_after_pass1.evictions > 0);
    assert!(stats_after_pass1.misses >= reader.sparse_index().len() as u64);

    // Re-reading the most recent block hits the cache.
    let last_entry = reader.sparse_index().last().unwrap();
    let _ = reader.read_block(last_entry, Some(&cache)).unwrap();
    assert!(cache.stats().hits >= 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn streaming_compaction_reclaims_obsolete_mvcc_versions_and_tombstones() {
    let dir = temp_dir("compaction_gc");
    let l0_a = dir.join("l0_a.vdb");
    let l0_b = dir.join("l0_b.vdb");
    let l1_out = dir.join("l1_0.vdb");
    let key = EncryptionKey::generate();

    // L0-A has old versions (seq=1) for k1, k2, k3.
    let mut w_a = SegmentWriter::create(
        &l0_a,
        SegmentWriteOptions::new(1, 0),
        3,
        Some(AeadCipher::new(&key)),
    )
    .unwrap();
    for k in ["k1", "k2", "k3"] {
        w_a.push(SegmentRecord {
            collection: "c".to_string(),
            id: k.to_string(),
            commit_seq: 1,
            doc_canonical_json: Some(format!(r#"{{"_id":"{k}","v":1}}"#)),
        })
        .unwrap();
    }
    w_a.finish().unwrap();

    // L0-B has newer versions: k1 updated at seq=5 & seq=12, k2 tombstoned at seq=6.
    let mut w_b = SegmentWriter::create(
        &l0_b,
        SegmentWriteOptions::new(2, 0),
        3,
        Some(AeadCipher::new(&key)),
    )
    .unwrap();
    w_b.push(SegmentRecord {
        collection: "c".to_string(),
        id: "k1".to_string(),
        commit_seq: 12,
        doc_canonical_json: Some(r#"{"_id":"k1","v":3}"#.to_string()),
    })
    .unwrap();
    w_b.push(SegmentRecord {
        collection: "c".to_string(),
        id: "k1".to_string(),
        commit_seq: 5,
        doc_canonical_json: Some(r#"{"_id":"k1","v":2}"#.to_string()),
    })
    .unwrap();
    w_b.push(SegmentRecord {
        collection: "c".to_string(),
        id: "k2".to_string(),
        commit_seq: 6,
        doc_canonical_json: None,
    })
    .unwrap();
    w_b.finish().unwrap();

    let r_a = SegmentReader::open(&l0_a, 16 * 1024 * 1024, Some(AeadCipher::new(&key))).unwrap();
    let r_b = SegmentReader::open(&l0_b, 16 * 1024 * 1024, Some(AeadCipher::new(&key))).unwrap();

    // Active snapshot at seq=10:
    // - k1: keeps seq=12 (>10) AND seq=5 (anchor for <=10); drops seq=1.
    // - k2: anchor at seq=6 is tombstone & drop_tombstones=true -> drops seq=6 & seq=1!
    // - k3: keeps seq=1.
    let (footer, stats) = compact_segments(
        &[&r_a, &r_b],
        &l1_out,
        CompactionOptions {
            output_segment_id: 3,
            target_level: 1,
            min_active_snapshot_seq: 10,
            drop_tombstones: true,
            block_target_bytes: 16 * 1024,
            max_frame_bytes: 16 * 1024 * 1024,
        },
        Some(AeadCipher::new(&key)),
    )
    .unwrap();

    assert_eq!(stats.input_records, 6);
    assert_eq!(stats.output_records, 3);
    assert_eq!(stats.reclaimed_records, 3);
    assert_eq!(footer.level, 1);

    let r_out =
        SegmentReader::open(&l1_out, 16 * 1024 * 1024, Some(AeadCipher::new(&key))).unwrap();
    assert_eq!(
        r_out.get_visible("c", "k1", 10, None).unwrap(),
        Some(Some(r#"{"_id":"k1","v":2}"#.to_string()))
    );
    assert_eq!(
        r_out.get_visible("c", "k1", 12, None).unwrap(),
        Some(Some(r#"{"_id":"k1","v":3}"#.to_string()))
    );
    assert_eq!(r_out.get_visible("c", "k2", 12, None).unwrap(), None);
    assert_eq!(
        r_out.get_visible("c", "k3", 10, None).unwrap(),
        Some(Some(r#"{"_id":"k3","v":1}"#.to_string()))
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn group_commit_batches_concurrent_writers_and_handles_failpoint() {
    let dir = temp_dir("group_commit");
    let wal_path = dir.join("wal_gc.log");
    let key = EncryptionKey::generate();

    let committer = Arc::new(
        GroupCommitter::open(
            &wal_path,
            0,
            16 * 1024 * 1024,
            Some(AeadCipher::new(&key)),
            GroupCommitConfig {
                max_batch_wait_us: 5_000,
                max_batch_commits: 32,
            },
        )
        .unwrap(),
    );

    let mut handles = Vec::new();
    for t in 0..12u64 {
        let gc = Arc::clone(&committer);
        handles.push(thread::spawn(move || {
            let mut seqs = Vec::new();
            for i in 0..10u64 {
                let seq = gc
                    .append_and_sync(
                        [t as u8; 16],
                        vec![StorageOp::DeleteRecord {
                            collection: "events".to_string(),
                            id: format!("e_{t}_{i}"),
                        }],
                    )
                    .unwrap();
                seqs.push(seq);
            }
            seqs
        }));
    }

    let mut all_seqs = Vec::new();
    for h in handles {
        all_seqs.extend(h.join().unwrap());
    }
    all_seqs.sort_unstable();
    let expected: Vec<u64> = (1..=120).collect();
    assert_eq!(all_seqs, expected);

    let stats = committer.stats();
    assert_eq!(stats.total_commits, 120);
    assert!(
        stats.total_fsyncs < 120,
        "expected fsync batching, got {} fsyncs for 120 commits",
        stats.total_fsyncs
    );
    assert!(!stats.write_disabled);

    // Verify all 120 WAL frames decode cleanly in exact sequence order.
    let f = fs::File::open(&wal_path).unwrap();
    let mut reader = BufReader::new(f);
    let decode_cipher = AeadCipher::new(&key);
    let mut decoded_seqs = Vec::new();
    while let FrameRead::Ok { seq, .. } = decode_frame(
        &mut reader,
        MAGIC_WAL,
        16 * 1024 * 1024,
        Some(&decode_cipher),
    )
    .unwrap()
    {
        decoded_seqs.push(seq);
    }
    assert_eq!(decoded_seqs, expected);

    // Inject AfterWalWriteBeforeSync -> UnknownCommit + write_disabled.
    committer.set_failpoint(Failpoint::AfterWalWriteBeforeSync);
    let err = committer
        .append_and_sync(
            [1u8; 16],
            vec![StorageOp::DeleteRecord {
                collection: "events".to_string(),
                id: "fail_1".to_string(),
            }],
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnknownCommit);
    assert!(committer.stats().write_disabled);

    // Subsequent writes are blocked.
    let blocked = committer
        .append_and_sync(
            [2u8; 16],
            vec![StorageOp::DeleteRecord {
                collection: "events".to_string(),
                id: "fail_2".to_string(),
            }],
        )
        .unwrap_err();
    assert_eq!(blocked.code, ErrorCode::StorageError);

    let _ = fs::remove_dir_all(&dir);
}
