//! P2 Scale Benchmark (`M13-03`):
//! 1. Verifies `VDBS` v2 segment point lookups over a dataset >= 4x `HybridBlockCache` RAM budget.
//! 2. Measures concurrent `GroupCommitter` WAL throughput on the host filesystem.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::{
    GroupCommitConfig, GroupCommitter, HybridBlockCache, HybridCacheConfig, SegmentReader,
    SegmentRecord, SegmentWriteOptions, SegmentWriter, StorageOp,
};

fn percentile_us(samples: &mut [u128], pct: f64) -> u128 {
    if samples.is_empty() {
        return 0;
    }
    samples.sort_unstable();
    let idx = ((samples.len() as f64) * pct).floor() as usize;
    samples[idx.min(samples.len() - 1)]
}

fn main() {
    let dir = std::env::temp_dir().join(format!("varta_p2_bench_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let seg_path = dir.join("scale_4x.vdb");
    let key = EncryptionKey::generate();

    // 1. Write 4,000 ~1 KiB records (~4.2 MiB dataset) with 512 KiB cache (~8x cache RAM).
    let num_docs = 4_000usize;
    let payload = "x".repeat(900);
    let mut opts = SegmentWriteOptions::new(1, 1);
    opts.block_target_bytes = 16 * 1024;

    let mut writer =
        SegmentWriter::create(&seg_path, opts, num_docs, Some(AeadCipher::new(&key))).unwrap();
    for i in 0..num_docs {
        let id = format!("doc_{i:06}");
        writer
            .push(SegmentRecord {
                collection: "scale".to_string(),
                id: id.clone(),
                commit_seq: 1,
                doc_canonical_json: Some(format!(r#"{{"_id":"{id}","pad":"{payload}"}}"#)),
            })
            .unwrap();
    }
    let footer = writer.finish().unwrap();
    let file_bytes = fs::metadata(&seg_path).unwrap().len();
    let cache_budget = 512 * 1024usize;
    println!(
        "Segment written: {} docs, file_size={} KiB, cache_budget={} KiB (ratio={:.1}x)",
        footer.entry_count,
        file_bytes / 1024,
        cache_budget / 1024,
        (file_bytes as f64) / (cache_budget as f64)
    );

    let reader =
        SegmentReader::open(&seg_path, 16 * 1024 * 1024, Some(AeadCipher::new(&key))).unwrap();
    let cache = HybridBlockCache::new(HybridCacheConfig {
        max_cache_bytes: cache_budget,
    });

    let lookups = 2_000usize;
    let mut latencies = Vec::with_capacity(lookups);
    let t0 = Instant::now();
    for i in 0..lookups {
        let target = format!("doc_{:06}", (i * 73) % num_docs);
        let start = Instant::now();
        let res = reader
            .get_visible("scale", &target, 1, Some(&cache))
            .unwrap();
        assert!(res.is_some());
        latencies.push(start.elapsed().as_micros());
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let stats = cache.stats();
    assert!(stats.current_bytes <= stats.max_bytes);
    println!(
        "4x+ HybridCache Point Lookups: {:.0} ops/s | p50={} us | p99={} us | cache_bytes={} / {} | evictions={} | hits={} | misses={}",
        (lookups as f64) / elapsed,
        percentile_us(&mut latencies, 0.50),
        percentile_us(&mut latencies, 0.99),
        stats.current_bytes,
        stats.max_bytes,
        stats.evictions,
        stats.hits,
        stats.misses,
    );

    // 2. Concurrent GroupCommitter benchmark (8 writers x 25 commits = 200 durable commits).
    let wal_path = dir.join("wal_bench.log");
    let gc = Arc::new(
        GroupCommitter::open(
            &wal_path,
            0,
            16 * 1024 * 1024,
            Some(AeadCipher::new(&key)),
            GroupCommitConfig::default(),
        )
        .unwrap(),
    );
    let gc_start = Instant::now();
    let mut handles = Vec::new();
    for t in 0..8u8 {
        let gc_ref = Arc::clone(&gc);
        handles.push(thread::spawn(move || {
            let mut lats = Vec::with_capacity(25);
            for i in 0..25u8 {
                let s = Instant::now();
                gc_ref
                    .append_and_sync(
                        [t; 16],
                        vec![StorageOp::DeleteRecord {
                            collection: "scale".to_string(),
                            id: format!("k_{t}_{i}"),
                        }],
                    )
                    .unwrap();
                lats.push(s.elapsed().as_micros());
            }
            lats
        }));
    }
    let mut gc_lats = Vec::new();
    for h in handles {
        gc_lats.extend(h.join().unwrap());
    }
    let gc_elapsed = gc_start.elapsed().as_secs_f64();
    let gc_stats = gc.stats();
    println!(
        "GroupCommit (8 writers, 200 commits): {:.0} ops/s | p50={} us | p99={} us | total_fsyncs={}",
        (gc_stats.total_commits as f64) / gc_elapsed,
        percentile_us(&mut gc_lats, 0.50),
        percentile_us(&mut gc_lats, 0.99),
        gc_stats.total_fsyncs,
    );

    let _ = fs::remove_dir_all(&dir);
}
